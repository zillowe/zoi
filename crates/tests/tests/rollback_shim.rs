//! Integration tests for shim-related rollback operations.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::{local, shim, transaction, types};
mod common;

#[test]
fn test_rollback_restores_shims() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let home = root.join("home");
    fs::create_dir_all(&home).expect("unwrap failed");
    ctx.set_env_var("HOME", &home);
    ctx.set_current_dir(&root);

    let pkg_name = "shim-restore-test";
    let version = "1.0.0";
    let handle = "local";
    let repo = "core";

    let store_base =
        local::get_store_base_dir(types::Scope::User).expect("unwrap failed");
    let pkg_id = zoi::pkg::utils::generate_package_id(handle, repo, pkg_name);
    let pkg_dir_name = zoi::pkg::utils::get_package_dir_name(&pkg_id, pkg_name);
    let pkg_path = store_base.join(&pkg_dir_name);
    let version_dir = pkg_path.join(version);
    let bin_dir = version_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("unwrap failed");

    let bin_path = bin_dir.join("test-cmd");
    fs::write(&bin_path, "echo hello").expect("unwrap failed");

    let manifest = types::InstallManifest {
        name: pkg_name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: repo.to_string(),
        repo_type: "official".to_string(),
        registry_handle: handle.to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
        bins: Some(vec!["test-cmd".to_string()]),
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
        installed_files: vec![bin_path.to_string_lossy().to_string()].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    };

    local::write_manifest(&manifest).expect("unwrap failed");

    let bin_root = zoi::pkg::utils::get_user_bin_dir().expect("unwrap failed");
    fs::create_dir_all(&bin_root).expect("unwrap failed");
    let shim_path = bin_root.join("test-cmd");
    shim::create_shim(&shim_path).expect("unwrap failed");
    assert!(shim_path.exists());

    let mut trans = transaction::begin().expect("unwrap failed");
    let id = trans.id.clone();
    transaction::record_operation(
        &mut trans,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(manifest.clone())
        }
    )
    .expect("unwrap failed");

    fs::remove_file(&shim_path).expect("unwrap failed");
    assert!(!shim_path.exists());

    transaction::rollback(&id).expect("unwrap failed");

    let installed =
        local::is_package_installed(pkg_name, None, None, types::Scope::User)
            .expect("unwrap failed");
    assert!(installed.is_some(), "Manifest should be restored");

    assert!(
        shim_path.exists(),
        "Shim should be restored during rollback"
    );
}
