//! Logic for the `uninstall` command.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Command-line arguments for the `uninstall` command.
pub mod args;

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use mlua::LuaSerdeExt;
use serde_json::json;
use walkdir::WalkDir;
use zoi_core::progress::{self, Code, Phase, State};
use zoi_core::screen::Live;
use zoi_install::split;

use crate::cmd::{listing, utils, ux};
use crate::pkg::uninstall::plan::{Installed, same_package};
use crate::pkg::uninstall::{needed_error, unversioned_manifest_source};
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
        // the project's `resolve_fallback_scope()`: a project directory
        // defaults to the project scope (unless its zoi.lua sets
        // `local = false`), otherwise user.
        scope_override = Some(zoi_project::config::resolve_fallback_scope());
    }

    if scope_override == Some(types::Scope::Project) {
        zoi_core::utils::current_dir()?;
    }
    if save && scope_override != Some(types::Scope::Project) {
        return Err(anyhow!(
            "The --save flag can only be used with project-scoped uninstalls."
        ));
    }

    // The plan and each package look at what is installed.
    let _kept_manifests = pkg::local::keep_manifests();
    let mut installed_packages = pkg::local::get_installed_packages()?;
    split::take_over_reasons(&mut installed_packages);

    let mut manifests_to_uninstall: Vec<types::InstallManifest> = Vec::new();
    // Identities (without version) the user explicitly pinned with
    // `package@version`. Only pinned entries keep `@version` in the source
    // passed to the uninstaller: pinned removal of the active version rolls
    // back to the previous stored version, while unpinned removal deletes
    // the package completely.
    let mut version_pinned: HashSet<String> = HashSet::new();
    let mut failed_resolution = false;

    let expanded_names = utils::expand_split_packages(
        package_names,
        "Uninstalling",
        scope_override
    )?;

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
        return Err(Code::NotInstalled.mark(anyhow!(
            "Failed to resolve some packages for uninstallation."
        )));
    }

    let installed = Installed::new(installed_packages)?;
    // Removing a pinned version may only go back to an older one: such a
    // package stays, and so does what it needs.
    let going = |manifests: &[types::InstallManifest]| {
        manifests
            .iter()
            .filter(|m| !version_pinned.contains(&unversioned_key(m)))
            .cloned()
            .collect::<Vec<_>>()
    };
    if recursive {
        let unneeded =
            installed.unneeded_without(&going(&manifests_to_uninstall));
        for manifest in unneeded {
            if !manifests_to_uninstall
                .iter()
                .any(|m| same_package(m, &manifest))
            {
                manifests_to_uninstall.push(manifest);
            }
        }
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

    // Whatever order they were named in, each package goes before those it
    // needs.
    let manifests_to_uninstall =
        installed.removal_order(manifests_to_uninstall);
    let removing = going(&manifests_to_uninstall);

    let sizes: Vec<u64> =
        manifests_to_uninstall.iter().map(installed_size).collect();
    let total_size_freed_bytes: u64 = sizes.iter().sum();

    if !plan_json {
        let config = pkg::config::read_config().unwrap_or_default();
        let packages = listed(&manifests_to_uninstall, &sizes, &config);
        removal_listing(&packages, total_size_freed_bytes).print();
    }

    // Packages that others, which stay, still need.
    let mut dangerous = Vec::new();
    let mut impact_json = Vec::new();
    for manifest in &manifests_to_uninstall {
        let needed_by = installed.needed_by(manifest, &removing);
        let external_dependents: Vec<String> = needed_by
            .iter()
            .map(pkg::local::installed_manifest_source)
            .collect();

        let source = uninstall_source_str(manifest, &version_pinned);

        if !needed_by.is_empty() {
            dangerous.push((manifest, needed_by));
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
        .row("Still needed by others", dangerous.len().to_string())
        .row(
            "Estimated freed size",
            crate::pkg::utils::format_bytes(total_size_freed_bytes)
        );
    if !plan_json && zoi_core::screen::shows_details() {
        ux::print_preflight(&preflight);
    }

    if explain && !plan_json {
        let mut report = ux::ExplainReport::new("Uninstall explanation");
        for manifest in &manifests_to_uninstall {
            let source = uninstall_source_str(manifest, &version_pinned);
            report = report.item(
                format!("{} [{}]", source, manifest.version),
                match &manifest.reason {
                    types::InstallReason::Direct => {
                        "installed directly".to_string()
                    }
                    types::InstallReason::Dependency { parent } => {
                        format!("installed as a dependency of {parent}")
                    }
                },
                Vec::new()
            );
        }
        if !dangerous.is_empty() {
            for (manifest, deps) in &dangerous {
                report = report.item(
                    unversioned_manifest_source(manifest),
                    format!("blocks {} dependent(s)", deps.len()),
                    deps.iter()
                        .map(|dep| {
                            format!(
                                "dependent: {}",
                                pkg::local::installed_manifest_source(dep)
                            )
                        })
                        .collect::<Vec<_>>()
                );
            }
        }
        ux::print_explain(&report);
    }

    if plan_json {
        let plan = json!({
            "recursive": recursive,
            "scope_override": scope_override.map(|s| format!("{s:?}")),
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

    installed.protection().check(&removing)?;

    // Refused before anything changes: removing them would leave the
    // packages that need them broken.
    if !dangerous.is_empty() {
        for (manifest, needed_by) in &dangerous {
            eprintln!("\n{}", needed_error(manifest, needed_by));
        }
        return Err(Code::Dependencies.mark(anyhow!(
            "Nothing was removed: other packages need {} of the packages.",
            dangerous.len()
        )));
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

    if !crate::utils::confirm_command(REMOVAL_QUESTION, yes)? {
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "uninstall".to_string(),
            success: 0,
            failed: 0,
            skipped: manifests_to_uninstall.len()
        });
        return Ok(());
    }

    remove_all(
        &manifests_to_uninstall,
        &version_pinned,
        scope_override.unwrap_or_default(),
        save,
        yes,
        plugin_manager,
        "uninstall"
    )
}

/// What is asked before packages are removed.
pub(crate) const REMOVAL_QUESTION: &str = "\n:: Remove these packages?";

/// How the installed packages `manifests`, which take `sizes` bytes, are
/// listed.
pub(crate) fn listed(
    manifests: &[types::InstallManifest],
    sizes: &[u64],
    config: &types::Config
) -> Vec<listing::Package> {
    manifests
        .iter()
        .zip(sizes)
        .map(|(manifest, &size)| {
            listing::Package::of_manifest(manifest, size, config)
        })
        .collect()
}

/// The list of what a removal of `packages` does, for the user to agree to.
/// It frees `freed` bytes.
pub(crate) fn removal_listing(
    packages: &[listing::Package],
    freed: u64
) -> listing::Listing {
    let mut list = listing::Listing::default();
    list.table("Remove", listing::Kind::Going, packages);
    let unknown = listing::unknown_note(packages);
    list.total("Frees", format!("{}{unknown}", listing::size(freed)));
    list
}

/// How many bytes the installed package `manifest` takes: as it says, or
/// what its files take now.
pub(crate) fn installed_size(manifest: &types::InstallManifest) -> u64 {
    if let Some(size) = manifest.installed_size.filter(|&size| size > 0) {
        return size;
    }
    let Ok(version_dir) = pkg::local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    ) else {
        return 0;
    };
    let size_of = |file: &String| {
        let path =
            pkg::utils::expand_placeholders(file, &version_dir, manifest.scope)
                .ok()?;
        let path = Path::new(&path);
        if !path.is_dir() {
            return fs::metadata(path).ok().map(|metadata| metadata.len());
        }
        let files = WalkDir::new(path)
            .into_iter()
            .filter_map(|entry| entry.ok()?.metadata().ok())
            .filter(walkdir::Metadata::is_file);
        Some(files.map(|metadata| metadata.len()).sum())
    };
    manifest.installed_files.iter().filter_map(size_of).sum()
}

/// Removes `manifests`, in the order given and already confirmed, as one
/// transaction: a snapshot when configured, the hooks before and after, and
/// everything put back if one of them cannot be removed. `command` names
/// the command for the summary.
///
/// Packages in `version_pinned` (see [`uninstall_source_str`]) go back to
/// their previous stored version if there is one.
///
/// # Errors
///
/// Returns an error if a package cannot be removed, or a step after the
/// removal fails.
pub(crate) fn remove_all(
    manifests_to_uninstall: &[types::InstallManifest],
    version_pinned: &HashSet<String>,
    scope: types::Scope,
    save: bool,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>,
    command: &str
) -> Result<()> {
    // A snapshot of `/` before system packages go, when the `snapshots`
    // setting asks for one (held until the removal ends).
    let _snapshot = manifests_to_uninstall
        .iter()
        .any(|m| m.scope == types::Scope::System)
        .then(|| {
            let mut names: Vec<&str> = manifests_to_uninstall
                .iter()
                .map(|m| m.name.as_str())
                .collect();
            names.sort_unstable();
            names.dedup();
            crate::cmd::snapshot::PreSnapshot::take(
                zoi_system::snapshot::Trigger::Uninstall,
                &format!("zoi {command} {}", names.join(" "))
            )
        })
        .transpose()?;

    // A plugin can refuse a removal, so all of them are asked before the
    // first package goes.
    let mut plugin_values = Vec::new();
    if let Some(pm) = plugin_manager {
        pm.set_context(scope)?;
        for manifest in manifests_to_uninstall {
            let value = pm
                .lua
                .to_value(manifest)
                .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
            pm.trigger_hook("on_pre_uninstall", Some(&value))?;
            plugin_values.push(value);
        }
    }

    // Looked up while their sub-packages are there, which they are found by.
    let mut wholes = split::lost(manifests_to_uninstall);
    // Ctrl+C from here on puts back what was removed.
    let _interrupts = crate::interrupt::start_change();
    progress::plan(
        manifests_to_uninstall
            .iter()
            .map(|manifest| (progress_name(manifest), 0))
    );
    progress::phase(Phase::Change);
    let mut transaction = transaction::begin()?;

    // Hooks that must see the packages before they go (removing a cache the
    // package's tools generated, say) run while the files are still there.
    crate::cmd::post_transaction::run_pre_transaction_hooks(
        &manifests_to_uninstall.iter().collect::<Vec<_>>(),
        "remove",
        scope
    );

    let mut failed_packages = Vec::new();
    let mut successfully_uninstalled = Vec::new();
    let live = Live::new("Removing", manifests_to_uninstall.len());

    // Noted together. What is not on its own turn: a kept older version is no
    // part of the transaction, and a file can be missing.
    let active: Vec<&types::InstallManifest> = manifests_to_uninstall
        .iter()
        .filter(|manifest| {
            pkg::uninstall::installed_build(manifest).is_none_or(|active| {
                pkg::uninstall::same_build(&active, manifest)
            })
        })
        .collect();
    transaction::record_pending_removals(&mut transaction, &active)
        .context("could not write the transaction log")?;
    // Written once, before the transaction is committed or rolled back.
    let records = pkg::recorder::Batch::open();
    let outside = pkg::uninstall::keep_outside_files();
    for (index, manifest) in manifests_to_uninstall.iter().enumerate() {
        let source_str = uninstall_source_str(manifest, version_pinned);
        if zoi_core::process::stop_requested() {
            eprintln!("\nInterrupted before '{source_str}' was removed.");
            progress::note_failure(
                &Code::Cancelled.mark(anyhow!("interrupted"))
            );
            failed_packages.push(source_str);
            break;
        }

        let _step = live.step(&source_str);
        if !zoi_core::screen::is_condensed() {
            println!(
                "{} Uninstalling package '{}'...",
                "::".bold().blue(),
                source_str.blue().bold()
            );
        }

        let pinned = version_pinned.contains(&unversioned_key(manifest));
        match remove_in(&mut transaction, manifest, pinned, yes) {
            Ok(()) => {
                successfully_uninstalled.push(source_str.clone());
                if let (Some(pm), Some(value)) =
                    (plugin_manager, plugin_values.get(index))
                {
                    pm.trigger_hook_nonfatal("on_post_uninstall", Some(value));
                }
                if !zoi_core::screen::is_condensed() {
                    println!(
                        "\n{} Uninstallation complete.",
                        "Success:".green()
                    );
                }
                live.advance();
            }
            Err(failure) => {
                eprintln!("\nError: {:#}", failure.error);
                failed_packages.push(source_str.clone());
                // Everything is put back, so there is no point in going on.
                break;
            }
        }
    }
    drop((records, outside));
    if failed_packages.is_empty() {
        live.summarize("Removed", successfully_uninstalled.len());
    } else {
        drop(live);
    }

    if !failed_packages.is_empty() {
        eprintln!("\nError: Uninstallation failed for some packages.");
        eprintln!("\n{} Rolling back changes...", "::".bold().yellow());
        if let Err(e) = crate::cmd::post_transaction::rollback(&transaction.id)
        {
            eprintln!("\nCRITICAL: Rollback failed: {e}");
            let transaction_path =
                crate::pkg::utils::get_user_state_dir().map(|dir| {
                    dir.join("transactions")
                        .join(format!("{}.jsonl", transaction.id))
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
            command: command.to_string(),
            success: successfully_uninstalled.len(),
            failed: failed_packages.len(),
            skipped: 0
        });
        return Err(anyhow!(
            "Uninstallation failed for: {}",
            failed_packages.join(", ")
        ));
    }

    // Global hooks, alternatives and, for a removed kernel, its boot entry
    // and module index.
    let mut problems = if transaction.operations.is_empty() {
        // Only kept versions went, which nothing uses.
        progress::keep_changes();
        Vec::new()
    } else {
        crate::cmd::post_transaction::run(&transaction.id, scope)
    };

    if let Err(e) = crate::cmd::post_transaction::commit(&transaction.id) {
        eprintln!("{} Failed to commit transaction: {e}", "Error:".red());
        problems.push(format!("the transaction was not committed: {e}"));
        wholes.clear();
    }
    // Only now: a rollback brings back the sub-packages, not this.
    problems.extend(remove_rests(&wholes, yes));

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
        command: command.to_string(),
        success: successfully_uninstalled.len(),
        failed: 0,
        skipped: 0
    });
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The packages were removed",
            &problems
        ));
    }
    Ok(())
}

/// A package that was not removed.
pub(crate) struct Failure {
    /// Why.
    pub(crate) error: anyhow::Error,
    /// Whether nothing of it was removed.
    pub(crate) is_untouched: bool
}

/// Removes the package of `manifest` as a part of `transaction`, which can
/// undo it then. With `pinned` its previous stored version takes its place,
/// if there is one.
///
/// # Errors
///
/// Returns why it was not removed, or not recorded.
pub(crate) fn remove_in(
    transaction: &mut types::Transaction,
    manifest: &types::InstallManifest,
    pinned: bool,
    yes: bool
) -> Result<(), Failure> {
    // An older version kept in the store is not the installed package:
    // undoing its removal would install it over that one.
    let is_kept_version = pkg::uninstall::installed_build(manifest)
        .is_some_and(|active| !pkg::uninstall::same_build(&active, manifest));
    // Written before anything is removed, so an interrupted removal is
    // undone on the next run.
    let missing = transaction::undo::missing_files(manifest);
    let pending = transaction::removal_pending(manifest)
        .and_then(|pending| {
            if !is_kept_version {
                transaction::record_pending(transaction, pending.clone())?;
            }
            Ok(pending)
        })
        .map_err(|e| Failure {
            error: e.context("could not write the transaction log"),
            is_untouched: true
        })?;

    let package = progress_name(manifest);
    let version = manifest.store_version();
    progress::package(&package, &version, State::Remove);
    let removed = if pinned {
        let source =
            format!("{}@{version}", unversioned_manifest_source(manifest));
        pkg::uninstall::run(&source, Some(manifest.scope), yes, false, false)
    } else {
        pkg::uninstall::remove_planned(manifest, yes, false)
    };
    let removed = match removed {
        Ok(removed) => removed,
        Err(error) => {
            progress::package_failed(&package, &version, &error);
            // Only when it was refused before anything was removed. What
            // is half removed stays noted, for the rollback to put back.
            let is_untouched = !is_kept_version
                && transaction::undo::missing_files(manifest) == missing;
            if is_untouched
                && let Err(e) =
                    transaction::clear_pending(transaction, &pending)
            {
                eprintln!("Failed to update the transaction log: {e}");
            }
            return Err(Failure {
                error,
                is_untouched
            });
        }
    };
    progress::package(&package, &version, State::Done);
    if is_kept_version {
        return Ok(());
    }
    transaction::record_operation(
        transaction,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(removed)
        }
    )
    .map_err(|e| Failure {
        error: e.context("could not write the transaction log"),
        is_untouched: false
    })
}

/// Removes what is left of `wholes`, whose last sub-packages were removed (see
/// [`remove_rest_of`]). Returns what could not be.
pub(crate) fn remove_rests(
    wholes: &[types::InstallManifest],
    yes: bool
) -> Vec<String> {
    wholes
        .iter()
        .filter_map(|whole| {
            let e = remove_rest_of(whole, yes).err()?;
            Some(format!(
                "what is left of the earlier '{}' {} was not removed: {e:#}",
                whole.name,
                whole.store_version()
            ))
        })
        .collect()
}

/// Removes what is left of the package `whole`, which was installed in one
/// piece before it was split (see [`split::lost`]), unless a sub-package of it
/// is still installed: the files of a missing one stay for the next update
/// then.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or it cannot be
/// removed.
fn remove_rest_of(whole: &types::InstallManifest, yes: bool) -> Result<()> {
    let installed = pkg::local::get_installed_manifests_in_scope(whole.scope)?;
    if installed
        .iter()
        .any(|m| split::is_piece_of_installed(m, whole))
    {
        return Ok(());
    }
    println!(
        "{} Removing what is left of the earlier '{}' {}...",
        "::".bold().blue(),
        whole.name.cyan(),
        whole.store_version()
    );
    pkg::uninstall::remove_rest_of(whole, yes, false)
}

/// How [`progress`] names the package of `manifest`.
pub(crate) fn progress_name(manifest: &types::InstallManifest) -> String {
    progress::package_name(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref()
    )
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
    let mut source = unversioned_manifest_source(manifest);
    if version_pinned.contains(&unversioned_key(manifest)) {
        use std::fmt::Write as _;
        // The full version: another revision can be the active one.
        let _ = write!(source, "@{}", manifest.store_version());
    }
    source
}

/// The error for `name`, which is not installed in the scope looked at (any,
/// without one). Says so when another version is, or when it is in another
/// scope.
fn not_installed(
    request: &pkg::resolve::PackageRequest,
    name: &str,
    installed_packages: &[types::InstallManifest],
    scope: Option<types::Scope>
) -> String {
    let named = |m: &&types::InstallManifest| {
        m.name.eq_ignore_ascii_case(&request.name)
            && (request.sub_package.is_none()
                || m.sub_package == request.sub_package)
    };
    // It is there, but not that version.
    if let Some(version) = &request.version_spec {
        let builds: Vec<String> = installed_packages
            .iter()
            .filter(named)
            .filter(|m| scope.is_none_or(|scope| m.scope == scope))
            .map(|m| {
                zoi_core::version::display_version(
                    m.epoch,
                    &m.version,
                    &m.revision
                )
            })
            .collect();
        if !builds.is_empty() {
            return format!(
                "Error: Version {version} of '{}' is not installed, but {} is.",
                request.name,
                builds.join(" and ")
            );
        }
    }
    let elsewhere = installed_packages.iter().find(named);
    elsewhere.map_or_else(
        || format!("Error: Package '{name}' is not installed."),
        |m| {
            let scope = format!("{:?}", m.scope).to_lowercase();
            format!(
                "Error: Package '{name}' is not installed here, but '{}' is \
                 in the {scope} scope. Add --scope {scope} to remove it.",
                unversioned_manifest_source(m)
            )
        }
    )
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
            let name_matches = m.name.eq_ignore_ascii_case(&request.name);
            let sub_matches = m.sub_package == request.sub_package;
            let scope_matches =
                scope_override.is_none_or(|scope| m.scope == scope);
            let version_matches =
                request.version_spec.as_ref().is_none_or(|version| {
                    pkg::install::versions::accepts(version, &m.store_version())
                });
            name_matches && sub_matches && scope_matches && version_matches
        })
        .collect();

    if let Some(repo) = &request.repo {
        candidates.retain(|m| m.repo.eq_ignore_ascii_case(repo));
    }
    if let Some(handle) = &request.handle {
        candidates.retain(|m| m.registry_handle.eq_ignore_ascii_case(handle));
    }

    // A pinned version that is no longer active lives only in the store.
    if candidates.is_empty()
        && request.version_spec.is_some()
        && let Some((stored, _)) = pkg::uninstall::find_stored_version_anywhere(
            &request,
            scope_override
        )
    {
        version_pinned.insert(unversioned_key(&stored));
        manifests_to_uninstall.push(stored);
        return Ok(());
    }

    match candidates.len() {
        0 => Err(not_installed(
            &request,
            name,
            installed_packages,
            scope_override
        )),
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
