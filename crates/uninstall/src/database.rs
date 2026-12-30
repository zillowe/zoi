//! Rebuilding the database of installed packages.
//!
//! It is only an index: which packages are installed, and with which files,
//! is in the manifests in the package store.

use std::path::PathBuf;

use anyhow::Context as _;
use zoi_db as db;
use zoi_resolver::local;

/// What a damaged database takes with it, for people: the manifests of other
/// projects' packages are not where they are looked for.
pub const LOST: &str = "Packages of projects other than this one are recorded \
                        again when Zoi changes them there.";

/// What [`rebuild`] did.
#[derive(Debug)]
pub struct Rebuilt {
    /// How many packages are in the database now.
    pub packages: usize,
    /// Where the previous database is, if it was damaged.
    pub damaged: Option<PathBuf>
}

/// Makes this user's database of installed packages again if it is damaged,
/// or has none of the packages that are installed. `None` when it is fine.
/// Only meaningful while holding Zoi's lock. `begins` is called before it is
/// made, which can take a while.
///
/// # Errors
///
/// Returns an error in the cases of [`rebuild`]; a database that is only
/// empty then stays so, as Zoi works without it.
pub fn repair(begins: impl FnOnce()) -> anyhow::Result<Option<Rebuilt>> {
    match db::condition(&db::get_db_path("local")?) {
        db::Condition::Good => Ok(None),
        db::Condition::Damaged => {
            begins();
            rebuild().map(Some)
        }
        db::Condition::Empty => {
            if local::get_installed_packages()?.is_empty() {
                return Ok(None);
            }
            begins();
            Ok(rebuild().ok())
        }
    }
}

/// Writes this user's database of installed packages anew, from the package
/// store. Only meaningful while holding Zoi's lock.
///
/// Packages of other projects than the one in the current directory stay in it
/// as they are, unless the database was damaged.
///
/// # Errors
///
/// Returns an error if one of the installed packages cannot be read, or the
/// database cannot be opened or written.
pub fn rebuild() -> anyhow::Result<Rebuilt> {
    // First, so that nothing is lost if this fails. A package that cannot be
    // read would be missing from the new database.
    let _kept = local::keep_manifests();
    local::check_manifests().context(
        "The database is left as it is, as not every installed package can be \
         read. Reinstall the package with the damaged manifest first"
    )?;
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
