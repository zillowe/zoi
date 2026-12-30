//! Store directories named after the full version, `[epoch_]version-revision`.

use tempfile::tempdir;
use zoi::pkg::{local, types};

mod common;

fn manifest(version: &str, revision: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: "tool".to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: revision.to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: "Store layout test".to_string(),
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
        installed_files: vec!["${pkgstore}/bin/tool".to_string()].into(),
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
fn manifests_are_written_under_the_full_version() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    let m = manifest("1.2.3", "2");
    assert_eq!(m.store_version(), "1.2.3-2");
    local::write_manifest(&m).expect("write manifest");

    let package_dir =
        local::get_package_dir(m.scope, "local", "core", "tool").expect("dir");
    assert!(package_dir.join("1.2.3-2").is_dir());
    common::assert_latest(&package_dir, "1.2.3-2");
}
