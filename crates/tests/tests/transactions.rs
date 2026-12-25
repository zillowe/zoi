//! Integration tests for package transaction management and atomicity.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::types::{
    InstallManifest, InstallReason, PackageType, Scope, TransactionOperation
};
use zoi::pkg::{local, resolve, transaction};

mod common;

fn sample_manifest(name: &str, files: Vec<&str>) -> InstallManifest {
    InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "test".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: PackageType::Package,
        description: String::new(),
        reason: InstallReason::Direct,
        scope: Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: files.into_iter().map(str::to_string).collect(),
        file_digests: None,
        signature_verified: false,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

fn write_package_source(
    path: &std::path::Path,
    name: &str,
    repo: &str,
    version: &str
) {
    fs::write(
        path,
        format!(
            r#"metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "{version}",
  description = "test",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
}})

function uninstall(_args)
end
"#
        )
    )
    .expect("unwrap failed");
}

#[test]
fn test_transaction_lifecycle() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    let mut transaction = transaction::begin().expect("unwrap failed");
    let id = transaction.id.clone();
    let transaction_path = zoi::pkg::utils::get_user_state_dir()
        .expect("unwrap failed")
        .join("transactions")
        .join(format!("{id}.jsonl"));

    assert!(
        !transaction_path.exists(),
        "transaction log should not exist before first operation"
    );

    transaction::record_operation(
        &mut transaction,
        TransactionOperation::Install {
            manifest: Box::new(sample_manifest(
                "test-pkg",
                vec!["/tmp/zoi-test-file"]
            ))
        }
    )
    .expect("unwrap failed");

    assert!(
        transaction_path.exists(),
        "transaction log should exist after first operation"
    );

    let modified = transaction::get_modified_files(&id).expect("unwrap failed");
    assert_eq!(modified.len(), 1);
    assert_eq!(
        modified.first().expect("Value should exist in test"),
        "/tmp/zoi-test-file"
    );

    transaction::commit(&id).expect("unwrap failed");
    assert!(
        !transaction_path.exists(),
        "commit should remove the transaction log"
    );
}

#[test]
fn test_transaction_get_modified_files_deduplicates_upgrade_paths() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    let mut transaction = transaction::begin().expect("unwrap failed");
    let id = transaction.id.clone();

    transaction::record_operation(
        &mut transaction,
        TransactionOperation::Upgrade {
            old_manifest: Box::new(sample_manifest(
                "test-pkg",
                vec!["/tmp/shared", "/tmp/old"]
            )),
            new_manifest: Box::new(sample_manifest(
                "test-pkg",
                vec!["/tmp/shared", "/tmp/new"]
            ))
        }
    )
    .expect("unwrap failed");

    let mut modified =
        transaction::get_modified_files(&id).expect("unwrap failed");
    modified.sort();
    assert_eq!(
        modified,
        vec![
            "/tmp/new".to_string(),
            "/tmp/old".to_string(),
            "/tmp/shared".to_string()
        ]
    );
}

#[test]
fn test_transaction_begin_does_not_write_log_file() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    let transaction = transaction::begin().expect("unwrap failed");
    let transaction_path = tmp
        .path()
        .join(".zoi/transactions")
        .join(format!("{}.jsonl", transaction.id));

    assert!(
        !transaction_path.exists(),
        "begin should not create a transaction log on disk"
    );
}

#[test]
fn test_transaction_read_and_list() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    let mut first = transaction::begin().expect("unwrap failed");
    transaction::record_operation(
        &mut first,
        TransactionOperation::Install {
            manifest: Box::new(sample_manifest("alpha", vec!["/tmp/a"]))
        }
    )
    .expect("unwrap failed");

    let mut second = transaction::begin().expect("unwrap failed");
    transaction::record_operation(
        &mut second,
        TransactionOperation::Uninstall {
            manifest: Box::new(sample_manifest("beta", vec!["/tmp/b"]))
        }
    )
    .expect("unwrap failed");

    let read_back =
        transaction::read_transaction(&first.id).expect("unwrap failed");
    assert_eq!(read_back.id, first.id);
    assert_eq!(read_back.operations.len(), 1);

    let listed = transaction::list_transactions().expect("unwrap failed");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().any(|entry| entry.id == first.id));
    assert!(listed.iter().any(|entry| entry.id == second.id));
    assert!(listed.iter().all(|entry| entry.operation_count == 1));
}

/// The logs of earlier versions are neither listed nor taken for interrupted
/// transactions, and are moved aside once something changes.
#[test]
fn old_transaction_logs_are_moved_aside() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = zoi_core::utils::get_user_state_dir()
        .expect("state")
        .join("transactions");
    let history = dir.join("history");
    fs::create_dir_all(&history).expect("dir");
    let ids = [(); 2].map(|()| transaction::begin().expect("begin").id);
    let logs: Vec<_> = [&history, &dir]
        .into_iter()
        .zip(&ids)
        .map(|(dir, id)| dir.join(format!("{id}.json")))
        .collect();
    for (log, id) in logs.iter().zip(&ids) {
        let content = format!(
            r#"{{"id": "{id}", "start_time": "2026-01-01T00:00:00Z",
               "operations": []}}"#
        );
        fs::write(log, content).expect("old log");
    }
    let other = dir.join("notes.json");
    fs::write(&other, "{}").expect("other file");

    assert!(transaction::interrupted().expect("reads").is_empty());
    assert!(transaction::list_transactions().expect("lists").is_empty());
    // Reading leaves them where they are, for the version that wrote them.
    assert!(logs.iter().all(|log| log.is_file()));

    let mut new = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut new,
        TransactionOperation::Install {
            manifest: Box::new(sample_manifest("alpha", vec!["/tmp/a"]))
        }
    )
    .expect("record");
    assert_eq!(transaction::interrupted().expect("reads").len(), 1);
    for (log, id) in logs.iter().zip(&ids) {
        assert!(!log.exists());
        assert!(log.with_extension("json.old").is_file());
        let error = transaction::read_transaction(id).expect_err("old");
        assert!(error.to_string().contains("earlier version"), "{error}");
    }
    assert!(other.is_file());
}

#[test]
fn transaction_operations_should_reject_path_traversal_ids() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    let invalid_id = "../outside";
    assert!(transaction::read_transaction(invalid_id).is_err());
    assert!(transaction::commit(invalid_id).is_err());
    assert!(transaction::get_modified_files(invalid_id).is_err());
    assert!(transaction::delete_log(invalid_id).is_err());
}

#[test]
fn rollback_should_retain_log_when_an_operation_fails() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    ctx.set_env_var("HOME", tmp.path());

    // Undoing this uninstall means restoring a package that is neither in
    // the store nor in any synced registry, which cannot succeed. (Undoing
    // the install of a package that is already gone is not a failure:
    // rollback is idempotent so an incomplete one can be run again.)
    let mut transaction = transaction::begin().expect("unwrap failed");
    let id = transaction.id.clone();
    transaction::record_operation(
        &mut transaction,
        TransactionOperation::Uninstall {
            manifest: Box::new(sample_manifest("not-in-any-registry", vec![]))
        }
    )
    .expect("unwrap failed");

    assert!(transaction::rollback(&id).is_err());
    let transaction_path = zoi::pkg::utils::get_user_state_dir()
        .expect("unwrap failed")
        .join("transactions")
        .join(format!("{id}.jsonl"));
    assert!(
        transaction_path.exists(),
        "failed rollback should retain the transaction log"
    );
}

#[test]
fn test_transaction_rollback_install_uses_exact_subpackage_source() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let mut manifest = sample_manifest("test-pkg", vec![]);
    manifest.repo = "core".to_string();
    manifest.registry_handle = "local".to_string();
    manifest.sub_package = Some("cli".to_string());

    local::write_manifest(&manifest).expect("unwrap failed");

    let pkg_source = root.join("test.pkg.lua");
    write_package_source(&pkg_source, "test-pkg", "core", "1.0.0");
    local::persist_package_source(&manifest, &pkg_source)
        .expect("unwrap failed");

    let mut transaction = transaction::begin().expect("unwrap failed");
    let id = transaction.id.clone();
    transaction::record_operation(
        &mut transaction,
        TransactionOperation::Install {
            manifest: Box::new(manifest.clone())
        }
    )
    .expect("unwrap failed");

    transaction::rollback(&id).expect("unwrap failed");

    let request =
        resolve::parse_source_string("#local@core/test-pkg:cli@1.0.0")
            .expect("unwrap failed");
    assert!(
        local::find_installed_manifests_matching(&request, Scope::User)
            .expect("unwrap failed")
            .is_empty(),
        "rollback should uninstall the exact installed sub-package"
    );
}
