//! `zoi system firmware`: updates of the devices' own firmware, through fwupd.
//!
//! What fwupd is asked and how is in [`zoi_system::firmware`]; here is what the
//! user sees and is asked.

use clap::Subcommand;

/// Commands for the devices' own firmware.
#[derive(Subcommand, Debug, Clone)]
pub enum FirmwareSubcommands {
    /// List the devices whose firmware fwupd knows
    List {
        /// Print JSON
        #[arg(long)]
        json: bool
    },
    /// Show what firmware updates there are and what is new in them
    ///
    /// The lists of updates are fetched again when they are older than their
    /// server wants (a day). Nothing is installed.
    Check {
        /// Print JSON
        #[arg(long)]
        json: bool
    },
    /// Install firmware updates, after asking
    ///
    /// fwupd asks for a password where one is needed: this needs no sudo.
    Update {
        /// Only this device: the start of its ID, its GUID or a part of its
        /// name, as `list` shows them (default: every device)
        device: Option<String>,
        /// Print JSON. Nobody is asked then, so it needs --yes
        #[arg(long)]
        json: bool
    },
    /// Show the firmware updates installed before
    History {
        /// Print JSON
        #[arg(long)]
        json: bool
    }
}

/// Firmware is updated on Linux only.
///
/// # Errors
///
/// Always returns an error.
#[cfg(not(target_os = "linux"))]
pub fn run(_command: &FirmwareSubcommands, _yes: bool) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "firmware updates are only available on Linux, through fwupd"
    ))
}

/// Firmware is updated on Linux only.
#[cfg(not(target_os = "linux"))]
pub fn mention_updates() {}

#[cfg(target_os = "linux")]
pub use linux::{mention_updates, run, run_with};

/// The commands, on the only system that has fwupd.
#[cfg(target_os = "linux")]
mod linux {
    use std::cell::RefCell;
    use std::fmt::Write as _;
    use std::io::{IsTerminal as _, Read as _};
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    use anyhow::{Result, anyhow};
    use colored::Colorize;
    use indicatif::{ProgressBar, ProgressStyle};
    use serde_json::{Value, json};
    use zoi_core::progress::Code;
    use zoi_core::utils::format_bytes;
    use zoi_system::firmware::{
        Device, Finish, FirmwareError, Fwupd, Host, Observer, Outcome, Past,
        Release, State, Step, Update, Updates, Urgency
    };

    use super::FirmwareSubcommands;

    /// How long `zoi update` waits at most for fwupd, which D-Bus may have to
    /// start first.
    const MENTION_LIMIT: Duration = Duration::from_secs(3);

    /// Runs `zoi system firmware`.
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer, if no device
    /// is called as asked for, and if an update fails.
    pub fn run(command: &FirmwareSubcommands, yes: bool) -> Result<()> {
        run_with(&Fwupd::new(), command, yes)
    }

    /// [`run`] with the fwupd `fwupd`.
    ///
    /// # Errors
    ///
    /// Returns an error if [`run`] does.
    pub fn run_with(
        fwupd: &Fwupd,
        command: &FirmwareSubcommands,
        yes: bool
    ) -> Result<()> {
        match command {
            FirmwareSubcommands::List { json } => list(fwupd, *json),
            FirmwareSubcommands::Check { json } => check(fwupd, *json),
            FirmwareSubcommands::Update { device, json } => {
                update(fwupd, device.as_deref(), *json, yes)
            }
            FirmwareSubcommands::History { json } => history(fwupd, *json)
        }
    }

    /// Says after `zoi update --all` that there are firmware updates, if fwupd
    /// knows of any. Nothing is fetched, and without fwupd, or when it is slow,
    /// nothing is said.
    pub fn mention_updates() {
        // Only people can do something with it.
        if !std::io::stdout().is_terminal()
            || zoi_core::offline::is_offline()
            || zoi_core::sysroot::get_sysroot().is_some()
        {
            return;
        }
        if let Some(text) = Fwupd::new().count(MENTION_LIMIT).and_then(mention)
        {
            println!("\n{} {text}", "::".bold().blue());
        }
    }

    /// What is said about `count` firmware updates.
    fn mention(count: usize) -> Option<String> {
        let what = match count {
            0 => return None,
            1 => "a firmware update for 1 device".to_string(),
            n => format!("firmware updates for {n} devices")
        };
        Some(format!(
            "fwupd has {what}, which 'zoi update' does not install. See: zoi \
             system firmware check"
        ))
    }

    /// `error` for the user, with what to do about it.
    fn explain(error: &FirmwareError) -> anyhow::Error {
        explain_as(error, &error.to_string())
    }

    /// `message` with the code of `error` and what to do about it.
    fn explain_as(error: &FirmwareError, message: &str) -> anyhow::Error {
        let hint = match error {
            FirmwareError::NoFwupd => {
                if zoi_core::utils::is_zoios() {
                    "\nInstall it with: zoi install @main/fwupd"
                } else {
                    "\nInstall the package 'fwupd' of your distribution."
                }
            }
            FirmwareError::NotRunning(_) => {
                "\nSee why with: systemctl status fwupd"
            }
            FirmwareError::Refused(_) => {
                "\nIt needs the password of an administrator, or run it with \
                 sudo."
            }
            _ => ""
        };
        let code = match error {
            FirmwareError::NoFwupd => Code::NotInstalled,
            FirmwareError::Refused(_) => Code::Permission,
            FirmwareError::Checksum { .. } => Code::Verification,
            FirmwareError::Offline => Code::Offline,
            FirmwareError::Download(_) => Code::Download,
            FirmwareError::Stopped => Code::Cancelled,
            _ => Code::Failed
        };
        code.mark(anyhow!("{message}{hint}"))
    }

    /// Prints a warning.
    fn warn(text: impl std::fmt::Display) {
        eprintln!("{}: {text}", "Warning".yellow().bold());
    }

    /// Prints `value` for a program.
    fn print_json(value: &Value) -> Result<()> {
        println!("{}", serde_json::to_string_pretty(value)?);
        Ok(())
    }

    /// `from -> to`, or what is known of it.
    fn versions(from: &str, to: &str) -> String {
        let known = |v: &str| {
            if v.is_empty() {
                "unknown".to_string()
            } else {
                v.to_string()
            }
        };
        format!("{} -> {}", known(from), known(to).green())
    }

    /// The day of `time`, in seconds since 1970; empty when it is not known.
    fn day(time: u64) -> String {
        i64::try_from(time)
            .ok()
            .filter(|time| *time != 0)
            .and_then(|time| jiff::Timestamp::from_second(time).ok())
            .map(|time| {
                time.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_default()
    }

    /// `zoi system firmware list`.
    fn list(fwupd: &Fwupd, json: bool) -> Result<()> {
        let devices = fwupd.devices().map_err(|e| explain(&e))?;
        if json {
            return print_json(&json!({ "devices": devices }));
        }
        print!("{}", describe_devices(&devices));
        Ok(())
    }

    /// What `list` shows for `devices`.
    fn describe_devices(devices: &[Device]) -> String {
        let mut text = String::new();
        // fwupd also lists every display and chip it sees, without a version.
        for device in devices
            .iter()
            .filter(|d| !d.name.is_empty())
            .filter(|d| d.updatable || !d.version.is_empty())
        {
            let _ = writeln!(
                text,
                "{} {}",
                device.name.cyan().bold(),
                device.version
            );
            let mut line = |label: &str, value: &str| {
                if !value.is_empty() {
                    let _ = writeln!(text, "  {label:<9}{value}");
                }
            };
            line("Vendor", &device.vendor);
            line("ID", &device.id);
            let updates = if !device.updatable {
                if device.error.is_empty() {
                    "fwupd cannot update it".to_string()
                } else {
                    format!("fwupd cannot update it: {}", device.error)
                }
            } else if !device.problems.is_empty() {
                format!("not now: {}", device.problems.join("; "))
            } else if device.supported {
                "yes".to_string()
            } else {
                "possible, but its maker has published none".to_string()
            };
            line("Updates", &updates);
            if device.state != State::Unknown {
                line("Last", &device.state.to_string());
            }
        }
        if text.is_empty() {
            text.push_str("fwupd knows no device with firmware here.\n");
        }
        text
    }

    /// Renews the lists of updates. What fails is a warning: the lists there
    /// are still say something.
    fn refresh(fwupd: &Fwupd, json: bool) -> Result<()> {
        let progress = Progress::new(json);
        let renewed = fwupd.refresh(&progress);
        progress.clear();
        match renewed {
            Ok(problems) => {
                for (server, error) in problems {
                    warn(format!(
                        "The list of updates from '{server}' could not be \
                         renewed, so there may be newer ones: {error}"
                    ));
                }
                Ok(())
            }
            Err(FirmwareError::Offline) => {
                warn(
                    "The list of updates is old and Zoi is offline, so there \
                     may be newer ones."
                );
                Ok(())
            }
            // Asking for the updates needs no permission.
            Err(e @ FirmwareError::Refused(_)) => {
                warn(format!("The list of updates was not renewed: {e}"));
                Ok(())
            }
            Err(e) => Err(explain(&e))
        }
    }

    /// `update` for a program.
    fn update_json(update: &Update, host: &Host) -> Value {
        json!({
            "device": update.device,
            "releases": update.releases,
            "blocked": update.is_blocked(),
            "warnings": update.warnings(host)
        })
    }

    /// `zoi system firmware check`.
    fn check(fwupd: &Fwupd, json: bool) -> Result<()> {
        refresh(fwupd, json)?;
        let host = fwupd.host().map_err(|e| explain(&e))?;
        let found = fwupd.updates().map_err(|e| explain(&e))?;
        if json {
            let updates: Vec<Value> = found
                .updates
                .iter()
                .map(|u| update_json(u, &host))
                .collect();
            return print_json(&json!({
                "updates": updates,
                "unchecked": found.unchecked
            }));
        }
        warn_unchecked(&found);
        if found.updates.is_empty() {
            println!("There are no firmware updates.");
            return Ok(());
        }
        for update in &found.updates {
            println!("{}", describe(update, &update.releases));
        }
        println!("Install with: zoi system firmware update");
        Ok(())
    }

    /// Warns of the devices that could not be checked.
    fn warn_unchecked(found: &Updates) {
        for unchecked in &found.unchecked {
            warn(format!(
                "The updates for '{}' could not be checked: {}",
                unchecked.device.name, unchecked.error
            ));
        }
    }

    /// An update as the user sees it, with what is new in `releases`.
    fn describe(update: &Update, releases: &[Release]) -> String {
        let device = &update.device;
        let newest = update.release().map_or("", |r| r.version.as_str());
        let mut text = format!(
            "{} {} {}\n",
            "::".bold().blue(),
            device.name.cyan().bold(),
            versions(&device.version, newest)
        );
        for release in releases {
            let mut facts = vec![format!("Version {}", release.version)];
            let mut add = |label: &str, value: String| {
                if !value.is_empty() {
                    facts.push(format!("{label}{value}"));
                }
            };
            add("published ", day(release.published));
            add("by ", release.vendor.clone());
            if release.size > 0 {
                add("", format_bytes(release.size));
            }
            if release.urgency != Urgency::Unknown {
                add("urgency ", release.urgency.to_string());
            }
            let _ = writeln!(text, "   {}", facts.join(", "));
            if !release.fixes.is_empty() {
                let _ = writeln!(text, "   Fixes {}", release.fixes.join(", "));
            }
            let notes = if release.notes.is_empty() {
                "Its maker does not say what is new."
            } else {
                &release.notes
            };
            for line in notes.lines() {
                let _ = writeln!(text, "{}", format!("     {line}").trim_end());
            }
            if !release.details.is_empty() {
                let _ = writeln!(text, "   More: {}", release.details);
            }
        }
        if update.is_blocked() {
            let why = if device.problems.is_empty() {
                "fwupd holds it back".to_string()
            } else {
                device.problems.join("; ")
            };
            let _ = writeln!(
                text,
                "   {} {why}",
                "Cannot be installed now:".yellow()
            );
        }
        text
    }

    /// What to know before `update` is installed on `host`.
    fn describe_warnings(update: &Update, host: &Host) -> String {
        let mut text = String::new();
        for warning in update.warnings(host) {
            let sentence = warning.to_string();
            let _ = if warning.is_serious() {
                writeln!(text, "   {} {}", "!".yellow().bold(), sentence.bold())
            } else {
                writeln!(text, "   - {sentence}")
            };
        }
        text
    }

    /// The updates among `all` for the device called `wanted`.
    ///
    /// # Errors
    ///
    /// Returns an error if no device or more than one is called that.
    fn pick(
        all: Vec<Update>,
        devices: &[Device],
        wanted: &str
    ) -> Result<Vec<Update>> {
        let called: Vec<&Device> =
            devices.iter().filter(|d| d.is_called(wanted)).collect();
        let exact: Vec<&Device> = called
            .iter()
            .copied()
            .filter(|d| {
                d.id.eq_ignore_ascii_case(wanted)
                    || d.name.eq_ignore_ascii_case(wanted)
            })
            .collect();
        let device = match (exact.as_slice(), called.as_slice()) {
            ([device], _) | ([], [device]) => *device,
            ([], []) => {
                return Err(Code::NotFound.mark(anyhow!(
                    "No device is called '{wanted}'. 'zoi system firmware \
                     list' shows them."
                )));
            }
            _ => {
                let names: Vec<String> = called
                    .iter()
                    .map(|d| format!("  {}  {}", d.id, d.name))
                    .collect();
                return Err(anyhow!(
                    "'{wanted}' can be one of several devices; name it by its \
                     ID:\n{}",
                    names.join("\n")
                ));
            }
        };
        Ok(all
            .into_iter()
            .filter(|u| u.device.id == device.id)
            .collect())
    }

    /// `zoi system firmware update`.
    fn update(
        fwupd: &Fwupd,
        wanted: Option<&str>,
        json: bool,
        yes: bool
    ) -> Result<()> {
        if json && !yes {
            return Err(anyhow!(
                "With --json nobody is asked, so it needs --yes (-y). 'zoi \
                 system firmware check --json' shows what there is."
            ));
        }
        refresh(fwupd, json)?;
        let host = fwupd.host().map_err(|e| explain(&e))?;
        let mut found = fwupd.updates().map_err(|e| explain(&e))?;
        warn_unchecked(&found);
        if let Some(wanted) = wanted {
            let devices = fwupd.devices().map_err(|e| explain(&e))?;
            found.updates = pick(found.updates, &devices, wanted)?;
        }
        let (blocked, ready): (Vec<Update>, Vec<Update>) =
            found.updates.into_iter().partition(Update::is_blocked);
        if !json {
            for update in &blocked {
                println!("{}", describe(update, &[]));
            }
            for update in &ready {
                let release = update.release().map(std::slice::from_ref);
                println!(
                    "{}{}",
                    describe(update, release.unwrap_or_default()),
                    describe_warnings(update, &host)
                );
            }
        }
        if ready.is_empty() {
            // Asked for by name, it is a failure that it cannot be done.
            if wanted.is_some() && !blocked.is_empty() {
                return Err(anyhow!("The update cannot be installed now."));
            }
            if json {
                return print_json(&results_json(&[], &blocked, &host));
            }
            println!(
                "{}",
                if blocked.is_empty() {
                    "There are no firmware updates."
                } else {
                    "No firmware update can be installed now."
                }
            );
            return Ok(());
        }
        let question = match ready.len() {
            1 => "Install this firmware update?".to_string(),
            n => format!("Install these {n} firmware updates?")
        };
        if !crate::utils::confirm_command(&question, yes)? {
            println!("Nothing was changed.");
            return Ok(());
        }
        let results = install(fwupd, ready, json);
        if json {
            print_json(&results_json(&results, &blocked, &host))?;
        }
        finish(&results, json)
    }

    /// An update and what came of it.
    type Installed = (Update, std::result::Result<Outcome, FirmwareError>);

    /// Installs `updates` one after the other, which the user agreed to.
    fn install(
        fwupd: &Fwupd,
        updates: Vec<Update>,
        json: bool
    ) -> Vec<Installed> {
        // Ctrl+C stops a download and what comes after it, and the computer
        // is kept from sleeping and shutting down.
        let _interrupts = crate::interrupt::start_change();
        let _password = PasswordPrompt::start();
        let mut results: Vec<Installed> = Vec::new();
        for update in updates {
            let name = &update.device.name;
            if !json {
                println!(
                    "\n{} Updating the firmware of {}...",
                    "::".bold().blue(),
                    name.cyan()
                );
            }
            let progress = Progress::new(json);
            let result = fwupd.install(&update, &progress);
            progress.clear();
            match &result {
                Ok(_) if json => {}
                Ok(Outcome::Installed(Finish::Nothing)) => {
                    println!("{} {name} is updated.", "Success:".green());
                }
                Ok(Outcome::Installed(_)) => println!(
                    "{} The update of {name} is ready, and is finished by a \
                     restart.",
                    "Success:".green()
                ),
                Ok(Outcome::AlreadyDone) => {
                    println!("{name} has no update any more.");
                }
                Err(e) => {
                    eprintln!("{}: {name}: {e}", "Error".red().bold());
                }
            }
            // The next one would be refused or stopped like this one.
            let ends = matches!(
                result,
                Err(FirmwareError::Refused(_)
                    | FirmwareError::Stopped
                    | FirmwareError::NoFwupd
                    | FirmwareError::NotRunning(_))
            );
            results.push((update, result));
            if ends || zoi_core::process::stop_requested() {
                break;
            }
        }
        results
    }

    /// What finishes all of `results`.
    fn finishes(results: &[Installed]) -> Finish {
        results
            .iter()
            .filter_map(|(_, result)| match result {
                Ok(Outcome::Installed(finish)) => Some(*finish),
                _ => None
            })
            .max()
            .unwrap_or_default()
    }

    /// `results` for a program, with the updates that were `blocked`.
    fn results_json(
        results: &[Installed],
        blocked: &[Update],
        host: &Host
    ) -> Value {
        let finish = finishes(results);
        let results: Vec<Value> = results
            .iter()
            .map(|(update, result)| {
                let (outcome, finish, error) = match result {
                    Ok(Outcome::Installed(finish)) => {
                        ("installed", *finish, None)
                    }
                    Ok(Outcome::AlreadyDone) => {
                        ("already-done", Finish::Nothing, None)
                    }
                    Err(e) => ("failed", Finish::Nothing, Some(e.to_string()))
                };
                json!({
                    "device": update.device.name,
                    "device_id": update.device.id,
                    "from": update.device.version,
                    "to": update.release().map(|r| &r.version),
                    "outcome": outcome,
                    "finish": finish,
                    "error": error
                })
            })
            .collect();
        json!({
            "results": results,
            "blocked": blocked
                .iter()
                .map(|u| update_json(u, host))
                .collect::<Vec<_>>(),
            "finish": finish
        })
    }

    /// Says what is left to do after `results`.
    ///
    /// # Errors
    ///
    /// Returns an error if one of them failed.
    fn finish(results: &[Installed], json: bool) -> Result<()> {
        let needed = finishes(results);
        if !json && needed != Finish::Nothing {
            println!(
                "\n{} {}",
                "::".bold().yellow(),
                if needed == Finish::ShutDown {
                    "Shut the computer down and start it again to finish the \
                     update."
                } else {
                    "Restart the computer to finish the update."
                }
            );
            println!(
                "   It can take some minutes. Leave the power plugged in and \
                 do not switch it off."
            );
            if results.iter().any(|(update, result)| {
                result.is_ok() && update.device.is_measured()
            }) {
                println!(
                    "   A disk that the TPM unlocks asks for its passphrase \
                     or recovery key then."
                );
            }
        }
        let (names, errors): (Vec<&str>, Vec<&FirmwareError>) = results
            .iter()
            .filter_map(|(update, result)| {
                Some((update.device.name.as_str(), result.as_ref().err()?))
            })
            .unzip();
        // Each reason was shown when it happened.
        errors.last().map_or(Ok(()), |error| {
            Err(explain_as(
                error,
                &format!("Firmware not updated: {}.", names.join(", "))
            ))
        })
    }

    /// `zoi system firmware history`.
    fn history(fwupd: &Fwupd, json: bool) -> Result<()> {
        let past = fwupd.history().map_err(|e| explain(&e))?;
        if json {
            return print_json(&json!({ "history": past }));
        }
        print!("{}", describe_history(&past));
        Ok(())
    }

    /// What `history` shows for `past`.
    fn describe_history(past: &[Past]) -> String {
        if past.is_empty() {
            return "No firmware was updated through fwupd yet.\n".to_string();
        }
        let mut text = String::new();
        for update in past {
            let date = day(update.time);
            let _ = writeln!(
                text,
                "{:<11}{} {}: {}",
                if date.is_empty() { "unknown" } else { &date },
                update.device.cyan(),
                versions(&update.from, &update.to),
                update.state
            );
            if !update.error.is_empty() && update.state != State::Success {
                let _ = writeln!(text, "{:<11}{}", "", update.error);
            }
        }
        text
    }

    /// Shows what is done in the terminal.
    struct Progress {
        /// Whether the output is for a program, which gets none of this.
        quiet: bool,
        /// The bar, while there is one.
        bar: RefCell<Option<ProgressBar>>
    }

    impl Progress {
        /// One without a bar yet.
        fn new(quiet: bool) -> Self {
            Self {
                quiet,
                bar: RefCell::new(None)
            }
        }

        /// Shows `done` of `total` with `text`; no bar for a `total` of 0.
        fn show(&self, text: &str, done: u64, total: u64, bytes: bool) {
            if self.quiet {
                return;
            }
            let mut bar = self.bar.borrow_mut();
            let bar = bar.get_or_insert_with(|| ProgressBar::new(0));
            let template = match (total, bytes) {
                (0, _) => "{spinner:.green} {msg}",
                (_, true) => {
                    "{spinner:.green} {msg:30.cyan.bold} [{bar:40.cyan/blue}] \
                     {bytes}/{total_bytes}"
                }
                (_, false) => {
                    "{spinner:.green} {msg:30.cyan.bold} [{bar:40.cyan/blue}] \
                     {percent}%"
                }
            };
            if let Ok(style) = ProgressStyle::with_template(template) {
                bar.set_style(style.progress_chars("=>-"));
            }
            bar.set_length(total);
            bar.set_position(done);
            bar.set_message(text.to_string());
        }

        /// Takes the bar away.
        fn clear(&self) {
            if let Some(bar) = self.bar.borrow_mut().take() {
                bar.finish_and_clear();
            }
        }
    }

    impl Observer for Progress {
        fn step(&self, step: Step) {
            match step {
                Step::Refreshing(server) => {
                    self.show(
                        &format!("Fetching the updates of {server}"),
                        0,
                        0,
                        true
                    );
                }
                Step::Downloading { done, total } => {
                    self.show("Downloading", done, total, true);
                }
                // Out of the way of the question for the password.
                Step::Authorising => self.clear(),
                Step::Installing { action, percent } => match percent {
                    Some(percent) => {
                        self.show(action, percent.into(), 100, false);
                    }
                    None => self.show(action, 0, 0, false)
                },
                Step::Ask(text) => {
                    self.clear();
                    eprintln!("{} {text}", "Now:".yellow().bold());
                }
            }
        }

        fn stopped(&self) -> bool {
            zoi_core::process::stop_requested()
        }
    }

    /// Asks for the password in the terminal where no window can (over SSH,
    /// or without a desktop): polkit's own program for that.
    struct PasswordPrompt(Option<Child>);

    impl PasswordPrompt {
        /// Starts it, unless nobody is asked anyway.
        fn start() -> Self {
            if zoi_core::utils::is_effective_root()
                || !std::io::stdin().is_terminal()
            {
                return Self(None);
            }
            // As its fallback it leaves the question to the desktop's window
            // if there is one. It asks on the terminal itself, so its output
            // is free to say when it is ready: by closing it.
            let child = Command::new("pkttyagent")
                .args(["--notify-fd", "1", "--fallback"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            let Ok(mut child) = child else {
                return Self(None);
            };
            if let Some(mut ready) = child.stdout.take() {
                let _ = ready.read(&mut [0]);
            }
            Self(Some(child))
        }
    }

    impl Drop for PasswordPrompt {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                // It gives the terminal back as it was.
                let pid = nix::unistd::Pid::from_raw(child.id() as i32);
                let _ = nix::sys::signal::kill(
                    pid,
                    nix::sys::signal::Signal::SIGTERM
                );
                let _ = child.wait();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The system's firmware, as fwupd's library gives it.
        fn bios() -> Update {
            Update {
                device: Device {
                    id: "a45df35ac0e948ee180fe216a5f703f32dda163f".to_string(),
                    name: "System Firmware".to_string(),
                    version: "1.2.3".to_string(),
                    plugin: "uefi_capsule".to_string(),
                    updatable: true,
                    supported: true,
                    // internal, updatable, needs-reboot
                    flags: 1 | 1 << 1 | 1 << 8,
                    ..Device::default()
                },
                releases: vec![
                    Release {
                        version: "1.4.0".to_string(),
                        notes: "Fixes a hang.\n\n- One".to_string(),
                        fixes: vec!["CVE-2026-0001".to_string()],
                        urgency: Urgency::High,
                        ..Release::default()
                    },
                    Release {
                        version: "1.3.0".to_string(),
                        ..Release::default()
                    },
                ]
            }
        }

        /// `text` without colours.
        fn plain(text: &str) -> String {
            let mut plain = String::new();
            let mut rest = text;
            while let Some((before, after)) = rest.split_once('\u{1b}') {
                plain.push_str(before);
                rest = after.split_once('m').map_or("", |(_, rest)| rest);
            }
            plain + rest
        }

        #[test]
        fn an_update_shows_its_notes_and_warnings() {
            let update = bios();
            assert_eq!(
                plain(&describe(&update, &update.releases)),
                ":: System Firmware 1.2.3 -> 1.4.0\n   Version 1.4.0, urgency \
                 high\n   Fixes CVE-2026-0001\n     Fixes a hang.\n\n     - \
                 One\n   Version 1.3.0\n     Its maker does not say what is \
                 new.\n"
            );
            let warnings = plain(&describe_warnings(&update, &Host::default()));
            assert!(warnings.contains("   ! This changes what the TPM"));
            assert!(warnings.contains("recovery key"), "{warnings}");
            assert!(warnings.contains("   - The computer has to be restarted"));
        }

        #[test]
        fn a_blocked_update_says_why() {
            let mut update = bios();
            update.device.problem_flags = 1 << 4;
            update.device.problems =
                vec!["the power has to be plugged in".to_string()];
            assert!(plain(&describe(&update, &[])).ends_with(
                "Cannot be installed now: the power has to be plugged in\n"
            ));
        }

        #[test]
        fn a_device_is_picked_by_its_name() {
            let device = |id: &str, name: &str| Device {
                id: id.repeat(40),
                name: name.to_string(),
                ..Device::default()
            };
            let mut update = bios();
            update.device = device("a", "Dock");
            let devices = [
                device("a", "Dock"),
                device("b", "Dock Display"),
                device("c", "Mouse")
            ];
            let pick = |wanted| pick(vec![update.clone()], &devices, wanted);
            assert_eq!(pick("dock").expect("the dock").len(), 1);
            assert_eq!(pick("aaaa").expect("the dock").len(), 1);
            assert_eq!(pick("mouse").expect("no update"), []);
            let several = pick("doc").expect_err("two").to_string();
            assert!(several.contains("Dock Display"), "{several}");
            assert!(pick("printer").is_err());
        }

        #[test]
        fn without_fwupd_it_says_how_to_install_it() {
            let nowhere = Fwupd::on_bus("unix:path=/nonexistent".to_string());
            for command in [
                FirmwareSubcommands::List { json: false },
                FirmwareSubcommands::Check { json: true },
                FirmwareSubcommands::Update {
                    device: None,
                    json: false
                },
                FirmwareSubcommands::History { json: false }
            ] {
                let error = run_with(&nowhere, &command, true)
                    .expect_err("no fwupd")
                    .to_string();
                assert!(error.contains("not installed"), "{error}");
                assert!(error.contains("\nInstall "), "{error}");
            }
        }

        #[test]
        fn programs_cannot_install_by_accident() {
            let nowhere = Fwupd::on_bus("unix:path=/nonexistent".to_string());
            let command = FirmwareSubcommands::Update {
                device: None,
                json: true
            };
            let error = run_with(&nowhere, &command, false)
                .expect_err("not agreed to")
                .to_string();
            assert!(error.contains("--yes"), "{error}");
        }

        #[test]
        fn results_say_what_is_left_to_do() {
            let results = [
                (bios(), Ok(Outcome::Installed(Finish::Restart))),
                (bios(), Ok(Outcome::Installed(Finish::Nothing))),
                (bios(), Err(FirmwareError::Refused("no".to_string())))
            ];
            let json = results_json(&results, &[], &Host::default());
            assert_eq!(json.get("finish"), Some(&json!("restart")));
            let outcomes: Vec<_> = json
                .get("results")
                .and_then(Value::as_array)
                .expect("the results")
                .iter()
                .filter_map(|r| r.get("outcome")?.as_str())
                .collect();
            assert_eq!(outcomes, ["installed", "installed", "failed"]);
            let error = finish(&results, true).expect_err("one failed");
            assert_eq!(Code::of(&error), Some(Code::Permission));
        }

        #[test]
        fn zoi_update_only_mentions_what_there_is() {
            assert_eq!(mention(0), None);
            let one = mention(1).expect("one");
            assert!(one.contains("for 1 device, which"), "{one}");
            assert!(one.ends_with("zoi system firmware check"), "{one}");
        }

        #[test]
        fn the_history_says_how_it_went() {
            assert!(describe_history(&[]).starts_with("No firmware"));
            let text = plain(&describe_history(&[Past {
                device: "Dock".to_string(),
                device_id: String::new(),
                from: "1.0".to_string(),
                to: "1.1".to_string(),
                state: State::Failed,
                error: "it broke".to_string(),
                time: 0
            }]));
            assert_eq!(
                text,
                "unknown    Dock 1.0 -> 1.1: failed\n           it broke\n"
            );
        }
    }
}
