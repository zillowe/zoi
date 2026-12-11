//! Store directories named after the full version, `[epoch_]version-revision`,
//! and the one-time rename of directories an older Zoi named after the version
//! alone.

use std::fs;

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
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec!["${pkgstore}/bin/tool".to_string()],
        file_digests: None,
        signature_verified: false,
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
    assert_eq!(
        fs::read_link(package_dir.join("latest")).expect("latest link"),
        std::path::Path::new("1.2.3-2")
    );
}

#[test]
#[cfg(unix)]
fn old_version_directories_are_renamed_once() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    // Lay out what an older Zoi left: `1.2.3/` with its manifest and files,
    // and `latest` pointing at it.
    let m = manifest("1.2.3", "3");
    let package_dir =
        local::get_package_dir(m.scope, "local", "core", "tool").expect("dir");
    let old_dir = package_dir.join("1.2.3");
    fs::create_dir_all(old_dir.join("bin")).expect("mkdir");
    fs::write(old_dir.join("bin/tool"), b"#!/bin/sh\n").expect("write");
    fs::write(
        old_dir.join(local::manifest_filename(None)),
        serde_json::to_string(&m).expect("json")
    )
    .expect("write manifest");
    std::os::unix::fs::symlink("1.2.3", package_dir.join("latest"))
        .expect("latest");

    local::migrate_store_to_full_versions(types::Scope::User).expect("migrate");

    let new_dir = package_dir.join("1.2.3-3");
    assert!(!old_dir.exists(), "the old directory is renamed");
    assert!(new_dir.join("bin/tool").is_file(), "files move with it");
    assert_eq!(
        fs::read_link(package_dir.join("latest")).expect("latest link"),
        std::path::Path::new("1.2.3-3")
    );

    // A second run is a no-op even if an old-style directory appears.
    fs::create_dir_all(package_dir.join("9.9.9")).expect("mkdir");
    local::migrate_store_to_full_versions(types::Scope::User)
        .expect("migrate again");
    assert!(package_dir.join("9.9.9").is_dir());
}
