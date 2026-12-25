//! `zoi doctor --rebuild-db` writes the database of installed packages anew
//! from the package store.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{db, local, types};
use zoi_core::types::Scope;

mod common;

/// The recorded files outside the store.
const FILES: [&str; 2] = ["${usrhome}/one", "${usrhome}/two"];

/// Uses `root` as home, sysroot and place of the databases.
fn isolate(ctx: &mut common::TestContextGuard, root: &Path) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    ctx.set_current_dir(root);
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    common::TestContextGuard::set_offline(true);
}

/// The manifest of `name` with [`FILES`].
fn manifest(name: &str) -> types::InstallManifest {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "version": "1.0.0",
        "repo": "core",
        "repo_type": "official",
        "registry_handle": "testreg",
        "scope": Scope::User,
        "reason": "Direct",
        "package_type": "package",
        "platform": "linux-amd64",
        "installed_files": FILES
    }))
    .expect("manifest")
}

/// Records `package` in the database only, as installed in `scope`.
fn record(package: &types::InstallManifest, scope: Scope) {
    let conn = db::open_connection("local").expect("database");
    db::record_installed_package(
        &conn,
        &package.clone().into_package(),
        "testreg",
        scope,
        None,
        &types::InstallReason::Direct,
        &package.installed_files
    )
    .expect("record");
}

/// The recorded packages, each with its number of files.
fn recorded() -> Vec<(String, i64)> {
    let conn = db::open_connection("local").expect("database");
    let mut query = conn
        .prepare(
            "SELECT name, (SELECT count(*) FROM package_files WHERE \
             package_id = packages.id) FROM packages ORDER BY name"
        )
        .expect("query");
    query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("rows")
        .map(|row| row.expect("row"))
        .collect()
}

/// What is installed is recorded, and what is not is gone, except packages of
/// other projects.
#[test]
fn the_database_follows_the_store() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());
    local::write_manifest(&manifest("installed")).expect("write manifest");
    record(&manifest("gone"), Scope::User);
    record(&manifest("elsewhere"), Scope::Project);

    zoi::cmd::doctor::rebuild_db().expect("rebuilt");

    let expected =
        [("elsewhere", 2), ("installed", 2)].map(|(n, c)| (n.to_string(), c));
    assert_eq!(recorded(), expected);
    zoi::cmd::doctor::rebuild_db().expect("rebuilt again");
    assert_eq!(recorded(), expected);
}

/// A file that is no database is kept beside the new one.
#[test]
fn a_damaged_database_is_replaced() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());
    local::write_manifest(&manifest("installed")).expect("write manifest");
    let path = db::get_db_path("local").expect("path");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    // Every page may still be in the write-ahead log, which would repair it.
    for side in ["local.db-wal", "local.db-shm"] {
        let _ = fs::remove_file(path.with_file_name(side));
    }
    let garbage = "this is not a database ".repeat(100);
    fs::write(&path, &garbage).expect("write");
    assert!(db::open_connection("local").is_err());

    zoi::cmd::doctor::rebuild_db().expect("rebuilt");

    assert_eq!(recorded(), [("installed".to_string(), 2)]);
    let mut old = path.into_os_string();
    old.push(".old");
    assert_eq!(fs::read_to_string(old).expect("kept"), garbage);
}

/// A package whose manifest cannot be read would be missing from the new
/// database, so the old one stays.
#[test]
fn a_damaged_manifest_leaves_the_database_as_it_is() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());
    let damaged = manifest("damaged");
    local::write_manifest(&damaged).expect("write manifest");
    record(&damaged, Scope::User);
    let dir = local::get_package_dir(Scope::User, "testreg", "core", "damaged")
        .expect("package directory");
    fs::write(dir.join("1.0.0-1/manifest.json"), "{ \"name\": ")
        .expect("damage");

    let error = zoi::cmd::doctor::rebuild_db().expect_err("it is unreadable");
    assert!(format!("{error:#}").contains("manifest.json"), "{error:#}");
    assert_eq!(recorded(), [("damaged".to_string(), 2)]);
}
