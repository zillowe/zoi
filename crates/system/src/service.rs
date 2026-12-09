use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};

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
    services: &BTreeMap<String, bool>,
    dry_run: bool
) -> Result<Vec<String>> {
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
    if dry_run {
        for (name, enable) in services {
            println!(
                "  [DRY-RUN] Would {} {name}",
                if *enable { "enable" } else { "disable" }
            );
        }
        return Ok(Vec::new());
    }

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
            Command::new("systemctl")
                .args([action, "--now", name.as_str()])
                .status()
                .is_ok_and(|s| s.success())
        } else if host_systemctl {
            Command::new("systemctl")
                .arg(format!("--root={}", root.display()))
                .args([action, name.as_str()])
                .status()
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
