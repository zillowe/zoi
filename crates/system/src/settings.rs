//! System settings from `system.lua`: hostname, time zone, locales, console
//! and keyboard layout, clock synchronisation, networking and `/etc/fstab`.
//!
//! Everything is written under a root directory, so the same code configures
//! a target being assembled by `zoi system distro build` and the live system
//! during `zoi system apply`. Files are only rewritten when their content
//! changes, and files an administrator may also edit (`/etc/hosts`,
//! `/etc/locale.gen`) only get a block Zoi manages, so running it again is
//! harmless.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use colored::Colorize;

use crate::config::{
    AccessControl, KeyboardConfig, SystemConfig, TailscaleConfig
};
use crate::dns::{DNS_FILE, Dns, DnsSetting};
use crate::machine::MachineConfig;
use crate::plan::Change;

/// First line of a block Zoi manages inside a shared file.
const BLOCK_BEGIN: &str = "# BEGIN zoi system.lua (managed, do not edit)";
/// Last line of a block Zoi manages inside a shared file.
const BLOCK_END: &str = "# END zoi system.lua";
/// Header of files Zoi writes completely.
const HEADER: &str =
    "# Written by Zoi from system.lua; changes are overwritten.";

/// `/etc/locale.conf` variables other than `LANG` (see locale.conf(5)).
const LOCALE_VARS: &[&str] = &[
    "LANGUAGE",
    "LC_ADDRESS",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME"
];

/// The services `network = "networkd"` needs.
const NETWORKD_SERVICES: &[&str] =
    &["systemd-networkd.service", "systemd-resolved.service"];

/// The service `ntp = true` means when no other NTP service is installed.
const NTP_SERVICE: &str = "systemd-timesyncd.service";

/// The file systemd-networkd's DHCP configuration is written to.
const NETWORKD_FILE: &str = "/etc/systemd/network/20-wired.network";

/// Where `/etc/resolv.conf` points with `network = "networkd"`.
const RESOLVED_STUB: &str = "/run/systemd/resolve/stub-resolv.conf";

/// The graphical keyboard layout file.
const KEYBOARD_FILE: &str = "/etc/X11/xorg.conf.d/00-keyboard.conf";

/// Prefix of a managed path that names Zoi's block in a shared file rather
/// than a whole file.
const BLOCK_PREFIX: &str = "block:";

/// What [`apply_settings`] changed, and what the caller still has to do.
#[derive(Debug, Default)]
pub struct SettingsReport {
    /// Files written or changed (root-relative, e.g. `/etc/localtime`).
    pub changed: Vec<String>,
    /// Files (or Zoi's blocks in shared files) removed because the setting
    /// that wrote them is no longer in `system.lua`.
    pub removed: Vec<String>,
    /// Settings that could not be applied, with the reason.
    pub warnings: Vec<String>,
    /// Settings that are invalid or could not be written, with the reason.
    /// The other settings are still applied.
    pub errors: Vec<String>,
    /// The paths the configuration's settings manage (whole files, or
    /// `block:<file>` for Zoi's block in a shared file), whether or not they
    /// changed. `/etc/fstab` is never among them: it is not removed when
    /// `filesystems({...})` is.
    pub managed: Vec<String>,
    /// Services to enable (`true`) or disable (`false`): the ones the
    /// settings imply (networkd, timesyncd), overridden by `services({...})`.
    pub services: BTreeMap<String, bool>,
    /// In a dry run, each change with the lines of the file it concerns.
    pub changes: Vec<Change>
}

impl SettingsReport {
    /// Records that `path` was written.
    fn changed(&mut self, path: &str) {
        self.changed.push(path.to_string());
    }

    /// Human readable lines describing the report.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for path in &self.changed {
            lines.push(format!("Configured {path}"));
        }
        for path in &self.removed {
            lines.push(format!("Removed {path}"));
        }
        for warning in &self.warnings {
            lines.push(format!("Warning: {warning}"));
        }
        for error in &self.errors {
            lines.push(format!("Error: {error}"));
        }
        lines
    }
}

/// Prints what [`apply_settings`] changed, and any warnings and errors.
pub fn print_report(report: &SettingsReport) {
    for path in &report.changed {
        println!("{} {}", "Configured".green(), path);
    }
    for path in &report.removed {
        println!("{} {}", "Removed".yellow(), path);
    }
    for warning in &report.warnings {
        println!("{} {}", "Warning:".yellow(), warning);
    }
    for error in &report.errors {
        eprintln!("{} {}", "Error:".red().bold(), error);
    }
    if report.changed.is_empty()
        && report.removed.is_empty()
        && report.warnings.is_empty()
        && report.errors.is_empty()
    {
        println!("{} settings already match system.lua", "::".dimmed());
    }
}

/// The paths `config`'s settings manage: a setting that is present manages
/// its files whether or not it is valid, so a typo never undoes what an
/// earlier apply wrote.
#[must_use]
pub fn managed_paths(config: &SystemConfig) -> Vec<String> {
    let system = &config.system;
    let mut paths: Vec<String> = Vec::new();
    let mut add = |list: &[&str]| {
        paths.extend(list.iter().map(|p| (*p).to_string()));
    };
    if system.hostname.is_some() {
        add(&["/etc/hostname", "block:/etc/hosts"]);
    }
    if system.timezone.is_some() {
        add(&["/etc/localtime"]);
    }
    // Only the files there is something to write to: one a part of the
    // setting wrote before is removed when nothing asks for it any more.
    let locale_settings = system.locale_settings.iter().flatten();
    let generated = match &system.locales {
        Some(list) => !list.is_empty(),
        None => {
            system.locale.is_some()
                || locale_settings.clone().any(|(key, _)| key != "LANGUAGE")
        }
    };
    if generated {
        add(&["block:/etc/locale.gen"]);
    }
    if system.locale.is_some() || locale_settings.count() > 0 {
        add(&["/etc/locale.conf"]);
    }
    if system.keymap.is_some() || system.console_font.is_some() {
        add(&["/etc/vconsole.conf"]);
    }
    let keyboard = system.keyboard.iter().flat_map(|keyboard| {
        [
            &keyboard.layout,
            &keyboard.variant,
            &keyboard.model,
            &keyboard.options
        ]
    });
    if keyboard.flatten().any(|value| !value.is_empty()) {
        add(&[KEYBOARD_FILE]);
    }
    if system.network.as_deref().is_some_and(|n| n != "none") {
        add(&[NETWORKD_FILE, "/etc/resolv.conf"]);
    }
    let network = DnsSetting::from(Dns::Network);
    if system.dns.as_ref().is_some_and(|d| *d != network) {
        add(&[DNS_FILE]);
        let resolv_conf = "/etc/resolv.conf".to_string();
        if !paths.contains(&resolv_conf) {
            paths.push(resolv_conf);
        }
    }
    if let Some(tailscale) = &config.tailscale {
        paths.extend(
            crate::tailscale::managed_files(tailscale)
                .iter()
                .map(|path| (*path).to_string())
        );
    }
    if let Some(machine) = &config.machine {
        paths.extend(
            crate::machine::managed_files(machine)
                .into_iter()
                .map(str::to_string)
        );
    }
    paths
}

/// Applies the `system({...})` settings and `filesystems({...})` to the
/// system under `root` (`/` for the live system).
///
/// Values that are malformed or name something the system does not have (an
/// unknown time zone, locale or keymap), and files that cannot be written,
/// are recorded in the report's `errors`; the other settings are still
/// applied. Settings whose data is not installed at all (no time zone
/// database, no console keymaps) are skipped with a warning naming the
/// package to add.
pub fn apply_settings(
    root: &Path,
    config: &SystemConfig,
    dry_run: bool
) -> SettingsReport {
    let system = &config.system;
    let mut report = SettingsReport {
        managed: managed_paths(config),
        ..SettingsReport::default()
    };
    let mut errors = Vec::new();
    let mut w = Writer {
        root,
        dry_run,
        report: &mut report
    };
    let mut check = |result: Result<()>| {
        if let Err(e) = result {
            errors.push(format!("{e:#}"));
        }
    };

    if let Some(hostname) = &system.hostname {
        check(apply_hostname(&mut w, hostname));
    }
    if let Some(timezone) = &system.timezone {
        check(apply_timezone(&mut w, timezone));
    }
    check(apply_locale(&mut w, config));
    check(apply_console(
        &mut w,
        system.keymap.as_deref(),
        system.console_font.as_deref()
    ));
    if let Some(keyboard) = &system.keyboard {
        check(apply_keyboard(&mut w, keyboard));
    }
    if !config.filesystems.is_empty() {
        let fstab = crate::mount::generate_fstab(&config.filesystems);
        check(apply_fstab(&mut w, &fstab, config.anyway));
    }

    let mut services = BTreeMap::new();
    if let Some(ntp) = system.ntp {
        ntp_services(w.root, ntp, &mut services);
    }
    match system.network.as_deref() {
        None | Some("none") => {}
        Some("networkd") => {
            check(apply_networkd(&mut w));
            for service in NETWORKD_SERVICES {
                services.insert((*service).to_string(), true);
            }
        }
        Some(other) => check(Err(anyhow!(
            "Unknown network '{other}' in system.lua: expected \"networkd\" \
             or \"none\""
        )))
    }
    if let Some(setting) = &system.dns {
        check(apply_dns(&mut w, setting, &mut services));
    }
    access_control_service(&mut w, config, &mut services);
    if let Some(tailscale) = &config.tailscale {
        check(apply_tailscale(&mut w, config, tailscale, &mut services));
    }
    if let Some(machine) = &config.machine {
        check(apply_machine(&mut w, config, machine, &mut services));
    }
    for (name, service) in &config.services {
        services.insert(name.clone(), service.enable);
    }
    report.services = services;
    report.errors = errors;
    report
}

/// Writes the files of `tailscale({...})`, and adds its services to
/// `services`.
fn apply_tailscale(
    w: &mut Writer,
    config: &SystemConfig,
    settings: &TailscaleConfig,
    services: &mut BTreeMap<String, bool>
) -> Result<()> {
    for (path, text) in crate::tailscale::files(w.root, config, settings)? {
        w.write(path, &text)?;
    }
    for service in crate::tailscale::services(settings) {
        services.insert(service.to_string(), true);
    }
    Ok(())
}

/// Writes the files of `machine({...})`, and adds its services to `services`.
fn apply_machine(
    w: &mut Writer,
    config: &SystemConfig,
    settings: &MachineConfig,
    services: &mut BTreeMap<String, bool>
) -> Result<()> {
    let plan = crate::machine::plan(w.root, config, settings, w.dry_run)?;
    for (path, text) in plan.files {
        w.write(path, &text)?;
    }
    // One that is there from before is removed.
    w.report
        .managed
        .retain(|path| !plan.left_out.contains(&path.as_str()));
    for service in plan.services {
        services.insert(service.to_string(), true);
    }
    for warning in plan.warnings {
        w.warn(warning);
    }
    Ok(())
}

/// Where NTP services list themselves, as `timedatectl set-ntp` reads them
/// (systemd's `ntp-units.d`, one unit per line, files in name order).
const NTP_UNITS_DIRS: &[&str] =
    &["etc/systemd/ntp-units.d", "usr/lib/systemd/ntp-units.d"];

/// The directories a unit file is installed in.
const UNIT_DIRS: &[&str] = &[
    "etc/systemd/system",
    "usr/lib/systemd/system",
    "lib/systemd/system"
];

/// Adds the NTP services `ntp = true` (or `false`) means to `services`, as
/// `timedatectl set-ntp` chooses them: the first unit the `ntp-units.d`
/// lists name that is installed under `root` is enabled, and every other
/// listed one (systemd-timesyncd among them) is disabled, so two time
/// services never run at once. With `ntp = false` all of them are disabled.
/// Without any list, systemd-timesyncd is the service.
fn ntp_services(root: &Path, ntp: bool, services: &mut BTreeMap<String, bool>) {
    let installed = |unit: &str| {
        UNIT_DIRS
            .iter()
            .any(|dir| root.join(dir).join(unit).is_file())
    };
    let mut lists: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in NTP_UNITS_DIRS {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // A file in /etc overrides the one of the same name in /usr.
            // systemd reads `*.list` only, case-sensitively.
            let list =
                Path::new(&name).extension().is_some_and(|e| e == "list");
            if list && !lists.contains_key(&name) {
                lists.insert(name, entry.path());
            }
        }
    }
    let mut units: Vec<String> = Vec::new();
    for path in lists.values() {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for unit in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            if !units.iter().any(|u| u == unit) && installed(unit) {
                units.push(unit.to_string());
            }
        }
    }
    if units.is_empty() {
        services.insert(NTP_SERVICE.to_string(), ntp);
        return;
    }
    if !units.iter().any(|u| u == NTP_SERVICE) && installed(NTP_SERVICE) {
        units.push(NTP_SERVICE.to_string());
    }
    for (i, unit) in units.into_iter().enumerate() {
        services.insert(unit, ntp && i == 0);
    }
}

/// Adds `apparmor.service` to `services` as `security({...})` asks (see
/// [`crate::security`]): enabled when `AppArmor` is on, so its profiles are
/// loaded at boot, and disabled when something else is asked for. `AppArmor`
/// without the service, `SELinux` without a policy, or neither installed when
/// nothing is asked for, is a warning naming the package.
fn access_control_service(
    w: &mut Writer,
    config: &SystemConfig,
    services: &mut BTreeMap<String, bool>
) {
    let security = config.security.as_ref();
    let service = crate::security::APPARMOR_SERVICE.to_string();
    let installed = crate::security::has_apparmor(w.root);
    let chosen = crate::security::access_control(w.root, security);
    if chosen.is_none() {
        w.warn(
            "Nothing limits what programs can do: neither SELinux (or \
             /etc/selinux/config turns it off) nor AppArmor is installed. Add \
             the selinux-policy or the apparmor package to packages({...}), \
             or say that you want neither with security({ access_control = \
             \"none\" })"
                .to_string()
        );
        return;
    }
    if chosen == Some(AccessControl::Apparmor) {
        if installed {
            services.insert(service, true);
        } else {
            w.warn(
                "AppArmor is on (security({...})), but apparmor.service is \
                 not installed: add the apparmor package to packages({...}) \
                 so its profiles are loaded"
                    .to_string()
            );
        }
        return;
    }
    if chosen == Some(AccessControl::Selinux)
        && zoi_core::selinux::file_contexts(w.root).is_none()
    {
        w.warn(
            "SELinux is on (security({...})), but it has no policy, or \
             /etc/selinux/config turns it off: add the selinux-policy package \
             to packages({...})"
                .to_string()
        );
    }
    if installed {
        services.insert(service, false);
    }
}

/// Undoes settings that are no longer in `system.lua`: removes each of
/// `paths` (from an earlier [`SettingsReport::managed`]) from the system
/// under `root`. A `block:<file>` loses only Zoi's block; `/etc/resolv.conf`
/// only while it still points at systemd-resolved's stub. What was removed
/// (or, with `dry_run`, would be) and what failed go into `report`.
pub fn unmanage(
    root: &Path,
    paths: &[String],
    dry_run: bool,
    report: &mut SettingsReport
) {
    for path in paths {
        if let Err(e) = unmanage_one(root, path, dry_run, report) {
            // Still there, so the next apply has to try again.
            report.managed.push(path.clone());
            report
                .errors
                .push(format!("Could not remove {path}: {e:#}"));
        }
    }
}

/// Undoes one managed path; see [`unmanage`].
fn unmanage_one(
    root: &Path,
    path: &str,
    dry_run: bool,
    report: &mut SettingsReport
) -> Result<()> {
    if let Some(file) = path.strip_prefix(BLOCK_PREFIX) {
        let host = root.join(file.trim_start_matches('/'));
        let existing = read_or_empty(&host)?;
        if !existing.lines().any(|l| l == BLOCK_BEGIN) {
            return Ok(());
        }
        let rest = with_managed_block(&existing, &[]);
        if dry_run {
            report
                .changes
                .push(Change::file(file, Some(&existing), &rest));
        } else {
            zoi_core::atomic::write(&host, rest, 0o644)?;
        }
        report.removed.push(format!("Zoi's block in {file}"));
        return Ok(());
    }
    if path == "/etc/fstab" {
        return Ok(());
    }
    let host = root.join(path.trim_start_matches('/'));
    let Ok(meta) = fs::symlink_metadata(&host) else {
        return Ok(());
    };
    if path == "/etc/resolv.conf"
        && (!fs::read_link(&host).is_ok_and(|t| t == Path::new(RESOLVED_STUB))
            || resolver_in_use(root, &report.services))
    {
        return Ok(());
    }
    if meta.is_dir() {
        return Ok(());
    }
    if dry_run {
        report.changes.push(Change::remove(path));
    } else {
        fs::remove_file(&host)?;
    }
    report.removed.push(path.to_string());
    Ok(())
}

/// The service that answers on systemd-resolved's stub.
pub const RESOLVED_SERVICE: &str = "systemd-resolved.service";

/// Makes the running resolver read changed settings: systemd-resolved when
/// its DNS servers changed, and `NetworkManager` when `/etc/resolv.conf`
/// did, as it looks there for whom to hand a connection's servers. One that
/// is not running is left alone; what fails is a warning.
pub fn reload_resolver(report: &mut SettingsReport) {
    let touched = |path: &str| {
        report
            .changed
            .iter()
            .chain(&report.removed)
            .any(|p| p == path)
    };
    let mut units = Vec::new();
    if touched(DNS_FILE) {
        units.push(RESOLVED_SERVICE);
    }
    if touched("/etc/resolv.conf") {
        units.push(NETWORKMANAGER_SERVICE);
    }
    for unit in units {
        let done = Command::new("systemctl")
            .args(["try-reload-or-restart", unit])
            .status()
            .is_ok_and(|status| status.success());
        if !done {
            report.warnings.push(format!(
                "Could not reload {unit}: the new DNS settings are used from \
                 the next start"
            ));
        }
    }
}

/// The service whose DNS goes through systemd-resolved when
/// `/etc/resolv.conf` is the stub, as on Fedora's desktops.
const NETWORKMANAGER_SERVICE: &str = "NetworkManager.service";

/// Whether systemd-resolved and its stub `/etc/resolv.conf` are still
/// needed once `network = "networkd"` is gone: `NetworkManager` resolves
/// through them, so they stay while it is enabled, by `services` (what
/// `system.lua` asks for) or on the system under `root` (a package's preset,
/// or by hand). Dropping them would leave the machine without DNS.
#[must_use]
pub fn resolver_in_use(root: &Path, services: &BTreeMap<String, bool>) -> bool {
    resolver_wanted(root, services.get(NETWORKMANAGER_SERVICE).copied())
}

/// Whether `NetworkManager` is enabled: as `asked` says when `system.lua`
/// says anything, else as the system under `root` has it (a link in an
/// `/etc/systemd/system/*.wants` directory).
fn resolver_wanted(root: &Path, asked: Option<bool>) -> bool {
    if let Some(enabled) = asked {
        return enabled;
    }
    let Ok(dirs) = fs::read_dir(root.join("etc/systemd/system")) else {
        return false;
    };
    dirs.flatten().any(|dir| {
        dir.file_name().to_string_lossy().ends_with(".wants")
            && fs::symlink_metadata(dir.path().join(NETWORKMANAGER_SERVICE))
                .is_ok()
    })
}

/// Writes files under the root, recording what changed.
struct Writer<'a> {
    /// The system root (`/` for the live system).
    root: &'a Path,
    /// Report changes without writing anything.
    dry_run: bool,
    /// Where changes and warnings are recorded.
    report: &'a mut SettingsReport
}

impl Writer<'_> {
    /// The host path of a root-relative path such as `/etc/hostname`.
    fn path(&self, guest: &str) -> PathBuf {
        self.root.join(guest.trim_start_matches('/'))
    }

    /// Writes `content` to `guest` unless it already has it.
    fn write(&mut self, guest: &str, content: &str) -> Result<()> {
        let path = self.path(guest);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && fs::read_to_string(&path).is_ok_and(|old| old == content)
        {
            return Ok(());
        }
        if self.dry_run {
            let old = current_text(&path);
            self.report.changes.push(Change::file(
                guest,
                old.as_deref(),
                content
            ));
        } else {
            // A symlink (e.g. a resolv.conf pointing elsewhere) is replaced,
            // never written through.
            zoi_core::atomic::replace(&path, content, 0o644)
                .with_context(|| format!("Failed to write {guest}"))?;
        }
        self.report.changed(guest);
        Ok(())
    }

    /// Points the symlink `guest` at `target` unless it already does.
    fn symlink(&mut self, guest: &str, target: &str) -> Result<()> {
        let path = self.path(guest);
        if fs::read_link(&path).is_ok_and(|t| t == Path::new(target)) {
            return Ok(());
        }
        if self.dry_run {
            let old = current_text(&path);
            self.report.changes.push(Change::file(
                guest,
                old.as_deref(),
                &format!("-> {target}")
            ));
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(&path)
                    .with_context(|| format!("Failed to replace {guest}"))?;
            }
            make_symlink(target, &path)
                .with_context(|| format!("Failed to link {guest}"))?;
            zoi_core::selinux::label(&path);
        }
        self.report.changed(guest);
        Ok(())
    }

    /// Replaces Zoi's block in `guest` (keeping the rest of the file), or
    /// appends it.
    fn managed_block(&mut self, guest: &str, lines: &[String]) -> Result<()> {
        let existing = read_or_empty(&self.path(guest))?;
        let content = with_managed_block(&existing, lines);
        self.write(guest, &content)
    }

    /// Records a setting that could not be applied.
    fn warn(&mut self, message: String) {
        self.report.warnings.push(message);
    }
}

/// What a dry run shows of what is at `path`: a file's text or a link's
/// target (`-> ...`), or `None` when nothing is there.
fn current_text(path: &Path) -> Option<String> {
    fs::symlink_metadata(path).ok()?;
    Some(fs::read_link(path).map_or_else(
        |_| fs::read_to_string(path).unwrap_or_default(),
        |target| format!("-> {}", target.display())
    ))
}

/// The text of the file at `path`, empty when there is none. A file that is
/// there and cannot be read is an error: taken as empty, writing it back
/// would lose everything in it.
fn read_or_empty(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => {
            Err(e).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

/// Creates the symlink `path` -> `target`.
#[cfg(unix)]
fn make_symlink(target: &str, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// System settings are only applied to Unix systems (`ZoiOS`).
#[cfg(not(unix))]
fn make_symlink(_target: &str, _path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks are only supported on Unix systems"
    ))
}

/// `existing` with Zoi's block replaced by (or extended with) `lines`. When
/// the block's last line is missing, only its first line goes: where it
/// ended is not known, and what follows may be anybody's.
#[must_use]
pub fn with_managed_block(existing: &str, lines: &[String]) -> String {
    let mut out = String::new();
    let mut skipping = false;
    let mut had_block = false;
    let mut rest = existing.lines();
    while let Some(line) = rest.next() {
        if line == BLOCK_BEGIN {
            skipping = rest
                .clone()
                .take_while(|l| *l != BLOCK_BEGIN)
                .any(|l| l == BLOCK_END);
            had_block = true;
        } else if line == BLOCK_END && skipping {
            skipping = false;
        } else if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    if lines.is_empty() {
        // The blank line written before the block goes with it.
        if had_block && out.ends_with("\n\n") {
            out.pop();
        }
    } else {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(BLOCK_BEGIN);
        out.push('\n');
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(BLOCK_END);
        out.push('\n');
    }
    out
}

/// Resolves `.` and `..` in an absolute guest path without touching the
/// filesystem (so it works for paths inside another root).
#[must_use]
pub fn normalize_guest_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// Where the `/etc/fstab` that [`apply_fstab`] replaces is kept.
const FSTAB_BACKUP: &str = "/etc/fstab.zoi-bak";

/// Writes `/etc/fstab`, keeping the one before it in [`FSTAB_BACKUP`]. On
/// the running system `findmnt` checks it first: a mistake in it can stop
/// the next start. With `anyway` it is written even so.
fn apply_fstab(w: &mut Writer, fstab: &str, anyway: bool) -> Result<()> {
    let old = read_or_empty(&w.path("/etc/fstab"))?;
    if old == fstab {
        return Ok(());
    }
    if w.root == Path::new("/") && !anyway {
        let problems = verify_fstab(fstab)?;
        if !problems.is_empty() {
            bail!(
                "filesystems({{...}}) in system.lua would make a wrong \
                 /etc/fstab, so it was left as it is: {}",
                problems.join("; ")
            );
        }
    }
    let has_entries = old
        .lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with('#'));
    if has_entries && !w.dry_run {
        zoi_core::atomic::replace(&w.path(FSTAB_BACKUP), &old, 0o644)
            .with_context(|| format!("Failed to write {FSTAB_BACKUP}"))?;
    }
    w.write("/etc/fstab", fstab)
}

/// What `findmnt --verify` finds wrong with the text of an `/etc/fstab`:
/// nothing when the system does not have it.
///
/// # Errors
///
/// Returns an error if the text cannot be given to it.
pub(crate) fn verify_fstab(fstab: &str) -> Result<Vec<String>> {
    use std::io::Write as _;

    let mut file = tempfile::NamedTempFile::new()
        .context("Failed to make a file to check /etc/fstab with")?;
    file.write_all(fstab.as_bytes())?;
    file.flush()?;
    let Ok(output) = Command::new("findmnt")
        .args(["--verify", "--tab-file"])
        .arg(file.path())
        .env("LC_ALL", "C")
        .output()
    else {
        return Ok(Vec::new());
    };
    Ok(fstab_problems(
        fstab,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr)
    ))
}

/// Whether `warning` of `findmnt --verify` says that a filesystem has another
/// type than its entry, so that it cannot be mounted. Only of types with one
/// driver each: ext4's also mounts ext3, and NTFS has several.
fn is_wrong_type(warning: &str) -> bool {
    const KNOWN: &[&str] = &["btrfs", "ext4", "f2fs", "swap", "vfat", "xfs"];
    warning
        .split_once(" does not match with on-disk ")
        .is_some_and(|(entry, disk)| {
            KNOWN.contains(&entry.trim()) && KNOWN.contains(&disk.trim())
        })
}

/// The errors in what `findmnt --verify` printed about `fstab`, each with
/// its mount point. Not all of them stop a start: systemd makes a missing
/// mount point, and a device with `nofail` need not be there.
fn fstab_problems(fstab: &str, stdout: &str, stderr: &str) -> Vec<String> {
    let may_be_missing = |target: &str| {
        fstab.lines().any(|line| {
            let mut fields = line.split_whitespace().skip(1);
            fields
                .next()
                .map(|field| field.replace("\\040", " "))
                .as_deref()
                == Some(target)
                && fields
                    .nth(1)
                    .is_some_and(|o| o.split(',').any(|o| o == "nofail"))
        })
    };
    let mut problems: Vec<String> = stderr
        .lines()
        .filter(|line| line.contains("parse error at line"))
        .map(|line| line.trim().to_string())
        .collect();
    let mut target = "";
    for line in stdout.lines() {
        let line_start = line.trim_start();
        if let Some(warning) = line_start.strip_prefix("[W] ")
            && is_wrong_type(warning)
            && !may_be_missing(target)
        {
            problems.push(format!("{target}: {warning}"));
        }
        let Some(error) = line_start.strip_prefix("[E] ") else {
            // Each entry's messages are indented under its mount point.
            if !line.starts_with(char::is_whitespace) {
                target = line;
            }
            continue;
        };
        let harmless = error.contains("boot required target")
            || (error.contains("boot required source")
                && may_be_missing(target));
        if !harmless {
            problems.push(format!("{target}: {error}"));
        }
    }
    problems
}

/// Fails unless every character of `value` is allowed by `ok`.
fn check_chars(
    what: &str,
    value: &str,
    ok: impl Fn(char) -> bool
) -> Result<()> {
    if value.is_empty() || !value.chars().all(ok) {
        bail!("Invalid {what} '{value}' in system.lua");
    }
    Ok(())
}

/// Writes `/etc/hostname` and the `127.0.1.1` line in `/etc/hosts`.
fn apply_hostname(w: &mut Writer, hostname: &str) -> Result<()> {
    // RFC 1123 host name: dot-separated labels of letters, digits and '-'.
    let valid = hostname.len() <= 64
        && hostname.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if !valid {
        bail!("Invalid hostname '{hostname}' in system.lua");
    }
    w.write("/etc/hostname", &format!("{hostname}\n"))?;
    let short = hostname.split('.').next().unwrap_or(hostname);
    let entry = if short == hostname {
        format!("127.0.1.1        {hostname}")
    } else {
        format!("127.0.1.1        {hostname} {short}")
    };
    w.managed_block("/etc/hosts", &[entry])
}

/// Points `/etc/localtime` at the time zone's file in
/// `/usr/share/zoneinfo`.
fn apply_timezone(w: &mut Writer, timezone: &str) -> Result<()> {
    check_chars("time zone", timezone, |c| {
        c.is_ascii_alphanumeric() || "/_+-".contains(c)
    })?;
    if timezone.starts_with('/') || timezone.split('/').any(str::is_empty) {
        bail!("Invalid time zone '{timezone}' in system.lua");
    }
    let zoneinfo = w.path("/usr/share/zoneinfo");
    if !zoneinfo.is_dir() {
        w.warn(format!(
            "time zone '{timezone}' not set: no time zone database in \
             /usr/share/zoneinfo (install @core/tzdata)"
        ));
        return Ok(());
    }
    if !zoneinfo.join(timezone).is_file() {
        bail!(
            "Unknown time zone '{timezone}' in system.lua (see \
             /usr/share/zoneinfo, e.g. \"Europe/Berlin\" or \"UTC\")"
        );
    }
    w.symlink(
        "/etc/localtime",
        &format!("../usr/share/zoneinfo/{timezone}")
    )
}

/// `true` for a locale name such as `en_US.UTF-8` or `sr_RS@latin`.
fn is_locale_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_.@-".contains(c)
}

/// Selects the locales in `/etc/locale.gen`, compiles them, and writes
/// `/etc/locale.conf`.
fn apply_locale(w: &mut Writer, config: &SystemConfig) -> Result<()> {
    let system = &config.system;
    let settings = system.locale_settings.clone().unwrap_or_default();
    if system.locale.is_none()
        && settings.is_empty()
        && system.locales.is_none()
    {
        return Ok(());
    }

    for (key, value) in &settings {
        if !LOCALE_VARS.contains(&key.as_str()) {
            bail!(
                "Unknown locale setting '{key}' in system.lua (expected one \
                 of {})",
                LOCALE_VARS.join(", ")
            );
        }
        let ok = |c: char| is_locale_char(c) || (key == "LANGUAGE" && c == ':');
        check_chars(&format!("{key} value"), value, ok)?;
    }

    // Locales to generate: as given, or every locale the settings use.
    let wanted: Vec<String> = match &system.locales {
        Some(list) => list.clone(),
        None => system
            .locale
            .iter()
            .chain(
                settings
                    .iter()
                    .filter(|(key, _)| key.as_str() != "LANGUAGE")
                    .map(|(_, value)| value)
            )
            .cloned()
            .collect()
    };
    let mut entries = Vec::new();
    for name in &wanted {
        check_chars("locale", name, is_locale_char)?;
        let entry = locale_gen_entry(w, name)?;
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }

    if !entries.is_empty() {
        let before = w.report.changed.len();
        w.managed_block("/etc/locale.gen", &entries)?;
        let gen_changed = w.report.changed.len() > before;
        let archive = w.path("/usr/lib/locale/locale-archive");
        if gen_changed || !archive.exists() {
            run_locale_gen(w);
        }
    }

    let mut conf = String::new();
    if let Some(lang) = &system.locale {
        check_chars("locale", lang, is_locale_char)?;
        let _ = writeln!(conf, "LANG={lang}");
    }
    for (key, value) in &settings {
        let _ = writeln!(conf, "{key}={value}");
    }
    if !conf.is_empty() {
        w.write("/etc/locale.conf", &conf)?;
    }
    Ok(())
}

/// The `/etc/locale.gen` line for `name` ("en_US.UTF-8 UTF-8"), checked
/// against glibc's list of supported locales when the system has it.
fn locale_gen_entry(w: &Writer, name: &str) -> Result<String> {
    let supported = w.path("/usr/share/i18n/SUPPORTED");
    if let Ok(list) = fs::read_to_string(&supported) {
        return list
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .ok_or_else(|| {
                anyhow!(
                    "Unknown locale '{name}' in system.lua (see \
                     /usr/share/i18n/SUPPORTED, e.g. \"en_US.UTF-8\")"
                )
            });
    }
    // No list to check against: derive the charset from the name, as glibc
    // names its locales ("de_DE.UTF-8" -> UTF-8).
    let charset = name.split_once('.').map_or("ISO-8859-1", |(_, rest)| {
        rest.split('@').next().unwrap_or(rest)
    });
    Ok(format!("{name} {charset}"))
}

/// Compiles the configured locales by running `locale-gen` in the root.
fn run_locale_gen(w: &mut Writer) {
    if !w.path("/usr/bin/locale-gen").exists() {
        w.warn(
            "locales not generated: /usr/bin/locale-gen is missing (install \
             @core/glibc)"
                .to_string()
        );
        return;
    }
    if w.dry_run {
        w.report.changes.push(Change::update(
            "/usr/lib/locale/locale-archive: locale-gen compiles the locales"
        ));
        return;
    }
    let mut cmd = Command::new("/usr/bin/locale-gen");
    match crate::kernel::run_in_root(w.root, &mut cmd) {
        Ok(true) => w.report.changed("/usr/lib/locale/locale-archive"),
        Ok(false) => w.warn("locale-gen failed".to_string()),
        Err(e) => w.warn(format!("locale-gen could not run: {e}"))
    }
}

/// Writes the console keymap and font to `/etc/vconsole.conf`.
fn apply_console(
    w: &mut Writer,
    keymap: Option<&str>,
    font: Option<&str>
) -> Result<()> {
    if keymap.is_none() && font.is_none() {
        return Ok(());
    }
    let kbd = w.path("/usr/share/kbd");
    let mut conf = String::new();
    if let Some(keymap) = keymap {
        check_chars("keymap", keymap, |c| {
            c.is_ascii_alphanumeric() || "_.-".contains(c)
        })?;
        if !kbd.join("keymaps").is_dir() {
            w.warn(format!(
                "console keymap '{keymap}' not checked: no keymaps in \
                 /usr/share/kbd (install @core/kbd)"
            ));
        } else if !has_file_named(&kbd.join("keymaps"), keymap, ".map") {
            bail!(
                "Unknown console keymap '{keymap}' in system.lua (see \
                 `localectl list-keymaps`)"
            );
        }
        let _ = writeln!(conf, "KEYMAP={keymap}");
    }
    if let Some(font) = font {
        check_chars("console font", font, |c| {
            c.is_ascii_alphanumeric() || "_.-".contains(c)
        })?;
        let fonts = kbd.join("consolefonts");
        if !fonts.is_dir() {
            w.warn(format!(
                "console font '{font}' not checked: no fonts in \
                 /usr/share/kbd/consolefonts (install @core/kbd)"
            ));
        } else if !has_file_named(&fonts, font, ".") {
            bail!(
                "Unknown console font '{font}' in system.lua (see \
                 /usr/share/kbd/consolefonts)"
            );
        }
        let _ = writeln!(conf, "FONT={font}");
    }
    w.write("/etc/vconsole.conf", &conf)
}

/// Whether `dir` (searched recursively) has a file `<name><ext>...`, e.g.
/// `us.map.gz` for keymap `us`.
fn has_file_named(dir: &Path, name: &str, ext: &str) -> bool {
    let prefix = format!("{name}{ext}");
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            has_file_named(&path, name, ext)
        } else {
            entry.file_name().to_string_lossy().starts_with(&prefix)
        }
    })
}

/// Writes the graphical keyboard layout for X11 and Wayland compositors
/// that read it.
fn apply_keyboard(w: &mut Writer, keyboard: &KeyboardConfig) -> Result<()> {
    let options = [
        ("XkbLayout", &keyboard.layout),
        ("XkbVariant", &keyboard.variant),
        ("XkbModel", &keyboard.model),
        ("XkbOptions", &keyboard.options)
    ];
    let mut body = String::new();
    for (option, value) in options {
        if let Some(value) = value.as_deref().filter(|v| !v.is_empty()) {
            check_chars(&format!("keyboard {option}"), value, |c| {
                c.is_ascii_alphanumeric() || ",:_+-()".contains(c)
            })?;
            let _ = writeln!(body, "        Option \"{option}\" \"{value}\"");
        }
    }
    if body.is_empty() {
        return Ok(());
    }
    let conf = format!(
        "{HEADER}\nSection \"InputClass\"\n        Identifier \
         \"system-keyboard\"\n        MatchIsKeyboard \
         \"on\"\n{body}EndSection\n"
    );
    w.write(KEYBOARD_FILE, &conf)
}

/// DHCP on every wired interface, and name resolution through
/// systemd-resolved's stub resolver.
fn apply_networkd(w: &mut Writer) -> Result<()> {
    let network = [
        HEADER,
        "[Match]",
        "Type=ether",
        "",
        "[Network]",
        "DHCP=yes",
        "",
        "[DHCPv4]",
        "RouteMetric=100",
        "",
        "[IPv6AcceptRA]",
        "RouteMetric=100",
        ""
    ]
    .join("\n");
    w.write(NETWORKD_FILE, &network)?;
    w.symlink("/etc/resolv.conf", RESOLVED_STUB)
}

/// Makes systemd-resolved ask the servers `setting` chooses, whatever sets
/// up the network, and enables it. The network's own servers need no
/// file: an earlier choice's is removed as any setting no longer there.
fn apply_dns(
    w: &mut Writer,
    setting: &DnsSetting,
    services: &mut BTreeMap<String, bool>
) -> Result<()> {
    let dns =
        Dns::try_from(setting.clone()).context("Invalid dns in system.lua")?;
    let Some(settings) = dns.resolved_conf() else {
        return Ok(());
    };
    w.write(DNS_FILE, &format!("{HEADER}\n{settings}"))?;
    w.symlink("/etc/resolv.conf", RESOLVED_STUB)?;
    services.insert(RESOLVED_SERVICE.to_string(), true);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Installs a unit file and, when `list` is set, its `ntp-units.d`
    /// entry under `root`.
    fn install(root: &Path, unit: &str, list: Option<&str>) {
        let units = root.join("usr/lib/systemd/system");
        fs::create_dir_all(&units).expect("unit dir");
        fs::write(units.join(unit), "").expect("unit");
        if let Some(list) = list {
            let dir = root.join("usr/lib/systemd/ntp-units.d");
            fs::create_dir_all(&dir).expect("list dir");
            fs::write(dir.join(list), format!("{unit}\n")).expect("list");
        }
    }

    #[test]
    fn ntp_prefers_the_first_listed_installed_service() {
        let root = tempfile::tempdir().expect("root");
        install(root.path(), NTP_SERVICE, Some("80-systemd-timesync.list"));
        install(root.path(), "chronyd.service", Some("50-chrony.list"));
        let mut on = BTreeMap::new();
        ntp_services(root.path(), true, &mut on);
        assert_eq!(on.get("chronyd.service"), Some(&true));
        assert_eq!(on.get(NTP_SERVICE), Some(&false));

        let mut off = BTreeMap::new();
        ntp_services(root.path(), false, &mut off);
        assert_eq!(off.get("chronyd.service"), Some(&false));
        assert_eq!(off.get(NTP_SERVICE), Some(&false));
    }

    #[test]
    fn ntp_falls_back_to_timesyncd() {
        let root = tempfile::tempdir().expect("root");
        let mut services = BTreeMap::new();
        ntp_services(root.path(), true, &mut services);
        assert_eq!(services.len(), 1);
        assert_eq!(services.get(NTP_SERVICE), Some(&true));

        // A listed service that is not installed is not used.
        let dir = root.path().join("usr/lib/systemd/ntp-units.d");
        fs::create_dir_all(&dir).expect("list dir");
        fs::write(dir.join("50-chrony.list"), "chronyd.service\n")
            .expect("list");
        let mut services = BTreeMap::new();
        ntp_services(root.path(), true, &mut services);
        assert_eq!(services.get(NTP_SERVICE), Some(&true));
        assert!(!services.contains_key("chronyd.service"));
    }

    #[test]
    fn a_system_without_access_control_is_warned_about() {
        let root = tempfile::tempdir().expect("root");
        let mut config = SystemConfig::default();
        let warnings = |config: &SystemConfig| {
            apply_settings(root.path(), config, true).warnings
        };
        let warned = |config: &SystemConfig| {
            let warnings = warnings(config);
            warnings.iter().any(|w| {
                w.contains("selinux-policy")
                    && w.contains("apparmor package")
                    && w.contains("access_control = \"none\"")
            })
        };
        assert!(warned(&config));

        // A policy that is turned off protects nothing either.
        let labels = root.path().join("etc/selinux/targeted/contexts/files");
        fs::create_dir_all(&labels).expect("mkdir");
        fs::write(labels.join("file_contexts"), "").expect("labels");
        let selinux = |state: &str| {
            fs::write(
                root.path().join("etc/selinux/config"),
                format!("SELINUX={state}\nSELINUXTYPE=targeted\n")
            )
            .expect("config");
        };
        selinux("disabled");
        assert!(warned(&config));
        selinux("enforcing");
        assert_eq!(warnings(&config), [] as [String; 0]);
        selinux("disabled");
        install(root.path(), crate::security::APPARMOR_SERVICE, None);
        assert_eq!(warnings(&config), [] as [String; 0]);

        // Asked for, it is no loss.
        let root = tempfile::tempdir().expect("root");
        config.security = Some(crate::config::SecurityConfig {
            access_control: Some(AccessControl::Off),
            ..Default::default()
        });
        let report = apply_settings(root.path(), &config, true);
        assert_eq!(report.warnings, [] as [String; 0]);
    }

    #[test]
    fn a_block_without_an_end_loses_nothing_below_it() {
        let text = format!("a\n{BLOCK_BEGIN}\nold\nb\n");
        assert_eq!(with_managed_block(&text, &[]), "a\nold\nb\n");
        let twice =
            format!("{BLOCK_BEGIN}\nx\n{BLOCK_BEGIN}\ny\n{BLOCK_END}\n");
        assert_eq!(with_managed_block(&twice, &[]), "x\n");
    }

    #[test]
    fn only_errors_that_matter_keep_an_fstab_back() {
        let fstab = "# comment\nUUID=1 / btrfs defaults 0 1\nUUID=2 /usb ext4 \
                     noatime,nofail 0 2\nUUID=3 /data ext4 defaults 0 2\n";
        let output = "/usb\n   [E] unreachable on boot required target: No \
                      such file\n   [E] unreachable on boot required source: \
                      UUID=2\n/data\n   [W] non-canonical target path (real: \
                      /x)\n   [E] unreachable on boot required source: \
                      UUID=3\n";
        assert_eq!(
            fstab_problems(fstab, output, "\n0 parse errors, 3 errors\n"),
            ["/data: unreachable on boot required source: UUID=3"]
        );
        let output = "/\n   [W] ext4 does not match with on-disk \
                      btrfs\n/usb\n   [W] xfs does not match with on-disk \
                      ext4\n/data\n   [W] ext4 does not match with on-disk \
                      ext3\n";
        assert_eq!(
            fstab_problems(fstab, output, ""),
            ["/: ext4 does not match with on-disk btrfs"]
        );
        let broken = "findmnt: /tmp/x: parse error at line 3 -- ignored\n";
        assert_eq!(fstab_problems(fstab, "", broken).len(), 1);
    }
}
