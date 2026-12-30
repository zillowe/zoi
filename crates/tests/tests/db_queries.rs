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
        name: Some("a-1.0-1-linux-amd64.zpa".to_string()),
        subs: vec![db::SubArchiveInfo {
            sub: "libs".to_string(),
            files: Some(vec!["usr/lib/liba.so".to_string()]),
            sizes: Some((1, 2)),
            hash: Some("cd".repeat(64)),
            name: Some("a-1.0-1-linux-amd64.libs.zpa".to_string())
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

    // A sync only writes what changed.
    let (b, c) = (entry("b", None), entry("c", None));
    db::store_index_cache(&conn, &[entry("a", None), b.clone()])
        .expect("store");
    let changed = db::IndexCacheEntry {
        fingerprint: "sha512-new".to_string(),
        ..b
    };
    db::update_index_cache(&conn, &[&changed, &c], &["a", "never there"])
        .expect("update");
    let loaded = db::load_index_cache(&conn).expect("load");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded.get("b"), Some(&changed));
    assert_eq!(loaded.get("c"), Some(&c));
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

/// How `SQLite` runs `sql` against `conn`, in its own words.
fn query_plan(conn: &db::Connection, sql: &str) -> String {
    conn.query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |row| row.get(3))
        .expect("query plan")
}

/// Replacing one package's files must not read every package's.
#[test]
fn a_packages_files_are_found_by_index() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let sql = "DELETE FROM package_files WHERE package_id = 1";

    let conn = db::open_connection("local").expect("open db");
    let plan = query_plan(&conn, sql);
    assert!(plan.contains("idx_package_files_package"), "{plan}");
}

/// A database without the names of archives in it gets them. One with a layout
/// older than that is refused, with what to do, and made anew by a rebuild.
#[test]
fn an_older_database_is_updated_or_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    drop(db::open_connection("local").expect("open db"));
    let back_to = |version: &str| {
        db::close_cached_connections();
        let path = db::get_db_path("local").expect("path");
        rusqlite::Connection::open(path)
            .expect("database")
            .execute_batch(&format!(
                "ALTER TABLE packages DROP COLUMN archive_name;
                 ALTER TABLE index_cache DROP COLUMN archive_name;
                 PRAGMA user_version = {version};"
            ))
            .expect("the older schema");
    };

    back_to("4");
    let conn = db::open_connection("local").expect("it is updated");
    conn.execute("UPDATE packages SET archive_name = ''", [])
        .expect("it has the column");
    drop(conn);

    back_to("3");
    let error = db::open_connection("local").expect_err("it is too old");
    assert!(error.to_string().contains("--rebuild-db"), "{error}");
    let (_, kept) = db::open_or_replace("local").expect("a new one");
    assert!(kept.expect("the old one is kept").is_file());
}

/// The files recorded for package row `id`.
fn files_of(conn: &db::Connection, id: i64) -> Vec<String> {
    let mut stmt = conn
        .prepare(
            "SELECT path FROM package_files WHERE package_id = ?1 ORDER BY \
             path"
        )
        .expect("prepare");
    stmt.query_map([id], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// A package's record is replaced as a whole or not at all.
#[test]
fn a_failed_record_leaves_the_previous_one() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("local").expect("open db");
    let record = |version: &str, files: &[&str]| {
        let mut tool = pkg("tool", None);
        tool.version = Some(version.to_string());
        let files: Vec<String> =
            files.iter().map(ToString::to_string).collect();
        db::record_installed_package(
            &conn,
            &tool,
            "local",
            types::Scope::User,
            None,
            &types::InstallReason::Direct,
            &files
        )
    };

    let id = record("1.0.0", &["bin/a", "bin/b"]).expect("record");
    assert_eq!(files_of(&conn, id), ["bin/a", "bin/b"]);

    conn.execute_batch(
        "CREATE TEMP TRIGGER fail_on_bad BEFORE INSERT ON package_files WHEN \
         new.path = 'bin/bad' BEGIN SELECT RAISE(ABORT, 'full'); END;"
    )
    .expect("trigger");
    assert!(record("2.0.0", &["bin/c", "bin/bad"]).is_err());
    assert_eq!(files_of(&conn, id), ["bin/a", "bin/b"]);
    let version = db::get_package_full_version(&conn, id).expect("version");
    assert!(version.is_some_and(|v| v.starts_with("1.0.0")));

    assert_eq!(record("3.0.0", &["bin/d"]).expect("record"), id);
    assert_eq!(files_of(&conn, id), ["bin/d"]);
}

/// Search terms are text, whatever they mean to the query language.
#[test]
fn search_terms_with_punctuation_are_text() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("testreg").expect("open db");
    for (name, description) in [
        ("foo-bar", "A tool"),
        ("cmake", "Builds C++ projects"),
        ("curl", "Transfers data"),
        ("snake_case", "Renames things"),
        ("snakescase", "Something else")
    ] {
        let mut found = pkg(name, None);
        found.description = description.to_string();
        db::update_package(&conn, &found, "testreg", None, None, None)
            .expect("index");
    }
    drop(conn);
    let search = |term: &str| -> Vec<String> {
        let mut names: Vec<String> = db::search_packages("testreg", term)
            .expect("a search never fails on its term")
            .into_iter()
            .map(|p| p.name)
            .collect();
        names.sort();
        names
    };

    assert_eq!(search("foo-bar"), ["foo-bar"]);
    assert_eq!(search("c++"), ["cmake"]);
    assert_eq!(search("snake_case"), ["snake_case"]);
    assert_eq!(search("builds proj"), ["cmake"]);
    assert_eq!(search("transf"), ["curl"]);
    for term in ["\"", "%", "foo OR", "(", "*"] {
        assert!(search(term).is_empty(), "{term}");
    }
}

/// Two packages with one name in different repositories have their own
/// sizes.
#[test]
fn package_sizes_are_those_of_the_repository() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("sizes").expect("open");
    for (repo, size) in [("core", 1), ("extra", 2)] {
        let mut package = pkg("same", None);
        package.repo = repo.to_string();
        let id = db::update_package(&conn, &package, "sizes", None, None, None)
            .expect("row");
        db::set_package_sizes(&conn, id, size, size * 10).expect("sizes");
    }
    drop(conn);
    for (repo, sizes) in [
        ("core", Some((1, 10))),
        ("extra", Some((2, 20))),
        ("other", None)
    ] {
        assert_eq!(
            db::get_package_sizes_from_db("sizes", "same", None, repo)
                .expect("query"),
            sizes,
            "{repo}"
        );
    }
}

/// `sudo zoi sync` made the system's index, and only root can bring it up to
/// date: the error says so, not only that the database is read-only.
#[cfg(unix)]
#[test]
fn an_old_index_of_somebody_else_says_what_to_do() {
    use std::os::unix::fs::PermissionsExt;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempfile::tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let path = zoi_db::get_db_path("old").expect("path");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("db dir");
    // With an older layout, and not in WAL mode.
    let conn = rusqlite::Connection::open(&path).expect("database");
    conn.execute_batch("PRAGMA user_version = 4")
        .expect("table");
    drop(conn);
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o444))
        .expect("read-only");
    if std::fs::OpenOptions::new().append(true).open(&path).is_ok() {
        println!("Skipping test: root may write every file");
        return;
    }

    let error = zoi_db::find_capability_providers("old", "x")
        .expect_err("it cannot be migrated");
    assert!(format!("{error:#}").contains("sudo zoi sync"), "{error:#}");
}

/// Nor can anyone but root make the `-shm` file that the system's index
/// needs to be read as usual: it is copied and read without one.
#[cfg(unix)]
#[test]
fn an_index_of_somebody_else_can_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("a #1?%20 name");
    std::fs::create_dir(&dir).expect("directory");
    ctx.set_env_var("ZOI_DB_DIR", &dir);
    // Made with the current schema, and in WAL mode.
    drop(db::open_connection("theirs").expect("database"));
    let path = dir.join("theirs.db");
    let modes = |file, directory| {
        std::fs::set_permissions(&path, PermissionsExt::from_mode(file))
            .expect("mode");
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(directory))
            .expect("mode");
    };
    modes(0o444, 0o555);

    let found = zoi_db::find_capability_providers("theirs", "x");
    let copy = tmp.path().join("copy.db");
    let copied = zoi_db::copy_database(&path, &copy);
    modes(0o644, 0o755);

    assert_eq!(found.expect("it can be read").len(), 0);
    copied.expect("it can be copied");
    assert!(copy.is_file());
}

/// A package is found by the commands its programs are alternatives for, each
/// sub-package by those of its own.
#[test]
fn alternatives_are_found_as_commands() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("reg").expect("open db");
    let mut llvm = pkg("llvm", Some(vec!["llvm-ar"]));
    llvm.sub_packages = Some(vec!["main".to_string(), "clang".to_string()]);
    llvm.sub_bins = Some(std::collections::HashMap::from([(
        "clang".to_string(),
        vec!["clang".to_string()]
    )]));
    llvm.alternatives = Some(vec![types::AlternativeEntry {
        name: "cc".to_string(),
        path: "${usrroot}/usr/bin/clang".to_string(),
        link: "${usrroot}/usr/bin/cc".to_string(),
        priority: 50
    }]);
    let entry = db::IndexCacheEntry {
        path: "core/llvm/llvm.pkg.lua".to_string(),
        fingerprint: String::new(),
        package_json: "{}".to_string(),
        files: None,
        sizes: None,
        hash: None,
        name: None,
        subs: Vec::new(),
        complete: true,
        fetched_at: 0
    };
    db::write_indexed_package(&conn, &llvm, "reg", &entry).expect("index");
    // A program outside the directories for commands is in no `bins`.
    let mut go = pkg("go", None);
    go.alternatives = Some(vec![types::AlternativeEntry {
        name: "go".to_string(),
        path: "${usrroot}/usr/lib/go/bin/go".to_string(),
        link: "${usrroot}/usr/bin/go".to_string(),
        priority: 100
    }]);
    db::write_indexed_package(&conn, &go, "reg", &entry).expect("index");

    let found = |command: &str| -> Vec<(String, Option<String>)> {
        db::get_command_entries("reg")
            .expect("commands")
            .into_iter()
            .filter(|package| package.bins.iter().any(|bin| bin == command))
            .map(|package| (package.name, package.sub_package))
            .collect()
    };
    assert_eq!(
        found("cc"),
        [("llvm".to_string(), Some("clang".to_string()))]
    );
    assert_eq!(found("go"), [("go".to_string(), None)]);
}

/// A database that is full ends the indexing of a package, also when only
/// one of its sub-packages does not fit.
#[test]
fn a_full_disk_is_not_a_warning() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let conn = db::open_connection("reg").expect("open db");
    let mut split = pkg("split", None);
    split.sub_packages = Some(
        (0..2000)
            .map(|i| format!("a-long-sub-package-{i}"))
            .collect()
    );
    let entry = db::IndexCacheEntry {
        path: "core/split/split.pkg.lua".to_string(),
        fingerprint: String::new(),
        package_json: "{}".to_string(),
        files: None,
        sizes: None,
        hash: None,
        name: None,
        subs: Vec::new(),
        complete: true,
        fetched_at: 0
    };
    let pages: i64 = conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .expect("size");
    conn.query_row(
        &format!("PRAGMA max_page_count = {}", pages + 20),
        [],
        |_| Ok(())
    )
    .expect("limit");
    let error = db::write_indexed_package(&conn, &split, "reg", &entry)
        .expect_err("it does not fit");
    assert_eq!(
        zoi_core::progress::Code::of(&error),
        Some(zoi_core::progress::Code::NoSpace),
        "{error:#}"
    );
}
