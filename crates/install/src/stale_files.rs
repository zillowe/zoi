//! Files an upgrade no longer installs.
//!
//! Installing a new build over an old one writes the new files and replaces
//! the install manifest; what only the old build shipped would stay behind,
//! untracked. [`remove_dropped`] removes those files once the new build is in
//! place, as pacman and apk do, and leaves alone what must not go: files the
//! new build installs under another spelling (`/usr/sbin/x` is `/usr/bin/x`
//! when `usr/sbin` links to `bin`), files another package owns, configuration
//! files the user changed, the package store and non-empty directories.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use colored::Colorize;
use rusqlite::Connection;
use zoi_core::{hash, types, utils};
use zoi_db as db;

use crate::pkg_install::real_location;

/// What [`remove_dropped`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DroppedFiles {
    /// Files and links removed, and directories left empty by that.
    pub removed: Vec<PathBuf>,
    /// Changed configuration files kept in place.
    pub kept_config: Vec<PathBuf>
}

/// Whether `tracked` (a manifest path) lies in the package store, which the
/// store's own version directories manage.
fn in_package_store(
    tracked: &str,
    expanded: &Path,
    store: Option<&Path>
) -> bool {
    tracked.starts_with("${pkgstore}")
        || tracked.starts_with("data/")
        || store.is_some_and(|store| expanded.starts_with(store))
}

/// Removes the files `previous` (the manifest of the build being replaced)
/// installed and `current` (the new build's) does not, in `scope`.
///
/// A file stays when the new build installs the same file under another
/// path, when the file database (`conn`, already holding the new build's
/// rows for `package_id`) lists another owner, or when it is a configuration
/// file
/// (`backup`) whose content no longer matches the digest recorded at install.
/// Directories are removed only when that leaves them empty, deepest first;
/// a symlink to a directory is never removed.
pub fn remove_dropped(
    previous: &types::InstallManifest,
    current: &types::InstallManifest,
    scope: types::Scope,
    conn: &Connection,
    package_id: i64,
    quiet: bool
) -> DroppedFiles {
    let mut result = DroppedFiles::default();
    let still_installed: HashSet<&str> =
        current.installed_files.iter().map(String::as_str).collect();
    let store = zoi_resolver::local::get_store_base_dir(scope).ok();
    let expand = |tracked: &str| {
        utils::expand_placeholders(tracked, Path::new(""), scope)
            .ok()
            .map(PathBuf::from)
    };
    // Where the new build's files really are, to recognise aliases.
    let current_real: HashSet<PathBuf> = current
        .installed_files
        .iter()
        .filter_map(|tracked| expand(tracked))
        .map(|path| real_location(&path))
        .collect();
    let backups: HashSet<&str> = previous
        .backup
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();

    let mut dirs = Vec::new();
    for tracked in &previous.installed_files {
        if still_installed.contains(tracked.as_str()) {
            continue;
        }
        let Some(path) = expand(tracked) else {
            continue;
        };
        if in_package_store(tracked, &path, store.as_deref())
            || current_real.contains(&real_location(&path))
        {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        // An unanswered query keeps the file: better left than wrongly gone.
        if db::has_other_owners(conn, tracked, package_id).unwrap_or(true) {
            continue;
        }
        if meta.is_dir() {
            dirs.push(path);
            continue;
        }
        // A link to a directory (`usr/sbin -> bin`) is part of the layout.
        if meta.file_type().is_symlink() && path.is_dir() {
            continue;
        }
        if backups.contains(tracked.as_str()) && meta.is_file() {
            let recorded = previous
                .file_digests
                .as_ref()
                .and_then(|digests| digests.get(tracked));
            let unchanged = recorded.is_some_and(|digest| {
                hash::file_digest(&path).is_ok_and(|now| &now == digest)
            });
            if !unchanged {
                result.kept_config.push(path);
                continue;
            }
        }
        if fs::remove_file(&path).is_ok() {
            result.removed.push(path);
        }
    }

    // Deepest first, so a parent is empty once its children are gone.
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        if fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none())
            && fs::remove_dir(&dir).is_ok()
        {
            result.removed.push(dir);
        }
    }
    // Then the directories no package listed that are empty now.
    for path in &result.removed {
        utils::remove_empty_package_dirs(path);
    }

    if !quiet {
        if !result.removed.is_empty() {
            println!(
                "{} Removed {} file{} the new version no longer installs",
                "::".bold().blue(),
                result.removed.len(),
                if result.removed.len() == 1 { "" } else { "s" }
            );
        }
        for kept in &result.kept_config {
            println!(
                "{} Kept {}: changed, and no longer part of the package",
                "::".bold().yellow(),
                kept.display()
            );
        }
    }
    result
}

/// [`remove_dropped`] for an install that just replaced `previous` with
/// `current`, checked against the local file database. Without a previous
/// build or a database, nothing is removed.
pub fn remove_dropped_after_install(
    previous: Option<&types::InstallManifest>,
    current: &types::InstallManifest,
    quiet: bool
) -> DroppedFiles {
    let Some(previous) = previous else {
        return DroppedFiles::default();
    };
    let Ok(conn) = db::open_connection("local") else {
        return DroppedFiles::default();
    };
    // This package's own rows never count as another owner; before its first
    // indexing it has none.
    let package_id = db::get_package_id_scoped(
        &conn,
        &current.name,
        current.sub_package.as_deref(),
        &current.repo,
        &current.registry_handle,
        Some(current.scope)
    )
    .unwrap_or(-1);
    remove_dropped(previous, current, current.scope, &conn, package_id, quiet)
}
