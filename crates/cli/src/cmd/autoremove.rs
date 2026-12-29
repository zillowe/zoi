//! Command for removing unused packages (orphans).

use std::collections::HashSet;

use anyhow::{Context, Result};
use colored::Colorize;

use crate::cmd::{listing, uninstall};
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

/// The packages nothing needs any more, in `only` or in every scope, in the
/// order they are removed in.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn unused_packages(
    only: Option<types::Scope>
) -> Result<Vec<types::InstallManifest>> {
    // A package whose manifest cannot be read still needs its dependencies,
    // which would look unused.
    local::check_manifests().context(
        "Cannot tell which packages are unused. Reinstall the package with \
         the damaged manifest first"
    )?;
    let mut installed = local::get_installed_packages()?;
    zoi_install::split::take_over_reasons(&mut installed);
    let installed = Installed::new(installed)?;
    let mut unused = installed.removal_order(installed.unused());
    unused.retain(|m| only.is_none_or(|scope| m.scope == scope));
    Ok(unused)
}

/// What [`run_scoped`] would remove, as `--dry-run --json` prints it.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn plan(only: Option<types::Scope>) -> Result<serde_json::Value> {
    let _kept = local::keep_manifests();
    let packages: Vec<serde_json::Value> = unused_packages(only)?
        .iter()
        .map(|package| {
            let mut entry = serde_json::json!({
                "source": crate::pkg::uninstall::unversioned_manifest_source(
                    package
                ),
                "version": package.store_version(),
                "scope": format!("{:?}", package.scope).to_lowercase()
            });
            if let (Some(bytes), Some(entry)) =
                (package.installed_size, entry.as_object_mut())
            {
                entry.insert("bytes".to_string(), bytes.into());
            }
            entry
        })
        .collect();
    Ok(serde_json::json!({
        "schema": "zoi.autoremove.v1",
        "packages": packages
    }))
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

    let _kept = local::keep_manifests();
    let unused = unused_packages(only)?;
    if unused.is_empty() {
        println!("{}", "No unused dependencies to remove.".green());
        return Ok(());
    }
    let config = crate::pkg::config::read_config().unwrap_or_default();
    let sizes: Vec<u64> =
        unused.iter().map(uninstall::installed_size).collect();
    let packages: Vec<listing::Package> =
        uninstall::listed(&unused, &sizes, &config)
            .into_iter()
            .zip(&unused)
            .map(|(package, manifest)| {
                package.marked(manifest.scope.to_string())
            })
            .collect();
    uninstall::removal_listing(&packages, sizes.iter().sum()).print();
    if dry_run {
        println!("\n{} Dry-run: nothing was removed.", "::".bold().yellow());
        return Ok(());
    }
    if !crate::utils::confirm_command(uninstall::REMOVAL_QUESTION, yes)? {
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
            uninstall::remove_all(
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
