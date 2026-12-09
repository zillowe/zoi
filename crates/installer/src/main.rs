//! `zoios-installer`: install a `ZoiOS` distribution (Parlex Linux unless
//! another is configured) from its live system.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, anyhow};
use clap::Parser;
use colored::Colorize;
use zoios_installer::config::{Credentials, InstallConfig, read_json};
use zoios_installer::distro::Distro;
use zoios_installer::install::{self, Options};
use zoios_installer::run::{LOG_DIR, Runner};
use zoios_installer::tui::{self, Outcome};
use zoios_installer::{disk, hardware};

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

    /// Install the --config and --creds without asking anything
    #[arg(long, requires = "config")]
    silent: bool,

    /// Show every step of the installation without changing anything
    #[arg(long)]
    dry_run: bool,

    /// Offer choices most installations do not need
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

/// Runs the installer.
fn run(args: &Args) -> Result<()> {
    if args.list_disks {
        for disk in disk::list_disks()? {
            println!("{}", disk.describe());
        }
        return Ok(());
    }
    let (distro, source) = Distro::load(args.distro.as_deref())?;
    let mut config = match &args.config {
        Some(source) => read_json::<InstallConfig>(source)?,
        None => InstallConfig::defaults(&distro)
    };
    let mut credentials = match &args.creds {
        Some(source) => read_json::<Credentials>(source)?,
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

    if !args.silent {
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
            save_dir
        )? {
            Outcome::Install => {}
            Outcome::Abort => {
                println!("Nothing was installed.");
                return Ok(());
            }
        }
    }

    let zoi = args
        .zoi
        .clone()
        .or_else(|| std::env::var("ZOI").ok())
        .unwrap_or_else(|| "zoi".to_string());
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
            zoi,
            uefi
        }
    );
    let log = runner
        .log_path()
        .map_or_else(String::new, |p| format!(" The log is {}.", p.display()));
    match result {
        Ok(()) if args.dry_run => {
            println!(
                "\nThat is what an installation would do; nothing was \
                 changed.{log}"
            );
            Ok(())
        }
        Ok(()) => {
            let target = args.target.display();
            println!(
                "\n{} {} is installed.{log}\n\n  Change anything inside it \
                 first: zoi system distro chroot {target}\n  Then unmount it \
                 and restart:      umount -R {target} && reboot",
                "Done:".green().bold(),
                distro.name
            );
            Ok(())
        }
        Err(e) => Err(anyhow!(
            "{e:#}\n\nThe installation stopped; {} is left mounted to look \
             at.{log}",
            args.target.display()
        ))
    }
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e:#}", "Error:".red().bold());
            ExitCode::FAILURE
        }
    }
}
