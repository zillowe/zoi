//! The user's systemd timer that tells of updates once a day: whether it is
//! on, and turning it on and off. Only systemd knows that, so nothing about
//! it is kept in the settings.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

/// The timer.
const TIMER: &str = "zoi-software-center-notify.timer";

/// What it starts.
const SERVICE: &str = "zoi-software-center-notify.service";

/// What enables Zoi's own notice of updates at login, under the root.
const SYSTEM_NOTICE: &str =
    "etc/systemd/system/timers.target.wants/zoi-update-notice.timer";

/// Whether the system under `root` tells of updates by itself.
#[must_use]
pub fn system_tells(root: &Path) -> bool {
    // A link, whose target is only right in the running system.
    fs::symlink_metadata(root.join(SYSTEM_NOTICE)).is_ok()
}

/// Runs the user's `systemctl` with `args`. Returns what it printed.
fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("systemctl could not be started")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Reads whether the timer is on from what systemd says about it. `None`
/// when the user cannot change that: it is not installed, or masked by the
/// administrator and not by the user (`own_mask`).
fn read_state(shown: &str, own_mask: bool) -> Option<bool> {
    let value = |name: &str| {
        shown
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_default()
    };
    match value("LoadState") {
        // Enabled by the user or for everyone, or by the drop-in for
        // timers.target.
        "loaded" => Some(
            value("WantedBy")
                .split_whitespace()
                .any(|unit| unit == "timers.target")
        ),
        "masked" if own_mask => Some(false),
        _ => None
    }
}

/// Whether the timer is on. `None` when there is nothing to choose: without
/// systemd or the timer, or when the system tells of updates already.
#[must_use]
pub fn state() -> Option<bool> {
    if !cfg!(target_os = "linux") || system_tells(Path::new("/")) {
        return None;
    }
    let shown =
        systemctl(&["show", "-p", "LoadState", "-p", "WantedBy", TIMER])
            .ok()?;
    let own_mask = dirs::config_dir().is_some_and(|dir| {
        fs::symlink_metadata(dir.join("systemd/user").join(TIMER)).is_ok()
    });
    read_state(&shown, own_mask)
}

/// Turns the timer on or off, for this user.
///
/// # Errors
///
/// Returns an error if systemd does not do it.
pub fn turn(on: bool) -> Result<()> {
    turn_with(on, &|args| systemctl(args).map(|_| ()), &state)
}

/// Does the work of [`turn`] with this `systemctl` and `state`.
fn turn_with(
    on: bool,
    systemctl: &dyn Fn(&[&str]) -> Result<()>,
    state: &dyn Fn() -> Option<bool>
) -> Result<()> {
    if on {
        // Without a mask it does nothing.
        systemctl(&["unmask", TIMER])?;
        systemctl(&["enable", "--now", TIMER])?;
    } else {
        systemctl(&["disable", "--now", TIMER])?;
        if state() == Some(true) {
            // It is on for everyone, which only a mask overrides.
            systemctl(&["mask", "--now", TIMER])?;
        }
        // It may wait for its next try.
        systemctl(&["stop", SERVICE])?;
    }
    if state() != Some(on) {
        bail!("systemd did not take over the change of {TIMER}.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn systemd_says_whether_it_is_on() {
        let on = "WantedBy=timers.target\nLoadState=loaded\n";
        for (shown, own_mask, state) in [
            (on, false, Some(true)),
            ("LoadState=loaded\nWantedBy=\n", false, Some(false)),
            ("LoadState=masked\nWantedBy=\n", true, Some(false)),
            ("LoadState=masked\nWantedBy=\n", false, None),
            ("LoadState=not-found\nWantedBy=\n", false, None),
            ("", false, None)
        ] {
            assert_eq!(read_state(shown, own_mask), state, "{shown}");
        }
    }

    /// A made-up systemd: whether the timer is on for everyone, enabled by
    /// the user, and masked.
    struct Systemd {
        /// On for everyone.
        everyone: bool,
        /// Enabled by the user.
        enabled: Cell<bool>,
        /// Masked by the user.
        masked: Cell<bool>,
        /// What it was told.
        told: RefCell<Vec<String>>
    }

    impl Systemd {
        /// One in which nobody changed anything.
        fn new(everyone: bool) -> Self {
            Self {
                everyone,
                enabled: Cell::new(false),
                masked: Cell::new(false),
                told: RefCell::default()
            }
        }

        /// Whether the timer is on.
        fn is_on(&self) -> bool {
            !self.masked.get() && (self.everyone || self.enabled.get())
        }

        /// Turns it on or off. Returns the commands that took.
        fn turn(&self, on: bool) -> Vec<String> {
            let systemctl = |args: &[&str]| {
                match args.first().copied() {
                    Some("enable") => self.enabled.set(true),
                    Some("disable") => self.enabled.set(false),
                    Some("mask") => self.masked.set(true),
                    Some("unmask") => self.masked.set(false),
                    _ => {}
                }
                self.told
                    .borrow_mut()
                    .extend(args.first().map(ToString::to_string));
                Ok(())
            };
            turn_with(on, &systemctl, &|| Some(self.is_on())).expect("done");
            self.told.take()
        }
    }

    #[test]
    fn it_is_turned_on_and_off_where_it_is_off_for_everyone() {
        let systemd = Systemd::new(false);
        assert_eq!(systemd.turn(true), ["unmask", "enable"]);
        assert!(systemd.is_on());
        assert_eq!(systemd.turn(false), ["disable", "stop"]);
        assert!(!systemd.is_on());
    }

    #[test]
    fn it_is_turned_off_and_on_where_it_is_on_for_everyone() {
        let systemd = Systemd::new(true);
        assert_eq!(systemd.turn(false), ["disable", "mask", "stop"]);
        assert!(!systemd.is_on());
        assert_eq!(systemd.turn(true), ["unmask", "enable"]);
        assert!(systemd.is_on());
    }

    #[test]
    fn a_change_without_effect_is_an_error() {
        assert!(turn_with(true, &|_| Ok(()), &|| Some(false)).is_err());
        assert!(turn_with(false, &|_| Ok(()), &|| Some(true)).is_err());
        assert!(turn_with(true, &|_| bail!("no"), &|| Some(true)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_notice_of_the_system_is_noticed() {
        let root = tempfile::tempdir().expect("a directory");
        assert!(!system_tells(root.path()));
        let link = root.path().join(SYSTEM_NOTICE);
        fs::create_dir_all(link.parent().expect("a directory"))
            .expect("a directory");
        std::os::unix::fs::symlink("/nonexistent/unit", &link).expect("a link");
        assert!(system_tells(root.path()));
    }
}
