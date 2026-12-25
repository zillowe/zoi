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
    wrap_command, wrap_command_in_root_with_profile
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
        "CI_REPOSITORY_URL",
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
    // As root nothing is unshared that is not named.
    let has = |flag: &str| build.iter().any(|arg| arg == flag);
    assert!(!has("--unshare-net"), "{build:?}");
    assert_eq!(has("--share-net"), has("--unshare-all"), "{build:?}");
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
        false,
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

    // Asked for without a network.
    assert!(!args.iter().any(|a| a == "--share-net"), "{args:?}");
    assert!(
        args.iter()
            .any(|a| a == "--unshare-net" || a == "--unshare-all"),
        "{args:?}"
    );
    assert!(bound("--ro-bind", &zoi, "/zoi_bin/zoi"), "{args:?}");
    assert!(!bound("--bind", &zoi, "/zoi_bin/zoi"), "{args:?}");
    assert!(bound("--bind", &work, "/work"), "{args:?}");
    assert!(
        !args.iter().any(|a| a == "/zoi_bin"),
        "no directory is bound at /zoi_bin: {args:?}"
    );
}

/// Bubblewrap is process 1 of the sandbox, and the program can read its
/// environment there.
#[test]
fn secrets_are_not_in_the_environment_of_bubblewrap_itself() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("ZOI_SIGNING_PASSWORD", "dummy-passphrase");
    let tmp = tempdir().expect("tempdir");
    let config = zoi_core::types::SandboxConfig {
        enabled: true,
        system: true,
        ..Default::default()
    };
    let output = wrap_command(
        Path::new("/bin/cat"),
        &["/proc/1/environ".to_string()],
        &config,
        tmp.path()
    )
    .expect("command should be built")
    .output()
    .expect("bwrap should start");
    // Fails where unprivileged namespaces are not allowed.
    if !output.status.success() {
        println!("Skipping: bwrap does not work here");
        return;
    }
    let environ = String::from_utf8_lossy(&output.stdout);
    assert!(!environ.contains("dummy-passphrase"), "{environ}");
}

/// A program started in the home directory (or above it) must not get to
/// write `~/.bashrc`.
#[test]
fn the_working_directory_is_not_shared_when_it_holds_the_home() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let base = tmp.path().canonicalize().expect("canonical temp dir");
    let home = base.join("home");
    let project = home.join("project");
    fs::create_dir_all(&project).expect("project");
    ctx.set_env_var("HOME", &home);
    let config = zoi_core::types::SandboxConfig {
        enabled: true,
        cwd: true,
        ..Default::default()
    };
    let mut shares = |dir: &Path| {
        ctx.set_current_dir(dir);
        let cmd = wrap_command(Path::new("/bin/true"), &[], &config, &base)
            .expect("command should be built");
        let args: Vec<&OsStr> = cmd.get_args().collect();
        args.windows(2).any(
            |w| matches!(w, [flag, src] if *flag == "--bind" && *src == dir)
        )
    };
    assert!(shares(&project));
    assert!(!shares(&home));
    assert!(!shares(&base));
    assert!(!shares(Path::new("/")));
}

/// A 32-bit program would be killed by the system call filter, so it gets
/// none, as with `multiarch`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[test]
fn only_native_programs_get_a_system_call_filter() {
    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let tmp = tempdir().expect("tempdir");
    let native = tmp.path().join("native");
    let foreign = tmp.path().join("foreign");
    fs::write(&native, b"\x7fELF\x02\x01\x01").expect("native");
    fs::write(&foreign, b"\x7fELF\x01\x01\x01").expect("foreign");
    let filtered = |exe: &Path, multiarch: bool| {
        let config = zoi_core::types::SandboxConfig {
            enabled: true,
            multiarch,
            ..Default::default()
        };
        wrap_command(exe, &[], &config, tmp.path())
            .expect("command should be built")
            .get_args()
            .any(|arg| arg == "--seccomp")
    };
    assert!(filtered(&native, false));
    assert!(!filtered(&native, true));
    assert!(!filtered(&foreign, false));
}

/// Each desktop option shares its own socket and nothing else, and what the
/// system does not have is left out.
#[cfg(target_os = "linux")]
#[test]
fn desktop_options_share_one_socket_each() {
    use std::os::unix::net::UnixListener;

    use zoi_core::types::SandboxConfig;

    if !zoi_core::utils::command_exists("bwrap") {
        println!("Skipping: bwrap not installed");
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let runtime = tmp.path().canonicalize().expect("canonical temp dir");
    let home = runtime.join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_RUNTIME_DIR", &runtime);
    ctx.set_env_var("WAYLAND_DISPLAY", "wayland-7");
    // No such server, and no session bus.
    ctx.set_env_var("DISPLAY", ":4294967295");
    ctx.set_env_var("XAUTHORITY", runtime.join("cookie"));
    ctx.remove_env_var("DBUS_SESSION_BUS_ADDRESS");
    fs::create_dir_all(runtime.join("pulse")).expect("pulse");
    let _sockets = ["wayland-7", "pulse/native", "other"]
        .map(|name| UnixListener::bind(runtime.join(name)).expect("socket"));
    fs::write(runtime.join("cookie"), "cookie").expect("cookie");

    let shared = |config: SandboxConfig| -> Vec<String> {
        let command = wrap_command(
            Path::new("/bin/true"),
            &[],
            &SandboxConfig {
                enabled: true,
                ..config
            },
            Path::new("/nonexistent")
        )
        .expect("command should be built");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let prefix = format!("{}/", runtime.display());
        args.windows(3)
            .filter_map(|w| match w {
                [option, from, to] if option == "--ro-bind" && from == to => {
                    from.strip_prefix(&prefix).map(str::to_string)
                }
                _ => None
            })
            .collect()
    };
    assert_eq!(
        shared(SandboxConfig::default()),
        [] as [std::string::String; 0]
    );
    assert_eq!(
        shared(SandboxConfig {
            wayland: true,
            ..Default::default()
        }),
        ["wayland-7"]
    );
    assert_eq!(
        shared(SandboxConfig {
            audio: true,
            ..Default::default()
        }),
        ["pulse/native"]
    );
    assert_eq!(
        shared(SandboxConfig {
            x11: true,
            ..Default::default()
        }),
        ["cookie"]
    );
    assert_eq!(
        shared(SandboxConfig {
            dbus: Some(zoi_core::types::DbusAccess::default()),
            ..Default::default()
        }),
        [] as [std::string::String; 0]
    );
}
