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
        recommended: Vec::new(),
        protected: false,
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
        archive: None,
        attributes: None,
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
    // `zoi doctor` calls them unfinished too.
    let state_of = |id: &str| {
        transaction::list_transactions()
            .expect("list")
            .into_iter()
            .find(|entry| entry.id == id)
            .map(|entry| (entry.state, entry.end_time.is_some()))
    };
    assert_eq!(transaction::interrupted().expect("logs").len(), 2);
    let unfinished = Some((transaction::State::Unfinished, false));
    assert_eq!(state_of(&first.id), unfinished);
    transaction::commit(&first.id).expect("commit");
    assert_eq!(state_of(&first.id), Some((transaction::State::Done, true)));
    assert_eq!(state_of(&second.id), unfinished);
    transaction::record_failed_steps(&first.id, &["boot".to_string()])
        .expect("record");
    assert_eq!(
        state_of(&first.id),
        Some((transaction::State::BootFailed, true))
    );
    let by = listed.first().and_then(|entry| entry.invocation.clone());
    assert_eq!(by, Some(zoi_core::invocation::current()));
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
