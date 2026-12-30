//! `--archives DIR`: installing from an offline package set, a folder made
//! with `zoi sync --output` and `zoi download --deps` (see
//! [`zoi_sync::offline_set`]), or from a plain folder of archives.

use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Result, bail};
use colored::Colorize;
use zoi_sync::offline_set::{self, OpenedSet};

/// The package set opened for this process, if one is.
static ACTIVE: OnceLock<OpenedSet> = OnceLock::new();

/// The package set `--archives` opened, if it named one.
pub fn active() -> Option<&'static OpenedSet> {
    ACTIVE.get()
}

/// Installs from `dir` for the rest of the process: Zoi goes offline, the
/// archives there are looked for first, and, when `dir` is a package set,
/// its registries are verified and used as the package database (see
/// [`offline_set::open`]).
///
/// # Errors
///
/// Returns an error if `dir` holds no archives or its set does not verify.
pub fn activate(dir: &Path) -> Result<()> {
    zoi_core::offline::set_offline(true);
    let archives = offline_set::archives_dir(dir);
    if !archives.is_dir() {
        bail!(
            "{} is neither an offline package set nor a folder of archives",
            dir.display()
        );
    }
    let mut dirs = zoi_core::pkgdir::get_pkg_dirs();
    dirs.retain(|d| d != &archives);
    dirs.insert(0, archives);
    zoi_core::pkgdir::set_pkg_dirs(dirs);
    if !offline_set::is_set(dir) {
        eprintln!(
            "{} Installing offline with the archives in {} and this machine's \
             package database.",
            "::".bold().blue(),
            dir.display()
        );
        return Ok(());
    }
    eprintln!(
        "{} Opening the offline package set at {}...",
        "::".bold().blue(),
        dir.display()
    );
    let opened = offline_set::open(dir, false)?;
    zoi_core::utils::set_db_dir_override(Some(opened.db_root.clone()));
    let registries = opened.manifest.registries.len();
    // One without authorities was used as it is, and warned about.
    let is_verified = opened.verified == registries;
    eprintln!(
        "{} {} {registries} registr{}; installing offline from {}.",
        "::".bold().green(),
        if is_verified { "Verified" } else { "Opened" },
        if registries == 1 { "y" } else { "ies" },
        opened.archives.display()
    );
    let _ = ACTIVE.set(opened);
    Ok(())
}
