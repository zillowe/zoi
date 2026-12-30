//! Files an upgrade no longer installs.
//!
//! Installing a new build over an old one writes the new files and replaces
//! the install manifest; what only the old build shipped would stay behind,
//! untracked. [`remove_dropped`] removes those files once the new build is in
//! place, as pacman and apk do, and leaves alone what must not go: files the
//! new build installs under another spelling (`/usr/sbin/x` is `/usr/bin/x`
//! when `usr/sbin` links to `bin`), files another package owns, configuration
//! files the user changed, the package store and non-empty directories. Of the
//! directories, those the old build recorded go too when they are empty and
//! nobody has them any more.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use colored::Colorize;
use rusqlite::Connection;
use zoi_core::utils::real_location;
use zoi_core::{hash, types, utils};
use zoi_db as db;
use zoi_resolver::package_dirs;

/// The files this process installed, by the package they belong to (see
/// [`claim_files`]).
static CLAIMED: Mutex<Option<HashMap<String, Claim>>> = Mutex::new(None);

/// What a package claimed (see [`claim_files`]).
struct Claim {
    /// Where its files really are.
    files: HashSet<PathBuf>,
    /// The directories they are in.
    dirs: HashSet<PathBuf>
}

/// All directories the paths `files` are in.
fn dirs_of<'a>(
    files: impl IntoIterator<Item = &'a PathBuf>
) -> HashSet<PathBuf> {
    let mut dirs = HashSet::new();
    for file in files {
        for dir in file.ancestors().skip(1) {
            if dirs.contains(dir) {
                break;
            }
            dirs.insert(dir.to_path_buf());
        }
    }
    dirs
}

/// Names a package for [`claim_files`].
#[must_use]
pub fn claimant(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub_package: Option<&str>,
    scope: types::Scope
) -> String {
    let sub = sub_package.unwrap_or_default();
    format!("{scope:?} #{registry_handle}@{repo}/{name}:{sub}").to_lowercase()
}

/// Notes that `package` (see [`claimant`]) is about to install `files`, all
/// it has outside the package store.
///
/// Packages are installed in parallel, and the file database learns about
/// one only when it is done: a file that moved from one package to another
/// would look unowned to [`remove_dropped`] until then, and be deleted.
/// [`crate::file_conflicts::check_prepared`] claims the files of a whole
/// transaction before its first package is installed.
pub fn claim_files<'a>(
    package: String,
    files: impl IntoIterator<Item = &'a Path>
) {
    claim_real(package, files.into_iter().map(real_location).collect());
}

/// [`claim_files`] with the real places of the files (see [`real_location`]).
pub(crate) fn claim_real(package: String, files: HashSet<PathBuf>) {
    CLAIMED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .insert(
            package,
            Claim {
                dirs: dirs_of(&files),
                files
            }
        );
}

/// Takes back what the package of `manifest` claimed (see [`claim_files`]):
/// it is not installed any more.
pub(crate) fn unclaim(manifest: &types::InstallManifest) {
    if let Some(claimed) = CLAIMED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        claimed.remove(&claimant_of(manifest));
    }
}

/// The files the installed build `previous` has that other packages claimed
/// (see [`claim_files`]). The process that installs its new build has to know
/// them, if it is not this one.
#[must_use]
pub fn claimed_from(previous: &types::InstallManifest) -> Vec<PathBuf> {
    let own_name = claimant_of(previous);
    let claimed = CLAIMED.lock().unwrap_or_else(PoisonError::into_inner);
    let others: Vec<&Claim> = claimed
        .iter()
        .flatten()
        .filter(|(package, _)| **package != own_name)
        .map(|(_, claim)| claim)
        .collect();
    if others.is_empty() {
        return Vec::new();
    }
    previous
        .installed_files
        .iter()
        .filter(|tracked| !tracked.starts_with("${pkgstore}"))
        .filter_map(|tracked| {
            utils::expand_placeholders(tracked, Path::new(""), previous.scope)
                .ok()
        })
        .map(|path| real_location(Path::new(&path)))
        .filter(|path| others.iter().any(|other| other.files.contains(path)))
        .collect()
}

/// [`claimant`] of the package `manifest` records.
fn claimant_of(manifest: &types::InstallManifest) -> String {
    claimant(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref(),
        manifest.scope
    )
}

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
        || store.is_some_and(|store| expanded.starts_with(store))
}

/// Where the module trees of the kernels that are kept are copied to before an
/// update, relative to the system root (`zoi_system::kernel`'s
/// `RETENTION_DIR`): `<version>/modules`.
const KEPT_MODULES: &str = "var/lib/zoi/kernels";

/// Whether the file at `real` (see [`real_location`]) is a module of a kernel
/// that is kept: deleted here, it would be missing until the end of the
/// transaction puts it back, and a computer that starts meanwhile would have
/// that kernel without its drivers. Not when the new build, with its files at
/// `current`, has the same kernel.
fn is_kept_module(real: &Path, current: &HashSet<PathBuf>) -> bool {
    let root =
        zoi_core::sysroot::get_sysroot().unwrap_or_else(|| PathBuf::from("/"));
    let root = fs::canonicalize(&root).unwrap_or(root);
    let Ok(inside) = real.strip_prefix(&root) else {
        return false;
    };
    let modules = Path::new("usr/lib/modules");
    let mut parts = inside
        .strip_prefix(modules)
        .unwrap_or(Path::new(""))
        .components();
    let Some(version) = parts.next() else {
        return false;
    };
    let file = parts.as_path();
    // These say that a package's kernel is installed.
    if file.as_os_str().is_empty()
        || [Path::new("pkgbase"), Path::new("vmlinuz")].contains(&file)
    {
        return false;
    }
    let copy = root
        .join(KEPT_MODULES)
        .join(version)
        .join("modules")
        .join(file);
    let tree = root.join(modules).join(version);
    copy.symlink_metadata().is_ok_and(|meta| !meta.is_dir())
        && !current.iter().any(|file| file.starts_with(&tree))
}

/// Whether another installed package than that of `own` (`package_id` in
/// `conn`) has the directory `dir`, which is really at `real`, or a file
/// below it. An unanswered question keeps the directory.
fn others_have(
    own: &types::InstallManifest,
    dir: &Path,
    real: &Path,
    conn: &Connection,
    package_id: i64
) -> bool {
    let is_below = |tracked: &str| {
        db::has_file_below_besides(conn, tracked, &[package_id]).unwrap_or(true)
    };
    let root = zoi_core::sysroot::apply_sysroot(PathBuf::from("/"));
    let in_root = dir.strip_prefix(&root).ok().map(|dir| {
        utils::with_forward_slashes(&format!("${{usrroot}}/{}", dir.display()))
    });
    if in_root.is_some_and(|tracked| is_below(&tracked)) {
        return true;
    }
    let Some(name) = real.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let own_name = claimant_of(own);
    zoi_resolver::local::installed_in_scope(own.scope).map_or(
        true,
        |installed| {
            installed.iter().any(|other| {
                claimant_of(other) != own_name
                    && package_dirs::recorded_by(other, name, real).is_some()
            })
        }
    )
}

/// Removes the files `previous` (the manifest of the build being replaced)
/// installed and `current` (the new build's) does not, in `scope`.
///
/// A file stays when the new build installs the same file under another
/// path, when the file database (`conn`, already holding the new build's
/// rows for `package_id`) lists another owner, when another package installs
/// it in this run ([`claim_files`]), when it is a module of a kernel that is
/// kept, or when it is a configuration file (`backup`) whose content no longer
/// matches the digest recorded at install.
/// Directories are removed only when that leaves them empty, deepest first,
/// also those `previous` records (see [`package_dirs`]), unless another
/// package has them; a symlink to a directory is never removed.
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
    let mut locations = utils::RealLocations::default();
    // Where the new build's files really are, to recognise aliases.
    let current_real: HashSet<PathBuf> = current
        .installed_files
        .iter()
        .filter_map(|tracked| expand(tracked))
        .map(|path| locations.of(&path))
        .collect();
    let backups: HashSet<&str> = previous
        .backup
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();

    let own_name = claimant(
        &current.registry_handle,
        &current.repo,
        &current.name,
        current.sub_package.as_deref(),
        scope
    );
    // Held while files are removed: a package that claims one meanwhile
    // writes it after that.
    let claimed = CLAIMED.lock().unwrap_or_else(PoisonError::into_inner);
    let claimed_by_other = |path: &Path| {
        claimed.iter().flatten().any(|(package, claim)| {
            *package != own_name && claim.files.contains(path)
        })
    };

    let mut dirs = Vec::new();
    for tracked in &previous.installed_files {
        if still_installed.contains(tracked.as_str()) {
            continue;
        }
        let Some(path) = expand(tracked) else {
            continue;
        };
        let real = locations.of(&path);
        if in_package_store(tracked, &path, store.as_deref())
            || current_real.contains(&real)
            || claimed_by_other(&real)
            || (scope == types::Scope::System
                && is_kept_module(&real, &current_real))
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
    // Asked about the few that are empty.
    let current_dirs = OnceCell::new();
    let mut stays = |dir: &Path| {
        let real = locations.of(dir);
        let current_dirs = current_dirs.get_or_init(|| {
            let recorded = package_dirs::recorded(current)
                .filter_map(|(dir, _)| expand(dir))
                .map(|dir| real_location(&dir));
            let mut dirs = dirs_of(&current_real);
            dirs.extend(recorded);
            dirs
        });
        let is_claimed = || {
            claimed.iter().flatten().any(|(package, claim)| {
                *package != own_name && claim.dirs.contains(&real)
            })
        };
        current_dirs.contains(&real)
            || is_claimed()
            || others_have(previous, dir, &real, conn, package_id)
    };
    dirs.extend(
        package_dirs::recorded(previous).filter_map(|(dir, _)| expand(dir))
    );
    // Deepest first, so a parent is empty once its children are gone.
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        if utils::is_empty_dir(&dir)
            && !stays(&dir)
            && package_dirs::remove_empty(&dir)
        {
            result.removed.push(dir);
        }
    }
    // Then the directories no package listed that are empty now.
    for path in &result.removed {
        utils::remove_empty_package_dirs(path, &mut stays);
    }
    drop(claimed);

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
