//! Command for managing environment variables and shell integration.

use anyhow::Result;
use clap_complete::Shell;
use colored::Colorize;
use zoi_project::{config, environment};

/// Runs the 'env' command.
///
/// Sets up the environment for a project or exports shell configuration
/// for environment variables.
///
/// With `--export-shell` (what the shell hook runs at every prompt) this
/// never fails: outside a project it prints nothing, or what undoes the
/// project the shell has left, and a `zoi.lua` that cannot be evaluated is
/// reported on stderr while the prompt carries on.
///
/// # Errors
///
/// Returns an error if the project configuration cannot be loaded or if
/// environment setup fails.
pub fn run(env_alias: Option<&str>, export_shell: Option<Shell>) -> Result<()> {
    if let Some(shell) = export_shell {
        match environment::export_shell(env_alias, shell) {
            Ok(script) => print!("{script}"),
            Err(e) => eprintln!("{}: zoi shell hook: {e:#}", "Warning".yellow())
        }
        return Ok(());
    }
    let config = config::load()?;
    environment::setup(env_alias, &config)?;
    println!("\n{}", "Environment setup complete.".green());
    Ok(())
}
