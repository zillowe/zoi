//! `zoios-installer`: install a `ZoiOS` distribution (Parlex Linux unless
//! another is configured) from its live system.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Result, anyhow};
use clap::Parser;
use colored::Colorize;
use zoios_installer::config::{
    CREDS_KEY_ENV, Credentials, DiskConfig, InstallConfig, read_credentials,
    read_json
};
use zoios_installer::distro::Distro;
use zoios_installer::install::{self, Options};
use zoios_installer::review::{self, Machine, Severity};
use zoios_installer::run::{LOG_DIR, Runner};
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

    /// Install the --config and --creds without asking anything
    #[arg(long, requires = "config")]
    silent: bool,

    /// Show every step of the installation without changing anything
    #[arg(long)]
    dry_run: bool,

    /// Start with every choice instead of the simple installation, with
    /// those most installations do not need
    #[arg(long)]
    advanced: bool,

    /// The distribution definition to use (default:
    /// /etc/zoios-installer/distro.yaml, /usr/share/zoios-installer/distro.
    /// yaml, or the built-in Parlex Linux)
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

/// Before a silent installation: checks the machine, prints what will be
/// done, and counts down so it can still be stopped (not in a dry run).
fn silent_checks(
    args: &Args,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    uefi: bool
) -> Result<()> {
    let machine = Machine::detect(uefi, &args.target).with_disk_details(config);
    let findings = review::preflight(config, &machine);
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
        return Ok(());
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
    Ok(())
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

/// Asks what to do after the installation, and does it.
fn after_install(distro: &Distro, zoi: &str, target: &Path) -> Result<()> {
    let target_str = target.to_string_lossy().into_owned();
    loop {
        let choice = tui::after_install(&distro.name)?;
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
        // Unmounted first, so everything is written; systemd closes the
        // LUKS volumes on the way down.
        let unmounted = Command::new("umount")
            .args(["-R", &target_str])
            .status()
            .is_ok_and(|s| s.success());
        if !unmounted {
            eprintln!(
                "{} could not unmount {target_str}; see what still uses it \
                 (fuser -vm {target_str})",
                "Error:".red()
            );
            continue;
        }
        let status = Command::new("systemctl").arg(finish).status()?;
        return if status.success() {
            Ok(())
        } else {
            Err(anyhow!("systemctl {finish} failed ({status})"))
        };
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

/// Runs the installer.
fn run(mut args: Args) -> Result<()> {
    let zoi = args
        .zoi
        .clone()
        .or_else(|| std::env::var("ZOI").ok())
        .unwrap_or_else(|| "zoi".to_string());
    if !args.dry_run {
        zoios_installer::updates::apply(args.updates.as_deref(), &zoi)?;
    }
    if args.list_disks {
        for disk in disk::list_disks()? {
            println!("{}", disk.describe());
        }
        return Ok(());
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
    let (distro, source) = Distro::load(args.distro.as_deref())?;
    let mut config = match &args.config {
        Some(source) => read_json::<InstallConfig>(source)?,
        None => InstallConfig::defaults(&distro)
    };
    let mut credentials = match &args.creds {
        Some(source) => {
            let key = args
                .creds_decryption_key
                .clone()
                .or_else(|| std::env::var(CREDS_KEY_ENV).ok());
            read_credentials(source, key.as_deref(), &mut |again| {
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

    if args.silent {
        silent_checks(args, &distro, &config, &credentials, uefi)?;
    } else {
        let save_dir = args
            .save_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        match tui::guided(
            &distro,
            &mut config,
            &mut credentials,
            uefi,
            args.advanced,
            save_dir,
            args.target.clone()
        )? {
            Outcome::Install => {}
            Outcome::Abort => {
                println!("Nothing was installed.");
                return Ok(());
            }
        }
    }

    let log_dir = if zoi_core::utils::is_effective_root() && !args.dry_run {
        PathBuf::from(LOG_DIR)
    } else {
        std::env::temp_dir().join("zoios-installer")
    };
    let mut runner = Runner::new(args.dry_run, Some(&log_dir));
    if let Some(path) = &source {
        runner.log(&format!("distribution definition: {}", path.display()));
    }
    let result = install::install(
        &mut runner,
        &distro,
        &config,
        &credentials,
        &Options {
            target: args.target.clone(),
            zoi: zoi.clone(),
            uefi,
            secure_boot: zoi_system::secure_boot::firmware_state()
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
            Ok(())
        }
        Ok(recovery_key) => {
            println!(
                "\n{} {} is installed.{log}",
                "Done:".green().bold(),
                distro.name
            );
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
                print_next_steps(&args.target);
                Ok(())
            } else {
                after_install(&distro, &zoi, &args.target)
            }
        }
        Err(e) => {
            if !args.silent
                && !args.dry_run
                && let Some(path) = runner.log_path()
                && let Err(shown) = tui::installation_stopped(
                    &format!("{e:#}"),
                    path,
                    &args.target
                )
            {
                eprintln!("{} {shown:#}", "Warning:".yellow());
            }
            Err(anyhow!(
                "{e:#}\n\nThe installation stopped; {} is left mounted to \
                 look at.{log}",
                args.target.display()
            ))
        }
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e:#}", "Error:".red().bold());
            ExitCode::FAILURE
        }
    }
}
