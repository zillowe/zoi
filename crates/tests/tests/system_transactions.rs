//! The transactions a system generation records: committed transactions
//! (moved to `history/`) must be found, or `zoi system rollback` has nothing
//! to undo.

use tempfile::tempdir;
use zoi::pkg::transaction;
use zoi::pkg::types::{
    InstallManifest, InstallReason, PackageType, Scope, TransactionOperation
};

mod common;

/// A minimal user-scope manifest for `name`.
fn manifest(name: &str) -> InstallManifest {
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
        platform: String::new(),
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

#[test]
fn committed_transactions_are_listed_and_found_last() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("temp dir");
    ctx.set_env_var("HOME", tmp.path());

    let before = zoi::cmd::system::transaction_ids();

    let mut first = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut first,
        TransactionOperation::Install {
            manifest: Box::new(manifest("alpha"))
        }
    )
    .expect("record");
    transaction::commit(&first.id).expect("commit");

    let mut second = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut second,
        TransactionOperation::Install {
            manifest: Box::new(manifest("beta"))
        }
    )
    .expect("record");
    transaction::commit(&second.id).expect("commit");

    let listed = transaction::list_transactions().expect("list");
    assert!(listed.iter().any(|t| t.id == first.id), "{listed:?}");
    assert!(listed.iter().any(|t| t.id == second.id), "{listed:?}");
    assert_eq!(
        transaction::get_last_transaction_id().expect("last"),
        Some(second.id.clone())
    );
    // What a generation records: the new ones, oldest first.
    assert_eq!(
        zoi::cmd::system::new_transactions(&before),
        vec![first.id, second.id]
    );
}
