//! `zoi system apply` without packages: accounts and settings applied to a
//! fake root, and undone when they leave `system.lua`.
use std::fs;

use tempfile::TempDir;
use zoi_system::apply::{apply_configuration, read_applied_state};
use zoi_system::config::{KeyboardConfig, SystemConfig, UserConfig};

/// A configuration with a hostname, a keyboard layout and one user.
fn config() -> SystemConfig {
    let mut config = SystemConfig::default();
    config.system.hostname = Some("box".to_string());
    config.system.keyboard = Some(KeyboardConfig {
        layout: Some("de".to_string()),
        ..KeyboardConfig::default()
    });
    config
        .users
        .insert("alice".to_string(), UserConfig::default());
    config
}

#[test]
fn what_leaves_system_lua_is_undone() {
    let root = TempDir::new().expect("root");
    let r = root.path();

    let first = apply_configuration(r, &config(), false);
    assert!(first.problems().is_empty(), "{:?}", first.problems());
    assert!(r.join("etc/hostname").exists());
    assert!(r.join("etc/X11/xorg.conf.d/00-keyboard.conf").exists());
    assert!(r.join("home/alice").is_dir());
    let state = read_applied_state(r);
    assert_eq!(state.users, vec!["alice".to_string()]);
    assert_eq!(state.groups, vec!["alice".to_string()]);

    // The same configuration again changes nothing.
    let again = apply_configuration(r, &config(), false);
    assert!(again.accounts.is_empty(), "{:?}", again.accounts);
    assert_eq!(again.settings.changed, Vec::<String>::new());
    assert_eq!(again.settings.removed, Vec::<String>::new());

    // Keyboard and user dropped.
    let mut smaller = config();
    smaller.system.keyboard = None;
    smaller.users.clear();
    let outcome = apply_configuration(r, &smaller, false);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(!r.join("etc/X11/xorg.conf.d/00-keyboard.conf").exists());
    assert!(r.join("etc/hostname").exists());
    assert_eq!(outcome.accounts.removed_users, vec!["alice".to_string()]);
    assert_eq!(outcome.accounts.removed_groups, vec!["alice".to_string()]);
    let passwd = fs::read_to_string(r.join("etc/passwd")).expect("passwd");
    assert!(!passwd.contains("alice"), "{passwd}");
    assert!(r.join("home/alice").is_dir(), "the home is kept");
    let state = read_applied_state(r);
    assert_eq!(state.users, Vec::<String>::new());
    assert_eq!(state.groups, Vec::<String>::new());
}

#[test]
fn accounts_created_by_hand_are_never_removed() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    fs::create_dir_all(r.join("etc")).expect("etc");
    fs::write(r.join("etc/passwd"), "bob:x:1500:1500::/home/bob:/bin/sh\n")
        .expect("passwd");
    let outcome = apply_configuration(r, &SystemConfig::default(), false);
    assert_eq!(outcome.accounts.removed_users, Vec::<String>::new());
    let passwd = fs::read_to_string(r.join("etc/passwd")).expect("passwd");
    assert!(passwd.contains("bob:"), "{passwd}");
}

#[test]
fn a_dry_run_reads_and_writes_only_the_root() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let outcome = apply_configuration(r, &config(), true);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(!r.join("etc/passwd").exists());
    assert!(!r.join("etc/hostname").exists());
    assert!(!r.join(zoi_system::apply::APPLIED_STATE).exists());
}

#[test]
fn desktop_is_reported_as_not_acted_on() {
    let root = TempDir::new().expect("root");
    let mut config = SystemConfig::default();
    config.system.desktop = Some("gnome".to_string());
    let outcome = apply_configuration(root.path(), &config, true);
    assert!(outcome.warnings.iter().any(|w| w.contains("desktop")));
}
