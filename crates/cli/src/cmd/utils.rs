//! Utility functions for CLI commands.

use anyhow::Result;

use crate::pkg::{local, resolve};

/// The installed sub-packages, in `scope` when one is given, of the split
/// package `request` names (without a sub-package), when no whole package of
/// that name is installed; empty otherwise.
fn installed_sub_packages(
    request: &resolve::PackageRequest,
    scope: Option<zoi_core::types::Scope>,
    installed: &[zoi_core::types::InstallManifest]
) -> Vec<String> {
    let same = |m: &&zoi_core::types::InstallManifest| {
        m.name.eq_ignore_ascii_case(&request.name)
            && scope.is_none_or(|scope| m.scope == scope)
            && request
                .repo
                .as_ref()
                .is_none_or(|repo| m.repo.eq_ignore_ascii_case(repo))
            && request.handle.as_ref().is_none_or(|handle| {
                m.registry_handle.eq_ignore_ascii_case(handle)
            })
    };
    if installed
        .iter()
        .filter(same)
        .any(|m| m.sub_package.is_none())
    {
        return Vec::new();
    }
    let mut subs: Vec<String> = installed
        .iter()
        .filter(same)
        .filter_map(|m| m.sub_package.clone())
        .collect();
    subs.sort();
    subs.dedup();
    subs
}

/// Expands split packages into their individual sub-packages if they are
/// installed, looking only in `scope` when one is given.
///
/// # Errors
///
/// Returns an error if:
/// - The list of installed packages cannot be retrieved.
/// - A package name cannot be parsed.
/// - A package cannot be resolved to a specific version.
pub fn expand_split_packages(
    package_names: &[String],
    action: &str,
    scope: Option<zoi_core::types::Scope>
) -> Result<Vec<String>> {
    let mut expanded_names = Vec::new();
    let installed_packages = local::get_installed_packages()?;

    for name in package_names {
        let request = resolve::parse_source_string(name)?;
        let installed_subs =
            installed_sub_packages(&request, scope, &installed_packages);

        // Found from what is installed, not from a registry: a package
        // installed from a local recipe or archive is in none.
        if request.sub_package.is_none() && !installed_subs.is_empty() {
            // Not on standard output, which `--plan-json` keeps for the plan.
            eprintln!(
                "'{}' is a split package. {} all installed sub-packages: {}",
                name,
                action,
                installed_subs.join(", ")
            );
            let (base, version) = match &request.version_spec {
                Some(version) => (
                    name.rsplit_once('@').map_or(name.as_str(), |(b, _)| b),
                    format!("@{version}")
                ),
                None => (name.as_str(), String::new())
            };
            for sub in installed_subs {
                expanded_names.push(format!("{base}:{sub}{version}"));
            }
        } else {
            expanded_names.push(name.clone());
        }
    }

    Ok(expanded_names)
}
