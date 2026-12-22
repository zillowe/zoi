//! Logic for the `home` command.
//!
//! This module provides commands for managing user-specific declarative
//! configuration, including dotfiles and user-level package installations.

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_system::home::{apply_home_config, load_home_lua};

use crate::cmd::declare::{self, DeclareSubcommands};

/// The root home management command.
#[derive(Parser, Debug)]
pub struct HomeCommand {
    /// The specific home subcommand to execute.
    #[command(subcommand)]
    pub command: HomeSubcommands
}

/// Available home subcommands.
#[derive(Subcommand, Debug)]
pub enum HomeSubcommands {
    /// Apply a declarative user configuration from home.lua
    Apply {
        /// Path to the home configuration file
        #[arg(short, long)]
        file: Option<String>
    },
    /// Show or change ~/.config/zoi/home.lua
    #[command(flatten)]
    Declare(DeclareSubcommands)
}

impl HomeCommand {
    /// Whether it changes packages, and so needs the store's lock.
    #[must_use]
    pub fn needs_lock(&self) -> bool {
        match &self.command {
            HomeSubcommands::Apply { .. } => true,
            HomeSubcommands::Declare(command) => !command.is_read_only()
        }
    }
}

/// Run the home management command.
///
/// # Errors
///
/// Returns an error if the home configuration cannot be loaded, changed or
/// applied, or if user packages fail to install.
pub fn run(args: HomeCommand) -> Result<()> {
    match args.command {
        HomeSubcommands::Declare(command) => declare::run_home(command)?,
        HomeSubcommands::Apply { file } => {
            let config_path = match file {
                Some(file) => file,
                None => declare::home_path()?.to_string_lossy().into_owned()
            };

            println!(
                "Reading user configuration from {}...",
                config_path.cyan()
            );
            let config = load_home_lua(&config_path)?;

            declare::install_user_packages(&config, &config.packages)?;

            // Apply dotfiles and env
            apply_home_config(&config)?;
            println!("{}", "User environment applied successfully.".green());
        }
    }

    Ok(())
}
