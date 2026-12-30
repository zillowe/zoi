use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Result, anyhow};
use colored::Colorize;
pub use sequoia_openpgp;
use sequoia_openpgp::Cert;
use sequoia_openpgp::parse::Parse;
use sequoia_openpgp::policy::StandardPolicy;
use sequoia_openpgp::types::RevocationStatus;

// Manages PGP keys and signature verification for the Zoi "Chain of Trust".
//
// Zoi uses PGP to verify:
// - Registry Integrity: Every git commit in an official registry should be
//   signed.
// - Package Authenticity: Pre-built archives are verified against maintainer
//   keys.
//
// This module handles local keyring management in Zoi's user data directory and
// provides utilities for importing, searching, and verifying signatures.

include!(concat!(env!("OUT_DIR"), "/generated_pgp_keys.rs"));

/// Synchronizes the local keyring with trusted keys embedded in the Zoi binary.
///
/// During the build process, Zoi bakes in "Root of Trust" keys for official
/// registries. This function ensures these keys are present and up-to-date
/// in the user's local keyring on every startup.
///
/// # Errors
///
/// Returns an error if the local keyring directory cannot be created or
/// accessed.
pub fn ensure_builtin_keys() -> Result<()> {
    for (name, bytes) in BUILTIN_KEYS {
        // Builtin keys ship inside the binary and are the root of trust, so
        // they are allowed to replace whatever is stored under their name.
        if let Err(e) = store_key_bytes(bytes, name, true, true) {
            eprintln!(
                "Warning: Failed to ensure builtin PGP key '{name}': {e}"
            );
        }
    }
    Ok(())
}

/// Returns a human-readable string representing the status of a PGP
/// certificate.
///
/// The status can be "Valid", "Revoked", "Expired", or "Invalid" with
/// additional details like expiration dates where applicable.
pub fn get_cert_status(cert: &Cert) -> String {
    let (good, state) = cert_state(cert);
    if good {
        state.green().to_string()
    } else {
        state.red().to_string()
    }
}

/// Whether a PGP certificate can be used, and its status without colors.
fn cert_state(cert: &Cert) -> (bool, String) {
    let policy = StandardPolicy::new();
    let now = SystemTime::now();
    match cert.with_policy(&policy, now) {
        Ok(vc) => {
            if let RevocationStatus::Revoked(_) = vc.revocation_status() {
                return (false, "Revoked".to_string());
            }
            if let Some(expiration) = vc.primary_key().key_expiration_time() {
                let date = format_date(expiration);
                if expiration < now {
                    return (false, format!("Expired ({date})"));
                }
                return (true, format!("Valid (expires {date})"));
            }
            (true, "Valid (no expiration)".to_string())
        }
        Err(e) => (false, format!("Invalid: {e}"))
    }
}

/// Formats a key's expiration time as a UTC date (`YYYY-MM-DD`).
fn format_date(time: SystemTime) -> String {
    jiff::Timestamp::try_from(time).map_or_else(
        |_| "an unknown date".to_string(),
        |ts| ts.strftime("%Y-%m-%d").to_string()
    )
}

/// Validates a PGP certificate, checking for revocation and expiration.
///
/// Returns `Ok(())` if the certificate is valid, or an error if it is revoked,
/// expired, or otherwise invalid under the standard policy.
///
/// # Errors
///
/// Returns an error if the certificate is revoked, expired, or invalid.
pub fn validate_cert(cert: &Cert) -> Result<()> {
    let policy = StandardPolicy::new();
    let now = SystemTime::now();
    match cert.with_policy(&policy, now) {
        Ok(vc) => {
            if let RevocationStatus::Revoked(_) = vc.revocation_status() {
                return Err(anyhow!("The PGP key is revoked."));
            }
            if let Some(expiration) = vc.primary_key().key_expiration_time()
                && expiration < now
            {
                return Err(anyhow!(
                    "The PGP key expired on {}.",
                    format_date(expiration)
                ));
            }
            Ok(())
        }
        Err(e) => Err(anyhow!("The PGP key is invalid: {e}"))
    }
}

/// The keyring directory set in this process ([`set_pgp_dir_override`]).
fn pgp_dir_override_store() -> &'static std::sync::RwLock<Option<PathBuf>> {
    static STORE: std::sync::OnceLock<std::sync::RwLock<Option<PathBuf>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::RwLock::new(None))
}

/// Makes `dir` the keyring for the rest of the process (or until cleared
/// with `None`): `zoi sync --output` keeps the registries' keys with the
/// package set it writes instead of in the machine's keyring.
pub fn set_pgp_dir_override(dir: Option<PathBuf>) {
    if let Ok(mut guard) = pgp_dir_override_store().write() {
        *guard = dir;
    }
}

/// The keyring directory set in this process, if one is.
fn pgp_dir_override() -> Option<PathBuf> {
    pgp_dir_override_store().read().ok().and_then(|g| g.clone())
}

/// Keeps a keyring in use (see [`keep_pgp_dir`]) until it is dropped.
#[derive(Debug)]
#[must_use = "the keyring is only kept as long as this is"]
pub struct KeptKeyring {
    /// What was set with [`set_pgp_dir_override`] before.
    previous: Option<PathBuf>
}

impl Drop for KeptKeyring {
    fn drop(&mut self) {
        set_pgp_dir_override(self.previous.take());
    }
}

/// Keeps the keyring that is in use now, whatever sysroot is set afterwards:
/// the keyring in a fresh root is empty.
///
/// # Errors
///
/// Returns an error if the keyring's directory cannot be determined or
/// created.
pub fn keep_pgp_dir() -> Result<KeptKeyring> {
    let current = get_pgp_dir()?;
    let previous = pgp_dir_override();
    set_pgp_dir_override(Some(current));
    Ok(KeptKeyring { previous })
}

/// Returns the path to the local PGP keyring directory.
///
/// A keyring set with [`set_pgp_dir_override`] comes first.
/// For regular users this resides in Zoi's user data directory under `pgps/`.
/// When the process runs with an effective UID of 0 (e.g. under `sudo`), the
/// system data directory (`/var/lib/zoi/pgps` on Linux) is used instead, so a
/// keyring in an unprivileged user's home can never decide what root trusts.
/// The directory is created if it does not exist.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found or the PGP directory
/// cannot be created.
pub fn get_pgp_dir() -> Result<PathBuf> {
    let pgp_dir = if let Some(dir) = pgp_dir_override() {
        dir
    } else if crate::utils::is_effective_root() {
        crate::utils::get_system_data_dir().join("pgps")
    } else {
        crate::utils::get_user_data_dir()?.join("pgps")
    };
    fs::create_dir_all(&pgp_dir)?;
    Ok(pgp_dir)
}

/// The maximum accepted length of a stored key name.
const MAX_KEY_NAME_LEN: usize = 128;

/// Validates a key name before it is used as a file name in the keyring.
///
/// A key name must be a single, plain path component: non-empty, at most 128
/// characters, without `/`, `\`, NUL or `..`, and not starting with `.`.
///
/// # Errors
///
/// Returns an error describing why the name was rejected.
pub fn validate_key_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_KEY_NAME_LEN
        || name.starts_with('.')
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return Err(anyhow!(
            "Invalid PGP key name '{}': a key name must be a single file name \
             without '/', '\\', '..' or a leading '.'.",
            name.escape_debug()
        ));
    }
    Ok(())
}

/// Adds a PGP key from a byte slice to the local keyring.
///
/// The key is saved as `<name>.asc` in the PGP directory. If a key with the
/// same name and the same primary fingerprint already exists, it is updated
/// (e.g. to pick up new subkeys or an extended expiry). A key with the same
/// name but a *different* fingerprint is never replaced: the existing key must
/// be removed explicitly first. An update only adds to the stored key, so a
/// revocation is kept, and one published since is stored.
///
/// # Errors
///
/// Returns an error if the name is not a valid key name, the PGP directory
/// cannot be accessed, the key is invalid, or a different key is already
/// stored under `name`.
pub fn add_key_from_bytes(
    key_bytes: &[u8],
    name: &str,
    quiet: bool
) -> Result<()> {
    store_key_bytes(key_bytes, name, quiet, false)
}

/// Stores a key in the keyring.
///
/// `allow_replace` permits replacing a key with a different fingerprint and is
/// only used for the builtin keys embedded in the binary.
fn store_key_bytes(
    key_bytes: &[u8],
    name: &str,
    quiet: bool,
    allow_replace: bool
) -> Result<()> {
    validate_key_name(name)?;

    let dest_path = get_pgp_dir()?.join(format!("{name}.asc"));
    // The usual case for the built-in keys, at every start of Zoi.
    if fs::read(&dest_path).is_ok_and(|stored| stored == key_bytes) {
        return Ok(());
    }
    let (cert, public_bytes) = public_key_bytes(key_bytes)?;
    if let Some(stored) = stored_copy(&dest_path, &cert) {
        return update_stored_key(&dest_path, stored, cert, name, quiet);
    }
    validate_cert(&cert)?;
    if public_bytes.is_some() && !quiet {
        println!(
            "{} '{name}' is a secret key; only its public part is stored.",
            "Note:".yellow(),
        );
    }
    let key_bytes = public_bytes.as_deref().unwrap_or(key_bytes);

    if dest_path.exists() {
        // Another key: the same one was updated above.
        if let Ok(existing) = Cert::from_bytes(&fs::read(&dest_path)?) {
            if !allow_replace {
                return Err(anyhow!(
                    "A different key (fingerprint {}) is already stored under \
                     the name '{name}'. Refusing to replace it with key {}. \
                     Remove the existing key first (`zoi pgp remove {name}`) \
                     if you really want to replace it.",
                    existing.fingerprint().to_hex(),
                    cert.fingerprint().to_hex()
                ));
            }
            if !quiet {
                println!(
                    "{} Updating the stored key '{name}'.",
                    "Note:".yellow(),
                );
            }
        } else if !quiet {
            println!(
                "{} The stored key file for '{name}' is unreadable. Replacing \
                 it.",
                "Warning:".yellow(),
            );
        }
    }

    write_public_key_file(&dest_path, key_bytes)?;
    if !quiet {
        println!("Successfully added/updated key '{}'.", name.cyan());
    }

    Ok(())
}

/// The key stored at `path`, if it is the same key as `cert` (perhaps in
/// another state).
fn stored_copy(path: &Path, cert: &Cert) -> Option<Cert> {
    let stored = Cert::from_bytes(&fs::read(path).ok()?).ok()?;
    (stored.fingerprint() == cert.fingerprint()).then_some(stored)
}

/// Adds what `cert` has that `stored`, the copy of the same key at `path`,
/// has not: subkeys, a later expiry, a revocation.
///
/// Nothing is taken away, so an old copy cannot undo a revocation. A key
/// that is revoked now is stored like that: refusing it would leave the
/// copy from before the revocation trusted.
///
/// # Errors
///
/// Returns an error if the copies cannot be merged or the file cannot be
/// written.
fn update_stored_key(
    path: &Path,
    stored: Cert,
    cert: Cert,
    name: &str,
    quiet: bool
) -> Result<()> {
    use sequoia_openpgp::serialize::SerializeInto;
    let is_revoked = |cert: &Cert| {
        matches!(
            cert.revocation_status(&StandardPolicy::new(), None),
            RevocationStatus::Revoked(_)
        )
    };
    let before = stored.to_vec()?;
    let was_revoked = is_revoked(&stored);
    let merged = stored.merge_public(cert)?;
    if merged.to_vec()? == before {
        return Ok(());
    }
    write_public_key_file(path, &merged.armored().to_vec()?)?;
    if !was_revoked && is_revoked(&merged) {
        eprintln!(
            "{} The key '{name}' was revoked by its owner. Zoi no longer \
             accepts what it signs.",
            "Warning:".yellow()
        );
    } else if !quiet {
        println!("Successfully updated key '{}'.", name.cyan());
    }
    Ok(())
}

/// Checks a key before it is stored as `name`: a new one must be valid. For
/// one that is stored already, any news counts, a revocation above all.
///
/// # Errors
///
/// Returns an error if the name or the key is not valid.
fn check_new_key(cert: &Cert, name: &str, quiet: bool) -> Result<()> {
    validate_key_name(name)?;
    let path = get_pgp_dir()?.join(format!("{name}.asc"));
    if stored_copy(&path, cert).is_some() {
        return Ok(());
    }
    validate_cert(cert)?;
    if !quiet {
        println!("{}", "Key is valid.".green());
    }
    Ok(())
}

/// Checks that `cert` is the key with the full fingerprint `wanted`.
///
/// # Errors
///
/// Returns an error if it is another key.
fn check_fingerprint(cert: &Cert, wanted: &str) -> Result<()> {
    let found = cert.fingerprint().to_hex();
    if normalize_full_fingerprint(wanted)
        .is_some_and(|wanted| wanted.eq_ignore_ascii_case(&found))
    {
        return Ok(());
    }
    Err(anyhow!(
        "The keyserver sent the key {found} instead of {wanted}. Give the \
         full fingerprint of the primary key."
    ))
}

/// Parses `key_bytes` as one certificate. When it carries secret key
/// material, also returns its public part, armored: the keyring holds
/// public keys only, readable by everyone.
///
/// # Errors
///
/// Returns an error if the bytes are not an `OpenPGP` certificate.
fn public_key_bytes(key_bytes: &[u8]) -> Result<(Cert, Option<Vec<u8>>)> {
    use sequoia_openpgp::serialize::SerializeInto;
    let cert = Cert::from_bytes(key_bytes)
        .map_err(|e| anyhow!("Not a valid PGP key: {e}"))?;
    if !cert.is_tsk() {
        return Ok((cert, None));
    }
    let public = cert.strip_secret_key_material();
    let armored = public.armored().to_vec()?;
    Ok((public, Some(armored)))
}

/// Writes a public key file, readable by everyone (`0644`), replacing it
/// through a temporary file so a reader never sees half a key.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
fn write_public_key_file(dest: &Path, bytes: &[u8]) -> Result<()> {
    let dir = dest
        .parent()
        .ok_or_else(|| anyhow!("Invalid key path: {}", dest.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    tmp.persist(dest).map_err(|e| anyhow!(e.error))?;
    Ok(())
}

/// Imports a PGP key from a file path into the local keyring.
///
/// If `name` is provided, it is used as the key's name in the store.
/// Otherwise, the file stem of the path is used.
///
/// # Errors
///
/// Returns an error if the key file does not exist or cannot be read.
pub fn add_key_from_path(
    path: &str,
    name: Option<&str>,
    quiet: bool
) -> Result<()> {
    let key_path = Path::new(path);
    if !key_path.exists() {
        return Err(anyhow!("Key file not found at: {path}"));
    }

    let key_name = name.unwrap_or_else(|| {
        key_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
    });

    validate_key_name(key_name)?;
    if !quiet {
        println!("Validating PGP key file...");
    }
    let key_bytes = fs::read(key_path)?;
    let (cert, _) = public_key_bytes(&key_bytes)?;
    check_new_key(&cert, key_name, quiet)?;

    add_key_from_bytes(&key_bytes, key_name, quiet)
}

/// Fetches a PGP key from a keyserver by fingerprint and adds it to the local
/// keyring.
///
/// Currently uses `keys.openpgp.org` as the keyserver.
///
/// # Errors
///
/// Returns an error if the key cannot be fetched from the keyserver, is
/// invalid, or is not the one asked for.
pub fn add_key_from_fingerprint(
    fingerprint: &str,
    name: &str,
    quiet: bool
) -> Result<()> {
    let url = format!(
        "https://keys.openpgp.org/vks/v1/by-fingerprint/{}",
        fingerprint.to_uppercase()
    );
    if !quiet {
        println!(
            "Fetching key for fingerprint {} from keys.openpgp.org...",
            fingerprint.cyan()
        );
    }

    let client = crate::utils::get_http_client()?;
    let response = client.get(&url).send()?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch key from keyserver (HTTP {}).",
            response.status()
        ));
    }

    let key_bytes = response.bytes()?.to_vec();

    if !quiet {
        println!("Validating PGP key...");
    }
    let (cert, _) = public_key_bytes(&key_bytes)?;
    check_fingerprint(&cert, fingerprint)?;
    check_new_key(&cert, name, quiet)?;

    add_key_from_bytes(&key_bytes, name, quiet)?;
    mark_key_fetched(name)
}

/// Downloads a PGP key from a URL and adds it to the local keyring.
///
/// # Errors
///
/// Returns an error if the key cannot be fetched from the URL or is invalid.
pub fn add_key_from_url(url: &str, name: &str, quiet: bool) -> Result<()> {
    if !quiet {
        println!(
            "Fetching key for {} from url {}...",
            name.cyan(),
            url.cyan()
        );
    }

    let client = crate::utils::get_http_client()?;
    let response = client.get(url).send()?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch key from url (HTTP {})",
            response.status()
        ));
    }

    let key_bytes = response.bytes()?.to_vec();

    if !quiet {
        println!("Validating PGP key...");
    }
    let (cert, _) = public_key_bytes(&key_bytes)?;
    check_new_key(&cert, name, quiet)?;

    add_key_from_bytes(&key_bytes, name, quiet)?;
    mark_key_fetched(name)
}

/// The marker recording when key `name` was last fetched from its source.
fn fetched_marker(name: &str) -> Result<PathBuf> {
    validate_key_name(name)?;
    Ok(get_pgp_dir()?.join(format!(".{name}.fetched")))
}

/// Records that key `name` was just fetched (or confirmed unchanged) from
/// its source, for [`key_fetched_within`].
///
/// # Errors
///
/// Returns an error if the marker cannot be written.
pub fn mark_key_fetched(name: &str) -> Result<()> {
    fs::write(fetched_marker(name)?, b"")?;
    Ok(())
}

/// Whether key `name` is stored and was fetched from its source less than
/// `max_age` ago, so a sync can skip downloading it again.
pub fn key_fetched_within(name: &str, max_age: std::time::Duration) -> bool {
    let stored = validate_key_name(name).is_ok()
        && get_pgp_dir()
            .is_ok_and(|dir| dir.join(format!("{name}.asc")).is_file());
    stored
        && fetched_marker(name)
            .ok()
            .and_then(|marker| fs::metadata(marker).ok())
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < max_age)
}

/// Removes a PGP key from the local keyring by its name.
///
/// # Errors
///
/// Returns an error if the key with the given name is not found or cannot be
/// removed.
pub fn remove_key_by_name(name: &str) -> Result<()> {
    validate_key_name(name)?;
    let pgp_dir = get_pgp_dir()?;
    let key_path = pgp_dir.join(format!("{name}.asc"));

    if !key_path.exists() {
        return Err(anyhow!("Key with name '{name}' not found."));
    }

    fs::remove_file(&key_path)?;
    println!("Successfully removed key '{}'.", name.cyan());

    Ok(())
}

/// Searches for and removes a PGP key from the local keyring by its
/// fingerprint.
///
/// # Errors
///
/// Returns an error if no key with the given fingerprint is found or cannot be
/// removed.
pub fn remove_key_by_fingerprint(fingerprint: &str) -> Result<()> {
    let pgp_dir = get_pgp_dir()?;
    let fingerprint_upper = fingerprint.to_uppercase();

    for entry in fs::read_dir(pgp_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|s| s.to_str()) == Some("asc")
        {
            let key_bytes = fs::read(&path)?;
            if let Ok(cert) = Cert::from_bytes(&key_bytes)
                && cert.fingerprint().to_string().to_uppercase()
                    == fingerprint_upper
            {
                fs::remove_file(&path)?;
                println!(
                    "Successfully removed key with fingerprint {}.",
                    fingerprint.cyan()
                );
                return Ok(());
            }
        }
    }

    Err(anyhow!("Key with fingerprint '{fingerprint}' not found."))
}

/// Prints a formatted list of all PGP keys stored in the local keyring.
///
/// # Errors
///
/// Returns an error if the local keyring cannot be read.
pub fn list_keys() -> Result<()> {
    let keys = get_all_local_keys_info()?;

    if keys.is_empty() {
        println!("No PGP keys found in the store.");
        return Ok(());
    }

    println!("{} Stored PGP Keys", "::".bold().blue());

    for key_info in keys {
        println!();
        println!("{}: {}", "Name".cyan(), key_info.name.bold());
        println!("{}: {}", "  Status".cyan(), get_cert_status(&key_info.cert));
        println!(
            "  {}: {}",
            "Fingerprint".cyan(),
            key_info.cert.fingerprint()
        );
        for userid_amalgamation in key_info.cert.userids() {
            let userid_packet = userid_amalgamation.userid();
            let name = userid_packet
                .name()
                .ok()
                .flatten()
                .unwrap_or("[invalid name]");
            let email =
                userid_packet.email().ok().flatten().unwrap_or_default();

            if email.is_empty() {
                println!("  {}: {}", "UserID".cyan(), name);
            } else {
                println!("  {}: {} <{}>", "UserID".cyan(), name, email);
            }
        }
    }

    Ok(())
}

/// Searches for PGP keys in the local keyring by name, fingerprint, or `UserID`
/// (name/email).
///
/// # Errors
///
/// Returns an error if the local keyring cannot be read.
pub fn search_keys(term: &str) -> Result<()> {
    let keys = get_all_local_keys_info()?;
    let term_lower = term.to_lowercase();
    let mut found_keys = Vec::new();

    for key_info in keys {
        let fingerprint =
            key_info.cert.fingerprint().to_string().to_lowercase();
        let name = key_info.name.to_lowercase();

        let mut is_match =
            name.contains(&term_lower) || fingerprint.contains(&term_lower);

        if !is_match {
            for userid_amalgamation in key_info.cert.userids() {
                let userid_packet = userid_amalgamation.userid();
                let uid_name = userid_packet
                    .name()
                    .ok()
                    .flatten()
                    .unwrap_or_default()
                    .to_lowercase();
                let uid_email = userid_packet
                    .email()
                    .ok()
                    .flatten()
                    .unwrap_or_default()
                    .to_lowercase();

                if uid_name.contains(&term_lower)
                    || uid_email.contains(&term_lower)
                {
                    is_match = true;
                    break;
                }
            }
        }

        if is_match {
            found_keys.push(key_info);
        }
    }

    if found_keys.is_empty() {
        println!("\n{}", "No keys found matching your query.".yellow());
        return Ok(());
    }

    println!(
        "{} Found {} key(s) matching '{}'",
        "::".bold().blue(),
        found_keys.len(),
        term.blue().bold()
    );

    for key_info in found_keys {
        println!();
        println!("{}: {}", "Name".cyan(), key_info.name.bold());
        println!("{}: {}", "  Status".cyan(), get_cert_status(&key_info.cert));
        println!(
            "  {}: {}",
            "Fingerprint".cyan(),
            key_info.cert.fingerprint()
        );
        for userid_amalgamation in key_info.cert.userids() {
            let userid_packet = userid_amalgamation.userid();
            let name = userid_packet
                .name()
                .ok()
                .flatten()
                .unwrap_or("[invalid name]");
            let email =
                userid_packet.email().ok().flatten().unwrap_or_default();

            if email.is_empty() {
                println!("  {}: {}", "UserID".cyan(), name);
            } else {
                println!("  {}: {} <{}>", "UserID".cyan(), name, email);
            }
        }
    }

    Ok(())
}

/// Prints the ASCII-armored content of a PGP key from the local keyring.
///
/// # Errors
///
/// Returns an error if the key with the given name is not found or cannot be
/// read.
pub fn show_key(name: &str) -> Result<()> {
    use sequoia_openpgp::serialize::SerializeInto;
    validate_key_name(name)?;
    let pgp_dir = get_pgp_dir()?;
    let key_path = pgp_dir.join(format!("{name}.asc"));

    if !key_path.exists() {
        return Err(anyhow!("Key with name '{name}' not found."));
    }

    // Only the public key is printed, even from a key file stored by an
    // older Zoi that kept secret key material.
    let (cert, _) = public_key_bytes(&fs::read(&key_path)?)?;
    let armored = String::from_utf8(cert.armored().to_vec()?)?;
    println!("{armored}");

    Ok(())
}

/// A structure holding a PGP key's name and its parsed certificate.
pub struct KeyInfo {
    /// The name of the key (usually its filename without extension).
    pub name: String,
    /// The parsed PGP certificate.
    pub cert: Cert
}

/// Retrieves information for all PGP keys stored in the local keyring.
///
/// # Errors
///
/// Returns an error if the local keyring cannot be read or contains invalid
/// keys.
pub fn get_all_local_keys_info() -> Result<Vec<KeyInfo>> {
    let pgp_dir = get_pgp_dir()?;
    let mut keys = Vec::new();
    if !pgp_dir.exists() {
        return Ok(keys);
    }
    for entry in fs::read_dir(pgp_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|s| s.to_str()) == Some("asc")
            && let Ok(bytes) = fs::read(&path)
            && let Ok(cert) = Cert::from_bytes(&bytes)
        {
            let name = path
                .file_stem()
                .ok_or_else(|| {
                    anyhow!("Path should have a file stem: {}", path.display())
                })?
                .to_string_lossy()
                .to_string();
            keys.push(KeyInfo { name, cert });
        }
    }
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(keys)
}

/// A key of the local keyring, as it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownKey {
    /// Its name in the keyring.
    pub name: String,
    /// Whose it says it is.
    pub owner: String,
    /// Its fingerprint.
    pub fingerprint: String,
    /// Whether signatures made with it are accepted now.
    pub good: bool,
    /// The same in words, such as `Valid (expires 2027-01-01)`.
    pub state: String,
    /// Whether it is part of Zoi, which brings it back when it is removed.
    pub builtin: bool
}

/// The keys of the local keyring, as they are shown.
///
/// # Errors
///
/// Returns an error if the keyring cannot be read.
pub fn shown_keys() -> Result<Vec<ShownKey>> {
    let keys = get_all_local_keys_info()?;
    Ok(keys
        .into_iter()
        .map(|KeyInfo { name, cert }| {
            let (good, state) = cert_state(&cert);
            ShownKey {
                builtin: BUILTIN_KEYS.iter().any(|(own, _)| *own == name),
                name,
                owner: cert
                    .userids()
                    .next()
                    .map(|user| {
                        String::from_utf8_lossy(user.userid().value())
                            .into_owned()
                    })
                    .unwrap_or_default(),
                fingerprint: cert.fingerprint().to_hex(),
                good,
                state
            }
        })
        .collect())
}

/// The fingerprints of the keys in `bytes`, one or more after another.
///
/// # Errors
///
/// Returns an error if there is none, or something else among them.
pub fn fingerprints(bytes: &[u8]) -> Result<Vec<String>> {
    let found = sequoia_openpgp::cert::CertParser::from_bytes(bytes)?
        .map(|cert| Ok(cert?.fingerprint().to_hex()))
        .collect::<Result<Vec<String>>>()?;
    if found.is_empty() {
        return Err(anyhow!("There is no key in it"));
    }
    Ok(found)
}

/// Returns the certificates among `certs` that hold a key which issued one
/// of the signatures in `signature` (a detached signature, armored or
/// binary), going by the issuer recorded in each signature.
///
/// This tells a signature by a key that is not known apart from one by a
/// known key that does not verify (the data was changed).
///
/// # Errors
///
/// Returns an error if `signature` cannot be parsed.
pub fn signature_issuer_certs(
    signature: &[u8],
    certs: &[Cert]
) -> Result<Vec<Cert>> {
    use sequoia_openpgp::{Packet, PacketPile};
    let pile = PacketPile::from_bytes(signature)
        .map_err(|e| anyhow!("Not a valid PGP signature: {e}"))?;
    let issuers: Vec<KeyHandle> = pile
        .descendants()
        .filter_map(|packet| match packet {
            Packet::Signature(sig) => Some(sig.get_issuers()),
            _ => None
        })
        .flatten()
        .collect();
    Ok(certs
        .iter()
        .filter(|cert| {
            cert.keys().any(|key| {
                let handle = key.key().key_handle();
                issuers.iter().any(|issuer| issuer.aliases(&handle))
            })
        })
        .cloned()
        .collect())
}

/// Retrieves all PGP certificates stored in the local keyring.
///
/// # Errors
///
/// Returns an error if the local keyring cannot be read or contains invalid
/// keys.
pub fn get_all_local_certs() -> Result<Vec<Cert>> {
    let pgp_dir = get_pgp_dir()?;
    let mut certs = Vec::new();
    if !pgp_dir.exists() {
        return Ok(certs);
    }
    for entry in fs::read_dir(pgp_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|s| s.to_str()) == Some("asc")
            && let Ok(bytes) = fs::read(&path)
            && let Ok(cert) = Cert::from_bytes(&bytes)
        {
            certs.push(cert);
        }
    }
    Ok(certs)
}

use sequoia_openpgp::KeyHandle;
use sequoia_openpgp::parse::stream::{
    DetachedVerifierBuilder, MessageLayer, MessageStructure, VerificationError,
    VerificationHelper, VerificationResult
};

/// Why no signature in `results` counts, each reason once, to say after "No
/// valid signature found".
///
/// This only explains: whether a signature is good is decided by Sequoia and
/// its policy, which among others refuses a key whose own signatures were
/// made with SHA-1 when it signed, although `GnuPG` may accept it.
fn why_not_valid(results: &[VerificationResult<'_>]) -> String {
    let mut reasons: Vec<String> = Vec::new();
    for error in results.iter().filter_map(|r| r.as_ref().err()) {
        let reason = match error {
            VerificationError::MissingKey { sig } => {
                sig.get_issuers().first().map_or_else(
                    || "it does not name the key that made it".to_string(),
                    |key| {
                        format!(
                            "it was made by the key {key}, which is not one \
                             of the keys to check it with"
                        )
                    }
                )
            }
            VerificationError::UnboundKey { cert, error, .. } => format!(
                "the key {} was not valid when it signed: {error:#}",
                cert.fingerprint()
            ),
            VerificationError::BadKey { ka, error, .. } => format!(
                "the key {} may not sign this: {error:#}",
                ka.cert().fingerprint()
            ),
            VerificationError::BadSignature { ka, error, .. } => format!(
                "the signature by the key {} does not match the data: \
                 {error:#}",
                ka.cert().fingerprint()
            ),
            other => other.to_string()
        };
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        "there is none".to_string()
    } else {
        reasons.join("; ")
    }
}

/// A Sequoia verification helper that allows verification against multiple
/// trusted certificates.
struct MultiCertHelper {
    /// The list of trusted certificates to use for verification.
    certs: Vec<Cert>,
    /// Whether only a signature made with a post-quantum key counts.
    require_post_quantum: bool,
    /// The fingerprints of the certificates whose signature is good, once
    /// the signature is verified.
    signers: Vec<String>
}

impl MultiCertHelper {
    /// The one that trusts `certs`.
    fn new(certs: Vec<Cert>, require_post_quantum: bool) -> Self {
        Self {
            certs,
            require_post_quantum,
            signers: Vec::new()
        }
    }
}

impl VerificationHelper for MultiCertHelper {
    fn get_certs(&mut self, _ids: &[KeyHandle]) -> anyhow::Result<Vec<Cert>> {
        Ok(self.certs.clone())
    }

    fn check(&mut self, structure: MessageStructure) -> anyhow::Result<()> {
        if let Some(layer) = structure.into_iter().next() {
            match layer {
                MessageLayer::SignatureGroup { results } => {
                    let mut good =
                        results.iter().filter_map(|r| r.as_ref().ok());
                    for signature in good.clone() {
                        let signer = signature.ka.cert().fingerprint().to_hex();
                        if !self.signers.contains(&signer) {
                            self.signers.push(signer);
                        }
                    }
                    if self.require_post_quantum {
                        // Classical signatures are ignored here: accepting
                        // them would let an attacker who can forge them
                        // strip the post-quantum one.
                        if good
                            .any(|g| is_post_quantum_algo(g.ka.key().pk_algo()))
                        {
                            return Ok(());
                        }
                        return Err(anyhow!(
                            "No valid post-quantum signature found from any \
                             trusted key, and post-quantum signatures are \
                             required."
                        ));
                    }
                    // A post-quantum signature takes precedence: when one from
                    // a trusted key is present it must verify, whatever the
                    // classical signatures say.
                    let pq_good = results.iter().any(|r| {
                        r.as_ref().is_ok_and(|g| {
                            is_post_quantum_algo(g.ka.key().pk_algo())
                        })
                    });
                    if pq_good {
                        return Ok(());
                    }
                    let pq_bad = results.iter().any(|r| match r {
                        Err(
                            VerificationError::BadSignature { ka, .. }
                            | VerificationError::BadKey { ka, .. }
                        ) => is_post_quantum_algo(ka.key().pk_algo()),
                        _ => false
                    });
                    if pq_bad {
                        return Err(anyhow!(
                            "The post-quantum signature from a trusted key \
                             does not verify."
                        ));
                    }
                    if good.next().is_some() {
                        return Ok(());
                    }
                    return Err(anyhow!(
                        "No valid signature found from any trusted key: {}",
                        why_not_valid(&results)
                    ));
                }
                _ => {
                    return Err(anyhow!(
                        "Unexpected message structure: not a signature group."
                    ));
                }
            }
        }
        Err(anyhow!(
            "No signature layer found in the message structure."
        ))
    }
}

/// A Sequoia verification helper that allows verification against a single
/// trusted certificate.
struct OneCertHelper {
    /// The trusted certificate to use for verification.
    cert: Cert
}

impl VerificationHelper for OneCertHelper {
    fn get_certs(&mut self, _ids: &[KeyHandle]) -> anyhow::Result<Vec<Cert>> {
        Ok(vec![self.cert.clone()])
    }

    fn check(&mut self, structure: MessageStructure) -> anyhow::Result<()> {
        if let Some(layer) = structure.into_iter().next() {
            match layer {
                MessageLayer::SignatureGroup { results } => {
                    if results.iter().any(Result::is_ok) {
                        return Ok(());
                    }
                    return Err(anyhow!(
                        "No valid signature found: {}",
                        why_not_valid(&results)
                    ));
                }
                _ => return Err(anyhow!("Unexpected message structure"))
            }
        }
        Err(anyhow!("No signature layer found"))
    }
}

/// A CLI-friendly wrapper for verifying a file's signature using a named key
/// from the local keyring.
///
/// # Errors
///
/// Returns an error if the key is not found or the signature is invalid.
pub fn cli_verify_signature(
    file_path: &str,
    sig_path: &str,
    key_name: &str
) -> Result<()> {
    println!(
        "Verifying {file_path} with signature {sig_path} using key \
         '{key_name}'"
    );

    validate_key_name(key_name)?;
    let pgp_dir = get_pgp_dir()?;
    let key_path = pgp_dir.join(format!("{key_name}.asc"));
    if !key_path.exists() {
        return Err(anyhow!("Key '{key_name}' not found in local store."));
    }
    let key_bytes = fs::read(key_path)?;
    let cert = Cert::from_bytes(&key_bytes)?;

    verify_detached_signature(
        Path::new(file_path),
        Path::new(sig_path),
        &cert
    )?;

    println!("{}", "Signature is valid.".green());
    Ok(())
}

/// Verifies a detached PGP signature for a file using a specific certificate.
///
/// # Errors
///
/// Returns an error if the file cannot be read or the signature is invalid.
pub fn verify_detached_signature(
    data_path: &Path,
    signature_path: &Path,
    cert: &Cert
) -> Result<()> {
    let data = fs::read(data_path)?;
    let signature = fs::read(signature_path)?;
    verify_detached_signature_raw(&data, &signature, cert)
}

/// Verifies a detached PGP signature for raw data using a specific certificate.
///
/// # Errors
///
/// Returns an error if the signature is invalid.
pub fn verify_detached_signature_raw(
    data: &[u8],
    signature: &[u8],
    cert: &Cert
) -> Result<()> {
    let policy = &StandardPolicy::new();
    let helper = OneCertHelper { cert: cert.clone() };

    let mut verifier = DetachedVerifierBuilder::from_bytes(signature)?
        .with_policy(policy, None, helper)?;

    verifier.verify_bytes(data)?;

    Ok(())
}

/// The environment variable that holds the passphrase of encrypted signing
/// keys.
pub const SIGNING_PASSWORD_ENV: &str = "ZOI_SIGNING_PASSWORD";

/// Older name of [`SIGNING_PASSWORD_ENV`], from when signing went through
/// `gpg`. Still read so existing CI setups keep working.
const LEGACY_SIGNING_PASSWORD_ENV: &str = "GPG_PASSWORD";

/// Returns whether `algo` is one of the post-quantum signature algorithms of
/// RFC 9980: ML-DSA (paired with Ed25519 or Ed448) or SLH-DSA.
pub fn is_post_quantum_algo(
    algo: sequoia_openpgp::types::PublicKeyAlgorithm
) -> bool {
    use sequoia_openpgp::types::PublicKeyAlgorithm as A;
    matches!(
        algo,
        A::MLDSA65_Ed25519
            | A::MLDSA87_Ed448
            | A::SLHDSA128s
            | A::SLHDSA128f
            | A::SLHDSA256s
    )
}

/// Returns whether the merged configuration requires post-quantum
/// signatures (`policy.signature_enforcement.require_post_quantum`).
///
/// # Errors
///
/// Returns an error if the configuration cannot be read: it may well require
/// them.
pub fn post_quantum_required() -> Result<bool> {
    Ok(crate::config::read_config()?
        .policy
        .signature_enforcement
        .is_some_and(|policy| policy.require_post_quantum))
}

/// Generates a post-quantum signing certificate: a v6 (RFC 9580) key whose
/// certification-only primary key and signing subkey both use the composite
/// `ML-DSA-87+Ed448` algorithm of RFC 9980.
///
/// Returns the armored secret key (protected with `password` when one is
/// given), the armored public key, and an armored revocation signature to
/// keep offline.
///
/// # Errors
///
/// Returns an error if key generation or serialization fails.
pub fn generate_post_quantum_key(
    userid: &str,
    password: Option<&str>
) -> Result<GeneratedKey> {
    use sequoia_openpgp::Profile;
    use sequoia_openpgp::cert::{CertBuilder, CipherSuite};
    use sequoia_openpgp::serialize::SerializeInto;
    use sequoia_openpgp::types::KeyFlags;

    let (cert, revocation) = CertBuilder::new()
        .add_userid(userid)
        .set_profile(Profile::RFC9580)?
        .set_cipher_suite(CipherSuite::MLDSA87_Ed448)
        .set_primary_key_flags(KeyFlags::empty().set_certification())
        .add_signing_subkey()
        .set_password(password.map(|p| p.to_string().into()))
        .generate()?;

    Ok(GeneratedKey {
        fingerprint: cert.fingerprint().to_hex(),
        secret_key: cert.as_tsk().armored().to_vec()?,
        public_key: cert.armored().to_vec()?,
        revocation: armor_signature(revocation)?
    })
}

/// A newly generated key, as returned by [`generate_post_quantum_key`].
#[derive(Debug)]
pub struct GeneratedKey {
    /// The primary key's full fingerprint, in upper-case hex.
    pub fingerprint: String,
    /// The armored secret key (transferable secret key).
    pub secret_key: Vec<u8>,
    /// The armored public key.
    pub public_key: Vec<u8>,
    /// An armored revocation signature for the key.
    pub revocation: Vec<u8>
}

/// Serializes a signature as an ASCII-armored signature block.
fn armor_signature(
    signature: sequoia_openpgp::packet::Signature
) -> Result<Vec<u8>> {
    use sequoia_openpgp::Packet;
    use sequoia_openpgp::armor::{Kind, Writer};
    use sequoia_openpgp::serialize::Serialize;

    let mut writer = Writer::new(Vec::new(), Kind::Signature)?;
    Packet::from(signature).serialize(&mut writer)?;
    // The armor writer's `finalize` returns an `io::Result`.
    Ok(writer.finalize()?)
}

/// Signs a file, writing a detached binary signature to `signature_path`.
///
/// Signing happens in Zoi itself, with Sequoia. `keys` is one or more
/// signing keys separated by commas; the signature then carries one
/// signature per key, so a file can be signed with a classical and a
/// post-quantum key at once (older Zoi versions accept it through the
/// classical one). Each entry is either:
///
/// - a path to an `OpenPGP` secret key file (armored or binary), or
/// - `env:NAME`, an armored secret key held in the environment variable `NAME`.
///
/// Encrypted keys are unlocked with the passphrase in
/// [`SIGNING_PASSWORD_ENV`] (or the older `GPG_PASSWORD`). A key with its own
/// passphrase names the variable holding it after a `#`, for example
/// `classic.pgp,pq.pgp#ZOI_PQ_SIGNING_PASSWORD`.
///
/// # Errors
///
/// Returns an error if a key cannot be read or unlocked, has no usable
/// signing key, or signing fails.
pub fn sign_detached(
    data_path: &Path,
    signature_path: &Path,
    keys: &str
) -> Result<()> {
    let password = signing_password();
    sign_detached_with_password(
        data_path,
        signature_path,
        keys,
        password.as_deref()
    )
}

/// Like [`sign_detached`], with the passphrase for encrypted keys given
/// explicitly instead of read from the environment.
///
/// # Errors
///
/// See [`sign_detached`].
pub fn sign_detached_with_password(
    data_path: &Path,
    signature_path: &Path,
    keys: &str,
    password: Option<&str>
) -> Result<()> {
    let mut file = fs::File::open(data_path).map_err(|e| {
        anyhow!("Failed to open '{}' for signing: {e}", data_path.display())
    })?;
    let signature = sign_reader(&mut file, keys, password, false)?;
    fs::write(signature_path, signature).map_err(|e| {
        anyhow!(
            "Failed to write signature '{}': {e}",
            signature_path.display()
        )
    })?;
    Ok(())
}

/// Signs everything `data` yields with `keys` (as in [`sign_detached`]) and
/// returns the detached signature, ASCII-armored with `armor` (as Git
/// stores commit signatures). `password` unlocks encrypted keys that name
/// no passphrase variable of their own.
///
/// # Errors
///
/// See [`sign_detached`]; also fails if `data` cannot be read.
pub fn sign_reader(
    data: &mut dyn std::io::Read,
    keys: &str,
    password: Option<&str>,
    armor: bool
) -> Result<Vec<u8>> {
    use std::io::Write as _;

    use sequoia_openpgp::armor::Kind;
    use sequoia_openpgp::serialize::stream::{Armorer, Message, Signer};

    let mut keypairs = Vec::new();
    for entry in keys.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (spec, own_password) = split_password_env(entry)?;
        keypairs.push(load_signing_keypair(
            spec,
            own_password.as_deref().or(password)
        )?);
    }
    let mut keypairs = keypairs.into_iter();
    let first = keypairs
        .next()
        .ok_or_else(|| anyhow!("No signing key was given."))?;

    let mut signature = Vec::new();
    {
        let mut message = Message::new(&mut signature);
        if armor {
            message = Armorer::new(message).kind(Kind::Signature).build()?;
        }
        let mut signer = Signer::new(message, first)?;
        for keypair in keypairs {
            signer = signer.add_signer(keypair)?;
        }
        let mut message = signer.detached().build()?;
        std::io::copy(data, &mut message)?;
        message.flush()?;
        message.finalize()?;
    }
    Ok(signature)
}

/// Checks that every key in `keys` (as in [`sign_detached`]) can sign:
/// it is readable, has a usable secret signing key, and an encrypted one is
/// unlocked by its passphrase. Commands that build before they sign call it
/// first, so a missing or wrong passphrase fails at once rather than after
/// the build.
///
/// # Errors
///
/// Returns the error signing would fail with.
pub fn check_signing_keys(keys: &str) -> Result<()> {
    let password = signing_password();
    let mut any = false;
    for entry in keys.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (spec, own_password) = split_password_env(entry)?;
        load_signing_keypair(
            spec,
            own_password.as_deref().or(password.as_deref())
        )?;
        any = true;
    }
    if any {
        Ok(())
    } else {
        Err(anyhow!("No signing key was given."))
    }
}

/// The passphrase [`sign_detached`] unlocks encrypted keys with:
/// [`SIGNING_PASSWORD_ENV`], or the older `GPG_PASSWORD`.
#[must_use]
pub fn signing_password() -> Option<String> {
    std::env::var(SIGNING_PASSWORD_ENV)
        .or_else(|_| std::env::var(LEGACY_SIGNING_PASSWORD_ENV))
        .ok()
}

/// Splits a `keys` entry of [`sign_detached`] into the key and, when it ends
/// in `#VAR`, the passphrase held in the environment variable `VAR`.
fn split_password_env(entry: &str) -> Result<(&str, Option<String>)> {
    let Some((spec, var)) = entry.rsplit_once('#') else {
        return Ok((entry, None));
    };
    let is_env_name = !var.is_empty()
        && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !is_env_name {
        return Ok((entry, None));
    }
    let password = std::env::var(var).map_err(|_| {
        anyhow!("Passphrase environment variable '{var}' is not set.")
    })?;
    Ok((spec, Some(password)))
}

/// Returns the certificate of a key built into the Zoi binary, by name (the
/// file name of the key under `src/builtin/pgp`, without `.asc`).
///
/// # Errors
///
/// Returns an error if no built-in key has that name or it does not parse.
pub fn builtin_cert(name: &str) -> Result<Cert> {
    let (_, bytes) = BUILTIN_KEYS
        .iter()
        .find(|(key_name, _)| *key_name == name)
        .ok_or_else(|| anyhow!("No built-in key named '{name}'."))?;
    Cert::from_bytes(bytes)
}

/// Loads the signing key named by one `keys` entry of [`sign_detached`] and
/// returns its usable signing (sub)key, unlocked.
fn load_signing_keypair(
    spec: &str,
    password: Option<&str>
) -> Result<sequoia_openpgp::crypto::KeyPair> {
    let bytes = if let Some(var) = spec.strip_prefix("env:") {
        std::env::var(var)
            .map_err(|_| {
                anyhow!("Signing key environment variable '{var}' is not set.")
            })?
            .into_bytes()
    } else {
        fs::read(spec)
            .map_err(|e| anyhow!("Failed to read signing key '{spec}': {e}"))?
    };
    let cert = Cert::from_bytes(&bytes)
        .map_err(|e| anyhow!("'{spec}' is not an OpenPGP key: {e}"))?;

    let policy = StandardPolicy::new();
    let key = cert
        .keys()
        .secret()
        .with_policy(&policy, None)
        .supported()
        .alive()
        .revoked(false)
        .for_signing()
        .next()
        .ok_or_else(|| {
            anyhow!(
                "'{spec}' has no usable secret signing key (it may be a \
                 public key, expired, or revoked)."
            )
        })?
        .key()
        .clone();

    let key = if key.has_unencrypted_secret() {
        key
    } else {
        let password = password.ok_or_else(|| {
            anyhow!(
                "The signing key '{spec}' is encrypted; set \
                 {SIGNING_PASSWORD_ENV} to its passphrase."
            )
        })?;
        key.decrypt_secret(&password.to_string().into())
            .map_err(|_| {
                anyhow!("Wrong passphrase for the signing key '{spec}'.")
            })?
    };
    key.into_keypair()
}

/// Normalizes `identifier` to a compact upper-case fingerprint if it is a full
/// v4 (40 hex characters) or v6 (64 hex characters) fingerprint, optionally
/// written in space-separated groups. Returns `None` otherwise.
pub fn normalize_full_fingerprint(identifier: &str) -> Option<String> {
    let compact: String =
        identifier.chars().filter(|c| !c.is_whitespace()).collect();
    if matches!(compact.len(), 40 | 64)
        && compact.chars().all(|c| c.is_ascii_hexdigit())
    {
        Some(compact.to_ascii_uppercase())
    } else {
        None
    }
}

/// Resolves a list of names or fingerprints to PGP certificates from the local
/// keyring.
///
/// Each identifier must either be the exact name of a stored key or a *full*
/// primary-key fingerprint (40 or 64 hex characters, compared
/// case-insensitively; spaces between groups are ignored). Short key IDs and
/// fingerprint prefixes are deliberately not accepted, because they can be
/// collided by an attacker-generated key.
///
/// # Errors
///
/// Returns an error if any of the trusted keys are not found in the local
/// keyring.
pub fn get_certs_by_name_or_fingerprint(
    identifiers: &[String]
) -> Result<Vec<Cert>> {
    let all_keys = get_all_local_keys_info()?;
    let mut found_certs = Vec::new();

    for identifier in identifiers {
        let wanted_fingerprint = normalize_full_fingerprint(identifier);
        let mut found = false;
        for key_info in &all_keys {
            let fingerprint_matches =
                wanted_fingerprint.as_deref().is_some_and(|wanted| {
                    key_info
                        .cert
                        .fingerprint()
                        .to_hex()
                        .eq_ignore_ascii_case(wanted)
                });
            if key_info.name == *identifier || fingerprint_matches {
                found_certs.push(key_info.cert.clone());
                found = true;
                break;
            }
        }
        if !found {
            return Err(anyhow!(
                "Trusted key '{identifier}' not found in Zoi's PGP keyring. \
                 Trusted keys must be referenced by their exact stored name \
                 or by their full 40/64-character fingerprint."
            ));
        }
    }
    Ok(found_certs)
}

/// Verifies a detached PGP signature for a file against a set of trusted
/// certificates.
///
/// Returns `Ok(())` if at least one trusted certificate successfully verifies
/// the signature.
///
/// # Errors
///
/// Returns an error if the file cannot be read or no valid signature is found.
pub fn verify_detached_signature_multi_key(
    data_path: &Path,
    signature_path: &Path,
    trusted_certs: Vec<Cert>
) -> Result<()> {
    let policy = &StandardPolicy::new();
    let signature = fs::read(signature_path)?;

    let helper = MultiCertHelper::new(trusted_certs, false);

    let mut verifier = DetachedVerifierBuilder::from_bytes(&signature)?
        .with_policy(policy, None, helper)?;

    verifier.verify_reader(fs::File::open(data_path)?)?;

    Ok(())
}

/// Verifies a detached signature over a file against trusted certificates,
/// for Zoi's own chain of trust: packages, registry snapshots and registry
/// commits.
///
/// Unlike [`verify_detached_signature_multi_key`], this applies
/// [`post_quantum_required`]: when the policy asks for it, only a valid
/// post-quantum signature counts. Signatures of upstream sources checked by
/// package definitions do not go through here.
///
/// Returns the fingerprints of the certificates that signed it.
///
/// # Errors
///
/// Returns an error if a file cannot be read or no acceptable signature is
/// found.
pub fn verify_trusted_signature(
    data_path: &Path,
    signature_path: &Path,
    trusted_certs: Vec<Cert>
) -> Result<Vec<String>> {
    let policy = &StandardPolicy::new();
    let signature = fs::read(signature_path)?;
    let helper = MultiCertHelper::new(trusted_certs, post_quantum_required()?);
    let mut verifier = DetachedVerifierBuilder::from_bytes(&signature)?
        .with_policy(policy, None, helper)?;
    // Read piece by piece: an archive can be larger than the memory, and
    // several are checked at once.
    verifier.verify_reader(fs::File::open(data_path)?)?;
    Ok(verifier.into_helper().signers)
}

/// Like [`verify_trusted_signature`], for data and a signature in memory.
///
/// # Errors
///
/// Returns an error if no acceptable signature is found.
pub fn verify_trusted_signature_bytes(
    data: &[u8],
    signature: &[u8],
    trusted_certs: Vec<Cert>
) -> Result<Vec<String>> {
    verify_signature_bytes_with_policy(
        data,
        signature,
        trusted_certs,
        post_quantum_required()?
    )
}

/// Verifies a detached signature over `data` against `trusted_certs`,
/// accepting only a post-quantum signature when `require_post_quantum` is
/// set. Returns the fingerprints of the certificates that signed it.
///
/// # Errors
///
/// Returns an error if no acceptable signature is found.
pub fn verify_signature_bytes_with_policy(
    data: &[u8],
    signature: &[u8],
    trusted_certs: Vec<Cert>,
    require_post_quantum: bool
) -> Result<Vec<String>> {
    let policy = &StandardPolicy::new();
    let helper = MultiCertHelper::new(trusted_certs, require_post_quantum);
    let mut verifier = DetachedVerifierBuilder::from_bytes(signature)?
        .with_policy(policy, None, helper)?;
    verifier.verify_bytes(data)?;
    Ok(verifier.into_helper().signers)
}

/// What [`check_detached`] found out about a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureCheck {
    /// It is good, and by the key asked for.
    Good,
    /// It is wrong: the data was changed, it is by another key, or it is no
    /// signature at all. Carries why.
    Wrong(String),
    /// This build has no code for the key's algorithm, so it says nothing
    /// about the signature. Carries the algorithm.
    CannotCheck(String)
}

/// Checks a detached signature over `data` by `cert`, and tells a wrong
/// signature apart from one this build cannot check (a post-quantum one with
/// an older OpenSSL).
///
/// Whether it can be checked goes by the algorithm of `cert`, which the
/// caller trusts, never by what the signature says of itself: a signature
/// must not be able to have itself skipped. With `require_post_quantum` only
/// a post-quantum signature counts.
#[must_use]
pub fn check_detached(
    data: &[u8],
    signature: &[u8],
    cert: &Cert,
    require_post_quantum: bool
) -> SignatureCheck {
    check_detached_with(data, signature, cert, require_post_quantum, |algo| {
        algo.is_supported()
    })
}

/// [`check_detached`], with `supported` saying which algorithms there is
/// code for.
fn check_detached_with(
    data: &[u8],
    signature: &[u8],
    cert: &Cert,
    require_post_quantum: bool,
    supported: impl Fn(sequoia_openpgp::types::PublicKeyAlgorithm) -> bool
) -> SignatureCheck {
    use sequoia_openpgp::{Packet, PacketPile};

    let is_signature = PacketPile::from_bytes(signature).is_ok_and(|pile| {
        pile.children().next().is_some()
            && pile.children().all(|p| matches!(p, Packet::Signature(_)))
    });
    if !is_signature {
        return SignatureCheck::Wrong("it is not a PGP signature".to_string());
    }
    // Without code for the primary key's algorithm nothing binds the
    // signing keys to it either.
    let algorithm = cert.primary_key().key().pk_algo();
    if !supported(algorithm) {
        return SignatureCheck::CannotCheck(algorithm.to_string());
    }
    match verify_signature_bytes_with_policy(
        data,
        signature,
        vec![cert.clone()],
        require_post_quantum
    ) {
        Ok(_) => SignatureCheck::Good,
        Err(e) => SignatureCheck::Wrong(format!("{e:#}"))
    }
}

/// Returns the certificate built into the Zoi binary whose primary key has
/// the full fingerprint `fingerprint`, if there is one.
#[must_use]
pub fn builtin_cert_by_fingerprint(fingerprint: &str) -> Option<Cert> {
    let wanted = normalize_full_fingerprint(fingerprint)?;
    BUILTIN_KEYS.iter().find_map(|(_, bytes)| {
        Cert::from_bytes(bytes)
            .ok()
            .filter(|cert| cert.fingerprint().to_hex() == wanted)
    })
}

/// A reader made `Sync` by a lock, for Sequoia's streaming verifier, which
/// asks for `Send + Sync` readers (decompressors are only `Send`).
struct LockedReader<R>(std::sync::Mutex<R>);

impl<R: std::io::Read> std::io::Read for LockedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read(buf)
    }
}

/// Verifies a detached signature over everything `data` yields against
/// `certs`, streaming (the data can be larger than memory). One good
/// signature from any of the certificates is enough.
///
/// For upstream sources checked by recipes: Sequoia's standard policy
/// applies (never relaxed), but not [`post_quantum_required`], which is
/// about Zoi's own chain of trust. On failure, the error says why the
/// policy rejected a key or the signature when that is the cause (see
/// [`explain_policy_rejection`]).
///
/// # Errors
///
/// Returns an error if the signature cannot be parsed, reading the data
/// fails, or no good signature from the certificates is found.
pub fn verify_detached_reader<R: std::io::Read + Send>(
    data: R,
    signature: &[u8],
    certs: &[Cert]
) -> Result<()> {
    let policy = &StandardPolicy::new();
    let helper = MultiCertHelper::new(certs.to_vec(), false);
    let result = DetachedVerifierBuilder::from_bytes(signature)
        .and_then(|builder| builder.with_policy(policy, None, helper))
        .and_then(|mut verifier| {
            verifier.verify_reader(LockedReader(std::sync::Mutex::new(data)))
        });
    result.map_err(|e| match explain_policy_rejection(certs, signature) {
        Some(why) => anyhow!("{e}: {why}"),
        None => e
    })
}

/// Whether `cert` had a signing key Sequoia's standard policy accepts at
/// some point: at one of its self-signatures' creation times (the moments
/// its validity can change).
///
/// A signature is verified at the time it was made, so a key that has
/// expired since still verifies signatures made while it was valid. A check
/// without the signature cannot tell when it was made; this tells it whether
/// any signature could verify at all.
#[must_use]
pub fn ever_valid_for_signing(cert: &Cert) -> bool {
    let policy = StandardPolicy::new();
    let mut times = std::iter::once(cert.primary_key().key().creation_time())
        .chain(
            cert.primary_key()
                .self_signatures()
                .chain(cert.userids().flat_map(|u| u.self_signatures()))
                .chain(cert.keys().subkeys().flat_map(|k| k.self_signatures()))
                .filter_map(|sig| sig.signature_creation_time())
        );
    times.any(|time| {
        cert.with_policy(&policy, Some(time)).is_ok_and(|valid| {
            valid
                .keys()
                .for_signing()
                .alive()
                .revoked(false)
                .next()
                .is_some()
        })
    })
}

/// Says why Sequoia's standard policy rejects one of `certs` or the
/// `signature` (typically SHA-1: a key whose self-signatures bind it with
/// SHA-1, or a signature made with SHA-1), or `None` when the policy has
/// nothing against them.
#[must_use]
pub fn explain_policy_rejection(
    certs: &[Cert],
    signature: &[u8]
) -> Option<String> {
    use sequoia_openpgp::Packet;
    use sequoia_openpgp::policy::Policy;
    use sequoia_openpgp::types::HashAlgorithm;

    let policy = StandardPolicy::new();
    let mut reasons = Vec::new();

    if let Ok(packets) = sequoia_openpgp::PacketPile::from_bytes(signature) {
        for packet in packets.descendants() {
            if let Packet::Signature(sig) = packet
                && let Err(e) = policy.signature(
                    sig,
                    sequoia_openpgp::policy::HashAlgoSecurity::default()
                )
            {
                reasons.push(format!(
                    "the signature uses {} ({e})",
                    sig.hash_algo()
                ));
            }
        }
    }

    for cert in certs {
        let fpr = cert.fingerprint().to_hex();
        let sha1_bound = cert
            .primary_key()
            .self_signatures()
            .chain(cert.userids().flat_map(|u| u.self_signatures()))
            .chain(cert.keys().subkeys().flat_map(|k| k.self_signatures()))
            .any(|sig| sig.hash_algo() == HashAlgorithm::SHA1);
        match cert.with_policy(&policy, None) {
            Err(e) => reasons.push(format!(
                "key {fpr} is not valid under the policy ({e:#}){}",
                if sha1_bound {
                    "; it is bound with SHA-1 self-signatures"
                } else {
                    ""
                }
            )),
            Ok(valid) => {
                let signing_keys =
                    valid.keys().for_signing().alive().revoked(false).count();
                if signing_keys == 0 {
                    reasons.push(format!(
                        "key {fpr} has no signing key the policy accepts{}",
                        if sha1_bound {
                            " (its subkeys are bound with SHA-1)"
                        } else {
                            ""
                        }
                    ));
                }
            }
        }
    }

    if reasons.is_empty() {
        None
    } else {
        Some(format!(
            "{}. Zoi verifies with Sequoia's standard policy and never \
             relaxes it",
            reasons.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use sequoia_openpgp::cert::CertBuilder;

    use super::*;

    /// A signature over `data` by `cert`, which holds its secret keys.
    fn sign(cert: &Cert, data: &[u8]) -> Vec<u8> {
        use sequoia_openpgp::serialize::SerializeInto as _;
        let mut file = tempfile::NamedTempFile::new().expect("a file");
        std::io::Write::write_all(
            &mut file,
            &cert.as_tsk().armored().to_vec().expect("the key")
        )
        .expect("the key is written");
        let key = file.path().to_str().expect("a path").to_string();
        sign_reader(&mut &*data, &key, None, false).expect("signed")
    }

    #[test]
    fn a_wrong_signature_is_not_one_that_cannot_be_checked() {
        let key = || {
            CertBuilder::new()
                .add_signing_subkey()
                .generate()
                .expect("key")
                .0
        };
        let (ours, other) = (key(), key());
        let good = sign(&ours, b"data");
        let check = |data: &[u8], signature: &[u8]| {
            check_detached(data, signature, &ours, false)
        };
        assert_eq!(check(b"data", &good), SignatureCheck::Good);
        for (data, signature) in [
            (&b"changed"[..], good.clone()),
            (b"data", sign(&other, b"data")),
            (b"data", b"<html>not found</html>".to_vec()),
            (b"data", Vec::new()),
            (b"data", good.iter().take(good.len() / 2).copied().collect())
        ] {
            assert!(matches!(
                check(data, &signature),
                SignatureCheck::Wrong(_)
            ));
        }
        // A classical signature does not pass for a post-quantum one.
        assert!(matches!(
            check_detached(b"data", &good, &ours, true),
            SignatureCheck::Wrong(_)
        ));
    }

    #[test]
    fn only_the_trusted_key_says_whether_it_can_be_checked() {
        let (ours, _) = CertBuilder::new()
            .add_signing_subkey()
            .generate()
            .expect("key");
        let good = sign(&ours, b"data");
        assert!(matches!(
            check_detached_with(b"data", &good, &ours, false, |_| false),
            SignatureCheck::CannotCheck(_)
        ));
        // What is no signature stays wrong, whatever the build can do.
        assert!(matches!(
            check_detached_with(b"data", b"junk", &ours, false, |_| false),
            SignatureCheck::Wrong(_)
        ));
    }

    #[test]
    fn a_fetched_key_must_be_the_one_asked_for() {
        /// A new key.
        fn key() -> Cert {
            CertBuilder::new().generate().expect("key").0
        }
        let wanted = key();
        let fingerprint = wanted.fingerprint().to_hex();
        check_fingerprint(&wanted, &fingerprint).expect("the same key");
        check_fingerprint(&wanted, &fingerprint.to_lowercase())
            .expect("in lower case");
        assert!(check_fingerprint(&key(), &fingerprint).is_err());
        assert!(check_fingerprint(&wanted, "0123ABCD").is_err());
    }
}
