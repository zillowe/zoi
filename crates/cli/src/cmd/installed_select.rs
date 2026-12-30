//! Utilities for selecting from multiple installed versions of a package.

use std::collections::HashMap;
use std::io::IsTerminal as _;

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::Table;
use comfy_table::presets::UTF8_FULL;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;

use crate::pkg::{db, local, types};

/// Represents a package candidate for display in the selection UI.
#[derive(Clone)]
struct CandidateDisplay {
    /// The manifest of the installed package.
    manifest: types::InstallManifest,
    /// The description of the package.
    description: String
}

/// Returns a human-readable label for a package scope.
fn scope_label(scope: types::Scope) -> &'static str {
    match scope {
        types::Scope::User => "user",
        types::Scope::System => "system",
        types::Scope::Project => "project"
    }
}

/// Looks up descriptions for all locally registered packages.
fn lookup_descriptions()
-> HashMap<(String, String, Option<String>, &'static str, String), String> {
    let mut descriptions = HashMap::new();
    if let Ok(packages) = db::list_all_packages("local") {
        for pkg in packages {
            let key = (
                pkg.name.clone(),
                pkg.repo.clone(),
                pkg.sub_package.clone(),
                scope_label(pkg.scope),
                pkg.registry_handle.unwrap_or_else(|| "local".to_string())
            );
            descriptions.insert(key, pkg.description);
        }
    }
    descriptions
}

/// Builds a list of display objects for the given package candidates.
fn build_candidate_displays(
    candidates: &[types::InstallManifest]
) -> Vec<CandidateDisplay> {
    let descriptions = lookup_descriptions();
    candidates
        .iter()
        .cloned()
        .map(|manifest| {
            let description = descriptions
                .get(&(
                    manifest.name.clone(),
                    manifest.repo.clone(),
                    manifest.sub_package.clone(),
                    scope_label(manifest.scope),
                    manifest.registry_handle.clone()
                ))
                .cloned()
                .or_else(|| {
                    let source_path =
                        local::get_package_source_path(&manifest).ok()?;
                    let path = source_path.to_str()?;
                    let pkg = crate::pkg::lua::parser::parse_lua_package(
                        path,
                        Some(&manifest.version),
                        Some(manifest.scope),
                        true
                    )
                    .ok()?;
                    Some(pkg.description)
                })
                .unwrap_or_else(|| "Description unavailable".to_string());

            CandidateDisplay {
                manifest,
                description
            }
        })
        .collect()
}

/// The installed packages `request` names, only those in the scope `only` when
/// one is given (`--scope`).
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn candidates(
    request: &crate::pkg::resolve::PackageRequest,
    only: Option<types::Scope>
) -> Result<Vec<types::InstallManifest>> {
    if only == Some(types::Scope::Project) {
        zoi_core::utils::current_dir()?;
    }
    let mut found = Vec::new();
    for scope in scopes(only) {
        found.extend(local::find_installed_manifests_matching(request, scope)?);
    }
    Ok(found)
}

/// The scope `only`, or every one.
pub fn scopes(only: Option<types::Scope>) -> Vec<types::Scope> {
    match only {
        Some(scope) => vec![scope],
        None => vec![
            types::Scope::User,
            types::Scope::System,
            types::Scope::Project,
        ]
    }
}

/// The error for a package that is not installed, or not in the scope `only`.
pub fn not_installed(
    package_name: &str,
    only: Option<types::Scope>
) -> anyhow::Error {
    zoi_core::progress::Code::NotInstalled.mark(match only {
        Some(scope) => anyhow!(
            "Package '{package_name}' is not installed in {} scope.",
            scope_label(scope)
        ),
        None => anyhow!("Package '{package_name}' is not installed.")
    })
}

/// Prompts the user to select an installed manifest from a list of candidates.
///
/// # Errors
///
/// Returns an error if:
/// - The candidates list is empty.
/// - Multiple candidates exist, and `yes` is true or there is no terminal to
///   ask on.
/// - User interaction fails.
///
/// # Panics
///
/// Panics if the candidates list is empty after the check, which should not
/// happen.
pub fn choose_installed_manifest(
    package_name: &str,
    candidates: &[types::InstallManifest],
    yes: bool
) -> Result<types::InstallManifest> {
    if candidates.is_empty() {
        return Err(anyhow!("Package '{package_name}' is not installed."));
    }
    if candidates.len() == 1 {
        return Ok(candidates
            .first()
            .expect("should have at least one candidate")
            .clone());
    }
    if yes || !std::io::stdin().is_terminal() {
        let mut found: Vec<&str> =
            candidates.iter().map(|m| scope_label(m.scope)).collect();
        found.sort_unstable();
        found.dedup();
        return Err(if found.len() == candidates.len() {
            anyhow!(
                "Package '{package_name}' is installed in several scopes \
                 ({}). Name one with --scope.",
                found.join(", ")
            )
        } else {
            anyhow!(
                "Package '{package_name}' matches multiple installed \
                 packages. Use an explicit source like \
                 '#handle@repo/name[:sub]@version'."
            )
        });
    }

    let displays = build_candidate_displays(candidates);

    println!(
        "Found multiple installed packages matching '{}'. Please choose one:",
        package_name.cyan()
    );

    let mut table = Table::new();
    table.load_style(UTF8_FULL);
    table.set_header(vec!["#", "Scope", "Source", "Version", "Description"]);

    for (i, display) in displays.iter().enumerate() {
        table.add_row(vec![
            (i + 1).to_string(),
            scope_label(display.manifest.scope).to_string(),
            local::installed_manifest_source(&display.manifest),
            display.manifest.version.clone(),
            display.description.clone(),
        ]);
    }
    println!("{table}");

    let items: Vec<String> = displays
        .iter()
        .map(|display| {
            format!(
                "{} ({}, v{})",
                local::installed_manifest_source(&display.manifest),
                scope_label(display.manifest.scope),
                display.manifest.version
            )
        })
        .collect();

    let selection = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("Select an installed package")
        .items(&items)
        .default(0)
        .interact()?;

    Ok(displays
        .get(selection)
        .ok_or_else(|| anyhow!("Invalid selection"))?
        .manifest
        .clone())
}
