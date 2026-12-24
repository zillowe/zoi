//! Command for removing unused packages (orphans).

use std::collections::HashSet;

use anyhow::Result;
use colored::Colorize;

use crate::pkg::uninstall::plan::Installed;
use crate::pkg::{self, local, types};

/// Runs the autoremove command.
///
/// The packages it removes go as one transaction per scope, as `zoi
/// uninstall` removes them: with its hooks, and so that `zoi transaction
/// undo` can bring them back.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or a removal
/// fails.
pub fn run(yes: bool, dry_run: bool) -> Result<()> {
    if dry_run {
        println!(
            "{} Autoremoving unused packages (Dry-run)...",
            "::".bold().yellow()
        );
        return pkg::autoremove::run(yes, dry_run);
    }
    println!("{} Autoremoving unused packages...", "::".bold().blue());

    let installed = Installed::new(local::get_installed_packages()?)?;
    let unused = installed.removal_order(installed.unused());
    if unused.is_empty() {
        println!("{}", "No unused dependencies to remove.".green());
        return Ok(());
    }
    println!("\nThe following packages will be REMOVED:");
    for package in &unused {
        println!(
            "    - {} ({:?})",
            local::installed_manifest_source(package).yellow(),
            package.scope
        );
    }
    if !crate::utils::ask_for_confirmation("\nDo you want to continue?", yes) {
        println!("Operation aborted.");
        return Ok(());
    }

    for scope in [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ] {
        let packages: Vec<types::InstallManifest> = unused
            .iter()
            .filter(|m| m.scope == scope)
            .cloned()
            .collect();
        if !packages.is_empty() {
            crate::cmd::uninstall::remove_all(
                &packages,
                &HashSet::new(),
                scope,
                false,
                yes,
                None,
                "autoremove"
            )?;
        }
    }

    println!("\n{}", "Cleanup complete.".green());
    Ok(())
}
