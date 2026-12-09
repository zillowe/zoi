//! Logic for the `service` command.
//!
//! This module provides commands for managing background services associated
//! with installed packages, allowing users to start, stop, enable, and monitor
//! them.

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::Colorize;
use comfy_table::Table;
use comfy_table::presets::UTF8_FULL;

use crate::pkg::service::{self, ServiceAction};

/// The root service management command.
#[derive(Parser, Debug)]
#[command(long_about = "Manages the background services of installed \
                        packages (their service{} block) through the \
                        system's service manager: systemd or OpenRC, \
                        launchd, or sc.exe. Start, stop and restart need a \
                        running manager; in a --root only enable and disable \
                        work.")]
pub struct ServiceCommand {
    /// The specific service subcommand to execute.
    #[command(subcommand)]
    pub command: ServiceCommands
}

/// Available service subcommands.
#[derive(Subcommand, Debug)]
pub enum ServiceCommands {
    /// Start a service
    Start {
        /// The name of the package whose service to start
        package: String
    },
    /// Stop a service
    Stop {
        /// The name of the package whose service to stop
        package: String
    },
    /// Restart a service
    Restart {
        /// The name of the package whose service to restart
        package: String
    },
    /// Show the status of a service
    Status {
        /// The name of the package whose service status to show
        package: String
    },
    /// Enable a service (start at boot)
    Enable {
        /// The name of the package whose service to enable
        package: String
    },
    /// Disable a service
    Disable {
        /// The name of the package whose service to disable
        package: String
    },
    /// List all packages that define a service and their current status
    #[command(alias = "ls")]
    List
}

/// Run the service management command.
///
/// # Errors
///
/// Returns an error if the service action fails.
pub fn run(args: ServiceCommand) -> Result<()> {
    match args.command {
        ServiceCommands::Start { package } => {
            println!("Starting service for package '{}'...", package.cyan());
            service::manage_service(&package, ServiceAction::Start)?;
            println!("{}", "Service started successfully.".green());
        }
        ServiceCommands::Stop { package } => {
            println!("Stopping service for package '{}'...", package.cyan());
            service::manage_service(&package, ServiceAction::Stop)?;
            println!("{}", "Service stopped successfully.".green());
        }
        ServiceCommands::Restart { package } => {
            println!("Restarting service for package '{}'...", package.cyan());
            service::manage_service(&package, ServiceAction::Restart)?;
            println!("{}", "Service restarted successfully.".green());
        }
        ServiceCommands::Status { package } => {
            service::manage_service(&package, ServiceAction::Status)?;
        }
        ServiceCommands::Enable { package } => {
            println!("Enabling service for package '{}'...", package.cyan());
            service::manage_service(&package, ServiceAction::Enable)?;
            println!("{}", "Service enabled successfully.".green());
        }
        ServiceCommands::Disable { package } => {
            println!("Disabling service for package '{}'...", package.cyan());
            service::manage_service(&package, ServiceAction::Disable)?;
            println!("{}", "Service disabled successfully.".green());
        }
        ServiceCommands::List => {
            let services = service::list_services()?;
            if services.is_empty() {
                println!("No installed packages define background services.");
                return Ok(());
            }

            let mut table = Table::new();
            table
                .load_style(UTF8_FULL)
                .set_header(vec!["Package", "Service", "Status"]);

            for (pkg, unit, status) in services {
                let status_cell = if status == "active" || status == "enabled" {
                    status.green()
                } else {
                    status.yellow()
                };
                table.add_row(vec![
                    pkg.cyan().to_string(),
                    unit,
                    status_cell.to_string(),
                ]);
            }

            println!("{table}");
            println!("Service manager: {}", service::manager_name());
        }
    }
    Ok(())
}
