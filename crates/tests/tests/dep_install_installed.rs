//! Installing a dependency skips the nodes of its graph that are already
//! installed exactly as resolved. In a `--pure` sysroot every dependency's
//! closure used to be installed again on top of what the root package had
//! just installed.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::install::dep_install::is_installed_exactly;
use zoi::pkg::install::resolver::InstallNode;
use zoi::pkg::{local, types};

mod common;

const HANDLE: &str = "zoidberg";
const REPO: &str = "core";
const NAME: &str = "glibc";
const VERSION: &str = "2.44";

fn node(sub: Option<&str>, revision: &str) -> InstallNode {
    InstallNode {
        recommended: Vec::new(),
        pkg: types::Package {
            name: NAME.to_string(),
            repo: REPO.to_string(),
            version: Some(VERSION.to_string()),
            scope: types::Scope::User,
            ..Default::default()
        },
        version: VERSION.to_string(),
        revision: revision.to_string(),
        sub_package: sub.map(str::to_string),
        repo_type: "official".to_string(),
        description: "test".to_string(),
        reason: types::InstallReason::Dependency {
            parent: "curl".to_string()
        },
        source: NAME.to_string(),
        registry_handle: HANDLE.to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

fn manifest(sub: Option<&str>, revision: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: NAME.to_string(),
        version: VERSION.to_string(),
        epoch: 0,
        revision: revision.to_string(),
        sub_package: sub.map(str::to_string),
        repo: REPO.to_string(),
        repo_type: "official".to_string(),
        registry_handle: HANDLE.to_string(),
        package_type: types::PackageType::Package,
        description: "test".to_string(),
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
fn installed_dependencies_are_not_installed_again() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let installed = [manifest(Some("main"), "1")];

    // The manifest alone is not enough: the store directory must exist.
    assert!(!is_installed_exactly(&node(Some("main"), "1"), &installed));

    let dir = local::get_package_version_dir(
        types::Scope::User,
        HANDLE,
        REPO,
        NAME,
        &format!("{VERSION}-1")
    )
    .expect("version dir");
    fs::create_dir_all(dir).expect("create version dir");

    assert!(is_installed_exactly(&node(Some("main"), "1"), &installed));
    // Another sub-package, revision or nothing installed: install it.
    assert!(!is_installed_exactly(
        &node(Some("locales"), "1"),
        &installed
    ));
    assert!(!is_installed_exactly(&node(Some("main"), "2"), &installed));
    assert!(!is_installed_exactly(&node(Some("main"), "1"), &[]));
}
