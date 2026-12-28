use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};

use crate::plan::Change;

/// Enables (`true`) or disables (`false`) systemd units in the system under
/// `root`. The keys of system.lua's `services` are unit names, nothing
/// else, so a build and the live system treat them alike.
///
/// On the live system (`/`) units are also started or stopped. In another
/// root they are only enabled or disabled (they start when that system
/// boots): with the host's `systemctl --root` when it has one, else with
/// the target's `systemctl` run inside it. Returns the units that could not
/// be changed.
///
/// # Errors
///
/// Returns an error if a unit name is malformed.
pub fn apply_services_in_root(
    root: &Path,
    services: &BTreeMap<String, bool>
) -> Result<Vec<String>> {
    check_names(services)?;
    let live = root == Path::new("/");
    let host_systemctl = live
        || Command::new("systemctl")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
    let mut failed = Vec::new();
    for (name, enable) in services {
        let action = if *enable { "enable" } else { "disable" };
        println!(
            "{} service {name}...",
            if *enable { "Enabling" } else { "Disabling" }
        );
        let ok = if live {
            zoi_core::screen::status(Command::new("systemctl").args([
                action,
                "--now",
                name.as_str()
            ]))
            .is_ok_and(|s| s.success())
        } else if host_systemctl {
            zoi_core::screen::status(
                Command::new("systemctl")
                    .arg(format!("--root={}", root.display()))
                    .args([action, name.as_str()])
            )
            .is_ok_and(|s| s.success())
        } else {
            let mut cmd = Command::new("systemctl");
            cmd.args([action, name.as_str()]);
            crate::kernel::run_in_root(root, &mut cmd).unwrap_or(false)
        };
        if !ok {
            failed.push(name.clone());
        }
    }
    Ok(failed)
}

/// Fails unless every key of `services` can be a unit name.
fn check_names(services: &BTreeMap<String, bool>) -> Result<()> {
    for name in services.keys() {
        let valid = !name.is_empty()
            && !name.starts_with('-')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ":_.@\\-".contains(c));
        if !valid {
            bail!("Invalid service name '{name}' in system.lua");
        }
    }
    Ok(())
}

/// What [`apply_services_in_root`] would change. A service in `undone`,
/// which nothing asks for any more, is left out when its unit is gone too.
///
/// # Errors
///
/// Returns an error if a unit name is malformed.
pub(crate) fn service_changes(
    root: &Path,
    services: &BTreeMap<String, bool>,
    undone: &[String]
) -> Result<Vec<Change>> {
    check_names(services)?;
    let mut changes = Vec::new();
    for (name, enable) in services {
        if unit_exists(root, name) {
            changes.extend(unit_change(
                name,
                *enable,
                unit_state(root, name).as_ref()
            ));
        } else if !undone.contains(name) {
            let verb = if *enable { "enable" } else { "disable" };
            changes.push(Change::update(&format!(
                "{verb} {name} (it is not installed now)"
            )));
        }
    }
    Ok(changes)
}

/// How a unit is now.
#[derive(Debug)]
struct UnitState {
    /// What `systemctl is-enabled` says, such as `disabled`.
    enabled: String,
    /// Whether it runs, `None` in a system that does not.
    active: Option<bool>
}

/// How the unit `name` of the system under `root` is now, or `None` when the
/// host has no `systemctl` to ask.
fn unit_state(root: &Path, name: &str) -> Option<UnitState> {
    let live = root == Path::new("/");
    let ask = |question: &str| {
        let mut cmd = Command::new("systemctl");
        if !live {
            cmd.arg(format!("--root={}", root.display()));
        }
        let output = cmd.args([question, name]).output().ok()?;
        let answer = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!answer.is_empty()).then_some(answer)
    };
    let enabled = ask("is-enabled")?;
    let active = live.then(|| {
        ask("is-active").is_some_and(|state| {
            matches!(state.as_str(), "active" | "activating" | "reloading")
        })
    });
    Some(UnitState { enabled, active })
}

/// What enabling (or disabling) the unit `name` changes when it is in
/// `state`.
fn unit_change(
    name: &str,
    enable: bool,
    state: Option<&UnitState>
) -> Option<Change> {
    let verb = if enable { "enable" } else { "disable" };
    let Some(state) = state else {
        return Some(Change::update(&format!(
            "{verb} {name} (whether it is already is not known)"
        )));
    };
    let is = state.enabled.as_str();
    if enable && is.starts_with("masked") {
        return Some(Change::update(&format!(
            "enable {name}: it is masked, so this fails until `systemctl \
             unmask {name}`"
        )));
    }
    let done = if enable {
        // The ones with nothing to enable count as well.
        matches!(
            is,
            "enabled" | "static" | "alias" | "indirect" | "generated"
        )
    } else {
        !matches!(is, "enabled" | "enabled-runtime")
    };
    let mut steps = Vec::new();
    if !done {
        steps.push(verb);
    }
    match (enable, state.active) {
        (true, Some(false)) => steps.push("start"),
        (false, Some(true)) => steps.push("stop"),
        _ => {}
    }
    (!steps.is_empty())
        .then(|| Change::update(&format!("{} {name}", steps.join(" and "))))
}

/// The directories systemd loads units from.
const UNIT_DIRS: &[&str] = &[
    "etc/systemd/system",
    "run/systemd/system",
    "run/systemd/generator",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
    "lib/systemd/system"
];

/// The endings of unit names; `systemctl` takes one without for a service.
const UNIT_TYPES: &[&str] = &[
    "service",
    "socket",
    "target",
    "timer",
    "path",
    "mount",
    "automount",
    "swap",
    "slice",
    "scope",
    "device"
];

/// The files the unit `name` can come from: its own, and that of the
/// template it is an instance of (`getty@.service` for
/// `getty@tty1.service`).
#[must_use]
pub fn unit_files(name: &str) -> Vec<String> {
    let typed = name
        .rsplit_once('.')
        .filter(|(_, kind)| UNIT_TYPES.contains(kind));
    let (stem, kind) = typed.unwrap_or((name, "service"));
    let mut files = vec![format!("{stem}.{kind}")];
    if let Some((template, _)) = stem.split_once('@') {
        files.push(format!("{template}@.{kind}"));
    }
    files
}

/// Whether the system under `root` has one of the [`unit_files`] of the
/// unit `name`.
#[must_use]
pub fn unit_exists(root: &Path, name: &str) -> bool {
    let files = unit_files(name);
    // A link counts as well: it may lead to a path of that system.
    UNIT_DIRS.iter().any(|dir| {
        files.iter().any(|file| {
            std::fs::symlink_metadata(root.join(dir).join(file)).is_ok()
        })
    })
}

/// Which units a system has.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// What is said about `x.service` when it is `enabled` and `active`.
    fn said(enable: bool, enabled: &str, active: Option<bool>) -> String {
        let state = UnitState {
            enabled: enabled.to_string(),
            active
        };
        unit_change("x.service", enable, Some(&state))
            .map(|change| change.text)
            .unwrap_or_default()
    }

    #[test]
    fn only_what_changes_a_unit_is_said() {
        assert_eq!(said(true, "enabled", Some(true)), "");
        assert_eq!(said(true, "static", None), "");
        assert_eq!(said(true, "enabled", Some(false)), "start x.service");
        assert_eq!(
            said(true, "disabled", Some(false)),
            "enable and start x.service"
        );
        assert_eq!(said(true, "disabled", None), "enable x.service");
        assert!(said(true, "masked", None).contains("unmask"));
        assert_eq!(said(false, "disabled", Some(false)), "");
        assert_eq!(said(false, "masked", None), "");
        assert_eq!(
            said(false, "enabled", Some(true)),
            "disable and stop x.service"
        );
        assert!(unit_change("x.service", true, None).is_some());
    }

    #[test]
    fn a_unit_that_is_gone_needs_no_undoing() {
        let root = tempfile::tempdir().expect("root");
        let services: BTreeMap<String, bool> =
            [("a.service".to_string(), false)].into();
        let undone = ["a.service".to_string()];
        let changes = |undone: &[String]| {
            service_changes(root.path(), &services, undone).expect("names")
        };
        assert_eq!(changes(&undone).len(), 0);
        assert_eq!(changes(&[]).len(), 1);
    }

    #[test]
    fn units_and_their_templates_are_found() {
        let root = tempfile::tempdir().expect("root");
        let units = root.path().join("usr/lib/systemd/system");
        std::fs::create_dir_all(&units).expect("units");
        for unit in ["sshd.service", "getty@.service", "fstrim.timer"] {
            std::fs::write(units.join(unit), "").expect("unit");
        }
        for there in
            ["sshd.service", "sshd", "getty@tty1.service", "fstrim.timer"]
        {
            assert!(unit_exists(root.path(), there), "{there}");
        }
        for gone in ["docker.service", "fstrim", "foo@bar.service"] {
            assert!(!unit_exists(root.path(), gone), "{gone}");
        }
    }
}
