//! Removing the files an upgrade no longer installs.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;

use tempfile::tempdir;
use zoi::pkg::install::stale_files::{
    claim_files, claimant, claimed_from, remove_dropped
};
use zoi::pkg::{db, types};

mod common;

/// A system-scope manifest of `core/tool` listing `files`.
fn manifest(version: &str, files: &[&str]) -> types::InstallManifest {
    types::InstallManifest {
        name: "tool".to_string(),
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
        installed_files: files.iter().map(ToString::to_string).collect(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

/// An upgrade removes what the old build alone installed, and keeps aliases
/// of new files (`usr/sbin` links to `bin`), files of other packages,
/// changed configuration files, the directory layout and the package store.
#[test]
fn upgrade_removes_only_what_the_new_build_dropped() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(root.clone());

    // A merged-/usr layout, as core/filesystem lays it out.
    for dir in ["usr/bin", "usr/share/dropped", "etc"] {
        fs::create_dir_all(root.join(dir)).expect("mkdir");
    }
    std::os::unix::fs::symlink("bin", root.join("usr/sbin")).expect("link");
    for (path, contents) in [
        ("usr/bin/tool", "new tool"),
        ("usr/share/dropped/notes", "old"),
        ("usr/share/shared.txt", "shared"),
        ("etc/clean.conf", "default"),
        ("etc/changed.conf", "default")
    ] {
        fs::write(root.join(path), contents).expect("write");
    }

    let mut previous = manifest(
        "1.0.0",
        &[
            // The old build had the tool in sbin: the same file as bin/tool.
            "${usrroot}/usr/sbin/tool",
            "${usrroot}/usr/sbin",
            "${usrroot}/usr/share/dropped",
            "${usrroot}/usr/share/dropped/notes",
            "${usrroot}/usr/share/shared.txt",
            "${usrroot}/etc/clean.conf",
            "${usrroot}/etc/changed.conf",
            "${pkgstore}/LICENSE"
        ]
    );
    previous.backup = Some(vec![
        "${usrroot}/etc/clean.conf".to_string(),
        "${usrroot}/etc/changed.conf".to_string(),
    ]);
    let default_digest =
        zoi_core::hash::file_digest(&root.join("etc/clean.conf"))
            .expect("digest");
    previous.file_digests = Some(
        BTreeMap::from([
            (
                "${usrroot}/etc/clean.conf".to_string(),
                default_digest.clone()
            ),
            ("${usrroot}/etc/changed.conf".to_string(), default_digest)
        ])
        .into()
    );
    // The user edited this one since.
    fs::write(root.join("etc/changed.conf"), "edited").expect("edit");

    // Another package owns shared.txt.
    let conn = db::open_connection("local").expect("open db");
    let other = db::update_package(
        &conn,
        &types::Package {
            name: "other".to_string(),
            repo: "core".to_string(),
            version: Some("1.0".to_string()),
            ..Default::default()
        },
        "local",
        Some(types::Scope::System),
        None,
        None
    )
    .expect("insert other");
    db::index_package_files(
        &conn,
        other,
        &["${usrroot}/usr/share/shared.txt".to_string()]
    )
    .expect("index other");

    let current = manifest("2.0.0", &["${usrroot}/usr/bin/tool"]);
    let result = remove_dropped(
        &previous,
        &current,
        types::Scope::System,
        &conn,
        -1,
        true
    );

    assert!(root.join("usr/bin/tool").exists(), "an alias of a new file");
    assert!(
        fs::symlink_metadata(root.join("usr/sbin"))
            .is_ok_and(|m| m.file_type().is_symlink()),
        "the usr/sbin link is layout"
    );
    assert!(!root.join("usr/share/dropped/notes").exists());
    assert!(!root.join("usr/share/dropped").exists(), "left empty");
    assert!(root.join("usr/share/shared.txt").exists(), "another owner");
    assert!(!root.join("etc/clean.conf").exists(), "unchanged config");
    assert!(root.join("etc/changed.conf").exists(), "changed config");
    assert_eq!(result.kept_config, vec![root.join("etc/changed.conf")]);
    assert_eq!(result.removed.len(), 3, "{:?}", result.removed);
}

/// A first install, or files the new build still ships, remove nothing.
#[test]
fn nothing_dropped_removes_nothing() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(root.clone());
    fs::create_dir_all(root.join("usr/bin")).expect("mkdir");
    fs::write(root.join("usr/bin/tool"), "tool").expect("write");

    let files = ["${usrroot}/usr/bin/tool"];
    let conn = db::open_connection("local").expect("open db");
    let result = remove_dropped(
        &manifest("1.0.0", &files),
        &manifest("1.0.1", &files),
        types::Scope::System,
        &conn,
        -1,
        true
    );
    assert_eq!(
        result,
        zoi::pkg::install::stale_files::DroppedFiles::default()
    );
    assert!(root.join("usr/bin/tool").exists());
}

/// A file that moves to another package of the same update stays, although
/// the database does not know its new owner yet.
#[test]
fn a_file_another_package_is_installing_is_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(root.clone());
    fs::create_dir_all(root.join("usr/bin")).expect("mkdir");
    let [moved, dropped] =
        ["moved", "dropped"].map(|name| root.join("usr/bin").join(name));
    fs::write(&moved, "new owner's").expect("write");
    fs::write(&dropped, "old").expect("write");

    let claim = |name: &str, files: &[&std::path::Path]| {
        claim_files(
            claimant("local", "core", name, None, types::Scope::System),
            files.iter().copied()
        );
    };
    claim("other", &[&moved]);
    // What the package itself installed before does not protect a file.
    claim("tool", &[&dropped]);
    let previous = manifest(
        "1.0.0",
        &["${usrroot}/usr/bin/moved", "${usrroot}/usr/bin/dropped"]
    );
    // What a process that installs the new build as root is told.
    assert_eq!(
        claimed_from(&previous),
        [root.canonicalize().expect("root").join("usr/bin/moved")]
    );

    let conn = db::open_connection("local").expect("open db");
    let result = remove_dropped(
        &previous,
        &manifest("2.0.0", &[]),
        types::Scope::System,
        &conn,
        -1,
        true
    );
    assert!(moved.exists(), "installed by another package");
    assert_eq!(result.removed.first(), Some(&dropped));
}

/// The kernel before an update can still start: its modules are not deleted
/// and put back later, or a power cut in between would leave it without them.
#[test]
fn modules_of_a_kept_kernel_stay() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(root.clone());
    let tree = |version: &str| root.join("usr/lib/modules").join(version);
    let staged = root.join("var/lib/zoi/kernels/6.1/modules");
    for dir in [&tree("6.1").join("kernel"), &staged.join("kernel")] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(dir.join("a.ko"), "module").expect("write");
    }
    for file in ["vmlinuz", "extra.ko"] {
        fs::write(tree("6.1").join(file), "x").expect("write");
    }
    fs::write(staged.join("vmlinuz"), "x").expect("write");
    let old = [
        "${usrroot}/usr/lib/modules/6.1/kernel/a.ko",
        "${usrroot}/usr/lib/modules/6.1/vmlinuz",
        "${usrroot}/usr/lib/modules/6.1/extra.ko"
    ];
    let conn = db::open_connection("local").expect("open db");
    let update = |new: &[&str]| {
        let result = remove_dropped(
            &manifest("1.0.0", &old),
            &manifest("2.0.0", new),
            types::Scope::System,
            &conn,
            -1,
            true
        );
        result.removed
    };
    let removed = update(&["${usrroot}/usr/lib/modules/6.2/kernel/a.ko"]);
    // The package's image would make it an installed kernel; what was not
    // staged is not known.
    assert_eq!(
        removed,
        [tree("6.1").join("vmlinuz"), tree("6.1").join("extra.ko")]
    );
    assert!(tree("6.1").join("kernel/a.ko").is_file());

    // A new build of the same kernel replaces it.
    let removed = update(&["${usrroot}/usr/lib/modules/6.1/kernel/b.ko"]);
    assert_eq!(removed.first(), Some(&tree("6.1").join("kernel/a.ko")));
}
