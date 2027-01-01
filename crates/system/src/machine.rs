//! A computer that looks after itself: the `machine({...})` block of
//! `system.lua`.
//!
//! Each setting is off unless it is there. Most are a file for the program
//! that does the work, written and removed like those of `system({...})`.

mod battery;
mod containers;
mod sleep;
mod ssh;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub use self::battery::{BATTERIES, can_limit};
use crate::config::SystemConfig;
use crate::settings::SettingsReport;

/// The `machine({...})` block.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MachineConfig {
    /// `false` turns off logins over SSH with a password, as long as an
    /// administrator can log in with a key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_passwords: Option<bool>,
    /// `false` keeps the computer from sleeping: nothing suspends it or has
    /// it hibernate, and closing the lid does nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleep: Option<bool>,
    /// Has the computer restart when it freezes, through the hardware's
    /// watchdog and after a kernel panic. Only with `sleep = false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<bool>,
    /// Tells at login that the kernel crashed, and that a network card has
    /// no driver.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<bool>,
    /// Opens a port that a container publishes only once firewalld forwards
    /// it too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict_container_ports: Option<bool>,
    /// Stops charging the battery at this many percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_limit: Option<u8>
}

impl MachineConfig {
    /// These settings, and those of `base` where they say nothing.
    #[must_use]
    pub fn or(&self, base: &Self) -> Self {
        Self {
            ssh_passwords: self.ssh_passwords.or(base.ssh_passwords),
            sleep: self.sleep.or(base.sleep),
            watchdog: self.watchdog.or(base.watchdog),
            notes: self.notes.or(base.notes),
            strict_container_ports: self
                .strict_container_ports
                .or(base.strict_container_ports),
            charge_limit: self.charge_limit.or(base.charge_limit)
        }
    }
}

/// What turns the watchdog on once a start was good, and keeps a broken one
/// from restarting the computer for ever: `crates/daemon/machine/watchdog`.
const WATCHDOG: &str = "zoi-watchdog.service";

/// What writes the notes for the login, and before that has the kernel keep
/// its messages when it crashes and brings them to the disk.
const NOTES: [&str; 3] = [
    "zoi-crash-log.service",
    "systemd-pstore.service",
    "zoi-machine-notes.service"
];

/// What [`plan`] found out.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// The files to write, with their text.
    pub(crate) files: Vec<(&'static str, String)>,
    /// The services to turn on.
    pub(crate) services: Vec<&'static str>,
    /// Files of [`managed_files`] that are not to be there after all.
    pub(crate) left_out: Vec<&'static str>,
    /// What to tell.
    pub(crate) warnings: Vec<String>
}

/// Every file [`plan`] may write for `settings`.
pub(crate) fn managed_files(settings: &MachineConfig) -> Vec<&'static str> {
    let mut files = Vec::new();
    if settings.ssh_passwords == Some(false) {
        files.push(ssh::FILE);
    }
    if settings.sleep == Some(false) {
        files.extend([sleep::FILE, sleep::LOGIN_FILE]);
    }
    if settings.charge_limit.is_some() {
        files.push(battery::FILE);
    }
    files
}

/// What `settings` need in the system under `root`, whose accounts are in
/// place unless this is a `dry_run`.
///
/// # Errors
///
/// Returns an error if the settings cannot work, or not together.
pub(crate) fn plan(
    root: &Path,
    config: &SystemConfig,
    settings: &MachineConfig,
    dry_run: bool
) -> Result<Plan> {
    let mut plan = Plan::default();
    if let Some(percent) = settings.charge_limit
        && !(50..=100).contains(&percent)
    {
        bail!(
            "machine({{ charge_limit = {percent} }}) must be from 50 to 100 \
             percent"
        );
    }
    if settings.watchdog == Some(true) {
        // It could restart a computer that is writing its memory to the disk
        // to hibernate.
        if settings.sleep != Some(false) {
            bail!(
                "machine({{ watchdog = true }}) also needs `sleep = false`: a \
                 watchdog must not end a computer that goes to sleep"
            );
        }
        plan.services.push(WATCHDOG);
    }
    if settings.notes == Some(true) {
        plan.services.extend(NOTES);
    }
    if settings.ssh_passwords == Some(false) {
        // In a dry run, the new keys are not there yet.
        let new_keys = dry_run
            && config
                .users
                .values()
                .any(|u| u.ssh_keys.as_ref().is_some_and(|k| !k.is_empty()));
        match ssh::check(root) {
            Err(reason) if !new_keys => {
                plan.left_out.push(ssh::FILE);
                plan.warnings.push(format!(
                    "Passwords still work for logins over SSH, so that nobody \
                     is locked out: {reason:#}"
                ));
            }
            _ => plan.files.push((ssh::FILE, ssh::TEXT.to_string()))
        }
    }
    if settings.sleep == Some(false) {
        plan.files.extend([
            (sleep::FILE, sleep::TEXT.to_string()),
            (sleep::LOGIN_FILE, sleep::LOGIN_TEXT.to_string())
        ]);
    }
    if let Some(percent) = settings.charge_limit {
        plan.files.push((battery::FILE, battery::rule(percent)));
    }
    Ok(plan)
}

/// The administrators who can no longer log in over SSH once `config` is
/// applied to the system under `root`, as it turns passwords off there and
/// they have no key. None when passwords stay on (see [`plan`]), or are off
/// already.
pub(crate) fn locked_out_of_ssh(
    root: &Path,
    config: &SystemConfig
) -> Vec<String> {
    let off = config.machine.as_ref().and_then(|m| m.ssh_passwords);
    let gets_key = |name: &String| {
        config.users.get(name).is_some_and(|user| {
            user.ssh_keys.as_ref().is_some_and(|keys| !keys.is_empty())
        })
    };
    if off != Some(false)
        || root.join(ssh::FILE.trim_start_matches('/')).exists()
        || (ssh::check(root).is_err() && !config.users.keys().any(gets_key))
    {
        return Vec::new();
    }
    let mut names = ssh::only_with_password(root).unwrap_or_default();
    names.retain(|name| !gets_key(name));
    names
}

/// Changes what is a line in the file of another program: for the block `new`
/// in the system under `root`, where `old` was applied before.
pub(crate) fn settle(
    root: &Path,
    old: Option<&MachineConfig>,
    new: Option<&MachineConfig>,
    dry_run: bool,
    report: &mut SettingsReport
) {
    if let Err(e) = containers::settle(root, old, new, dry_run, report) {
        report.errors.push(format!("{e:#}"));
    }
}

/// Runs `program` with `args` quietly, and says whether it worked.
fn works(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Has the programs of the running system read the files that `report` says
/// have changed.
pub(crate) fn reload(report: &mut SettingsReport) {
    let changed: BTreeMap<&str, bool> = report
        .removed
        .iter()
        .map(|path| (path.as_str(), false))
        .chain(report.changed.iter().map(|path| (path.as_str(), true)))
        .collect();
    let mut warnings = Vec::new();
    if changed.contains_key(ssh::FILE) {
        warnings.extend(ssh::reload());
    }
    if changed.contains_key(sleep::LOGIN_FILE) {
        warnings.extend(sleep::reload());
    }
    if changed.contains_key(containers::FILE) {
        warnings.extend(containers::reload());
    }
    if let Some(there) = changed.get(battery::FILE) {
        warnings.extend(battery::reload(*there));
    }
    report.warnings.extend(warnings);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `settings` need in an empty system.
    fn plan_of(settings: &MachineConfig) -> Result<Plan> {
        plan(
            Path::new("/nonexistent"),
            &SystemConfig::default(),
            settings,
            false
        )
    }

    #[test]
    fn a_watchdog_needs_a_computer_that_stays_on() {
        let mut settings = MachineConfig {
            watchdog: Some(true),
            ..MachineConfig::default()
        };
        assert!(plan_of(&settings).is_err());
        settings.sleep = Some(false);
        let plan = plan_of(&settings).expect("plan");
        assert_eq!(plan.services, [WATCHDOG]);
    }

    #[test]
    fn a_charge_limit_is_one() {
        for (percent, fine) in
            [(0, false), (49, false), (80, true), (101, false)]
        {
            let settings = MachineConfig {
                charge_limit: Some(percent),
                ..MachineConfig::default()
            };
            assert_eq!(plan_of(&settings).is_ok(), fine, "{percent}");
        }
    }
}
