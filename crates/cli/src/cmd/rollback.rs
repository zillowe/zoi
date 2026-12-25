//! Rolling back packages and transactions.

use anyhow::Result;

use crate::pkg::{self};

/// Rolls back a specific package, the one in the scope `only` when it is
/// given, to its previous state.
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
    only: Option<pkg::types::Scope>,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    let request = pkg::resolve::parse_source_string(package_name)?;
    let candidates = crate::cmd::installed_select::candidates(&request, only)?;
    if candidates.is_empty() && request.sub_package.is_none() {
        // A split package's name stands for its installed sub-packages.
        let subs = crate::cmd::utils::expand_split_packages(
            &[package_name.to_string()],
            "Rolling back",
            only
        )?;
        if subs.len() > 1 || subs.first().is_some_and(|s| s != package_name) {
            for sub in &subs {
                run(sub, only, yes, plugin_manager)?;
            }
            return Ok(());
        }
    }
    if candidates.is_empty() {
        return Err(crate::cmd::installed_select::not_installed(
            package_name,
            only
        ));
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
/// Returns an error if the rollback or one of those steps fails, or if that
/// build has known security problems nobody accepts (`yes` does not).
pub(crate) fn run_installed(
    chosen: &pkg::types::InstallManifest,
    version: Option<&str>,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    let target = match version {
        Some(version) => crate::cmd::downgrade::stored_build(chosen, version),
        None => pkg::rollback::previous_build(chosen)?
    };
    let from_archive = target
        .as_ref()
        .filter(|_| version.is_none())
        .and_then(crate::cmd::downgrade::why_not_from_store);
    // Installing it again makes this check itself.
    if from_archive.is_none()
        && let Some(target) = &target
    {
        pkg::install::preflight::check_builds_for_vulnerabilities(
            &[target.into()],
            std::slice::from_ref(chosen),
            yes
        )?;
    }
    if let Some(pm) = plugin_manager {
        pm.set_context(chosen.scope)?;
        pm.trigger_hook("on_rollback", None)?;
    }
    if let (Some(previous), Some(why)) = (target, from_archive) {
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
