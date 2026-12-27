//! Logic for the `home` command.
//!
//! This module provides commands for managing user-specific declarative
//! configuration, including dotfiles and user-level package installations.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_system::home::{home_lua_path, load_home_lua};

use crate::cmd::declare::{self, DeclareSubcommands};
use crate::cmd::home_apply::{self, Job};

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
        file: Option<String>,
        /// Also replace files you changed since; yours are kept as .zoi-bak
        #[arg(long)]
        replace: bool,
        /// Only show what would change, and change nothing
        #[arg(long)]
        dry_run: bool,
        /// Print what would change as JSON
        #[arg(long, requires = "dry_run")]
        json: bool
    },
    /// Show what the file says differently from the last apply
    Diff {
        /// Compare with this generation instead
        generation: Option<u32>,
        /// Path to the home configuration file
        #[arg(short, long)]
        file: Option<String>
    },
    /// List the applies that are kept
    #[command(alias = "list")]
    Generations {
        /// Print them as JSON
        #[arg(long)]
        json: bool
    },
    /// Go back to an earlier apply
    Rollback {
        /// Its number, as `generations` lists it; else the one before
        generation: Option<u32>,
        /// Also replace files you changed since; yours are kept as .zoi-bak
        #[arg(long)]
        replace: bool,
        /// Only show what would change, and change nothing
        #[arg(long)]
        dry_run: bool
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
            HomeSubcommands::Apply { dry_run, .. }
            | HomeSubcommands::Rollback { dry_run, .. } => !dry_run,
            HomeSubcommands::Diff { .. }
            | HomeSubcommands::Generations { .. } => false,
            HomeSubcommands::Declare(command) => {
                !command.is_read_only() && !command.is_dry_run()
            }
        }
    }
}

/// The file that is meant: `file`, or else the user's own.
fn path_of(file: Option<String>) -> Result<PathBuf> {
    file.map_or_else(home_lua_path, |file| Ok(file.into()))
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

/// Run the home management command. With `yes`, nothing is asked.
///
/// # Errors
///
/// Returns an error if it is run with sudo, if the home configuration cannot
/// be loaded or changed, or if a part of it could not be applied.
pub fn run(args: HomeCommand, yes: bool) -> Result<()> {
    let invoked_by = ["SUDO_USER", "DOAS_USER"]
        .iter()
        .find_map(|name| std::env::var(name).ok());
    refuse_sudo(zoi_core::utils::is_effective_root(), invoked_by.as_deref())?;
    match args.command {
        HomeSubcommands::Declare(command) => declare::run_home(command, yes)?,
        HomeSubcommands::Generations { json } => {
            home_apply::list_generations(json)?;
        }
        HomeSubcommands::Rollback {
            generation,
            replace,
            dry_run
        } => home_apply::rollback(generation, replace, dry_run, yes)?,
        HomeSubcommands::Diff { generation, file } => {
            let path = path_of(file)?;
            home_apply::diff(&path, &load_home_lua(&path)?, generation)?;
        }
        HomeSubcommands::Apply {
            file,
            replace,
            dry_run,
            json
        } => {
            let path = path_of(file)?;
            if !json {
                println!(
                    "Reading user configuration from {}...",
                    path.display().to_string().cyan()
                );
            }
            let config = load_home_lua(&path)?;

            let job = Job {
                file: &path,
                config: &config,
                edit: None,
                back_to: None,
                replace,
                yes
            };
            let prepared = home_apply::prepare(&job, dry_run)?;
            if dry_run {
                return prepared.preview(json);
            }
            let problems = prepared.carry_out()?;
            home_apply::report(&path, &problems)?;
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
