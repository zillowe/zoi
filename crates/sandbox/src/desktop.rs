//! Sharing parts of the desktop with a sandboxed program: the display, the
//! sound, the graphics card and chosen services of the session's D-Bus.
//!
//! Each is one option of `sandbox`, off unless the recipe turns it on, and
//! shares no more than the one socket or device. What the system does not
//! have is left out: a program for Wayland and X11 asks for both.

use std::ffi::OsStr;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context as _, Result, anyhow};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use zoi_core::types::{DbusAccess, SandboxConfig};

/// The program that passes on only some of the session's D-Bus.
const DBUS_PROXY: &str = "xdg-dbus-proxy";

/// Adds to `bwrap` what `config` shares of the desktop. Comes after
/// `--clearenv` and the mounts these are placed on.
pub(crate) fn share(bwrap: &mut Command, config: &SandboxConfig) {
    if config.gpu {
        share_gpu(bwrap);
    }
    if config.x11 {
        share_x11(bwrap);
    }
    if !config.wayland && !config.audio && config.dbus.is_none() {
        return;
    }
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
    else {
        return;
    };
    // Programs want one that is theirs alone.
    bwrap.args(["--perms", "0700", "--dir"]).arg(&runtime);
    set_env(bwrap, "XDG_RUNTIME_DIR", &runtime);

    if config.wayland {
        let name = std::env::var_os("WAYLAND_DISPLAY")
            .unwrap_or_else(|| "wayland-0".into());
        // An absolute path stays what it is.
        if share_socket(bwrap, &runtime.join(&name)) {
            set_env(bwrap, "WAYLAND_DISPLAY", name);
        }
    }
    if config.audio {
        // PipeWire has this one of PulseAudio's too. Its own gives access to
        // cameras and to what is on the screen as well.
        share_socket(bwrap, &runtime.join("pulse/native"));
    }
    if let Some(access) = &config.dbus
        && let Err(e) = share_dbus(bwrap, &runtime, access)
    {
        eprintln!("Warning: the program runs without D-Bus: {e:#}");
    }
}

/// Sets the variable `name` of the program.
fn set_env(bwrap: &mut Command, name: &str, value: impl AsRef<OsStr>) {
    bwrap.arg("--setenv").arg(name).arg(value);
}

/// Shares the socket at `path`, if there is one, and returns whether there
/// is.
fn share_socket(bwrap: &mut Command, path: &Path) -> bool {
    let found = is_socket(path);
    if found {
        bwrap.arg("--ro-bind").arg(path).arg(path);
    }
    found
}

/// Whether there is a socket at `path`.
fn is_socket(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// Shares the graphics cards, and what drivers read about them.
fn share_gpu(bwrap: &mut Command) {
    let mut devices = vec![PathBuf::from("/dev/dri")];
    // Those of NVIDIA's own driver.
    if let Ok(entries) = std::fs::read_dir("/dev") {
        devices.extend(
            entries
                .flatten()
                .filter(|entry| {
                    entry.file_name().to_string_lossy().starts_with("nvidia")
                })
                .map(|entry| entry.path())
        );
    }
    devices.sort();
    for device in devices.iter().filter(|device| device.exists()) {
        bwrap.arg("--dev-bind").arg(device).arg(device);
    }
    // Without `/sys` Mesa does not find the card, and draws with the
    // processor instead.
    for dir in [
        "/sys/dev/char",
        "/sys/devices",
        "/etc/egl",
        "/etc/glvnd",
        "/etc/vulkan"
    ] {
        if Path::new(dir).is_dir() {
            bwrap.args(["--ro-bind", dir, dir]);
        }
    }
}

/// Shares the X server of `$DISPLAY`, and the cookie it asks for.
fn share_x11(bwrap: &mut Command) {
    let Ok(display) = std::env::var("DISPLAY") else {
        return;
    };
    if let Some(socket) = x11_socket(&display) {
        share_socket(bwrap, &socket);
    }
    set_env(bwrap, "DISPLAY", &display);
    let cookie =
        std::env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .or_else(|| {
                Some(zoi_core::utils::get_user_home()?.join(".Xauthority"))
            });
    if let Some(cookie) =
        cookie.filter(|path| path.is_absolute() && path.is_file())
    {
        bwrap.arg("--ro-bind").arg(&cookie).arg(&cookie);
        set_env(bwrap, "XAUTHORITY", &cookie);
    }
}

/// The socket of the X server that `display` names (`:0`, `unix:0.0`).
/// `None` for one that is reached over the network.
fn x11_socket(display: &str) -> Option<PathBuf> {
    let (host, rest) = display.rsplit_once(':')?;
    if !host.is_empty() && host != "unix" {
        return None;
    }
    let number: u32 = rest.split('.').next()?.parse().ok()?;
    Some(PathBuf::from(format!("/tmp/.X11-unix/X{number}")))
}

/// Shares the names of the session's D-Bus that `access` lists, through a
/// proxy: a program with the bus itself could have others start anything
/// outside the sandbox.
///
/// The proxy ends with the sandbox, which holds the other end of a pipe.
///
/// # Errors
///
/// Returns an error if the proxy is not installed or does not start.
// It outlives this process when that becomes `bwrap`, so nobody waits for it.
#[allow(clippy::zombie_processes)]
fn share_dbus(
    bwrap: &mut Command,
    runtime: &Path,
    access: &DbusAccess
) -> Result<()> {
    /// Tells the sockets of several proxies of one process apart.
    static STARTED: AtomicU32 = AtomicU32::new(0);

    let bus = runtime.join("bus");
    let address = match std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        Some(address) if !address.is_empty() => address,
        _ if is_socket(&bus) => bus_address(&bus).into(),
        // No session, as when started over SSH.
        _ => return Ok(())
    };
    if !zoi_core::utils::command_exists(DBUS_PROXY) {
        return Err(anyhow!("'{DBUS_PROXY}' is not installed"));
    }

    let socket = runtime.join(format!(
        "zoi-dbus-{}-{}",
        std::process::id(),
        STARTED.fetch_add(1, Ordering::Relaxed)
    ));
    let (mut alive, ready) = std::io::pipe()?;
    let mut proxy = Command::new(DBUS_PROXY);
    proxy
        .arg(format!("--fd={}", ready.as_raw_fd()))
        .arg(address)
        .arg(&socket)
        .args(proxy_filter(access))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Ctrl+C is for the program, not for this.
        .process_group(0);
    inherit(&mut proxy, ready);
    let mut child = proxy
        .spawn()
        .with_context(|| format!("could not start '{DBUS_PROXY}'"))?;
    // Closes this process's copy of the end the proxy writes to.
    drop(proxy);
    // It writes a byte once its socket is there.
    if alive.read(&mut [0])? == 0 {
        let _ = child.wait();
        return Err(anyhow!(
            "'{DBUS_PROXY}' could not reach the session's bus"
        ));
    }

    bwrap.arg("--ro-bind").arg(&socket).arg(&bus);
    set_env(bwrap, "DBUS_SESSION_BUS_ADDRESS", bus_address(&bus));
    bwrap.arg("--sync-fd").arg(alive.as_raw_fd().to_string());
    inherit(bwrap, alive);
    Ok(())
}

/// The address of the bus with the socket `path`.
fn bus_address(path: &Path) -> String {
    format!("unix:path={}", path.display())
}

/// Lets the process `command` starts have `file` open, and no other. It is
/// open here for as long as `command` exists.
fn inherit(command: &mut Command, file: impl AsFd + Send + Sync + 'static) {
    // SAFETY: Runs after `fork` in the child before `exec`, and only makes
    // the system call `fcntl`, which is async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            fcntl(file.as_fd(), FcntlArg::F_SETFD(FdFlag::empty()))?;
            Ok(())
        });
    }
}

/// The options of the proxy that let only what `access` names through.
fn proxy_filter(access: &DbusAccess) -> Vec<String> {
    let mut options = vec!["--filter".to_string()];
    for (option, names) in [("--talk", &access.talk), ("--own", &access.own)] {
        for name in names {
            if is_bus_name(name) {
                options.push(format!("{option}={name}"));
            } else {
                eprintln!(
                    "Warning: ignoring '{name}' in sandbox.dbus: it is not a \
                     D-Bus name such as 'org.freedesktop.Notifications'."
                );
            }
        }
    }
    options
}

/// Whether `name` is a well-known D-Bus name, or one with `.*` at its end
/// for all those below it.
fn is_bus_name(name: &str) -> bool {
    let parts: Vec<&str> =
        name.strip_suffix(".*").unwrap_or(name).split('.').collect();
    parts.len() > 1
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_names_its_socket() {
        let socket = |display| x11_socket(display);
        let x0 = Some(PathBuf::from("/tmp/.X11-unix/X0"));
        assert_eq!(socket(":0"), x0);
        assert_eq!(socket(":0.1"), x0);
        assert_eq!(socket("unix:0"), x0);
        assert_eq!(socket("localhost:10.0"), None);
        assert_eq!(socket(":../../x"), None);
        assert_eq!(socket(""), None);
    }

    #[test]
    fn only_bus_names_reach_the_proxy() {
        let options = proxy_filter(&DbusAccess {
            talk: vec![
                "org.freedesktop.Notifications".to_string(),
                "*".to_string(),
                "org".to_string(),
                "org.*".to_string(),
                "org.example.x --own=org.y".to_string(),
            ],
            own: vec!["org.mozilla.firefox.*".to_string()]
        });
        assert_eq!(
            options,
            [
                "--filter",
                "--talk=org.freedesktop.Notifications",
                "--own=org.mozilla.firefox.*"
            ]
        );
    }
}
