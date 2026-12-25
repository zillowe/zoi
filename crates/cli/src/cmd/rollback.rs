//! Rolling back packages and transactions.

use anyhow::{Result, anyhow};

use crate::pkg::{self};

/// Rolls back a specific package to its previous state.
///
/// This looks for an installed package matching the name and triggers a
/// rollback operation.
///
/// # Errors
///
/// Returns an error if the package is not found or the rollback operation
/// fails.
pub fn run(
    package_name: &str,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    let request = pkg::resolve::parse_source_string(package_name)?;
    let mut candidates = Vec::new();
    for scope in [
        pkg::types::Scope::User,
        pkg::types::Scope::System,
        pkg::types::Scope::Project
    ] {
        candidates.extend(pkg::local::find_installed_manifests_matching(
            &request, scope
        )?);
    }
    if candidates.is_empty() && request.sub_package.is_none() {
        // A split package's name stands for its installed sub-packages.
        let subs = crate::cmd::utils::expand_split_packages(
            &[package_name.to_string()],
            "Rolling back",
            None
        )?;
        if subs.len() > 1 || subs.first().is_some_and(|s| s != package_name) {
            for sub in &subs {
                run(sub, yes, plugin_manager)?;
            }
            return Ok(());
        }
    }
    if candidates.is_empty() {
        return Err(zoi_core::progress::Code::NotInstalled
            .mark(anyhow!("Package '{package_name}' is not installed.")));
    }
    let chosen = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        yes
    )?;

    run_installed(&chosen, None, yes, plugin_manager)
}

/// Rolls the installed build `chosen` back to the stored build `version`, or
/// to the previous one, and runs the steps that follow a transaction.
///
/// The store keeps no copy of files a build installed outside it. When the
/// previous one has some, it is installed again from its archive.
///
/// # Errors
///
/// Returns an error if the rollback or one of those steps fails.
pub(crate) fn run_installed(
    chosen: &pkg::types::InstallManifest,
    version: Option<&str>,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    if let Some(pm) = plugin_manager {
        pm.set_context(chosen.scope)?;
        pm.trigger_hook("on_rollback", None)?;
    }
    if version.is_none()
        && let Some(previous) = pkg::rollback::previous_build(chosen)?
        && let Some(why) = crate::cmd::downgrade::why_not_from_store(&previous)
    {
        println!(
            "Installing {} {} from its archive: {why}.",
            previous.name,
            previous.store_version()
        );
        return crate::cmd::downgrade::install_version(
            chosen,
            &previous.store_version(),
            Some(&why),
            yes,
            plugin_manager
        );
    }
    // The installation chosen above, in its own scope: a source string
    // would be looked up in every scope again.
    let before = pkg::transaction::get_last_transaction_id().ok().flatten();
    // Once it began it is finished, whatever Ctrl+C says.
    let _interrupts = crate::interrupt::start();
    zoi_core::progress::change_for_good();
    pkg::rollback::run_to(chosen, version, yes)?;
    // The rollback is a transaction of its own: its steps run as an
    // update's do (a kernel rolled back gets its boot files again).
    let after = pkg::transaction::get_last_transaction_id().ok().flatten();
    if let Some(id) = after.filter(|id| before.as_ref() != Some(id)) {
        let problems = crate::cmd::post_transaction::run(&id, chosen.scope);
        if !problems.is_empty() {
            return Err(crate::cmd::post_transaction::failure(
                "The package was rolled back",
                &problems
            ));
        }
    }
    Ok(())
}
