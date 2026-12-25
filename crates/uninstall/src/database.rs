//! Rebuilding the database of installed packages.
//!
//! It is only an index: which packages are installed, and with which files,
//! is in the manifests in the package store.

use std::path::PathBuf;

use anyhow::Context as _;
use zoi_db as db;
use zoi_resolver::local;

/// What [`rebuild`] did.
#[derive(Debug)]
pub struct Rebuilt {
    /// How many packages are in the database now.
    pub packages: usize,
    /// Where the previous database is, if it was damaged.
    pub damaged: Option<PathBuf>
}

/// Writes this user's database of installed packages anew, from the package
/// store. Only meaningful while holding Zoi's lock.
///
/// Packages of other projects than the one in the current directory stay in it
/// as they are, unless the database was damaged.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or the database
/// cannot be opened or written.
pub fn rebuild() -> anyhow::Result<Rebuilt> {
    // First, so that nothing is lost if this fails.
    let installed = local::get_installed_packages()?;
    let (conn, damaged) = db::open_or_replace("local")
        .context("The database of installed packages cannot be opened")?;
    db::clear_installed(&conn)?;
    for manifest in &installed {
        let version_dir = local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        )?;
        db::record_installed_package(
            &conn,
            &crate::load_stored_package(&version_dir, manifest),
            &manifest.registry_handle,
            manifest.scope,
            manifest.sub_package.as_deref(),
            &manifest.reason,
            &manifest.installed_files
        )
        .with_context(|| format!("Could not record '{}'", manifest.name))?;
    }
    Ok(Rebuilt {
        packages: installed.len(),
        damaged
    })
}
