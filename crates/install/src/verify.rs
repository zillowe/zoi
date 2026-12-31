//! Integrity verification for installed packages and `.zpa` archives.
//!
//! Powers `zoi package verify`. Two modes of operation:
//! - Archive mode: streams a `.zpa` and checks every pooled file against the
//!   content-addressed pool manifest (size + SHA-256).
//! - Installed mode: compares what is on disk with what the install manifest
//!   recorded: the digest, mode, owner, group and capabilities of files, where
//!   links lead, and the directories. Files that the system writes anew only
//!   have to be there.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;
use tar::Archive;
use zoi_core::hash::{HashAlgorithm, calculate_file_hash};
use zoi_core::types::{FileAttributes, InstallManifest, InstalledAttributes};

use crate::attributes;

/// Verification status of a single installed file, link or directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    /// It is as it was installed.
    Ok,
    /// Its content differs from the recorded digest.
    Modified,
    /// Something else is in its place: a link where a file was, a link to
    /// another place, a file where a directory was.
    Replaced,
    /// Its mode, owner, group or capabilities differ from the recorded ones.
    Attributes,
    /// It no longer exists on disk.
    Missing,
    /// It could not be checked: nothing was recorded at install time, or it
    /// cannot be read.
    Unverified
}

impl VerifyStatus {
    /// Short human-readable tag used by the CLI output.
    #[must_use]
    pub fn as_tag(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Modified => "modified",
            Self::Replaced => "replaced",
            Self::Attributes => "attributes",
            Self::Missing => "missing",
            Self::Unverified => "unverified"
        }
    }
}

/// The verification result for a single installed file, link or directory.
#[derive(Debug, Clone, Serialize)]
pub struct FileStatus {
    /// The manifest path (placeholder form) of the file.
    pub path: String,
    /// The verification outcome.
    pub status: VerifyStatus,
    /// Whether it is a configuration file, which the user may change.
    pub config: bool,
    /// What differs, in words.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>
}

impl FileStatus {
    /// Whether the package is damaged by it. A configuration file with other
    /// content, another mode or owner, or something else in its place (a
    /// link, say) is no damage, a missing one is.
    ///
    /// What `zoi package verify` fails for and `zoi package restore` puts
    /// back.
    #[must_use]
    pub fn is_damage(&self) -> bool {
        match self.status {
            VerifyStatus::Ok | VerifyStatus::Unverified => false,
            VerifyStatus::Missing => true,
            VerifyStatus::Modified
            | VerifyStatus::Replaced
            | VerifyStatus::Attributes => !self.config
        }
    }
}

/// Result of verifying a package archive against its pooled manifest.
#[derive(Debug, Serialize)]
pub struct ArchiveReport {
    /// Path of the verified archive.
    pub archive: String,
    /// Whether an embedded `manifest.sig` signature entry is present.
    pub signed_embed: bool,
    /// What the embedded signature says against the local keyring:
    /// `absent`, `valid`, `unchecked` (signed by a key not in the keyring)
    /// or `invalid`.
    pub signature: String,
    /// The fingerprint of the key the embedded signature verified against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    /// Number of pooled files checked.
    pub checked: usize,
    /// Human-readable descriptions of every problem found.
    pub issues: Vec<String>,
    /// Whether the archive passed all checks.
    pub ok: bool
}

/// Verifies a `.zpa` archive's pool contents against its internal manifest.
///
/// # Errors
///
/// Returns an error if the archive cannot be opened or its manifest cannot
/// be parsed.
pub fn verify_archive(archive_path: &Path) -> Result<ArchiveReport> {
    let file = File::open(archive_path)?;
    let decoder = zstd::stream::read::Decoder::new(file)?;
    let mut archive = Archive::new(decoder);

    let mut manifest_json: Option<String> = None;
    let mut signed_embed = false;
    // Pool file name ("sha512-<hex>") to (size, hex digest) observed inside
    // the archive.
    let mut observed: BTreeMap<String, (u64, String)> = BTreeMap::new();

    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().to_string();
        let Some(file_name) = Path::new(&name)
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
        else {
            continue;
        };

        // Only the root manifest is the one installation reads; nested
        // copies are payload (or an attempt to confuse verification).
        let is_root_entry = matches!(
            crate::archive_trust::classify_entry(Path::new(&name)),
            Some((_, Some(_)))
        );
        if file_name == "manifest.json"
            && is_root_entry
            && manifest_json.is_none()
        {
            let mut json = String::new();
            entry.read_to_string(&mut json)?;
            manifest_json = Some(json);
            continue;
        }
        if file_name == "manifest.sig" {
            signed_embed = true;
            continue;
        }

        // Pool entries are named by their digest (`sha512-<hex>`, or
        // `sha256-<hex>` in archives built before).
        let Some((algo, _)) = zoi_core::hash::parse_digest(&file_name) else {
            continue;
        };
        // Only canonical top-level pool entries are content-addressed.
        // Reject nested paths like pool/subdir/<digest> because
        // installation reads only pool/<digest> and would reject the
        // archive if the canonical entry is missing.
        let trimmed = name.trim_start_matches("./");
        if trimmed != format!("pool/{file_name}") {
            continue;
        }
        let (len, hash) =
            zoi_core::hash::calculate_reader_hash(&mut entry, algo)?;
        observed.insert(file_name.clone(), (len, hash));
    }

    let manifest_json = manifest_json.ok_or_else(|| {
        anyhow!(
            "No manifest.json found in '{}' - not a pooled ZPA archive",
            archive_path.display()
        )
    })?;
    let manifest: zoi_core::types::PooledZpaManifest =
        serde_json::from_str(&manifest_json)?;

    let mut issues = Vec::new();
    let mut checked = 0usize;

    for (key, entry) in &manifest.pool {
        let (_, expected_hash) = zoi_core::hash::parse_digest(key)
            .ok_or_else(|| anyhow!("Unsupported pool hash format: {key}"))?;
        let Some((size, hash)) = observed.get(key) else {
            issues.push(format!("{key}: missing from archive"));
            continue;
        };
        checked += 1;
        if *size != entry.size {
            issues.push(format!(
                "{key}: size mismatch (manifest {}, archive {size})",
                entry.size
            ));
            continue;
        }
        if !hash.eq_ignore_ascii_case(expected_hash) {
            issues.push(format!("{key}: content hash mismatch"));
        }
    }

    // The pool only proves the files match the manifest; the manifest
    // itself is covered by the bundled definition's digest and the embedded
    // signature, both of which installation checks.
    let entries = crate::archive_trust::scan_archive(archive_path)?;
    let manifest_bytes = entries.manifest.as_deref().unwrap_or_default();
    let pkg_lua = entries.single_pkg_lua()?.map(|(_, bytes)| bytes);
    if let Err(e) =
        crate::archive_trust::check_pkg_lua_binding(manifest_bytes, pkg_lua)
    {
        issues.push(e.to_string());
    }
    let keyring = zoi_core::pgp::get_all_local_certs().unwrap_or_default();
    let (signature, signer) =
        match crate::archive_trust::check_embedded_signature(
            archive_path,
            &keyring
        )? {
            crate::archive_trust::EmbeddedSignature::Absent => ("absent", None),
            crate::archive_trust::EmbeddedSignature::Valid { signer } => {
                ("valid", Some(signer))
            }
            crate::archive_trust::EmbeddedSignature::Unchecked => {
                ("unchecked", None)
            }
            crate::archive_trust::EmbeddedSignature::Invalid(reason) => {
                if !issues.contains(&reason) {
                    issues.push(format!("embedded signature: {reason}"));
                }
                ("invalid", None)
            }
        };

    let ok = issues.is_empty();
    Ok(ArchiveReport {
        archive: archive_path.to_string_lossy().to_string(),
        signed_embed,
        signature: signature.to_string(),
        signer,
        checked,
        issues,
        ok
    })
}

/// The places of the running system that are not on the disk, or not the
/// package's any more: what is there changes at every start.
const VOLATILE: &[&str] = &[
    "${usrroot}/dev",
    "${usrroot}/proc",
    "${usrroot}/run",
    "${usrroot}/sys"
];

/// Whether `tracked` is one of the [`VOLATILE`] places or in one.
fn is_volatile(tracked: &str) -> bool {
    VOLATILE.iter().any(|place| {
        tracked
            .strip_prefix(place)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether another file system is mounted at the directory `path`: its mode
/// and owner are those of that one.
#[cfg_attr(not(unix), allow(unused_variables))]
fn is_mount_point(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let device = |path: &Path| fs::metadata(path).ok().map(|m| m.dev());
        path.parent()
            .is_some_and(|parent| device(parent) != device(path))
    }
    #[cfg(not(unix))]
    false
}

/// What a path is, for a message.
fn kind_of(meta: &fs::Metadata) -> &'static str {
    let kind = meta.file_type();
    if kind.is_symlink() {
        "a link"
    } else if kind.is_dir() {
        "a directory"
    } else if kind.is_file() {
        "a file"
    } else {
        "a special file"
    }
}

/// An installed package, and what was recorded about its files.
pub(crate) struct Installed<'a> {
    /// The manifest.
    manifest: &'a InstallManifest,
    /// Its version directory in the store.
    version_dir: PathBuf,
    /// The configuration files, on disk.
    configs: HashSet<PathBuf>
}

impl<'a> Installed<'a> {
    /// The one of `manifest`.
    ///
    /// # Errors
    ///
    /// Returns an error if the package store cannot be determined.
    pub(crate) fn of(manifest: &'a InstallManifest) -> Result<Self> {
        let version_dir = zoi_resolver::local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        )?;
        let mut installed = Self {
            manifest,
            version_dir,
            configs: HashSet::new()
        };
        for entry in manifest.backup.iter().flatten() {
            let entry = crate::pkg_install::normalize_backup_entry(entry);
            installed.configs.insert(installed.on_disk(&entry)?);
        }
        for database in crate::accounts::databases() {
            installed.configs.insert(installed.on_disk(database)?);
        }
        Ok(installed)
    }

    /// What was recorded of its files besides their content.
    pub(crate) fn given(&self) -> Option<&'a InstalledAttributes> {
        self.manifest.attributes.as_ref()
    }

    /// Where the file `tracked` of the manifest is.
    ///
    /// # Errors
    ///
    /// Returns an error if a directory of the user cannot be determined.
    pub(crate) fn on_disk(&self, tracked: &str) -> Result<PathBuf> {
        zoi_core::utils::expand_placeholders(
            tracked,
            &self.version_dir,
            self.manifest.scope
        )
        .map(PathBuf::from)
    }

    /// The files, links and directories to check: those that are tracked,
    /// and the directories the package has for itself.
    pub(crate) fn paths(&self) -> BTreeSet<&'a str> {
        let given = self.manifest.attributes.as_ref();
        self.manifest
            .installed_files
            .iter()
            .chain(given.iter().flat_map(|given| given.dirs.keys()))
            .chain(given.iter().flat_map(|given| given.links.keys()))
            .map(String::as_str)
            .filter(|tracked| !is_volatile(tracked))
            .collect()
    }

    /// The mode, owners and capabilities the file or directory `tracked` was
    /// given. `None` when they are not known, as of a shared directory.
    pub(crate) fn attributes(&self, tracked: &str) -> Option<FileAttributes> {
        let given = self.manifest.attributes.as_ref()?;
        if let Some(dir) = given.dirs.get(tracked) {
            return Some(dir.clone());
        }
        let is_file = self
            .manifest
            .file_digests
            .as_ref()
            .is_some_and(|digests| digests.contains_key(tracked));
        is_file.then(|| {
            given
                .files
                .get(tracked)
                .cloned()
                .unwrap_or_else(FileAttributes::plain)
        })
    }

    /// Checks what is at `tracked`, with its content only if `contents`.
    ///
    /// # Errors
    ///
    /// Returns an error if its place cannot be determined.
    pub(crate) fn check(
        &self,
        tracked: &str,
        contents: bool
    ) -> Result<FileStatus> {
        let path = self.on_disk(tracked)?;
        let (status, details) = self.compare(tracked, &path, contents);
        Ok(FileStatus {
            path: tracked.to_string(),
            status,
            config: self.configs.contains(&path),
            details
        })
    }

    /// Compares what is at `path` with what was recorded for `tracked`.
    fn compare(
        &self,
        tracked: &str,
        path: &Path,
        contents: bool
    ) -> (VerifyStatus, Vec<String>) {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::NotADirectory
                ) =>
            {
                return (VerifyStatus::Missing, Vec::new());
            }
            Err(e) => return (VerifyStatus::Unverified, vec![e.to_string()])
        };
        let replaced = |should: &str| {
            let is = match fs::read_link(path) {
                Ok(target) => format!("a link to {}", target.display()),
                Err(_) => kind_of(&meta).to_string()
            };
            (
                VerifyStatus::Replaced,
                vec![format!("is {is}, not {should}")]
            )
        };
        let given = self.manifest.attributes.as_ref();
        let differences = || {
            self.attributes(tracked).map_or_else(Vec::new, |wanted| {
                let owned = given.is_some_and(|given| given.owned);
                attributes::differences(path, &wanted, owned)
            })
        };
        let of_attributes = |details: Vec<String>| {
            if details.is_empty() {
                (VerifyStatus::Ok, details)
            } else {
                (VerifyStatus::Attributes, details)
            }
        };

        if let Some(target) = given.and_then(|given| given.links.get(tracked)) {
            return match fs::read_link(path) {
                Ok(now) if now == Path::new(target) => {
                    (VerifyStatus::Ok, Vec::new())
                }
                _ => replaced(&format!("a link to {target}"))
            };
        }
        if given.is_some_and(|given| given.dirs.contains_key(tracked)) {
            // The administrator may keep its content on another disk.
            if !path.is_dir() {
                return replaced("a directory");
            }
            if meta.is_symlink() || is_mount_point(path) {
                return (VerifyStatus::Ok, Vec::new());
            }
            return of_attributes(differences());
        }
        let digest = self
            .manifest
            .file_digests
            .as_ref()
            .and_then(|digests| digests.get(tracked));
        let Some(digest) = digest else {
            // A shared directory, or a link Zoi made itself. That it is there
            // is all that can be said.
            return if given.is_some() {
                (VerifyStatus::Ok, Vec::new())
            } else {
                (VerifyStatus::Unverified, Vec::new())
            };
        };
        if !meta.is_file() {
            return replaced("a file");
        }
        // The system writes it anew, unless the install could not even give
        // it what it should have.
        if given.is_some_and(|given| {
            given.regenerated.contains(tracked)
                && !given.unset.iter().any(|unset| unset == tracked)
        }) {
            return (VerifyStatus::Ok, Vec::new());
        }
        let mut details = differences();
        if !contents {
            return of_attributes(details);
        }
        // Digests are `sha512-<hex>`; older installs recorded `sha256-<hex>`
        // (or a bare SHA-256 hex digest).
        let (algo, expected) = zoi_core::hash::parse_digest(digest)
            .unwrap_or((HashAlgorithm::Sha256, digest.as_str()));
        match calculate_file_hash(path, algo) {
            Ok(actual) if actual.eq_ignore_ascii_case(expected) => {
                of_attributes(details)
            }
            Ok(_) => {
                details.insert(0, "content differs".to_string());
                (VerifyStatus::Modified, details)
            }
            // The other files can still be checked.
            Err(e) if details.is_empty() => {
                (VerifyStatus::Unverified, vec![format!("{e:#}")])
            }
            Err(_) => of_attributes(details)
        }
    }
}

/// The files, links and directories of an installed package that are not on
/// the disk any more, but for configuration files, which the administrator
/// may have deleted. Nothing is read, so that all packages can be looked at
/// within moments.
///
/// # Errors
///
/// Returns an error if the package store location cannot be determined.
pub fn missing(manifest: &InstallManifest) -> Result<Vec<PathBuf>> {
    let installed = Installed::of(manifest)?;
    // Most paths begin with one of a few placeholders.
    let mut roots: Vec<(&str, String)> = Vec::new();
    let mut missing = Vec::new();
    for tracked in installed.paths() {
        let path = match tracked.split_once('}') {
            Some((root, rest))
                if root.starts_with("${") && !rest.contains("${") =>
            {
                let known = roots.iter().find(|(name, _)| *name == root);
                let place = if let Some((_, place)) = known {
                    place.clone()
                } else {
                    let place = installed.on_disk(&format!("{root}}}"))?;
                    let place = place.to_string_lossy();
                    let place = place.trim_end_matches('/').to_string();
                    roots.push((root, place.clone()));
                    place
                };
                PathBuf::from(place + rest)
            }
            _ => installed.on_disk(tracked)?
        };
        let is_gone = fs::symlink_metadata(&path).is_err_and(|e| {
            matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
        });
        if is_gone && !installed.configs.contains(&path) {
            missing.push(path);
        }
    }
    Ok(missing)
}

/// Compares the files, links and directories of an installed package with
/// what was recorded at install time: what is there, its content, mode,
/// owner, group and capabilities.
///
/// # Errors
///
/// Returns an error if the package store location cannot be determined.
pub fn verify_installed(manifest: &InstallManifest) -> Result<Vec<FileStatus>> {
    let installed = Installed::of(manifest)?;
    installed
        .paths()
        .into_iter()
        .map(|tracked| installed.check(tracked, true))
        .collect()
}
