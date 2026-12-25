//! The Windows service control manager: `sc`.

use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::status::{AtBoot, State, UnitStatus};
use super::{Action, Target, Unit, output, run, skip_commands};
use crate::types::Service;

/// How long a service may take to stop before it is started again.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Reads the state from what `sc query` prints. Its words are the same in
/// every language.
fn parse_state(text: &str) -> (State, &'static str) {
    [
        ("START_PENDING", State::Starting, "starting"),
        ("CONTINUE_PENDING", State::Starting, "continuing"),
        ("STOP_PENDING", State::Stopping, "stopping"),
        ("PAUSE_PENDING", State::Stopping, "pausing"),
        ("PAUSED", State::Stopped, "paused"),
        ("RUNNING", State::Running, "running"),
        ("STOPPED", State::Stopped, "stopped")
    ]
    .into_iter()
    .find(|(word, ..)| text.split_whitespace().any(|w| w == *word))
    .map_or((State::Unknown, ""), |(_, state, detail)| (state, detail))
}

/// The value `sc` prints for a key (`PID : 1234`).
fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim())
}

/// Reads whether a service starts by itself from what `sc qc` prints.
fn parse_start_type(text: &str) -> AtBoot {
    let has = |word: &str| text.split_whitespace().any(|w| w == word);
    if has("DISABLED") {
        AtBoot::Blocked
    } else if has("AUTO_START") || has("BOOT_START") || has("SYSTEM_START") {
        AtBoot::Enabled
    } else if has("DEMAND_START") {
        AtBoot::Disabled
    } else {
        AtBoot::Unknown
    }
}

/// Fills in a status from what `sc queryex` prints about its service.
fn read_query(text: &str, status: &mut UnitStatus) {
    let (state, detail) = parse_state(text);
    status.loaded = state != State::Unknown;
    status.state = state;
    status.detail = detail.to_string();
    status.pid = value(text, "PID")
        .and_then(|pid| pid.parse().ok())
        .filter(|pid| *pid != 0);
    let code = value(text, "WIN32_EXIT_CODE")
        .and_then(|code| code.split_whitespace().next())
        .and_then(|code| code.parse::<i32>().ok())
        // 1077: it was not started since the last boot.
        .filter(|code| *code != 0 && *code != 1077);
    if state == State::Stopped && code.is_some() {
        status.state = State::Failed;
        status.exit_code = code;
    }
}

/// What `sc <command> <name>` prints.
fn ask(command: &str, name: &str) -> String {
    if skip_commands() {
        return String::new();
    }
    let mut cmd = Command::new("sc");
    cmd.arg(command).arg(name);
    output(&mut cmd).map(|(_, text)| text).unwrap_or_default()
}

/// The status of services, in the order of their names.
pub(super) fn statuses(names: &[String]) -> Vec<UnitStatus> {
    names
        .iter()
        .map(|name| {
            let mut status = UnitStatus::unknown(name);
            read_query(&ask("queryex", name), &mut status);
            if status.loaded {
                let config = ask("qc", name);
                status.enabled = parse_start_type(&config);
                status.description = value(&config, "DISPLAY_NAME")
                    .unwrap_or_default()
                    .to_string();
            }
            status
        })
        .collect()
}

/// Reads the list `sc query` prints: a block for each service, which starts
/// with its name.
fn parse_list(text: &str) -> Vec<UnitStatus> {
    text.split("SERVICE_NAME:")
        .skip(1)
        .filter_map(|block| {
            let name = block.lines().next()?.trim();
            let mut status = UnitStatus::unknown(name);
            read_query(block, &mut status);
            status.description =
                value(block, "DISPLAY_NAME").unwrap_or_default().to_string();
            Some(status)
        })
        .collect()
}

/// Every service there is. Whether they start by themselves would take a
/// command for each, so it is left open.
pub(super) fn all() -> Result<Vec<UnitStatus>> {
    if skip_commands() {
        return Ok(Vec::new());
    }
    let out = Command::new("sc")
        .args(["query", "type=", "service", "state=", "all"])
        // The largest answer `sc` can take; the default cuts the list off.
        .args(["bufsize=", "262144"])
        .output()
        .context("Failed to run sc")?;
    if !out.status.success() {
        bail!(
            "sc query failed: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    Ok(parse_list(&String::from_utf8_lossy(&out.stdout)))
}

/// The service a name typed by the user means, if there is one.
pub(super) fn find(name: &str) -> Option<String> {
    let known = parse_state(&ask("query", name)).0 != State::Unknown;
    known.then(|| name.to_string())
}

/// Whether a service runs.
fn is_active(unit: &Unit) -> bool {
    parse_state(&ask("query", &unit.name)).0 == State::Running
}

/// Waits until Windows has stopped a unit, for at most [`STOP_TIMEOUT`]:
/// `sc stop` only asks for it, and `sc start` fails until then.
fn wait_until_stopped(unit: &Unit) {
    let start = Instant::now();
    while start.elapsed() < STOP_TIMEOUT {
        let state = parse_state(&ask("query", &unit.name)).0;
        if matches!(state, State::Stopped | State::Unknown) {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Runs `sc <command> <name>`.
fn command(command: &str, unit: &Unit) -> Result<()> {
    let mut cmd = Command::new("sc");
    cmd.arg(command).arg(&unit.name);
    run(&mut cmd, &format!("sc {command}"))
}

/// Sets when a service starts: `auto`, `demand` or `disabled`.
fn set_start(unit: &Unit, start: &str) -> Result<()> {
    let mut cmd = Command::new("sc");
    cmd.arg("config").arg(&unit.name).arg("start=").arg(start);
    run(&mut cmd, "sc config")
}

/// Enables or disables a service; with `now` it is started or stopped too.
/// A disabled one can still be started by hand.
pub(super) fn set_enabled(
    target: &Target,
    unit: &Unit,
    enable: bool,
    now: bool
) -> Result<()> {
    // sc only knows the running system.
    if !target.live {
        return Ok(());
    }
    set_start(unit, if enable { "auto" } else { "demand" })?;
    if now {
        // Already running (or already stopped) is fine.
        let _ = command(if enable { "start" } else { "stop" }, unit);
    }
    Ok(())
}

/// Stops a service and starts it once it has stopped.
fn restart(unit: &Unit) -> Result<()> {
    let _ = command("stop", unit);
    wait_until_stopped(unit);
    command("start", unit)
}

/// Restarts a service if it is running (after an upgrade).
pub(super) fn try_restart(unit: &Unit) -> Result<()> {
    if is_active(unit) {
        restart(unit)
    } else {
        Ok(())
    }
}

/// Carries out an action on a service. Returns what to say about it when
/// that is not simply that it was done.
pub(super) fn act(
    target: &Target,
    unit: &Unit,
    action: Action
) -> Result<Option<String>> {
    match action {
        Action::Start => command("start", unit)?,
        Action::Stop => command("stop", unit)?,
        Action::Restart => restart(unit)?,
        Action::Reload => {
            if !is_active(unit) {
                bail!("it does not run, so there is nothing to reload");
            }
            restart(unit)?;
            return Ok(Some(format!(
                "Restarted {}: Windows cannot make a service reload its \
                 configuration",
                unit.name
            )));
        }
        Action::Enable | Action::EnableOnly => {
            set_enabled(target, unit, true, action == Action::Enable)?;
        }
        Action::Disable | Action::DisableOnly => {
            set_enabled(target, unit, false, action == Action::Disable)?;
        }
        Action::Block => set_start(unit, "disabled")?,
        Action::Unblock => set_start(unit, "demand")?
    }
    Ok(None)
}

/// Disables a service, and (`stop`) stops it. Returns whether it ran.
pub(super) fn drop_unit(target: &Target, unit: &Unit, stop: bool) -> bool {
    let active = is_active(unit);
    if let Err(e) = set_enabled(target, unit, false, stop) {
        eprintln!("Warning: could not stop {}: {e}", unit.name);
    }
    active
}

/// Removes a service Zoi registered.
pub(super) fn unregister(name: &str) -> Result<()> {
    let mut cmd = Command::new("sc");
    cmd.arg("delete").arg(name);
    run(&mut cmd, "sc delete")
}

/// Registers a generated Windows service (or updates its command).
pub(super) fn register(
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

/// Reading what `sc` prints.
#[cfg(test)]
mod tests {
    use super::*;

    /// `sc queryex` for a service that runs.
    const RUNNING: &str = "\r\nSERVICE_NAME: sshd\r\n        TYPE               \
         : 10  WIN32_OWN_PROCESS\r\n        STATE              : 4  \
         RUNNING\r\n                                (STOPPABLE, \
         NOT_PAUSABLE)\r\n        WIN32_EXIT_CODE    : 0  (0x0)\r\n        \
         PID                : 2840\r\n        FLAGS              :\r\n";

    #[test]
    fn a_service_is_read() {
        let mut status = UnitStatus::unknown("sshd");
        read_query(RUNNING, &mut status);
        assert_eq!(status.state, State::Running);
        assert_eq!(status.pid, Some(2840));
        read_query(
            "STATE : 1  STOPPED\r\nWIN32_EXIT_CODE : 1067  (0x42b)\r\nPID : \
             0\r\n",
            &mut status
        );
        assert_eq!(status.state, State::Failed);
        assert_eq!((status.pid, status.exit_code), (None, Some(1067)));
        read_query("[SC] OpenService FAILED 1060:\r\n", &mut status);
        assert_eq!(status.state, State::Unknown);
        assert!(!status.loaded);
    }

    #[test]
    fn a_list_is_read() {
        let text = format!(
            "{RUNNING}\r\nSERVICE_NAME: W32Time\r\nDISPLAY_NAME: Windows \
             Time\r\n        STATE              : 1  STOPPED\r\n"
        );
        let units = parse_list(&text);
        let names: Vec<&str> = units.iter().map(|u| u.unit.as_str()).collect();
        assert_eq!(names, ["sshd", "W32Time"]);
        assert!(units.iter().any(|u| u.description == "Windows Time"));
    }

    #[test]
    fn start_types_are_read() {
        let read = |word: &str| {
            parse_start_type(&format!("        START_TYPE : 2   {word}\r\n"))
        };
        assert_eq!(read("AUTO_START"), AtBoot::Enabled);
        assert_eq!(read("DEMAND_START"), AtBoot::Disabled);
        assert_eq!(read("DISABLED"), AtBoot::Blocked);
        assert_eq!(read("?"), AtBoot::Unknown);
    }
}
