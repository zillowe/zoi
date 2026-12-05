//! Logic for the `uninstall` command.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Command-line arguments for the `uninstall` command.
pub mod args;

use anyhow::{Result, anyhow};
use colored::Colorize;
use mlua::LuaSerdeExt;
use serde_json::json;
use walkdir::WalkDir;

use crate::cmd::{utils, ux};
use crate::pkg::{self, transaction, types};

/// Runs the `uninstall` command to remove one or more packages.
///
/// # Errors
///
/// Returns an error if:
/// - The --save flag is used with a non-project scope.
/// - Package resolution fails for any of the provided names.
/// - Uninstallation fails for any resolved package.
/// - A transaction cannot be started, recorded, or committed.
pub fn run(
    package_names: &[String],
    scope: Option<crate::cli::InstallScope>,
    local: bool,
    global: bool,
    save: bool,
    yes: bool,
    recursive: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>,
    explain: bool,
    plan_json: bool,
    dry_run: bool
) -> Result<()> {
    if plan_json && !dry_run {
        return Err(anyhow!("--plan-json requires --dry-run"));
    }
    let mut scope_override = scope.map(|s| match s {
        crate::cli::InstallScope::User => types::Scope::User,
        crate::cli::InstallScope::System => types::Scope::System,
        crate::cli::InstallScope::Project => types::Scope::Project
    });

    if local {
        scope_override = Some(types::Scope::Project);
    } else if global {
        scope_override = Some(types::Scope::User);
    } else if scope_override.is_none() {
        // Match `install`, which resolves the default with
        // `resolve_fallback_scope()`: a project directory defaults to the
        // project scope, otherwise user. Previously this forced `User` even
        // inside a project, which made `zoi uninstall --save <pkg>` fail
        // without a redundant `--local`.
        scope_override = Some(crate::pkg::utils::resolve_fallback_scope());
    }

    if save && scope_override != Some(types::Scope::Project) {
        return Err(anyhow!(
            "The --save flag can only be used with project-scoped uninstalls."
        ));
    }

    let installed_packages = pkg::local::get_installed_packages()?;

    let mut manifests_to_uninstall: Vec<types::InstallManifest> = Vec::new();
    // Identities (without version) the user explicitly pinned with
    // `package@version`. Only pinned entries keep `@version` in the source
    // passed to the uninstaller: pinned removal of the active version rolls
    // back to the previous stored version, while unpinned removal deletes
    // the package completely.
    let mut version_pinned: HashSet<String> = HashSet::new();
    let mut failed_resolution = false;

    let expanded_names =
        utils::expand_split_packages(package_names, "Uninstalling")?;

    for name in &expanded_names {
        if !plan_json {
            println!(
                "{} Resolving package '{}' for uninstallation...",
                "::".bold().blue(),
                name.cyan()
            );
        }
        if let Err(e) = resolve_and_add_manifest(
            name,
            &installed_packages,
            &mut manifests_to_uninstall,
            &mut version_pinned,
            scope_override,
            yes
        ) {
            eprintln!("{e}");
            failed_resolution = true;
        }
    }

    if failed_resolution {
        return Err(anyhow!(
            "Failed to resolve some packages for uninstallation."
        ));
    }

    if recursive {
        collect_recursive_uninstalls(
            &mut manifests_to_uninstall,
            &installed_packages
        )?;
    }

    if manifests_to_uninstall.is_empty() {
        if !plan_json {
            println!("No packages to uninstall.");
            ux::print_transaction_summary(&ux::TransactionSummary {
                command: "uninstall".to_string(),
                success: 0,
                failed: 0,
                skipped: 0
            });
        }
        return Ok(());
    }

    manifests_to_uninstall.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| scope_rank(a.scope).cmp(&scope_rank(b.scope)))
            .then_with(|| a.registry_handle.cmp(&b.registry_handle))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.sub_package.cmp(&b.sub_package))
            .then_with(|| a.version.cmp(&b.version))
    });
    manifests_to_uninstall.dedup_by(|a, b| {
        a.name == b.name
            && a.sub_package == b.sub_package
            && a.repo == b.repo
            && a.registry_handle == b.registry_handle
            && a.scope == b.scope
            && a.version == b.version
    });

    let mut total_size_freed_bytes: u64 = 0;
    for manifest in &manifests_to_uninstall {
        if let Some(size) = manifest.installed_size
            && size > 0
        {
            total_size_freed_bytes += size;
            continue;
        }

        let Ok(version_dir) = pkg::local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        ) else {
            continue;
        };

        let mut package_size: u64 = 0;
        for file_path_str in &manifest.installed_files {
            let Ok(expanded) = pkg::utils::expand_placeholders(
                file_path_str,
                &version_dir,
                manifest.scope
            ) else {
                continue;
            };
            let path = Path::new(&expanded);
            if !path.exists() {
                continue;
            }
            if path.is_dir() {
                package_size += WalkDir::new(path)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                    .filter_map(|e| e.metadata().ok())
                    .filter(std::fs::Metadata::is_file)
                    .map(|m| m.len())
                    .sum::<u64>();
            } else if let Ok(metadata) = fs::metadata(path) {
                package_size += metadata.len();
            }
        }
        total_size_freed_bytes += package_size;
    }

    if !plan_json {
        println!("Packages to remove:");
        for manifest in &manifests_to_uninstall {
            let source_str = uninstall_source_str(manifest, &version_pinned);
            println!("  - {source_str}");
        }

        println!(
            "\nTotal size to be freed: {}",
            crate::pkg::utils::format_bytes(total_size_freed_bytes)
        );
    }

    let removal_ids: std::collections::HashSet<String> = manifests_to_uninstall
        .iter()
        .map(removal_identity)
        .collect();
    let mut dangerous = Vec::new();
    let mut impact_json = Vec::new();
    for manifest in &manifests_to_uninstall {
        let package_dir = pkg::local::get_package_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name
        )?;
        let external_dependents = collect_external_dependents(
            &removal_ids,
            pkg::local::get_dependents(&package_dir)?
        );

        let source = uninstall_source_str(manifest, &version_pinned);

        if !external_dependents.is_empty() {
            dangerous.push((source.clone(), external_dependents.clone()));
        }
        impact_json.push(json!({
            "source": source,
            "name": manifest.name,
            "version": manifest.version,
            "sub_package": manifest.sub_package,
            "scope": format!("{:?}", manifest.scope),
            "registry": manifest.registry_handle,
            "repo": manifest.repo,
            "external_dependents": external_dependents,
            "installed_files": manifest.installed_files.len(),
        }));
    }

    let preflight = ux::PreflightSummary::new("Uninstall preflight")
        .row(
            "Scope override",
            scope_override
                .map_or_else(|| "None".to_string(), |s| format!("{s:?}"))
        )
        .row("Recursive", recursive.to_string())
        .row("Packages", manifests_to_uninstall.len().to_string())
        .row("Dangerous removals", dangerous.len().to_string())
        .row(
            "Estimated freed size",
            crate::pkg::utils::format_bytes(total_size_freed_bytes)
        );
    if !plan_json {
        ux::print_preflight(&preflight);
    }

    if explain && !plan_json {
        let mut report = ux::ExplainReport::new("Uninstall explanation");
        for manifest in &manifests_to_uninstall {
            let source = uninstall_source_str(manifest, &version_pinned);
            report = report.item(
                format!("{} [{}]", source, manifest.version),
                format!("reason={:?}", manifest.reason),
                Vec::new()
            );
        }
        if !dangerous.is_empty() {
            for (source, deps) in &dangerous {
                report = report.item(
                    source.clone(),
                    format!("blocks {} dependent(s)", deps.len()),
                    deps.iter()
                        .map(|dep| format!("dependent: {dep}"))
                        .collect::<Vec<_>>()
                );
            }
        }
        ux::print_explain(&report);
    }

    if plan_json {
        let plan = json!({
            "recursive": recursive,
            "scope_override": format!("{:?}", scope_override),
            "totals": {
                "packages": manifests_to_uninstall.len(),
                "dangerous_removals": dangerous.len(),
                "freed_bytes": total_size_freed_bytes,
            },
            "packages": impact_json,
        });
        ux::emit_plan_json_v1("uninstall", plan)?;
        return Ok(());
    }

    if !dangerous.is_empty() {
        println!(
            "\n{} Removing these packages will break dependents:",
            "Warning".yellow().bold()
        );
        for (source, deps) in &dangerous {
            println!("  - {}", source.cyan());
            for dep in deps {
                println!("    * {dep}");
            }
        }
        if !crate::utils::ask_for_confirmation(
            "Dangerous removal detected. Continue anyway?",
            yes
        ) {
            ux::print_transaction_summary(&ux::TransactionSummary {
                command: "uninstall".to_string(),
                success: 0,
                failed: 0,
                skipped: manifests_to_uninstall.len()
            });
            return Ok(());
        }
    }

    if dry_run {
        println!("\n{}", "Dry-run mode: no changes will be made.".yellow());
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "uninstall".to_string(),
            success: 0,
            failed: 0,
            skipped: manifests_to_uninstall.len()
        });
        return Ok(());
    }

    if !crate::utils::ask_for_confirmation(":: Proceed with removal?", yes) {
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "uninstall".to_string(),
            success: 0,
            failed: 0,
            skipped: manifests_to_uninstall.len()
        });
        return Ok(());
    }

    let mut transaction = transaction::begin()?;

    // Hooks that must see the packages before they go (removing a cache the
    // package's tools generated, say) run while the files are still there.
    let _ = crate::pkg::hooks::global::run_pre_transaction_hooks(
        &manifests_to_uninstall.iter().collect::<Vec<_>>(),
        "remove",
        scope_override.unwrap_or_default()
    );

    let mut failed_packages = Vec::new();
    let mut successfully_uninstalled = Vec::new();

    if let Some(pm) = plugin_manager {
        pm.set_context(scope_override.unwrap_or_default())?;
    }

    for manifest in &manifests_to_uninstall {
        let mut pkg_val = None;
        if let Some(pm) = plugin_manager {
            let v = pm
                .lua
                .to_value(manifest)
                .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
            pm.trigger_hook("on_pre_uninstall", Some(&v.clone()))?;
            pkg_val = Some(v);
        }

        let source_str = uninstall_source_str(manifest, &version_pinned);

        println!(
            "{} Uninstalling package '{}'...",
            "::".bold().blue(),
            source_str.blue().bold()
        );

        match pkg::uninstall::run(
            &source_str,
            scope_override,
            yes,
            false,
            false
        ) {
            Ok(uninstalled_manifest) => {
                if let Err(e) = transaction::record_operation(
                    &mut transaction,
                    types::TransactionOperation::Uninstall {
                        manifest: Box::new(uninstalled_manifest)
                    }
                ) {
                    eprintln!(
                        "Failed to record transaction operation for \
                         {source_str}: {e}"
                    );
                    failed_packages.push(source_str.clone());
                } else {
                    successfully_uninstalled.push(source_str.clone());
                    if let (Some(pm), Some(v)) = (plugin_manager, pkg_val) {
                        pm.trigger_hook_nonfatal("on_post_uninstall", Some(&v));
                    }
                    println!(
                        "\n{} Uninstallation complete.",
                        "Success:".green()
                    );
                }
            }
            Err(e) => {
                eprintln!("\nError: {e}");
                failed_packages.push(source_str.clone());
            }
        }
    }

    if !failed_packages.is_empty() {
        eprintln!("\nError: Uninstallation failed for some packages.");
        eprintln!("\n{} Rolling back changes...", "::".bold().yellow());
        if let Err(e) = transaction::rollback(&transaction.id) {
            eprintln!("\nCRITICAL: Rollback failed: {e}");
            let transaction_path =
                crate::pkg::utils::get_user_state_dir().map(|dir| {
                    dir.join("transactions")
                        .join(format!("{}.json", transaction.id))
                });
            eprintln!(
                "The system may be in an inconsistent state. The transaction \
                 log is at {}",
                transaction_path.map_or_else(
                    |_| format!("transaction {}", transaction.id),
                    |path| path.display().to_string()
                )
            );
        } else {
            println!("\n{} Rollback successful.", "Success:".green().bold());
        }
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "uninstall".to_string(),
            success: successfully_uninstalled.len(),
            failed: failed_packages.len(),
            skipped: 0
        });
        return Err(anyhow!(
            "Uninstallation failed for: {}",
            failed_packages.join(", ")
        ));
    }

    if let Ok(modified_files) = transaction::get_modified_files(&transaction.id)
    {
        let modified_packages =
            transaction::get_modified_packages(&transaction.id)
                .unwrap_or_default();
        let _ = crate::pkg::hooks::global::run_global_hooks(
            crate::pkg::hooks::global::HookWhen::PostTransaction,
            &modified_files,
            &modified_packages,
            "remove",
            scope_override.unwrap_or_default()
        );

        // Removing a kernel leaves its boot entry pointing at deleted files,
        // and the module index references a tree that is gone.
        let scope = scope_override.unwrap_or_default();
        if scope == zoi_core::types::Scope::System {
            let _ = zoi_system::kernel::sync_after_transaction(&modified_files);
        }

        // Dropping the package's alternative registrations is what lets two
        // implementations of the same command coexist: removing one must fall
        // back to the other, not leave a dangling link.
        if let Ok(changed) =
            zoi_core::alternatives::reconcile(&modified_packages)
        {
            crate::cmd::alt::announce_changes(&changed);
        }
    }

    if let Err(e) = transaction::commit(&transaction.id) {
        eprintln!("Warning: Failed to commit transaction: {e}");
    }

    if save
        && let Err(e) = zoi_project::config::remove_packages_from_config(
            &successfully_uninstalled
        )
    {
        eprintln!(
            "{}: Failed to remove packages from zoi.lua: {}",
            "Warning".yellow().bold(),
            e
        );
    }
    ux::print_transaction_summary(&ux::TransactionSummary {
        command: "uninstall".to_string(),
        success: successfully_uninstalled.len(),
        failed: 0,
        skipped: 0
    });
    Ok(())
}

/// Generates a unique string identity for a package to be removed.
fn removal_identity(manifest: &types::InstallManifest) -> String {
    if let Some(sub) = &manifest.sub_package {
        format!("{}@{}:{}", manifest.name, manifest.version, sub)
    } else {
        format!("{}@{}", manifest.name, manifest.version)
    }
}

/// Returns a rank for the scope to prioritize removal order.
fn scope_rank(scope: types::Scope) -> u8 {
    match scope {
        types::Scope::Project => 0,
        types::Scope::User => 1,
        types::Scope::System => 2
    }
}

/// Filters a list of dependents to find those that are NOT part of the current
/// removal set.
fn collect_external_dependents(
    removal_ids: &std::collections::HashSet<String>,
    dependents: Vec<String>
) -> Vec<String> {
    let mut external = dependents
        .into_iter()
        .filter(|dep| !removal_ids.contains(dep))
        .collect::<Vec<_>>();
    external.sort();
    external
}

/// Identity key for a manifest without the version, used to track
/// user-pinned `package@version` requests through the removal flow.
fn unversioned_key(manifest: &types::InstallManifest) -> String {
    format!(
        "{}|{}|{}|{}|{:?}",
        manifest.name,
        manifest.sub_package.as_deref().unwrap_or(""),
        manifest.repo,
        manifest.registry_handle,
        manifest.scope
    )
}

/// Builds the source string handed to the uninstaller.
///
/// `@version` is kept only for user-pinned entries: a pinned removal of the
/// active version rolls back to the previous stored version, while an
/// unpinned removal deletes the package completely.
fn uninstall_source_str(
    manifest: &types::InstallManifest,
    version_pinned: &HashSet<String>
) -> String {
    let mut source = if let Some(sub) = &manifest.sub_package {
        format!(
            "#{}@{}/{}:{}",
            manifest.registry_handle, manifest.repo, manifest.name, sub
        )
    } else {
        format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        )
    };
    if version_pinned.contains(&unversioned_key(manifest)) {
        use std::fmt::Write as _;
        let _ = write!(source, "@{}", manifest.version);
    }
    source
}

/// Resolves a package source string and adds the matching installed manifest to
/// the removal list.
///
/// A `package@version` pin resolves against the active install first and
/// falls back to versions kept in the store, so uninstalling a non-active
/// version works. Pinned entries are recorded in `version_pinned`.
///
/// # Errors
///
/// Returns an error if the package name is invalid or if the package is not
/// installed.
fn resolve_and_add_manifest(
    name: &str,
    installed_packages: &[types::InstallManifest],
    manifests_to_uninstall: &mut Vec<types::InstallManifest>,
    version_pinned: &mut HashSet<String>,
    scope_override: Option<types::Scope>,
    yes: bool
) -> Result<(), String> {
    let request = match pkg::resolve::parse_source_string(name) {
        Ok(req) => req,
        Err(e) => {
            return Err(format!("Error: Invalid package name '{name}': {e}"));
        }
    };

    let mut candidates: Vec<_> = installed_packages
        .iter()
        .filter(|m| {
            let name_matches = m.name == request.name;
            let sub_matches = m.sub_package == request.sub_package;
            let scope_matches =
                scope_override.is_none_or(|scope| m.scope == scope);
            let version_matches = request
                .version_spec
                .as_ref()
                .is_none_or(|version| m.version == *version);
            name_matches && sub_matches && scope_matches && version_matches
        })
        .collect();

    if let Some(repo) = &request.repo {
        candidates.retain(|m| m.repo == *repo);
    }
    if let Some(handle) = &request.handle {
        candidates.retain(|m| m.registry_handle == *handle);
    }

    // A pinned version that is no longer active lives only in the store.
    if candidates.is_empty()
        && let Some(pinned) = request.version_spec.as_deref()
        && let Some((stored, _)) = pkg::uninstall::find_stored_version_anywhere(
            &request,
            scope_override
        )
    {
        debug_assert_eq!(stored.version, pinned);
        version_pinned.insert(unversioned_key(&stored));
        manifests_to_uninstall.push(stored);
        return Ok(());
    }

    match candidates.len() {
        0 => Err(format!("Error: Package '{name}' is not installed.")),
        1 => {
            if let Some(first) = candidates.first() {
                if request.version_spec.is_some() {
                    version_pinned.insert(unversioned_key(first));
                }
                if !manifests_to_uninstall.iter().any(|m| {
                    m.name == first.name
                        && m.sub_package == first.sub_package
                        && m.repo == first.repo
                        && m.registry_handle == first.registry_handle
                        && m.version == first.version
                }) {
                    manifests_to_uninstall.push((*first).clone());
                }
            }
            Ok(())
        }
        _ => {
            let owned_candidates =
                candidates.into_iter().cloned().collect::<Vec<_>>();
            let chosen =
                crate::cmd::installed_select::choose_installed_manifest(
                    name,
                    &owned_candidates,
                    yes
                )
                .map_err(|e| format!("Error: {e}"))?;

            if !manifests_to_uninstall.iter().any(|m| {
                m.name == chosen.name
                    && m.sub_package == chosen.sub_package
                    && m.repo == chosen.repo
                    && m.registry_handle == chosen.registry_handle
                    && m.scope == chosen.scope
                    && m.version == chosen.version
            }) {
                if request.version_spec.is_some() {
                    version_pinned.insert(unversioned_key(&chosen));
                }
                manifests_to_uninstall.push(chosen);
            }
            Ok(())
        }
    }
}

/// Recursively finds dependency-reason packages that would become orphaned if
/// the target packages were removed.
///
/// # Errors
///
/// Returns an error if package dependencies cannot be parsed.
fn collect_recursive_uninstalls(
    manifests_to_uninstall: &mut Vec<types::InstallManifest>,
    installed_packages: &[types::InstallManifest]
) -> Result<()> {
    let mut changed = true;
    while changed {
        changed = false;
        let mut new_to_add = Vec::new();

        for manifest in manifests_to_uninstall.iter() {
            for dep_str in &manifest.installed_dependencies {
                if let Ok(dep) =
                    pkg::dependencies::parse_dependency_string(dep_str)
                    && dep.manager == "zoi"
                {
                    let Ok(dep_req) =
                        pkg::resolve::parse_source_string(dep.package)
                    else {
                        continue;
                    };

                    let matching_dep_manifests = installed_packages
                        .iter()
                        .filter(|m| {
                            m.name == dep_req.name
                                && m.sub_package == dep_req.sub_package
                                && dep_req
                                    .repo
                                    .as_ref()
                                    .is_none_or(|repo| m.repo == *repo)
                                && dep_req.handle.as_ref().is_none_or(
                                    |handle| m.registry_handle == *handle
                                )
                                && dep_req
                                    .version_spec
                                    .as_ref()
                                    .is_none_or(|version| m.version == *version)
                        })
                        .collect::<Vec<_>>();

                    if let [dm] = matching_dep_manifests.as_slice() {
                        if !matches!(
                            dm.reason,
                            types::InstallReason::Dependency { .. }
                        ) {
                            continue;
                        }

                        if manifests_to_uninstall.iter().any(|m| {
                            m.name == dm.name && m.sub_package == dm.sub_package
                        }) || new_to_add.iter().any(
                            |m: &&types::InstallManifest| {
                                m.name == dm.name
                                    && m.sub_package == dm.sub_package
                            }
                        ) {
                            continue;
                        }

                        let pkg_dir = pkg::local::get_package_dir(
                            dm.scope,
                            &dm.registry_handle,
                            &dm.repo,
                            &dm.name
                        )?;
                        let dependents_from_store =
                            pkg::local::get_dependents(&pkg_dir)?;
                        let dependents_from_db = pkg::db::get_dependents(
                            &dm.registry_handle,
                            &dm.name,
                            dm.sub_package.as_deref()
                        )?;

                        let mut all_dependents = HashSet::new();
                        for dep_id in dependents_from_store {
                            all_dependents.insert(dep_id);
                        }
                        for dep_pkg in dependents_from_db {
                            let dep_id = if let Some(sub) = &dep_pkg.sub_package
                            {
                                format!(
                                    "#{}@{}/{}@{}:{}",
                                    dep_pkg
                                        .registry_handle
                                        .as_deref()
                                        .unwrap_or("local"),
                                    dep_pkg.repo,
                                    dep_pkg.name,
                                    dep_pkg
                                        .version
                                        .as_deref()
                                        .unwrap_or("unknown"),
                                    sub
                                )
                            } else {
                                format!(
                                    "#{}@{}/{}@{}",
                                    dep_pkg
                                        .registry_handle
                                        .as_deref()
                                        .unwrap_or("local"),
                                    dep_pkg.repo,
                                    dep_pkg.name,
                                    dep_pkg
                                        .version
                                        .as_deref()
                                        .unwrap_or("unknown")
                                )
                            };
                            all_dependents.insert(dep_id);
                        }

                        let all_dependents_will_be_removed =
                            all_dependents.iter().all(|dep_id| {
                                manifests_to_uninstall.iter().any(|m| {
                                    let m_id_short =
                                        if let Some(sub) = &m.sub_package {
                                            format!(
                                                "{}@{}:{}",
                                                m.name, m.version, sub
                                            )
                                        } else {
                                            format!("{}@{}", m.name, m.version)
                                        };
                                    let m_id_full =
                                        if let Some(sub) = &m.sub_package {
                                            format!(
                                                "#{}@{}/{}@{}:{}",
                                                m.registry_handle,
                                                m.repo,
                                                m.name,
                                                m.version,
                                                sub
                                            )
                                        } else {
                                            format!(
                                                "#{}@{}/{}@{}",
                                                m.registry_handle,
                                                m.repo,
                                                m.name,
                                                m.version
                                            )
                                        };
                                    *dep_id == m_id_short
                                        || *dep_id == m_id_full
                                })
                            });

                        if all_dependents_will_be_removed {
                            new_to_add.push(dm);
                            changed = true;
                        }
                    }
                }
            }
        }

        for nm in new_to_add {
            manifests_to_uninstall.push(nm.clone());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::collect_external_dependents;

    #[test]
    fn dangerous_removal_ignores_dependents_in_same_removal_set() {
        let mut removal_ids = HashSet::new();
        removal_ids.insert("foo@1.0.0".to_string());

        let external = collect_external_dependents(
            &removal_ids,
            vec![
                "foo@1.0.0".to_string(),
                "bar@2.0.0".to_string(),
                "baz@3.0.0".to_string(),
            ]
        );

        assert_eq!(
            external,
            vec!["bar@2.0.0".to_string(), "baz@3.0.0".to_string()]
        );
    }

    #[test]
    fn dangerous_removal_dependents_are_sorted_for_stable_output() {
        let removal_ids = HashSet::new();
        let external = collect_external_dependents(
            &removal_ids,
            vec!["c@1".to_string(), "a@1".to_string(), "b@1".to_string()]
        );
        assert_eq!(
            external,
            vec!["a@1".to_string(), "b@1".to_string(), "c@1".to_string()]
        );
    }
}
