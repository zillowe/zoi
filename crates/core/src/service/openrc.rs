//! `OpenRC`: `rc-service`, `rc-update` and `rc-status`.
//!
//! It has no journal, so logs come from the files a service names, or from
//! the system log.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use super::status::{AtBoot, LogLine, LogQuery, State, UnitStatus};
use super::systemd::{in_target, read_unit};
use super::{Action, Target, Unit, logfile, remove_unit_links, run};
use crate::atomic;

/// Where the services' scripts are.
const SCRIPTS: &str = "/etc/init.d";

/// Where the settings of the services are.
const SETTINGS: &str = "/etc/conf.d";

/// The runlevels, each with links to the services it starts.
const RUNLEVELS: &str = "/etc/runlevels";

/// The files the system log goes to, depending on the logger.
const SYSTEM_LOGS: &[&str] = &["/var/log/messages", "/var/log/syslog"];

/// The path of a service's script.
fn script(name: &str) -> PathBuf {
    in_target(PathBuf::from(SCRIPTS)).join(name)
}

/// The name of the service a package file is the script of, if it is one.
pub(super) fn unit_of_file(file: &str) -> Option<&str> {
    let (dir, name) = file.rsplit_once('/')?;
    (dir == "${usrroot}/etc/init.d" && is_script_name(name)).then_some(name)
}

/// Whether a file of this name in the scripts' directory is a service, as
/// `OpenRC` sees it: hidden files are none, and neither are libraries such as
/// `functions.sh`. Other names may have dots (`net.eth0`).
fn is_script_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.strip_suffix(".sh").is_none()
}

/// The path of a service's settings.
fn settings(name: &str) -> PathBuf {
    in_target(PathBuf::from(SETTINGS)).join(name)
}

/// The names of all services.
pub(super) fn names() -> BTreeSet<String> {
    fs::read_dir(in_target(PathBuf::from(SCRIPTS)))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_script_name(name))
        .collect()
}

/// The service a name typed by the user means, if there is one.
pub(super) fn find(name: &str) -> Option<String> {
    fs::symlink_metadata(script(name))
        .is_ok()
        .then(|| name.to_string())
}

/// Whether a runlevel starts the service.
fn is_enabled(name: &str) -> bool {
    fs::read_dir(in_target(PathBuf::from(RUNLEVELS)))
        .into_iter()
        .flatten()
        .flatten()
        .any(|level| level.path().join(name).is_symlink())
}

/// Reads `rc-status --format ini`: `name = state` lines in sections named
/// after runlevels.
pub(super) fn parse_status(text: &str) -> BTreeMap<String, (State, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| {
            // The time it has run follows.
            let word = value.split_whitespace().next()?;
            let state = match word {
                "started" | "unsupervised" => State::Running,
                "starting" | "inactive" | "scheduled" => State::Starting,
                "stopping" => State::Stopping,
                "stopped" => State::Stopped,
                "crashed" | "failed" => State::Failed,
                _ => State::Unknown
            };
            Some((name.trim().to_string(), (state, word.to_string())))
        })
        .collect()
}

/// The values shell code gives a variable as plain text: a script is only
/// read, never run, so one built from other variables is left out.
fn assigned(text: &str, variable: &str, name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(variable) {
        let before = rest.get(..at).unwrap_or_default();
        let after = rest.get(at + variable.len()..).unwrap_or_default();
        rest = after;
        let starts_line = before
            .rsplit('\n')
            .next()
            .is_some_and(|line| line.trim().is_empty());
        let Some(value) = after.strip_prefix('=').filter(|_| starts_line)
        else {
            continue;
        };
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                value.get(1..).and_then(|v| v.split(quote).next())
            }
            _ => value.split_whitespace().next()
        };
        let value = value
            .unwrap_or_default()
            .replace("${RC_SVCNAME}", name)
            .replace("$RC_SVCNAME", name)
            .replace("${SVCNAME}", name)
            .replace("$SVCNAME", name);
        if !value.is_empty() && !value.contains(['$', '`']) {
            found.push(value);
        }
    }
    found
}

/// The text of a service's script and settings, the settings last. In
/// another root, links lead to its files, not to those of the running system.
fn definition(name: &str) -> String {
    [script(name), settings(name)]
        .iter()
        .filter_map(|path| read_unit(path).ok())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A value `OpenRC` keeps about a running service.
fn runtime_value(name: &str, key: &str) -> Option<String> {
    let path = Path::new("/run/openrc/options").join(name).join(key);
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

/// When a running service started, in seconds since 1970; `OpenRC` keeps it
/// in local time.
fn started_at(name: &str) -> Option<i64> {
    runtime_value(name, "start_time")?
        .parse::<jiff::civil::DateTime>()
        .ok()?
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .ok()
        .map(|time| time.timestamp().as_second())
}

/// The status of services, in the order of their names.
pub(super) fn statuses(
    target: &Target,
    names: &[String]
) -> Result<Vec<UnitStatus>> {
    let known = if target.live && !names.is_empty() {
        let mut cmd = Command::new("rc-status");
        // The format counts for the options after it.
        cmd.env("LC_ALL", "C")
            .args(["--format", "ini", "--servicelist"]);
        let out = cmd.output().context("Failed to run rc-status")?;
        if !out.status.success() {
            bail!(
                "rc-status failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        parse_status(&String::from_utf8_lossy(&out.stdout))
    } else {
        BTreeMap::new()
    };
    Ok(names
        .iter()
        .map(|name| {
            let mut status = UnitStatus::unknown(name);
            let path = script(name);
            if fs::symlink_metadata(&path).is_err() {
                return status;
            }
            let text = definition(name);
            let last = |variable: &str| assigned(&text, variable, name).pop();
            status.loaded = true;
            status.file = Some(path);
            status.description = last("description").unwrap_or_default();
            status.enabled = if is_enabled(name) {
                AtBoot::Enabled
            } else {
                AtBoot::Disabled
            };
            let settings = settings(name);
            if atomic::follow(&settings).is_file() {
                status.overrides.push(settings);
            }
            if let Some((now, detail)) = known.get(name) {
                status.state = *now;
                status.detail.clone_from(detail);
            } else if target.live {
                status.state = State::Stopped;
            }
            if status.state == State::Running {
                status.since = started_at(name);
                status.pid = runtime_value(name, "child_pid")
                    .and_then(|pid| pid.parse().ok());
            }
            status.can_reload = ["extra_started_commands", "extra_commands"]
                .iter()
                .flat_map(|variable| assigned(&text, variable, name))
                .any(|commands| {
                    commands.split_whitespace().any(|c| c == "reload")
                });
            status
        })
        .collect())
}

/// Every service there is.
pub(super) fn all(target: &Target) -> Result<Vec<UnitStatus>> {
    let names: Vec<String> = names().into_iter().collect();
    statuses(target, &names)
}

/// Runs a service's own command.
fn service(name: &str, command: &str) -> Result<()> {
    let mut cmd = Command::new("rc-service");
    cmd.arg(name).arg(command);
    run(&mut cmd, &format!("rc-service {command}"))
}

/// Enables a service in the default runlevel or disables it in all of them;
/// with `now` it is started or stopped too, if `OpenRC` runs the target
/// system.
pub(super) fn set_enabled(
    target: &Target,
    unit: &Unit,
    enable: bool,
    now: bool
) -> Result<()> {
    let name = &unit.name;
    if !target.live {
        if !enable {
            let dir = in_target(PathBuf::from(RUNLEVELS));
            remove_unit_links(&dir, name, |_| true)?;
            return Ok(());
        }
        if is_enabled(name) {
            return Ok(());
        }
        let dir = in_target(PathBuf::from(RUNLEVELS)).join("default");
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            Path::new(SCRIPTS).join(name),
            dir.join(name)
        )?;
        return Ok(());
    }
    let mut update = Command::new("rc-update");
    if enable {
        // One of the boot runlevel starts early enough already.
        if !is_enabled(name) {
            update.arg("add").arg(name).arg("default");
            run(&mut update, "rc-update add")?;
        }
        return if now { service(name, "start") } else { Ok(()) };
    }
    if now {
        let mut stop = Command::new("rc-service");
        stop.arg("--ifstarted").arg(name).arg("stop");
        let _ = run(&mut stop, "rc-service stop");
    }
    // In no runlevel is fine: it is off either way.
    if is_enabled(name) {
        update.arg("--all").arg("del").arg(name);
        run(&mut update, "rc-update del")?;
    }
    Ok(())
}

/// Restarts a service if it is running (after an upgrade).
pub(super) fn try_restart(unit: &Unit) -> Result<()> {
    let mut cmd = Command::new("rc-service");
    cmd.arg("--ifstarted").arg(&unit.name).arg("restart");
    run(&mut cmd, "rc-service restart")
}

/// Carries out an action on a service. Returns what to say about it when
/// that is not simply that it was done.
pub(super) fn act(
    target: &Target,
    unit: &Unit,
    action: Action
) -> Result<Option<String>> {
    let name = &unit.name;
    match action {
        Action::Start => service(name, "start")?,
        Action::Stop => service(name, "stop")?,
        Action::Restart => service(name, "restart")?,
        Action::Reload => {
            let status = statuses(target, std::slice::from_ref(name))?.pop();
            let status = status.unwrap_or_default();
            if status.state != State::Running {
                bail!("it does not run, so there is nothing to reload");
            }
            if !status.can_reload {
                service(name, "restart")?;
                return Ok(Some(format!(
                    "Restarted {name}: it cannot reload its configuration \
                     while it runs"
                )));
            }
            service(name, "reload")?;
        }
        Action::Enable | Action::EnableOnly => {
            set_enabled(target, unit, true, action == Action::Enable)?;
        }
        Action::Disable | Action::DisableOnly => {
            set_enabled(target, unit, false, action == Action::Disable)?;
        }
        Action::Block | Action::Unblock => bail!(
            "OpenRC cannot block services: 'zoi service disable {name}' keeps \
             it from starting at boot"
        )
    }
    Ok(None)
}

/// Disables a service whose script may be gone. Returns whether it was
/// enabled.
pub(super) fn drop_unit(target: &Target, unit: &Unit) -> Result<bool> {
    // It cannot be stopped: that would take its script.
    if target.live
        && Path::new("/run/openrc/started")
            .join(&unit.name)
            .is_symlink()
    {
        eprintln!(
            "Warning: {} runs until the next boot: the script that stops it \
             is gone",
            unit.name
        );
    }
    let dir = in_target(PathBuf::from(RUNLEVELS));
    remove_unit_links(&dir, &unit.name, |_| true)
}

/// Where a service logs to: its own files, or the system log, of which only
/// the lines with its name count.
fn log_files(name: &str) -> (Vec<PathBuf>, bool) {
    let text = definition(name);
    let mut files: Vec<PathBuf> = ["output_log", "error_log"]
        .iter()
        .filter_map(|variable| assigned(&text, variable, name).pop())
        .map(PathBuf::from)
        .collect();
    files.dedup();
    if !files.is_empty() {
        return (files, false);
    }
    let system = SYSTEM_LOGS
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    (system, true)
}

/// Prints the log of services.
pub(super) fn logs(units: &[Unit], query: &LogQuery) -> Result<()> {
    for unit in units {
        let name = &unit.name;
        let (files, is_system) = log_files(name);
        if files.is_empty() {
            bail!(
                "OpenRC keeps no logs, {name} names no log file (output_log \
                 or error_log in /etc/conf.d/{name}), and there is no {}. \
                 Look where the program itself logs to, often /var/log/{name}",
                SYSTEM_LOGS.join(" or ")
            );
        }
        if is_system && !query.json {
            eprintln!("From the system log:");
        }
        logfile::show(&files, is_system.then_some(name.as_str()), query)?;
    }
    Ok(())
}

/// The last lines a service logged, or `None` if this user may not read
/// them.
pub(super) fn last_lines(unit: &Unit, count: u32) -> Option<Vec<LogLine>> {
    let (files, is_system) = log_files(&unit.name);
    logfile::last_lines(
        &files,
        is_system.then_some(unit.name.as_str()),
        count as usize
    )
    .map(logfile::without_time)
}

/// Reading what `OpenRC` says and what its scripts hold.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_status_is_read() {
        let states = parse_status(
            "[default]\nsshd =  started 1 day(s) 02:03:04 (0)\nchronyd =  \
             started \ncupsd =  crashed \nnetmount =  stopped \ndhcpcd = \
             inactive \nlocal = starting \n[Dynamic Runlevel: manual]\n"
        );
        let state = |name: &str| states.get(name).map(|(state, _)| *state);
        assert_eq!(states.len(), 6);
        assert_eq!(state("sshd"), Some(State::Running));
        assert_eq!(state("chronyd"), Some(State::Running));
        assert_eq!(state("cupsd"), Some(State::Failed));
        assert_eq!(state("netmount"), Some(State::Stopped));
        assert_eq!(state("dhcpcd"), Some(State::Starting));
        assert_eq!(state("local"), Some(State::Starting));
    }

    #[test]
    fn scripts_are_read_not_run() {
        let text = [
            "#!/sbin/openrc-run",
            "description=\"A web server\"",
            "extra_started_commands=\"reload",
            "\tupgrade\"",
            "output_log=/var/log/$RC_SVCNAME.log",
            "error_log=\"$(evil)\"",
            "my_output_log=/no"
        ]
        .join("\n");
        let text = text.as_str();
        assert_eq!(assigned(text, "description", "web"), ["A web server"]);
        assert_eq!(
            assigned(text, "extra_started_commands", "web"),
            ["reload\n\tupgrade"]
        );
        assert_eq!(assigned(text, "output_log", "web"), ["/var/log/web.log"]);
        assert_eq!(
            assigned(text, "error_log", "web"),
            [] as [std::string::String; 0]
        );
    }

    #[test]
    fn only_scripts_are_services() {
        assert_eq!(unit_of_file("${usrroot}/etc/init.d/sshd"), Some("sshd"));
        assert_eq!(
            unit_of_file("${usrroot}/etc/init.d/net.eth0"),
            Some("net.eth0")
        );
        assert_eq!(unit_of_file("${usrroot}/etc/init.d/functions.sh"), None);
        assert_eq!(unit_of_file("${usrroot}/etc/init.d/.keep"), None);
        assert_eq!(unit_of_file("${usrroot}/etc/conf.d/sshd"), None);
    }
}
