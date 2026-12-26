//! systemd: `systemctl` and `journalctl`.
//!
//! Their output is only read where it is made for programs:
//! `systemctl show` and `journalctl --output=json`. Without a running
//! systemd the unit files and the links that enable them are read instead.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use super::status::{AtBoot, LogLine, LogQuery, State, UnitStatus};
use super::{Action, Target, Unit, output, remove_unit_links, run};
use crate::types::Service;
use crate::{atomic, sysroot, utils};

/// The endings of unit names; a name without one is a service.
const UNIT_TYPES: &[&str] = &[
    "service",
    "socket",
    "timer",
    "path",
    "target",
    "mount",
    "automount",
    "swap",
    "slice",
    "scope",
    "device"
];

/// The types of the units people start and enable, which are looked for and
/// listed.
const LISTED_TYPES: &[&str] = &["service", "socket", "timer", "path"];

/// The types a name without an ending can mean, the first that exists.
const GUESSED_TYPES: &[&str] = &["service", "socket", "timer"];

/// What is asked of `systemctl show`.
const PROPERTIES: &str =
    "Id,Description,LoadState,ActiveState,SubState,UnitFileState,\
     ActiveEnterTimestamp,InactiveEnterTimestamp,MainPID,MemoryCurrent,\
     ExecMainStatus,FragmentPath,DropInPaths,Requires,Wants,TriggeredBy,\
     Triggers,CanReload,NeedDaemonReload,RefuseManualStop";

/// How many log lines are shown when nobody says.
const DEFAULT_LINES: u32 = 100;

/// Splits a unit name into its stem and its type, if it has one.
fn split_type(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        Some((stem, kind)) if UNIT_TYPES.contains(&kind) => (stem, Some(kind)),
        _ => (name, None)
    }
}

/// A unit name with its type: `.service` when it has none.
pub(super) fn unit_name(name: &str) -> String {
    match split_type(name) {
        (_, Some(_)) => name.to_string(),
        (_, None) => format!("{name}.service")
    }
}

/// Whether a unit name is that of a template (`getty@.service`), which only
/// runs as an instance (`getty@tty1.service`).
pub(super) fn is_template(name: &str) -> bool {
    split_type(name).0.ends_with('@')
}

/// Whether units of this name are looked for and listed.
fn is_listed(name: &str) -> bool {
    split_type(name)
        .1
        .is_some_and(|kind| LISTED_TYPES.contains(&kind))
}

/// The name of the unit a package file defines for the system's manager or
/// (`user`) the users' ones, if it does.
pub(super) fn unit_of_file(file: &str, user: bool) -> Option<&str> {
    let dir = if user {
        "/systemd/user/"
    } else {
        "/systemd/system/"
    };
    // Files in the store are not where systemd looks.
    if file.starts_with("${pkgstore}") {
        return None;
    }
    let (_, name) = file.rsplit_once(dir)?;
    (!name.contains('/') && is_listed(name)).then_some(name)
}

/// The home directory, for the units of its owner.
fn home() -> Result<PathBuf> {
    utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find the home directory"))
}

/// Where the target system has `path`. In another root, links are read as the
/// system there reads them, not as the running one does.
pub(super) fn in_target(path: PathBuf) -> PathBuf {
    let path = sysroot::apply_sysroot(path);
    if sysroot::get_sysroot().is_some() {
        atomic::follow(&path)
    } else {
        path
    }
}

/// Reads a unit file of the target system. An alias stands for its unit.
pub(super) fn read_unit(path: &Path) -> std::io::Result<String> {
    fs::read_to_string(atomic::follow(path))
}

/// The directories the administrator (or the user) sets units up in, the
/// strongest first.
fn config_dirs(user: bool) -> Result<Vec<PathBuf>> {
    let dirs = if user {
        vec![
            home()?.join(".config/systemd/user"),
            PathBuf::from("/etc/systemd/user"),
        ]
    } else {
        vec![PathBuf::from("/etc/systemd/system")]
    };
    Ok(dirs.into_iter().map(in_target).collect())
}

/// Every directory systemd loads units from, the strongest first.
fn unit_dirs(user: bool) -> Result<Vec<PathBuf>> {
    let mut dirs = config_dirs(user)?;
    if user {
        dirs.push(in_target(home()?.join(".local/share/systemd/user")));
    }
    let kind = if user { "user" } else { "system" };
    for parent in [
        "/run/systemd",
        "/usr/local/lib/systemd",
        "/usr/lib/systemd",
        "/lib/systemd"
    ] {
        let dir = in_target(Path::new(parent).join(kind));
        // /lib is often a link to /usr/lib.
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    Ok(dirs)
}

/// The file a unit comes from: its own, or that of its template.
fn unit_file(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let (stem, kind) = split_type(name);
    let mut files = vec![name.to_string()];
    if let (Some((template, _)), Some(kind)) = (stem.split_once('@'), kind) {
        files.push(format!("{template}@.{kind}"));
    }
    files.iter().find_map(|file| {
        dirs.iter()
            .map(|dir| dir.join(file))
            .find(|path| fs::symlink_metadata(path).is_ok())
    })
}

/// Whether a unit file is a link to one of another name: an alias, or
/// `/dev/null`, which blocks the unit.
pub(super) fn is_alias(path: &Path) -> bool {
    fs::read_link(path)
        .is_ok_and(|target| target.file_name() != path.file_name())
}

/// The names of the units that have a file, templates included.
pub(super) fn names(user: bool) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for dir in unit_dirs(user)? {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_listed(&name) && !is_alias(&entry.path()) {
                names.insert(name);
            }
        }
    }
    Ok(names)
}

/// The values of `key` in a section of a unit file.
fn values(text: &str, section: &str, key: &str) -> Vec<String> {
    let text = text.replace("\\\n", " ");
    let mut inside = false;
    let mut found = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) =
            line.strip_prefix('[').and_then(|l| l.strip_suffix(']'))
        {
            inside = name == section;
        } else if inside
            && !line.starts_with(['#', ';'])
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            found.push(value.trim().to_string());
        }
    }
    found
}

/// Whether a unit file says what enabling the unit means.
pub(super) fn is_enableable(text: &str) -> bool {
    ["WantedBy", "RequiredBy", "UpheldBy", "Also", "Alias"]
        .iter()
        .flat_map(|key| values(text, "Install", key))
        .any(|value| !value.is_empty())
}

/// Whether a link the administrator made enables the unit `name`: one of
/// its name for a target, or an alias.
fn is_linked(dirs: &[PathBuf], name: &str) -> bool {
    dirs.iter().any(|dir| {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                let path = entry.path();
                let pulls = path.extension().is_some_and(|ext| {
                    ext == "wants" || ext == "requires" || ext == "upholds"
                });
                (pulls && fs::symlink_metadata(path.join(name)).is_ok())
                    || (entry.file_name() != *name
                        && fs::read_link(&path).is_ok_and(|target| {
                            target.file_name().is_some_and(|file| file == name)
                        }))
            })
    })
}

/// The names a unit gets when it is enabled, besides its own, by its file.
pub(super) fn aliases(file: &Path) -> Vec<String> {
    let text = read_unit(file).unwrap_or_default();
    values(&text, "Install", "Alias")
        .iter()
        .flat_map(|value| value.split_whitespace())
        .map(ToString::to_string)
        .collect()
}

/// The status of units as their files tell it, in their order.
pub(super) fn statuses_from_files(
    units: &[String],
    user: bool
) -> Result<Vec<UnitStatus>> {
    units
        .iter()
        .map(|unit| status_from_files(unit, user))
        .collect()
}

/// The status of a unit as its files tell it, without a running systemd.
fn status_from_files(name: &str, user: bool) -> Result<UnitStatus> {
    let dirs = unit_dirs(user)?;
    let config = config_dirs(user)?;
    let mut status = UnitStatus::unknown(name);
    let Some(file) = unit_file(&dirs, name) else {
        return Ok(status);
    };
    status.loaded = true;
    let text = read_unit(&file).unwrap_or_default();
    status.enabled = if fs::read_link(&file)
        .is_ok_and(|target| target == Path::new("/dev/null"))
    {
        AtBoot::Blocked
    } else if is_linked(&config, name) {
        AtBoot::Enabled
    } else if is_enableable(&text) {
        AtBoot::Disabled
    } else {
        AtBoot::OnDemand
    };
    status.description = values(&text, "Unit", "Description")
        .pop()
        .unwrap_or_default();
    let list = |key: &str| -> Vec<String> {
        values(&text, "Unit", key)
            .iter()
            .flat_map(|value| value.split_whitespace())
            .map(ToString::to_string)
            .collect()
    };
    status.needs = list("Requires");
    status.wants = list("Wants");
    for dir in &dirs {
        for entry in fs::read_dir(dir.join(format!("{name}.d")))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "conf") {
                status.overrides.push(path);
            }
        }
    }
    status.file = Some(file);
    Ok(status)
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

/// Runs a `systemctl` command on units, all in one call: systemd then
/// brings what depends on each other in order.
fn command(target: &Target, args: &[&str], units: &[Unit]) -> Result<()> {
    if units.is_empty() {
        return Ok(());
    }
    let mut cmd = systemctl(target);
    cmd.args(args).args(units.iter().map(|unit| &unit.name));
    let verb = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .copied()
        .unwrap_or_default();
    run(&mut cmd, &format!("systemctl {verb}"))
}

/// A time as `systemctl show` prints it in UTC
/// (`Thu 2026-12-24 21:54:10 UTC`), in seconds since 1970.
fn parse_time(value: &str) -> Option<i64> {
    let mut words = value.split_whitespace().skip(1);
    let (date, time) = (words.next()?, words.next()?);
    format!("{date}T{time}Z")
        .parse::<jiff::Timestamp>()
        .ok()
        .map(jiff::Timestamp::as_second)
}

/// Reads the output of `systemctl show`: a block of `Key=value` lines for
/// each unit, with an empty line between them.
pub(super) fn parse_show(text: &str) -> Vec<UnitStatus> {
    text.split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| {
            let values: BTreeMap<&str, &str> = block
                .lines()
                .filter_map(|line| line.split_once('='))
                .collect();
            let get = |key: &str| values.get(key).copied().unwrap_or_default();
            let list = |key: &str| -> Vec<String> {
                get(key).split_whitespace().map(str::to_string).collect()
            };
            let loaded = !matches!(get("LoadState"), "" | "not-found");
            let state = match get("ActiveState") {
                "active" | "reloading" | "refreshing" => State::Running,
                "activating" => State::Starting,
                "deactivating" => State::Stopping,
                "failed" => State::Failed,
                _ if loaded => State::Stopped,
                _ => State::Unknown
            };
            let enabled = match get("UnitFileState") {
                "enabled" | "enabled-runtime" => AtBoot::Enabled,
                "disabled" | "linked" | "linked-runtime" | "indirect" => {
                    AtBoot::Disabled
                }
                "static" | "generated" | "transient" => AtBoot::OnDemand,
                "masked" | "masked-runtime" => AtBoot::Blocked,
                _ if get("LoadState") == "masked" => AtBoot::Blocked,
                _ => AtBoot::Unknown
            };
            let since = if state == State::Running {
                "ActiveEnterTimestamp"
            } else {
                "InactiveEnterTimestamp"
            };
            UnitStatus {
                unit: get("Id").to_string(),
                description: get("Description").to_string(),
                state,
                detail: get("SubState").to_string(),
                since: parse_time(get(since)),
                enabled,
                pid: get("MainPID").parse().ok().filter(|pid| *pid != 0),
                // "[not set]", or the largest number, when not measured.
                memory: get("MemoryCurrent")
                    .parse()
                    .ok()
                    .filter(|bytes| *bytes != u64::MAX),
                exit_code: get("ExecMainStatus")
                    .parse()
                    .ok()
                    .filter(|_| state == State::Failed),
                file: Some(get("FragmentPath"))
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from),
                overrides: list("DropInPaths")
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
                needs: list("Requires"),
                wants: list("Wants"),
                started_by: list("TriggeredBy"),
                starts: list("Triggers"),
                can_reload: get("CanReload") == "yes",
                outdated: get("NeedDaemonReload") == "yes",
                refuses_stop: get("RefuseManualStop") == "yes",
                // One that runs is known even after its file is gone.
                loaded: loaded || state != State::Unknown
            }
        })
        .collect()
}

/// Asks systemd for the status of units, given by name or as patterns.
fn show(target: &Target, units: &[String]) -> Result<Vec<UnitStatus>> {
    if units.is_empty() {
        return Ok(Vec::new());
    }
    if super::skip_commands() {
        return Ok(units.iter().map(|u| UnitStatus::unknown(u)).collect());
    }
    let mut cmd = systemctl(target);
    cmd.env("LC_ALL", "C")
        .env("TZ", "UTC")
        .arg("show")
        .arg(format!("--property={PROPERTIES}"))
        .arg("--")
        .args(units);
    let out = cmd.output().context("Failed to run systemctl")?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!(
            "systemctl show failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_show(&String::from_utf8_lossy(&out.stdout)))
}

/// The status of units, in their order.
pub(super) fn statuses(
    target: &Target,
    units: &[String]
) -> Result<Vec<UnitStatus>> {
    if target.live {
        show(target, units)
    } else {
        statuses_from_files(units, target.user)
    }
}

/// Every unit systemd knows: the loaded ones, and those that only have a
/// file.
pub(super) fn all(target: &Target) -> Result<Vec<UnitStatus>> {
    let mut found = Vec::new();
    if target.live {
        let patterns: Vec<String> =
            LISTED_TYPES.iter().map(|t| format!("*.{t}")).collect();
        found = show(target, &patterns)?;
        found.retain(|status| status.loaded);
    }
    let seen: BTreeSet<String> =
        found.iter().map(|status| status.unit.clone()).collect();
    let rest: Vec<String> = names(target.user)?
        .into_iter()
        .filter(|name| !is_template(name) && !seen.contains(name))
        .collect();
    found.extend(statuses(target, &rest)?);
    found.sort_by(|a, b| a.unit.cmp(&b.unit));
    found.dedup_by(|a, b| a.unit == b.unit);
    Ok(found)
}

/// The unit a name typed by the user means, if systemd knows one.
pub(super) fn find(target: &Target, name: &str) -> Result<Option<String>> {
    let units: Vec<String> = match split_type(name) {
        (_, Some(_)) => vec![name.to_string()],
        (_, None) => GUESSED_TYPES
            .iter()
            .map(|kind| format!("{name}.{kind}"))
            .collect()
    };
    let dirs = unit_dirs(target.user)?;
    if units.iter().any(|unit| is_template(unit)) {
        if units.iter().any(|unit| unit_file(&dirs, unit).is_some()) {
            let stem = split_type(name).0;
            bail!(
                "'{name}' is a template, which runs as an instance: add its \
                 name, as in '{stem}NAME'"
            );
        }
        return Ok(None);
    }
    let shown = if target.live {
        show(target, &units)?
    } else {
        Vec::new()
    };
    for (index, unit) in units.iter().enumerate() {
        // An alias (`dbus`) is answered with the name of its unit.
        if let Some(status) = shown.get(index).filter(|s| s.loaded) {
            return Ok(Some(status.unit.clone()));
        }
        // One systemd has not read yet, too.
        if unit_file(&dirs, unit).is_some() {
            return Ok(Some(unit.clone()));
        }
    }
    Ok(None)
}

/// Makes systemd read changed unit files.
pub(super) fn reload(target: &Target) -> Result<()> {
    if !target.live {
        return Ok(());
    }
    let mut cmd = systemctl(target);
    cmd.arg("daemon-reload");
    run(&mut cmd, "systemctl daemon-reload")
}

/// Makes systemd read its files again if one of `units` is new or changed.
pub(super) fn refresh(target: &Target, units: &[Unit]) -> Result<()> {
    if !target.live {
        return Ok(());
    }
    let names: Vec<String> = units.iter().map(|u| u.name.clone()).collect();
    if show(target, &names)?
        .iter()
        .any(|status| status.outdated || !status.loaded)
    {
        reload(target)?;
    }
    Ok(())
}

/// Whether a unit runs or is about to.
fn is_active(target: &Target, unit: &Unit) -> bool {
    let mut cmd = systemctl(target);
    cmd.arg("is-active").arg(&unit.name);
    output(&mut cmd).is_some_and(|(_, state)| {
        matches!(state.as_str(), "active" | "activating" | "reloading")
    })
}

/// Enables or disables units; with `now` they are started or stopped too, if
/// systemd runs the target system.
pub(super) fn set_enabled(
    target: &Target,
    units: &[Unit],
    enable: bool,
    now: bool
) -> Result<()> {
    let mut args = vec!["--quiet", if enable { "enable" } else { "disable" }];
    if now && target.live {
        args.push("--now");
    }
    command(target, &args, units)
}

/// Blocks a unit (`systemctl mask`), or undoes that.
pub(super) fn set_blocked(
    target: &Target,
    unit: &Unit,
    block: bool
) -> Result<()> {
    let verb = if block { "mask" } else { "unmask" };
    command(target, &["--quiet", verb], std::slice::from_ref(unit))
}

/// Restarts those units that are running (after an upgrade). One that only
/// the system itself may stop (`auditd`) keeps running as it is.
pub(super) fn try_restart(target: &Target, units: &[Unit]) -> Result<()> {
    let names: Vec<String> = units.iter().map(|u| u.name.clone()).collect();
    let statuses = show(target, &names).unwrap_or_default();
    let units: Vec<Unit> = units
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            statuses.get(*index).is_none_or(|s| !s.refuses_stop)
        })
        .map(|(_, unit)| unit.clone())
        .collect();
    command(target, &["try-restart"], &units)
}

/// The services the sockets, timers and paths among `units` start.
pub(super) fn started_by(target: &Target, units: &[Unit]) -> Result<Vec<Unit>> {
    let names: Vec<String> = units.iter().map(|u| u.name.clone()).collect();
    let mut started: Vec<Unit> = Vec::new();
    for status in statuses(target, &names)? {
        for name in status.starts {
            let unit = Unit {
                name,
                generated: false
            };
            if !units.contains(&unit) && !started.contains(&unit) {
                started.push(unit);
            }
        }
    }
    Ok(started)
}

/// Units nothing on the system works without.
const VITAL_UNITS: &[&str] =
    &["dbus.service", "dbus.socket", "dbus-broker.service"];

/// Carries out an action on units, in as few calls as it takes. Returns
/// what to say about those for which it is not simply that it was done.
pub(super) fn act(
    target: &Target,
    units: &[Unit],
    action: Action
) -> Result<Vec<String>> {
    let names: Vec<String> = units.iter().map(|u| u.name.clone()).collect();
    let statuses = statuses(target, &names)?;
    let all: Vec<(&Unit, UnitStatus)> = units
        .iter()
        .enumerate()
        .map(|(index, unit)| {
            let status = statuses.get(index).cloned();
            let unknown = || UnitStatus::unknown(&unit.name);
            (unit, status.unwrap_or_else(unknown))
        })
        .collect();
    let starts = matches!(
        action,
        Action::Start
            | Action::Restart
            | Action::Reload
            | Action::Enable
            | Action::EnableOnly
    );
    for (unit, status) in &all {
        let name = &unit.name;
        if starts && status.enabled == AtBoot::Blocked {
            bail!(
                "{name} is blocked: allow it with 'zoi service unblock {name}'"
            );
        }
        let ends =
            action == Action::Restart || (!starts && action != Action::Unblock);
        if ends && VITAL_UNITS.contains(&name.as_str()) {
            bail!(
                "{name} is the message bus: the desktop, logging in and \
                 systemd itself stop working without it, so Zoi leaves it \
                 alone. An update of it counts after the next start of the \
                 computer"
            );
        }
    }
    let those = |wanted: &dyn Fn(&UnitStatus) -> bool| -> Vec<Unit> {
        all.iter()
            .filter(|(_, status)| wanted(status))
            .map(|(unit, _)| (*unit).clone())
            .collect()
    };
    let done = |units: &[Unit], action: Action| -> Vec<String> {
        units
            .iter()
            .map(|unit| super::done(target, unit, action))
            .collect()
    };
    let mut said = Vec::new();
    match action {
        Action::Start => command(target, &["start"], units)?,
        Action::Stop | Action::Disable => {
            // A service a socket started would go on without it.
            let sockets: Vec<Unit> = units
                .iter()
                .filter(|unit| split_type(&unit.name).1 == Some("socket"))
                .cloned()
                .collect();
            let mut stopping = units.to_vec();
            if target.live {
                stopping.extend(started_by(target, &sockets)?);
            }
            if action == Action::Disable {
                set_enabled(target, units, false, false)?;
            }
            if target.live {
                command(target, &["stop"], &stopping)?;
            }
            for unit in stopping.iter().skip(units.len()) {
                said.push(super::done(target, unit, Action::Stop));
            }
        }
        Action::Restart => command(target, &["restart"], units)?,
        Action::Reload => {
            if let Some((unit, _)) =
                all.iter().find(|(_, s)| s.state != State::Running)
            {
                bail!(
                    "{} does not run, so there is nothing to reload",
                    unit.name
                );
            }
            let can = those(&|status| status.can_reload);
            let cannot = those(&|status| !status.can_reload);
            command(target, &["reload"], &can)?;
            command(target, &["restart"], &cannot)?;
            said.extend(done(&can, Action::Reload));
            said.extend(cannot.iter().map(|unit| {
                format!(
                    "Restarted {}: it cannot reload its configuration while \
                     it runs",
                    unit.name
                )
            }));
            return Ok(said);
        }
        Action::Enable | Action::EnableOnly => {
            let now = action == Action::Enable && target.live;
            let can = those(&|status| status.enabled != AtBoot::OnDemand);
            let cannot = those(&|status| status.enabled == AtBoot::OnDemand);
            set_enabled(target, &can, true, false)?;
            if now {
                command(target, &["start"], units)?;
            }
            said.extend(done(&can, action));
            said.extend(cannot.iter().map(|unit| {
                format!(
                    "{}{} cannot be enabled: other units start it when they \
                     need it",
                    if now { "Started it, but " } else { "" },
                    unit.name
                )
            }));
            return Ok(said);
        }
        Action::DisableOnly => set_enabled(target, units, false, false)?,
        Action::Block => {
            // A block is a link in the place of such a file.
            let dirs = config_dirs(target.user)?;
            let own = units
                .iter()
                .flat_map(|unit| dirs.iter().map(|dir| dir.join(&unit.name)))
                .find(|path| path.is_file() && !path.is_symlink());
            if let Some(file) = own {
                bail!(
                    "systemd cannot block a unit whose file is {}: disable it \
                     instead",
                    file.display()
                );
            }
            command(target, &["--quiet", "mask"], units)?;
            for unit in those(&|status| status.state == State::Running) {
                said.push(format!(
                    "{0} still runs: 'zoi service stop {0}' ends it",
                    unit.name
                ));
            }
        }
        Action::Unblock => command(target, &["--quiet", "unmask"], units)?
    }
    let mut lines = done(units, action);
    lines.extend(said);
    Ok(lines)
}

/// Disables a unit whose file may be gone, and (`stop`) stops it. Returns
/// whether it was enabled.
pub(super) fn drop_unit(
    target: &Target,
    unit: &Unit,
    stop: bool
) -> Result<bool> {
    if stop
        && target.live
        && !super::skip_commands()
        && is_active(target, unit)
        && let Err(e) = command(target, &["stop"], std::slice::from_ref(unit))
    {
        eprintln!("Warning: could not stop {}: {e}", unit.name);
    }
    // `systemctl disable` needs the unit's file.
    let dir = if target.user {
        home()?.join(".config/systemd/user")
    } else {
        PathBuf::from("/etc/systemd/system")
    };
    let dir = sysroot::apply_sysroot(dir);
    let mut enabled = remove_unit_links(&dir, &unit.name, |dir| {
        Path::new(dir).extension().is_some_and(|ext| {
            ext == "wants" || ext == "requires" || ext == "upholds"
        })
    })?;
    // Its aliases, which would hide a unit of that name.
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let link = entry.path();
        if entry.file_name() != *unit.name
            && fs::read_link(&link).is_ok_and(|target| {
                target.file_name().is_some_and(|file| file == &*unit.name)
            })
        {
            fs::remove_file(&link).with_context(|| {
                format!("Failed to remove {}", link.display())
            })?;
            enabled = true;
        }
    }
    Ok(enabled)
}

/// Whether starting a unit anew ends the user's session: it is what shows
/// the login screen or the desktop.
pub(super) fn ends_session(target: &Target, unit: &Unit) -> bool {
    let text = unit_dirs(target.user)
        .ok()
        .and_then(|dirs| unit_file(&dirs, &unit.name))
        .and_then(|file| fs::read_to_string(file).ok())
        .unwrap_or_default();
    is_session(&text)
}

/// Whether a unit file is that of a login screen or a desktop.
fn is_session(text: &str) -> bool {
    ["Alias", "WantedBy", "RequiredBy"]
        .iter()
        .flat_map(|key| values(text, "Install", key))
        .any(|value| {
            value.split_whitespace().any(|unit| {
                unit == "graphical.target"
                    || split_type(unit).0 == "display-manager"
            })
        })
}

/// The arguments of `journalctl` for a query.
pub(super) fn journal_args(
    user: bool,
    units: &[Unit],
    query: &LogQuery
) -> Vec<String> {
    let mut args = Vec::new();
    if user {
        args.push("--user".to_string());
    }
    args.push("--no-pager".to_string());
    args.extend(units.iter().map(|unit| format!("--unit={}", unit.name)));
    // A time or a boot already limits what is shown.
    let limited = query.boot || query.since.is_some();
    if let Some(lines) = query.lines {
        args.push(format!("--lines={lines}"));
    } else if !limited {
        args.push(format!("--lines={DEFAULT_LINES}"));
    } else if query.follow {
        args.push("--no-tail".to_string());
    }
    if query.boot {
        args.push("--boot".to_string());
    }
    if let Some(since) = &query.since {
        args.push(format!("--since={}", journal_time(since)));
    }
    if query.json {
        args.push("--output=json".to_string());
        args.push(
            "--output-fields=MESSAGE,PRIORITY,SYSLOG_IDENTIFIER,_PID,\
             _SYSTEMD_UNIT"
                .to_string()
        );
    }
    if query.follow {
        args.push("--follow".to_string());
    }
    args
}

/// A time as journalctl wants it: `10m` is ten minutes ago, the rest it
/// understands by itself.
fn journal_time(since: &str) -> String {
    let unit = since.trim_start_matches(|c: char| c.is_ascii_digit());
    let is_span = unit.len() < since.len()
        && !unit.is_empty()
        && unit.chars().all(|c| c.is_ascii_alphanumeric());
    if is_span {
        format!("-{since}")
    } else {
        since.to_string()
    }
}

/// Whether only root may read the system's journal, and this is not root.
fn journal_needs_root() -> bool {
    if utils::is_effective_root() {
        return false;
    }
    ["/var/log/journal", "/run/log/journal"].iter().any(
        |dir| match fs::read_dir(dir) {
            Ok(entries) => entries.flatten().any(|entry| {
                let journal = entry.path().join("system.journal");
                fs::File::open(journal).is_err_and(|e| {
                    e.kind() == std::io::ErrorKind::PermissionDenied
                })
            }),
            Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied
        }
    )
}

/// Prints the journal of units.
pub(super) fn logs(
    target: &Target,
    units: &[Unit],
    query: &LogQuery
) -> Result<()> {
    let escalator = (!target.user && journal_needs_root())
        .then(utils::get_privilege_escalator)
        .flatten();
    // The log of a socket or timer says little without its service's.
    let mut units = units.to_vec();
    units.extend(started_by(target, &units)?);
    for index in 0..units.len() {
        // A socket may start one instance for each connection.
        let instances = units
            .get(index)
            .and_then(|unit| unit.name.strip_suffix(".socket"))
            .map(|stem| format!("{stem}@*.service"));
        if let Some(name) = instances {
            units.push(Unit {
                name,
                generated: false
            });
        }
    }
    let mut cmd = match escalator {
        Some(escalator) => {
            let mut cmd = Command::new(escalator);
            cmd.arg("journalctl");
            cmd
        }
        None => Command::new("journalctl")
    };
    cmd.args(journal_args(target.user, &units, query));
    run(&mut cmd, "journalctl")
}

/// Reads the lines of `journalctl --output=json`.
pub(super) fn parse_journal(text: &str) -> Vec<LogLine> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|entry| {
            let message = match entry.get("MESSAGE") {
                Some(serde_json::Value::String(text)) => text.clone(),
                // One that is not text comes as a list of its bytes.
                Some(serde_json::Value::Array(bytes)) => {
                    let bytes: Vec<u8> = bytes
                        .iter()
                        .filter_map(serde_json::Value::as_u64)
                        .filter_map(|byte| u8::try_from(byte).ok())
                        .collect();
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => String::new()
            };
            LogLine {
                time: entry
                    .get("__REALTIME_TIMESTAMP")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|micros| micros.parse::<i64>().ok())
                    .map(|micros| micros / 1_000_000),
                message
            }
        })
        .collect()
}

/// The last lines a unit logged, or `None` if this user may not read them.
pub(super) fn last_lines(
    target: &Target,
    unit: &Unit,
    count: u32
) -> Option<Vec<LogLine>> {
    if !target.user && journal_needs_root() {
        return None;
    }
    let query = LogQuery {
        lines: Some(count),
        json: true,
        ..LogQuery::default()
    };
    let mut cmd = Command::new("journalctl");
    cmd.args(journal_args(
        target.user,
        std::slice::from_ref(unit),
        &query
    ));
    output(&mut cmd).map(|(_, text)| parse_journal(&text))
}

/// Escapes a value for a systemd unit setting: `%` starts a specifier.
fn systemd_escape(value: &str) -> String {
    value.replace('%', "%%")
}

/// The systemd unit for a generated service.
pub(super) fn systemd_unit(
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

/// Reading what systemd says and what its files hold.
#[cfg(test)]
mod tests {
    use super::*;

    /// `systemctl show` for a service that runs, one that failed, a unit
    /// that does not exist and a blocked one.
    const SHOW: &str = "\
Requires=sysinit.target system.slice
Wants=sshd-keygen.target
TriggeredBy=
Triggers=
Id=sshd.service
Description=OpenSSH server daemon
LoadState=loaded
ActiveState=active
SubState=running
FragmentPath=/usr/lib/systemd/system/sshd.service
DropInPaths=/etc/systemd/system/sshd.service.d/a.conf
UnitFileState=enabled
ActiveEnterTimestamp=Thu 2026-12-24 21:54:10 UTC
InactiveEnterTimestamp=
CanReload=yes
NeedDaemonReload=no
MainPID=1493
ExecMainStatus=0
MemoryCurrent=770048

Id=web.service
LoadState=loaded
ActiveState=failed
SubState=failed
UnitFileState=static
InactiveEnterTimestamp=Fri 2026-12-25 00:00:00 UTC
NeedDaemonReload=yes
MainPID=0
ExecMainStatus=203
MemoryCurrent=[not set]
RefuseManualStop=yes

Id=nosuch.service
LoadState=not-found
ActiveState=inactive
UnitFileState=

Id=cups.socket
LoadState=masked
ActiveState=inactive
UnitFileState=masked
";

    #[test]
    fn show_is_read() {
        let units = parse_show(SHOW);
        let [sshd, web, nosuch, cups] = units.as_slice() else {
            panic!("four units: {units:?}");
        };
        assert_eq!(sshd.unit, "sshd.service");
        assert_eq!(sshd.state, State::Running);
        assert_eq!(sshd.enabled, AtBoot::Enabled);
        assert_eq!(sshd.pid, Some(1493));
        assert_eq!(sshd.memory, Some(770_048));
        assert_eq!(sshd.since, Some(1_798_149_250));
        assert_eq!(sshd.exit_code, None);
        assert_eq!(sshd.needs, ["sysinit.target", "system.slice"]);
        assert_eq!(sshd.overrides.len(), 1);
        assert!(sshd.can_reload && !sshd.outdated && sshd.loaded);

        assert_eq!(web.state, State::Failed);
        assert_eq!(web.enabled, AtBoot::OnDemand);
        assert_eq!(web.exit_code, Some(203));
        assert_eq!((web.pid, web.memory), (None, None));
        assert!(web.outdated && !web.can_reload && web.refuses_stop);

        assert_eq!(nosuch.state, State::Unknown);
        assert!(!nosuch.loaded);
        assert_eq!(cups.state, State::Stopped);
        assert_eq!(cups.enabled, AtBoot::Blocked);
        assert!(cups.loaded);
    }

    #[test]
    fn the_journal_is_read() {
        let text = [
            r#"{"MESSAGE":"Removed.","__REALTIME_TIMESTAMP":"1798161108408420"}"#,
            r#"{"MESSAGE":[104,105,255]}"#,
            r#"{"MESSAGE":null}"#,
            "no json"
        ]
        .join("\n");
        let lines = parse_journal(&text);
        let [first, bytes, empty] = lines.as_slice() else {
            panic!("three lines: {lines:?}");
        };
        assert_eq!(first.time, Some(1_798_161_108));
        assert_eq!(first.message, "Removed.");
        assert_eq!(bytes.message, "hi\u{fffd}");
        assert_eq!(empty.message, "");
    }

    #[test]
    fn journalctl_gets_the_query() {
        let unit = Unit {
            name: "sshd.service".to_string(),
            generated: false
        };
        let units = [unit];
        assert_eq!(
            journal_args(false, &units, &LogQuery::default()),
            ["--no-pager", "--unit=sshd.service", "--lines=100"]
        );
        let query = LogQuery {
            lines: None,
            follow: true,
            since: Some("10m".to_string()),
            boot: true,
            json: false
        };
        assert_eq!(
            journal_args(true, &units, &query),
            [
                "--user",
                "--no-pager",
                "--unit=sshd.service",
                "--no-tail",
                "--boot",
                "--since=-10m",
                "--follow"
            ]
        );
        assert_eq!(journal_time("1h30m"), "-1h30m");
        assert_eq!(journal_time("today"), "today");
        assert_eq!(journal_time("2026-12-01"), "2026-12-01");
        assert_eq!(journal_time("--file=x"), "--file=x");
    }

    #[test]
    fn enableable_units_have_an_install_section() {
        assert!(is_enableable(
            "[Service]\nExecStart=/bin/a\n[Install]\nWantedBy=\\\n \
             multi-user.target\n"
        ));
        assert!(is_enableable("[Install]\n Also = a.socket\n"));
        for text in [
            "[Service]\nExecStart=/bin/a\n",
            "[Install]\n# WantedBy=multi-user.target\nWantedBy=\n",
            "[Unit]\nWantedBy=multi-user.target\n"
        ] {
            assert!(!is_enableable(text), "{text}");
        }
    }

    #[test]
    fn a_login_screen_is_told_from_a_server() {
        for text in [
            "[Install]\nAlias=display-manager.service\n",
            "[Install]\nWantedBy=multi-user.target graphical.target\n"
        ] {
            assert!(is_session(text), "{text}");
        }
        assert!(!is_session("[Install]\nWantedBy=multi-user.target\n"));
        assert!(!is_session("[Unit]\nBefore=graphical.target\n"));
    }

    #[test]
    fn names_have_types_and_templates() {
        assert_eq!(unit_name("sshd"), "sshd.service");
        assert_eq!(unit_name("fstrim.timer"), "fstrim.timer");
        assert_eq!(unit_name("org.example.App"), "org.example.App.service");
        assert!(is_template("getty@.service") && is_template("getty@"));
        assert!(!is_template("getty@tty1.service"));
        let of = |file| unit_of_file(file, false);
        assert_eq!(
            of("${usrroot}/usr/lib/systemd/system/a.socket"),
            Some("a.socket")
        );
        for other in [
            "${usrroot}/usr/lib/systemd/user/a.service",
            "${usrroot}/usr/lib/systemd/system/a.service.d/b.conf",
            "${usrroot}/usr/lib/systemd/system/x.target.wants/a.service",
            "${usrroot}/usr/lib/systemd/system/a.target",
            "${pkgstore}/usr/lib/systemd/system/a.service"
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }
}
