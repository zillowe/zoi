//! Integration tests for global package hooks and triggers.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::hooks::global::{
    GlobalHook, HookTrigger, HookWhen, get_system_hooks_dir,
    get_user_hooks_dir, load_hooks_for_privilege,
    trigger_matches_modified_files
};
use zoi_core::types::Scope;
use zoi_core::utils::{get_store_base_dir, link_latest};

mod common;

/// Loads hooks the way an unprivileged run does.
///
/// These tests cover user-hook precedence and ordering. When Zoi runs as root
/// (as in CI), user hook directories are intentionally ignored; that
/// behavior is covered in `hooks_privilege.rs`.
fn load_unprivileged_hooks() -> Vec<GlobalHook> {
    load_hooks_for_privilege(false).expect("hooks should load")
}

#[test]
fn test_hook_deserialization() {
    let hook_yaml = r#"
name: test-hook
description: A test hook
platforms: ["linux"]
trigger:
  dirs:
    - "usr/share/icons"
  paths:
    - "usr/share/fonts/**"
  operation: ["install"]
action:
  when: PostTransaction
  exec: echo "triggered"
"#;

    let hook: GlobalHook =
        serde_yaml::from_str(hook_yaml).expect("unwrap failed");
    assert_eq!(hook.name, "test-hook");
    assert_eq!(
        hook.trigger
            .dirs
            .first()
            .expect("Value should exist in test"),
        "usr/share/icons"
    );
    assert_eq!(
        hook.trigger
            .paths
            .first()
            .expect("Value should exist in test"),
        "usr/share/fonts/**"
    );
    assert_eq!(hook.action.when, HookWhen::PostTransaction);
}

#[test]
fn test_hook_loading_dirs() {
    let dir = tempdir().expect("unwrap failed");
    let hook_path = dir.path().join("test.hook.yaml");

    let content = r#"
name: dynamic-hook
description: Loaded from dir
trigger:
  paths: ["bin/*"]
action:
  when: PostTransaction
  exec: ls
"#;
    fs::write(&hook_path, content).expect("unwrap failed");

    let loaded: GlobalHook = serde_yaml::from_str(
        &fs::read_to_string(hook_path).expect("unwrap failed")
    )
    .expect("unwrap failed");
    assert_eq!(loaded.name, "dynamic-hook");
}

#[test]
fn test_hook_dir_trigger_matches_descendants_once_per_transaction_input() {
    let trigger = HookTrigger {
        paths: Vec::new(),
        dirs: vec!["usr/share/icons".to_string()],
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec![
        "usr/share/icons/hicolor/48x48/apps/example.png".to_string(),
        "usr/share/icons/hicolor/index.theme".to_string(),
    ];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_dir_trigger_does_not_match_similar_prefix() {
    let trigger = HookTrigger {
        paths: Vec::new(),
        dirs: vec!["usr/share/icons".to_string()],
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec!["usr/share/icons-extra/example.png".to_string()];

    assert!(!trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_trigger_matches_sysroot_relative_dir() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());

    let trigger = HookTrigger {
        paths: Vec::new(),
        dirs: vec!["usr/share/icons".to_string()],
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec![
        root.join("usr/share/icons/hicolor/index.theme")
            .to_string_lossy()
            .to_string(),
    ];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_path_trigger_still_matches_globs() {
    let trigger = HookTrigger {
        paths: vec!["usr/share/fonts/**".to_string()],
        dirs: Vec::new(),
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec!["usr/share/fonts/TTF/example.ttf".to_string()];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

/// systemd escapes `-` in unit names as `\x2d`: the backslash belongs to the
/// name, and does not separate directories.
#[cfg(not(windows))]
#[test]
fn hook_triggers_match_names_with_a_backslash() {
    let name = r"usr/lib/systemd/system/system-systemd\x2dcryptsetup.slice";
    let modified = [format!("${{usrroot}}/{name}")];
    let matches = |path: &str| {
        trigger_matches_modified_files(
            &HookTrigger {
                paths: vec![path.to_string()],
                dirs: Vec::new(),
                operation: Vec::new(),
                packages: Vec::new()
            },
            &modified,
            &[]
        )
    };
    assert!(matches(name));
    assert!(matches("usr/lib/systemd/system/*.slice"));
    assert!(!matches("usr/lib/systemd/system/system-systemd/*"));
}

#[test]
fn test_hook_placeholder_trigger_matches_placeholder_file() {
    // Regression test for hooks never firing: manifests record
    // `${usrroot}/...` while triggers are placeholder globs.
    let trigger = HookTrigger {
        paths: vec!["${usrroot}/usr/share/fonts/**".to_string()],
        dirs: Vec::new(),
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files =
        vec!["${usrroot}/usr/share/fonts/TTF/example.ttf".to_string()];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_placeholder_trigger_matches_absolute_file() {
    // Old manifests may hold expanded absolute paths; placeholder triggers
    // must still match them.
    let trigger = HookTrigger {
        paths: vec!["${usrroot}/usr/share/fonts/**".to_string()],
        dirs: Vec::new(),
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec!["/usr/share/fonts/TTF/example.ttf".to_string()];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_placeholder_dir_trigger_matches() {
    let trigger = HookTrigger {
        paths: Vec::new(),
        dirs: vec!["${usrroot}/usr/share/icons".to_string()],
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files =
        vec!["${usrroot}/usr/share/icons/hicolor/index.theme".to_string()];

    assert!(trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_store_files_do_not_trigger_system_hooks() {
    let trigger = HookTrigger {
        paths: vec!["${usrroot}/usr/share/fonts/**".to_string()],
        dirs: Vec::new(),
        operation: Vec::new(),
        packages: Vec::new()
    };
    let modified_files = vec!["${pkgstore}/share/fonts/foo.ttf".to_string()];

    assert!(!trigger_matches_modified_files(
        &trigger,
        &modified_files,
        &[]
    ));
}

#[test]
fn test_hook_loading_is_deterministic_by_name() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home dir should be created");
    ctx.set_env_var("HOME", &home);
    common::TestContextGuard::set_sysroot(root.clone());

    let user_hooks = get_user_hooks_dir().expect("user hooks dir should exist");
    let system_hooks =
        get_system_hooks_dir().expect("system hooks dir should exist");
    fs::create_dir_all(&user_hooks).expect("user hooks dir should be created");
    fs::create_dir_all(&system_hooks)
        .expect("system hooks dir should be created");

    fs::write(
        user_hooks.join("zz-user.hook.yaml"),
        "name: order-test-z\ndescription: z\ntrigger:\n  paths: \
         [\"*\"]\naction:\n  when: PostTransaction\n  exec: echo z\n"
    )
    .expect("user hook should write");
    fs::write(
        system_hooks.join("aa-system.hook.yaml"),
        "name: order-test-a\ndescription: a\ntrigger:\n  paths: \
         [\"*\"]\naction:\n  when: PostTransaction\n  exec: echo a\n"
    )
    .expect("system hook should write");
    fs::write(
        user_hooks.join("mm-user.hook.yaml"),
        "name: order-test-m\ndescription: m\ntrigger:\n  paths: \
         [\"*\"]\naction:\n  when: PostTransaction\n  exec: echo m\n"
    )
    .expect("user hook should write");

    let hooks = load_unprivileged_hooks();
    let names: Vec<String> = hooks
        .into_iter()
        .filter(|h| h.name.starts_with("order-test-"))
        .map(|h| h.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "order-test-a".to_string(),
            "order-test-m".to_string(),
            "order-test-z".to_string()
        ]
    );
}

/// A hook of the system replaces a package's of the same name, and one of the
/// user replaces both. Only the package's is trusted for its signature.
#[test]
fn test_hook_loading_precedence() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home dir should be created");

    ctx.set_env_var("HOME", &home);
    common::TestContextGuard::set_sysroot(root.clone());

    let package_dir = get_store_base_dir(Scope::System)
        .expect("store dir should exist")
        .join("0000-fontconfig");
    let version_dir = package_dir.join("1.0.0-1");
    let package_hooks_dir = version_dir.join("hooks");
    let user_hooks_dir =
        get_user_hooks_dir().expect("user hooks dir should exist");
    let system_hooks_dir =
        get_system_hooks_dir().expect("system hooks dir should exist");
    for dir in [&package_hooks_dir, &user_hooks_dir, &system_hooks_dir] {
        fs::create_dir_all(dir).expect("hooks dir should be created");
    }
    fs::write(
        version_dir.join("manifest.json"),
        "{\"signature_verified\": true}"
    )
    .expect("manifest should write");
    link_latest(&package_dir, "1.0.0-1").expect("latest should link");

    for (dir, from) in [
        (&package_hooks_dir, "package"),
        (&system_hooks_dir, "system"),
        (&user_hooks_dir, "user")
    ] {
        fs::write(
            dir.join("fonts.hook.yaml"),
            format!(
                "name: fc-cache\ndescription: {from}\ntrigger:\n  paths: \
                 [\"*\"]\naction:\n  when: PostTransaction\n  exec: echo \
                 {from}\n"
            )
        )
        .expect("hook should write");

        let hooks = load_unprivileged_hooks();
        let found: Vec<(&str, bool)> = hooks
            .iter()
            .filter(|h| h.name == "fc-cache")
            .map(|h| (h.description.as_str(), h.from_verified_package))
            .collect();
        assert_eq!(found, [(from, from == "package")]);
    }
}
