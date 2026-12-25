//! Integration tests for Package URL (PURL) resolution.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::purl::resolve_purl;

mod common;

#[test]
fn test_purl_missing_repo() {
    let _ctx = common::TestContextGuard::acquire();
    let result = resolve_purl("pkg:zoi/zoidberg/hello@4.0.0");
    assert!(result.is_err(), "Expected resolve_purl to fail");
    let err = result.expect_err("unwrap_err failed").to_string();
    assert!(
        err.contains("PURL missing repository path"),
        "Expected error message for missing repo. stderr: {err}"
    );
}

#[test]
fn test_purl_unsupported_type() {
    let _ctx = common::TestContextGuard::acquire();
    let result = resolve_purl("pkg:npm/chalk@4.0.0");
    assert!(result.is_err());
    assert!(
        result
            .expect_err("unwrap_err failed")
            .to_string()
            .contains("Unsupported PURL type")
    );
}

#[test]
fn test_registry_index_parses_list_form_build_dependencies() {
    // Published registry indexes express per-type build dependencies as a
    // list of `{type, packages}` entries. This shape must deserialize into
    // `BuildDependencies::List`.
    let index: zoi::pkg::purl::RegistryIndex = serde_json::from_str(
        r#"{
            "version": "2",
            "packages": {
                "@extra/bacon": {
                    "repo": "extra",
                    "repo_type": "official",
                    "version": "3.24.0",
                    "description": "A background rust code checker",
                    "sub_packages": [],
                    "main_sub_packages": [],
                    "vuln": [],
                    "dependencies": {
                        "runtime": ["native:cargo: for use with Rust"],
                        "build": [
                            {
                                "type": "source",
                                "packages": ["pacman:rust", "pacman:git"]
                            }
                        ],
                        "test": []
                    }
                }
            }
        }"#
    )
    .expect("registry index with list-form build deps should parse");

    let entry = index
        .packages
        .get("@extra/bacon")
        .expect("entry should exist");
    let deps = entry.dependencies.as_ref().expect("deps should exist");
    match deps.build.as_ref().expect("build deps should exist") {
        zoi::pkg::types::BuildDependencies::List(entries) => {
            assert_eq!(entries.len(), 1);
            let entry =
                entries.first().expect("build entries should not be empty");
            assert_eq!(entry.build_type, "source");
            assert_eq!(entry.packages, vec!["pacman:rust", "pacman:git"]);
        }
        other => panic!("expected List build deps, got {other:?}")
    }
}

#[test]
fn test_fetch_and_store_purl_package() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");

    let assets_dir = tmp.path().join("assets");
    fs::create_dir_all(assets_dir.join("zillowe/hello"))
        .expect("unwrap failed");
    let fixture_lua = "metadata({name='hello', version='4.0.0', \
                       repo='zillowe', types={'source'}, \
                       maintainer={name='test', email='test'}})";
    fs::write(assets_dir.join("zillowe/hello/hello.pkg.lua"), fixture_lua)
        .expect("unwrap failed");
    fs::copy(
        std::path::PathBuf::from(
            std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo")
        )
        .join("tests/assets/packages.json"),
        assets_dir.join("packages.json")
    )
    .expect("unwrap failed");

    let db_root = tmp.path().join("db");
    fs::create_dir_all(&db_root).expect("unwrap failed");
    ctx.set_env_var("ZOI_DB_DIR", db_root.to_str().expect("unwrap failed"));

    // Resolve against the local fixture directory instead of the network so
    // this test is hermetic: `git` as a filesystem path makes the fetch
    // functions read straight from disk.
    let mut central_db = std::collections::HashMap::new();
    central_db.insert(
        "zoidberg".to_string(),
        zoi::pkg::purl::RegistryInfo {
            name: "Zoidberg".to_string(),
            description: "test fixture registry".to_string(),
            git: assets_dir.to_str().expect("unwrap failed").to_string(),
            branch: "main".to_string()
        }
    );

    let result = zoi::pkg::purl::fetch_and_store_purl_package_with_db(
        "pkg:zoi/zoidberg/zillowe/hello@4.0.0",
        &central_db
    );
    assert!(
        result.is_ok(),
        "Expected fetch_and_store_purl_package to succeed. err: {:?}",
        result.err()
    );
    let ident = result.expect("unwrap failed");
    assert_eq!(ident, "#zoidberg@zillowe/hello@4.0.0");

    let pkg_path = zoi::pkg::purl::fetched_registry("zoidberg")
        .expect("fetched")
        .join("zillowe")
        .join("hello")
        .join("hello.pkg.lua");
    assert!(pkg_path.exists(), "pkg.lua should be stored in the cache");
    assert!(!db_root.join("zoidberg").exists());
    // The stored definition must be byte-identical to the local fixture,
    // proving it came from disk rather than the network.
    let stored = fs::read_to_string(&pkg_path).expect("unwrap failed");
    assert_eq!(stored, fixture_lua);
}

/// A registry on disk whose index is `packages` (`"key": { .. }` pairs),
/// with the recipes `recipes` (path and content), as a registry list.
fn local_registry(
    dir: &std::path::Path,
    packages: &str,
    recipes: &[(&str, &str)]
) -> std::collections::HashMap<String, zoi::pkg::purl::RegistryInfo> {
    fs::create_dir_all(dir).expect("registry dir");
    fs::write(
        dir.join("packages.json"),
        format!(r#"{{"version": "2", "packages": {{{packages}}}}}"#)
    )
    .expect("index");
    for (path, content) in recipes {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, content).expect("recipe");
    }
    std::collections::HashMap::from([(
        "reg".to_string(),
        zoi::pkg::purl::RegistryInfo {
            name: "reg".to_string(),
            description: String::new(),
            git: dir.to_str().expect("utf-8").to_string(),
            branch: "main".to_string()
        }
    )])
}

/// An index entry of a package in `repo` with these runtime dependencies.
fn index_entry(key: &str, repo: &str, runtime: &str) -> String {
    format!(
        r#""{key}": {{"repo": "{repo}", "repo_type": "official",
            "version": "2.0", "description": "", "sub_packages": [],
            "main_sub_packages": [], "vuln": [],
            "dependencies": {{"runtime": [{runtime}]}}}}"#
    )
}

#[test]
fn an_index_cannot_name_a_path_outside_the_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let db_root = tmp.path().join("db");
    ctx.set_env_var("ZOI_DB_DIR", &db_root);
    let db = local_registry(
        &tmp.path().join("a/b/registry"),
        &[
            index_entry("@main/x", "../../evil", ""),
            index_entry("@../../evil/x", "../../evil", "")
        ]
        .join(","),
        &[("../../evil/x/x.pkg.lua", "metadata({})")]
    );

    let result = zoi::pkg::purl::fetch_and_store_purl_package_with_db(
        "pkg:zoi/reg/main/x",
        &db
    );
    let error = result.expect_err("must fail").to_string();
    assert!(error.contains("invalid package path"), "{error}");
    assert!(!tmp.path().join("evil").exists());
    assert!(!db_root.exists());
}

#[test]
fn purl_dependencies_with_versions_and_nested_repositories_are_fetched() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let db_root = tmp.path().join("db");
    ctx.set_env_var("ZOI_DB_DIR", &db_root);
    let packages = [
        index_entry(
            "@core/py/x",
            "core/py",
            r#""zoi:@core/y@>=1: for y", "zoi:six@^1""#
        ),
        index_entry("@core/y", "core", ""),
        index_entry("@core/py/six", "core/py", ""),
        index_entry("@aaa/six", "aaa", "")
    ]
    .join(",");
    let recipes = [
        ("core/py/x/x.pkg.lua", "x"),
        ("core/py/six/six.pkg.lua", "six"),
        ("core/y/y.pkg.lua", "y")
    ];
    let registry = tmp.path().join("registry");
    let db = local_registry(&registry, &packages, &recipes);
    zoi::pkg::purl::fetch_and_store_purl_package_with_db(
        "pkg:zoi/reg/core/py/x",
        &db
    )
    .expect("fetches");
    let fetched = zoi::pkg::purl::fetched_registry("reg").expect("fetched");
    for (path, _) in recipes {
        assert!(fetched.join(path).is_file(), "{path}");
    }
    assert!(!fetched.join("aaa").exists());

    // A dependency that cannot be fetched is an error.
    fs::remove_file(registry.join("core/y/y.pkg.lua")).expect("remove");
    assert!(
        zoi::pkg::purl::fetch_and_store_purl_package_with_db(
            "pkg:zoi/reg/core/py/x",
            &db
        )
        .is_err()
    );
}

#[test]
fn a_purl_never_writes_into_a_synced_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let db_root = tmp.path().join("db");
    ctx.set_env_var("ZOI_DB_DIR", &db_root);
    let synced = db_root.join("reg/core/x/x.pkg.lua");
    fs::create_dir_all(synced.parent().expect("parent")).expect("dir");
    fs::write(&synced, "verified").expect("recipe");
    fs::write(db_root.join("reg/repo.yaml"), "").expect("repo.yaml");
    let db = local_registry(
        &tmp.path().join("registry"),
        &[
            index_entry("@core/x", "core", ""),
            index_entry("@core/new", "core", "")
        ]
        .join(","),
        &[
            ("core/x/x.pkg.lua", "from the network"),
            ("core/new/new.pkg.lua", "from the network")
        ]
    );

    let fetch = |purl: &str| {
        zoi::pkg::purl::fetch_and_store_purl_package_with_db(purl, &db)
    };
    assert_eq!(fetch("pkg:zoi/reg/core/x").expect("ident"), "#reg@core/x");
    assert_eq!(
        fetch("pkg:zoi/reg/core/x@1.0").expect("ident"),
        "#reg@core/x@1.0"
    );
    assert_eq!(fs::read_to_string(&synced).expect("read"), "verified");
    let error = fetch("pkg:zoi/reg/core/new").expect_err("not synced");
    assert!(error.to_string().contains("zoi sync"), "{error}");
    assert!(!db_root.join("reg/core/new").exists());
}

/// Recipes of a registry that is not synced are found by the run that
/// fetched them, but are not in the package database, and a sync goes before
/// them.
#[test]
fn recipes_of_an_unsynced_registry_stay_out_of_the_database() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let db_root = tmp.path().join("db");
    ctx.set_env_var("ZOI_DB_DIR", &db_root);
    let recipe = "metadata({ name = \"x\", repo = \"core\", version = \
                  \"2.0\", description = \"x\", types = { \"source\" }, \
                  maintainer = { name = \"t\", email = \"t\" } })";
    // Another handle than the other tests: what was fetched is kept for the
    // run.
    let git = tmp.path().join("registry");
    let mut db = local_registry(
        &git,
        &index_entry("@core/x", "core", ""),
        &[("core/x/x.pkg.lua", recipe)]
    );
    let info = db.remove("reg").expect("registry");
    db.insert("unsynced".to_string(), info);
    zoi::pkg::config::write_user_config(&zoi::pkg::types::Config {
        added_registries: vec![zoi::pkg::types::Registry {
            handle: "unsynced".to_string(),
            url: "https://example.invalid/unsynced.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }],
        ..Default::default()
    })
    .expect("config");

    let source = "#unsynced@core/x";
    let resolve =
        || zoi::pkg::resolve::resolve_source(source, None, true, true);
    assert!(resolve().is_err(), "nothing was fetched");
    let ident = zoi::pkg::purl::fetch_and_store_purl_package_with_db(
        "pkg:zoi/unsynced/core/x",
        &db
    )
    .expect("fetches");
    assert_eq!(ident, "#unsynced@core/x@2.0");
    assert!(!db_root.join("unsynced").exists());
    let fetched =
        zoi::pkg::purl::fetched_registry("unsynced").expect("fetched");
    assert!(resolve().expect("fetched").path.starts_with(&fetched));

    let synced = db_root.join("unsynced");
    fs::create_dir_all(synced.join("core/x")).expect("dir");
    fs::write(synced.join("core/x/x.pkg.lua"), recipe).expect("recipe");
    fs::write(synced.join("repo.yaml"), "").expect("repo.yaml");
    zoi_core::utils::invalidate_run_caches();
    assert!(resolve().expect("synced").path.starts_with(&synced));
}
