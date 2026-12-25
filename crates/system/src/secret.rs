use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use argon2::Argon2;
use argon2::password_hash::PasswordHasher;
use base64::Engine as _;
use base64::engine::general_purpose;
use rand::{Rng, rng};
use zoi_core::utils::get_user_state_dir;

/// Secret prefix.
const SECRET_PREFIX: &str = "ZOISEC:v1:";

/// The master key `sudo zoi system secret encrypt` uses, for `system.lua`.
const SYSTEM_KEY: &str = "/var/lib/zoi/state/master.key";

/// What to do about a secret no key fits.
const WRONG_KEY: &str = "It was encrypted on another machine or by another \
                         user: import that key with `zoi system secret \
                         import-key`, or encrypt the value again (with sudo \
                         for system.lua).";

/// The algorithms `zoi system secret hash` can hash a password with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HashAlgorithm {
    /// yescrypt (`$y$...`), the default: what Arch, Debian and Fedora use for
    /// new passwords, and the strongest hash libxcrypt (and so PAM, `login`,
    /// `su`, `sudo` and sshd) can verify.
    #[default]
    Yescrypt,
    /// Argon2id (`$argon2id$...`) in PHC string format. libxcrypt cannot
    /// verify it, so it does not work as a login password in `/etc/shadow`;
    /// it is for programs that check Argon2 themselves.
    Argon2
}

/// Generates a one-way password hash with the default algorithm (yescrypt),
/// in the form `/etc/shadow` and `users({...})` in system.lua expect.
///
/// # Errors
///
/// Returns an error if the hashing parameters are rejected.
pub fn hash_password(password: &str) -> Result<String> {
    hash_password_with(password, HashAlgorithm::default())
}

/// Generates a one-way password hash with `algorithm`, using a random salt
/// and the algorithm's recommended parameters (for yescrypt the same as
/// libxcrypt's default, `$y$j9T$...`).
///
/// # Errors
///
/// Returns an error if the hashing parameters are rejected.
pub fn hash_password_with(
    password: &str,
    algorithm: HashAlgorithm
) -> Result<String> {
    let hash = match algorithm {
        HashAlgorithm::Yescrypt => yescrypt::Yescrypt::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.as_str().to_string()),
        HashAlgorithm::Argon2 => Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    };
    hash.map_err(|e| anyhow!("Failed to hash password: {e}"))
}

/// The file with this user's master key.
fn master_key_path() -> Result<PathBuf> {
    Ok(get_user_state_dir()?.join("master.key"))
}

/// The master key at `path`, or `None` when there is no such file.
fn read_key(path: &Path) -> Result<Option<[u8; 32]>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read {}", path.display()));
        }
    };
    let key = <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
        anyhow!("Invalid master key length at {}", path.display())
    })?;
    Ok(Some(key))
}

/// Retrieves or generates the local master key for two-way encryption.
fn get_master_key() -> Result<[u8; 32]> {
    let key_path = master_key_path()?;
    if let Some(key) = read_key(&key_path)? {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    rng().fill_bytes(&mut key);
    zoi_core::atomic::write(&key_path, key, 0o600)?;
    Ok(key)
}

/// The keys a secret may be encrypted with. Decrypting never makes one: a
/// new key fits no secret there is.
///
/// A system being built has a state directory of its own. The secrets in its
/// `system.lua` are encrypted on the machine that builds it, so that
/// machine's key counts too.
fn decryption_keys() -> Result<Vec<[u8; 32]>> {
    let mut keys = Vec::new();
    keys.extend(read_key(&master_key_path()?)?);
    if zoi_core::sysroot::get_sysroot().is_some() {
        // Only root can read it; anybody else has their own.
        keys.extend(read_key(Path::new(SYSTEM_KEY)).unwrap_or_default());
    }
    if keys.is_empty() {
        bail!(
            "There is no master key to decrypt this secret with. {WRONG_KEY}"
        );
    }
    Ok(keys)
}

/// The first name of the form `master.key.bak`, `master.key.bak.1`, ... that
/// is free next to `key_path`.
fn key_backup_path(key_path: &Path) -> PathBuf {
    let first = key_path.with_file_name("master.key.bak");
    if !first.exists() {
        return first;
    }
    (1u32..u32::MAX)
        .map(|n| key_path.with_file_name(format!("master.key.bak.{n}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

/// Exports the master key as a base64-encoded string.
///
/// # Errors
///
/// Returns an error if no master key has been generated yet, or if it
/// cannot be read.
pub fn export_master_key() -> Result<String> {
    let key = get_master_key()?;
    Ok(general_purpose::STANDARD.encode(key))
}

/// Imports a base64-encoded master key. Another key that is there is kept
/// as `master.key.bak`, since what it encrypted needs it.
///
/// # Errors
///
/// Returns an error if `encoded_key` is not valid base64, or if the key
/// file cannot be written.
pub fn import_master_key(encoded_key: &str) -> Result<()> {
    let key_bytes = general_purpose::STANDARD
        .decode(encoded_key)
        .map_err(|e| anyhow!("Failed to decode base64 key: {e}"))?;

    if key_bytes.len() != 32 {
        return Err(anyhow!("Invalid master key length. Expected 32 bytes."));
    }

    let key_path = master_key_path()?;
    match fs::read(&key_path) {
        Ok(old) if old == key_bytes => return Ok(()),
        Ok(old) => {
            let backup = key_backup_path(&key_path);
            zoi_core::atomic::write(&backup, old, 0o600)?;
            eprintln!(
                "Kept the old master key as {}: secrets encrypted with it \
                 need it.",
                backup.display()
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| {
                format!("Failed to read {}", key_path.display())
            });
        }
    }
    zoi_core::atomic::write(&key_path, key_bytes, 0o600)
}

/// Encrypts a string so only this Zoi installation can decrypt it.
///
/// # Errors
///
/// Returns an error if no master key has been generated yet, or if
/// encryption fails.
pub fn encrypt_secret(plaintext: &str) -> Result<String> {
    let key_bytes = get_master_key()?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes)?;

    let mut nonce_bytes = [0u8; 12];
    rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::try_from(&nonce_bytes[..])
        .map_err(|e| anyhow!("Invalid nonce: {e}"))?;

    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|e| anyhow!("Encryption failed: {e}"))?;

    let mut combined = Vec::new();
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    let encoded = general_purpose::STANDARD.encode(combined);
    Ok(format!("{SECRET_PREFIX}{encoded}"))
}

/// Decrypts a ZOISEC string. Returns the original plaintext or the input if
/// it's not a secret.
///
/// # Errors
///
/// Returns an error if the input carries the secret prefix but cannot be
/// decrypted, which means there is no master key or it is another one.
pub fn decrypt_secret(input: &str) -> Result<String> {
    if !input.starts_with(SECRET_PREFIX) {
        return Ok(input.to_string());
    }

    let encoded = &input[SECRET_PREFIX.len()..];
    let combined = general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| anyhow!("Failed to decode base64 secret: {e}"))?;

    if combined.len() < 12 {
        return Err(anyhow!("Invalid secret length"));
    }

    let (nonce_bytes, ciphertext) = combined.split_at(12);
    let nonce = Nonce::try_from(nonce_bytes)
        .map_err(|e| anyhow!("Invalid nonce in secret: {e}"))?;

    let mut plaintext_bytes = None;
    for key in decryption_keys()? {
        let cipher = Aes256Gcm::new_from_slice(&key)?;
        if let Ok(bytes) = cipher.decrypt(&nonce, ciphertext) {
            plaintext_bytes = Some(bytes);
            break;
        }
    }
    let plaintext_bytes = plaintext_bytes.ok_or_else(|| {
        anyhow!("The master key does not fit this secret. {WRONG_KEY}")
    })?;

    let plaintext = String::from_utf8(plaintext_bytes)?;
    Ok(plaintext)
}
