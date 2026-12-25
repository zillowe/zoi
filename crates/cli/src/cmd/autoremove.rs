//! Command for removing unused packages (orphans).

use std::collections::HashSet;

use anyhow::{Context, Result};
use colored::Colorize;

use crate::pkg::uninstall::plan::Installed;
use crate::pkg::{local, types};

/// Runs the autoremove command over every scope, without plugins (see
/// [`run_scoped`]).
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or a removal
/// fails.
pub fn run(yes: bool, dry_run: bool) -> Result<()> {
    run_scoped(None, yes, dry_run, None)
}

/// Runs the autoremove command, in `only` or in every scope.
///
/// The packages it removes go as one transaction per scope, as `zoi
/// uninstall` removes them: with its hooks (those of plugins too), and so
/// that `zoi transaction undo` can bring them back.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or a removal
/// fails.
pub fn run_scoped(
    only: Option<types::Scope>,
    yes: bool,
    dry_run: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    if dry_run {
        println!(
            "{} Autoremoving unused packages (Dry-run)...",
            "::".bold().yellow()
        );
    } else {
        println!("{} Autoremoving unused packages...", "::".bold().blue());
    }

    // A package whose manifest cannot be read still needs its dependencies,
    // which would look unused.
    let _kept = local::keep_manifests();
    local::check_manifests().context(
        "Cannot tell which packages are unused. Reinstall the package with \
         the damaged manifest first"
    )?;
    let installed = Installed::new(local::get_installed_packages()?)?;
    let mut unused = installed.removal_order(installed.unused());
    unused.retain(|m| only.is_none_or(|scope| m.scope == scope));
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
    if !crate::utils::confirm_command("\nDo you want to continue?", yes)? {
        println!("Operation aborted.");
        return Ok(());
    }

    // Over all scopes: one that was interrupted is the last.
    let _interrupts = crate::interrupt::start();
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
                plugin_manager,
                "autoremove"
            )?;
        }
    }

    println!("\n{}", "Cleanup complete.".green());
    Ok(())
}
