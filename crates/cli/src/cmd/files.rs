//! Command for listing files associated with an installed package.

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::{local, resolve, types};

/// Runs the 'files' command.
///
/// Lists all files installed as part of the specified package: the
/// installed package the request names (`name`, `@repo/name`,
/// `name:sub`...) in any scope, asking which one when several match. Only
/// the installed package is read; its recipe does not need to be in a
/// registry.
///
/// # Errors
///
/// Returns an error if the package is not installed or if there is an issue
/// reading its manifest or expanding its file paths.
pub fn run(package_name: &str) -> Result<()> {
    let request = resolve::parse_source_string(package_name)?;
    let mut candidates = Vec::new();
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        candidates
            .extend(local::find_installed_manifests_matching(&request, scope)?);
    }
    // `name` of a split package names its installed sub-packages.
    if candidates.is_empty() && request.sub_package.is_none() {
        for scope in [
            types::Scope::User,
            types::Scope::System,
            types::Scope::Project
        ] {
            candidates.extend(
                local::get_installed_manifests_in_scope(scope)?
                    .into_iter()
                    .filter(|m| {
                        m.sub_package.is_some()
                            && m.name.eq_ignore_ascii_case(&request.name)
                            && request.handle.as_ref().is_none_or(|h| {
                                m.registry_handle.eq_ignore_ascii_case(h)
                            })
                            && request
                                .repo
                                .as_ref()
                                .is_none_or(|r| m.repo.eq_ignore_ascii_case(r))
                    })
            );
        }
        // One package's sub-packages are all listed; several packages are
        // still a choice to make.
        let first = candidates.first().map(|m| {
            (
                m.scope,
                m.registry_handle.clone(),
                m.repo.clone(),
                m.name.clone()
            )
        });
        if let Some(first) = first
            && candidates.iter().all(|m| {
                (m.scope, &m.registry_handle, &m.repo, &m.name)
                    == (first.0, &first.1, &first.2, &first.3)
            })
        {
            for manifest in &candidates {
                print_files(manifest)?;
            }
            return Ok(());
        }
    }
    if candidates.is_empty() {
        return Err(anyhow!("Package '{package_name}' is not installed."));
    }
    let manifest = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        false
    )?;
    print_files(&manifest)
}

/// Prints the files the installed package `pkg` recorded, with their
/// placeholders expanded.
fn print_files(pkg: &types::InstallManifest) -> Result<()> {
    let label = match &pkg.sub_package {
        Some(sub) => format!("{}:{sub}", pkg.name),
        None => pkg.name.clone()
    };
    let version = zoi_core::version::display_version(
        pkg.epoch,
        &pkg.version,
        &pkg.revision
    );
    println!("Files for {} {}:", label.cyan(), version.yellow());

    let version_dir = local::get_package_version_dir(
        pkg.scope,
        &pkg.registry_handle,
        &pkg.repo,
        &pkg.name,
        &pkg.store_version()
    )?;

    if pkg.installed_files.is_empty() {
        println!("(No files recorded for this package)");
    } else {
        let mut sorted_files = pkg.installed_files.clone();
        sorted_files.sort();
        for file in &sorted_files {
            let expanded = crate::pkg::utils::expand_placeholders(
                file,
                &version_dir,
                pkg.scope
            )?;
            println!("{expanded}");
        }
    }

    Ok(())
}
