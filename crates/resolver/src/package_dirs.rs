//! The directories packages bring, besides those in the package store.
//!
//! A package ships some for themselves (`dirs` of
//! [`InstalledAttributes`](zoi_core::types::InstalledAttributes)), and others
//! are made as its files are in them (`parents`). What was there before any
//! package is in neither, so removing a package leaves it alone.
//! An install finds out with [`made_by`] which of them another package made.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use zoi_core::types::{InstallManifest, Scope};
use zoi_core::utils;

use crate::local;

/// Why a package made a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// Something of it is in there.
    Above,
    /// It ships the directory itself, with a mode and an owner.
    Shipped
}

/// The directories the packages this process installs made, or are about to.
/// Packages are installed in parallel, and the store learns about one only
/// when it is done.
static MADE: Mutex<Option<HashMap<PathBuf, Why>>> = Mutex::new(None);

/// Locks [`MADE`]. Every change to it is one step.
fn lock_made() -> MutexGuard<'static, Option<HashMap<PathBuf, Why>>> {
    MADE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes that a package is about to make the directory `dir`, which is not
/// there.
pub fn note_made(dir: &Path, why: Why) {
    let real = utils::real_location(dir);
    let mut made = lock_made();
    let known = made.get_or_insert_default().entry(real).or_insert(why);
    *known = why.max(*known);
}

/// Removes the directory `dir` if it is empty, and tells whether it did.
/// Neither a mount point nor a link is removed.
pub fn remove_empty(dir: &Path) -> bool {
    let real = utils::real_location(dir);
    // Windows would remove a link.
    let is_removed = !dir.is_symlink() && std::fs::remove_dir(dir).is_ok();
    if is_removed && let Some(made) = lock_made().as_mut() {
        made.remove(&real);
    }
    is_removed
}

/// Why a package made the directory `dir`, which is there; `None` if no
/// package of `scope` did.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn made_by(dir: &Path, scope: Scope) -> Result<Option<Why>> {
    let real = utils::real_location(dir);
    let mut why = lock_made()
        .as_ref()
        .and_then(|made| made.get(&real).copied());
    let Some(name) = real.file_name().and_then(|name| name.to_str()) else {
        return Ok(why);
    };
    for manifest in local::installed_in_scope(scope)? {
        if why == Some(Why::Shipped) {
            break;
        }
        why = why.max(recorded_by(&manifest, name, &real));
    }
    Ok(why)
}

/// Why the package of `manifest` made the directory called `name` that is
/// really at `real` (see [`utils::real_location`]); `None` if it did not.
#[must_use]
pub fn recorded_by(
    manifest: &InstallManifest,
    name: &str,
    real: &Path
) -> Option<Why> {
    recorded(manifest)
        .filter(|(dir, _)| dir.rsplit('/').next() == Some(name))
        .filter(|(dir, _)| {
            utils::expand_placeholders(dir, Path::new(""), manifest.scope)
                .is_ok_and(|dir| utils::real_location(Path::new(&dir)) == real)
        })
        .map(|(_, why)| why)
        .max()
}

/// The directories outside the store that the package of `manifest` made, as
/// they are recorded.
pub fn recorded(
    manifest: &InstallManifest
) -> impl Iterator<Item = (&str, Why)> {
    let given = manifest.attributes.iter();
    given
        .flat_map(|given| {
            let shipped = given.dirs.keys().map(|dir| (dir, Why::Shipped));
            shipped.chain(given.parents.iter().map(|dir| (dir, Why::Above)))
        })
        .map(|(dir, why)| (dir.as_str(), why))
        .filter(|(dir, _)| !dir.starts_with("${pkgstore}"))
}

/// The directories the recorded path `tracked` is in, the nearest first,
/// without the root of the system or of the home directory.
pub fn above(tracked: &str) -> impl Iterator<Item = &str> {
    let parent = |path: &str| path.rfind('/');
    std::iter::successors(
        parent(tracked).and_then(|end| tracked.get(..end)),
        move |dir| parent(dir).and_then(|end| dir.get(..end))
    )
    .take_while(|dir| dir.contains('/'))
}

/// Whether the directory recorded as `tracked` is noted in `parents` when a
/// package makes it as something of it is in there.
///
/// Not those each system or home directory has, which stay when they are
/// empty, nor those below which every empty directory goes anyway (see
/// [`utils::remove_empty_package_dirs`]).
#[must_use]
pub fn is_noted(tracked: &str) -> bool {
    /// Those of a system.
    const SYSTEM: &[&str] = &[
        "bin",
        "boot",
        "dev",
        "etc",
        "home",
        "lib",
        "lib64",
        "media",
        "mnt",
        "opt",
        "proc",
        "root",
        "run",
        "sbin",
        "srv",
        "sys",
        "tmp",
        "usr",
        "usr/bin",
        "usr/games",
        "usr/local",
        "usr/sbin",
        "var",
        "var/cache",
        "var/lib",
        "var/log",
        "var/opt",
        "var/spool",
        "var/tmp"
    ];
    /// Those of a home directory.
    const HOME: &[&str] = &[
        ".cache",
        ".config",
        ".local",
        ".local/bin",
        ".local/share",
        ".local/state"
    ];
    if let Some(dir) = tracked.strip_prefix("${usrroot}/") {
        let goes_anyway = utils::PACKAGE_DIR_ROOTS
            .iter()
            .any(|root| Path::new(dir).starts_with(root));
        !goes_anyway && !SYSTEM.contains(&dir)
    } else if let Some(dir) = tracked.strip_prefix("${usrhome}/") {
        !HOME.contains(&dir)
    } else {
        !tracked.starts_with("${pkgstore}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directories_above_a_path() {
        let all = |path| above(path).collect::<Vec<_>>();
        assert_eq!(
            all("${usrroot}/etc/tool/conf.d"),
            ["${usrroot}/etc/tool", "${usrroot}/etc"]
        );
        assert_eq!(all("${usrroot}/etc"), Vec::<&str>::new());
        assert_eq!(all("/work/out/file"), ["/work/out", "/work"]);
    }

    #[test]
    fn the_layout_is_no_packages() {
        for dir in [
            "${usrroot}/etc",
            "${usrroot}/usr/share/tool",
            "${usrhome}/.config",
            "${pkgstore}/lib"
        ] {
            assert!(!is_noted(dir), "{dir}");
        }
        for dir in [
            "${usrroot}/etc/tool",
            "${usrroot}/usr/libexecs",
            "${usrhome}/.config/tool",
            "/work/out"
        ] {
            assert!(is_noted(dir), "{dir}");
        }
    }
}
