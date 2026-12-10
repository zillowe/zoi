//! Background services declared by a package's `service{}` block.
//!
//! A package either ships its own service files (`units`, listed per
//! service manager) or asks Zoi to generate one from a command (`run`).
//! Either way Zoi drives the system's service manager for it: systemd or
//! OpenRC on Linux, launchd on macOS and the service control manager on
//! Windows. Nothing outside this module talks to a service manager for a
//! package, so a new manager is added here alone.
//!
//! Installing a package sets its services up (enabling and starting them
//! the first time when `run_at_load` is set, restarting running ones on an
//! upgrade), and removing it stops and disables them before its files go.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use anyhow::{Context, Result, anyhow, bail};

use crate::types::{InstallManifest, Scope, Service};
use crate::{sysroot, utils};

/// Skips every service-manager command (files are still written); for
/// tests.
const SKIP_COMMANDS_VAR: &str = "ZOI_TEST_SKIP_SERVICE_COMMANDS";

/// Forces the service manager (`systemd`, `openrc`, `launchd`, `windows`)
/// instead of detecting it.
const MANAGER_VAR: &str = "ZOI_SERVICE_MANAGER";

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
        if let Ok(forced) = env::var(MANAGER_VAR) {
            return Self::from_key(&forced).ok_or_else(|| {
                anyhow!("{MANAGER_VAR}={forced} is not a known service manager")
            });
        }
        match env::consts::OS {
            "macos" => Ok(Self::Launchd),
            "windows" => Ok(Self::Windows),
            "linux" => {
                let root = sysroot::apply_sysroot("/");
                let live = sysroot::get_sysroot().is_none();
                if live && Path::new("/run/systemd/system").is_dir() {
                    return Ok(Self::Systemd);
                }
                if live && Path::new("/run/openrc").is_dir() {
                    return Ok(Self::OpenRc);
                }
                let has = |paths: &[&str]| {
                    paths.iter().any(|p| root.join(p).exists())
                };
                if has(&["usr/lib/systemd/systemd", "lib/systemd/systemd"]) {
                    return Ok(Self::Systemd);
                }
                if has(&[
                    "sbin/openrc-run",
                    "usr/sbin/openrc-run",
                    "usr/bin/openrc-run"
                ]) {
                    return Ok(Self::OpenRc);
                }
                bail!(
                    "No supported service manager (systemd or OpenRC) found \
                     in {}",
                    root.display()
                )
            }
            os => bail!("Service management is not supported on {os}")
        }
    }

    /// Whether the manager is running the system Zoi installs into, so
    /// services can be started and stopped and not only enabled.
    fn is_live(self) -> bool {
        if sysroot::get_sysroot().is_some() {
            return false;
        }
        match self {
            Self::Systemd => Path::new("/run/systemd/system").is_dir(),
            Self::OpenRc => Path::new("/run/openrc").is_dir(),
            Self::Launchd | Self::Windows => true
        }
    }
}

/// An action on a package's services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start the services.
    Start,
    /// Stop the services.
    Stop,
    /// Restart the services.
    Restart,
    /// Show the services' status.
    Status,
    /// Enable the services at boot (or login) and start them.
    Enable,
    /// Disable the services and stop them.
    Disable
}

/// One service of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The name the service manager knows it by (`sshd.service`, `sshd`,
    /// a launchd label, a Windows service name).
    pub name: String,
    /// Whether Zoi generates it from `run`, instead of the package
    /// shipping it.
    pub generated: bool
}

/// Where a package's services live: the manager, and how to reach it.
#[derive(Debug, Clone)]
struct Target {
    /// The service manager.
    manager: Manager,
    /// Per-user services (user and project scope) instead of system ones.
    user: bool,
    /// Whether the manager runs the target system (see
    /// [`Manager::is_live`]).
    live: bool
}

impl Target {
    /// The target for a package installed in `scope`.
    fn for_scope(scope: Scope) -> Result<Self> {
        let manager = Manager::detect()?;
        Ok(Self {
            manager,
            user: scope != Scope::System,
            live: manager.is_live()
        })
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

/// Checks a service name from `units`: no path, no option.
fn check_unit_name(name: &str) -> Result<()> {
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

/// The services of an installed package for the system's manager, with
/// the target to drive them on. `None` when the package has no service.
///
/// Shipped units belong to the (sub-)package that installed their file, so
/// each sub-package of a split package handles its own.
fn units_of(manifest: &InstallManifest) -> Result<Option<(Target, Vec<Unit>)>> {
    let Some(service) = &manifest.service else {
        return Ok(None);
    };
    validate(service)?;
    let target = Target::for_scope(manifest.scope)?;
    let shipped = service
        .units
        .get(target.manager.key())
        .filter(|u| !u.is_empty());
    let units = if let Some(shipped) = shipped {
        if target.user {
            bail!(
                "'{}' ships {} services, which run system-wide: install it in \
                 the system scope",
                manifest.name,
                target.manager.key()
            );
        }
        shipped
            .iter()
            .filter(|name| owns_unit_file(manifest, target.manager, name))
            .map(|name| Unit {
                name: unit_name(target.manager, name),
                generated: false
            })
            .collect()
    } else if service.run.is_some() {
        if target.manager == Manager::OpenRc {
            bail!(
                "'{}' has only a generated (`run`) service, which needs \
                 systemd, launchd or Windows; for OpenRC the package must \
                 ship an init script (`units.openrc`)",
                manifest.name
            );
        }
        vec![Unit {
            name: unit_name(target.manager, &generated_name(&manifest.name)),
            generated: true
        }]
    } else {
        bail!(
            "'{}' has no service for {}",
            manifest.name,
            target.manager.key()
        );
    };
    Ok(Some((target, units)))
}

/// The name of the service Zoi generates for a package.
fn generated_name(package: &str) -> String {
    format!("zoi-{package}")
}

/// A unit name as the manager wants it (systemd units get `.service` when
/// they have no type suffix).
fn unit_name(manager: Manager, name: &str) -> String {
    if manager == Manager::Systemd && !name.contains('.') {
        format!("{name}.service")
    } else {
        name.to_string()
    }
}

/// Whether this (sub-)package installed the file of a shipped unit.
fn owns_unit_file(
    manifest: &InstallManifest,
    manager: Manager,
    name: &str
) -> bool {
    let name = unit_name(manager, name);
    let suffixes: Vec<String> = match manager {
        Manager::Systemd => ["/systemd/system/", "/systemd/user/"]
            .iter()
            .map(|dir| format!("{dir}{name}"))
            .collect(),
        Manager::OpenRc => vec![format!("/init.d/{name}")],
        Manager::Launchd => vec![format!("/{name}.plist")],
        // Windows services are registered, not files: a package that
        // lists one owns it.
        Manager::Windows => return true
    };
    manifest
        .installed_files
        .iter()
        .any(|f| suffixes.iter().any(|s| f.ends_with(s.as_str())))
}

/// Sets up a package's services after it is installed or upgraded.
///
/// Generated services are (re)written. On a first install (`fresh`) with
/// `run_at_load`, the services are enabled, and started when the manager
/// runs the target system. On an upgrade, services that are running are
/// restarted.
///
/// # Errors
///
/// Returns an error if a service cannot be set up; the package itself is
/// installed by then.
pub fn activate(manifest: &InstallManifest, fresh: bool) -> Result<()> {
    let Some((target, units)) = units_of(manifest)? else {
        return Ok(());
    };
    if units.is_empty() {
        return Ok(());
    }
    let service = manifest
        .service
        .as_ref()
        .ok_or_else(|| anyhow!("'{}' has no service", manifest.name))?;
    for unit in units.iter().filter(|u| u.generated) {
        write_generated(&target, &unit.name, &expanded(manifest, service)?)?;
    }
    reload(&target)?;
    let enable = fresh && service.run_at_load;
    for unit in &units {
        if enable {
            println!("Enabling service {}...", unit.name);
            set_enabled(&target, unit, true)?;
        } else if !fresh {
            try_restart(&target, unit)?;
        }
    }
    Ok(())
}

/// Stops and disables a package's services before its files are removed,
/// and deletes the services Zoi generated for it.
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
    let Some((target, units)) = units_of(manifest)? else {
        return Ok(());
    };
    let mut removed = false;
    for unit in &units {
        if unit.generated && others_remain {
            continue;
        }
        if let Err(e) = set_enabled(&target, unit, false) {
            eprintln!("Warning: could not stop {}: {e}", unit.name);
        }
        if unit.generated {
            remove_generated(&target, &unit.name)?;
            removed = true;
        }
    }
    if removed {
        reload(&target)?;
    }
    Ok(())
}

/// Runs a `zoi service` action on an installed package's services.
///
/// # Errors
///
/// Returns an error if the package has no service, if the action needs a
/// running service manager the target system lacks (a `--root`, a chroot),
/// or if the manager reports a failure.
pub fn control(manifest: &InstallManifest, action: Action) -> Result<()> {
    let (target, units) = units_of(manifest)?.ok_or_else(|| {
        anyhow!("Package '{}' does not define a service.", manifest.name)
    })?;
    if units.is_empty() {
        bail!(
            "'{}' does not install any of its service files",
            manifest.name
        );
    }
    let service = manifest
        .service
        .as_ref()
        .ok_or_else(|| anyhow!("'{}' has no service", manifest.name))?;
    // Packages installed before Zoi generated services at install time.
    let mut wrote = false;
    for unit in units.iter().filter(|u| u.generated) {
        if action != Action::Status
            && !generated_path(&target, &unit.name)?.exists()
        {
            write_generated(
                &target,
                &unit.name,
                &expanded(manifest, service)?
            )?;
            wrote = true;
        }
    }
    if wrote {
        reload(&target)?;
    }
    let needs_live =
        matches!(action, Action::Start | Action::Stop | Action::Restart);
    if needs_live && !target.live {
        bail!(
            "{} is not running this system (a --root or a chroot): only \
             enable and disable work here",
            target.manager.key()
        );
    }
    for unit in &units {
        match action {
            Action::Enable => set_enabled(&target, unit, true)?,
            Action::Disable => set_enabled(&target, unit, false)?,
            Action::Status => show_status(&target, unit)?,
            Action::Start | Action::Stop | Action::Restart => {
                run_state(&target, unit, action)?;
            }
        }
    }
    Ok(())
}

/// One line of state per service, for `zoi service list`.
///
/// # Errors
///
/// Returns an error if the package's services cannot be resolved.
pub fn status_lines(
    manifest: &InstallManifest
) -> Result<Vec<(String, String)>> {
    let Some((target, units)) = units_of(manifest)? else {
        return Ok(Vec::new());
    };
    Ok(units
        .iter()
        .map(|unit| (unit.name.clone(), state(&target, unit)))
        .collect())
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
    let status = cmd
        .status()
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

/// A `systemctl` command for the target: `--user` for user services,
/// `--root` when systemd does not run the target system.
fn systemctl(target: &Target) -> Command {
    let mut cmd = Command::new("systemctl");
    if target.user {
        cmd.arg("--user");
    }
    if !target.live {
        cmd.arg(format!("--root={}", sysroot::apply_sysroot("/").display()));
    }
    cmd
}

/// The launchd domain of the target: `system`, or the user's GUI session.
fn launchd_domain(target: &Target) -> String {
    if !target.user {
        return "system".to_string();
    }
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    format!("gui/{uid}")
}

/// Makes the manager see changed service files.
fn reload(target: &Target) -> Result<()> {
    if target.manager == Manager::Systemd && target.live {
        let mut cmd = systemctl(target);
        cmd.arg("daemon-reload");
        run(&mut cmd, "systemctl daemon-reload")?;
    }
    Ok(())
}

/// Enables and starts (`true`), or stops and disables (`false`), a unit.
/// Without a running manager only the enablement changes.
fn set_enabled(target: &Target, unit: &Unit, enable: bool) -> Result<()> {
    match target.manager {
        Manager::Systemd => {
            let mut cmd = systemctl(target);
            cmd.arg(if enable { "enable" } else { "disable" });
            if target.live {
                cmd.arg("--now");
            }
            cmd.arg(&unit.name);
            run(&mut cmd, "systemctl")
        }
        Manager::OpenRc => openrc_set_enabled(target, &unit.name, enable),
        Manager::Launchd => {
            let plist = launchd_plist(target, unit)?;
            let domain = launchd_domain(target);
            let mut cmd = Command::new("launchctl");
            if enable {
                cmd.arg("bootstrap").arg(&domain).arg(&plist);
                run(&mut cmd, "launchctl bootstrap")?;
                let mut on = Command::new("launchctl");
                on.arg("enable").arg(format!("{domain}/{}", unit.name));
                run(&mut on, "launchctl enable")
            } else {
                cmd.arg("bootout").arg(&domain).arg(&plist);
                // Not loaded is fine: it is off either way.
                let _ = run(&mut cmd, "launchctl bootout");
                let mut off = Command::new("launchctl");
                off.arg("disable").arg(format!("{domain}/{}", unit.name));
                run(&mut off, "launchctl disable")
            }
        }
        Manager::Windows => {
            let mut config = Command::new("sc");
            config
                .arg("config")
                .arg(&unit.name)
                .arg("start=")
                .arg(if enable { "auto" } else { "disabled" });
            run(&mut config, "sc config")?;
            let mut cmd = Command::new("sc");
            cmd.arg(if enable { "start" } else { "stop" })
                .arg(&unit.name);
            // Already running (or already stopped) is fine.
            let _ = run(&mut cmd, "sc");
            Ok(())
        }
    }
}

/// Enables or disables an `OpenRC` service in the default runlevel, and
/// starts or stops it when `OpenRC` runs the target system.
fn openrc_set_enabled(target: &Target, name: &str, enable: bool) -> Result<()> {
    if !target.live {
        let link = sysroot::apply_sysroot("/etc/runlevels/default").join(name);
        if enable {
            if let Some(dir) = link.parent() {
                fs::create_dir_all(dir)?;
            }
            #[cfg(unix)]
            if !link.is_symlink() {
                std::os::unix::fs::symlink(
                    format!("/etc/init.d/{name}"),
                    &link
                )?;
            }
        } else if link.is_symlink() {
            fs::remove_file(&link)?;
        }
        return Ok(());
    }
    let mut update = Command::new("rc-update");
    update
        .arg(if enable { "add" } else { "del" })
        .arg(name)
        .arg("default");
    if enable {
        run(&mut update, "rc-update add")?;
        let mut start = Command::new("rc-service");
        start.arg(name).arg("start");
        run(&mut start, "rc-service start")
    } else {
        let mut stop = Command::new("rc-service");
        stop.arg("--ifstarted").arg(name).arg("stop");
        let _ = run(&mut stop, "rc-service stop");
        // Not in the runlevel is fine: it is off either way.
        let _ = run(&mut update, "rc-update del");
        Ok(())
    }
}

/// Restarts a unit if it is running (after an upgrade).
fn try_restart(target: &Target, unit: &Unit) -> Result<()> {
    if !target.live {
        return Ok(());
    }
    match target.manager {
        Manager::Systemd => {
            let mut cmd = systemctl(target);
            cmd.arg("try-restart").arg(&unit.name);
            run(&mut cmd, "systemctl try-restart")
        }
        Manager::OpenRc => {
            let mut cmd = Command::new("rc-service");
            cmd.arg("--ifstarted").arg(&unit.name).arg("restart");
            run(&mut cmd, "rc-service restart")
        }
        Manager::Launchd => {
            if skip_commands() || state(target, unit) != "active" {
                return Ok(());
            }
            let mut cmd = Command::new("launchctl");
            cmd.arg("kickstart").arg("-k").arg(format!(
                "{}/{}",
                launchd_domain(target),
                unit.name
            ));
            run(&mut cmd, "launchctl kickstart")
        }
        Manager::Windows => {
            if skip_commands() || state(target, unit) != "active" {
                return Ok(());
            }
            run_state(target, unit, Action::Restart)
        }
    }
}

/// Starts, stops or restarts a unit.
fn run_state(target: &Target, unit: &Unit, action: Action) -> Result<()> {
    let verb = match action {
        Action::Start => "start",
        Action::Stop => "stop",
        _ => "restart"
    };
    match target.manager {
        Manager::Systemd => {
            let mut cmd = systemctl(target);
            cmd.arg(verb).arg(&unit.name);
            run(&mut cmd, &format!("systemctl {verb}"))
        }
        Manager::OpenRc => {
            let mut cmd = Command::new("rc-service");
            cmd.arg(&unit.name).arg(verb);
            run(&mut cmd, &format!("rc-service {verb}"))
        }
        Manager::Launchd => {
            let label = format!("{}/{}", launchd_domain(target), unit.name);
            let mut cmd = Command::new("launchctl");
            match action {
                Action::Start => cmd.arg("kickstart").arg(&label),
                Action::Stop => cmd.arg("kill").arg("SIGTERM").arg(&label),
                _ => cmd.arg("kickstart").arg("-k").arg(&label)
            };
            run(&mut cmd, &format!("launchctl {verb}"))
        }
        Manager::Windows => {
            if action == Action::Restart {
                let mut stop = Command::new("sc");
                stop.arg("stop").arg(&unit.name);
                let _ = run(&mut stop, "sc stop");
                let mut start = Command::new("sc");
                start.arg("start").arg(&unit.name);
                return run(&mut start, "sc start");
            }
            let mut cmd = Command::new("sc");
            cmd.arg(verb).arg(&unit.name);
            run(&mut cmd, &format!("sc {verb}"))
        }
    }
}

/// Prints a unit's status as the manager reports it.
fn show_status(target: &Target, unit: &Unit) -> Result<()> {
    if !target.live {
        println!("{}: {}", unit.name, state(target, unit));
        return Ok(());
    }
    let mut cmd = match target.manager {
        Manager::Systemd => {
            let mut cmd = systemctl(target);
            cmd.arg("status").arg("--no-pager").arg(&unit.name);
            cmd
        }
        Manager::OpenRc => {
            let mut cmd = Command::new("rc-service");
            cmd.arg(&unit.name).arg("status");
            cmd
        }
        Manager::Launchd => {
            let mut cmd = Command::new("launchctl");
            cmd.arg("print").arg(format!(
                "{}/{}",
                launchd_domain(target),
                unit.name
            ));
            cmd
        }
        Manager::Windows => {
            let mut cmd = Command::new("sc");
            cmd.arg("query").arg(&unit.name);
            cmd
        }
    };
    if skip_commands() {
        return Ok(());
    }
    // A stopped service makes these exit non-zero; that is a status, not
    // an error.
    cmd.status()
        .context("Failed to query the service manager")?;
    Ok(())
}

/// A unit's state in one word: `active`/`inactive` when the manager runs
/// the target system, else `enabled`/`disabled`.
fn state(target: &Target, unit: &Unit) -> String {
    if skip_commands() {
        return "inactive".to_string();
    }
    if !target.live {
        return match target.manager {
            Manager::Systemd => {
                let mut cmd = systemctl(target);
                cmd.arg("is-enabled").arg(&unit.name);
                output(&mut cmd).map_or_else(|| "unknown".into(), |o| o.1)
            }
            Manager::OpenRc => {
                let link = sysroot::apply_sysroot("/etc/runlevels/default")
                    .join(&unit.name);
                if link.is_symlink() {
                    "enabled"
                } else {
                    "disabled"
                }
                .to_string()
            }
            Manager::Launchd | Manager::Windows => "unknown".to_string()
        };
    }
    let active = |ok: bool| if ok { "active" } else { "inactive" }.to_string();
    match target.manager {
        Manager::Systemd => {
            let mut cmd = systemctl(target);
            cmd.arg("is-active").arg(&unit.name);
            output(&mut cmd).map_or_else(|| "unknown".into(), |o| o.1)
        }
        Manager::OpenRc => {
            let mut cmd = Command::new("rc-service");
            cmd.arg(&unit.name).arg("status");
            output(&mut cmd).map_or_else(|| "unknown".into(), |o| active(o.0))
        }
        Manager::Launchd => {
            let mut cmd = Command::new("launchctl");
            cmd.arg("print").arg(format!(
                "{}/{}",
                launchd_domain(target),
                unit.name
            ));
            output(&mut cmd).map_or_else(
                || "unknown".into(),
                |o| active(o.0 && o.1.contains("state = running"))
            )
        }
        Manager::Windows => {
            let mut cmd = Command::new("sc");
            cmd.arg("query").arg(&unit.name);
            output(&mut cmd).map_or_else(
                || "unknown".into(),
                |o| active(o.1.contains("RUNNING"))
            )
        }
    }
}

/// Where Zoi writes a generated service file (`None` on Windows, where
/// services are registered instead).
fn generated_path(target: &Target, name: &str) -> Result<PathBuf> {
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

/// The plist of a launchd unit: generated, or shipped by the package.
fn launchd_plist(target: &Target, unit: &Unit) -> Result<PathBuf> {
    if unit.generated {
        return generated_path(target, &unit.name);
    }
    let dir = if target.user {
        utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not find the home directory"))?
            .join("Library/LaunchAgents")
    } else {
        PathBuf::from("/Library/LaunchDaemons")
    };
    Ok(sysroot::apply_sysroot(
        dir.join(format!("{}.plist", unit.name))
    ))
}

/// Writes (or registers, on Windows) the service Zoi generates.
fn write_generated(
    target: &Target,
    name: &str,
    service: &Service
) -> Result<()> {
    let run_cmd = service
        .run
        .as_deref()
        .ok_or_else(|| anyhow!("service{{}} has no `run` command"))?;
    let content = match target.manager {
        Manager::Systemd => systemd_unit(name, run_cmd, service, target.user),
        Manager::Launchd => launchd_plist_xml(name, run_cmd, service),
        Manager::Windows => return register_windows(name, run_cmd, service),
        Manager::OpenRc => bail!("OpenRC services cannot be generated")
    };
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
        let mut cmd = Command::new("sc");
        cmd.arg("delete").arg(name);
        return run(&mut cmd, "sc delete");
    }
    let path = generated_path(target, name)?;
    if path.exists() {
        println!("Removing service file: {}", path.display());
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(())
}

/// Escapes a value for a systemd unit setting: `%` starts a specifier.
fn systemd_escape(value: &str) -> String {
    value.replace('%', "%%")
}

/// The systemd unit for a generated service.
fn systemd_unit(
    name: &str,
    run: &str,
    service: &Service,
    user: bool
) -> String {
    let mut unit = format!(
        "[Unit]\nDescription=Zoi managed service: \
         {name}\n\n[Service]\nExecStart={}\n",
        systemd_escape(run)
    );
    if let Some(dir) = &service.working_dir {
        let _ = writeln!(unit, "WorkingDirectory={}", systemd_escape(dir));
    }
    let mut env: Vec<_> = service.env.iter().flatten().collect();
    env.sort();
    for (k, v) in env {
        let v = systemd_escape(v).replace('\\', "\\\\").replace('"', "\\\"");
        let _ = writeln!(unit, "Environment=\"{k}={v}\"");
    }
    if let Some(log) = &service.log_path {
        let _ = writeln!(unit, "StandardOutput=append:{}", systemd_escape(log));
    }
    if let Some(log) = &service.error_log_path {
        let _ = writeln!(unit, "StandardError=append:{}", systemd_escape(log));
    }
    let _ = write!(
        unit,
        "\n[Install]\nWantedBy={}\n",
        if user {
            "default.target"
        } else {
            "multi-user.target"
        }
    );
    unit
}

/// Escapes text for an XML property list.
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The launchd property list for a generated service. The command runs
/// through `/bin/sh -c`, so its quoting works as in a shell.
fn launchd_plist_xml(name: &str, run: &str, service: &Service) -> String {
    let mut plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \
         \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist \
         version=\"1.0\">\n<dict>\n    <key>Label</key>\n    \
         <string>{}</string>\n    <key>ProgramArguments</key>\n    \
         <array>\n        <string>/bin/sh</string>\n        \
         <string>-c</string>\n        <string>exec {}</string>\n    \
         </array>\n",
        xml_escape(name),
        xml_escape(run)
    );
    let mut key = |k: &str, v: &str| {
        let _ = write!(
            plist,
            "    <key>{k}</key>\n    <string>{}</string>\n",
            xml_escape(v)
        );
    };
    if let Some(dir) = &service.working_dir {
        key("WorkingDirectory", dir);
    }
    if let Some(log) = &service.log_path {
        key("StandardOutPath", log);
    }
    if let Some(log) = &service.error_log_path {
        key("StandardErrorPath", log);
    }
    if let Some(env) = &service.env {
        let mut env: Vec<_> = env.iter().collect();
        env.sort();
        plist.push_str("    <key>EnvironmentVariables</key>\n    <dict>\n");
        for (k, v) in env {
            let _ = write!(
                plist,
                "        <key>{}</key>\n        <string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            );
        }
        plist.push_str("    </dict>\n");
    }
    if service.run_at_load {
        plist.push_str("    <key>RunAtLoad</key>\n    <true/>\n");
    }
    plist.push_str("</dict>\n</plist>\n");
    plist
}

/// Registers a generated Windows service (or updates its command).
fn register_windows(
    name: &str,
    run_cmd: &str,
    service: &Service
) -> Result<()> {
    if skip_commands() {
        return Ok(());
    }
    let exists = Command::new("sc")
        .arg("query")
        .arg(name)
        .output()
        .is_ok_and(|o| o.status.success());
    let mut cmd = Command::new("sc");
    cmd.arg(if exists { "config" } else { "create" })
        .arg(name)
        .arg("binPath=")
        .arg(run_cmd)
        .arg("start=")
        .arg(if service.run_at_load {
            "auto"
        } else {
            "demand"
        });
    run(&mut cmd, "sc create")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::{Service, systemd_unit, validate};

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
