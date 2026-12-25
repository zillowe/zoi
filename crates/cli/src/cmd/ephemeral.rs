//! Packages of finished `zoi exec` and `zoi shell -p` sessions, kept for a
//! while so that running them again does not install them again.
//!
//! While a session uses a package, it is in the store like any other. When
//! the last session using it ends, its version directory moves to a
//! directory of its own in the user's store ([`DIR_NAME`]), with a record
//! next to it, and back when a session wants the same build again. So
//! nothing that looks through the store (shims, `zoi downgrade`) takes a
//! package that is only kept for an installed one.
//!
//! The record is written after the directory moved in and removed before it
//! moves out: a directory without one is rubbish, whenever Zoi was stopped.
//! Everything here needs the store lock.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::pkg::install::installer::SignatureRules;
use crate::pkg::install::plan::InstallAction;
use crate::pkg::install::resolver::InstallNode;
use crate::pkg::{db, local, types};

/// The directory in the user's store. Its name starts with a dot, as nothing
/// there is an installed package.
const DIR_NAME: &str = ".zoi_ephemeral";

/// How long a package nothing uses is kept.
const MAX_AGE: Duration = Duration::from_hours(7 * 24);

/// A link to a shell completion, and the file it leads to.
pub type CompletionLink = (PathBuf, PathBuf);

/// A package, or a sub-package of one, in a kept directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// The sub-package, if it is one.
    pub sub_package: Option<String>,
    /// The digest the registry's index had for its archive: another one
    /// means the same version was built again.
    pub archive_hash: Option<String>,
    /// Which signatures were asked for when it was installed.
    #[serde(default)]
    pub signatures: SignatureRules
}

impl Part {
    /// Whether this one, which was kept, is what installing `wanted` now
    /// would give.
    fn can_be(&self, wanted: &Self) -> bool {
        self.sub_package == wanted.sub_package
            && self.archive_hash == wanted.archive_hash
            && self.signatures.satisfy(&wanted.signatures)
    }
}

/// What is known about a kept directory.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    /// When a session last used it, in seconds since the Unix epoch.
    last_used: u64,
    /// What was installed into it.
    parts: Vec<Part>,
    /// The links to its completions, which only exist during a session.
    links: Vec<CompletionLink>
}

/// `node` as a [`Part`], when it can be kept after `action` installed it.
///
/// Not a package built here or from a local file, whose recipe can change
/// without a new version, nor one with hooks, which run for each install,
/// nor private libraries, which are not in a directory of their own.
#[must_use]
pub fn part_of(node: &InstallNode, action: &InstallAction) -> Option<Part> {
    if !matches!(action, InstallAction::DownloadAndInstall(_))
        || node.registry_handle == "local"
        || node.pkg.hooks.is_some()
        || node.pkg.install_private
        || zoi_core::sysroot::get_sysroot().is_some()
    {
        return None;
    }
    let archive_hash = db::get_package_hash_from_db(
        &node.registry_handle,
        &node.pkg.name,
        node.sub_package.as_deref(),
        &node.pkg.repo
    )
    .ok()
    .flatten();
    Some(Part {
        sub_package: node.sub_package.clone(),
        archive_hash,
        signatures: SignatureRules::current(&node.registry_handle).ok()?
    })
}

/// Where packages are kept.
fn root() -> Result<PathBuf> {
    Ok(local::get_store_base_dir(types::Scope::User)?.join(DIR_NAME))
}

/// The name a store version directory is kept under: its version and its
/// package's directory, which has the package's unique ID.
pub(super) fn name_of(version_dir: &Path) -> String {
    version_dir
        .iter()
        .rev()
        .take(2)
        .map(OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join("@")
}

/// The time now, in seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// The path of the record of the kept directory `name`.
fn record_path(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.json"))
}

/// The record of the kept directory `name`, if it has a usable one.
fn read_record(root: &Path, name: &str) -> Option<Record> {
    let content = fs::read(record_path(root, name)).ok()?;
    serde_json::from_slice(&content).ok()
}

/// Removes the kept directory `name` and its record.
fn discard(root: &Path, name: &str) -> std::io::Result<()> {
    let _ = fs::remove_file(record_path(root, name));
    match fs::remove_dir_all(root.join(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(())
    }
}

/// Moves the kept build of `version_dir` back into the store, when it has
/// all of `wanted`. Returns the links to its completions, which are not made
/// again, or `None` when it has to be installed.
#[must_use]
pub fn take(
    version_dir: &Path,
    wanted: &[Part]
) -> Option<Vec<CompletionLink>> {
    if fs::symlink_metadata(version_dir).is_ok() {
        return None;
    }
    let root = root().ok()?;
    let name = name_of(version_dir);
    let record = read_record(&root, &name)?;
    let kept = root.join(&name);
    let has = |part: &Part| record.parts.iter().any(|kept| kept.can_be(part));
    if !kept.is_dir() || !wanted.iter().all(has) {
        let _ = discard(&root, &name);
        return None;
    }
    fs::create_dir_all(version_dir.parent()?).ok()?;
    fs::remove_file(record_path(&root, &name)).ok()?;
    fs::rename(&kept, version_dir).ok()?;
    Some(record.links)
}

/// Moves `version_dir`, which no session uses any more, out of the store.
///
/// # Errors
///
/// Returns an error if it cannot be moved or recorded.
pub fn put(
    version_dir: &Path,
    parts: Vec<Part>,
    links: Vec<CompletionLink>
) -> Result<()> {
    let root = root()?;
    let name = name_of(version_dir);
    fs::create_dir_all(&root)?;
    discard(&root, &name)?;
    let record = serde_json::to_vec(&Record {
        last_used: now(),
        parts,
        links
    })?;
    fs::rename(version_dir, root.join(&name))?;
    let recorded =
        local::write_file_atomic(&record_path(&root, &name), &record);
    if recorded.is_err() {
        let _ = discard(&root, &name);
    }
    recorded
}

/// Removes what was not used for [`MAX_AGE`] and what has no record. A
/// directory that cannot be removed is tried again next time.
pub fn sweep() {
    let Ok(root) = root() else {
        return;
    };
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let fresh = read_record(&root, &name).is_some_and(|record| {
                now().saturating_sub(record.last_used) <= MAX_AGE.as_secs()
            });
            if !fresh {
                let _ = discard(&root, &name);
            }
        } else if name
            .strip_suffix(".json")
            .is_none_or(|name| !root.join(name).is_dir())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The directory packages are kept in, when there is one.
#[must_use]
pub fn kept_dir() -> Option<PathBuf> {
    root().ok().filter(|root| root.is_dir())
}

/// Removes all kept packages, or with `dry_run` only says so. Those a
/// session uses now are in the store, not here.
///
/// # Errors
///
/// Returns an error if the store lock is held for too long, or the directory
/// cannot be removed.
pub fn clear(dry_run: bool) -> Result<()> {
    let Some(dir) = kept_dir() else {
        return Ok(());
    };
    if dry_run {
        println!(
            "(Dry-run) Would remove packages kept from earlier runs: {}",
            dir.display()
        );
        return Ok(());
    }
    let _lock = crate::pkg::lock::acquire_lock()?;
    println!(
        "Removing packages kept from earlier runs: {}",
        dir.display()
    );
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(anyhow!("Failed to remove '{}': {e}", dir.display()))
        }
        _ => Ok(())
    }
}
