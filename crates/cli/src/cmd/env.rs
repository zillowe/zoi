//! Command for managing environment variables and shell integration.

use anyhow::{Result, anyhow};
use clap_complete::Shell;
use colored::Colorize;
use zoi_project::{config, environment, trust};

/// The project the current directory is in.
///
/// # Errors
///
/// Returns an error if there is no `zoi.lua` in this directory or above.
fn current_project() -> Result<std::path::PathBuf> {
    config::find_project_root(&zoi_core::utils::current_dir()?).ok_or_else(
        || anyhow!("No 'zoi.lua' found in this directory or above.")
    )
}

/// Lets the shell hook activate the current project, and the project add its
/// registries.
///
/// # Errors
///
/// Returns an error if there is no project or the approval cannot be saved.
fn allow() -> Result<()> {
    let root = current_project()?;
    trust::approve(&root)?;
    println!(
        "Approved {}. The shell hook now applies its variables and puts its \
         programs first on PATH, and Zoi uses the registries it adds, until \
         zoi.lua changes.",
        root.display().to_string().cyan()
    );
    Ok(())
}

/// Stops the shell hook from activating the current project.
///
/// # Errors
///
/// Returns an error if there is no project or the approvals cannot be saved.
fn deny() -> Result<()> {
    let root = current_project()?;
    let shown = root.display().to_string();
    if trust::revoke(&root)? {
        println!("{} is no longer approved.", shown.cyan());
    } else {
        println!("{} was not approved.", shown.cyan());
    }
    Ok(())
}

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
/// The aliases `allow` and `deny` approve the current project and take that
/// back.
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
    match env_alias {
        Some("allow") => return allow(),
        Some("deny") => return deny(),
        _ => {}
    }
    let config = config::load()?;
    environment::setup(env_alias, &config)?;
    println!("\n{}", "Environment setup complete.".green());
    Ok(())
}
