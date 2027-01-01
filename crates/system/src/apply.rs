//! Applying the non-package parts of a `system.lua` (accounts, settings,
//! services) to a system root, and undoing what an earlier apply did that the
//! configuration no longer declares.
//!
//! What was applied is recorded in [`APPLIED_STATE`] inside the root. The
//! next apply compares against it: a setting that was removed from
//! `system.lua` has its files removed, a service Zoi enabled and that is no
//! longer listed is disabled, and a user or group Zoi created and that is no
//! longer declared is removed (a user's home directory is kept). Things Zoi
//! did not create or write are never touched.
//!
//! `zoi system apply`, `zoi system rollback` and `zoi system distro build`
//! all go through [`apply_configuration`], so the three cannot drift apart.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use colored::Colorize;
use serde::{Deserialize, Serialize};

use crate::account::{self, AccountOptions, AccountReport};
use crate::config::SystemConfig;
use crate::plan::{self, Change, Plan};
use crate::settings::{self, SettingsReport};

/// Where the record of the last applied configuration lives, relative to
/// the system root.
pub const APPLIED_STATE: &str = "var/lib/zoi/applied-state.json";

/// What the last apply did to a system, so the next one can undo what is no
/// longer declared.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AppliedState {
    /// The configuration applied. The kernel pipeline reads its kernel
    /// parameters and bootloader from here.
    #[serde(default)]
    pub config: Option<SystemConfig>,
    /// The paths the settings manage (see
    /// [`settings::SettingsReport::managed`]).
    #[serde(default)]
    pub managed: Vec<String>,
    /// The services Zoi enabled (`true`) or disabled (`false`).
    #[serde(default)]
    pub services: BTreeMap<String, bool>,
    /// The users Zoi created.
    #[serde(default)]
    pub users: Vec<String>,
    /// The groups Zoi created, including users' private groups.
    #[serde(default)]
    pub groups: Vec<String>
}

/// Reads the record of the last apply to the system under `root`. Empty
/// when there is none (or it cannot be read), so nothing is undone. What is
/// shown to somebody who may not be root needs [`load_applied_state`].
#[must_use]
pub fn read_applied_state(root: &Path) -> AppliedState {
    load_applied_state(root).ok().flatten().unwrap_or_default()
}

/// Takes the file at `path`, which has password hashes in it, away from
/// everybody but its owner, as replacing a file keeps its permissions. Does
/// nothing when there is no such file.
///
/// # Errors
///
/// Returns an error if its permissions cannot be changed: only its owner and
/// root can.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
pub(crate) fn make_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => meta.permissions().mode() & 0o7777,
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(e) => return Err(e)
        };
        if mode & 0o077 != 0 {
            fs::set_permissions(
                path,
                fs::Permissions::from_mode(mode & 0o700)
            )?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Reads the record of the last apply to the system under `root`, or `None`
/// when there is none. One that others can read is made private
/// ([`make_private`]) when it can be.
///
/// # Errors
///
/// Returns an error if there is one that cannot be read: of the kind
/// [`std::io::ErrorKind::PermissionDenied`] for anybody but root.
pub fn load_applied_state(
    root: &Path
) -> std::io::Result<Option<AppliedState>> {
    let path = root.join(APPLIED_STATE);
    // Fails for anybody but root, who does it then.
    let _ = make_private(&path);
    match fs::read_to_string(&path) {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e)
    }
}

/// Writes the record of an apply to the system under `root`, atomically.
/// Only root can read it: the configuration in it has password hashes.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write_applied_state(root: &Path, state: &AppliedState) -> Result<()> {
    let path = root.join(APPLIED_STATE);
    make_private(&path)
        .with_context(|| format!("making {} private", path.display()))?;
    zoi_core::atomic::write(&path, serde_json::to_string_pretty(state)?, 0o600)
}

/// What [`apply_configuration`] did.
#[derive(Debug, Default)]
pub struct ApplyOutcome {
    /// Accounts created, updated and removed.
    pub accounts: AccountReport,
    /// Settings written and removed, with their errors.
    pub settings: SettingsReport,
    /// Services that could not be enabled or disabled.
    pub failed_services: Vec<String>,
    /// Failures outside the settings (accounts, services, the state file).
    pub errors: Vec<String>,
    /// Problems that do not stop the system working.
    pub warnings: Vec<String>,
    /// In a dry run, the services that would change.
    pub service_changes: Vec<Change>,
    /// In a dry run, what would change about booting.
    pub boot_changes: Vec<Change>,
    /// Whether this was a dry run.
    pub dry_run: bool
}

impl ApplyOutcome {
    /// Makes the services in `optional` that could not be enabled or
    /// disabled warnings instead of failures.
    pub fn excuse_services(&mut self, optional: &[String]) {
        let (excused, failed): (Vec<String>, Vec<String>) =
            std::mem::take(&mut self.failed_services)
                .into_iter()
                .partition(|name| optional.contains(name));
        self.failed_services = failed;
        self.warnings.extend(excused.iter().map(|name| {
            format!("Failed to enable or disable the service {name}")
        }));
    }

    /// Every failure: errors, settings errors and services that could not
    /// be changed. Empty when everything was applied.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = self.errors.clone();
        problems.extend(self.settings.errors.iter().cloned());
        if !self.failed_services.is_empty() {
            problems.push(format!(
                "Failed to enable or disable service(s): {}",
                self.failed_services.join(", ")
            ));
        }
        problems
    }

    /// Human readable lines: what changed, then warnings, then problems.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = self.accounts.lines();
        lines.extend(
            self.settings
                .lines()
                .into_iter()
                .filter(|l| !l.starts_with("Error: "))
        );
        lines.extend(self.warnings.iter().map(|w| format!("Warning: {w}")));
        lines.extend(self.problems().iter().map(|e| format!("Error: {e}")));
        lines
    }

    /// What a dry run found, by section.
    #[must_use]
    pub fn plan(&self) -> Plan {
        let mut plan = Plan {
            warnings: [
                &self.accounts.warnings,
                &self.settings.warnings,
                &self.warnings
            ]
            .into_iter()
            .flatten()
            .cloned()
            .collect(),
            problems: self.problems(),
            ..Plan::default()
        };
        plan.push(plan::ACCOUNTS, self.accounts.changes.clone());
        plan.push(plan::SETTINGS, self.settings.changes.clone());
        plan.push(plan::SERVICES, self.service_changes.clone());
        plan.push(plan::BOOT, self.boot_changes.clone());
        plan
    }

    /// Prints the outcome, or the plan after a dry run.
    pub fn print(&self) {
        if self.dry_run {
            self.plan().print();
            return;
        }
        account::print_report(&self.accounts);
        settings::print_report(&self.settings);
        for warning in &self.warnings {
            println!("{} {warning}", "Warning:".yellow());
        }
        for error in &self.errors {
            eprintln!("{} {error}", "Error:".red().bold());
        }
        if !self.failed_services.is_empty() {
            eprintln!(
                "{} Failed to enable or disable service(s): {}",
                "Error:".red().bold(),
                self.failed_services.join(", ")
            );
        }
    }
}

/// Applies `config`'s users, groups, settings and services to the system
/// under `root` (`/` for the running system), undoing what the previous
/// apply did that `config` no longer declares, and records the result in
/// [`APPLIED_STATE`].
///
/// One failing part does not stop the others: every failure is collected in
/// the outcome (see [`ApplyOutcome::problems`]). With `dry_run` nothing is
/// written or run that changes something, and [`ApplyOutcome::plan`] says
/// what would change.
pub fn apply_configuration(
    root: &Path,
    config: &SystemConfig,
    dry_run: bool
) -> ApplyOutcome {
    let mut outcome = ApplyOutcome {
        dry_run,
        ..ApplyOutcome::default()
    };
    let previous = match load_applied_state(root) {
        Ok(state) => state.unwrap_or_default(),
        Err(e) => {
            outcome.warnings.push(format!(
                "what was applied before is not known, so nothing of it is \
                 undone: /{APPLIED_STATE} cannot be read ({e}){}",
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    ". This part needs root"
                } else {
                    ""
                }
            ));
            AppliedState::default()
        }
    };

    // --- Accounts ---
    let mut users: BTreeSet<String> = previous.users.iter().cloned().collect();
    let mut groups: BTreeSet<String> =
        previous.groups.iter().cloned().collect();
    let options = AccountOptions {
        dry_run,
        // Nobody works in a system that is not running, and one being built
        // may have no accounts yet.
        allow_lockout: config.anyway || root != Path::new("/"),
        previous: previous.config.as_ref()
    };
    let applied = if dry_run {
        preview_accounts(root, config, &previous, options, &mut outcome.errors)
    } else {
        account::reconcile_accounts(
            root,
            &config.groups,
            &config.users,
            options
        )
    };
    let accounts_failed = applied.is_err();
    match applied {
        Ok(report) => {
            users.extend(report.created_users.iter().cloned());
            groups.extend(report.created_groups.iter().cloned());
            outcome.accounts = report;
        }
        Err(e) => outcome
            .errors
            .push(format!("Failed to apply users/groups: {e:#}"))
    }
    let declared_group = |name: &String| {
        config.groups.contains_key(name) || config.users.contains_key(name)
    };
    let gone_users: Vec<String> = users
        .iter()
        .filter(|u| !config.users.contains_key(*u))
        .cloned()
        .collect();
    let gone_groups: Vec<String> = groups
        .iter()
        .filter(|g| !declared_group(g))
        .cloned()
        .collect();
    let anything_gone = !gone_users.is_empty() || !gone_groups.is_empty();
    if anything_gone && accounts_failed {
        // The new accounts may be missing, so the old ones may be the only
        // ones that can log in. They stay tracked for the next apply.
        outcome.warnings.push(
            "users and groups no longer in system.lua are kept until the \
             others could be applied"
                .to_string()
        );
    } else if anything_gone && !dry_run {
        match account::remove_accounts(root, &gone_users, &gone_groups, options)
        {
            Ok(removed) => {
                // Names not declared any more are no longer tracked, so a
                // user created by hand later under the same name is never
                // removed. A group kept as someone's primary group stays
                // tracked, to be removed once it no longer is.
                users.retain(|u| config.users.contains_key(u));
                groups.retain(|g| {
                    declared_group(g) || removed.kept_groups.contains(g)
                });
                outcome
                    .accounts
                    .updated_users
                    .retain(|u| !removed.removed_users.contains(u));
                outcome.accounts.removed_users = removed.removed_users;
                outcome.accounts.removed_groups = removed.removed_groups;
                for warning in removed.warnings {
                    if !outcome.accounts.warnings.contains(&warning) {
                        outcome.accounts.warnings.push(warning);
                    }
                }
            }
            Err(e) => outcome.errors.push(format!(
                "Failed to remove users/groups no longer in system.lua: {e:#}"
            ))
        }
    }

    // --- Settings ---
    let mut settings_report = settings::apply_settings(root, config, dry_run);
    let gone_paths: Vec<String> = previous
        .managed
        .iter()
        .filter(|p| !settings_report.managed.contains(p))
        .cloned()
        .collect();
    settings::unmanage(root, &gone_paths, dry_run, &mut settings_report);
    crate::machine::settle(
        root,
        previous.config.as_ref().and_then(|c| c.machine.as_ref()),
        config.machine.as_ref(),
        dry_run,
        &mut settings_report
    );

    // --- Services ---
    // While the firewall still runs.
    outcome
        .warnings
        .extend(crate::tailscale::settle(root, config, dry_run));
    let (services, mut undone) =
        services_after(root, &previous, &settings_report.services);
    if keeps_tailscale(&previous, &services) {
        let daemon = crate::tailscale::DAEMON;
        outcome.warnings.push(format!(
            "Tailscale stays on: to turn it off, set it to {{ enable = false \
             }} in services({{...}}) or run `sudo systemctl disable --now \
             {daemon}`"
        ));
    }
    let failed = if dry_run {
        crate::service::service_changes(root, &services, &undone).map(
            |changes| {
                outcome.service_changes = changes;
                Vec::new()
            }
        )
    } else {
        crate::service::apply_services_in_root(root, &services)
    };
    match failed {
        Ok(mut failed) => {
            // A service that went together with its package is gone, even if
            // systemctl has nothing to disable and says so.
            failed.retain(|name| {
                !undone.contains(name)
                    || crate::service::unit_exists(root, name)
            });
            undone.retain(|name| failed.contains(name));
            outcome.failed_services = failed;
        }
        // No service was changed.
        Err(e) => outcome.errors.push(format!("{e:#}"))
    }
    if !dry_run && root == Path::new("/") {
        settings::reload_resolver(&mut settings_report);
        crate::machine::reload(&mut settings_report);
    }

    // --- SELinux labels, after everything was written ---
    if dry_run {
        outcome.boot_changes =
            boot_changes(root, previous.config.as_ref(), config);
    } else {
        match crate::security::prepare_selinux(root, config) {
            Ok(note) => outcome.warnings.extend(note),
            Err(e) => outcome.warnings.push(format!(
                "{e:#}. The next start labels every file, and starts the \
                 computer once more"
            ))
        }
    }

    outcome.warnings.extend(crate::security::lockdown_note(
        root,
        crate::security::lockdown_setting(config),
        &crate::secure_boot::Policy::for_root(
            root,
            config.secure_boot.as_ref()
        )
    ));

    if let Some(desktop) = &config.system.desktop {
        outcome.warnings.push(format!(
            "system.desktop = \"{desktop}\" is not acted on: list the \
             desktop's packages in packages({{...}}) instead"
        ));
    }

    if !dry_run {
        let mut state_services = settings_report.services.clone();
        // An undo that failed is tried again next time.
        for name in undone {
            state_services.insert(name, true);
        }
        let mut applied = config.clone();
        applied.anyway = false;
        applied.run = None;
        if accounts_failed {
            // Not applied, so not what the next apply compares with: a new
            // password would count as set already.
            let old = previous.config.unwrap_or_default();
            applied.users = old.users;
            applied.groups = old.groups;
        }
        let state = AppliedState {
            config: Some(applied),
            managed: settings_report.managed.clone(),
            services: state_services,
            users: users.into_iter().collect(),
            groups: groups.into_iter().collect()
        };
        if let Err(e) = write_applied_state(root, &state) {
            outcome.errors.push(format!(
                "Failed to record the applied configuration: {e:#}"
            ));
        }
    }

    outcome.settings = settings_report;
    outcome
}

/// The services to enable or disable when `asked` is what a configuration
/// says, and those of them that it no longer mentions: a service Zoi enabled
/// that nothing asks for any more is disabled. One Zoi disabled is left
/// disabled: what it was before is not known.
pub(crate) fn services_after(
    root: &Path,
    previous: &AppliedState,
    asked: &BTreeMap<String, bool>
) -> (BTreeMap<String, bool>, Vec<String>) {
    let mut services = asked.clone();
    let mut undone = Vec::new();
    // systemd-resolved stays while NetworkManager resolves through it (a
    // desktop that once had network = "networkd").
    let keep_resolver = settings::resolver_in_use(root, &services);
    let keep_tailscale = keeps_tailscale(previous, &services);
    let stays = |name: &str| {
        (keep_resolver && name == settings::RESOLVED_SERVICE)
            || (keep_tailscale && name == crate::tailscale::DAEMON)
    };
    for (name, enabled) in &previous.services {
        if *enabled && !services.contains_key(name) && !stays(name) {
            services.insert(name.clone(), false);
            undone.push(name.clone());
        }
    }
    (services, undone)
}

/// Whether Tailscale, which `previous` turned on, stays on although
/// `services` no longer asks for it: whoever applies this may be logged in
/// through it.
fn keeps_tailscale(
    previous: &AppliedState,
    services: &BTreeMap<String, bool>
) -> bool {
    let daemon = crate::tailscale::DAEMON;
    previous
        .config
        .as_ref()
        .is_some_and(|config| config.tailscale.is_some())
        && previous.services.get(daemon) == Some(&true)
        && !services.contains_key(daemon)
}

/// What applying the accounts of `config` would do, those that `previous`
/// had Zoi create and that are gone from it included. Why these could not be
/// removed goes to `errors`.
pub(crate) fn preview_accounts(
    root: &Path,
    config: &SystemConfig,
    previous: &AppliedState,
    options: AccountOptions<'_>,
    errors: &mut Vec<String>
) -> Result<AccountReport> {
    let gone_users: Vec<String> = previous
        .users
        .iter()
        .filter(|name| !config.users.contains_key(*name))
        .cloned()
        .collect();
    let gone_groups: Vec<String> = previous
        .groups
        .iter()
        .filter(|name| {
            !config.groups.contains_key(*name)
                && !config.users.contains_key(*name)
        })
        .cloned()
        .collect();
    let (report, refused) = account::preview_accounts(
        root,
        &config.groups,
        &config.users,
        &gone_users,
        &gone_groups,
        options
    )?;
    errors.extend(refused.map(|e| {
        format!("Failed to remove users/groups no longer in system.lua: {e:#}")
    }));
    Ok(report)
}

/// What applying `config` would change about booting the system under `root`,
/// compared with the configuration applied before.
fn boot_changes(
    root: &Path,
    previous: Option<&SystemConfig>,
    config: &SystemConfig
) -> Vec<Change> {
    let nothing = SystemConfig::default();
    let mut changes = plan::declared_boot(previous.unwrap_or(&nothing), config);
    let cmdline = |config| crate::security::cmdline_for(root, config);
    let new = cmdline(config);
    let old = previous.map(cmdline);
    if old.as_ref() != Some(&new) {
        changes.push(Change::update(&match old {
            Some(old) => format!("kernel command line: {old} -> {new}"),
            None => format!("kernel command line: {new}")
        }));
    }
    if crate::security::needs_labels(root, config) {
        changes.push(Change::update(
            "every file is labelled for SELinux; on a running system at the \
             next start, which then starts the computer once more"
        ));
    }
    changes.push(Change::note(
        "The initramfs images and the boot menu are written again for the \
         installed kernels."
    ));
    changes
}
