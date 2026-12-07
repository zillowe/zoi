//! Security regression tests for the Bubblewrap sandboxes.
//!
//! Covers: runtime-sandbox write paths restricted to the user's home and the
//! package's data directories, refusal to forward secret-looking environment
//! variables, and the restricted device/sysfs setup for sysroot builds.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi_sandbox::{
    RootProfile, is_sensitive_env_var, resolve_sandbox_write_path,
    wrap_command_in_root_with_profile
};

mod common;

#[test]
fn secret_looking_env_vars_are_never_forwarded() {
    for name in [
        "GPG_PASSWORD",
        "ZOI_SIGNING_PASSWORD",
        "ZOI_SIGNING_KEY",
        "GITHUB_TOKEN",
        "NPM_TOKEN",
        "AWS_ACCESS_KEY_ID",
        "AWS_PROFILE",
        "MY_SECRET",
        "SIGNING_KEY",
        "DB_PASSWORD",
        "SSH_AUTH_SOCK",
        "github_token"
    ] {
        assert!(is_sensitive_env_var(name), "{name} should be blocked");
    }
    for name in [
        "LANG",
        "EDITOR",
        "MY_APP_MODE",
        "DISPLAY",
        "KEYBOARD_LAYOUT"
    ] {
        assert!(!is_sensitive_env_var(name), "{name} should be allowed");
    }
}

#[test]
fn write_paths_must_stay_inside_home_or_package_dirs() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let store = tmp.path().join("store").join("pkg");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&store).expect("store");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));

    for ok in ["~/.config/app/", "~/.cache/app/state.db"] {
        assert!(
            resolve_sandbox_write_path(ok, &store).is_ok(),
            "{ok} should be allowed"
        );
    }
    let in_store = store.join("var");
    assert!(
        resolve_sandbox_write_path(in_store.to_str().expect("utf-8"), &store)
            .is_ok()
    );

    let outside = tmp.path().join("outside").join("file");
    for bad in [
        "/etc/zoi-fixsec-should-not-exist".to_string(),
        "~/../escape".to_string(),
        "~/".to_string(),
        "relative/path".to_string(),
        outside.display().to_string()
    ] {
        assert!(
            resolve_sandbox_write_path(&bad, &store).is_err(),
            "{bad} should be rejected"
        );
    }
    assert!(!Path::new("/etc/zoi-fixsec-should-not-exist").exists());
    assert!(!outside.exists());
}

#[test]
fn sysroot_builds_get_no_host_devices_and_read_only_sys() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let tmp = tempdir().expect("tempdir");
    let env: HashMap<String, String> = HashMap::new();

    let args_of = |profile| -> Vec<String> {
        let cmd = wrap_command_in_root_with_profile(
            tmp.path(),
            Path::new("/bin/true"),
            &[],
            &env,
            &[],
            false,
            profile
        )
        .expect("command should be built");
        cmd.get_args()
            .map(OsStr::to_string_lossy)
            .map(std::borrow::Cow::into_owned)
            .collect()
    };

    let build = args_of(RootProfile::Build);
    assert!(!build.iter().any(|a| a == "--dev-bind"));
    assert!(
        build.windows(2).any(
            |w| matches!(w, [flag, dev] if flag == "--dev" && dev == "/dev")
        ),
        "{build:?}"
    );
    assert!(
        build.windows(3).any(|w| matches!(
            w,
            [flag, src, dst]
                if flag == "--ro-bind" && src == "/sys" && dst == "/sys"
        )),
        "{build:?}"
    );
    assert!(build.iter().any(|a| a == "--share-net"));
    // Builds keep the sysroot's /tmp, on disk: a tmpfs there held whole
    // build trees in memory (rust ran out of space).
    let tmpfs_tmp = |args: &[String]| {
        args.windows(2).any(
            |w| matches!(w, [flag, dir] if flag == "--tmpfs" && dir == "/tmp")
        )
    };
    assert!(!tmpfs_tmp(&build), "{build:?}");

    // Hooks/exec/shell keep hardware access, and get a fresh /tmp.
    let system = args_of(RootProfile::System);
    assert!(system.windows(3).any(|w| matches!(
        w,
        [flag, src, dst]
            if flag == "--dev-bind" && src == "/dev" && dst == "/dev"
    )));
    assert!(tmpfs_tmp(&system), "{system:?}");
}

/// A root whose /var/run is a symlink (to /run, as Parlex's filesystem
/// package makes it) must not get a tmpfs mounted onto it: bwrap refuses to
/// mount on a symlink, which stopped every hook and chroot in such a root.
#[test]
#[cfg(target_os = "linux")]
fn var_run_symlink_is_not_mounted_over() {
    if !zoi_core::utils::command_exists("bwrap") {
        eprintln!("skipping: bwrap not installed");
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(root.path().join("var")).expect("mkdir");
    std::fs::create_dir_all(root.path().join("run")).expect("mkdir");
    std::os::unix::fs::symlink("../run", root.path().join("var/run"))
        .expect("symlink");

    let command = zoi_sandbox::wrap_command_in_root(
        root.path(),
        std::path::Path::new("/bin/true"),
        &[],
        &std::collections::HashMap::<String, String>::new(),
        &[],
        false
    )
    .expect("command");
    let args: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    let mounts_var_run = args.windows(2).any(
        |w| matches!(w, [flag, dest] if flag == "--tmpfs" && dest == "/var/run")
    );
    assert!(!mounts_var_run, "{args:?}");
}

#[test]
fn only_interactive_commands_keep_the_terminal() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let tmp = tempdir().expect("tempdir");
    let env: HashMap<String, String> = HashMap::new();
    let args = |cmd: std::process::Command| -> Vec<String> {
        cmd.get_args()
            .map(OsStr::to_string_lossy)
            .map(std::borrow::Cow::into_owned)
            .collect()
    };

    // Package code is cut off from the terminal (no TIOCSTI injection).
    let plain = args(
        zoi_sandbox::wrap_command_in_root(
            tmp.path(),
            Path::new("/bin/true"),
            &[],
            &env,
            &[],
            false
        )
        .expect("command should be built")
    );
    assert!(plain.iter().any(|a| a == "--new-session"), "{plain:?}");

    // The chroot's shell keeps it, for job control.
    let interactive = args(
        zoi_sandbox::wrap_interactive_command_in_root(
            tmp.path(),
            Path::new("/bin/bash"),
            &[],
            &env,
            &[]
        )
        .expect("command should be built")
    );
    assert!(
        !interactive.iter().any(|a| a == "--new-session"),
        "{interactive:?}"
    );
}

/// Build sandboxes share the host's network, so they must also get the
/// host's resolver configuration: the sysroot's own `/etc/resolv.conf` (the
/// `filesystem` package's placeholder, or a symlink) names no nameserver,
/// and every download in `prepare()` failed to resolve its host.
#[test]
fn build_sandboxes_get_the_hosts_resolver() {
    if !zoi_core::utils::command_exists("bwrap") {
        eprintln!("skipping: bwrap not installed");
        return;
    }
    if !Path::new("/etc/resolv.conf").exists() {
        eprintln!("skipping: the host has no /etc/resolv.conf");
        return;
    }
    let root = tempdir().expect("tempdir");
    fs::create_dir_all(root.path().join("etc")).expect("mkdir");
    // bwrap cannot mount onto a symlink: it must be replaced by a file.
    std::os::unix::fs::symlink(
        "../run/systemd/resolve/stub-resolv.conf",
        root.path().join("etc/resolv.conf")
    )
    .expect("symlink");
    let env: HashMap<String, String> = HashMap::new();

    let args_of = |profile| -> Vec<String> {
        wrap_command_in_root_with_profile(
            root.path(),
            Path::new("/bin/true"),
            &[],
            &env,
            &[],
            false,
            profile
        )
        .expect("command should be built")
        .get_args()
        .map(OsStr::to_string_lossy)
        .map(std::borrow::Cow::into_owned)
        .collect()
    };
    let binds_resolver = |args: &[String]| {
        args.windows(3).any(|w| {
            matches!(
                w,
                [flag, src, dst]
                    if flag == "--ro-bind"
                        && src == "/etc/resolv.conf"
                        && dst == "/etc/resolv.conf"
            )
        })
    };

    let build = args_of(RootProfile::Build);
    assert!(binds_resolver(&build), "{build:?}");
    assert!(
        fs::symlink_metadata(root.path().join("etc/resolv.conf"))
            .expect("resolv.conf")
            .file_type()
            .is_file(),
        "the symlink must be replaced by a file bwrap can mount onto"
    );

    // Hooks, exec and shell run in the system itself, with its own DNS.
    let system = args_of(RootProfile::System);
    assert!(!binds_resolver(&system), "{system:?}");
}

/// A `--pure` build binds the host's Zoi binary read-only, alone. Binding its
/// directory (`/usr/bin` in CI) put every host tool ahead of the sysroot's on
/// `PATH`, so gpgme's tests ran the host's `gpg` against the sysroot's
/// libraries, and the writable bind let a build change host binaries.
#[test]
fn build_sandbox_binds_read_only_files_read_only() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let root = tempdir().expect("tempdir");
    let host = tempdir().expect("tempdir");
    let zoi = host.path().join("zoi");
    fs::write(&zoi, "").expect("write");
    let work = host.path().join("work");
    fs::create_dir_all(&work).expect("mkdir");

    let command = zoi_sandbox::wrap_build_command_in_root(
        root.path(),
        Path::new("/zoi_bin/zoi"),
        &[],
        &HashMap::<String, String>::new(),
        &[(work.clone(), "/work".into())],
        &[(zoi.clone(), "/zoi_bin/zoi".into())],
        false
    )
    .expect("command should be built");
    let args: Vec<String> = command
        .get_args()
        .map(OsStr::to_string_lossy)
        .map(std::borrow::Cow::into_owned)
        .collect();
    let bound = |flag: &str, src: &Path, dst: &str| {
        args.windows(3).any(|w| {
            matches!(w, [f, s, d]
                if f == flag && Path::new(s) == src && d == dst)
        })
    };

    assert!(bound("--ro-bind", &zoi, "/zoi_bin/zoi"), "{args:?}");
    assert!(!bound("--bind", &zoi, "/zoi_bin/zoi"), "{args:?}");
    assert!(bound("--bind", &work, "/work"), "{args:?}");
    assert!(
        !args.iter().any(|a| a == "/zoi_bin"),
        "no directory is bound at /zoi_bin: {args:?}"
    );
}
