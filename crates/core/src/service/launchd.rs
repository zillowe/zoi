//! launchd: `launchctl`, and the property lists of the services.
//!
//! `launchctl print` is not made for programs, so only its state, process
//! and exit code are read.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use super::status::{AtBoot, LogLine, LogQuery, State, UnitStatus};
use super::{Action, Target, Unit, logfile, output, run, skip_commands};
use crate::types::Service;
use crate::{sysroot, utils};

/// The launchd domain of the target: `system`, or the user's GUI session.
fn domain(target: &Target) -> String {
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

/// How launchd names a unit in its domain.
fn label(target: &Target, name: &str) -> String {
    format!("{}/{name}", domain(target))
}

/// The directories launchd loads services from.
fn plist_dirs(user: bool) -> Result<Vec<PathBuf>> {
    let dirs = if user {
        let home = utils::get_user_home()
            .ok_or_else(|| anyhow!("Could not find the home directory"))?;
        vec![
            home.join("Library/LaunchAgents"),
            PathBuf::from("/Library/LaunchAgents"),
            PathBuf::from("/System/Library/LaunchAgents"),
        ]
    } else {
        vec![
            PathBuf::from("/Library/LaunchDaemons"),
            PathBuf::from("/System/Library/LaunchDaemons"),
        ]
    };
    Ok(dirs.into_iter().map(sysroot::apply_sysroot).collect())
}

/// The property list of a service, if there is one.
fn find_plist(user: bool, name: &str) -> Result<Option<PathBuf>> {
    let file = format!("{name}.plist");
    Ok(plist_dirs(user)?
        .into_iter()
        .map(|dir| dir.join(&file))
        .find(|path| path.exists()))
}

/// The label of the service a package file is the property list of, for the
/// system or (`user`) for users, if it is one.
pub(super) fn unit_of_file(file: &str, user: bool) -> Option<&str> {
    let (dir, name) = file.rsplit_once('/')?;
    let kind = if user {
        "/Library/LaunchAgents"
    } else {
        "/Library/LaunchDaemons"
    };
    if !dir.ends_with(kind) || dir.starts_with("${pkgstore}") {
        return None;
    }
    name.strip_suffix(".plist")
}

/// The labels of all services that have a property list.
pub(super) fn names(user: bool) -> Result<BTreeSet<String>> {
    Ok(plist_dirs(user)?
        .iter()
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_suffix(".plist")
                .map(ToString::to_string)
        })
        .collect())
}

/// What `launchctl print` says about a service, if it is loaded.
fn print(target: &Target, name: &str) -> Option<String> {
    if skip_commands() || !target.live {
        return None;
    }
    let mut cmd = Command::new("launchctl");
    cmd.arg("print").arg(label(target, name));
    output(&mut cmd).filter(|(ok, _)| *ok).map(|(_, text)| text)
}

/// Whether launchd has loaded a unit (running or not).
fn is_loaded(target: &Target, unit: &Unit) -> bool {
    print(target, &unit.name).is_some()
}

/// Whether a loaded unit runs.
fn is_active(target: &Target, unit: &Unit) -> bool {
    print(target, &unit.name)
        .is_some_and(|text| text.contains("state = running"))
}

/// Whether launchd has been told not to load a service.
fn is_disabled(target: &Target, name: &str) -> bool {
    if skip_commands() || !target.live {
        return false;
    }
    let mut cmd = Command::new("launchctl");
    cmd.arg("print-disabled").arg(domain(target));
    output(&mut cmd).is_some_and(|(_, text)| parse_disabled(&text, name))
}

/// Reads whether `launchctl print-disabled` lists `name` as disabled:
/// `"label" => disabled`, or `true` in older versions.
fn parse_disabled(text: &str, name: &str) -> bool {
    text.lines().filter_map(|line| line.split_once("=>")).any(
        |(label, value)| {
            label.trim().trim_matches('"') == name
                && matches!(value.trim(), "disabled" | "true")
        }
    )
}

/// Fills in a status from what `launchctl print` says about its service.
fn read_print(text: &str, status: &mut UnitStatus) {
    // The first of each: the service's own come before those of its parts.
    let get = |key: &str| {
        text.lines()
            .filter_map(|line| line.trim().split_once(" = "))
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.trim())
    };
    let detail = get("state").unwrap_or_default();
    let exit_code = get("last exit code")
        .and_then(|value| value.split(':').next())
        .and_then(|code| code.trim().parse::<i32>().ok())
        .filter(|code| *code != 0);
    status.detail = detail.to_string();
    status.pid = get("pid").and_then(|pid| pid.parse().ok());
    status.state = if detail == "running" {
        State::Running
    } else if exit_code.is_some() {
        State::Failed
    } else {
        State::Stopped
    };
    if status.state == State::Failed {
        status.exit_code = exit_code;
    }
}

/// The status of services, in the order of their labels.
pub(super) fn statuses(
    target: &Target,
    names: &[String]
) -> Result<Vec<UnitStatus>> {
    names
        .iter()
        .map(|name| {
            let mut status = UnitStatus::unknown(name);
            status.file = find_plist(target.user, name)?;
            let printed = print(target, name);
            status.loaded = printed.is_some() || status.file.is_some();
            if let Some(text) = printed {
                read_print(&text, &mut status);
            } else if status.loaded && target.live {
                status.state = State::Stopped;
            }
            if status.loaded && target.live {
                status.enabled = if is_disabled(target, name) {
                    AtBoot::Disabled
                } else {
                    AtBoot::Enabled
                };
            }
            Ok(status)
        })
        .collect()
}

/// Every service that has a property list.
pub(super) fn all(target: &Target) -> Result<Vec<UnitStatus>> {
    let names: Vec<String> = names(target.user)?.into_iter().collect();
    statuses(target, &names)
}

/// The service a name typed by the user means, if there is one.
pub(super) fn find(target: &Target, name: &str) -> Result<Option<String>> {
    let known = find_plist(target.user, name)?.is_some()
        || print(target, name).is_some();
    Ok(known.then(|| name.to_string()))
}

/// Loads a unit's plist into launchd.
///
/// Tried for a while: just after the unit was unloaded, launchd refuses
/// until its process has ended.
fn bootstrap(target: &Target, unit: &Unit) -> Result<()> {
    let plist = if unit.generated {
        super::generated_path(target, &unit.name)?
    } else {
        find_plist(target.user, &unit.name)?.ok_or_else(|| {
            anyhow!("there is no property list for {}", unit.name)
        })?
    };
    let start = Instant::now();
    loop {
        let mut cmd = Command::new("launchctl");
        cmd.arg("bootstrap").arg(domain(target)).arg(&plist);
        let result = run(&mut cmd, "launchctl bootstrap");
        if result.is_ok() || start.elapsed() >= Duration::from_secs(5) {
            return result;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Runs a `launchctl` command that takes a unit's label.
fn command(target: &Target, args: &[&str], unit: &Unit) -> Result<()> {
    let mut cmd = Command::new("launchctl");
    cmd.args(args).arg(label(target, &unit.name));
    let verb = args.first().copied().unwrap_or_default();
    run(&mut cmd, &format!("launchctl {verb}"))
}

/// Enables or disables a unit; with `now` it is loaded (which starts it) or
/// unloaded too.
pub(super) fn set_enabled(
    target: &Target,
    unit: &Unit,
    enable: bool,
    now: bool
) -> Result<()> {
    // launchctl only knows the running system.
    if !target.live {
        return Ok(());
    }
    if enable {
        // First: launchd does not load a service that is disabled, as
        // uninstalling the package leaves it.
        command(target, &["enable"], unit)?;
        if !now {
            return Ok(());
        }
        if is_loaded(target, unit) {
            return command(target, &["kickstart"], unit);
        }
        return bootstrap(target, unit);
    }
    // Not loaded is fine: it is off either way.
    if now && is_loaded(target, unit) {
        let _ = command(target, &["bootout"], unit);
    }
    command(target, &["disable"], unit)
}

/// Restarts a unit if it runs (after an upgrade).
///
/// Loaded anew: launchd keeps the plist it read, so restarting the process
/// would run the old command. One that is stopped is only unloaded, as
/// loading it starts it: the next start loads the new one.
pub(super) fn try_restart(target: &Target, unit: &Unit) -> Result<()> {
    if !is_loaded(target, unit) {
        return Ok(());
    }
    let active = is_active(target, unit);
    // Fails also when it only takes long; loading it again tells.
    let _ = command(target, &["bootout"], unit);
    if !active {
        return Ok(());
    }
    bootstrap(target, unit)?;
    command(target, &["kickstart"], unit)
}

/// Starts a unit, loading it first if need be.
fn start(target: &Target, unit: &Unit) -> Result<()> {
    if !skip_commands() && !is_loaded(target, unit) {
        if is_disabled(target, &unit.name) {
            bail!(
                "launchd does not start a disabled service: use 'zoi service \
                 enable {}'",
                unit.name
            );
        }
        bootstrap(target, unit)?;
        if is_active(target, unit) {
            return Ok(());
        }
    }
    command(target, &["kickstart"], unit)
}

/// Carries out an action on a unit. Returns what to say about it when that
/// is not simply that it was done.
pub(super) fn act(
    target: &Target,
    unit: &Unit,
    action: Action
) -> Result<Option<String>> {
    let name = &unit.name;
    match action {
        Action::Start => start(target, unit)?,
        Action::Stop => command(target, &["kill", "SIGTERM"], unit)?,
        Action::Restart | Action::Reload => {
            if action == Action::Reload && !is_active(target, unit) {
                bail!("it does not run, so there is nothing to reload");
            }
            if is_loaded(target, unit) {
                command(target, &["kickstart", "-k"], unit)?;
            } else {
                start(target, unit)?;
            }
            if action == Action::Reload {
                return Ok(Some(format!(
                    "Restarted {name}: launchd cannot make a service reload \
                     its configuration"
                )));
            }
        }
        Action::Enable | Action::EnableOnly => {
            set_enabled(target, unit, true, action == Action::Enable)?;
        }
        Action::Disable | Action::DisableOnly => {
            set_enabled(target, unit, false, action == Action::Disable)?;
        }
        Action::Block | Action::Unblock => bail!(
            "launchd has no blocked services: it does not start a disabled \
             one, so use 'zoi service disable {name}'"
        )
    }
    Ok(None)
}

/// Unloads a unit whose property list may be gone, which stops it, if
/// `stop` says so. Returns whether it was loaded.
pub(super) fn drop_unit(target: &Target, unit: &Unit, stop: bool) -> bool {
    let loaded = is_loaded(target, unit);
    if loaded
        && stop
        && let Err(e) = command(target, &["bootout"], unit)
    {
        eprintln!("Warning: could not stop {}: {e}", unit.name);
    }
    loaded
}

/// The files a service's property list says it logs to.
fn log_files(target: &Target, unit: &Unit) -> Vec<PathBuf> {
    let text = find_plist(target.user, &unit.name)
        .ok()
        .flatten()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let mut files: Vec<PathBuf> = ["StandardOutPath", "StandardErrorPath"]
        .iter()
        .filter_map(|key| plist_string(&text, key))
        .map(PathBuf::from)
        .collect();
    files.dedup();
    files
}

/// The text a property list in XML has for a key.
fn plist_string(text: &str, key: &str) -> Option<String> {
    let (_, rest) = text.split_once(&format!("<key>{key}</key>"))?;
    let value = rest.trim_start().strip_prefix("<string>")?;
    let (value, _) = value.split_once("</string>")?;
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    )
}

/// Prints the log of units.
pub(super) fn logs(
    target: &Target,
    units: &[Unit],
    query: &LogQuery
) -> Result<()> {
    for unit in units {
        let files = log_files(target, unit);
        if files.is_empty() {
            bail!(
                "{} names no log file, and launchd keeps no log of a service. \
                 Look for its program in the system's log: log show --last 1h \
                 --predicate 'process == \"NAME\"'",
                unit.name
            );
        }
        logfile::show(&files, None, query)?;
    }
    Ok(())
}

/// The last lines a unit logged, or `None` if this user may not read them.
pub(super) fn last_lines(
    target: &Target,
    unit: &Unit,
    count: u32
) -> Option<Vec<LogLine>> {
    logfile::last_lines(&log_files(target, unit), None, count as usize)
        .map(logfile::without_time)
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
pub(super) fn plist_xml(name: &str, run: &str, service: &Service) -> String {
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
    // launchd loads what is enabled: that has to start it, too.
    plist.push_str("    <key>RunAtLoad</key>\n    <true/>\n");
    plist.push_str("</dict>\n</plist>\n");
    plist
}

/// Reading what launchd says and what its property lists hold.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_is_read() {
        let mut status = UnitStatus::unknown("org.example.web");
        read_print(
            "system/org.example.web = {\n\tactive count = 1\n\tstate = \
             running\n\n\tpid = 321\n\tlast exit code = (never \
             exited)\n\tspawn = {\n\t\tstate = active\n\t}\n}\n",
            &mut status
        );
        assert_eq!(status.state, State::Running);
        assert_eq!(status.pid, Some(321));
        read_print(
            "\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n",
            &mut status
        );
        assert_eq!(status.state, State::Failed);
        assert_eq!(status.exit_code, Some(78));
        assert_eq!(status.pid, None);
    }

    #[test]
    fn disabled_services_are_found() {
        let text = "disabled services = {\n\t\"a.b\" => disabled\n\t\"a.c\" \
                    => enabled\n\t\"a.d\" => true\n}\n";
        assert!(parse_disabled(text, "a.b") && parse_disabled(text, "a.d"));
        assert!(!parse_disabled(text, "a.c") && !parse_disabled(text, "a"));
    }

    #[test]
    fn a_generated_property_list_starts_and_names_its_logs() {
        let service = Service {
            run: Some("/usr/bin/web".to_string()),
            log_path: Some("/var/log/a&b.log".to_string()),
            ..Service::default()
        };
        let text = plist_xml("zoi-web", "/usr/bin/web", &service);
        assert!(text.contains("<key>RunAtLoad</key>"));
        assert_eq!(
            plist_string(&text, "StandardOutPath").as_deref(),
            Some("/var/log/a&b.log")
        );
        assert_eq!(plist_string(&text, "StandardErrorPath"), None);
    }
}
