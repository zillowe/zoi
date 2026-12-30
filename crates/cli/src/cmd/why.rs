//! Logic for the `why` command.

use anyhow::Result;
use colored::Colorize;

use crate::pkg::uninstall::plan::Installed;
use crate::pkg::{local, resolve, types};

/// Run the why command, for the package in the scope `only`, or in any.
///
/// # Errors
///
/// Returns an error if the package is not installed or if there is an error
/// reading the package metadata or dependents.
pub fn run(package_name: &str, only: Option<types::Scope>) -> Result<()> {
    let request = resolve::parse_source_string(package_name)?;
    let candidates = crate::cmd::installed_select::candidates(&request, only)?;
    if candidates.is_empty() {
        return Err(crate::cmd::installed_select::not_installed(
            package_name,
            only
        ));
    }
    let manifest = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        false
    )?;

    let pkg_dir = local::get_package_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )?;
    let mut reasons = Vec::new();
    // The installed build, revision included, as `zoi list` shows it.
    let label = local::package_source_string(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref(),
        &zoi_core::version::display_version(
            manifest.epoch,
            &manifest.version,
            &manifest.revision
        )
    );

    if manifest.reason == types::InstallReason::Direct {
        reasons.push("it was installed directly by the user".to_string());
    }

    let mut dependents = local::get_dependents(&pkg_dir)?;
    let recommended_by: Vec<String> =
        Installed::new(local::get_installed_packages()?)?
            .recommended_by(&manifest)
            .iter()
            .map(local::installed_manifest_source)
            .collect();
    dependents.retain(|dependent| {
        !recommended_by
            .iter()
            .any(|other| other.eq_ignore_ascii_case(dependent))
    });

    if !recommended_by.is_empty() {
        reasons.push(format!(
            "it is recommended by: {}",
            recommended_by.join(", ").cyan()
        ));
    }
    if !dependents.is_empty() {
        dependents.sort();
        reasons.push(format!(
            "it is a dependency for: {}",
            dependents.join(", ").cyan()
        ));
    }

    if reasons.is_empty() {
        if matches!(manifest.reason, types::InstallReason::Dependency { .. }) {
            println!(
                "Package '{}' is installed as a dependency, but no packages \
                 list it as a requirement. It may be an orphan.",
                label.bold()
            );
        } else {
            println!(
                "Package '{}' is installed, but its installation reason is \
                 unclear.",
                label.bold()
            );
        }
    } else {
        println!(
            "Package '{}' is installed because {}.",
            label.bold(),
            reasons.join(" and ")
        );
    }

    Ok(())
}
