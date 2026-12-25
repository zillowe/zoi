//! The `config` command: reading and changing `config.yaml`, one setting at
//! a time.

use std::collections::BTreeMap;
use std::io::Read as _;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use colored::Colorize;
use serde_json::json;
use zoi_core::config_settings::{self as settings, Group, SETTINGS, Setting};

/// The `config` command.
#[derive(Parser, Debug)]
pub struct ConfigCommand {
    /// What to do.
    #[command(subcommand)]
    pub command: ConfigSubcommands
}

/// The subcommands of `config`.
#[derive(Subcommand, Debug)]
pub enum ConfigSubcommands {
    /// List the settings and their values
    #[command(alias = "ls")]
    List {
        /// Print them as JSON
        #[arg(long)]
        json: bool
    },
    /// Print the value of a setting
    Get {
        /// The setting (`download_jobs`, `policy.denied_licenses`)
        key: String
    },
    /// Give a setting a value
    Set {
        /// The setting
        key: String,
        /// Its value; several for a list
        #[arg(required = true, allow_hyphen_values = true)]
        value: Vec<String>,
        /// Change the system's configuration, for every user
        #[arg(long)]
        system: bool
    },
    /// Remove a setting, going back to the system's value or the default
    Unset {
        /// The setting
        key: String,
        /// Change the system's configuration, for every user
        #[arg(long)]
        system: bool
    },
    /// Look for mistakes in the configuration files
    Check,
    /// Make several changes at once, given as JSON
    Edit {
        /// The file with them, or - for standard input: an object of settings
        /// and their values, where null removes a setting
        file: String,
        /// Change the system's configuration, for every user
        #[arg(long)]
        system: bool
    }
}

/// The setting called `key`.
fn find(key: &str) -> Result<&'static Setting> {
    Setting::find(key).ok_or_else(|| {
        anyhow!("There is no setting '{key}': see 'zoi config list'")
    })
}

/// Runs the `config` command.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or written, if
/// there is no such setting, or if it cannot have that value.
pub fn run(args: ConfigCommand) -> Result<()> {
    match args.command {
        ConfigSubcommands::List { json } => list(json),
        ConfigSubcommands::Get { key } => {
            let config = zoi_core::config::read_config()?;
            println!("{}", settings::show(&find(&key)?.value(&config)));
            Ok(())
        }
        ConfigSubcommands::Set { key, value, system } => {
            let setting = find(&key)?;
            let value = setting.parse(&value.join(","))?;
            change(&[(setting, Some(value))], system)
        }
        ConfigSubcommands::Unset { key, system } => {
            change(&[(find(&key)?, None)], system)
        }
        ConfigSubcommands::Check => check(),
        ConfigSubcommands::Edit { file, system } => {
            let mut text = String::new();
            if file == "-" {
                std::io::stdin().read_to_string(&mut text)?;
            } else {
                text = std::fs::read_to_string(&file)
                    .with_context(|| format!("reading {file}"))?;
            }
            let wanted: BTreeMap<String, Option<serde_yaml::Value>> =
                serde_json::from_str(&text)
                    .context("the changes are not valid")?;
            let changes = wanted
                .into_iter()
                .map(|(key, value)| Ok((find(&key)?, value)))
                .collect::<Result<Vec<_>>>()?;
            change(&changes, system)
        }
    }
}

/// Prints what is wrong in the configuration files.
fn check() -> Result<()> {
    let problems = settings::check()?;
    if problems.is_empty() {
        println!("{}", "The configuration is valid.".green());
        return Ok(());
    }
    for problem in &problems {
        let path = problem.path.display();
        match &problem.key {
            Some(key) => {
                println!("{path}: {}: {}", key.cyan(), problem.message);
            }
            None => println!("{path}: {}", problem.message)
        }
    }
    bail!("problems found in the configuration: {}", problems.len())
}

/// Writes settings; `None` removes one.
fn change(
    changes: &[(&'static Setting, Option<serde_yaml::Value>)],
    system: bool
) -> Result<()> {
    if !system {
        let config = zoi_core::config::read_config()?;
        for (setting, _) in changes {
            if setting.is_system_only() {
                bail!(
                    "'{}' is a setting of the whole system: use --system",
                    setting.key
                );
            }
            if setting.is_locked(&config) {
                bail!(
                    "The system's policy does not let users change '{}'",
                    setting.key
                );
            }
        }
    }
    let path = settings::path(system)?;
    settings::change(&path, changes)?;
    println!("Changed {}.", path.display().to_string().cyan());
    if changes.iter().any(|(s, _)| s.key == "telemetry_enabled") {
        zoi_telemetry::forget_events_if_off().context(
            "telemetry was changed, but the events that were not sent yet \
             could not be deleted"
        )?;
    }
    Ok(())
}

/// Prints every setting.
fn list(json: bool) -> Result<()> {
    let config = zoi_core::config::read_config()?;
    if json {
        let all: Vec<_> = SETTINGS
            .iter()
            .map(|setting| {
                json!({
                    "key": setting.key,
                    "title": setting.title,
                    "about": setting.about,
                    "value": setting.value(&config),
                    "system_only": setting.is_system_only(),
                    "locked": setting.is_locked(&config)
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    for group in Group::ALL {
        println!("{}", group.title().bold().yellow());
        for setting in SETTINGS.iter().filter(|s| s.group == group) {
            let value = settings::show(&setting.value(&config));
            let value = if value.is_empty() {
                "not set".dimmed()
            } else {
                value.green()
            };
            println!("  {} = {value}", setting.key.cyan());
            println!("      {}", setting.about.dimmed());
        }
        println!();
    }
    Ok(())
}
