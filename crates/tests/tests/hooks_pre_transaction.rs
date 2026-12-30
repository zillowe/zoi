//! `PreTransaction` hooks match the packages a removal or upgrade is about to
//! replace, taken from their installed manifests before any file changes.

use zoi::pkg::hooks::global::{
    HookTrigger, pre_transaction_targets, trigger_matches_modified_files
};
use zoi::pkg::types;

mod common;

fn manifest(
    name: &str,
    sub_package: Option<&str>,
    files: &[&str]
) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: sub_package.map(str::to_string),
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::System,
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
        installed_files: files.iter().map(|f| (*f).to_string()).collect(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

fn remove_trigger(paths: &[&str], packages: &[&str]) -> HookTrigger {
    HookTrigger {
        paths: paths.iter().map(|p| (*p).to_string()).collect(),
        dirs: Vec::new(),
        operation: vec!["remove".to_string()],
        packages: packages.iter().map(|p| (*p).to_string()).collect()
    }
}

#[test]
fn targets_are_the_files_and_names_of_every_package() {
    let main = manifest(
        "glib2",
        Some("main"),
        &[
            "${usrroot}/usr/bin/gio-querymodules",
            "${usrroot}/usr/lib/libglib-2.0.so.0"
        ]
    );
    let devel = manifest(
        "glib2",
        Some("devel"),
        &[
            "${usrroot}/usr/bin/gdbus-codegen",
            "${usrroot}/usr/lib/libglib-2.0.so.0"
        ]
    );
    let git = manifest("git", None, &["${usrroot}/usr/bin/git-shell"]);

    let (files, packages) = pre_transaction_targets(&[&main, &devel, &git]);

    assert_eq!(
        files,
        [
            "${usrroot}/usr/bin/gio-querymodules",
            "${usrroot}/usr/lib/libglib-2.0.so.0",
            "${usrroot}/usr/bin/gdbus-codegen",
            "${usrroot}/usr/bin/git-shell"
        ],
        "every file once, in order"
    );
    assert_eq!(packages, ["glib2", "git"], "every package name once");
}

#[test]
fn removal_hooks_match_the_package_being_removed() {
    let _ctx = common::TestContextGuard::acquire();

    // glib2's cache-removal hook triggers on a file only glib2:main
    // installs; git's /etc/shells hook on the package name.
    let gio = remove_trigger(&["${usrroot}/usr/bin/gio-querymodules"], &[]);
    let git_shell = remove_trigger(&[], &["git"]);

    let main = manifest(
        "glib2",
        Some("main"),
        &["${usrroot}/usr/bin/gio-querymodules"]
    );
    let devel = manifest(
        "glib2",
        Some("devel"),
        &["${usrroot}/usr/bin/gdbus-codegen"]
    );
    let git = manifest("git", None, &["${usrroot}/usr/bin/git"]);

    let (files, packages) = pre_transaction_targets(&[&main]);
    assert!(trigger_matches_modified_files(&gio, &files, &packages));
    assert!(!trigger_matches_modified_files(
        &git_shell, &files, &packages
    ));

    // Removing glib2:devel alone leaves the cache alone.
    let (files, packages) = pre_transaction_targets(&[&devel]);
    assert!(!trigger_matches_modified_files(&gio, &files, &packages));

    let (files, packages) = pre_transaction_targets(&[&git]);
    assert!(trigger_matches_modified_files(
        &git_shell, &files, &packages
    ));
}
