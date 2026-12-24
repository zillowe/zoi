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

use crate::account::{self, AccountReport};
use crate::config::SystemConfig;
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
/// when there is none (or it cannot be read), so nothing is undone.
#[must_use]
pub fn read_applied_state(root: &Path) -> AppliedState {
    fs::read_to_string(root.join(APPLIED_STATE))
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

/// Writes the record of an apply to the system under `root`, atomically.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write_applied_state(root: &Path, state: &AppliedState) -> Result<()> {
    let path = root.join(APPLIED_STATE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(state)?)
        .with_context(|| format!("Failed to write {}", tmp.display()))?;
    fs::rename(&tmp, &path)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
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
    pub warnings: Vec<String>
}

impl ApplyOutcome {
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

    /// Prints the outcome.
    pub fn print(&self) {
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
/// written and the outcome says what would change.
pub fn apply_configuration(
    root: &Path,
    config: &SystemConfig,
    dry_run: bool
) -> ApplyOutcome {
    let previous = read_applied_state(root);
    let mut outcome = ApplyOutcome::default();

    // --- Accounts ---
    let mut users: BTreeSet<String> = previous.users.iter().cloned().collect();
    let mut groups: BTreeSet<String> =
        previous.groups.iter().cloned().collect();
    match account::apply_accounts_in(
        root,
        &config.groups,
        &config.users,
        dry_run
    ) {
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
    if !gone_users.is_empty() || !gone_groups.is_empty() {
        match account::remove_accounts_in(
            root,
            &gone_users,
            &gone_groups,
            dry_run
        ) {
            Ok(removed) => {
                // Names not declared any more are no longer tracked, so a
                // user created by hand later under the same name is never
                // removed. A group kept as someone's primary group stays
                // tracked, to be removed once it no longer is.
                users.retain(|u| config.users.contains_key(u));
                groups.retain(|g| {
                    declared_group(g) || removed.kept_groups.contains(g)
                });
                outcome.accounts.removed_users = removed.removed_users;
                outcome.accounts.removed_groups = removed.removed_groups;
                outcome.accounts.warnings.extend(removed.warnings);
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

    // --- Services ---
    // A service Zoi enabled that nothing asks for any more is disabled. One
    // Zoi disabled is left disabled: what it was before is not known.
    let mut services = settings_report.services.clone();
    let mut undone = Vec::new();
    // systemd-resolved stays while NetworkManager resolves through it (a
    // desktop that once had network = "networkd").
    let keep_resolver = settings::resolver_in_use(root, &services);
    for (name, enabled) in &previous.services {
        if *enabled
            && !services.contains_key(name)
            && !(keep_resolver && name == settings::RESOLVED_SERVICE)
        {
            services.insert(name.clone(), false);
            undone.push(name.clone());
        }
    }
    match crate::service::apply_services_in_root(root, &services, dry_run) {
        Ok(failed) => outcome.failed_services = failed,
        Err(e) => outcome.errors.push(format!("{e:#}"))
    }
    if !dry_run && root == Path::new("/") {
        settings::reload_resolver(&mut settings_report);
    }

    // --- SELinux labels, after everything was written ---
    if !dry_run {
        match crate::security::prepare_selinux(root, config) {
            Ok(note) => outcome.warnings.extend(note),
            Err(e) => outcome.warnings.push(format!(
                "{e:#}. The next start labels every file, and starts the \
                 computer once more"
            ))
        }
    }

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
            if outcome.failed_services.contains(&name) {
                state_services.insert(name, true);
            }
        }
        let state = AppliedState {
            config: Some(config.clone()),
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
