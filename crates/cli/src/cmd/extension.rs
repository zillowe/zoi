//! Command for managing Zoi extensions (plugins).

use anyhow::Result;
use colored::Colorize;

use crate::cli::{ExtensionCommand, ExtensionCommands};
use crate::pkg;
use crate::pkg::extension::Extension;
use crate::pkg::plugin::Trust;

/// Prints what `extension` changes, a line each.
fn print_changes(extension: &Extension) {
    for change in &extension.changes {
        println!("  - {}", change.about);
    }
}

/// Lists the extensions that were added and the plugins there are.
///
/// # Errors
///
/// Returns an error if they cannot be read.
fn list(json: bool) -> Result<()> {
    let extensions = pkg::extension::added()?;
    let plugins = pkg::plugin::plugin_files()?;
    if json {
        let all = serde_json::json!({
            "schema": "zoi.extensions.v1",
            "extensions": extensions,
            "plugins": plugins
        });
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    if extensions.is_empty() && plugins.is_empty() {
        println!("No extensions were added, and there are no plugins.");
    }
    for extension in &extensions {
        println!(
            "{} {}: {}",
            extension.name.cyan(),
            extension.version,
            extension.description
        );
        print_changes(extension);
    }
    if !plugins.is_empty() {
        println!("{} Plugins", "::".bold().blue());
    }
    for plugin in &plugins {
        // A file's name can hold what a terminal obeys.
        let name = plugin.name.escape_debug().to_string();
        let state = match plugin.trust {
            Trust::Trusted => "trusted".green(),
            Trust::Changed => "changed since it was trusted, not run".yellow(),
            Trust::New => "not trusted, not run".yellow()
        };
        println!("{}: {state}", name.cyan());
    }
    Ok(())
}

/// Runs the 'extension' command.
///
/// Dispatches to subcommands for adding, removing and listing extensions, and
/// for trusting plugins.
///
/// # Errors
///
/// Returns an error if the subcommand fails.
pub fn run(
    args: ExtensionCommand,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    match args.command {
        ExtensionCommands::Add {
            name,
            dry_run: true,
            json
        } => {
            let found = pkg::extension::look_at(&name, yes)?;
            if json {
                let mut value = serde_json::to_value(&found)?;
                if let Some(fields) = value.as_object_mut() {
                    fields.insert("schema".into(), "zoi.extension.v1".into());
                }
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("Adding '{}' would make these changes:", found.name);
                print_changes(&found);
            }
            Ok(())
        }
        ExtensionCommands::List { json } => list(json),
        ExtensionCommands::Trust { name } => {
            pkg::plugin::trust_plugin(&name, yes)
        }
        ExtensionCommands::Add { name, .. } => {
            pkg::extension::add(&name, yes, plugin_manager)
        }
        ExtensionCommands::Remove { name } => {
            pkg::extension::remove(&name, yes, plugin_manager)
        }
    }
}
