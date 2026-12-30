//! Logic for the `service` command.
//!
//! One command for services, whatever the service manager is: those of
//! installed packages, by the package's name, and any other the manager
//! knows, by its own. [`crate::pkg::service`] finds them, and
//! `zoi_core::service` talks to the manager.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};
use colored::Colorize;
use comfy_table::Table;
use comfy_table::presets::UTF8_FULL;
use serde::{Deserialize, Serialize};
use zoi_core::service::{
    self as manager, Action, AtBoot, LogLine, LogQuery, Manager, Services,
    State, Target, Unit, UnitStatus, printable
};
use zoi_core::utils;

use crate::pkg::service::{self, Found, Listed};

/// How many log lines `status` shows.
const STATUS_LOG_LINES: u32 = 5;

/// The code `status` exits with when a service does not run, as systemctl
/// does.
const EXIT_STOPPED: i32 = 3;

/// The code `status` exits with when there is no such service.
const EXIT_UNKNOWN: i32 = 4;

/// The helper that carries out an action as root.
const HELPER: &str = "control-services";

/// The long help of the command.
pub const LONG_ABOUT: &str = concat!(
    "Starts, stops and shows services through the system's service manager: ",
    "systemd or OpenRC, launchd, or sc.exe.\n\n",
    "NAME is an installed package (openssh, @core/openssh, pipewire:pulse) ",
    "or a service the manager knows (sshd, fstrim.timer, getty@tty1). A ",
    "package stands for the services it declares, or for the obvious one it ",
    "ships. The services acted on are always printed.\n\n",
    "In a --root, or where the service manager does not run, only enable, ",
    "disable, list and info work."
);

/// Examples, shown after the help.
const EXAMPLES: &str = concat!(
    "Examples:\n",
    "  zoi service enable openssh        start it now and at every boot\n",
    "  zoi service status                what runs, and what failed\n",
    "  zoi service status sshd           one service, with its last log\n",
    "  zoi service logs -f sshd          follow its log\n",
    "  zoi service logs --since 1h cups  its log of the last hour\n",
    "  zoi service list --failed         every service that failed\n",
    "  zoi service restart --user pipewire"
);

/// The root service management command.
#[derive(Parser, Debug)]
#[command(after_help = EXAMPLES)]
pub struct ServiceCommand {
    /// The specific service subcommand to execute.
    #[command(subcommand)]
    pub command: ServiceCommands
}

/// The services a subcommand is about.
#[derive(Args, Debug)]
pub struct Names {
    /// Installed packages, or services the service manager knows
    #[arg(required = true, value_name = "NAME")]
    pub names: Vec<String>,
    /// Your own services, not the system's
    #[arg(long)]
    pub user: bool
}

/// Available service subcommands.
#[derive(Subcommand, Debug)]
pub enum ServiceCommands {
    /// Start services
    Start(Names),
    /// Stop services
    Stop(Names),
    /// Restart services
    Restart(Names),
    /// Make services read their configuration again
    ///
    /// A service that cannot do that while it runs is restarted, and Zoi
    /// says so.
    Reload(Names),
    /// Start services at boot (or login), and now
    Enable {
        /// The services.
        #[command(flatten)]
        names: Names,
        /// Only at boot, not now
        #[arg(long)]
        no_start: bool
    },
    /// No longer start services at boot, and stop them
    Disable {
        /// The services.
        #[command(flatten)]
        names: Names,
        /// Leave them running
        #[arg(long)]
        no_stop: bool
    },
    /// Show whether services run, with their last log lines
    ///
    /// Without a name: how many run, and which failed. With names it exits
    /// with 0 if all of them run, 3 if one does not, and 4 if there is no
    /// such service.
    Status {
        /// Installed packages, or services the service manager knows
        #[arg(value_name = "NAME")]
        names: Vec<String>,
        /// Your own services, not the system's
        #[arg(long)]
        user: bool,
        /// Print JSON
        #[arg(long)]
        json: bool
    },
    /// Show what services logged
    #[command(visible_alias = "log")]
    Logs {
        /// The services.
        #[command(flatten)]
        names: Names,
        /// Keep showing new lines
        #[arg(short, long)]
        follow: bool,
        /// How many of the last lines (100, or all of the time asked for)
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<u32>,
        /// Only since then: 10m, 2h, today, yesterday, 2026-12-01
        #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
        since: Option<String>,
        /// Only since the computer started
        #[arg(short, long)]
        boot: bool,
        /// Print a JSON object per line
        #[arg(long)]
        json: bool
    },
    /// List the services of installed packages
    #[command(alias = "ls")]
    List {
        /// Every service the service manager knows
        #[arg(short, long)]
        all: bool,
        /// Only those that failed, of every service there is
        #[arg(long)]
        failed: bool,
        /// Only those that run
        #[arg(long)]
        running: bool,
        /// Only those that start at boot
        #[arg(long)]
        enabled: bool,
        /// Your own services, not the system's
        #[arg(long)]
        user: bool,
        /// Print JSON
        #[arg(long)]
        json: bool
    },
    /// Show where services come from and what they need
    Info {
        /// The services.
        #[command(flatten)]
        names: Names,
        /// Print JSON
        #[arg(long)]
        json: bool
    },
    /// Keep anything from starting services, other services too
    #[command(visible_alias = "mask")]
    Block(Names),
    /// Undo a block
    #[command(visible_alias = "unmask")]
    Unblock(Names)
}

/// Run the service management command.
///
/// `status` ends the process with its own code when a service does not run.
///
/// # Errors
///
/// Returns an error if the service action fails.
pub fn run(args: ServiceCommand) -> Result<()> {
    match args.command {
        ServiceCommands::Start(names) => change(&names, Action::Start),
        ServiceCommands::Stop(names) => change(&names, Action::Stop),
        ServiceCommands::Restart(names) => change(&names, Action::Restart),
        ServiceCommands::Reload(names) => change(&names, Action::Reload),
        ServiceCommands::Enable { names, no_start } => change(
            &names,
            if no_start {
                Action::EnableOnly
            } else {
                Action::Enable
            }
        ),
        ServiceCommands::Disable { names, no_stop } => change(
            &names,
            if no_stop {
                Action::DisableOnly
            } else {
                Action::Disable
            }
        ),
        ServiceCommands::Block(names) => change(&names, Action::Block),
        ServiceCommands::Unblock(names) => change(&names, Action::Unblock),
        ServiceCommands::Status { names, user, json } => {
            if names.is_empty() {
                return overview(user, json);
            }
            let code = status(&names, user, json)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        ServiceCommands::Logs {
            names,
            follow,
            lines,
            since,
            boot,
            json
        } => logs(
            &names,
            &LogQuery {
                lines,
                follow,
                since,
                boot,
                json
            }
        ),
        ServiceCommands::List {
            all,
            failed,
            running,
            enabled,
            user,
            json
        } => list(
            Filter {
                failed,
                running,
                enabled
            },
            user,
            all || failed,
            json
        ),
        ServiceCommands::Info { names, json } => info(&names, json)
    }
}

/// Finds what each name stands for.
fn resolve(names: &Names) -> Result<Vec<Found>> {
    names
        .names
        .iter()
        .map(|name| service::resolve(name, names.user))
        .collect()
}

/// Splits what was found into the system's services and the user's.
fn by_target(found: &[Found]) -> Vec<(&Target, Vec<Services>)> {
    [false, true]
        .into_iter()
        .filter_map(|user| {
            let mut group = found
                .iter()
                .filter(|f| f.target.is_user() == user)
                .peekable();
            let target = &group.peek()?.target;
            Some((target, group.map(|f| f.services.clone()).collect()))
        })
        .collect()
}

/// Carries out an action on the named services.
fn change(names: &Names, action: Action) -> Result<()> {
    let found = resolve(names)?;
    for (target, services) in by_target(&found) {
        let starts = matches!(
            action,
            Action::Start | Action::Restart | Action::Reload | Action::Enable
        );
        apply(target, services, action).with_context(|| {
            if starts && target.is_live() {
                format!(
                    "Not every service was started; 'zoi service logs {}' may \
                     say why",
                    names.names.join(" ")
                )
            } else {
                "Not every service was changed".to_string()
            }
        })?;
    }
    Ok(())
}

/// What `zoi helper control-services` is to do.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    /// The action.
    action: Action,
    /// The services, found by the Zoi that asks.
    services: Vec<Services>
}

/// Carries out an action, as root through the helper where that takes it.
fn apply(
    target: &Target,
    services: Vec<Services>,
    action: Action
) -> Result<()> {
    if target.is_user()
        && target.is_live()
        && target.manager() == Manager::Systemd
        && utils::is_effective_root()
        && std::env::var_os("SUDO_USER").is_some()
    {
        bail!("These are your own services: run this without sudo");
    }
    if target.needs_root() {
        if utils::get_privilege_escalator().is_some() {
            return crate::pkg::helper::run_with_input(
                zoi_core::process::root_helper_unlocked(HELPER)?,
                &Request { action, services }
            )
            .map_err(|_| anyhow!("see above"));
        }
        // systemctl asks through polkit by itself.
        if target.manager() != Manager::Systemd || !target.is_live() {
            bail!(
                "this needs {}",
                if cfg!(windows) {
                    "a terminal opened as administrator"
                } else {
                    "root, and neither 'sudo' nor 'doas' was found"
                }
            );
        }
    }
    perform(target, &services, action)
}

/// `zoi helper control-services`: carries out what `input` asks for, as
/// root.
///
/// # Errors
///
/// Returns an error if the input is not valid, or if a service could not be
/// changed.
pub fn run_from_helper(input: &str) -> Result<()> {
    let request: Request = serde_json::from_str(input)?;
    let target = Target::detect(false)?;
    perform(&target, &request.services, request.action)
}

/// Carries out an action, and says so when `system.lua` will undo it.
fn perform(
    target: &Target,
    services: &[Services],
    action: Action
) -> Result<()> {
    manager::perform(target, services, action)?;
    let enable = match action {
        Action::Enable | Action::EnableOnly => true,
        Action::Disable | Action::DisableOnly => false,
        _ => return Ok(())
    };
    if target.is_user() || target.manager() != Manager::Systemd {
        return Ok(());
    }
    let path = Path::new("/etc/zoi/system.lua");
    // Only on ZoiOS there is one.
    let file = zoi_core::sysroot::apply_sysroot(path);
    let Ok(text) = std::fs::read_to_string(file) else {
        return Ok(());
    };
    for unit in services.iter().flat_map(|s| &s.units) {
        if let Some(note) = declared_note(&text, &unit.name, enable) {
            println!("{}: {}{note}", "Note".yellow().bold(), path.display());
        }
    }
    Ok(())
}

/// What to say when `system.lua` (its `text`) has the opposite of what was
/// just done to `unit`: where, and what to write instead.
#[must_use]
pub fn declared_note(text: &str, unit: &str, enable: bool) -> Option<String> {
    let config = zoi_system::config::parse_system_lua(text).ok()?;
    let (key, _) = config.services.iter().find(|(key, declared)| {
        manager::unit_name(Manager::Systemd, key) == unit
            && declared.enable != enable
    })?;
    let line = text
        .lines()
        .position(|line| {
            let line = line.trim_start();
            !line.starts_with("--")
                && (line.contains(&format!("\"{key}\""))
                    || line.contains(&format!("'{key}'"))
                    || line
                        .strip_prefix(key.as_str())
                        .is_some_and(|rest| rest.trim_start().starts_with('=')))
        })
        .map(|index| format!(", line {},", index + 1))
        .unwrap_or_default();
    let (has, does) = if enable {
        ("disabled", "disables")
    } else {
        ("enabled", "enables")
    };
    Some(format!(
        "{line} has {unit} {has}, so the next 'zoi system apply' {does} it \
         again. To keep this, write there: [\"{key}\"] = {{ enable = {enable} \
         }}"
    ))
}

/// A service in the output of `status` and `info`.
#[derive(Debug, Serialize)]
struct Report {
    /// The name it was asked for by.
    name: String,
    /// The installed package it belongs to.
    package: Option<String>,
    /// Whether it is a service of the user.
    user: bool,
    /// Its state.
    #[serde(flatten)]
    status: UnitStatus,
    /// Its last log lines, if asked for and if this user may read them.
    log: Option<Vec<LogLine>>
}

/// The code `zoi service status` exits with, from the states of the
/// services each name stands for: 0 when they run, 3 when one does not, 4
/// when one is not known.
///
/// A name runs when one of its services does and none failed: a service
/// its socket starts when it is needed does not count as stopped, but as
/// failed if it did.
#[must_use]
pub fn exit_code(names: &[Vec<State>]) -> i32 {
    names
        .iter()
        .map(|states| {
            if states.iter().all(|s| *s == State::Unknown) {
                EXIT_UNKNOWN
            } else if states.contains(&State::Failed)
                || !states.contains(&State::Running)
            {
                EXIT_STOPPED
            } else {
                0
            }
        })
        .max()
        .unwrap_or(0)
}

/// Shows the named services. Returns the code to exit with.
///
/// # Errors
///
/// Returns an error if the service manager does not run or cannot be asked.
pub fn status(names: &[String], user: bool, json: bool) -> Result<i32> {
    Target::detect(user)?.require_live()?;
    let mut reports = Vec::new();
    let mut states = Vec::new();
    for name in names {
        let found = match service::resolve(name, user) {
            Ok(found) => found,
            Err(e) => {
                eprintln!("{}: {e:#}", "Error".red().bold());
                states.push(vec![State::Unknown]);
                continue;
            }
        };
        let own = manager::statuses(&found.target, &found.services.units)?;
        // What a socket starts does the work, so it is shown too.
        let started: Vec<Unit> = own
            .iter()
            .filter(|status| status.unit.ends_with(".socket"))
            .flat_map(|status| &status.starts)
            .filter(|name| own.iter().all(|status| status.unit != **name))
            .map(|name| Unit {
                name: name.clone(),
                generated: false
            })
            .collect();
        let started = manager::statuses(&found.target, &started)?;
        // One that failed counts, one that waits to be needed does not.
        let failed = started.iter().filter(|s| s.state == State::Failed);
        states.push(own.iter().chain(failed).map(|s| s.state).collect());
        for status in own.into_iter().chain(started) {
            let unit = Unit {
                name: status.unit.clone(),
                generated: found
                    .services
                    .units
                    .iter()
                    .any(|u| u.generated && u.name == status.unit)
            };
            reports.push(Report {
                name: name.clone(),
                package: found.package.clone(),
                user: found.target.is_user(),
                log: manager::last_lines(
                    &found.target,
                    &found.services,
                    &unit,
                    STATUS_LOG_LINES
                ),
                status
            });
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        for (index, report) in reports.iter().enumerate() {
            if index > 0 {
                println!();
            }
            print_status(report);
        }
    }
    Ok(exit_code(&states))
}

/// A state in its colour.
fn coloured(state: State) -> String {
    let label = state.label();
    match state {
        State::Running => label.green().to_string(),
        State::Failed => label.red().bold().to_string(),
        State::Starting | State::Stopping => label.yellow().to_string(),
        State::Stopped | State::Unknown => label.dimmed().to_string()
    }
}

/// A time in seconds since 1970, in the local time zone.
fn local_time(seconds: i64, format: &str) -> Option<String> {
    let time = jiff::Timestamp::from_second(seconds).ok()?;
    Some(
        time.to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime(format)
            .to_string()
    )
}

/// How long ago something was, in its two largest units.
fn ago(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (days, hours) = (seconds / 86_400, seconds / 3600 % 24);
    let (minutes, rest) = (seconds / 60 % 60, seconds % 60);
    if days > 0 {
        format!("{days}d {hours}h ago")
    } else if hours > 0 {
        format!("{hours}h {minutes}min ago")
    } else if minutes > 0 {
        format!("{minutes}min ago")
    } else {
        format!("{rest}s ago")
    }
}

/// The state of a service in words: `running since ... (3h 2min ago)`.
fn state_line(status: &UnitStatus) -> String {
    let mut line = coloured(status.state);
    // Only where the manager's word says more.
    let detail = status.detail.as_str();
    if matches!(detail, "exited" | "waiting" | "listening" | "auto-restart") {
        line = format!("{line} ({detail})");
    }
    if let Some(code) = status.exit_code {
        line = format!("{line} with exit code {code}");
    }
    if let Some(since) = status.since
        && let Some(time) = local_time(since, "%Y-%m-%d %H:%M:%S")
    {
        let now = jiff::Timestamp::now().as_second();
        line = format!("{line} since {time} ({})", ago(now - since));
    }
    line
}

/// Prints a line of details, if there is something to say.
fn detail(label: &str, value: &str) {
    if !value.is_empty() {
        println!("  {:<11} {value}", format!("{label}:"));
    }
}

/// Prints the name of a service with its description.
fn heading(report: &Report) {
    let user = if report.user { " (user)" } else { "" };
    let description = printable(&report.status.description);
    if description.is_empty() || description == report.status.unit {
        println!("{}{user}", report.status.unit.bold());
    } else {
        println!("{}{user} - {description}", report.status.unit.bold());
    }
}

/// Prints a service for `zoi service status`.
fn print_status(report: &Report) {
    let status = &report.status;
    heading(report);
    detail("State", &state_line(status));
    detail("At boot", status.enabled.label());
    detail("Package", report.package.as_deref().unwrap_or_default());
    if let Some(pid) = status.pid {
        detail("Process", &pid.to_string());
    }
    if let Some(memory) = status.memory {
        detail("Memory", &utils::format_bytes(memory));
    }
    match &report.log {
        Some(lines) if lines.is_empty() => {}
        Some(lines) => {
            detail("Last log", " ");
            for line in lines {
                let time = line
                    .time
                    .and_then(|time| local_time(time, "%b %d %H:%M:%S "))
                    .unwrap_or_default();
                println!("    {}{}", time.dimmed(), printable(&line.message));
            }
        }
        None => detail(
            "Last log",
            &format!("see 'zoi service logs {}'", report.name)
        )
    }
}

/// Shows how many services run, and which failed.
fn overview(user: bool, json: bool) -> Result<()> {
    let target = Target::detect(user)?;
    target.require_live()?;
    let services = service::list(user, false)?;
    let mut failed = service::list(user, true)?;
    failed.retain(|service| service.status.state == State::Failed);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "manager": target.manager().key(),
                "services": services,
                "failed": failed
            }))?
        );
        return Ok(());
    }
    let running: Vec<&Listed> = services
        .iter()
        .filter(|s| s.status.state == State::Running)
        .collect();
    println!(
        "{} of the {} services of installed packages run ({}).",
        running.len(),
        services.len(),
        target.manager().key()
    );
    for service in running {
        println!("  {} {}", "●".green(), label(service));
    }
    println!();
    if failed.is_empty() {
        println!("No service has failed.");
        return Ok(());
    }
    println!("{}", "Failed:".red().bold());
    for service in &failed {
        println!("  {} {}", "●".red(), label(service));
    }
    println!("\n'zoi service status NAME' shows more about one.");
    Ok(())
}

/// A service in a list: its name, whose it is, and its package.
fn label(service: &Listed) -> String {
    let user = if service.user { " (user)" } else { "" };
    match &service.package {
        Some(package) => {
            format!("{}{user}  {}", service.status.unit, package.dimmed())
        }
        None => format!("{}{user}", service.status.unit)
    }
}

/// Shows what the named services logged.
fn logs(names: &Names, query: &LogQuery) -> Result<()> {
    let found = resolve(names)?;
    let groups = by_target(&found);
    if query.follow && groups.len() > 1 {
        bail!("Follow your own services and the system's one at a time");
    }
    for (target, services) in groups {
        manager::logs(target, &services, query)?;
    }
    Ok(())
}

/// Which services `list` shows.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter {
    /// Only those that failed.
    pub failed: bool,
    /// Only those that run.
    pub running: bool,
    /// Only those that start at boot.
    pub enabled: bool
}

impl Filter {
    /// Whether a service passes: with several filters, all of them count,
    /// but one that runs and one that failed are both wanted if asked for.
    #[must_use]
    pub fn keeps(self, status: &UnitStatus) -> bool {
        let state = match (self.failed, self.running) {
            (false, false) => true,
            (failed, running) => {
                (failed && status.state == State::Failed)
                    || (running && status.state == State::Running)
            }
        };
        state && (!self.enabled || status.enabled == AtBoot::Enabled)
    }
}

/// Lists services.
fn list(filter: Filter, user: bool, all: bool, json: bool) -> Result<()> {
    let target = Target::detect(user)?;
    if filter.failed || filter.running {
        target.require_live()?;
    }
    if filter.enabled && all && target.manager() == Manager::Windows {
        bail!(
            "Windows does not tell which of all services start at boot: leave \
             out --all, or name one with 'zoi service info'"
        );
    }
    let mut services = service::list(user, all)?;
    services.retain(|service| filter.keeps(&service.status));
    if json {
        println!("{}", serde_json::to_string_pretty(&services)?);
        return Ok(());
    }
    if services.is_empty() {
        let filtered = filter.failed || filter.running || filter.enabled;
        println!(
            "{}",
            if filter.failed && !filter.running && !filter.enabled {
                "No service has failed."
            } else if filtered || all {
                "There is no such service."
            } else {
                "No installed package has services. 'zoi service list --all' \
                 lists every service there is."
            }
        );
        return Ok(());
    }
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_header(vec!["Service", "State", "At boot", "Package"]);
    for service in services {
        let user = if service.user { " (user)" } else { "" };
        table.add_row(vec![
            format!("{}{user}", service.status.unit),
            coloured(service.status.state),
            service.status.enabled.label().to_string(),
            service.package.unwrap_or_default().cyan().to_string(),
        ]);
    }
    println!("{table}");
    println!("Service manager: {}", target.manager().key());
    Ok(())
}

/// Shows where the named services come from and what they need.
fn info(names: &Names, json: bool) -> Result<()> {
    let mut reports = Vec::new();
    for found in resolve(names)? {
        for status in manager::statuses(&found.target, &found.services.units)? {
            reports.push(Report {
                name: found.name.clone(),
                package: found.package.clone(),
                user: found.target.is_user(),
                status,
                log: None
            });
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    for (index, report) in reports.iter().enumerate() {
        if index > 0 {
            println!();
        }
        let status = &report.status;
        heading(report);
        detail("Package", report.package.as_deref().unwrap_or("none"));
        detail(
            "File",
            &status
                .file
                .as_ref()
                .map(|file| file.display().to_string())
                .unwrap_or_default()
        );
        let overrides: Vec<String> = status
            .overrides
            .iter()
            .map(|file| file.display().to_string())
            .collect();
        detail("Changed by", &overrides.join(", "));
        if status.state != State::Unknown {
            detail("State", &state_line(status));
        }
        detail("At boot", status.enabled.label());
        detail("Needs", &status.needs.join(", "));
        detail("Wants", &status.wants.join(", "));
        detail("Started by", &status.started_by.join(", "));
        detail("Starts", &status.starts.join(", "));
    }
    Ok(())
}

/// What `zoi service` works out by itself.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_text_are_readable() {
        assert_eq!(ago(-5), "0s ago");
        assert_eq!(ago(59), "59s ago");
        assert_eq!(ago(3 * 3600 + 120), "3h 2min ago");
        assert_eq!(ago(2 * 86_400 + 3600), "2d 1h ago");
        assert_eq!(printable("a\u{1b}[31mb\tc\n"), "a[31mb\tc");
    }

    #[test]
    fn the_command_line_is_read() {
        let parse = |args: &[&str]| {
            ServiceCommand::try_parse_from(
                std::iter::once("service").chain(args.iter().copied())
            )
        };
        for args in [
            ["start", "a", "b"].as_slice(),
            &["enable", "a", "--no-start"],
            &["disable", "--no-stop", "a", "--user"],
            &["status"],
            &["logs", "-f", "-n", "5", "-b", "--since", "-1h", "a"],
            &["list", "--all", "--failed", "--json"],
            &["ls"],
            &["mask", "a"],
            &["unmask", "a"]
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
        assert!(parse(&["start"]).is_err());
        assert!(parse(&["stop", "--now"]).is_err());
    }
}
