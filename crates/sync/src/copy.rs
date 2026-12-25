//! A copy of the synced registries that later syncs do not change, for an
//! update that is prepared now and installed later (`ZOI_DB_DIR` reads it).

use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use zoi_core::utils as core_utils;

use crate::{db, guard};

/// The database of what is installed. It is not a registry's.
const LOCAL_DB: &str = "local.db";

/// Copies the registries synced to the database directory `from`, with their
/// indexes, into the new directory `to`. No sync runs meanwhile.
///
/// The database of what is installed is linked, not copied: what is installed
/// with the copy has to be recorded where everything else is.
///
/// # Errors
///
/// Returns an error if a sync still runs after the timeout, or if something
/// cannot be copied.
pub fn copy_registries(from: &Path, to: &Path) -> Result<()> {
    let _lock = guard::lock_db(from)?;
    fs::create_dir_all(to)
        .with_context(|| format!("Failed to create {}", to.display()))?;
    let entries = fs::read_dir(from)
        .with_context(|| format!("Failed to read {}", from.display()))?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !is_copied(&name.to_string_lossy()) {
            continue;
        }
        let (source, target) = (entry.path(), to.join(&name));
        let copied = if source.extension() == Some(OsStr::new("db")) {
            db::copy_database(&source, &target)
        } else if entry.file_type()?.is_symlink() {
            // A local registry is a link to its directory.
            fs::read_link(&source)
                .and_then(|link| core_utils::symlink_dir(&link, &target))
                .map_err(Into::into)
        } else if source.is_dir() {
            core_utils::copy_dir_all(&source, &target).map_err(Into::into)
        } else {
            fs::copy(&source, &target).map(|_| ()).map_err(Into::into)
        };
        copied
            .with_context(|| format!("Failed to copy {}", source.display()))?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        std::path::absolute(from)?.join(LOCAL_DB),
        to.join(LOCAL_DB)
    )?;
    Ok(())
}

/// Whether the entry `name` of a database directory is part of a registry:
/// not a lock or what a sync left (hidden), a journal (copied with its
/// database), the last download (only the next sync needs it), or the
/// database of what is installed.
fn is_copied(name: &str) -> bool {
    !name.starts_with('.')
        && !name.starts_with(LOCAL_DB)
        && ![".db-wal", ".db-shm", ".zrepo"]
            .iter()
            .any(|ending| name.ends_with(ending))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The versions the index of `testreg` in `root` has of `hello`.
    fn versions(root: &Path) -> Vec<String> {
        let conn = db::open_connection_in(root, "testreg").expect("index");
        let mut found = conn
            .prepare("SELECT version FROM packages")
            .expect("a query");
        let rows = found.query_map([], |row| row.get(0)).expect("rows");
        rows.map(|row| row.expect("a version")).collect()
    }

    /// Makes the registry in `root` offer `hello` at `version`.
    fn publish(root: &Path, version: &str) {
        let recipes = root.join("testreg/core/hello");
        fs::create_dir_all(&recipes).expect("a directory");
        fs::write(recipes.join("hello.pkg.lua"), version).expect("a recipe");
        let package = zoi_core::types::Package {
            name: "hello".to_string(),
            repo: "core".to_string(),
            version: Some(version.to_string()),
            revision: "1".to_string(),
            ..Default::default()
        };
        let conn = db::open_connection_in(root, "testreg").expect("index");
        db::clear_registry(&conn).expect("cleared");
        db::update_package(&conn, &package, "testreg", None, None, None)
            .expect("indexed");
    }

    #[test]
    fn a_later_sync_does_not_change_the_copy() {
        let dir = tempfile::tempdir().expect("a directory");
        let (live, copy) = (dir.path().join("db"), dir.path().join("copy"));
        publish(&live, "1.0");
        fs::write(live.join("testreg.zrepo"), "download").expect("a file");
        fs::write(live.join("testreg.keys.yaml"), "keys").expect("a file");
        // A reader keeps the last changes in the journal.
        let reader = db::open_connection_in(&live, "testreg").expect("index");
        publish(&live, "1.1");
        copy_registries(&live, &copy).expect("copied");
        drop(reader);
        publish(&live, "2.0");

        assert_eq!(versions(&copy), ["1.1"]);
        assert_eq!(versions(&live), ["2.0"]);
        let recipe = copy.join("testreg/core/hello/hello.pkg.lua");
        assert_eq!(fs::read_to_string(recipe).expect("a recipe"), "1.1");
        assert!(copy.join("testreg.keys.yaml").is_file());
        assert!(!copy.join("testreg.zrepo").exists());
    }

    /// Even when nothing was installed yet.
    #[test]
    fn what_is_installed_is_recorded_in_one_place() {
        let dir = tempfile::tempdir().expect("a directory");
        let (live, copy) = (dir.path().join("db"), dir.path().join("copy"));
        fs::create_dir_all(&live).expect("a directory");
        copy_registries(&live, &copy).expect("copied");
        let conn = db::open_connection_in(&copy, "local").expect("database");
        drop(conn);
        assert!(live.join(LOCAL_DB).is_file());
        assert!(copy.join(LOCAL_DB).is_symlink());
    }
}
