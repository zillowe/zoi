//! Removing what interrupted installs and old versions left in the store.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use zoi_core::types::Scope;
use zoi_core::utils;
use zoi_resolver::local;

/// How long a directory in the system store must have been left alone. The
/// lock is each user's own, so another one may be installing there.
const SYSTEM_STORE_AGE: Duration = Duration::from_hours(24);

/// Finds the directories in the store of `scope` that belong to no installed
/// or kept version: version directories without an install manifest, and
/// the staging directories of installs that did not finish
/// (`.tmp-install-*`).
///
/// The version `latest` points at is never one, and anything that cannot be
/// read is left out, as is anything in the system store that changed within
/// a day. The store of a project that is reached through a link is left out as
/// a whole: the link may have come with the checkout, and the directories it
/// leads to are not Zoi's. Only meaningful while holding Zoi's lock, when no
/// other Zoi process can be installing.
///
/// # Errors
///
/// Returns an error if the location of the store cannot be determined.
pub fn find(scope: Scope) -> anyhow::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let store = local::get_store_base_dir(scope)?;
    if scope == Scope::Project
        && utils::has_link_below(&zoi_core::utils::current_dir()?, &store)
    {
        return Ok(found);
    }
    for package_dir in real_dirs(&store) {
        // Zoi's own directories (`.zoi-private`) are not packages.
        if name_of(&package_dir).starts_with('.') {
            continue;
        }
        let active = fs::canonicalize(package_dir.join("latest")).ok();
        for dir in real_dirs(&package_dir) {
            let name = name_of(&dir);
            let leftover = if name.starts_with('.') {
                name.starts_with(".tmp-install-")
            } else {
                name != "latest"
                    && name != "dependents"
                    && has_no_manifest(&dir)
                    && (active.is_none()
                        || fs::canonicalize(&dir).ok() != active)
            };
            if leftover && (scope != Scope::System || is_old(&dir)) {
                found.push(dir);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// The directories in `dir`, without links to directories.
fn real_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

/// Whether `dir` was last changed longer than [`SYSTEM_STORE_AGE`] ago.
fn is_old(dir: &Path) -> bool {
    fs::metadata(dir)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age > SYSTEM_STORE_AGE)
}

/// The file name of `path`.
fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Whether the version directory `dir` can be read and holds no install
/// manifest.
fn has_no_manifest(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok() && !crate::has_store_manifests(dir)
}

/// Removes `dir`, one of the directories [`find`] returned, and its package's
/// directory when nothing else is left in it.
///
/// # Errors
///
/// Returns an error if the directory cannot be removed.
pub fn remove(dir: &Path) -> std::io::Result<()> {
    fs::remove_dir_all(dir)?;
    let Some(package_dir) = dir.parent() else {
        return Ok(());
    };
    // A link to a version that is gone, and links of packages that needed
    // it, say nothing without a version.
    let only_links = fs::read_dir(package_dir).is_ok_and(|entries| {
        entries.flatten().all(|entry| {
            let name = entry.file_name();
            name == "latest"
                || name == "dependents"
                || name.to_string_lossy().starts_with(".latest-")
        })
    });
    if only_links && !package_dir.join("latest").exists() {
        fs::remove_dir_all(package_dir)?;
    }
    Ok(())
}

/// The size of the files below `dir`, for the summary.
#[must_use]
pub fn size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => size(&entry.path()),
            Ok(meta) if meta.is_file() => meta.len(),
            _ => 0
        })
        .sum()
}
