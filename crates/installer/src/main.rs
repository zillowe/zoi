//! `zoios-installer`: install a `ZoiOS` distribution from its live
//! system.

#[macro_use]
extern crate zoi_core;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Result, anyhow};
use clap::Parser;
use colored::Colorize;
use zoios_installer::config::{
    After, CREDS_KEY_ENV, Credentials, DiskConfig, InstallConfig, read_config,
    read_credentials
};
use zoios_installer::distro::Distro;
use zoios_installer::install::{self, Options};
use zoios_installer::review::{self, Machine, Severity};
use zoios_installer::run::{LOG_DIR, Runner};
use zoios_installer::security::{self, SecurityCheck, Vantage};
use zoios_installer::tui::{self, AfterInstall, Outcome};
use zoios_installer::{answers, disk, hardware};

/// Install a `ZoiOS` distribution, guided or from a saved configuration.
#[derive(Parser, Debug)]
#[command(name = "zoios-installer", version, about, long_about = None)]
struct Args {
    /// A configuration to start from (zoios-install.json), a path or URL
    #[arg(long, value_name = "FILE|URL")]
    config: Option<String>,

    /// Credentials to start from (zoios-credentials.json), a path or URL
    #[arg(long, value_name = "FILE|URL")]
    creds: Option<String>,

    /// The password of an encrypted --creds file (default:
    /// `$ZOIOS_CREDS_DECRYPTION_KEY`, else asked)
    #[arg(long, value_name = "PASSWORD")]
    creds_decryption_key: Option<String>,

    /// Do not look for answers in the boot options (zoios.config=,
    /// zoios.creds=, zoios.silent) or on a volume labelled ZOIOS-CFG
    #[arg(long, conflicts_with = "config")]
    no_answers: bool,

    /// Update this installer first, from an offline package set (a folder,
    /// or LABEL=<volume label>[/<folder>])
    #[arg(long, value_name = "FOLDER")]
    updates: Option<String>,

    /// Install the --config and --creds without asking anything (then
    /// restart or turn off, when the configuration says so with "after")
    #[arg(long, requires = "config")]
    silent: bool,

    /// Check the --config and --creds, show what they install, and exit: 0
    /// when nothing is wrong with them, 1 otherwise. Nothing is installed,
    /// and this machine's own disks are not looked at
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = ["silent", "dry_run"]
    )]
    check: bool,

    /// With --check: the machine to install starts with BIOS, not UEFI
    #[arg(long, requires = "check")]
    bios: bool,

    /// Show every step of the installation without changing anything
    #[arg(long)]
    dry_run: bool,

    /// Start with every choice instead of the simple installation, with
    /// those most installations do not need
    #[arg(long)]
    advanced: bool,

    /// The distribution definition to use (default:
    /// /etc/zoios-installer/distro.yaml, else
    /// /usr/share/zoios-installer/distro.yaml)
    #[arg(long, value_name = "FILE")]
    distro: Option<PathBuf>,

    /// Where the new system is mounted while installing
    #[arg(long, value_name = "DIR", default_value = "/mnt")]
    target: PathBuf,

    /// The zoi binary to run (default: $ZOI, or zoi from PATH)
    #[arg(long, value_name = "PATH")]
    zoi: Option<String>,

    /// Where "Save configuration" writes by default
    #[arg(long, value_name = "DIR")]
    save_dir: Option<PathBuf>,

    /// List the disks an installation can go to, and exit
    #[arg(long)]
    list_disks: bool
}

/// Checks `config` and `credentials` without the machine they are for
/// (`--check`): prints what they install and what is wrong.
fn check(
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    uefi: bool,
    zoi: &str
) -> Result<()> {
    let mut problems = config.problems(credentials, distro, uefi);
    problems.extend(unseen_recovery_key(config));
    // A size given is known without the machine's memory.
    if config.swap_size_gib.is_some()
        && let Some(disk) = config.disk.as_ref().and_then(DiskConfig::layout)
    {
        problems.extend(
            zoios_installer::disk_checks::swap_room_whole_disk(
                disk,
                config.swap_file_gib(0).unwrap_or(0)
            )
            .map(|finding| finding.text)
        );
    }
    let security = security::check(
        distro,
        config,
        credentials,
        &Options {
            target: PathBuf::from("/mnt"),
            zoi: zoi.to_string(),
            uefi,
            secure_boot: Machine::default().secure_boot,
            security: None
        },
        Vantage::Elsewhere
    );
    let machine = Machine {
        uefi,
        memory_kib: hardware::memory_kib(),
        security: Some(security),
        ..Machine::default()
    }
    .with_unknown_settings(config)
    .with_unknown_services(config, distro, zoi);
    println!(
        "{}\n",
        review::review(config, credentials, distro, &machine).text()
    );
    // This machine need not be of the distribution installed.
    let warnings = machine.unknown_settings.iter().cloned().chain(
        review::credential_findings(config, credentials)
            .into_iter()
            .chain(review::service_findings(&machine))
            .chain(review::left_out_findings(&machine))
            .map(|finding| finding.text)
    );
    for warning in warnings {
        eprintln!("{} {warning}", "Warning:".yellow().bold());
    }
    if problems.is_empty() {
        println!("Nothing is wrong with the configuration.");
        return Ok(());
    }
    Err(anyhow!(
        "the configuration cannot be installed:\n  {}",
        problems.join("\n  ")
    ))
}

/// What is wrong when `config` has the computer restart or turn off by
/// itself, and with it the only sight of the recovery key.
fn unseen_recovery_key(config: &InstallConfig) -> Option<String> {
    (config.after.is_some() && config.recovery_key && config.encrypts()).then(
        || {
            "the recovery key is shown once, when the installation is done, \
             and \"after\" ends that: leave one of them out, or use \
             recovery_key_certificate alone"
                .to_string()
        }
    )
}

/// Before a silent installation: checks the machine, prints what will be
/// done, and counts down so it can still be stopped (not in a dry run).
/// Returns the known security problems of what is installed.
fn silent_checks(
    args: &Args,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    uefi: bool,
    zoi: &str
) -> Result<SecurityCheck> {
    if let Some(problem) = unseen_recovery_key(config) {
        return Err(anyhow!(problem));
    }
    // Now, not when the countdown to erasing the disk is over.
    let problems = config.problems(credentials, distro, uefi);
    if !problems.is_empty() {
        return Err(anyhow!(
            "the configuration is not complete; no disk was changed:\n  {}",
            problems.join("\n  ")
        ));
    }
    let mut machine = Machine::detect(uefi, &args.target)
        .with_disk_details(config)
        .with_unknown_services(config, distro, zoi);
    println!("Checking the packages for known security problems...");
    let security = security::check(
        distro,
        config,
        credentials,
        &Options {
            target: args.target.clone(),
            zoi: zoi.to_string(),
            uefi,
            secure_boot: machine.secure_boot,
            security: None
        },
        place(args)
    );
    machine.security = Some(security.clone());
    let mut findings = review::preflight(config, &machine);
    findings.extend(review::credential_findings(config, credentials));
    println!(
        "{}\n",
        review::review(config, credentials, distro, &machine).text()
    );
    for finding in &findings {
        let label = match finding.severity {
            Severity::Error if !args.dry_run => "Error:".red().bold(),
            _ => "Warning:".yellow().bold()
        };
        eprintln!("{label} {}", finding.text);
    }
    if args.dry_run {
        return Ok(security);
    }
    if review::has_errors(&findings) {
        return Err(anyhow!(
            "this machine cannot be installed to as configured"
        ));
    }
    let what = match &config.disk {
        Some(DiskConfig::WholeDisk(d)) => format!("Erasing {}", d.device),
        Some(DiskConfig::Beside(d)) if d.shrink.is_some() => {
            format!("Shrinking a partition of {}", d.device)
        }
        Some(DiskConfig::Beside(d)) => {
            format!("Adding partitions to {}", d.device)
        }
        Some(DiskConfig::Manual(m)) if m.keep_home => {
            format!("Replacing the system on {}", m.device)
        }
        Some(DiskConfig::Manual(m)) => {
            format!("Formatting partitions of {}", m.device)
        }
        _ => "Installing".to_string()
    };
    for left in (1..=review::COUNTDOWN_SECS).rev() {
        print!("\r{what} in {left} s; Ctrl-C to stop. ");
        let _ = std::io::stdout().flush();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    println!();
    Ok(security)
}

/// What the packages to install are looked at from: without root nothing
/// can be installed, or synced for the system.
fn place(args: &Args) -> Vantage {
    if args.dry_run || !zoi_core::utils::is_effective_root() {
        Vantage::DryRun
    } else {
        Vantage::Target
    }
}

/// How to finish by hand, after a silent installation or "Exit".
fn print_next_steps(target: &Path) {
    let target = target.display();
    println!(
        "\n  Change anything inside it first: zoi system distro chroot \
         {target}\n  Then unmount it and restart:      umount -R {target} && \
         reboot"
    );
}

/// Unmounts the new system at `target`, so everything is written, and
/// restarts or turns off (`finish`, a verb of `systemctl`). `false` when it
/// cannot be unmounted. systemd closes the LUKS volumes on the way down.
fn unmount_and(finish: &str, target: &str) -> Result<bool> {
    let unmounted = Command::new("umount")
        .args(["-R", target])
        .status()
        .is_ok_and(|s| s.success());
    if !unmounted {
        eprintln!(
            "{} could not unmount {target}; see what still uses it (fuser -vm \
             {target})",
            "Error:".red()
        );
        return Ok(false);
    }
    let status = Command::new("systemctl").arg(finish).status()?;
    if status.success() {
        Ok(true)
    } else {
        Err(anyhow!("systemctl {finish} failed ({status})"))
    }
}

/// Ends an installation nobody watches as its configuration says.
fn after_silent(after: Option<After>, target: &Path) -> Result<()> {
    let Some(after) = after else {
        print_next_steps(target);
        return Ok(());
    };
    if unmount_and(after.verb(), &target.to_string_lossy())? {
        Ok(())
    } else {
        Err(anyhow!(
            "the system is installed, but the computer was left running"
        ))
    }
}

/// Asks what to do after the installation, with its `warnings`, and does it.
fn after_install(
    distro: &Distro,
    zoi: &str,
    target: &Path,
    warnings: &[String]
) -> Result<()> {
    let target_str = target.to_string_lossy().into_owned();
    loop {
        let choice = tui::after_install(&distro.name, warnings)?;
        let finish = match choice {
            AfterInstall::Chroot => {
                println!(
                    "A shell in {}; leave it with exit to come back.",
                    distro.name
                );
                let status = Command::new(zoi)
                    .args(["system", "distro", "chroot", &target_str])
                    .status();
                if let Err(e) = status {
                    eprintln!("{} could not start {zoi}: {e}", "Error:".red());
                }
                continue;
            }
            AfterInstall::Exit => {
                print_next_steps(target);
                return Ok(());
            }
            AfterInstall::Reboot => "reboot",
            AfterInstall::PowerOff => "poweroff"
        };
        if unmount_and(finish, &target_str)? {
            return Ok(());
        }
    }
}

/// Loads the extra drivers `config` or the boot options name, or those on
/// a labelled USB stick once that is confirmed.
fn load_drivers(args: &Args, config: &mut InstallConfig) -> Result<()> {
    use zoios_installer::drivers;
    if config.drivers.is_none() {
        config.drivers = answers::BootOptions::running().drivers;
    }
    if args.dry_run {
        return Ok(());
    }
    if config.drivers.is_none() && !args.silent {
        let Some(found) = drivers::detect() else {
            return Ok(());
        };
        if !tui::ask(&format!(
            "There is a volume labelled {} with drivers. Load them, and copy \
             them into the new system?",
            drivers::LABEL
        ))? {
            return Ok(());
        }
        config.drivers = Some(found);
    }
    let Some(spec) = &config.drivers else {
        return Ok(());
    };
    match drivers::load(&mut Runner::new(false, None), spec) {
        Err(e) if args.silent => Err(e),
        Err(e) => {
            config.drivers = None;
            tui::tell("Extra drivers", &format!("{e:#}"))
        }
        Ok(()) => Ok(())
    }
}

/// Shows that the installation stopped with `error`, and closes what it
/// opened when the user wants to try again: whether they do.
fn try_again(
    runner: &mut Runner,
    error: &anyhow::Error,
    target: &Path
) -> bool {
    let Some(log) = runner.log_path().map(Path::to_path_buf) else {
        return false;
    };
    let mut opened = runner.opened();
    let mut text = format!("{error:#}");
    loop {
        match tui::installation_stopped(&text, &log, target) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(shown) => {
                eprintln!("{} {shown:#}", "Warning:".yellow());
                return false;
            }
        }
        match opened.close(runner) {
            Ok(()) => return true,
            Err(e) => {
                text = format!(
                    "The disks could not be closed: {e:#}\n\nThe installation \
                     had stopped: {error:#}"
                );
            }
        }
    }
}

/// Runs the installer.
fn run(mut args: Args) -> Result<()> {
    let zoi = args
        .zoi
        .clone()
        .or_else(|| std::env::var("ZOI").ok())
        .unwrap_or_else(|| "zoi".to_string());
    if args.list_disks {
        for disk in disk::list_disks()? {
            println!("{}", disk.describe());
        }
        return Ok(());
    }
    // Before anything else: nothing can be installed without it.
    let (distro, source) = Distro::load(args.distro.as_deref())?;
    if !args.dry_run && !args.check {
        zoios_installer::updates::apply(args.updates.as_deref(), &zoi)?;
    }
    if args.config.is_none()
        && !args.no_answers
        && let Some(found) = answers::find()
    {
        let text = format!(
            "The answers are filled in from {}: {}",
            found.origin, found.config
        );
        if found.silent {
            println!("{text}");
        } else {
            tui::tell("Answers found", &text)?;
        }
        args.config = Some(found.config);
        args.creds = args.creds.or(found.creds);
        args.silent = found.silent;
    }
    let args = &args;
    let mut config = match &args.config {
        Some(source) => read_config(source, &distro)?,
        None => InstallConfig::defaults(&distro)
    };
    let mut credentials = match &args.creds {
        Some(source) => {
            let key = args
                .creds_decryption_key
                .clone()
                .or_else(|| std::env::var(CREDS_KEY_ENV).ok());
            read_credentials(source, key.as_deref(), &mut |again| {
                if args.silent || args.check {
                    return Err(anyhow!(
                        "{source} is encrypted, and nobody is asked for its \
                         password: give it with ${CREDS_KEY_ENV} or \
                         --creds-decryption-key"
                    ));
                }
                tui::ask_secret(
                    "Credentials file password",
                    &format!(
                        "{}{source} is encrypted. Type the password it was \
                         saved with.",
                        if again { "Wrong password. " } else { "" }
                    )
                )
            })?
        }
        None => Credentials::default()
    };
    if !config.distro.is_empty() && config.distro != distro.id {
        eprintln!(
            "{} This configuration was made for '{}', not {} ('{}').",
            "Warning:".yellow(),
            config.distro,
            distro.name,
            distro.id
        );
    }
    if args.check {
        return check(&distro, &config, &credentials, !args.bios, &zoi);
    }
    let uefi = hardware::uefi();
    // Before the disks are looked at.
    load_drivers(args, &mut config)?;
    if !args.dry_run
        && let Err(e) = zoios_installer::netdisk::attach(
            &mut Runner::new(false, None),
            &config.network_disks,
            config.iscsi_initiator.as_deref(),
            credentials.network_disk_password.as_deref()
        )
    {
        if args.silent {
            return Err(e);
        }
        tui::tell("Network disks", &format!("{e:#}"))?;
    }
    // Once all disks are there.
    zoios_installer::diskname::find(&mut config);
    while attempt(
        args,
        &distro,
        Some(&source),
        &mut config,
        &mut credentials,
        uefi,
        &zoi
    )? {}
    Ok(())
}

/// Asks what `config` and `credentials` leave open, and installs that:
/// whether to start again from the menu, after an installation that stopped.
fn attempt(
    args: &Args,
    distro: &Distro,
    definition: Option<&Path>,
    config: &mut InstallConfig,
    credentials: &mut Credentials,
    uefi: bool,
    zoi: &str
) -> Result<bool> {
    let security = if args.silent {
        Some(silent_checks(args, distro, config, credentials, uefi, zoi)?)
    } else {
        let save_dir = args
            .save_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        match tui::guided(
            distro,
            config,
            credentials,
            uefi,
            args.advanced,
            save_dir,
            args.target.clone(),
            zoi.to_string(),
            place(args)
        )? {
            Outcome::Install(security) => security,
            Outcome::Abort => {
                println!("Nothing was installed.");
                return Ok(false);
            }
        }
    };

    let log_dir = if zoi_core::utils::is_effective_root() && !args.dry_run {
        PathBuf::from(LOG_DIR)
    } else {
        std::env::temp_dir().join("zoios-installer")
    };
    let mut runner = Runner::new(args.dry_run, Some(&log_dir));
    if let Some(path) = definition {
        runner.log(&format!("distribution definition: {}", path.display()));
    }
    let result = install::install(
        &mut runner,
        distro,
        config,
        credentials,
        &Options {
            target: args.target.clone(),
            zoi: zoi.to_string(),
            uefi,
            secure_boot: zoi_system::secure_boot::firmware_state(),
            security
        }
    );
    let log = runner
        .log_path()
        .map_or_else(String::new, |p| format!(" The log is {}.", p.display()));
    match result {
        Ok(_) if args.dry_run => {
            println!(
                "\nThat is what an installation would do; nothing was \
                 changed.{log}"
            );
            Ok(false)
        }
        Ok(recovery_key) => {
            println!(
                "\n{} {} is installed.{log}",
                "Done:".green().bold(),
                distro.name
            );
            for warning in runner.warnings() {
                eprintln!("{} {warning}", "Warning:".yellow().bold());
            }
            if let Some(key) = recovery_key {
                if args.silent {
                    println!(
                        "\n{} It opens the encrypted disks when the \
                         passphrase is lost. Keep it away from this computer; \
                         it is not shown again.\n\n  {key}",
                        "Recovery key:".yellow().bold()
                    );
                } else {
                    tui::show_recovery_key(&key)?;
                }
            }
            if args.silent {
                after_silent(config.after, &args.target)?;
            } else {
                after_install(distro, zoi, &args.target, runner.warnings())?;
            }
            Ok(false)
        }
        Err(e) => {
            if !args.silent
                && !args.dry_run
                && try_again(&mut runner, &e, &args.target)
            {
                return Ok(true);
            }
            let left = if runner.opened().is_empty() {
                ".".to_string()
            } else {
                format!(
                    "; {} is left mounted to look at.",
                    args.target.display()
                )
            };
            Err(anyhow!("{e:#}\n\nThe installation stopped{left}{log}"))
        }
    }
}

fn main() -> ExitCode {
    // The new system is for all its users, whatever the live system's umask.
    let _umask = zoi_core::umask::SystemUmask::hold();
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e:#}", "Error:".red().bold());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No program: the packages cannot be asked about.
    const NO_ZOI: &str = "/nonexistent/zoi";

    /// An answer file for a UEFI machine.
    fn answers(distro: &Distro) -> (InstallConfig, Credentials) {
        let mut config = InstallConfig::defaults(distro);
        config.disk = Some(DiskConfig::WholeDisk(
            zoios_installer::config::WholeDisk::plain("/dev/vda")
        ));
        config.bootloader = Some(config.default_bootloader(distro, true));
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            encryption_password: Some("secret".to_string()),
            ..Default::default()
        };
        (config, credentials)
    }

    /// The made-up distribution of the library's tests.
    fn example() -> Distro {
        Distro::parse(include_str!("../tests/data/distro.yaml"))
            .expect("the tests' definition parses")
    }

    #[test]
    fn the_arguments_are_consistent() {
        use clap::CommandFactory as _;

        Args::command().debug_assert();
        let read = |args: &[&str]| {
            let all =
                std::iter::once("zoios-installer").chain(args.iter().copied());
            Args::try_parse_from(all).is_ok()
        };
        assert!(read(&["--check", "--config", "a.json", "--bios"]));
        assert!(!read(&["--check"]), "it needs a configuration");
        assert!(!read(&["--check", "--config", "a.json", "--silent"]));
        assert!(!read(&["--bios"]));
    }

    #[test]
    fn checking_an_answer_file_tells_what_is_wrong() {
        let distro = example();
        let (mut config, credentials) = answers(&distro);
        check(&distro, &config, &credentials, true, NO_ZOI)
            .expect("nothing wrong");
        // systemd-boot needs UEFI.
        config.bootloader = Some(zoios_installer::config::BootloaderConfig {
            kind: zoios_installer::config::Bootloader::SystemdBoot,
            removable: false,
            timeout: None,
            uki: false
        });
        assert!(check(&distro, &config, &credentials, false, NO_ZOI).is_err());
        let error =
            check(&distro, &config, &Credentials::default(), true, NO_ZOI)
                .expect_err("no administrator");
        assert!(error.to_string().contains("root password"), "{error}");
    }

    #[test]
    fn nothing_counts_down_for_an_incomplete_configuration() {
        let distro = example();
        let (config, _) = answers(&distro);
        let args = Args::try_parse_from([
            "zoios-installer",
            "--silent",
            "--config",
            "a.json"
        ])
        .expect("arguments");
        let error = silent_checks(
            &args,
            &distro,
            &config,
            &Credentials::default(),
            true,
            NO_ZOI
        )
        .expect_err("no administrator");
        let error = error.to_string();
        assert!(error.contains("root password"), "{error}");
        assert!(error.contains("no disk was changed"), "{error}");
    }

    #[test]
    fn a_recovery_key_is_not_shown_to_nobody() {
        let distro = example();
        let (mut config, credentials) = answers(&distro);
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.encrypt = true;
        }
        config.bootloader = Some(config.default_bootloader(&distro, true));
        config.recovery_key = true;
        assert_eq!(unseen_recovery_key(&config), None);
        config.after = Some(After::Reboot);
        assert!(unseen_recovery_key(&config).is_some());
        assert!(check(&distro, &config, &credentials, true, NO_ZOI).is_err());
        config.recovery_key = false;
        assert_eq!(unseen_recovery_key(&config), None);
    }
}
