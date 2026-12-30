//! Offline package sets: a registry database and package archives in one
//! folder, prepared on any machine with Zoi and installed from later
//! without a network.
//!
//! A set is a directory laid out as:
//!
//! ```text
//! <set>/
//!   zoi-offline.json   the manifest (Manifest): its registries and archives
//!   db/                a Zoi database: per registry its tree (<handle>/), its
//!                      index (<handle>.db) and, for a .zrepo registry, the
//!                      snapshot (<handle>.zrepo) with its signature
//!                      (<handle>.zrepo.sig)
//!   keys/              the registries' public keys (<name>.asc)
//!   archives/          package archives (.zpa) with their .sig sidecars
//! ```
//!
//! `zoi sync --output <set>` writes `db/`, `keys/` and the manifest
//! ([`crate::sync_to_dir`]) without touching the machine's own databases,
//! keyring or configuration; `zoi download --deps --db <set>` adds
//! `archives/`. Opening a set ([`open`]), as `--archives <set>` does, never
//! trusts what is on the stick as such: each registry's snapshot is checked
//! against the signature of its authorities (the ones this machine has
//! configured for it, which for Zoidberg are built into Zoi), or its Git
//! tree's signed head is, and only then is it unpacked into a working
//! database of this machine. A verified registry's index is made again from
//! that tree; the set's own, which must belong to the snapshot, only adds
//! the files, sizes and hashes of the archives, which no signature covers
//! online either. Each archive is then verified by its signature as an
//! online install verifies it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use colored::Colorize;
use serde::{Deserialize, Serialize};
use zoi_core::work_dir::WorkDir;
use zoi_core::{config, pgp, types, utils as core_utils};
use zoi_db as db;

use crate::zrepo;

/// The manifest's file name.
pub const MANIFEST_FILE: &str = "zoi-offline.json";

/// The database directory inside a set.
pub const DB_DIR: &str = "db";

/// The keyring directory inside a set.
pub const KEYS_DIR: &str = "keys";

/// The archives directory inside a set.
pub const ARCHIVES_DIR: &str = "archives";

/// The manifest format this Zoi writes and reads.
pub const FORMAT: u32 = 1;

/// How a registry in a set was synced, so how it is verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    /// A `.zrepo` snapshot with its detached signature.
    Zrepo,
    /// A Git clone, whose head commit is signed.
    Git,
    /// A local directory: nothing to verify.
    Local
}

/// A registry in a set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRegistry {
    /// Its handle (`zoidberg`).
    pub handle: String,
    /// Its URL, as configured where the set was made.
    pub url: String,
    /// It was the default registry there.
    #[serde(default)]
    pub default: bool,
    /// How it was synced.
    pub transport: Transport,
    /// Its authorities there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorities: Option<Vec<String>>,
    /// Its signing keys pinned there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_keys: Option<Vec<String>>,
    /// The SHA-512 of its `.zrepo` snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_sha512: Option<String>
}

/// What a set holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The manifest format ([`FORMAT`]).
    pub format: u32,
    /// The Zoi version that made it.
    #[serde(default)]
    pub zoi_version: String,
    /// The platform its archives are for (`linux-amd64`).
    #[serde(default)]
    pub platform: String,
    /// The registries in `db/`.
    #[serde(default)]
    pub registries: Vec<SetRegistry>,
    /// What `zoi download` was asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// The archive files in `archives/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<String>
}

impl Manifest {
    /// An empty manifest for this Zoi and platform.
    #[must_use]
    pub fn new() -> Self {
        Self {
            format: FORMAT,
            zoi_version: env!("CARGO_PKG_VERSION").to_string(),
            platform: core_utils::get_platform().unwrap_or_default(),
            registries: Vec::new(),
            packages: Vec::new(),
            archives: Vec::new()
        }
    }
}

impl Default for Manifest {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `dir` is a package set (it has a manifest).
#[must_use]
pub fn is_set(dir: &Path) -> bool {
    dir.join(MANIFEST_FILE).is_file()
}

/// The directory archives are looked for in: `<dir>/archives` when `dir` is
/// a set (or has one), else `dir` itself, a plain folder of archives.
#[must_use]
pub fn archives_dir(dir: &Path) -> PathBuf {
    let inside = dir.join(ARCHIVES_DIR);
    if is_set(dir) || inside.is_dir() {
        inside
    } else {
        dir.to_path_buf()
    }
}

/// Reads the manifest of the set at `dir`.
///
/// # Errors
///
/// Returns an error if it is missing, unreadable, or from a newer Zoi.
pub fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?;
    let manifest: Manifest = serde_json::from_str(&text)
        .with_context(|| format!("parsing {}", path.display()))?;
    if manifest.format > FORMAT {
        bail!(
            "{} was made by a newer Zoi (format {}; this one reads {FORMAT}): \
             update Zoi, or make the set again with this one",
            path.display(),
            manifest.format
        );
    }
    Ok(manifest)
}

/// Writes `manifest` into the set at `dir`.
///
/// # Errors
///
/// Returns an error if it cannot be written.
pub fn write_manifest(dir: &Path, manifest: &Manifest) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(MANIFEST_FILE);
    fs::write(&path, serde_json::to_string_pretty(manifest)? + "\n")
        .with_context(|| format!("writing {}", path.display()))
}

/// How registry `handle` was synced into `db_root`, as a set records it.
#[must_use]
pub fn transport_of(db_root: &Path, handle: &str) -> Transport {
    let tree = db_root.join(handle);
    // A clone first: a snapshot can be left from before the registry was
    // synced with Git.
    if tree.join(".git").exists() {
        Transport::Git
    } else if zrepo::base_artifact_path(db_root, handle).is_file() {
        Transport::Zrepo
    } else {
        Transport::Local
    }
}

/// A set opened for use: its verified database copied into this machine.
#[derive(Debug, Clone)]
pub struct OpenedSet {
    /// The set's directory.
    pub root: PathBuf,
    /// The working database: verified copies of the set's registries.
    pub db_root: PathBuf,
    /// Keeps the working database until the last copy of this is dropped.
    _work: Arc<WorkDir>,
    /// How many of its registries were verified by a signature.
    pub verified: usize,
    /// Where its archives are.
    pub archives: PathBuf,
    /// Its manifest.
    pub manifest: Manifest
}

/// The trust this machine gives a registry of a set: the authorities and
/// signing keys it has configured for it, else (a registry it does not
/// have) the ones the set recorded, which is only as trustworthy as the
/// set itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    /// Keys the registry's snapshot or commits must be signed by.
    pub authorities: Vec<String>,
    /// Keys its archives may also be signed by.
    pub signing_keys: Vec<String>,
    /// Whether this machine has the registry configured.
    pub configured: bool
}

/// The trust `config` gives `registry` of a set (see [`Trust`]).
#[must_use]
pub fn trust_for(config: &types::Config, registry: &SetRegistry) -> Trust {
    let configured = config
        .default_registry
        .iter()
        .chain(config.added_registries.iter())
        .find(|r| r.url == registry.url || r.handle == registry.handle);
    match configured {
        Some(reg) => Trust {
            authorities: reg.authorities.clone().unwrap_or_default(),
            signing_keys: reg
                .signing_keys
                .clone()
                .or_else(|| registry.signing_keys.clone())
                .unwrap_or_default(),
            configured: true
        },
        None => Trust {
            authorities: registry.authorities.clone().unwrap_or_default(),
            signing_keys: registry.signing_keys.clone().unwrap_or_default(),
            configured: false
        }
    }
}

/// Whether the key whose primary fingerprint is `fingerprint` is one of
/// `identifiers` (fingerprints; names are never matched, as a file on the
/// stick can be named anything).
#[must_use]
pub fn is_trusted_fingerprint(
    fingerprint: &str,
    identifiers: &[String]
) -> bool {
    identifiers.iter().any(|id| {
        pgp::normalize_full_fingerprint(id)
            .is_some_and(|f| f.eq_ignore_ascii_case(fingerprint))
    })
}

/// Imports the keys of the set at `dir` whose fingerprints `trust` lists
/// into this machine's keyring. Returns the names imported.
fn import_trusted_keys(dir: &Path, trust: &Trust) -> Vec<String> {
    let identifiers: Vec<String> = trust
        .authorities
        .iter()
        .chain(trust.signing_keys.iter())
        .cloned()
        .collect();
    let mut imported = Vec::new();
    let Ok(entries) = fs::read_dir(dir.join(KEYS_DIR)) else {
        return imported;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "asc") {
            continue;
        }
        let Some(name) =
            path.file_stem().map(|s| s.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(cert) = <pgp::sequoia_openpgp::Cert as pgp::sequoia_openpgp::parse::Parse<_>>::from_bytes(&bytes) else {
            continue;
        };
        if !is_trusted_fingerprint(&cert.fingerprint().to_hex(), &identifiers) {
            continue;
        }
        match pgp::add_key_from_bytes(&bytes, &name, true) {
            Ok(()) => imported.push(name),
            Err(e) => eprintln!(
                "{} Key '{name}' of the package set was not imported: {e}",
                "Warning:".yellow()
            )
        }
    }
    imported
}

/// Imports into the current keyring the keys of the set at `dir` that this
/// machine trusts its registries by (see [`trust_for`]): again into a
/// target's keyring, once a sysroot is set. Returns the names imported.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read.
pub fn import_keys(dir: &Path, manifest: &Manifest) -> Result<Vec<String>> {
    let config = config::read_config()?;
    Ok(manifest
        .registries
        .iter()
        .flat_map(|registry| {
            import_trusted_keys(dir, &trust_for(&config, registry))
        })
        .collect())
}

/// How many bytes the file of `size` bytes takes on a disk.
fn on_disk(size: u64) -> u64 {
    /// What file systems allocate at least.
    const BLOCK: u64 = 4096;
    size.div_ceil(BLOCK).saturating_mul(BLOCK)
}

/// How many bytes the files under `dir`, or `dir` if it is a file, take on
/// a disk.
fn size_of(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| on_disk(metadata.len().max(1)))
        .sum()
}

/// How many bytes the files in the archive `tar` take on a disk.
fn unpacked_size(tar: &[u8]) -> Result<u64> {
    let mut size = 0_u64;
    for entry in tar::Archive::new(tar).entries()? {
        size = size.saturating_add(on_disk(entry?.size().max(1)));
    }
    Ok(size)
}

/// Makes sure that there is room in `work` for `size` bytes of registry
/// `handle` and for its index, before anything of it is written: a disk that
/// fills up on the way is a problem for everything else that runs too.
fn check_space(
    set_db: &Path,
    work: &Path,
    handle: &str,
    size: u64
) -> Result<()> {
    /// The index is copied, made again, and that goes through a log.
    const COPIES: u64 = 4;
    let index = ["db", "db-wal"]
        .iter()
        .map(|suffix| size_of(&set_db.join(format!("{handle}.{suffix}"))))
        .sum::<u64>()
        .saturating_mul(COPIES);
    zoi_core::space::check(
        work,
        size.saturating_add(index),
        &format!("to unpack registry '{handle}' of the package set")
    )
}

/// Copies registry `handle`'s index (and its SQLite journal) from `from`
/// into `to`.
fn copy_index(from: &Path, to: &Path, handle: &str) -> Result<()> {
    for suffix in ["db", "db-wal"] {
        let source = from.join(format!("{handle}.{suffix}"));
        if source.is_file() {
            fs::copy(&source, to.join(format!("{handle}.{suffix}")))
                .with_context(|| format!("copying {}", source.display()))?;
        }
    }
    if !to.join(format!("{handle}.db")).is_file() {
        bail!("the package set has no index for registry '{handle}'");
    }
    Ok(())
}

/// Makes the index of registry `handle` in `work` from its verified tree
/// there. The set's own index in `set_db` is on the stick for anyone to
/// change, so only what it recorded about the archives is taken from it.
fn rebuild_index(
    set_db: &Path,
    work: &Path,
    handle: &str,
    verbose: bool
) -> Result<()> {
    let copy = tempfile::Builder::new()
        .prefix(".set-index")
        .tempdir_in(work)?;
    copy_index(set_db, copy.path(), handle)?;
    let recorded = {
        let conn = db::open_connection_in(copy.path(), handle)?;
        db::load_index_cache(&conn).unwrap_or_default()
    };
    db::close_cached_connections();
    // A new file, not the set's: a database can hold more than its rows.
    let index = work.join(format!("{handle}.db"));
    if index.exists() {
        fs::remove_file(&index)?;
    }
    crate::remove_journal(&index);
    crate::refresh_registry_db(
        handle,
        &work.join(handle),
        work,
        &crate::IndexSource::Recorded(&recorded),
        verbose,
        None
    )?;
    Ok(())
}

/// Copies the Git registry at `from` (in a set) to `tree`, verifies its head
/// against `authorities` and checks that out. The set's working tree and
/// Git configuration are left behind: the signature says nothing about them.
fn open_signed_clone(
    from: &Path,
    tree: &Path,
    authorities: &[String],
    verbose: bool
) -> Result<()> {
    let source = from.join(".git");
    if !source.is_dir() || source.is_symlink() {
        bail!("it is not a Git clone");
    }
    let git_dir = tree.join(".git");
    fs::create_dir_all(&git_dir)?;
    for file in ["HEAD", "packed-refs", "shallow"] {
        let path = source.join(file);
        if path.is_file() {
            fs::copy(&path, git_dir.join(file))?;
        }
    }
    for dir in ["objects", "refs"] {
        core_utils::copy_dir_all(&source.join(dir), &git_dir.join(dir))?;
    }
    // Would point Git at objects outside the set.
    let alternates = git_dir.join("objects/info/alternates");
    if alternates.exists() {
        fs::remove_file(&alternates)?;
    }
    fs::write(
        git_dir.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n"
    )?;
    crate::verify_registry_signature(tree, authorities, verbose)?;
    let repo = git2::Repository::open(tree)?;
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout))?;
    Ok(())
}

/// The name of what [`open`] makes of the set at `dir`, for the next process:
/// it tells the files it is made from, whom this machine trusts for them,
/// this Zoi, and this start of the system (see [`WorkDir::keep`]). `None` if
/// a later change could go unnoticed, as the files are too new.
fn name_of(
    dir: &Path,
    manifest: &Manifest,
    trusts: &[Trust]
) -> Option<String> {
    use std::fmt::Write as _;

    /// A change of a file soon after another may leave its time the same,
    /// also where the filesystem only counts in steps of two seconds.
    const SETTLED: std::time::Duration = std::time::Duration::from_secs(3);

    let settled = std::time::SystemTime::now().checked_sub(SETTLED)?;
    let mut all = format!(
        "{}\n{}\n{}\n{}\n",
        env!("CARGO_PKG_VERSION"),
        zoi_core::work_dir::boot_id()?,
        dir.canonicalize().ok()?.display(),
        serde_json::to_string(manifest).ok()?
    );
    for trust in trusts {
        writeln!(all, "{:?} {:?}", trust.authorities, trust.signing_keys)
            .ok()?;
    }
    let files = walkdir::WalkDir::new(dir.join(DB_DIR)).sort_by_file_name();
    for entry in files {
        let entry = entry.ok()?;
        let metadata = fs::symlink_metadata(entry.path()).ok()?;
        let modified = metadata.modified().ok()?;
        if modified > settled {
            return None;
        }
        write!(
            all,
            "{} {:?} {} {modified:?}",
            entry.path().display(),
            metadata.file_type(),
            metadata.len()
        )
        .ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            // Set by the system whenever the file changes.
            let changed = std::time::Duration::new(
                u64::try_from(metadata.ctime()).ok()?,
                u32::try_from(metadata.ctime_nsec()).ok()?
            );
            if std::time::UNIX_EPOCH + changed > settled {
                return None;
            }
            write!(all, " {} {} {changed:?}", metadata.dev(), metadata.ino())
                .ok()?;
        }
        all.push('\n');
    }
    let digest = zoi_core::hash::bytes_digest(all.as_bytes());
    let hex = digest.rsplit(['-', ':']).next()?;
    hex.get(..32).map(ToString::to_string)
}

/// Verifies registry `registry` in `work`, which [`open`] made of the set at
/// `dir` before, by the keys that are trusted now.
fn verify_again(
    dir: &Path,
    work: &Path,
    registry: &SetRegistry,
    trust: &Trust,
    verbose: bool
) -> Result<()> {
    let handle = &registry.handle;
    match registry.transport {
        _ if trust.authorities.is_empty() => {
            warn_unverified(registry);
            Ok(())
        }
        Transport::Zrepo => {
            let set = zrepo::base_artifact_path(&dir.join(DB_DIR), handle);
            let certs =
                pgp::get_certs_by_name_or_fingerprint(&trust.authorities)?;
            pgp::verify_trusted_signature(
                &zrepo::base_artifact_path(work, handle),
                &zrepo::signature_path(&set),
                certs
            )?;
            Ok(())
        }
        Transport::Git => crate::verify_registry_signature(
            &work.join(handle),
            &trust.authorities,
            verbose
        ),
        Transport::Local => bail!("it has no signature")
    }
}

/// Warns that `registry` of a set is used although nobody signed it.
fn warn_unverified(registry: &SetRegistry) {
    let handle = &registry.handle;
    let what = match registry.transport {
        Transport::Zrepo => {
            "has no authorities: its snapshot in the package set is"
        }
        Transport::Git => "has no authorities: its tree in the package set is",
        Transport::Local => "of the package set is a local directory: it is"
    };
    eprintln!(
        "{} Registry '{handle}' {what} used unverified.",
        "Warning:".yellow()
    );
}

/// Verifies and copies registry `registry` of the set at `dir` into the
/// working database `work`, with `trust`.
fn open_registry(
    dir: &Path,
    work: &Path,
    registry: &SetRegistry,
    trust: &Trust,
    verbose: bool
) -> Result<()> {
    let handle = &registry.handle;
    core_utils::validate_registry_handle(handle)
        .map_err(|e| anyhow!("Registry '{handle}' of the package set: {e}"))?;
    let set_db = dir.join(DB_DIR);
    let tree = work.join(handle);
    match registry.transport {
        Transport::Zrepo => {
            let snapshot = zrepo::base_artifact_path(&set_db, handle);
            let bytes = fs::read(&snapshot)
                .with_context(|| format!("reading {}", snapshot.display()))?;
            if trust.authorities.is_empty() {
                warn_unverified(registry);
            } else {
                let signature = zrepo::signature_path(&snapshot);
                if !signature.is_file() {
                    bail!(
                        "The snapshot of registry '{handle}' in the package \
                         set has no signature ({}); make the set again with \
                         'zoi sync --output'",
                        signature.display()
                    );
                }
                let certs =
                    pgp::get_certs_by_name_or_fingerprint(&trust.authorities)?;
                pgp::verify_trusted_signature(&snapshot, &signature, certs)
                    .with_context(|| {
                        format!(
                            "The snapshot of registry '{handle}' in the \
                             package set does not verify against its \
                             authorities"
                        )
                    })?;
                if verbose {
                    println!("Snapshot of '{handle}' verified.");
                }
            }
            let hash = zrepo::hash_bytes(&bytes);
            if registry
                .snapshot_sha512
                .as_deref()
                .is_some_and(|recorded| !recorded.eq_ignore_ascii_case(&hash))
            {
                bail!(
                    "The snapshot of registry '{handle}' is not the one the \
                     package set's manifest records"
                );
            }
            let tar =
                zbsdiff::zdelta::zstd_decompress(&bytes).map_err(|e| {
                    anyhow!(
                        "The snapshot of registry '{handle}' is damaged: {e}"
                    )
                })?;
            let size = unpacked_size(&tar)?
                .saturating_add(on_disk(bytes.len() as u64));
            check_space(&set_db, work, handle, size)?;
            zrepo::extract_tar(&tar, &tree)?;
            fs::copy(&snapshot, zrepo::base_artifact_path(work, handle))?;
            copy_index(&set_db, work, handle)?;
            // The index must be the one built from this snapshot.
            let conn = db::open_connection_in(work, handle)?;
            let indexed = db::get_meta(&conn, zrepo::ZREPO_HASH_META_KEY)
                .ok()
                .flatten();
            drop(conn);
            db::close_cached_connections();
            if indexed.as_deref() != Some(hash.as_str()) {
                bail!(
                    "The index of registry '{handle}' in the package set was \
                     not built from its snapshot; make the set again with \
                     'zoi sync --output'"
                );
            }
            if !trust.authorities.is_empty() {
                rebuild_index(&set_db, work, handle, verbose)?;
            }
        }
        Transport::Git => {
            check_space(&set_db, work, handle, size_of(&set_db.join(handle)))?;
            if trust.authorities.is_empty() {
                core_utils::copy_dir_all(&set_db.join(handle), &tree)?;
                copy_index(&set_db, work, handle)?;
                warn_unverified(registry);
            } else {
                open_signed_clone(
                    &set_db.join(handle),
                    &tree,
                    &trust.authorities,
                    verbose
                )
                .with_context(|| {
                    format!(
                        "Registry '{handle}' in the package set does not \
                         verify"
                    )
                })?;
                rebuild_index(&set_db, work, handle, verbose)?;
            }
        }
        Transport::Local => {
            if !trust.authorities.is_empty() {
                bail!(
                    "Registry '{handle}' in the package set is a plain \
                     directory without a signature, but the registry has \
                     trusted authorities; make the set again with 'zoi sync \
                     --output'"
                );
            }
            check_space(&set_db, work, handle, size_of(&set_db.join(handle)))?;
            warn_unverified(registry);
            core_utils::copy_dir_all(&set_db.join(handle), &tree)?;
            copy_index(&set_db, work, handle)?;
        }
    }
    Ok(())
}

/// Opens the set at `dir`: imports the keys this machine trusts its
/// registries' signatures by, verifies each registry and copies it into a
/// working database (see the module documentation).
///
/// That database is kept in the cache for the next command that opens the
/// same set, until the system is restarted. The signatures are verified
/// again then.
///
/// # Errors
///
/// Returns an error if the set cannot be read or a registry does not
/// verify.
pub fn open(dir: &Path, verbose: bool) -> Result<OpenedSet> {
    let manifest = read_manifest(dir)?;
    let platform = core_utils::get_platform().unwrap_or_default();
    if !manifest.platform.is_empty() && manifest.platform != platform {
        bail!(
            "The package set at {} is for {}, and this machine is {platform}",
            dir.display(),
            manifest.platform
        );
    }
    let config = config::read_config()?;
    let trusts: Vec<Trust> = manifest
        .registries
        .iter()
        .map(|registry| trust_for(&config, registry))
        .collect();
    let registries = || manifest.registries.iter().zip(&trusts);
    for (registry, trust) in registries() {
        if !trust.configured {
            eprintln!(
                "{} Registry '{}' ({}) of the package set is not configured \
                 here: the keys the set recorded for it are trusted.",
                "Warning:".yellow(),
                registry.handle,
                registry.url
            );
        }
        let imported = import_trusted_keys(dir, trust);
        if verbose && !imported.is_empty() {
            println!("Imported keys: {}", imported.join(", "));
        }
    }

    let parent = zoi_core::cache::offline_sets_dir()?;
    let name = name_of(dir, &manifest, &trusts);
    let kept = name
        .as_deref()
        .and_then(|name| WorkDir::open_kept(&parent, name))
        .filter(|work| {
            // If not, what is wrong is said when all is opened again.
            registries().all(|(registry, trust)| {
                verify_again(dir, work.path(), registry, trust, verbose).is_ok()
            })
        });
    let work = if let Some(kept) = kept {
        kept
    } else {
        // Each process has its own while it fills it: another one may
        // install from the same set.
        let work = WorkDir::create(&parent)?;
        for (registry, trust) in registries() {
            open_registry(dir, work.path(), registry, trust, verbose)
                .map_err(|e| zoi_core::space::explain(e, work.path()))?;
        }
        db::close_cached_connections();
        // Unless the set was changed meanwhile.
        match name {
            Some(name)
                if name_of(dir, &manifest, &trusts).as_ref() == Some(&name) =>
            {
                work.keep(&name)
            }
            _ => work
        }
    };
    let verified = trusts.iter().filter(|t| !t.authorities.is_empty()).count();
    Ok(OpenedSet {
        root: dir.to_path_buf(),
        db_root: work.path().to_path_buf(),
        _work: Arc::new(work),
        verified,
        archives: archives_dir(dir),
        manifest
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry as a set records it.
    fn set_registry(url: &str) -> SetRegistry {
        SetRegistry {
            handle: "zoidberg".to_string(),
            url: url.to_string(),
            default: true,
            transport: Transport::Zrepo,
            authorities: Some(vec!["FROM-THE-SET".to_string()]),
            signing_keys: Some(vec!["SET-SIGNER".to_string()]),
            snapshot_sha512: None
        }
    }

    #[test]
    fn a_configured_registry_keeps_this_machines_authorities() {
        let config = types::Config {
            default_registry: Some(types::Registry {
                handle: "zoidberg".to_string(),
                url: "https://example.invalid/repo.yaml".to_string(),
                authorities: Some(vec!["BUILT-IN".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let trust = trust_for(
            &config,
            &set_registry("https://example.invalid/repo.yaml")
        );
        assert!(trust.configured);
        assert_eq!(trust.authorities, ["BUILT-IN"]);
        // No signing keys pinned here: the set's are taken.
        assert_eq!(trust.signing_keys, ["SET-SIGNER"]);
        let unknown = trust_for(
            &types::Config::default(),
            &set_registry("https://other.invalid/repo.yaml")
        );
        assert!(!unknown.configured);
        assert_eq!(unknown.authorities, ["FROM-THE-SET"]);
    }

    #[test]
    fn keys_are_matched_by_fingerprint_only() {
        let fingerprint = "0123456789ABCDEF0123456789ABCDEF01234567";
        assert!(is_trusted_fingerprint(
            fingerprint,
            &[
                "0123 4567 89AB CDEF 0123  4567 89AB CDEF 0123 4567"
                    .to_string()
            ]
        ));
        assert!(is_trusted_fingerprint(
            fingerprint,
            &[fingerprint.to_lowercase()]
        ));
        assert!(!is_trusted_fingerprint(
            fingerprint,
            &["Zillowe".to_string()]
        ));
    }

    #[test]
    fn manifests_round_trip_and_newer_ones_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut manifest = Manifest::new();
        manifest.registries.push(set_registry("u"));
        manifest
            .archives
            .push("a-1.0-1-linux-amd64.zpa".to_string());
        write_manifest(dir.path(), &manifest).expect("write");
        assert!(is_set(dir.path()));
        assert_eq!(read_manifest(dir.path()).expect("read"), manifest);
        assert_eq!(archives_dir(dir.path()), dir.path().join(ARCHIVES_DIR));
        manifest.format = FORMAT + 1;
        write_manifest(dir.path(), &manifest).expect("write");
        let error = read_manifest(dir.path()).expect_err("newer");
        assert!(error.to_string().contains("newer Zoi"), "{error}");
        // A plain folder of archives is its own archives directory.
        let plain = tempfile::tempdir().expect("tempdir");
        assert_eq!(archives_dir(plain.path()), plain.path());
    }

    /// A small file takes a whole block, which adds up in a registry of
    /// thousands of recipes.
    #[test]
    fn the_space_of_small_files_is_counted() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a"), "x").expect("write");
        fs::write(dir.path().join("b"), vec![0; 5000]).expect("write");
        assert!(size_of(dir.path()) >= 3 * 4096);
        let mut tar = tar::Builder::new(Vec::new());
        tar.append_dir_all(".", dir.path()).expect("tar");
        let tar = tar.into_inner().expect("tar");
        assert!(unpacked_size(&tar).expect("size") >= 3 * 4096);
        let error = check_space(dir.path(), dir.path(), "r", u64::MAX)
            .expect_err("nothing has that much");
        assert_eq!(
            zoi_core::progress::Code::of(&error),
            Some(zoi_core::progress::Code::NoSpace)
        );
    }

    #[test]
    fn transports_are_told_apart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("a/.git")).expect("git");
        fs::create_dir_all(root.join("b")).expect("tree");
        fs::write(root.join("b.zrepo"), "x").expect("snapshot");
        fs::create_dir_all(root.join("c")).expect("local");
        assert_eq!(transport_of(root, "a"), Transport::Git);
        assert_eq!(transport_of(root, "b"), Transport::Zrepo);
        assert_eq!(transport_of(root, "c"), Transport::Local);
    }
}
