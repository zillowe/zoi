//! Secure sandboxing for Zoi using Bubblewrap.
//!
//! This crate provides utilities to wrap commands in isolated environments
//! on Linux, ensuring that packages can run with restricted access to the
//! host system.

#[macro_use]
extern crate zoi_core;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, anyhow};
use zoi_core::types::SandboxConfig;

#[cfg(target_os = "linux")]
mod desktop;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
mod seccomp;

/// A `bwrap` command that starts without Zoi's own environment.
///
/// Bubblewrap stays as process 1 of the sandbox, so the program in it can
/// read the environment `bwrap` was started with from `/proc/1/environ`:
/// `--clearenv` only applies to the program. Only `PATH` is kept, to find
/// `bwrap` itself. What the program may see is passed with `--setenv`, or
/// set on this command.
#[must_use]
pub fn bwrap_command() -> Command {
    let mut bwrap = Command::new("bwrap");
    bwrap.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        bwrap.env("PATH", path);
    }
    bwrap
}

/// Wraps a command in a secure Linux sandbox using Bubblewrap (bwrap).
///
/// Default-Deny Security Model:
/// - The environment is completely isolated (empty root, no host files).
/// - Only the package's own store directory is mounted read-only by default.
/// - All other resources (Network, System Libraries, Home Data, Desktop) must
///   be explicitly requested in the `SandboxConfig` within the package
///   definition.
///
/// On Linux the program also runs without capabilities and under a system
/// call filter, unless `sandbox.multiarch` is set or it is a 32-bit program.
///
/// This prevents malicious or buggy applications from accessing sensitive
/// user data like SSH keys or personal documents.
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not installed on the system.
/// - The `SandboxConfig` contains invalid home directory expansions.
/// - Required system resources cannot be accessed or created.
/// - The system call filter cannot be made.
pub fn wrap_command(
    original_exe: &Path,
    args: &[String],
    config: &SandboxConfig,
    pkg_store_path: &Path
) -> Result<Command> {
    if !config.enabled {
        let mut cmd = Command::new(original_exe);
        cmd.args(args);
        return Ok(cmd);
    }

    if !zoi_core::utils::command_exists("bwrap") {
        return Err(anyhow!(
            "Bubblewrap ('bwrap') is required for sandboxing but was not \
             found on your system. Please install it."
        ));
    }

    let mut bwrap = bwrap_command();

    if config.x11 {
        // X11 programs hand the server their pictures in shared memory, for
        // which both have to be in the same IPC namespace.
        bwrap.args([
            "--unshare-user-try",
            "--unshare-pid",
            "--unshare-uts",
            "--unshare-cgroup-try"
        ]);
        if !config.network {
            bwrap.arg("--unshare-net");
        }
    } else {
        bwrap.arg("--unshare-all");
        if config.network {
            bwrap.arg("--share-net");
        }
    }
    bwrap.arg("--new-session");
    // Only matters when root starts the program: others have none to drop.
    bwrap.arg("--cap-drop").arg("ALL");

    bwrap.arg("--tmpfs").arg("/");

    if config.system {
        for dir in &["/usr", "/lib", "/lib64", "/bin", "/sbin"] {
            let path = Path::new(dir);
            if path.exists() {
                bwrap.arg("--ro-bind").arg(dir).arg(dir);
            }
        }

        for file in &["/etc/resolv.conf", "/etc/hosts", "/etc/localtime"] {
            let path = Path::new(file);
            if path.exists() {
                bwrap.arg("--ro-bind").arg(file).arg(file);
            }
        }

        for dir in
            &["/etc/ssl", "/etc/pki", "/etc/ca-certificates", "/etc/fonts"]
        {
            let path = Path::new(dir);
            if path.exists() {
                bwrap.arg("--ro-bind").arg(dir).arg(dir);
            }
        }

        bwrap.arg("--dev").arg("/dev");
        bwrap.arg("--proc").arg("/proc");
        bwrap.arg("--tmpfs").arg("/tmp");
        bwrap.arg("--tmpfs").arg("/var");
        bwrap.arg("--tmpfs").arg("/run");
    }

    bwrap
        .arg("--ro-bind")
        .arg(pkg_store_path)
        .arg(pkg_store_path);

    if config.cwd
        && let Ok(cwd) = std::env::current_dir()
    {
        if exposes_home(&cwd) {
            eprintln!(
                "Warning: not sharing {} with the sandbox: it holds your \
                 whole home directory. Start the program in one of its \
                 subdirectories to work on files there.",
                cwd.display()
            );
            bwrap.arg("--chdir").arg("/");
        } else {
            bwrap.arg("--bind").arg(&cwd).arg(&cwd);
            bwrap.arg("--chdir").arg(&cwd);
        }
    }

    for path_str in &config.read {
        let path = expand_home(path_str)?;
        if path.exists() {
            bwrap.arg("--ro-bind").arg(&path).arg(&path);
        }
    }

    for path_str in &config.write {
        // Write paths come from package metadata. Only paths inside the
        // user's home (but not the home directory itself), Zoi's user data
        // directory or the package's own store directory are honoured, and
        // nothing is created on the host before that check passes.
        let path = match resolve_sandbox_write_path(path_str, pkg_store_path) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("Warning: ignoring sandbox write path: {e}");
                continue;
            }
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if !path.exists() {
            if path_str.ends_with('/') {
                let _ = std::fs::create_dir_all(&path);
            } else {
                let _ = std::fs::File::create(&path);
            }
        }
        if !path.exists() {
            continue;
        }
        bwrap.arg("--bind").arg(&path).arg(&path);
    }

    bwrap.arg("--clearenv");

    if let Ok(path) = std::env::var("PATH") {
        bwrap.arg("--setenv").arg("PATH").arg(path);
    }
    if let Some(home) = zoi_core::utils::get_user_home() {
        bwrap
            .arg("--setenv")
            .arg("HOME")
            .arg(home.to_string_lossy().to_string());
    }
    bwrap.arg("--setenv").arg("TERM").arg(
        std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_string())
    );

    if config.system {
        // Not the addresses of D-Bus: one can be an abstract socket, which a
        // program with the network reaches. `sandbox.dbus` sets its own.
        let passthrough_vars = [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "XDG_SESSION_TYPE",
            "LANG",
            "LC_ALL",
            "USER"
        ];
        for var in &passthrough_vars {
            if let Ok(val) = std::env::var(var) {
                bwrap.arg("--setenv").arg(var).arg(val);
            }
        }
    }

    for var in &config.env {
        if is_sensitive_env_var(var) {
            eprintln!(
                "Warning: not forwarding sensitive environment variable \
                 '{var}' into the sandbox."
            );
            continue;
        }
        if let Ok(val) = std::env::var(var) {
            bwrap.arg("--setenv").arg(var).arg(val);
        }
    }

    #[cfg(target_os = "linux")]
    desktop::share(&mut bwrap, config);

    bwrap.arg("--die-with-parent");

    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))]
    seccomp::add_filter(&mut bwrap, original_exe, config)?;

    bwrap.arg("--").arg(original_exe);
    bwrap.args(args);

    Ok(bwrap)
}

/// Whether sharing `dir` would share the user's whole home directory: it is
/// the home directory or above it (`/` included). A program that can write
/// `~/.bashrc` is not confined.
fn exposes_home(dir: &Path) -> bool {
    let dir = canonical_or_self(dir);
    dir.parent().is_none()
        || zoi_core::utils::get_user_home()
            .is_some_and(|home| canonical_or_self(&home).starts_with(&dir))
}

/// Selects how much of the host a sysroot sandbox may touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootProfile {
    /// Root hooks, `exec` and `shell` inside a sysroot. Host devices are
    /// bound (`--dev-bind /dev`) and `/sys` is writable, because tools such as
    /// bootloader installers need real hardware access.
    System,
    /// Package builds (`--pure`). Only a minimal, synthetic `/dev` is provided
    /// (`--dev /dev`) and `/sys` is mounted read-only. Networking is kept so
    /// builds can fetch sources.
    Build
}

/// Wraps a command in a sysroot (chroot-like) using Bubblewrap on Linux.
///
/// This binds the host's sysroot directory to '/' in the sandbox,
/// and provides access to essential system devices and kernels (/dev, /proc,
/// /sys). It uses [`RootProfile::System`]; package builds should use
/// [`wrap_command_in_root_with_profile`] with [`RootProfile::Build`].
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not found.
/// - The sysroot path cannot be canonicalized.
/// - Essential directories cannot be created in the sysroot.
pub fn wrap_command_in_root<S: std::hash::BuildHasher>(
    sysroot: &Path,
    exe_inside_root: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String, S>,
    extra_binds: &[(PathBuf, PathBuf)],
    fakeroot: bool
) -> Result<Command> {
    wrap_command_in_root_with_profile(
        sysroot,
        exe_inside_root,
        args,
        env,
        extra_binds,
        fakeroot,
        RootProfile::System
    )
}

/// Wraps a command in a sysroot using Bubblewrap with an explicit
/// [`RootProfile`].
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not found.
/// - The sysroot path cannot be canonicalized.
/// - Essential directories cannot be created in the sysroot.
pub fn wrap_command_in_root_with_profile<S: std::hash::BuildHasher>(
    sysroot: &Path,
    exe_inside_root: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String, S>,
    extra_binds: &[(PathBuf, PathBuf)],
    fakeroot: bool,
    profile: RootProfile
) -> Result<Command> {
    wrap_in_root(
        sysroot,
        exe_inside_root,
        args,
        env,
        extra_binds,
        &[],
        fakeroot,
        profile,
        true,
        true
    )
}

/// Wraps the script of a hook in a sysroot, run by its `/bin/bash`.
///
/// Without `network` it only has a loopback device.
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not found.
/// - The sysroot path cannot be canonicalized.
/// - Essential directories cannot be created in the sysroot.
pub fn wrap_hook_in_root<S: std::hash::BuildHasher>(
    sysroot: &Path,
    script: &str,
    env: &std::collections::HashMap<String, String, S>,
    fakeroot: bool,
    profile: RootProfile,
    network: bool
) -> Result<Command> {
    wrap_in_root(
        sysroot,
        Path::new("/bin/bash"),
        &["-c".to_string(), script.to_string()],
        env,
        &[],
        &[],
        fakeroot,
        profile,
        true,
        network
    )
}

/// Whether Bubblewrap can start a program of the root `root` without the
/// network, which some containers and systems do not allow.
#[must_use]
pub fn can_cut_network(root: &Path) -> bool {
    bwrap_command()
        .args(["--unshare-net", "--ro-bind"])
        .arg(root)
        .args(["/", "--", "/bin/sh", "-c", ":"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Wraps a package build (`--pure`) in a sysroot with
/// [`RootProfile::Build`].
///
/// `extra_binds` are writable (the package and output directories);
/// `ro_binds` are read-only, for host files the build may run but must not
/// change, such as the Zoi binary. Bind single files there, not their
/// directories: a directory such as the host's `/usr/bin` would put every
/// host tool in front of the sysroot's. Without `network` the build only has
/// a loopback device.
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not found.
/// - The sysroot path cannot be canonicalized.
/// - Essential directories cannot be created in the sysroot.
pub fn wrap_build_command_in_root<S: std::hash::BuildHasher>(
    sysroot: &Path,
    exe_inside_root: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String, S>,
    extra_binds: &[(PathBuf, PathBuf)],
    ro_binds: &[(PathBuf, PathBuf)],
    fakeroot: bool,
    network: bool
) -> Result<Command> {
    wrap_in_root(
        sysroot,
        exe_inside_root,
        args,
        env,
        extra_binds,
        ro_binds,
        fakeroot,
        RootProfile::Build,
        true,
        network
    )
}

/// Wraps an interactive command, such as the shell of
/// `zoi system distro chroot`, in a sysroot with [`RootProfile::System`].
///
/// Unlike [`wrap_command_in_root`] it keeps the caller's session
/// (`--new-session` is not passed), so the command has the terminal as its
/// controlling terminal and a shell gets job control. `--new-session`
/// protects the terminal from a sandboxed program injecting input into it
/// (`TIOCSTI`), which matters for package code but not for a shell the user
/// opened in their own system.
///
/// # Errors
///
/// Returns an error if:
/// - Bubblewrap (`bwrap`) is not found.
/// - The sysroot path cannot be canonicalized.
/// - Essential directories cannot be created in the sysroot.
pub fn wrap_interactive_command_in_root<S: std::hash::BuildHasher>(
    sysroot: &Path,
    exe_inside_root: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String, S>,
    extra_binds: &[(PathBuf, PathBuf)]
) -> Result<Command> {
    wrap_in_root(
        sysroot,
        exe_inside_root,
        args,
        env,
        extra_binds,
        &[],
        false,
        RootProfile::System,
        false,
        true
    )
}

/// The Bubblewrap command shared by the `wrap_*_in_root` functions;
/// `extra_binds` are bound writable and `ro_binds` read-only, and
/// `new_session` starts the command in a new session without a controlling
/// terminal, and `network` shares the host's network.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
fn wrap_in_root<S: std::hash::BuildHasher>(
    sysroot: &Path,
    exe_inside_root: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String, S>,
    extra_binds: &[(PathBuf, PathBuf)],
    ro_binds: &[(PathBuf, PathBuf)],
    fakeroot: bool,
    profile: RootProfile,
    new_session: bool,
    network: bool
) -> Result<Command> {
    if !zoi_core::utils::command_exists("bwrap") {
        return Err(anyhow!(
            "Bubblewrap ('bwrap') is required for sysroot execution but was \
             not found. Please install it."
        ));
    }

    let actual_sysroot = if sysroot.exists() {
        std::fs::canonicalize(sysroot)?
    } else {
        sysroot.to_path_buf()
    };

    // Ensure essential mount point directories exist in the sysroot
    // bwrap will fail if the mount destination does not exist.
    for dir in &["dev", "proc", "sys", "run", "tmp", "var/run", "root"] {
        let path = actual_sysroot.join(dir);
        if !path.exists() {
            let _ = std::fs::create_dir_all(&path);
        }
    }

    let mut bwrap = bwrap_command();

    // Standard isolation flags. As real root, everything except a user
    // namespace: inside one, root loses its override of file permissions for
    // host users it does not map, so a target under a private home
    // (`/home/<user>` is often 0700) could not even be reached
    // ("Can't find source path ...: Permission denied"). Root can create the
    // other namespaces and mounts without one.
    if zoi_core::utils::is_effective_root() {
        bwrap.arg("--unshare-ipc");
        bwrap.arg("--unshare-pid");
        bwrap.arg("--unshare-uts");
        bwrap.arg("--unshare-cgroup-try");
        if !network {
            bwrap.arg("--unshare-net");
        }
    } else {
        bwrap.arg("--unshare-all");
        if network {
            bwrap.arg("--share-net");
        }
    }
    if new_session {
        bwrap.arg("--new-session");
    }

    if fakeroot {
        bwrap.arg("--uid").arg("0");
        bwrap.arg("--gid").arg("0");
    }

    // Bind the sysroot to /
    bwrap.arg("--bind").arg(&actual_sysroot).arg("/");

    // Provide merged-usr layout inside the sandbox.
    // If the guest has real directories at /bin, /lib, etc., we bind mount the
    // usr/ counterparts over them. If they are missing or broken absolute
    // symlinks, we force create relative symlinks.
    for (src_rel, guest_dest) in &[
        ("usr/bin", "/bin"),
        ("usr/sbin", "/sbin"),
        ("usr/lib", "/lib"),
        ("usr/lib", "/lib64")
    ] {
        let dest_rel = guest_dest.strip_prefix("/").unwrap_or(guest_dest);
        let guest_p = actual_sysroot.join(dest_rel);

        let mut force_overlay = false;
        if guest_p.exists() || std::fs::symlink_metadata(&guest_p).is_ok() {
            if let Ok(meta) = std::fs::symlink_metadata(&guest_p) {
                if !meta.file_type().is_symlink() && meta.is_dir() {
                    force_overlay = true;
                } else if let Ok(target) = std::fs::read_link(&guest_p)
                    && target.is_absolute()
                {
                    force_overlay = true;
                }
            }
        } else {
            // Missing entirely, create a relative symlink in the sandbox
            bwrap.arg("--symlink").arg(*src_rel).arg(*guest_dest);
            continue;
        }

        if force_overlay {
            // Overlay the usr/ equivalent using a bind mount inside the sandbox
            bwrap
                .arg("--bind")
                .arg(actual_sysroot.join(src_rel))
                .arg(*guest_dest);
        }
    }

    match profile {
        RootProfile::System => {
            // Essential system mounts for hardware interaction (grub, etc)
            // Use --dev-bind to give full access to host devices
            bwrap.arg("--dev-bind").arg("/dev").arg("/dev");
            bwrap.arg("--proc").arg("/proc");
            bwrap.arg("--bind").arg("/sys").arg("/sys");
        }
        RootProfile::Build => {
            // Builds get a minimal synthetic /dev (null, zero, random, tty,
            // ...) and a read-only /sys: no host block devices, no writable
            // kernel knobs.
            bwrap.arg("--dev").arg("/dev");
            bwrap.arg("--proc").arg("/proc");
            bwrap.arg("--ro-bind").arg("/sys").arg("/sys");
            bind_host_resolver(&mut bwrap, &actual_sysroot);
        }
    }
    bwrap.arg("--tmpfs").arg("/run");
    // A build keeps the sysroot's own /tmp, which is on the host's disk (a
    // build sysroot is temporary): builds put their whole build tree under
    // /tmp, and a tmpfs there held it in memory, so big builds such as rust
    // ran out of space. Everything else gets a fresh, empty /tmp.
    if matches!(profile, RootProfile::System) {
        bwrap.arg("--tmpfs").arg("/tmp");
    }
    // Most roots make /var/run a symlink to /run (Parlex's filesystem
    // package does), which then already points at the tmpfs above.
    // bwrap refuses to mount onto a symlink, and that failure used to stop
    // every command in such a root before it started.
    let var_run_is_link =
        std::fs::symlink_metadata(actual_sysroot.join("var/run"))
            .is_ok_and(|m| m.file_type().is_symlink());
    if !var_run_is_link {
        bwrap.arg("--tmpfs").arg("/var/run");
    }

    // Ensure we start at the root of the guest
    bwrap.arg("--chdir").arg("/");

    // Additional binds (e.g. for ephemeral package symlinks)
    for (host_path, guest_path) in extra_binds {
        bwrap.arg("--bind").arg(host_path).arg(guest_path);
    }
    for (host_path, guest_path) in ro_binds {
        bwrap.arg("--ro-bind").arg(host_path).arg(guest_path);
    }

    // Set environment variables
    bwrap.arg("--clearenv");
    for (k, v) in env {
        bwrap.arg("--setenv").arg(k).arg(v);
    }

    // Set user info to look like root inside
    bwrap.arg("--setenv").arg("USER").arg("root");
    bwrap.arg("--setenv").arg("HOME").arg("/root");

    bwrap.arg("--die-with-parent");

    bwrap.arg("--").arg(exe_inside_root);
    bwrap.args(args);

    Ok(bwrap)
}

/// Gives a build sandbox the host's DNS configuration.
///
/// Builds share the host's network so they can fetch sources, but a sysroot has
/// its own `/etc/resolv.conf`: none at all, or the placeholder of its
/// `filesystem` package, which a running system replaces. Either way it names
/// no nameserver and every lookup fails. The host's file is bound read-only
/// over it. bwrap can only mount onto an existing regular file, so a missing
/// file or a symlink there is first replaced by an empty file; build sysroots
/// are temporary.
fn bind_host_resolver(bwrap: &mut Command, sysroot: &Path) {
    let host_resolv = Path::new("/etc/resolv.conf");
    if !host_resolv.exists() {
        return;
    }
    let dest = sysroot.join("etc/resolv.conf");
    let is_file = std::fs::symlink_metadata(&dest)
        .is_ok_and(|meta| meta.file_type().is_file());
    if !is_file {
        let _ = std::fs::remove_file(&dest);
        if std::fs::create_dir_all(sysroot.join("etc")).is_err()
            || std::fs::write(&dest, b"").is_err()
        {
            return;
        }
    }
    bwrap
        .arg("--ro-bind")
        .arg(host_resolv)
        .arg("/etc/resolv.conf");
}

/// Reports whether an environment variable name looks like it carries a secret
/// and must therefore never be forwarded into a sandbox, even when a package
/// asks for it.
///
/// Matches (case-insensitively) names containing `TOKEN`, `SECRET`,
/// `PASSWORD`, `PASSWD`, `PASSPHRASE`, `CREDENTIAL` or `PRIVATE`, names ending
/// in `_KEY`, `_PASS` or `_AUTH`, cloud credential prefixes (`AWS_`, `AZURE_`,
/// `GOOGLE_APPLICATION_CREDENTIALS`) and a few well-known agent variables
/// (`GPG_PASSWORD`, `SSH_AUTH_SOCK`, `GPG_AGENT_INFO`), and GitLab CI's
/// `CI_REPOSITORY_URL`, which holds the job's token.
pub fn is_sensitive_env_var(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "GPG_PASSWORD",
        "SSH_AUTH_SOCK",
        "GPG_AGENT_INFO",
        "KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        // GitLab CI: a clone URL with the job's token in it.
        "CI_REPOSITORY_URL"
    ];
    const CONTAINS: &[&str] = &[
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "CREDENTIAL",
        "PRIVATE"
    ];
    const PREFIXES: &[&str] = &["AWS_", "AZURE_"];
    const SUFFIXES: &[&str] = &["_KEY", "_PASS", "_AUTH"];

    let upper = name.to_ascii_uppercase();
    EXACT.contains(&upper.as_str())
        || CONTAINS.iter().any(|needle| upper.contains(needle))
        || PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
        || SUFFIXES.iter().any(|suffix| upper.ends_with(suffix))
}

/// Resolves a sandbox `write` path from package metadata and checks that it is
/// allowed.
///
/// The path (after `~/` expansion) must be absolute, must not contain `..`
/// components, and must lie strictly inside the user's home directory, inside
/// Zoi's user data directory, or inside `pkg_store_path`. The home directory
/// itself is rejected because binding it writable would defeat the sandbox.
/// Symlinks in the existing part of the path are resolved before the check.
///
/// # Errors
///
/// Returns an error describing why the path was rejected.
pub fn resolve_sandbox_write_path(
    path_str: &str,
    pkg_store_path: &Path
) -> Result<PathBuf> {
    let path = expand_home(path_str)?;
    if !path.is_absolute() {
        return Err(anyhow!("'{path_str}' is not an absolute path"));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(anyhow!("'{path_str}' contains '..'"));
    }

    let home = zoi_core::utils::get_user_home().map(|h| canonical_or_self(&h));
    let store = canonical_or_self(pkg_store_path);
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = &home {
        roots.push(home.clone());
    }
    if let Ok(data_dir) = zoi_core::utils::get_user_data_dir() {
        roots.push(canonical_or_self(&data_dir));
    }

    let resolved = resolve_existing_prefix(&path);

    if home.as_deref() == Some(resolved.as_path()) {
        return Err(anyhow!(
            "'{path_str}' is the home directory itself; request specific \
             subdirectories instead"
        ));
    }

    // Strictly below the home or data directory, or the package's own store
    // directory (or anything below it).
    let allowed = resolved.starts_with(&store)
        || roots
            .iter()
            .any(|root| resolved.starts_with(root) && resolved != *root);
    if !allowed {
        return Err(anyhow!(
            "'{path_str}' is outside the user's home directory and the \
             package's data directories"
        ));
    }

    Ok(path)
}

/// Canonicalizes a path, falling back to the path itself when it does not
/// exist.
fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Resolves symlinks in the longest existing prefix of `path` and re-appends
/// the not-yet-existing remainder.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut remainder = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&existing) {
            let mut result = canonical;
            for part in remainder.iter().rev() {
                result.push(part);
            }
            return result;
        }
        let Some(name) =
            existing.file_name().map(std::ffi::OsStr::to_os_string)
        else {
            return path.to_path_buf();
        };
        remainder.push(name);
        if !existing.pop() {
            return path.to_path_buf();
        }
    }
}

/// Expands the `~/` prefix in a path string to the user's home directory.
///
/// If the path doesn't start with `~/`, it is returned as-is.
fn expand_home(path: &str) -> Result<PathBuf> {
    if let Some(stripped) = path.strip_prefix("~/") {
        let home = zoi_core::utils::get_user_home().ok_or_else(|| {
            anyhow!("Could not find home directory for expansion: {path}")
        })?;
        Ok(home.join(stripped))
    } else {
        Ok(PathBuf::from(path))
    }
}
