//! Integration tests for package "provides" functionality and virtual packages.

use tempfile::tempdir;
use zoi::pkg::{db, types};

mod common;

#[test]
fn test_find_provides_logic() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("unwrap failed");
    let db_dir = dir.path().to_path_buf();
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);

    let handle = "local";
    let conn = db::open_connection(handle).expect("unwrap failed");

    let pkg = types::Package {
        name: "git".to_string(),
        repo: "core".to_string(),
        version: Some("2.40.0".to_string()),
        bins: Some(vec!["git".to_string()]),
        package_type: types::PackageType::Package,
        ..Default::default()
    };

    let pkg_id = db::update_package(
        &conn,
        &pkg,
        handle,
        Some(types::Scope::User),
        None,
        None
    )
    .expect("unwrap failed");
    db::index_package_files(
        &conn,
        pkg_id,
        &["data/pkgstore/bin/git".to_string()]
    )
    .expect("unwrap failed");

    let results = db::find_provides(handle, "git").expect("unwrap failed");
    assert_ne!(
        results.len(),
        0,
        "expected at least one result, got {results:?}"
    );
    assert_eq!(
        results.first().expect("Value should exist in test").0.name,
        "git"
    );
}

/// Files are found by absolute path, including the merged-/usr spellings
/// (`/usr/sbin/zic` is `/usr/bin/zic` on `ZoiOS`), for packages without
/// `bins` too, and shown without the root placeholder.
#[test]
fn test_find_provides_matches_absolute_and_merged_usr_paths() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());

    let handle = "local";
    let conn = db::open_connection(handle).expect("open db");
    let pkg = types::Package {
        name: "tzdata".to_string(),
        repo: "core".to_string(),
        version: Some("2026f".to_string()),
        ..Default::default()
    };
    let pkg_id = db::update_package(
        &conn,
        &pkg,
        handle,
        Some(types::Scope::System),
        None,
        None
    )
    .expect("insert package");
    db::index_package_files(
        &conn,
        pkg_id,
        &[
            "${usrroot}/usr/bin/zic".to_string(),
            "${usrroot}/usr/share/zoneinfo/tzdata.zi".to_string(),
            "${usrroot}/usr/lib/libtz_x.so".to_string()
        ]
    )
    .expect("index files");

    for term in [
        "/usr/bin/zic",
        "/usr/sbin/zic",
        "/sbin/zic",
        "/bin/zic",
        "usr/bin/zic"
    ] {
        let results = db::find_provides(handle, term).expect("query");
        assert!(
            results.iter().any(|(p, path)| {
                p.name == "tzdata" && path == "/usr/bin/zic"
            }),
            "{term}: {results:?}"
        );
    }
    let results =
        db::find_provides(handle, "tzdata.zi").expect("query by file name");
    assert!(
        results
            .iter()
            .any(|(_, path)| path == "/usr/share/zoneinfo/tzdata.zi")
    );
    // `_` is literal, not a LIKE wildcard.
    assert!(
        db::find_provides(handle, "/lib/libtzAx.so")
            .expect("query")
            .is_empty()
    );
    assert!(
        !db::find_provides(handle, "/lib64/libtz_x.so")
            .expect("query")
            .is_empty()
    );
}

#[test]
fn test_provides_candidates_and_display() {
    assert_eq!(db::provides_path_candidates("zic"), ["zic"]);
    assert_eq!(
        db::provides_path_candidates("/usr/sbin/zic"),
        ["usr/sbin/zic", "usr/bin/zic"]
    );
    assert_eq!(
        db::provides_path_candidates("/usr/bin/zic"),
        ["usr/bin/zic"]
    );
    assert_eq!(
        db::display_file_path("${usrroot}/usr/bin/zic"),
        "/usr/bin/zic"
    );
    assert_eq!(
        db::display_file_path("${pkgstore}/usr/bin/bat"),
        "${pkgstore}/usr/bin/bat"
    );
}
