//! Security regression tests for global hooks when running as root.
//!
//! When Zoi runs with an effective UID of 0 (e.g. under `sudo`), global hooks
//! must only come from root-controlled locations, every hook file must be
//! owned by root and not group/world-writable, and the trust database must
//! live in a system location.

use std::fs;

use tempfile::tempdir;
use zoi_hooks::global::{
    get_system_hooks_dir, get_trusted_hashes_path, get_user_hooks_dir,
    load_hooks_for_privilege
};

mod common;

/// Writes a minimal hook definition named `name`.
fn hook_yaml(name: &str) -> String {
    format!(
        "name: {name}\ndescription: test\ntrigger:\n  paths: \
         [\"*\"]\naction:\n  when: PostTransaction\n  exec: echo {name}\n"
    )
}

#[test]
fn root_ignores_user_and_untrusted_hook_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));
    common::TestContextGuard::set_sysroot(root.clone());

    let user_hooks = get_user_hooks_dir().expect("user hooks dir");
    let system_hooks = get_system_hooks_dir().expect("system hooks dir");
    fs::create_dir_all(&system_hooks).expect("system hooks dir");
    fs::write(
        user_hooks.join("user.hook.yaml"),
        hook_yaml("fixsec-user-hook")
    )
    .expect("user hook");
    fs::write(
        system_hooks.join("system.hook.yaml"),
        hook_yaml("fixsec-system-hook")
    )
    .expect("system hook");

    // Unprivileged behavior is unchanged: both hooks are visible.
    let names: Vec<String> = load_hooks_for_privilege(false)
        .expect("hooks load")
        .into_iter()
        .map(|h| h.name)
        .collect();
    assert!(names.contains(&"fixsec-user-hook".to_string()));
    assert!(names.contains(&"fixsec-system-hook".to_string()));

    // As root: the user directory is never consulted, and the system hook is
    // skipped because the test user (not root) owns it.
    let root_hooks = load_hooks_for_privilege(true).expect("hooks load");
    let root_names: Vec<String> =
        root_hooks.iter().map(|h| h.name.clone()).collect();
    assert!(!root_names.contains(&"fixsec-user-hook".to_string()));
    if cfg!(unix) && !zoi_core::utils::is_effective_root() {
        assert!(!root_names.contains(&"fixsec-system-hook".to_string()));
    }
    assert!(
        root_hooks.iter().any(|h| h.is_builtin),
        "builtin hooks are still available"
    );
}

#[test]
fn root_trust_db_lives_in_the_system_data_dir() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));

    let user_db = get_trusted_hashes_path(false).expect("user trust db");
    let root_db = get_trusted_hashes_path(true).expect("root trust db");
    assert!(user_db.starts_with(&home));
    // In tests, Windows' system directories are in the home as well.
    #[cfg(not(windows))]
    assert!(!root_db.starts_with(&home));
    assert!(
        root_db.starts_with(zoi_core::utils::get_system_data_dir()),
        "root trust db should be under the system data dir: {}",
        root_db.display()
    );
}

#[cfg(unix)]
#[test]
fn ownership_check_rejects_files_not_owned_by_root() {
    if zoi_core::utils::is_effective_root() {
        return;
    }
    let tmp = tempdir().expect("tempdir");
    let file = tmp.path().join("hook.yaml");
    fs::write(&file, "x").expect("file");
    assert!(!zoi_core::utils::is_root_owned_and_protected(&file));
    assert!(!zoi_core::utils::is_root_owned_and_protected(
        &tmp.path().join("missing")
    ));
}

#[test]
fn hooks_from_signature_verified_packages_are_marked() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));
    common::TestContextGuard::set_sysroot(root.clone());

    let store =
        zoi_core::utils::get_store_base_dir(zoi_core::types::Scope::User)
            .expect("store dir");
    for (pkg, hook, verified) in [
        ("signed-pkg", "fixsec-signed-hook", true),
        ("unsigned-pkg", "fixsec-unsigned-hook", false)
    ] {
        let version_dir = store.join(format!("0000-{pkg}")).join("1.0.0");
        fs::create_dir_all(version_dir.join("hooks")).expect("hooks dir");
        fs::write(
            version_dir.join("hooks").join(format!("{hook}.hook.yaml")),
            hook_yaml(hook)
        )
        .expect("hook");
        fs::write(
            version_dir.join("manifest.json"),
            format!("{{\"signature_verified\": {verified}}}")
        )
        .expect("manifest");
        zoi_core::utils::link_latest(
            version_dir.parent().expect("package dir"),
            "1.0.0"
        )
        .expect("latest");
    }

    let hooks = load_hooks_for_privilege(false).expect("hooks load");
    let marked = |name: &str| {
        hooks
            .iter()
            .find(|h| h.name == name)
            .map(|h| h.from_verified_package)
            .expect("hook loaded")
    };
    assert!(marked("fixsec-signed-hook"));
    assert!(!marked("fixsec-unsigned-hook"));
}

/// A store can hold several versions of a package: the hooks of the one
/// that is installed run, not those of a version kept for a rollback or left
/// behind by an uninstall. Nor does a package replace a builtin hook.
#[test]
fn only_the_installed_version_of_a_package_provides_hooks() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));
    common::TestContextGuard::set_sysroot(root.clone());

    let store =
        zoi_core::utils::get_store_base_dir(zoi_core::types::Scope::User)
            .expect("store dir");
    let add = |pkg: &str, version: &str, hook: &str| {
        let version_dir = store.join(format!("0000-{pkg}")).join(version);
        fs::create_dir_all(version_dir.join("hooks")).expect("hooks dir");
        fs::write(
            version_dir.join("hooks").join("a.hook.yaml"),
            hook_yaml(hook).replace(
                "description:",
                &format!("description: from-{version} #")
            )
        )
        .expect("hook");
        fs::write(version_dir.join("manifest.json"), "{}").expect("manifest");
    };
    for version in ["1.0.0-1", "2.0.0-1", "3.0.0-1"] {
        add("tool", version, "versioned-hook");
    }
    zoi_core::utils::link_latest(&store.join("0000-tool"), "2.0.0-1")
        .expect("latest");
    add("removed", "1.0.0-1", "left-behind-hook");
    add("fonts", "1.0.0-1", "update-font-cache");
    zoi_core::utils::link_latest(&store.join("0000-fonts"), "1.0.0-1")
        .expect("latest");

    let hooks = load_hooks_for_privilege(false).expect("hooks load");
    let find = |name: &str| hooks.iter().find(|h| h.name == name);
    assert_eq!(
        find("versioned-hook").map(|h| h.description.as_str()),
        Some("from-2.0.0-1")
    );
    assert!(find("left-behind-hook").is_none());
    assert!(find("update-font-cache").is_some_and(|h| h.is_builtin));
}
