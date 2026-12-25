//! Integration tests for `zoi pin` / `zoi unpin`.
//!
//! Pinning writes two stores at once - the upgrade guard in `pinned.json` and
//! the shim preference in the `versions:` map of `config.yaml` - so these tests
//! cover both halves and the unpin that has to undo them.

use std::collections::HashMap;
use std::fs;

use tempfile::tempdir;
use zoi::pkg::pin;

mod common;

fn write_pkg(root: &std::path::Path, bins: &str) -> String {
    let path = root.join("tool.pkg.lua");
    fs::write(
        &path,
        format!(
            r#"metadata({{ name = "tool", repo = "core", version = "1.0.0", description = "test fixture", types = {{"source"}}, bins = {bins}, maintainer = {{name="test", email="test"}} }})"#
        )
    )
    .expect("unwrap failed");
    path.to_str().expect("unwrap failed").to_string()
}

fn user_config() -> std::path::PathBuf {
    zoi::pkg::utils::get_user_config_dir()
        .expect("unwrap failed")
        .join("config.yaml")
}

/// Pinning must record the preferred global version for every binary the
/// package provides, so the shim resolves to the pinned version rather than
/// whatever happens to be latest.
#[test]
fn test_pin_records_global_versions_for_bins() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_spec = write_pkg(&root, r#"{"tool", "toolctl"}"#);

    zoi::cmd::pin::run(&pkg_spec, "1.0.0", true).expect("pin should succeed");

    let content = fs::read_to_string(user_config()).expect("unwrap failed");
    assert!(
        content.contains("tool: 1.0.0"),
        "expected a versions entry for 'tool', got:\n{content}"
    );
    assert!(
        content.contains("toolctl: 1.0.0"),
        "expected a versions entry for 'toolctl', got:\n{content}"
    );
}

/// A package that declares no `bins` still gets an entry keyed by its own
/// name, which covers the common case where binary and package share a name.
#[test]
fn test_pin_without_bins_falls_back_to_package_name() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_spec = write_pkg(&root, "nil");

    zoi::cmd::pin::run(&pkg_spec, "1.0.0", true).expect("pin should succeed");

    let content = fs::read_to_string(user_config()).expect("unwrap failed");
    assert!(
        content.contains("tool: 1.0.0"),
        "expected a versions entry for 'tool', got:\n{content}"
    );
}

/// Unpinning must clear both stores. Leaving the `versions:` entry behind
/// would keep pointing the shim at the unpinned version forever.
#[test]
fn test_unpin_clears_both_stores() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_spec = write_pkg(&root, r#"{"tool", "toolctl"}"#);

    zoi::cmd::pin::run(&pkg_spec, "1.0.0", true).expect("pin should succeed");
    assert!(
        pin::is_pinned("tool").expect("unwrap failed"),
        "precondition: package should be pinned"
    );

    zoi::cmd::unpin::run(&pkg_spec, true).expect("unpin should succeed");

    assert!(
        !pin::is_pinned("tool").expect("unwrap failed"),
        "pinned.json entry should be gone"
    );

    let cfg = zoi::pkg::config::read_user_config().expect("unwrap failed");
    assert!(
        !cfg.versions.contains_key("tool")
            && !cfg.versions.contains_key("toolctl"),
        "versions entries should be gone, got: {:?}",
        cfg.versions
    );
}

/// Unpinning one package must not disturb another package's preference for a
/// binary name they happen to share.
#[test]
fn test_unpin_preserves_other_packages_versions() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_spec = write_pkg(&root, r#"{"tool"}"#);

    // A second package's preference, as if a different package also shipped a
    // binary called "shared".
    let mut shared_versions: std::collections::HashMap<String, String> =
        HashMap::new();
    shared_versions.insert("shared".to_string(), "2.0.0".to_string());
    zoi::pkg::config::update_global_versions(shared_versions)
        .expect("unwrap failed");

    zoi::cmd::pin::run(&pkg_spec, "1.0.0", true).expect("pin should succeed");
    zoi::cmd::unpin::run(&pkg_spec, true).expect("unpin should succeed");

    let cfg = zoi::pkg::config::read_user_config().expect("unwrap failed");
    assert_eq!(
        cfg.versions.get("shared"),
        Some(&"2.0.0".to_string()),
        "another package's preference must survive, got: {:?}",
        cfg.versions
    );
}

/// A range that replaces a kept version ends the preference for that version
/// too: unpinning a range does not look for one.
#[test]
fn test_a_range_replacing_a_pin_forgets_its_version() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_spec = write_pkg(&root, r#"{"tool", "toolctl"}"#);

    zoi::cmd::pin::run(&pkg_spec, "1.0.0", true).expect("pin should succeed");
    zoi::cmd::pin::run_lock(
        &pkg_spec,
        &zoi::cmd::pin::LockRequest {
            max: Some("2.0.0"),
            ..Default::default()
        },
        true
    )
    .expect("range should replace the pin");
    zoi::cmd::unpin::run(&pkg_spec, true).expect("unpin should succeed");

    let cfg = zoi::pkg::config::read_user_config().expect("unwrap failed");
    assert!(
        cfg.versions.is_empty(),
        "versions entries should be gone, got: {:?}",
        cfg.versions
    );
}

/// What root holds, everyone's updates of the system leave alone. The user's
/// own copy of the package is not held by it.
#[test]
fn test_locks_of_the_system_hold_its_packages_for_users() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("ZOI_TEST", "1");
    ctx.set_env_var("HOME", root.join("home"));
    common::TestContextGuard::set_sysroot(root.join("sysroot"));

    let state = zoi::pkg::utils::get_system_state_dir();
    assert!(state.starts_with(&root), "{}", state.display());
    fs::create_dir_all(&state).expect("a state directory");
    fs::write(
        state.join("pinned.json"),
        r#"[{"source": "tool", "version": "1.0.0", "kind": "keep"}]"#
    )
    .expect("a lock of the system");

    let held = |scope| {
        pin::lock_for_scope("tool", scope)
            .expect("the locks are readable")
            .is_some()
    };
    assert!(held(zoi::pkg::types::Scope::System));
    assert!(!held(zoi::pkg::types::Scope::User));
    assert_eq!(
        pin::get_system_pinned_packages()
            .expect("the locks are readable")
            .len(),
        1
    );
}

/// A damaged file must not silently unpin everything, nor be overwritten.
#[test]
fn a_damaged_pin_file_is_an_error() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(true);
    let state = zoi::pkg::utils::get_user_state_dir().expect("state dir");
    fs::create_dir_all(&state).expect("state dir");
    let path = state.join("pinned.json");
    let damaged = r#"[{ "source": "tool", "ver"#;
    fs::write(&path, damaged).expect("write");

    let err = pin::get_pinned_packages().expect_err("damaged");
    assert!(err.to_string().contains("pinned.json"), "{err}");
    assert!(zoi::cmd::unpin::run("tool", true).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), damaged);
}

/// A version that is a date ends in a day, not in a revision.
#[test]
fn a_pin_to_a_date_allows_only_that_day() {
    let lock = |version: &str| pin::PinnedPackage {
        source: "tool".to_string(),
        version: version.to_string(),
        kind: pin::LockKind::Keep
    };
    let allows = |pinned: &str, version: &str| {
        lock(pinned).allows(version, |_, _| false)
    };
    assert!(allows("2026-12-07", "2026-12-07"));
    assert!(allows("2026-12-07", "2026-12-07-1"));
    assert!(allows("2026-12-07-1", "2026-12-07-2"));
    assert!(!allows("2026-12-07", "2026-12-09"));
    assert!(!allows("2026-12-07", "2026-12-09-1"));
    assert!(allows("1.2", "1_1.2-3"));
}
