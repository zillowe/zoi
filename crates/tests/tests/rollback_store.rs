//! Regression tests for `zoi rollback` and transaction rollback restoring
//! package state from the store.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{db, local, resolve, rollback, transaction, types, utils};

mod common;

fn isolate(ctx: &mut common::TestContextGuard, root: &Path) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("XDG_DATA_HOME", root.join(".local/share"));
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    ctx.set_env_var("XDG_CONFIG_HOME", root.join(".config"));
    ctx.set_env_var("XDG_CACHE_HOME", root.join(".cache"));
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    common::TestContextGuard::set_offline(true);
}

fn manifest(name: &str, version: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec![].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

/// Writes a stored version (manifest + `package.pkg.lua` snapshot) and makes
/// it the active one.
fn stage(m: &types::InstallManifest, root: &Path) {
    local::write_manifest(m).expect("unwrap failed");
    let source = root.join(format!("{}-{}.pkg.lua", m.name, m.version));
    fs::write(
        &source,
        format!(
            r#"metadata({{
  name = "{}",
  repo = "{}",
  version = "{}",
  description = "test",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
}})

function uninstall(_args)
end
"#,
            m.name, m.repo, m.version
        )
    )
    .expect("unwrap failed");
    local::persist_package_source(m, &source).expect("unwrap failed");
}

fn version_dir(name: &str, version: &str) -> std::path::PathBuf {
    // Store directories carry the full version (revision 1 here).
    local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        name,
        &format!("{version}-1")
    )
    .expect("unwrap failed")
}

fn active_version(name: &str) -> Option<String> {
    let request = resolve::parse_source_string(name).expect("unwrap failed");
    local::find_installed_manifests_matching(&request, types::Scope::User)
        .expect("unwrap failed")
        .first()
        .map(|m| m.version.clone())
}

#[test]
fn test_rollback_picks_highest_lower_version_and_ignores_junk() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let mut v100 = manifest("rb-pkg", "1.0.0");
    v100.bins = Some(vec!["rb-tool".to_string()]);
    let mut v120 = manifest("rb-pkg", "1.2.0");
    v120.bins = Some(vec!["rb-tool".to_string()]);
    let mut v110 = manifest("rb-pkg", "1.1.0");
    v110.bins = Some(vec!["rb-tool".to_string()]);
    v110.installed_files = vec!["${pkgstore}/bin/rb-tool".to_string()].into();
    stage(&v100, &root);
    stage(&v120, &root);
    // 1.1.0 is active while a newer 1.2.0 is also stored.
    stage(&v110, &root);
    let tool = version_dir("rb-pkg", "1.1.0").join("bin/rb-tool");
    fs::create_dir_all(tool.parent().expect("parent")).expect("unwrap failed");
    fs::write(&tool, "tool").expect("unwrap failed");
    assert_eq!(active_version("rb-pkg").as_deref(), Some("1.1.0"));

    // Junk next to the version directories must never be picked.
    let package_dir =
        local::get_package_dir(types::Scope::User, "local", "core", "rb-pkg")
            .expect("unwrap failed");
    let staging = package_dir.join(".tmp-install-abc123");
    fs::create_dir_all(&staging).expect("unwrap failed");
    let mut staged = manifest("rb-pkg", "1.0.9");
    staged.version = ".tmp-install-abc123".to_string();
    fs::write(
        staging.join("manifest.json"),
        serde_json::to_string(&staged).expect("unwrap failed")
    )
    .expect("unwrap failed");
    fs::write(package_dir.join("config.toml.zoisave"), "saved")
        .expect("unwrap failed");
    fs::create_dir_all(package_dir.join("1.0.5")).expect("unwrap failed");

    rollback::run("rb-pkg", true).expect("rollback should succeed");

    // Highest version lower than 1.1.0, not the newer 1.2.0.
    assert_eq!(active_version("rb-pkg").as_deref(), Some("1.0.0"));
    assert!(!version_dir("rb-pkg", "1.1.0").exists());
    assert!(version_dir("rb-pkg", "1.2.0").exists());
    assert!(package_dir.join("config.toml.zoisave").exists());

    // The shim is restored for the activated version.
    let shim = utils::get_user_bin_dir()
        .expect("unwrap failed")
        .join("rb-tool");
    assert!(shim.is_symlink(), "shim should be restored by rollback");

    // The database row follows the activated version.
    let conn = db::open_connection("local").expect("unwrap failed");
    let version: String = conn
        .query_row(
            "SELECT version FROM packages WHERE name = 'rb-pkg' AND scope = \
             'user'",
            [],
            |row| row.get(0)
        )
        .expect("database row should exist after rollback");
    assert_eq!(version, "1.0.0");
}

#[test]
fn test_rollback_without_older_version_errors_and_changes_nothing() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    stage(&manifest("newer-only", "2.0.0"), &root);
    stage(&manifest("newer-only", "1.0.0"), &root);
    assert_eq!(active_version("newer-only").as_deref(), Some("1.0.0"));

    let err = rollback::run("newer-only", true)
        .expect_err("only a newer version is stored");
    assert!(
        err.to_string().contains("No previous version"),
        "unexpected error: {err}"
    );
    assert_eq!(active_version("newer-only").as_deref(), Some("1.0.0"));
    assert!(version_dir("newer-only", "2.0.0").exists());
}

#[test]
fn test_rollback_refuses_when_previous_version_has_files_outside_store() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let shared = "${usrroot}/usr/share/rb-sys/data.txt".to_string();
    let mut v1 = manifest("rb-sys", "1.0.0");
    v1.installed_files = vec![shared.clone()].into();
    let mut v2 = manifest("rb-sys", "2.0.0");
    v2.installed_files = vec![shared.clone()].into();
    stage(&v1, &root);
    stage(&v2, &root);

    let on_disk = std::path::PathBuf::from(
        utils::expand_placeholders(
            &shared,
            &version_dir("rb-sys", "2.0.0"),
            types::Scope::User
        )
        .expect("unwrap failed")
    );
    fs::create_dir_all(on_disk.parent().expect("parent"))
        .expect("unwrap failed");
    fs::write(&on_disk, "v2 data").expect("unwrap failed");

    let err = rollback::run("rb-sys", true)
        .expect_err("files outside the store cannot be restored");
    assert!(
        err.to_string().contains("outside the Zoi store"),
        "unexpected error: {err}"
    );

    // Nothing was touched.
    assert_eq!(active_version("rb-sys").as_deref(), Some("2.0.0"));
    assert_eq!(
        fs::read_to_string(&on_disk).expect("unwrap failed"),
        "v2 data"
    );
    assert!(version_dir("rb-sys", "2.0.0").exists());
}

#[test]
fn test_transaction_rollback_restores_pkgstore_only_package_from_store() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let mut m = manifest("tx-store-pkg", "1.0.0");
    m.installed_files = vec!["${pkgstore}/bin/tx-store-pkg".to_string()].into();
    stage(&m, &root);

    // Simulate the uninstall half of a transaction: the active manifest is
    // gone but the version directory is still in the store.
    let vdir = version_dir("tx-store-pkg", "1.0.0");
    fs::create_dir_all(vdir.join("bin")).expect("unwrap failed");
    fs::write(vdir.join("bin/tx-store-pkg"), "tool").expect("unwrap failed");
    let mut trans = transaction::begin().expect("unwrap failed");
    let id = trans.id.clone();
    transaction::record_operation(
        &mut trans,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(m.clone())
        }
    )
    .expect("unwrap failed");

    // Offline: a registry reinstall would fail, so success proves the store
    // path was taken for `${pkgstore}` entries.
    transaction::rollback(&id).expect("rollback should restore from store");
    assert_eq!(active_version("tx-store-pkg").as_deref(), Some("1.0.0"));
    assert!(vdir.exists());
}

#[test]
fn test_transaction_logs_are_written_atomically_and_corrupt_logs_skipped() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let m = manifest("tx-log-pkg", "1.0.0");
    let mut trans = transaction::begin().expect("unwrap failed");
    let id = trans.id.clone();
    transaction::record_operation(
        &mut trans,
        types::TransactionOperation::Install {
            manifest: Box::new(m)
        }
    )
    .expect("unwrap failed");

    let dir = utils::get_user_state_dir()
        .expect("unwrap failed")
        .join("transactions");
    let names: Vec<String> = fs::read_dir(&dir)
        .expect("unwrap failed")
        .map(|e| {
            e.expect("unwrap failed")
                .file_name()
                .to_string_lossy()
                .to_string()
        })
        .filter(|n| n != "history")
        .collect();
    assert_eq!(names, vec![format!("{id}.jsonl")]);

    // A damaged log must not hide the others.
    fs::write(
        dir.join("0190a000-0000-7000-8000-000000000000.jsonl"),
        "{ \"id\": "
    )
    .expect("unwrap failed");
    let listed = transaction::list_transactions()
        .expect("corrupt logs are skipped, not fatal");
    assert!(listed.iter().any(|t| t.id == id));
}

/// Records `operations` as one transaction that did not finish, and returns
/// its ID.
fn record(operations: Vec<types::TransactionOperation>) -> String {
    let mut tx = transaction::begin().expect("begin");
    for operation in operations {
        transaction::record_operation(&mut tx, operation).expect("record");
    }
    tx.id
}

/// The upgrade from `old` to `new`.
fn upgrade(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) -> types::TransactionOperation {
    types::TransactionOperation::Upgrade {
        old_manifest: Box::new(old.clone()),
        new_manifest: Box::new(new.clone())
    }
}

/// One package cannot come back (its files outside the store are replaced
/// and its archive cannot be fetched): nothing at all is undone.
#[test]
fn an_undo_that_cannot_restore_a_package_changes_nothing() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let file = "${usrroot}/usr/share/undo-sys/data.txt".to_string();
    let mut v1 = manifest("undo-sys", "1.0.0");
    v1.installed_files = vec![file.clone()].into();
    let mut v2 = manifest("undo-sys", "2.0.0");
    v2.installed_files = vec![file].into();
    stage(&v1, &root);
    stage(&v2, &root);
    let added = manifest("undo-added", "1.0.0");
    stage(&added, &root);
    let id = record(vec![
        upgrade(&v1, &v2),
        types::TransactionOperation::Install {
            manifest: Box::new(added)
        },
    ]);

    let error = transaction::rollback(&id).expect_err("cannot be restored");
    assert!(error.to_string().contains("undo-sys"), "{error}");
    assert_eq!(active_version("undo-sys").as_deref(), Some("2.0.0"));
    assert_eq!(active_version("undo-added").as_deref(), Some("1.0.0"));
    assert_eq!(
        transaction::interrupted().expect("logs").len(),
        1,
        "the log stays, so the undo can be tried again"
    );
}

/// An upgrade is undone from the store, for each sub-package of a split
/// package, and the newer build goes.
#[test]
fn an_upgrade_is_undone_from_the_store() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let sub = |sub: &str, version: &str| {
        let mut m = manifest("undo-split", version);
        m.sub_package = Some(sub.to_string());
        m.installed_files = vec![format!("${{pkgstore}}/bin/{sub}")].into();
        m
    };
    let builds = [
        sub("a", "1.0.0"),
        sub("b", "1.0.0"),
        sub("a", "2.0.0"),
        sub("b", "2.0.0")
    ];
    for build in &builds {
        stage(build, &root);
        let bin = version_dir("undo-split", &build.version).join("bin");
        fs::create_dir_all(&bin).expect("bin");
        let name = build.sub_package.as_deref().expect("sub");
        fs::write(bin.join(name), &build.version).expect("file");
    }
    let [a1, b1, a2, b2] = &builds;
    let id = record(vec![upgrade(a1, a2), upgrade(b1, b2)]);

    transaction::rollback(&id).expect("undone");
    let mut installed: Vec<(Option<String>, String)> =
        local::get_installed_packages()
            .expect("installed")
            .into_iter()
            .map(|m| (m.sub_package, m.version))
            .collect();
    installed.sort();
    assert_eq!(
        installed,
        [
            (Some("a".to_string()), "1.0.0".to_string()),
            (Some("b".to_string()), "1.0.0".to_string())
        ]
    );
    for name in ["a", "b"] {
        let file = version_dir("undo-split", "1.0.0").join("bin").join(name);
        assert_eq!(fs::read_to_string(file).expect("file"), "1.0.0");
    }
    assert!(!version_dir("undo-split", "2.0.0").exists());
}

/// Undoing a reinstall of the same build keeps the package and gives it its
/// install reason back.
#[test]
fn undoing_a_reinstall_keeps_the_package() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let mut old = manifest("undo-same", "1.0.0");
    old.reason = types::InstallReason::Dependency {
        parent: "app".to_string()
    };
    let new = manifest("undo-same", "1.0.0");
    stage(&new, &root);
    let id = record(vec![upgrade(&old, &new)]);

    transaction::rollback(&id).expect("undone");
    let request = resolve::parse_source_string("undo-same").expect("request");
    let found =
        local::find_installed_manifests_matching(&request, types::Scope::User)
            .expect("lookup");
    assert_eq!(found.first().map(|m| &m.reason), Some(&old.reason));
}
