//! Automatic removal of unused dependencies.

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::utils as core_utils;
use zoi_resolver::local;

use crate::plan::Installed;

/// Runs the autoremove operation, identifying and removing packages that were
/// installed as dependencies but are no longer required by any other package.
///
/// # Errors
///
/// Returns an error if the package list cannot be retrieved or uninstallation
/// fails.
pub fn run(yes: bool, dry_run: bool) -> Result<()> {
    println!("Checking for unused dependencies...");
    let installed = Installed::new(local::get_installed_packages()?)?;
    let unused = installed.removal_order(installed.unused());

    if unused.is_empty() {
        println!("{}", "No unused dependencies to remove.".green());
        return Ok(());
    }

    if dry_run {
        println!("\nThe following packages WOULD BE REMOVED (Dry-run):");
    } else {
        println!("\nThe following packages will be REMOVED:");
    }
    for package in &unused {
        println!(
            "    - {} ({:?})",
            local::installed_manifest_source(package).yellow(),
            package.scope
        );
    }
    if dry_run {
        return Ok(());
    }

    if !core_utils::ask_for_confirmation("\nDo you want to continue?", yes) {
        println!("Operation aborted.");
        return Ok(());
    }

    let mut failed = 0usize;
    for package in &unused {
        let name = local::installed_manifest_source(package);
        println!("\n{} Removing {}...", "::".bold().blue(), name.bold());
        if let Err(e) = crate::remove_planned(package, yes, false) {
            eprintln!("{} Failed to remove {name}: {e}", "Error:".red());
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(anyhow!(
            "{failed} of {} unused packages could not be removed.",
            unused.len()
        ));
    }

    Ok(())
}
