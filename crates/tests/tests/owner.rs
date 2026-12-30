//! Integration tests for `zoi owner` functionality.

use std::fs;

use tempfile::tempdir;
use zoi::cmd::owner;
use zoi::pkg::{local, types};

mod common;

fn sample_manifest(name: &str, version: &str) -> types::InstallManifest {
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
        description: "Test package for owner".to_string(),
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

#[test]
fn test_owner_matches_expanded_pkgstore_file() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let mut manifest = sample_manifest("test-tool", "1.0.0");
    manifest.installed_files =
        vec!["${pkgstore}/bin/mytool".to_string()].into();
    local::write_manifest(&manifest).expect("write manifest");

    let version_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .expect("version dir");

    let bin_dir = version_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    let tool_file = bin_dir.join("mytool");
    fs::write(&tool_file, "#!/bin/sh\necho ok").expect("write tool");

    // Querying the exact file in the store should succeed
    assert!(owner::run(&tool_file).is_ok());

    // Creating a symlink pointing to the tool should also match
    let symlink_path = root.join("mytool-symlink");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&tool_file, &symlink_path).expect("symlink");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&tool_file, &symlink_path)
        .expect("symlink");

    assert!(owner::run(&symlink_path).is_ok());

    // A file no package owns is an error, so scripts can tell.
    let unowned_file = root.join("random_unowned_file.txt");
    fs::write(&unowned_file, "random").expect("write unowned");
    let err = owner::run(&unowned_file).expect_err("no package owns it");
    assert!(err.to_string().contains("No package owns file"), "{err}");
}

#[test]
fn test_owner_matches_subpackage() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let mut manifest = sample_manifest("meta-suite", "2.0.0");
    manifest.sub_package = Some("cli".to_string());
    manifest.installed_files =
        vec!["${pkgstore}/bin/subcli".to_string()].into();
    local::write_manifest(&manifest).expect("write manifest");

    let version_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .expect("version dir");

    let bin_dir = version_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");
    let tool_file = bin_dir.join("subcli");
    fs::write(&tool_file, "#!/bin/sh\necho sub").expect("write subcli");

    assert!(owner::run(&tool_file).is_ok());
}

/// A package that owns only a link to a file is found by that file, though
/// their names differ.
#[cfg(unix)]
#[test]
fn test_owner_follows_a_link_with_another_name() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let mut manifest = sample_manifest("foo-dev", "1.0.0");
    manifest.installed_files =
        vec!["${pkgstore}/lib/libfoo.so".to_string()].into();
    local::write_manifest(&manifest).expect("write manifest");
    let lib_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .expect("version dir")
    .join("lib");
    fs::create_dir_all(&lib_dir).expect("lib dir");
    let target = root.join("libfoo.so.1");
    fs::write(&target, "elf").expect("target");
    std::os::unix::fs::symlink(&target, lib_dir.join("libfoo.so"))
        .expect("symlink");

    assert!(owner::run(&target).is_ok());
}
