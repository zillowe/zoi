//! Background services declared by a package's `service{}` block.
//!
//! A package either ships its own service files (`units`, listed per
//! service manager) or asks Zoi to generate one from a command (`run`).
//! Either way Zoi drives the system's service manager for it: systemd or
//! OpenRC on Linux, launchd on macOS and the service control manager on
//! Windows. Nothing outside this module talks to a service manager for a
//! package, so a new manager is added here alone, in a module of its own.
//!
//! `zoi service` uses it as well, for these services and for any other the
//! manager knows: [`find`] looks a name up, [`perform`] carries out an
//! [`Action`], and [`statuses`], [`all`] and [`logs`] tell how things are.
//!
//! Installing a package sets its services up (enabling and starting them
//! the first time when `run_at_load` is set, restarting running ones on an
//! upgrade and dropping those the new version no longer has), and removing
//! it stops and disables them before its files go.

mod launchd;
mod logfile;
mod openrc;
mod status;
mod systemd;
mod windows;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{env, fs};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
pub use status::{AtBoot, LogLine, LogQuery, State, UnitStatus};

use crate::types::{InstallManifest, Scope, Service};
use crate::{sysroot, utils};

/// Skips every service-manager command (files are still written); for
/// tests.
const SKIP_COMMANDS_VAR: &str = "ZOI_TEST_SKIP_SERVICE_COMMANDS";

/// Forces the service manager (`systemd`, `openrc`, `launchd`, `windows`)
/// instead of detecting it.
const MANAGER_VAR: &str = "ZOI_SERVICE_MANAGER";

/// Takes the service manager as the one that runs this system; for tests with
/// a program in its place.
const RUNS_VAR: &str = "ZOI_TEST_SERVICE_MANAGER_RUNS";

/// A service manager Zoi can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    /// systemd (`systemctl`).
    Systemd,
    /// `OpenRC` (`rc-service`, `rc-update`).
    OpenRc,
    /// launchd (`launchctl`).
    Launchd,
    /// The Windows service control manager (`sc`).
    Windows
}

impl Manager {
    /// The manager's key in a `service{ units = { ... } }` table.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::OpenRc => "openrc",
            Self::Launchd => "launchd",
            Self::Windows => "windows"
        }
    }

    /// Every manager key a `units` table may use.
    pub const KEYS: [&'static str; 4] =
        ["systemd", "openrc", "launchd", "windows"];

    /// Parses a manager key.
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "systemd" => Some(Self::Systemd),
            "openrc" => Some(Self::OpenRc),
            "launchd" => Some(Self::Launchd),
            "windows" => Some(Self::Windows),
            _ => None
        }
    }

    /// The service manager of the system Zoi installs into (the sysroot
    /// when one is set): the one running, else the one installed.
    ///
    /// # Errors
    ///
    /// Returns an error if `ZOI_SERVICE_MANAGER` names no known manager,
    /// or if no supported manager is found.
    pub fn detect() -> Result<Self> {
        Self::find()?.ok_or_else(|| {
            anyhow!(
                "No supported service manager (systemd or OpenRC) found in {}",
                sysroot::apply_sysroot("/").display()
            )
        })
    }

    /// [`Manager::detect`], with `None` for a system without one, as many
    /// containers are.
    fn find() -> Result<Option<Self>> {
        if let Ok(forced) = env::var(MANAGER_VAR) {
            return Self::from_key(&forced).map(Some).ok_or_else(|| {
                anyhow!("{MANAGER_VAR}={forced} is not a known service manager")
            });
        }
        Ok(match env::consts::OS {
            "macos" => Some(Self::Launchd),
            "windows" => Some(Self::Windows),
            "linux" => {
                let root = sysroot::apply_sysroot("/");
                let live = sysroot::get_sysroot().is_none();
                let has = |paths: &[&str]| {
                    paths.iter().any(|p| root.join(p).exists())
                };
                if live && Path::new("/run/systemd/system").is_dir() {
                    Some(Self::Systemd)
                } else if live && Path::new("/run/openrc").is_dir() {
                    Some(Self::OpenRc)
                } else if has(&[
                    "usr/lib/systemd/systemd",
                    "lib/systemd/systemd"
                ]) {
                    Some(Self::Systemd)
                } else if has(&[
                    "sbin/openrc-run",
                    "usr/sbin/openrc-run",
                    "usr/bin/openrc-run"
                ]) {
                    Some(Self::OpenRc)
                } else {
                    None
                }
            }
            _ => None
        })
    }

    /// Whether the manager is running the system Zoi installs into, so
    /// services can be started and stopped and not only enabled.
    fn is_live(self) -> bool {
        if sysroot::get_sysroot().is_some() {
            return false;
        }
        if env::var_os(RUNS_VAR).is_some() {
            return true;
        }
        match self {
            Self::Systemd => Path::new("/run/systemd/system").is_dir(),
            Self::OpenRc => Path::new("/run/openrc").is_dir(),
            Self::Launchd | Self::Windows => true
        }
    }
}

/// An action on services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Start them.
    Start,
    /// Stop them.
    Stop,
    /// Stop and start them.
    Restart,
    /// Make them read their configuration again.
    Reload,
    /// Start them at boot (or login), and now.
    Enable,
    /// Start them at boot (or login), but not now.
    EnableOnly,
    /// No longer start them at boot, and stop them.
    Disable,
    /// No longer start them at boot, but leave them running.
    DisableOnly,
    /// Keep anything from starting them.
    Block,
    /// Undo a block.
    Unblock
}

impl Action {
    /// Whether it works on a system whose service manager does not run.
    const fn works_offline(self) -> bool {
        matches!(
            self,
            Self::Enable | Self::EnableOnly | Self::Disable | Self::DisableOnly
        )
    }
}

/// One service, as its manager knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// The name the service manager knows it by (`sshd.service`, `sshd`,
    /// a launchd label, a Windows service name).
    pub name: String,
    /// Whether Zoi generates it from `run`, instead of the package
    /// shipping it.
    pub generated: bool
}

/// The units a name stands for, with the package they come from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Services {
    /// The units.
    pub units: Vec<Unit>,
    /// The package that declares them; `None` for units found by name.
    pub manifest: Option<InstallManifest>
}

/// A unit file a package installs without declaring it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shipped {
    /// The unit's name.
    pub name: String,
    /// Whether it can be enabled.
    pub enableable: bool,
    /// Whether it is a template, which only runs as an instance.
    pub template: bool
}

/// Where services are: their manager, and how to reach it.
#[derive(Debug, Clone)]
pub struct Target {
    /// The service manager.
    manager: Manager,
    /// Per-user services (user and project scope) instead of system ones.
    user: bool,
    /// Whether the manager runs the target system (see
    /// [`Manager::is_live`]).
    live: bool
}

impl Target {
    /// The system's services, or (`user`) those of this user.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no supported service manager, or if Zoi
    /// manages no services of users with it.
    pub fn detect(user: bool) -> Result<Self> {
        let target = Self::new(user)?;
        // Its commands would act on the system's services.
        if user && target.manager == Manager::OpenRc {
            bail!(
                "On OpenRC Zoi only manages the system's services, not those \
                 of a user"
            );
        }
        Ok(target)
    }

    /// [`Target::detect`], also for the services of a user where there are
    /// none.
    fn new(user: bool) -> Result<Self> {
        let manager = Manager::detect()?;
        Ok(Self {
            manager,
            user,
            live: manager.is_live()
        })
    }

    /// The target for a package installed in `scope`.
    fn for_scope(scope: Scope) -> Result<Self> {
        Self::new(scope != Scope::System)
    }

    /// The service manager.
    #[must_use]
    pub const fn manager(&self) -> Manager {
        self.manager
    }

    /// Whether these are the services of a user.
    #[must_use]
    pub const fn is_user(&self) -> bool {
        self.user
    }

    /// Whether the manager runs the target system.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        self.live
    }

    /// Whether changing these services needs rights this process lacks.
    #[must_use]
    pub fn needs_root(&self) -> bool {
        if self.manager == Manager::Windows {
            return !utils::is_admin();
        }
        !self.user && utils::system_scope_needs_escalation(Scope::System)
    }

    /// Fails with the reason if the manager does not run the target system,
    /// for what only works on a running one.
    ///
    /// # Errors
    ///
    /// Returns an error that says so.
    pub fn require_live(&self) -> Result<()> {
        if self.live {
            return Ok(());
        }
        if matches!(self.manager, Manager::Launchd | Manager::Windows) {
            bail!(
                "{} only manages the services of the running system, not of \
                 another root (--root)",
                self.manager.key()
            );
        }
        let why = if sysroot::get_sysroot().is_some() {
            "it is another root (--root)"
        } else {
            "as in a container, in a chroot, or in WSL without systemd"
        };
        bail!(
            "{} does not run this system ({why}): only enable, disable, list \
             and info work here",
            self.manager.key()
        )
    }
}

/// Checks a `service{}` block for mistakes a recipe author can make.
///
/// # Errors
///
/// Returns an error naming the problem.
pub fn validate(service: &Service) -> Result<()> {
    if service.run.as_deref().is_none_or(str::is_empty)
        && service.units.values().all(Vec::is_empty)
    {
        bail!("service{{}} needs `run` (a command) or `units` (its own files)");
    }
    for (key, names) in &service.units {
        if Manager::from_key(key).is_none() {
            bail!(
                "service{{}} `units` has unknown service manager '{key}' \
                 (known: {})",
                Manager::KEYS.join(", ")
            );
        }
        for name in names {
            check_unit_name(name)?;
        }
    }
    let fields = [
        ("run", service.run.as_deref()),
        ("working_dir", service.working_dir.as_deref()),
        ("log_path", service.log_path.as_deref()),
        ("error_log_path", service.error_log_path.as_deref())
    ];
    for (field, value) in fields {
        if value.is_some_and(|v| v.contains(['\n', '\r'])) {
            bail!("service{{}} `{field}` must be a single line");
        }
    }
    for (k, v) in service.env.iter().flatten() {
        let valid_key = k
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid_key {
            bail!("service{{}} `env` has an invalid variable name '{k}'");
        }
        if v.contains(['\n', '\r']) {
            bail!("service{{}} `env.{k}` must be a single line");
        }
    }
    Ok(())
}

/// Checks the name of a service: no path, no option.
///
/// # Errors
///
/// Returns an error if it is not one.
pub fn check_unit_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@:._-\\".contains(c));
    if valid {
        Ok(())
    } else {
        Err(anyhow!("'{name}' is not a valid service name"))
    }
}

/// The services an installed package declares for the system's manager, with
/// the target to drive them on. `None` when the package has no service.
fn units_of(manifest: &InstallManifest) -> Result<Option<(Target, Vec<Unit>)>> {
    if manifest.service.is_none() {
        return Ok(None);
    }
    let target = Target::for_scope(manifest.scope)?;
    Ok(declared_units(manifest, &target)?.map(|units| (target, units)))
}

/// The services an installed package declares that belong to `target`.
/// `None` when it declares none at all.
///
/// Shipped units belong to the (sub-)package that installed their file, so
/// each sub-package of a split package handles its own.
///
/// # Errors
///
/// Returns an error if the declaration is not valid, or has nothing for the
/// target's manager.
pub fn declared_units(
    manifest: &InstallManifest,
    target: &Target
) -> Result<Option<Vec<Unit>>> {
    let Some(service) = &manifest.service else {
        return Ok(None);
    };
    validate(service)?;
    let shipped = service
        .units
        .get(target.manager.key())
        .filter(|u| !u.is_empty());
    if let Some(shipped) = shipped {
        if manifest.scope != Scope::System {
            bail!(
                "'{}' ships {} services, which run system-wide: install it in \
                 the system scope",
                manifest.name,
                target.manager.key()
            );
        }
        let units = shipped
            .iter()
            .filter(|name| owns_unit_file(manifest, target, name))
            .map(|name| Unit {
                name: unit_name(target.manager, name),
                generated: false
            })
            .collect();
        return Ok(Some(units));
    }
    if service.run.is_none() {
        bail!(
            "'{}' has no service for {}",
            manifest.name,
            target.manager.key()
        );
    }
    if target.manager == Manager::OpenRc {
        bail!(
            "'{}' has only a generated (`run`) service, which needs systemd, \
             launchd or Windows; for OpenRC the package must ship an init \
             script (`units.openrc`)",
            manifest.name
        );
    }
    // It belongs to the scope the package is installed in.
    if target.user != (manifest.scope != Scope::System) {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(vec![Unit {
        name: unit_name(target.manager, &generated_name(&manifest.name)),
        generated: true
    }]))
}

/// The name of the unit a package file is of, if it is one of `target`'s.
fn unit_of_file<'a>(file: &'a str, target: &Target) -> Option<&'a str> {
    match target.manager {
        Manager::Systemd => systemd::unit_of_file(file, target.user),
        Manager::OpenRc if target.user => None,
        Manager::OpenRc => openrc::unit_of_file(file),
        Manager::Launchd => launchd::unit_of_file(file, target.user),
        // Registered, not files.
        Manager::Windows => None
    }
}

/// The names of the units an installed package has files of for `target`,
/// going by their paths alone.
pub fn unit_files<'a>(
    manifest: &'a InstallManifest,
    target: &'a Target
) -> impl Iterator<Item = &'a str> {
    manifest
        .installed_files
        .iter()
        .filter_map(move |file| unit_of_file(file, target))
}

/// Whether an installed package has unit files for `target`.
#[must_use]
pub fn ships_units(manifest: &InstallManifest, target: &Target) -> bool {
    unit_files(manifest, target).next().is_some()
}

/// The units whose files an installed package has for `target`, declared or
/// not.
#[must_use]
pub fn shipped_units(
    manifest: &InstallManifest,
    target: &Target
) -> Vec<Shipped> {
    let is_systemd = target.manager == Manager::Systemd;
    manifest
        .installed_files
        .iter()
        .filter_map(|file| {
            let name = unit_of_file(file, target)?;
            let path =
                utils::expand_placeholders(file, Path::new(""), manifest.scope)
                    .ok()?;
            let path = Path::new(&path);
            if is_systemd && systemd::is_alias(path) {
                return None;
            }
            Some(Shipped {
                name: name.to_string(),
                enableable: !is_systemd
                    || systemd::read_unit(path)
                        .is_ok_and(|text| systemd::is_enableable(&text)),
                template: is_systemd && systemd::is_template(name)
            })
        })
        .collect()
}

/// The name of the service Zoi generates for a package.
fn generated_name(package: &str) -> String {
    format!("zoi-{package}")
}

/// A unit name as the manager wants it (systemd units get `.service` when
/// they have no type suffix).
#[must_use]
pub fn unit_name(manager: Manager, name: &str) -> String {
    if manager == Manager::Systemd {
        systemd::unit_name(name)
    } else {
        name.to_string()
    }
}

/// Whether this (sub-)package installed the file of a shipped unit, in a
/// place where `target` finds it.
fn owns_unit_file(
    manifest: &InstallManifest,
    target: &Target,
    name: &str
) -> bool {
    match target.manager {
        // Windows services are registered, not files: a package that lists
        // one owns it.
        Manager::Windows => true,
        Manager::Systemd => {
            let kind = if target.user { "user" } else { "system" };
            let file = format!("/systemd/{kind}/{}", systemd::unit_name(name));
            manifest.installed_files.iter().any(|f| f.ends_with(&file))
        }
        manager => shipped_file(manifest, manager, name).is_some()
    }
}

/// The recorded path of a shipped unit's file, if this (sub-)package
/// installed it.
fn shipped_file<'a>(
    manifest: &'a InstallManifest,
    manager: Manager,
    name: &str
) -> Option<&'a String> {
    unit_file_in(&manifest.installed_files, manager, name)
}

/// The path among `files` that is the file of a shipped unit.
fn unit_file_in<'a>(
    files: &'a [String],
    manager: Manager,
    name: &str
) -> Option<&'a String> {
    let name = unit_name(manager, name);
    let suffixes: Vec<String> = match manager {
        Manager::Systemd => ["/systemd/system/", "/systemd/user/"]
            .iter()
            .map(|dir| format!("{dir}{name}"))
            .collect(),
        Manager::OpenRc => vec![format!("/init.d/{name}")],
        Manager::Launchd => vec![format!("/{name}.plist")],
        Manager::Windows => return None
    };
    files
        .iter()
        .find(|f| suffixes.iter().any(|s| f.ends_with(s.as_str())))
}

/// Sets up a package's services after it is installed or upgraded.
///
/// Generated services are (re)written. On a first install (`fresh`) with
/// `run_at_load`, the services are enabled, and started when the manager
/// runs the target system. On an upgrade, services that are running are
/// restarted; see [`upgrade`] when the manifest of the replaced version is
/// at hand.
///
/// # Errors
///
/// Returns an error if a service cannot be set up; the package itself is
/// installed by then. The other services are set up either way.
pub fn activate(manifest: &InstallManifest, fresh: bool) -> Result<()> {
    set_up(manifest, fresh, &[], &[])
}

/// Sets up the services of a package on its first install, when it takes the
/// place of the packages `replaced`, which are still installed.
///
/// As in an upgrade, the services those have too stay as they are, whether
/// the user enabled, disabled or blocked them; one that has another name now
/// gets its state when the old package goes (see [`deactivate_replaced`]).
/// Only the other ones are set up as [`activate`] does.
///
/// # Errors
///
/// As [`activate`].
pub fn activate_in_place(
    manifest: &InstallManifest,
    replaced: &[InstallManifest]
) -> Result<()> {
    set_up(manifest, true, &[], replaced)
}

/// Sets up a package's services after it replaced the version `previous`
/// describes, whose dropped files are gone by now.
///
/// Services only the previous version had are stopped and disabled, and
/// deleted if Zoi generated them. One that moved to another sub-package is
/// left as it is: that one may not be installed yet (see [`drop_moved`]).
/// When one of them was enabled, the services new in this version take its
/// place and are enabled. With `restart = false` nothing that runs is
/// stopped.
///
/// # Errors
///
/// As [`activate`].
pub fn upgrade(
    manifest: &InstallManifest,
    previous: &InstallManifest
) -> Result<()> {
    // A version whose services could not be used here left none behind.
    let Ok(Some((target, old))) = units_of(previous) else {
        return set_up(manifest, false, &[], &[]);
    };
    // Also when the new version's services cannot be used here: the error
    // is reported below, after the old ones are gone.
    let new = units_of(manifest)
        .ok()
        .flatten()
        .map_or_else(Vec::new, |(_, units)| units);
    let mut was_enabled = false;
    let mut dropped = false;
    for unit in old.iter().filter(|unit| !new.contains(unit)) {
        // Another package, or another sub-package, has it now.
        let still_there = !unit.generated
            && (lists_unit(manifest, target.manager, &unit.name)
                || shipped_file(previous, target.manager, &unit.name)
                    .is_some_and(|file| is_on_disk(file, previous.scope)));
        if !still_there {
            println!("Removing service {}...", unit.name);
            let stop = restarts(previous) && restarts(manifest);
            was_enabled |= drop_unit(&target, unit, stop)?;
            dropped = true;
        }
    }
    if dropped {
        reload(&target)?;
    }
    let replacements: Vec<Unit> = new
        .into_iter()
        .filter(|unit| was_enabled && !old.contains(unit))
        .collect();
    set_up(manifest, false, &replacements, &[])
}

/// Whether the package of `manifest`, in any of its sub-packages, ships the
/// unit `name`: they all have the same `units`.
fn lists_unit(
    manifest: &InstallManifest,
    manager: Manager,
    name: &str
) -> bool {
    manifest
        .service
        .as_ref()
        .and_then(|service| service.units.get(manager.key()))
        .is_some_and(|units| {
            units.iter().any(|unit| unit_name(manager, unit) == name)
        })
}

/// Whether the file a manifest records as `file` exists.
fn is_on_disk(file: &str, scope: Scope) -> bool {
    utils::expand_placeholders(file, Path::new(""), scope)
        .is_ok_and(|path| Path::new(&path).exists())
}

/// Stops and disables the services a transaction moved to a sub-package that
/// is not installed, and returns their names. To be called once all of its
/// packages are in place.
///
/// `installed` are the packages installed now, `changed_files` the files the
/// transaction installed, replaced or removed, as manifests record them.
///
/// # Errors
///
/// Returns an error if a service cannot be disabled.
pub fn drop_moved(
    installed: &[InstallManifest],
    changed_files: &[String]
) -> Result<Vec<String>> {
    let mut dropped: Vec<String> = Vec::new();
    for manifest in installed.iter().filter(|m| m.scope == Scope::System) {
        let Some(service) = &manifest.service else {
            continue;
        };
        if service.units.values().all(Vec::is_empty) {
            continue;
        }
        let target = Target::for_scope(manifest.scope)?;
        for name in service
            .units
            .get(target.manager.key())
            .into_iter()
            .flatten()
        {
            let unit = Unit {
                name: unit_name(target.manager, name),
                generated: false
            };
            let gone = unit_file_in(changed_files, target.manager, name)
                .is_some_and(|file| !is_on_disk(file, manifest.scope));
            let owned = installed.iter().any(|other| {
                shipped_file(other, target.manager, name).is_some()
            });
            if !gone || owned || dropped.contains(&unit.name) {
                continue;
            }
            println!("Removing service {}...", unit.name);
            drop_unit(&target, &unit, service.restart)?;
            reload(&target)?;
            dropped.push(unit.name);
        }
    }
    Ok(dropped)
}

/// Text from a service as a terminal can safely show it: without the
/// characters that control one.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .collect()
}

/// Whether a package's services may be stopped and restarted without being
/// asked for.
fn restarts(manifest: &InstallManifest) -> bool {
    manifest
        .service
        .as_ref()
        .is_none_or(|service| service.restart)
}

/// Disables a unit the installed version no longer has, whose file may be
/// gone already, stops it (`stop`), and deletes it if Zoi generated it.
/// Returns whether it was enabled.
fn drop_unit(target: &Target, unit: &Unit, stop: bool) -> Result<bool> {
    let enabled = match target.manager {
        Manager::Systemd => systemd::drop_unit(target, unit, stop)?,
        Manager::OpenRc => openrc::drop_unit(target, unit)?,
        Manager::Launchd => launchd::drop_unit(target, unit, stop),
        Manager::Windows => windows::drop_unit(target, unit, stop)
    };
    if unit.generated {
        remove_generated(target, &unit.name)?;
    }
    Ok(enabled)
}

/// Removes the links named `name` in those directories of `parent` whose
/// name `is_target` accepts: they enable a unit there. Returns whether
/// there were any.
fn remove_unit_links(
    parent: &Path,
    name: &str,
    is_target: impl Fn(&str) -> bool
) -> Result<bool> {
    let mut found = false;
    for dir in fs::read_dir(parent).into_iter().flatten().flatten() {
        let link = dir.path().join(name);
        if is_target(&dir.file_name().to_string_lossy()) && link.is_symlink() {
            fs::remove_file(&link).with_context(|| {
                format!("Failed to remove {}", link.display())
            })?;
            found = true;
        }
    }
    Ok(found)
}

/// The declared services of a package that something here can run, for
/// setting them up and removing them. A system without a service manager,
/// or whose manager the package has nothing for, is nothing to complain
/// about at each install.
fn units_here(
    manifest: &InstallManifest
) -> Result<Option<(Target, Vec<Unit>)>> {
    let Some(service) = &manifest.service else {
        return Ok(None);
    };
    let Some(manager) = Manager::find()? else {
        return Ok(None);
    };
    let has_any = service.run.is_some()
        || service
            .units
            .get(manager.key())
            .is_some_and(|units| !units.is_empty());
    if !has_any && !service.run_at_load {
        return Ok(None);
    }
    units_of(manifest)
}

/// Says once that nothing here starts services, for a package that asks for
/// its service to be started.
fn hint_no_manager() {
    static HINTED: AtomicBool = AtomicBool::new(false);
    if !HINTED.swap(true, Ordering::Relaxed) {
        println!(
            "This system has no service manager, so services are not started."
        );
    }
}

/// The names of units, for a message.
fn list_names(units: &[Unit]) -> String {
    let names: Vec<&str> = units.iter().map(|u| u.name.as_str()).collect();
    names.join(", ")
}

/// Sets up a package's services: see [`activate`]. On an upgrade, those in
/// `replacements` are enabled; on a first install, those that the packages
/// `replaced` have are not (see [`activate_in_place`]).
fn set_up(
    manifest: &InstallManifest,
    fresh: bool,
    replacements: &[Unit],
    replaced: &[InstallManifest]
) -> Result<()> {
    let Some(service) = &manifest.service else {
        return Ok(());
    };
    if fresh && service.run_at_load && Manager::find()?.is_none() {
        hint_no_manager();
    }
    let Some((target, units)) = units_here(manifest)? else {
        return Ok(());
    };
    if units.is_empty() {
        return Ok(());
    }
    for unit in units.iter().filter(|u| u.generated) {
        write_generated(&target, &unit.name, &expanded(manifest, service)?)?;
    }
    reload(&target)?;
    let before: Vec<(&InstallManifest, Vec<Unit>)> = replaced
        .iter()
        .map(|old| (old, all_units(old, &target)))
        .collect();
    let had = |is_it: &dyn Fn(&InstallManifest, &Unit) -> bool| {
        before
            .iter()
            .any(|(old, units)| units.iter().any(|unit| is_it(old, unit)))
    };
    let (enable, mut rest): (Vec<Unit>, Vec<Unit>) =
        units.into_iter().partition(|unit| {
            if fresh {
                service.run_at_load
                    && !had(&|old, other| {
                        is_same_unit(&target, (old, other), (manifest, unit))
                    })
            } else {
                replacements.contains(unit)
            }
        });
    // They are what the user made them.
    rest.retain(|unit| !had(&|_, other| other.name == unit.name));
    // One that fails must not keep the others from running the new version.
    let mut errors = Vec::new();
    if !enable.is_empty() {
        println!("Enabling service {}...", list_names(&enable));
        let now = fresh || service.restart;
        errors.extend(set_enabled(&target, &enable, true, now).err());
    }
    if !fresh {
        if service.restart {
            errors.extend(try_restart(&target, &rest).err());
        }
    } else if target.manager == Manager::Launchd {
        // It starts what it finds at the next boot, unless told not to.
        errors.extend(set_enabled(&target, &rest, false, true).err());
    }
    joined(errors)
}

/// One error from several, if there are any.
fn joined(errors: Vec<anyhow::Error>) -> Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    let errors: Vec<String> =
        errors.into_iter().map(|e| format!("{e:#}")).collect();
    Err(anyhow!("{}", errors.join("; ")))
}

/// Does something with each unit, going on with the others when one fails.
fn each(units: &[Unit], work: impl Fn(&Unit) -> Result<()>) -> Result<()> {
    joined(
        units
            .iter()
            .filter_map(|unit| {
                work(unit).err().map(|e| anyhow!("{}: {e:#}", unit.name))
            })
            .collect()
    )
}

/// Those of `units` that run.
fn running(target: &Target, units: &[Unit]) -> Vec<Unit> {
    if !target.live || skip_commands() {
        return Vec::new();
    }
    let statuses = statuses(target, units).unwrap_or_default();
    units
        .iter()
        .zip(statuses)
        .filter(|(_, status)| status.state == State::Running)
        .map(|(unit, _)| unit.clone())
        .collect()
}

/// Stops and disables a package's services before its files are removed,
/// and deletes the services Zoi generated for it. With `restart = false`
/// they are not stopped, and those that run are named.
///
/// `others_remain` says whether other sub-packages of the package stay
/// installed: they keep its generated service.
///
/// # Errors
///
/// Returns an error if a service cannot be stopped, disabled or removed.
pub fn deactivate(
    manifest: &InstallManifest,
    others_remain: bool
) -> Result<()> {
    let Some((target, mut units)) = units_here(manifest)? else {
        return Ok(());
    };
    units.retain(|unit| !(unit.generated && others_remain));
    remove_units(manifest, &target, &units)
}

/// Hands the services of a package that others replace over to them, before
/// its files are removed. `installed` are the installed packages,
/// `successors` those of them that take its place.
///
/// A unit another package has as well is that one's now: it stays as it is,
/// and is restarted if it runs, as in an upgrade. One that a successor has
/// under another name (see [`is_same_unit`]) goes, and that one is enabled,
/// blocked and started as it was. The rest is stopped and disabled, as
/// [`deactivate`] does.
///
/// # Errors
///
/// Returns an error if a service cannot be removed or set up.
pub fn deactivate_replaced(
    manifest: &InstallManifest,
    installed: &[InstallManifest],
    successors: &[InstallManifest]
) -> Result<()> {
    let Some(target) = target_here(manifest)? else {
        return Ok(());
    };
    let others: Vec<Unit> = installed
        .iter()
        .filter(|other| {
            other.scope == manifest.scope
                && !(other.name == manifest.name
                    && other.repo == manifest.repo
                    && other.registry_handle == manifest.registry_handle
                    && other.sub_package == manifest.sub_package)
        })
        .flat_map(|other| all_units(other, &target))
        .collect();
    let declared = units_here(manifest)?.map_or_else(Vec::new, |(_, u)| u);
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    let mut moved = Vec::new();
    for unit in all_units(manifest, &target) {
        if others.iter().any(|other| other.name == unit.name) {
            // What a package does not declare is not Zoi's to restart.
            if declared.contains(&unit) {
                kept.push(unit);
            }
            continue;
        }
        let new = successors.iter().find_map(|new| {
            all_units(new, &target)
                .into_iter()
                .find(|other| {
                    is_same_unit(&target, (manifest, &unit), (new, other))
                })
                .map(|other| (new, other))
        });
        match new {
            Some((new, other)) => moved.push((unit, new, other)),
            // Nor to disable.
            None if declared.contains(&unit) => dropped.push(unit),
            None => {}
        }
    }
    let restart = restarts(manifest) && successors.iter().all(restarts);
    if !dropped.is_empty() {
        remove_units(manifest, &target, &dropped)?;
    }
    // Asked before the first one is changed.
    let states: Vec<(AtBoot, bool)> = moved
        .iter()
        .map(|(unit, ..)| {
            let runs = !running(&target, std::slice::from_ref(unit)).is_empty();
            (at_boot(&target, unit), runs)
        })
        .collect();
    for ((unit, ..), (state, _)) in moved.iter().zip(&states) {
        drop_unit(&target, unit, restart)?;
        if *state == AtBoot::Blocked {
            set_blocked(&target, unit, false)?;
        }
    }
    if !moved.is_empty() || (!kept.is_empty() && restart) {
        reload(&target)?;
    }
    let mut errors = Vec::new();
    for ((_, _, unit), (state, runs)) in moved.iter().zip(states) {
        errors.extend(take_over(&target, unit, state, runs && restart).err());
    }
    if !kept.is_empty() && restart {
        errors.extend(try_restart(&target, &kept).err());
    }
    joined(errors)
}

/// Brings `unit` into the state of the one it takes the place of: whether it
/// starts at boot (`state`), and whether it is started now (`start`).
///
/// # Errors
///
/// Returns an error if the service manager cannot do that.
fn take_over(
    target: &Target,
    unit: &Unit,
    state: AtBoot,
    start: bool
) -> Result<()> {
    match state {
        AtBoot::Blocked => set_blocked(target, unit, true),
        AtBoot::Enabled => {
            println!("Enabling service {}...", unit.name);
            set_enabled(target, std::slice::from_ref(unit), true, start)
        }
        _ if start => {
            let services = Services {
                units: vec![unit.clone()],
                manifest: None
            };
            perform(target, &[services], Action::Start)
        }
        // It is off, as nothing enabled it: see `activate_in_place`.
        _ => Ok(())
    }
}

/// Whether a unit starts at boot.
///
/// For systemd its files tell that: the unit can have become an alias of the
/// one that takes its place, for which systemd would answer then.
fn at_boot(target: &Target, unit: &Unit) -> AtBoot {
    let name = std::slice::from_ref(&unit.name);
    let statuses = match target.manager {
        Manager::Systemd => systemd::statuses_from_files(name, target.user),
        _ if skip_commands() => return AtBoot::Unknown,
        _ => statuses(target, std::slice::from_ref(unit))
    };
    statuses
        .ok()
        .and_then(|statuses| statuses.first().map(|status| status.enabled))
        .unwrap_or_default()
}

/// Blocks a unit, so that nothing can start it, or undoes that. Only where
/// [`at_boot`] can tell that one is blocked.
fn set_blocked(target: &Target, unit: &Unit, block: bool) -> Result<()> {
    let action = if block {
        Action::Block
    } else {
        Action::Unblock
    };
    match target.manager {
        Manager::Systemd => systemd::set_blocked(target, unit, block),
        Manager::Windows => windows::act(target, unit, action).map(|_| ()),
        Manager::OpenRc | Manager::Launchd => Ok(())
    }
}

/// Where the services of a package are, if something here can run any.
fn target_here(manifest: &InstallManifest) -> Result<Option<Target>> {
    if Manager::find()?.is_none() {
        return Ok(None);
    }
    Target::for_scope(manifest.scope).map(Some)
}

/// The units of a package: those it declares, and the others it has files of.
fn all_units(manifest: &InstallManifest, target: &Target) -> Vec<Unit> {
    let declared = declared_units(manifest, target).ok().flatten();
    let mut units = declared.unwrap_or_default();
    for name in unit_files(manifest, target) {
        if !units.iter().any(|unit| unit.name == name) {
            units.push(Unit {
                name: name.to_string(),
                generated: false
            });
        }
    }
    units
}

/// Whether the unit of a package and that of one that takes its place are the
/// same service: they have the same name, one is an alias of the other, or
/// Zoi generates both, which are named after their packages.
fn is_same_unit(
    target: &Target,
    (old, old_unit): (&InstallManifest, &Unit),
    (new, new_unit): (&InstallManifest, &Unit)
) -> bool {
    let is_alias = |manifest, unit: &Unit, name: &String| {
        target.manager == Manager::Systemd
            && !unit.generated
            && aliases(manifest, target, &unit.name).contains(name)
    };
    old_unit.name == new_unit.name
        || (old_unit.generated && new_unit.generated)
        || is_alias(new, new_unit, &old_unit.name)
        || is_alias(old, old_unit, &new_unit.name)
}

/// The other names of a systemd unit of a package: those it gets when it is
/// enabled, and the links to it that the package has.
fn aliases(
    manifest: &InstallManifest,
    target: &Target,
    unit: &str
) -> Vec<String> {
    let mut found = Vec::new();
    for file in &manifest.installed_files {
        let Some(name) = unit_of_file(file, target) else {
            continue;
        };
        let Ok(path) =
            utils::expand_placeholders(file, Path::new(""), manifest.scope)
        else {
            continue;
        };
        let path = Path::new(&path);
        if name == unit {
            found.extend(systemd::aliases(path));
        } else if fs::read_link(path)
            .is_ok_and(|to| to.file_name().is_some_and(|to| to == unit))
        {
            found.push(name.to_string());
        }
    }
    found
}

/// Stops and disables `units` of `manifest`, and deletes those Zoi generated.
///
/// # Errors
///
/// As [`deactivate`].
fn remove_units(
    manifest: &InstallManifest,
    target: &Target,
    units: &[Unit]
) -> Result<()> {
    let stop = restarts(manifest);
    let left = if stop {
        Vec::new()
    } else {
        running(target, units)
    };
    if let Err(e) = set_enabled(target, units, false, stop) {
        eprintln!(
            "Warning: could not {} {}: {e}",
            if stop { "stop" } else { "disable" },
            list_names(units)
        );
    }
    let mut removed = false;
    for unit in units.iter().filter(|unit| unit.generated) {
        remove_generated(target, &unit.name)?;
        removed = true;
    }
    if removed {
        reload(target)?;
    }
    for unit in left {
        println!(
            "{0} no longer starts by itself, but still runs: 'zoi service \
             stop {0}' ends it",
            unit.name
        );
    }
    Ok(())
}

/// Whether starting the running system's (or, with `user`, the user's)
/// service `name` anew ends the user's session.
#[must_use]
pub fn ends_session(name: &str, user: bool) -> bool {
    // The login prompt of a text console.
    name.starts_with("getty@")
        || name.starts_with("serial-getty@")
        || Target::detect(user).is_ok_and(|target| {
            target.manager == Manager::Systemd
                && systemd::ends_session(
                    &target,
                    &Unit {
                        name: name.to_string(),
                        generated: false
                    }
                )
        })
}

/// What to tell after an upgrade of the packages named in `upgraded`: one
/// line for each whose running service was not restarted (`restart =
/// false`) and so still is the old version. Nothing about those whose units
/// are all `told` of already.
#[must_use]
pub fn restart_notes(
    installed: &[InstallManifest],
    upgraded: &[String],
    scope: Scope,
    told: impl Fn(&str) -> bool
) -> Vec<String> {
    let mut seen: Vec<&str> = Vec::new();
    let mut notes = Vec::new();
    for manifest in installed {
        let name = manifest.name.as_str();
        if manifest.scope != scope
            || restarts(manifest)
            || !upgraded.contains(&manifest.name)
            || seen.contains(&name)
        {
            continue;
        }
        let Ok(Some((target, units))) = units_here(manifest) else {
            continue;
        };
        let running = running(&target, &units);
        if running.iter().all(|unit| told(&unit.name)) {
            continue;
        }
        seen.push(name);
        let ends_session = target.manager == Manager::Systemd
            && running
                .iter()
                .any(|unit| systemd::ends_session(&target, unit));
        notes.push(if ends_session {
            format!(
                "{name} was updated; it uses the new version after the next \
                 start of the computer"
            )
        } else {
            format!(
                "{name} was updated; it uses the new version after 'zoi \
                 service restart {name}'"
            )
        });
    }
    notes
}

/// Carries out an action on services, going on with the others when one
/// fails, and says what was done.
///
/// # Errors
///
/// Returns an error if the action needs a running service manager the target
/// system lacks (a `--root`, a chroot), if the manager cannot do it, or if
/// it reports a failure.
pub fn perform(
    target: &Target,
    services: &[Services],
    action: Action
) -> Result<()> {
    if !target.live
        && (!action.works_offline()
            || matches!(target.manager, Manager::Launchd | Manager::Windows))
    {
        target.require_live()?;
    }
    let mut units: Vec<Unit> = Vec::new();
    let mut wrote = false;
    for service in services {
        for unit in &service.units {
            check_unit_name(&unit.name)?;
            if let Some(manifest) = &service.manifest
                && unit.generated
            {
                wrote |= write_missing(manifest, target, unit)?;
            }
            if !units.contains(unit) {
                units.push(unit.clone());
            }
        }
    }
    if wrote {
        reload(target)?;
    } else if target.manager == Manager::Systemd {
        systemd::refresh(target, &units)?;
    }
    if target.manager == Manager::Systemd {
        for line in systemd::act(target, &units, action)? {
            println!("{line}");
        }
        return Ok(());
    }
    each(&units, |unit| {
        let said = match target.manager {
            Manager::OpenRc => openrc::act(target, unit, action)?,
            Manager::Launchd => launchd::act(target, unit, action)?,
            // systemd was dealt with above.
            Manager::Systemd | Manager::Windows => {
                windows::act(target, unit, action)?
            }
        };
        let said = said.unwrap_or_else(|| done(target, unit, action));
        println!("{said}");
        Ok(())
    })
}

/// Writes the service Zoi generates for a package if it is not there.
/// Returns whether it was written.
fn write_missing(
    manifest: &InstallManifest,
    target: &Target,
    unit: &Unit
) -> Result<bool> {
    let Some(service) = &manifest.service else {
        return Ok(false);
    };
    let exists = if target.manager == Manager::Windows {
        windows::find(&unit.name).is_some()
    } else {
        generated_path(target, &unit.name)?.exists()
    };
    if exists {
        return Ok(false);
    }
    write_generated(target, &unit.name, &expanded(manifest, service)?)?;
    Ok(true)
}

/// What to say when an action on a unit was carried out.
fn done(target: &Target, unit: &Unit, action: Action) -> String {
    let name = &unit.name;
    let when = if target.user {
        "when you log in"
    } else {
        "at boot"
    };
    match action {
        Action::Start => format!("Started {name}"),
        Action::Stop => format!("Stopped {name}"),
        Action::Restart => format!("Restarted {name}"),
        Action::Reload => format!("Reloaded {name}"),
        Action::Enable if target.live => {
            format!("Enabled {name}: it runs now and starts {when}")
        }
        Action::Enable | Action::EnableOnly => {
            format!("Enabled {name}: it starts {when}")
        }
        Action::Disable if target.live => format!(
            "Disabled {name}: it is stopped and no longer starts {when}"
        ),
        Action::Disable | Action::DisableOnly => {
            format!("Disabled {name}: it no longer starts {when}")
        }
        Action::Block => format!("Blocked {name}: nothing can start it"),
        Action::Unblock => format!("Unblocked {name}: it can be started again")
    }
}

/// The status of units, in their order.
///
/// # Errors
///
/// Returns an error if the service manager cannot be asked.
pub fn statuses(target: &Target, units: &[Unit]) -> Result<Vec<UnitStatus>> {
    let names: Vec<String> = units.iter().map(|u| u.name.clone()).collect();
    match target.manager {
        Manager::Systemd => systemd::statuses(target, &names),
        Manager::OpenRc => openrc::statuses(target, &names),
        Manager::Launchd => launchd::statuses(target, &names),
        Manager::Windows => Ok(windows::statuses(&names))
    }
}

/// The status of every service the manager knows.
///
/// # Errors
///
/// Returns an error if the service manager cannot be asked.
pub fn all(target: &Target) -> Result<Vec<UnitStatus>> {
    match target.manager {
        Manager::Systemd => systemd::all(target),
        Manager::OpenRc => openrc::all(target),
        Manager::Launchd => launchd::all(target),
        Manager::Windows => windows::all()
    }
}

/// The names of the services there are, without asking for their state.
#[must_use]
pub fn names(target: &Target) -> BTreeSet<String> {
    match target.manager {
        Manager::Systemd => systemd::names(target.user).unwrap_or_default(),
        Manager::OpenRc => openrc::names(),
        Manager::Launchd => launchd::names(target.user).unwrap_or_default(),
        Manager::Windows => windows::all()
            .unwrap_or_default()
            .into_iter()
            .map(|status| status.unit)
            .collect()
    }
}

/// The unit a name means to the service manager, if it knows one: on
/// systemd a name without an ending is a service, else a socket or a timer.
///
/// # Errors
///
/// Returns an error if the name is not that of a unit, or the manager cannot
/// be asked.
pub fn find(target: &Target, name: &str) -> Result<Option<Unit>> {
    check_unit_name(name)?;
    let found = match target.manager {
        Manager::Systemd => systemd::find(target, name)?,
        Manager::OpenRc => openrc::find(name),
        Manager::Launchd => launchd::find(target, name)?,
        Manager::Windows => windows::find(name)
    };
    Ok(found.map(|name| Unit {
        name,
        generated: false
    }))
}

/// The files the generated service of a package logs to.
fn own_log_files(service: &Services) -> Result<Vec<PathBuf>> {
    let Some(manifest) = &service.manifest else {
        return Ok(Vec::new());
    };
    let Some(declared) = &manifest.service else {
        return Ok(Vec::new());
    };
    if !service.units.iter().any(|unit| unit.generated) {
        return Ok(Vec::new());
    }
    let declared = expanded(manifest, declared)?;
    let mut files: Vec<PathBuf> = [declared.log_path, declared.error_log_path]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .collect();
    files.dedup();
    Ok(files)
}

/// Prints what services logged.
///
/// # Errors
///
/// Returns an error if the manager does not run the target system, if there
/// is no log, if it cannot be read, or if several are to be followed.
pub fn logs(
    target: &Target,
    services: &[Services],
    query: &LogQuery
) -> Result<()> {
    target.require_live()?;
    let mut files = Vec::new();
    let mut units: Vec<Unit> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    let mut places = 0;
    for service in services {
        for unit in &service.units {
            check_unit_name(&unit.name)?;
            if !names.contains(&unit.name.as_str()) {
                names.push(&unit.name);
            }
        }
        let own = own_log_files(service)?;
        if own.is_empty() {
            for unit in &service.units {
                if !units.contains(unit) {
                    units.push(unit.clone());
                }
            }
        } else {
            files.extend(own);
            places += 1;
        }
    }
    // All units log to the one journal; elsewhere each has its own log.
    places += match target.manager {
        Manager::Systemd => usize::from(!units.is_empty()),
        _ => units.len()
    };
    if query.follow && places > 1 {
        bail!(
            "These services log to different places: follow one at a time ({})",
            names.join(", ")
        );
    }
    if !files.is_empty() {
        logfile::show(&files, None, query)?;
    }
    if units.is_empty() {
        return Ok(());
    }
    match target.manager {
        Manager::Systemd => systemd::logs(target, &units, query),
        Manager::OpenRc => openrc::logs(&units, query),
        Manager::Launchd => launchd::logs(target, &units, query),
        Manager::Windows => bail!(
            "Windows keeps no log for each service: look in the Event Viewer \
             (eventvwr.msc) under Windows Logs, or in the program's own log \
             files"
        )
    }
}

/// The last `count` lines a unit logged. `None` when this user may not read
/// them, or there is no log to read.
#[must_use]
pub fn last_lines(
    target: &Target,
    service: &Services,
    unit: &Unit,
    count: u32
) -> Option<Vec<LogLine>> {
    if !target.live || skip_commands() {
        return None;
    }
    let own = own_log_files(service).unwrap_or_default();
    if !own.is_empty() {
        return logfile::last_lines(&own, None, count as usize)
            .map(logfile::without_time);
    }
    match target.manager {
        Manager::Systemd => systemd::last_lines(target, unit, count),
        Manager::OpenRc => openrc::last_lines(unit, count),
        Manager::Launchd => launchd::last_lines(target, unit, count),
        Manager::Windows => None
    }
}

/// The service with `${pkgstore}` (the package's current store directory),
/// `${usrroot}` and `${usrhome}` expanded in its command, paths and
/// environment, as paths the target system sees (without the sysroot).
fn expanded(manifest: &InstallManifest, service: &Service) -> Result<Service> {
    let package_id = utils::generate_package_id(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    );
    let store = utils::get_store_base_dir(manifest.scope)?
        .join(utils::get_package_dir_name(&package_id, &manifest.name))
        .join("latest");
    let store = match sysroot::get_sysroot() {
        Some(root) => store
            .strip_prefix(&root)
            .map_or_else(|_| store.clone(), |rel| Path::new("/").join(rel)),
        None => store
    };
    let home = utils::get_user_home()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    let expand = |value: &str| {
        value
            .replace("${pkgstore}", &store.to_string_lossy())
            .replace("${usrroot}", "")
            .replace("${usrhome}", &home)
    };
    let mut service = service.clone();
    for field in [
        &mut service.run,
        &mut service.working_dir,
        &mut service.log_path,
        &mut service.error_log_path
    ] {
        if let Some(value) = field.as_mut() {
            *value = expand(value);
        }
    }
    if let Some(env) = service.env.as_mut() {
        for value in env.values_mut() {
            *value = expand(value);
        }
    }
    Ok(service)
}

/// Whether service-manager commands are skipped (tests).
fn skip_commands() -> bool {
    env::var_os(SKIP_COMMANDS_VAR).is_some()
}

/// Runs a service-manager command, failing on a non-zero exit.
fn run(cmd: &mut Command, what: &str) -> Result<()> {
    if skip_commands() {
        return Ok(());
    }
    let status = crate::screen::status(cmd)
        .with_context(|| format!("Failed to run {what}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("{what} failed ({status})"))
    }
}

/// Runs a command and returns its trimmed output, whatever its exit code.
fn output(cmd: &mut Command) -> Option<(bool, String)> {
    let out = cmd.output().ok()?;
    Some((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    ))
}

/// Makes the manager see changed service files.
///
/// # Errors
///
/// Returns an error if the manager reports a failure.
pub fn reload(target: &Target) -> Result<()> {
    match target.manager {
        Manager::Systemd => systemd::reload(target),
        Manager::OpenRc | Manager::Launchd | Manager::Windows => Ok(())
    }
}

/// Enables or disables units; with `now` they are started or stopped too.
/// Without a running manager only the enablement changes.
fn set_enabled(
    target: &Target,
    units: &[Unit],
    enable: bool,
    now: bool
) -> Result<()> {
    match target.manager {
        Manager::Systemd => systemd::set_enabled(target, units, enable, now),
        Manager::OpenRc => {
            each(units, |u| openrc::set_enabled(target, u, enable, now))
        }
        Manager::Launchd => {
            each(units, |u| launchd::set_enabled(target, u, enable, now))
        }
        Manager::Windows => {
            each(units, |u| windows::set_enabled(target, u, enable, now))
        }
    }
}

/// Restarts those units that are running (after an upgrade); what was
/// stopped stays so.
///
/// # Errors
///
/// Returns an error if the manager reports a failure.
pub fn try_restart(target: &Target, units: &[Unit]) -> Result<()> {
    if !target.live {
        return Ok(());
    }
    match target.manager {
        Manager::Systemd => systemd::try_restart(target, units),
        Manager::OpenRc => each(units, openrc::try_restart),
        Manager::Launchd => each(units, |u| launchd::try_restart(target, u)),
        Manager::Windows => each(units, windows::try_restart)
    }
}

/// Where Zoi writes a generated service file (`None` on Windows, where
/// services are registered instead).
///
/// # Errors
///
/// Returns an error if the user has no home directory.
pub fn generated_path(target: &Target, name: &str) -> Result<PathBuf> {
    let home = || {
        utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not find the home directory"))
    };
    let path = match (target.manager, target.user) {
        (Manager::Systemd, true) => {
            home()?.join(".config/systemd/user").join(name)
        }
        (Manager::Systemd, false) => {
            PathBuf::from("/etc/systemd/system").join(name)
        }
        (Manager::Launchd, true) => home()?
            .join("Library/LaunchAgents")
            .join(format!("{name}.plist")),
        (Manager::Launchd, false) => PathBuf::from("/Library/LaunchDaemons")
            .join(format!("{name}.plist")),
        (Manager::OpenRc, _) => PathBuf::from("/etc/init.d").join(name),
        (Manager::Windows, _) => return Ok(PathBuf::new())
    };
    Ok(sysroot::apply_sysroot(path))
}

/// The text of the file Zoi generates for `service`.
///
/// # Errors
///
/// Returns an error if it has no command, or if the manager has no such
/// files.
pub fn generated_text(
    target: &Target,
    name: &str,
    service: &Service
) -> Result<String> {
    let run_cmd = command_of(service)?;
    Ok(match target.manager {
        Manager::Systemd => {
            systemd::systemd_unit(name, run_cmd, service, target.user)
        }
        Manager::Launchd => launchd::plist_xml(name, run_cmd, service),
        Manager::OpenRc => bail!("OpenRC services cannot be generated"),
        Manager::Windows => bail!("Windows has no files for services")
    })
}

/// The command of a service Zoi generates.
fn command_of(service: &Service) -> Result<&str> {
    service
        .run
        .as_deref()
        .ok_or_else(|| anyhow!("service{{}} has no `run` command"))
}

/// Writes (or registers, on Windows) the service Zoi generates.
fn write_generated(
    target: &Target,
    name: &str,
    service: &Service
) -> Result<()> {
    if target.manager == Manager::Windows {
        return windows::register(name, command_of(service)?, service);
    }
    let content = generated_text(target, name, service)?;
    let path = generated_path(target, name)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
    }
    fs::write(&path, content)
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Removes (or unregisters) a generated service.
fn remove_generated(target: &Target, name: &str) -> Result<()> {
    if target.manager == Manager::Windows {
        return windows::unregister(name);
    }
    let path = generated_path(target, name)?;
    if path.exists() {
        println!("Removing service file: {}", path.display());
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::systemd::systemd_unit;
    use super::{Service, validate};

    /// A generated service with every field set.
    fn sample() -> Service {
        Service {
            run: Some("/usr/bin/app --port 80%".to_string()),
            working_dir: Some("/srv".to_string()),
            env: Some(HashMap::from([(
                "GREETING".to_string(),
                "say \"hi\"".to_string()
            )])),
            ..Service::default()
        }
    }

    #[test]
    fn systemd_unit_escapes_values() {
        let unit = systemd_unit(
            "zoi-app.service",
            "/usr/bin/app 80%",
            &sample(),
            false
        );
        assert!(unit.contains("ExecStart=/usr/bin/app 80%%\n"));
        assert!(unit.contains("Environment=\"GREETING=say \\\"hi\\\"\"\n"));
        assert!(unit.contains("WantedBy=multi-user.target"));
    }

    #[test]
    fn validate_rejects_bad_blocks() {
        assert!(validate(&sample()).is_ok());
        assert!(validate(&Service::default()).is_err());
        let mut newline = sample();
        newline.run = Some("a\nExecStartPre=evil".to_string());
        assert!(validate(&newline).is_err());
        let shipped = Service {
            units: BTreeMap::from([(
                "systemd".to_string(),
                vec!["sshd.service".to_string()]
            )]),
            ..Service::default()
        };
        assert!(validate(&shipped).is_ok());
        let unknown = Service {
            units: BTreeMap::from([("upstart".to_string(), vec!["x".into()])]),
            ..Service::default()
        };
        assert!(validate(&unknown).is_err());
        let path = Service {
            units: BTreeMap::from([(
                "systemd".to_string(),
                vec!["../etc/x".to_string()]
            )]),
            ..Service::default()
        };
        assert!(validate(&path).is_err());
    }
}
