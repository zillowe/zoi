//! Regression tests for scope/registry-aware database helpers.

use tempfile::tempdir;
use zoi::pkg::{db, types};

mod common;

fn pkg(name: &str, bins: Option<Vec<&str>>) -> types::Package {
    types::Package {
        name: name.to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        package_type: types::PackageType::Package,
        bins: bins.map(|b| b.into_iter().map(String::from).collect()),
        ..Default::default()
    }
}

#[test]
fn test_get_package_id_scoped_distinguishes_scopes() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("unwrap failed");

    let package = pkg("scoped-id", None);
    let user_id = db::update_package(
        &conn,
        &package,
        "local",
        Some(types::Scope::User),
        None,
        None
    )
    .expect("unwrap failed");
    let system_id = db::update_package(
        &conn,
        &package,
        "local",
        Some(types::Scope::System),
        None,
        None
    )
    .expect("unwrap failed");
    assert_ne!(user_id, system_id);

    assert_eq!(
        db::get_package_id_scoped(
            &conn,
            "scoped-id",
            None,
            "core",
            "local",
            Some(types::Scope::User)
        )
        .expect("unwrap failed"),
        user_id
    );
    assert_eq!(
        db::get_package_id_scoped(
            &conn,
            "scoped-id",
            None,
            "core",
            "local",
            Some(types::Scope::System)
        )
        .expect("unwrap failed"),
        system_id
    );
    assert!(
        db::get_package_id_scoped(
            &conn,
            "scoped-id",
            None,
            "core",
            "local",
            Some(types::Scope::Project)
        )
        .is_err()
    );
}

#[test]
fn test_delete_package_only_removes_matching_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("unwrap failed");

    let package = pkg("multi-reg", None);
    for registry in ["reg-a", "reg-b"] {
        db::update_package(
            &conn,
            &package,
            registry,
            Some(types::Scope::User),
            None,
            None
        )
        .expect("unwrap failed");
    }

    db::delete_package(
        &conn,
        "multi-reg",
        None,
        "core",
        Some(types::Scope::User),
        Some("reg-a")
    )
    .expect("unwrap failed");

    let remaining: Vec<String> = conn
        .prepare("SELECT registry FROM packages WHERE name = 'multi-reg'")
        .expect("unwrap failed")
        .query_map([], |row| row.get(0))
        .expect("unwrap failed")
        .map(|r| r.expect("unwrap failed"))
        .collect();
    assert_eq!(remaining, vec!["reg-b".to_string()]);
}

#[test]
fn test_find_exact_bin_providers_is_exact_and_scoped() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("unwrap failed");

    let user = Some(types::Scope::User);
    db::update_package(&conn, &pkg("git", None), "local", user, None, None)
        .expect("unwrap failed");
    db::update_package(
        &conn,
        &pkg("git-lfs", Some(vec!["git-lfs"])),
        "local",
        user,
        None,
        None
    )
    .expect("unwrap failed");
    db::update_package(
        &conn,
        &pkg("other-git", Some(vec!["git"])),
        "local",
        Some(types::Scope::System),
        None,
        None
    )
    .expect("unwrap failed");

    let providers = db::find_exact_bin_providers(&conn, "git", user)
        .expect("unwrap failed");
    let names: Vec<&str> = providers.iter().map(|p| p.name.as_str()).collect();
    // `git` provides its implicit binary; `git-lfs` only contains the term
    // and `other-git` lives in another scope.
    assert_eq!(names, vec!["git"]);

    let providers = db::find_exact_bin_providers(&conn, "git-lfs", user)
        .expect("unwrap failed");
    assert_eq!(providers.len(), 1);
    let provider = providers.first().expect("one provider");
    assert_eq!(provider.name, "git-lfs");
    assert_eq!(provider.registry.as_deref(), Some("local"));

    let providers = db::find_exact_bin_providers(&conn, "lfs", user)
        .expect("unwrap failed");
    assert!(providers.is_empty(), "substring matches must not count");
}

#[test]
fn test_get_dependents_ignores_non_dependents_without_error() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("unwrap failed");

    db::update_package(
        &conn,
        &pkg("standalone", None),
        "local",
        Some(types::Scope::User),
        None,
        None
    )
    .expect("unwrap failed");
    drop(conn);

    let dependents = db::get_dependents("local", "target-pkg", None)
        .expect("rows that do not depend on the target are not errors");
    assert!(dependents.is_empty());
}

#[test]
fn list_runtime_dependencies_returns_each_package_with_its_runtime_deps() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("open db");

    let mut curl = pkg("curl", None);
    curl.dependencies = Some(types::Dependencies {
        runtime: Some(types::DependencyGroup::Simple(vec![
            "zoi:@core/zlib".to_string(),
            "zoi:@core/openssl".to_string(),
        ])),
        build: None,
        test: None
    });
    for package in [curl, pkg("zlib", None)] {
        db::update_package(&conn, &package, "local", None, None, None)
            .expect("index package");
    }

    let mut entries =
        db::list_runtime_dependencies("local").expect("list runtime deps");
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["curl", "zlib"]);
    let curl = entries.first().expect("curl entry");
    assert_eq!(curl.repo, "core");
    assert_eq!(curl.version.as_deref(), Some("1.0.0"));
    assert_eq!(curl.runtime, ["zoi:@core/zlib", "zoi:@core/openssl"]);
    let zlib = entries.get(1).expect("zlib entry");
    assert_eq!(zlib.runtime, [] as [std::string::String; 0]);
}

#[test]
fn index_cache_round_trips_and_drops_removed_recipes() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("open db");

    let entry = |path: &str, files: Option<Vec<&str>>| db::IndexCacheEntry {
        path: path.to_string(),
        fingerprint: format!("sha512-{path}"),
        package_json: "{}".to_string(),
        files: files.map(|f| f.into_iter().map(String::from).collect()),
        sizes: Some((10, 20)),
        hash: Some("ab".repeat(64)),
        subs: vec![db::SubArchiveInfo {
            sub: "libs".to_string(),
            files: Some(vec!["usr/lib/liba.so".to_string()]),
            sizes: Some((1, 2)),
            hash: Some("cd".repeat(64))
        }],
        complete: true,
        fetched_at: 1_700_000_000
    };
    let first = [
        entry("core/a/a.pkg.lua", Some(vec!["usr/bin/a", "usr/share/a"])),
        entry("core/b/b.pkg.lua", None)
    ];
    db::store_index_cache(&conn, &first).expect("store");
    let loaded = db::load_index_cache(&conn).expect("load");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded.get("core/a/a.pkg.lua"), first.first());
    assert_eq!(loaded.get("core/b/b.pkg.lua"), first.get(1));

    // Clearing the index for a re-sync keeps the cache.
    db::clear_registry(&conn).expect("clear");
    assert_eq!(db::load_index_cache(&conn).expect("load").len(), 2);

    // Storing again replaces it: recipes no longer present are dropped.
    db::store_index_cache(&conn, &[entry("core/a/a.pkg.lua", None)])
        .expect("store again");
    let loaded = db::load_index_cache(&conn).expect("load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        loaded.get("core/a/a.pkg.lua").and_then(|e| e.files.clone()),
        None
    );
}

#[test]
fn delete_indexed_package_removes_its_rows_and_files_only() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("open db");

    let gone = pkg("gone", None);
    let kept = pkg("kept", None);
    let gone_id = db::update_package(&conn, &gone, "local", None, None, None)
        .expect("index gone");
    db::update_package(&conn, &gone, "local", None, Some("libs"), None)
        .expect("index gone:libs");
    let kept_id = db::update_package(&conn, &kept, "local", None, None, None)
        .expect("index kept");
    db::index_package_files(&conn, gone_id, &["usr/bin/gone".to_string()])
        .expect("files gone");
    db::index_package_files(&conn, kept_id, &["usr/bin/kept".to_string()])
        .expect("files kept");

    db::delete_indexed_package(&conn, "gone", "core").expect("delete");

    let indexed = db::list_indexed_packages(&conn).expect("list");
    assert_eq!(
        indexed,
        std::collections::HashSet::from([(
            "kept".to_string(),
            "core".to_string()
        )])
    );
    let files: i64 = conn
        .query_row("SELECT COUNT(*) FROM package_files", [], |r| r.get(0))
        .expect("count files");
    assert_eq!(files, 1, "the deleted package's file list goes with it");
}
