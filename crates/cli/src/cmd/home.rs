//! Logic for the `home` command.
//!
//! This module provides commands for managing user-specific declarative
//! configuration, including dotfiles and user-level package installations.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_system::home::{apply_home_config, home_lua_path, load_home_lua};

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

/// Refuses `sudo zoi home`: the home directory is the invoking user's then,
/// while Zoi's records are root's, and what is written would belong to root.
/// `invoked_by` is the user `sudo` or `doas` was run by.
///
/// # Errors
///
/// Returns an error if root acts for another user.
fn refuse_sudo(is_root: bool, invoked_by: Option<&str>) -> Result<()> {
    match invoked_by {
        Some(user) if is_root && user != "root" => bail!(
            "`zoi home` is about the home of the user who runs it, and with \
             sudo that would be a mix of {user}'s and root's: run it without \
             sudo"
        ),
        _ => Ok(())
    }
}

/// Run the home management command.
///
/// # Errors
///
/// Returns an error if it is run with sudo, if the home configuration cannot
/// be loaded or changed, or if a part of it could not be applied.
pub fn run(args: HomeCommand) -> Result<()> {
    let invoked_by = ["SUDO_USER", "DOAS_USER"]
        .iter()
        .find_map(|name| std::env::var(name).ok());
    refuse_sudo(zoi_core::utils::is_effective_root(), invoked_by.as_deref())?;
    match args.command {
        HomeSubcommands::Declare(command) => declare::run_home(command)?,
        HomeSubcommands::Apply { file } => {
            let path = match file {
                Some(file) => file.into(),
                None => home_lua_path()?
            };
            println!(
                "Reading user configuration from {}...",
                path.display().to_string().cyan()
            );
            let config = load_home_lua(&path)?;

            // One part that fails does not stop the others.
            let problems: Vec<String> = [
                declare::install_user_packages(&config, &config.packages),
                apply_home_config(&config)
            ]
            .into_iter()
            .filter_map(Result::err)
            .map(|e| format!("{e:#}"))
            .collect();
            if !problems.is_empty() {
                bail!(
                    "Not all of {} could be applied:\n  {}",
                    path.display(),
                    problems.join("\n").replace('\n', "\n  ")
                );
            }
            println!("{}", "User environment applied successfully.".green());
        }
    }

    Ok(())
}

/// Who may run it.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sudo_for_another_user_is_refused() {
        assert!(refuse_sudo(true, Some("alex")).is_err());
        assert!(refuse_sudo(true, Some("root")).is_ok());
        assert!(refuse_sudo(true, None).is_ok());
        assert!(refuse_sudo(false, Some("alex")).is_ok());
    }
}
