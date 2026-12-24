use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use colored::Colorize;
use dialoguer::MultiSelect;
use dialoguer::theme::ColorfulTheme;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
use serde_json::json;

use crate::cmd::{utils as cmd_utils, ux};
use crate::pkg::install::pipeline;
use crate::pkg::merge::handle_backup_files;
use crate::pkg::uninstall::plan::Installed;
use crate::pkg::uninstall::unversioned_manifest_source;
use crate::pkg::{
    config, db, hooks, install, local, pin, resolve, transaction, types
};

/// Outcome of attempting to update a single package.
///
/// The targeted `update` loop aggregates these so it can print one summary
/// for all requested packages instead of one per package.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateOutcome {
    /// The package was upgraded to a newer version.
    Updated,
    /// Nothing changed (already up to date, pinned, dry run, or aborted).
    Skipped
}

/// The packages a registry replaces and retires, read once per update.
struct RegistryMoves {
    /// Recipes that declare `replaces` or `sub_replaces`, with their entries.
    replacing: Vec<(
        types::Package,
        std::path::PathBuf,
        Vec<zoi_resolver::moved::ReplacesEntry>
    )>,
    /// The entries of the registry's `obsolete.yaml`.
    obsolete: Vec<zoi_resolver::moved::Obsolete>
}

/// Moves installed packages that another package now replaces, and offers
/// to remove obsolete ones, before updating (see `zoi_resolver::moved`).
///
/// A replaced package (named by another recipe's `replaces`, within its
/// version range) is replaced by installing the new package, handing over
/// its dependents and install reason, and removing it; files the new package
/// installed over it are kept. An obsolete package (listed in its registry's
/// `obsolete.yaml`) is removed if nothing depends on it and the user agrees.
///
/// `only` restricts this to the named packages (a targeted update).
fn apply_moves_and_obsoletes(
    scope: Option<types::Scope>,
    only: Option<&[String]>,
    yes: bool,
    dry_run: bool
) -> Result<()> {
    use zoi_install::pubgrub::version_in_range;
    use zoi_resolver::moved::package_id;

    let installed = match scope {
        Some(s) => local::get_installed_manifests_in_scope(s)?,
        None => local::get_installed_packages()?
    };
    let requests: Option<Vec<resolve::PackageRequest>> = only.map(|names| {
        names
            .iter()
            .filter_map(|n| resolve::parse_source_string(n).ok())
            .collect()
    });
    let mut registries: HashMap<String, Option<RegistryMoves>> = HashMap::new();

    for m in installed {
        if let Some(requests) = &requests
            && !requests.iter().any(|r| {
                r.name.eq_ignore_ascii_case(&m.name)
                    && r.repo
                        .as_deref()
                        .is_none_or(|repo| repo.eq_ignore_ascii_case(&m.repo))
            })
        {
            continue;
        }
        let moves =
            registries
                .entry(m.registry_handle.clone())
                .or_insert_with(|| {
                    let dir = resolve::registry_dir(&m.registry_handle).ok()?;
                    if !dir.is_dir() {
                        return None;
                    }
                    Some(RegistryMoves {
                        replacing: zoi_resolver::moved::replacing_packages(
                            &dir
                        ),
                        obsolete: zoi_resolver::moved::load_obsolete(&dir)
                            .unwrap_or_else(|e| {
                                eprintln!("{}: {e}", "Warning".yellow());
                                Vec::new()
                            })
                    })
                });
        let Some(moves) = moves else {
            continue;
        };
        let sub = m.sub_package.as_deref();
        let old_id = package_id(&m.repo, &m.name, sub);
        let in_range = |matcher: &zoi_resolver::moved::PackageMatcher| {
            matcher.names(&m.registry_handle, Some(&m.repo), &m.name, sub)
                && version_in_range(&m.version, matcher.version_req.as_deref())
        };
        let package_dir = local::get_package_dir(
            m.scope,
            &m.registry_handle,
            &m.repo,
            &m.name
        )?;

        if let Some(obsolete) =
            moves.obsolete.iter().find(|o| in_range(&o.matcher))
        {
            println!(
                "{} {} {} is obsolete{}: {}",
                "::".bold().yellow(),
                old_id.cyan(),
                m.version,
                obsolete
                    .date
                    .as_deref()
                    .map(|d| format!(" since {d}"))
                    .unwrap_or_default(),
                obsolete.reason
            );
            let dependents: Vec<String> =
                Installed::new(local::get_installed_packages()?)?
                    .needed_by(&m, &[])
                    .iter()
                    .map(local::installed_manifest_source)
                    .collect();
            if !dependents.is_empty() {
                println!(
                    "   Kept, as other packages depend on it: {}",
                    dependents.join(", ")
                );
            } else if dry_run {
                println!("   Would remove it.");
            } else if crate::pkg::utils::ask_for_confirmation(
                &format!("Remove {old_id}?"),
                yes
            ) {
                crate::pkg::uninstall::run(
                    &unversioned_manifest_source(&m),
                    Some(m.scope),
                    yes,
                    false,
                    false
                )?;
            }
            continue;
        }

        let replacements: Vec<(&types::Package, Option<&str>)> = moves
            .replacing
            .iter()
            .filter(|(pkg, ..)| {
                !(pkg.name.eq_ignore_ascii_case(&m.name)
                    && pkg.repo.eq_ignore_ascii_case(&m.repo))
            })
            .filter_map(|(pkg, _, entries)| {
                let entry = entries.iter().find(|e| in_range(&e.matcher))?;
                Some((pkg, entry.new_sub(sub)))
            })
            .collect();
        let (new_pkg, new_sub) = match replacements.as_slice() {
            [] => continue,
            [replacement] => *replacement,
            several => {
                println!(
                    "{} {} {} was replaced by several packages: {}. Install \
                     the one you need, then remove it.",
                    "::".bold().yellow(),
                    old_id.cyan(),
                    m.version,
                    several
                        .iter()
                        .map(|(p, new_sub)| {
                            package_id(&p.repo, &p.name, *new_sub)
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                continue;
            }
        };
        let new_id = package_id(&new_pkg.repo, &new_pkg.name, new_sub);
        println!(
            "{} {} {} was moved to {}.",
            "::".bold().yellow(),
            old_id.cyan(),
            m.version,
            new_id.green()
        );
        if dry_run {
            println!("   Would install {new_id} and remove {old_id}.");
            continue;
        }
        if !crate::pkg::utils::ask_for_confirmation(
            &format!("Replace {old_id} with {new_id}?"),
            yes
        ) {
            continue;
        }

        // 1. Install the replacement into the same scope. Its `replaces` lets
        //    it take over the old package's files.
        let source = format!("#{}{}", m.registry_handle, new_id);
        let install_scope = match m.scope {
            types::Scope::User => crate::cli::InstallScope::User,
            types::Scope::System => crate::cli::InstallScope::System,
            types::Scope::Project => crate::cli::InstallScope::Project
        };
        crate::cmd::install::run(
            std::slice::from_ref(&source),
            None,
            false,
            false,
            yes,
            Some(install_scope),
            false,
            false,
            false,
            false,
            false,
            None,
            false,
            None,
            false,
            false,
            false,
            false,
            3,
            false,
            false,
            true,
            None
        )?;

        // 2. Hand over its dependents and install reason.
        let new_dir = local::get_package_dir(
            m.scope,
            &m.registry_handle,
            &new_pkg.repo,
            &new_pkg.name
        )?;
        for dependent in local::get_dependents(&package_dir)? {
            local::add_dependent(&new_dir, &dependent)?;
        }
        if !matches!(m.reason, types::InstallReason::Direct)
            && let Some(new_manifest) =
                local::find_installed_manifests_matching(
                    &resolve::parse_source_string(&source)?,
                    m.scope
                )?
                .into_iter()
                .next()
        {
            local::update_manifest_reason(&new_manifest, m.reason.clone())?;
            if let Ok(conn) = db::open_connection("local") {
                let mut db_pkg = new_pkg.clone();
                db_pkg.scope = m.scope;
                db_pkg.sub_package.clone_from(&new_manifest.sub_package);
                let _ = db::update_package(
                    &conn,
                    &db_pkg,
                    &m.registry_handle,
                    Some(m.scope),
                    new_manifest.sub_package.as_deref(),
                    Some(&m.reason)
                );
            }
            let _ = crate::pkg::recorder::update_package_reason(
                &new_manifest,
                &m.reason
            );
        }

        // 3. Remove the old package; files the replacement owns are kept.
        crate::pkg::uninstall::remove_replaced(&m, yes, false)?;
    }
    Ok(())
}

/// The installed build among `targets` (the packages an upgrade replaces)
/// that `node` is the new build of, if any.
fn target_of<'a>(
    node: &install::resolver::InstallNode,
    targets: &'a [types::InstallManifest]
) -> Option<&'a types::InstallManifest> {
    targets.iter().find(|t| {
        t.name.eq_ignore_ascii_case(&node.pkg.name)
            && t.repo.eq_ignore_ascii_case(&node.pkg.repo)
            && t.sub_package == node.sub_package
    })
}

/// `name` or `name:sub`, for messages.
fn manifest_label(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    }
}

/// The installed builds in `scope` that a request to update `new_pkg` from
/// the registry `handle` means: the sub-package it names (`sub`), or, when
/// it names none, the package itself. For a split package that is its
/// default sub-package if installed, else any installed one: an upgrade
/// takes the other installed sub-packages along (see [`upgrade_targets`]).
///
/// # Errors
///
/// Returns an error if the installed packages of the scope cannot be read.
pub fn installed_to_update(
    sub: Option<&str>,
    new_pkg: &types::Package,
    handle: &str,
    scope: types::Scope
) -> Result<Vec<types::InstallManifest>> {
    let mut installed = local::get_installed_manifests_in_scope(scope)?;
    installed.retain(|m| {
        m.name.eq_ignore_ascii_case(&new_pkg.name)
            && m.repo.eq_ignore_ascii_case(&new_pkg.repo)
            && m.registry_handle.eq_ignore_ascii_case(handle)
    });
    let of_sub = |wanted: Option<&str>| -> Vec<types::InstallManifest> {
        installed
            .iter()
            .filter(|m| m.sub_package.as_deref() == wanted)
            .cloned()
            .collect()
    };
    if sub.is_some() {
        return Ok(of_sub(sub));
    }
    for wanted in [None, new_pkg.effective_sub_package(None)] {
        let found = of_sub(wanted);
        if !found.is_empty() {
            return Ok(found);
        }
    }
    installed.sort_by(|a, b| a.sub_package.cmp(&b.sub_package));
    installed.truncate(1);
    Ok(installed)
}

/// The installations an upgrade of the installed package `manifest`
/// replaces: `manifest` itself and, for a sub-package of a split package,
/// every other sub-package of that package installed in the same scope that
/// `new_pkg` (its new version, at `new_version`) still provides and is
/// newer for.
///
/// The sub-packages of a package share its store directory and its single
/// `latest` link, so they are upgraded together: upgrading one alone would
/// point `latest` at a version directory without the others, hiding them.
///
/// # Errors
///
/// Returns an error if the installed packages of the scope cannot be read.
pub fn upgrade_targets(
    manifest: &types::InstallManifest,
    new_pkg: &types::Package,
    new_version: &str
) -> Result<Vec<types::InstallManifest>> {
    let mut targets = vec![manifest.clone()];
    if manifest.sub_package.is_none() {
        return Ok(targets);
    }
    for sibling in local::get_installed_manifests_in_scope(manifest.scope)? {
        let Some(sub) = &sibling.sub_package else {
            continue;
        };
        if sibling.sub_package == manifest.sub_package
            || !sibling.name.eq_ignore_ascii_case(&manifest.name)
            || !sibling.repo.eq_ignore_ascii_case(&manifest.repo)
            || !sibling
                .registry_handle
                .eq_ignore_ascii_case(&manifest.registry_handle)
            || new_pkg
                .sub_packages
                .as_ref()
                .is_some_and(|subs| !subs.contains(sub))
            || !zoi_core::version::is_newer(
                zoi_core::version::FullVersion::new(
                    sibling.epoch,
                    &sibling.version,
                    &sibling.revision
                ),
                zoi_core::version::FullVersion::new(
                    new_pkg.epoch,
                    new_version,
                    &new_pkg.revision
                )
            )
        {
            continue;
        }
        targets.push(sibling);
    }
    Ok(targets)
}

/// The request for the installed package `manifest`, without a version:
/// `#handle@repo/name[:sub]`.
fn unversioned_source(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!(
            "#{}@{}/{}:{sub}",
            manifest.registry_handle, manifest.repo, manifest.name
        ),
        None => format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        )
    }
}

/// Keeps the install reason of the build an upgrade replaced (`old`) on
/// the new build `new`: in its manifest, its lockfile entry and `new`
/// itself. The installer records the resolver's reason, and the resolver
/// makes every package it is asked for a direct install, which would turn
/// each upgraded dependency into an explicitly installed package.
pub fn keep_install_reason(
    old: &types::InstallManifest,
    new: &mut types::InstallManifest
) {
    if new.reason == old.reason {
        return;
    }
    new.reason = old.reason.clone();
    // Without root the system store is written by `zoi helper
    // finish-upgrade` (see `finish_upgrades`).
    if zoi_core::utils::system_scope_needs_escalation(new.scope) {
        return;
    }
    write_install_reason(new, &old.reason);
}

/// Writes `new`'s (kept) install reason to its manifest and lockfile entry.
fn write_install_reason(
    new: &types::InstallManifest,
    reason: &types::InstallReason
) {
    if let Err(e) = local::write_manifest(new) {
        eprintln!(
            "{}: could not keep the install reason of '{}': {e}",
            "Warning".yellow(),
            manifest_label(new)
        );
    }
    let _ = crate::pkg::recorder::update_package_reason(new, reason);
}

/// Removes the dependent links the replaced build `old` recorded on its
/// dependencies (`#handle@repo/name[:sub]@old-version`); the new build
/// linked itself when it was installed. A build of the same version (a new
/// revision) has the same link, which is kept.
pub fn unlink_old_build(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) {
    let old_id = local::installed_manifest_source(old);
    if old_id.eq_ignore_ascii_case(&local::installed_manifest_source(new)) {
        return;
    }
    for dependency in &old.installed_dependencies {
        let Some(source) = dependency.strip_prefix("zoi:") else {
            continue;
        };
        let Ok(mut request) = resolve::parse_source_string(source) else {
            continue;
        };
        request.version_spec = None;
        let Ok(installed) =
            local::find_installed_manifests_matching(&request, old.scope)
        else {
            continue;
        };
        for dep in installed {
            if let Ok(dir) = local::get_package_dir(
                dep.scope,
                &dep.registry_handle,
                &dep.repo,
                &dep.name
            ) {
                let _ = local::remove_dependent(&dir, &old_id);
            }
        }
    }
}

/// Installs an upgrade's dependency graph in `transaction`.
///
/// Each node is recorded as pending before it is installed, then as an
/// operation: an upgrade of the installed build among `targets` it
/// replaces, or an install for a package the upgrade adds (a new
/// dependency), so rolling the transaction back removes what it added as
/// well as restoring what it replaced. Upgraded packages keep their install
/// reason (see [`keep_install_reason`]).
///
/// Returns each replaced build with its new one.
///
/// # Errors
///
/// Returns an error if a package fails to install, the transaction log
/// cannot be written, or a target got no new build; what was installed is
/// recorded, for the caller to roll back.
fn install_upgrade_graph(
    graph: &install::resolver::DependencyGraph,
    install_plan: &HashMap<String, install::plan::InstallAction>,
    targets: &[types::InstallManifest],
    transaction: &Mutex<types::Transaction>,
    m: &MultiProgress,
    yes: bool,
    verbose: bool
) -> Result<Vec<(types::InstallManifest, types::InstallManifest)>> {
    let lock = || {
        transaction
            .lock()
            .map_err(|e| anyhow!("mutex poisoned: {e}"))
    };
    // Ordering is checked before anything starts.
    graph.toposort()?;
    let node = |pkg_id: &str| {
        graph.nodes.get(pkg_id).ok_or_else(|| {
            anyhow!("Package node '{pkg_id}' missing from graph")
        })
    };
    let action = |pkg_id: &str| {
        install_plan
            .get(pkg_id)
            .ok_or_else(|| anyhow!("Install action missing for '{pkg_id}'"))
    };
    // Each package is downloaded, verified and installed as soon as it and
    // its dependencies are ready (see `zoi_install::pipeline`); a system
    // upgrade verifies every archive before changing anything.
    let mut tasks: Vec<pipeline::Task> = graph
        .nodes
        .keys()
        .filter_map(|id| {
            let lane = match install_plan.get(id)? {
                install::plan::InstallAction::DownloadAndInstall(_) => {
                    pipeline::Lane::Download
                }
                _ => pipeline::Lane::Jobs
            };
            Some(pipeline::Task {
                id: id.clone(),
                deps: graph
                    .adj
                    .get(id)
                    .map(|deps| deps.iter().cloned().collect())
                    .unwrap_or_default(),
                lane
            })
        })
        .collect();
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let gate = if graph
        .nodes
        .values()
        .any(|node| node.pkg.scope == types::Scope::System)
        || targets.iter().any(|t| t.scope == types::Scope::System)
    {
        pipeline::Gate::VerifyFirst
    } else {
        pipeline::Gate::Overlap
    };
    let upgrades = Mutex::new(Vec::new());
    pipeline::run(
        &tasks,
        gate,
        pipeline::Workers::from_config(),
        |pkg_id| {
            install::installer::prepare_node(
                node(pkg_id)?,
                action(pkg_id)?,
                Some(m),
                None,
                verbose,
                false
            )
        },
        |_| Ok(()),
        |pkg_id, prepared| {
            let node = node(pkg_id)?;
            let target = target_of(node, targets);
            let intent = if target.is_some() {
                "upgrade"
            } else {
                "install"
            };
            transaction::record_pending(&mut *lock()?, node.pending(intent)?)?;
            let mut installed = install::installer::install_prepared_node(
                node,
                &prepared,
                Some(m),
                yes,
                true,
                true,
                verbose
            )?;
            if let Some(old) = target {
                keep_install_reason(old, &mut installed);
                transaction::record_operation(
                    &mut *lock()?,
                    types::TransactionOperation::Upgrade {
                        old_manifest: Box::new(old.clone()),
                        new_manifest: Box::new(installed.clone())
                    }
                )?;
                upgrades
                    .lock()
                    .map_err(|e| anyhow!("mutex poisoned: {e}"))?
                    .push((old.clone(), installed));
            } else {
                transaction::record_operation(
                    &mut *lock()?,
                    types::TransactionOperation::Install {
                        manifest: Box::new(installed)
                    }
                )?;
            }
            Ok(())
        }
    )
    .map_err(pipeline::failures_to_error)?;
    let upgrades = upgrades
        .into_inner()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
    if let Some(missing) = targets.iter().find(|t| {
        !upgrades.iter().any(|(old, _)| {
            old.name == t.name
                && old.repo == t.repo
                && old.sub_package == t.sub_package
        })
    }) {
        return Err(anyhow!(
            "no new version of '{}' was installed",
            manifest_label(missing)
        ));
    }
    Ok(upgrades)
}

/// What is left to do once an upgrade of one package (its sub-packages
/// included) is committed: the changed configuration is carried over, the
/// replaced builds' dependent links are removed, the database records the
/// new builds with their old install reasons, old versions are cleaned up
/// and the post-upgrade hooks run.
///
/// # Errors
///
/// Returns an error if the configuration cannot be carried over, old
/// versions cannot be cleaned up, or a post-upgrade hook fails.
fn finish_upgrades(
    upgrades: &[(types::InstallManifest, types::InstallManifest)],
    new_pkg: &types::Package,
    quiet: bool
) -> Result<()> {
    let store_work = FinishUpgrade {
        upgrades: upgrades.to_vec(),
        rollback: new_pkg.rollback,
        hooks: new_pkg.hooks.clone(),
        quiet,
        write_reasons: false
    };
    let escalate = upgrades.iter().any(|(_, new)| {
        zoi_core::utils::system_scope_needs_escalation(new.scope)
    });
    if escalate {
        crate::pkg::helper::run_helper_as_root(
            "finish-upgrade",
            &FinishUpgrade {
                write_reasons: true,
                ..store_work
            }
        )?;
    } else {
        finish_upgrades_in_store(&store_work)?;
    }

    for (old_manifest, new_manifest) in upgrades {
        if let Ok(conn) = db::open_connection("local") {
            let _ = db::update_package(
                &conn,
                new_pkg,
                &new_manifest.registry_handle,
                Some(new_manifest.scope),
                new_manifest.sub_package.as_deref(),
                Some(&old_manifest.reason)
            );
        }
    }
    Ok(())
}

/// The store side of finishing an upgrade, run as root through `zoi helper
/// finish-upgrade` when the system store needs it.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct FinishUpgrade {
    /// Each replaced build with its new one.
    pub upgrades: Vec<(types::InstallManifest, types::InstallManifest)>,
    /// The recipe's `rollback` flag (keep previous versions; unset means
    /// the global setting).
    pub rollback: Option<bool>,
    /// The new recipe's hooks (post-upgrade runs here).
    pub hooks: Option<types::Hooks>,
    /// Print less.
    pub quiet: bool,
    /// Write the kept install reasons too (they could not be written
    /// without root).
    pub write_reasons: bool
}

/// Carries changed configuration over, removes the replaced builds'
/// dependent links, cleans old versions up and runs the post-upgrade hooks:
/// everything that writes the store.
///
/// # Errors
///
/// Returns an error if the configuration cannot be carried over, old
/// versions cannot be cleaned up, or a post-upgrade hook fails.
pub fn finish_upgrades_in_store(work: &FinishUpgrade) -> Result<()> {
    let quiet = work.quiet;
    for (old_manifest, new_manifest) in &work.upgrades {
        if work.write_reasons {
            write_install_reason(new_manifest, &old_manifest.reason);
        }
        if let Some(backup_files) = &old_manifest.backup {
            if !quiet {
                println!(
                    "Restoring configuration for {}...",
                    manifest_label(old_manifest).cyan()
                );
            }
            let old_version_dir = local::get_package_version_dir(
                old_manifest.scope,
                &old_manifest.registry_handle,
                &old_manifest.repo,
                &old_manifest.name,
                &old_manifest.store_version()
            )?;
            let new_version_dir = local::get_package_version_dir(
                new_manifest.scope,
                &new_manifest.registry_handle,
                &new_manifest.repo,
                &new_manifest.name,
                &new_manifest.store_version()
            )?;
            handle_backup_files(
                &old_version_dir,
                &new_version_dir,
                backup_files,
                old_manifest.scope
            )?;
        }

        unlink_old_build(old_manifest, new_manifest);
    }

    let Some((_, new_manifest)) = work.upgrades.first() else {
        return Ok(());
    };
    cleanup_old_versions(
        &new_manifest.name,
        new_manifest.scope,
        &new_manifest.repo,
        &new_manifest.registry_handle,
        work.rollback
    )?;

    if let Some(hooks) = &work.hooks {
        hooks::run_hooks(
            hooks,
            hooks::HookType::PostUpgrade,
            new_manifest.scope
        )?;
    }
    Ok(())
}

/// Runs a package's pre-upgrade hooks, as root through `zoi helper
/// pre-upgrade-hooks` when a system package is upgraded without root.
///
/// # Errors
///
/// Returns an error if a hook fails.
fn run_pre_upgrade_hooks(
    hooks: &types::Hooks,
    scope: types::Scope
) -> Result<()> {
    if zoi_core::utils::system_scope_needs_escalation(scope) {
        crate::pkg::helper::run_helper_as_root("pre-upgrade-hooks", hooks)
    } else {
        hooks::run_hooks(hooks, hooks::HookType::PreUpgrade, scope)
    }
}

/// Drops every package that is already installed from an upgrade's
/// dependency graph, except the ones being upgraded (`targets`).
///
/// The resolver returns the whole dependency tree; without this, upgrading
/// one package reinstalled every dependency, as `zoi install` would never
/// do. A dependency that is out of date is upgraded as its own candidate
/// (unless it is pinned). Edges from a dropped package are moved to the
/// root, as `zoi install` does, so the remaining packages still install in
/// order.
fn drop_installed_dependencies(
    graph: &mut install::resolver::DependencyGraph,
    targets: &[types::InstallManifest],
    scope: types::Scope
) -> Result<()> {
    let mut to_remove = Vec::new();
    for (pkg_id, node) in &graph.nodes {
        if target_of(node, targets).is_some() {
            continue;
        }
        let request = zoi_resolver::resolve::PackageRequest {
            handle: None,
            repo: (!node.pkg.repo.is_empty())
                .then(|| node.pkg.repo.to_lowercase()),
            name: node.pkg.name.to_lowercase(),
            sub_package: node.sub_package.clone(),
            version_spec: None
        };
        if !local::find_installed_manifests_matching(&request, scope)?
            .is_empty()
        {
            to_remove.push(pkg_id.clone());
        }
    }
    for pkg_id in to_remove {
        graph.nodes.remove(&pkg_id);
        if let Some(children) = graph.adj.remove(&pkg_id)
            && let Some(root_children) = graph.adj.get_mut("$root")
        {
            root_children.extend(children);
        }
        if let Some(root_children) = graph.adj.get_mut("$root") {
            root_children.remove(&pkg_id);
        }
    }
    Ok(())
}

/// The primary high-level orchestration for the `zoi update` command.
///
/// This function handles:
/// - Batch Updates: When `--all` is specified, it scans all installed packages.
/// - Targeted Updates: Updates specific packages provided by name.
/// - Advisory Deltas: Calculates and displays changes in security
///   vulnerabilities.
/// - Cleanup: Automatically removes old versions after a successful upgrade (if
///   rollbacks are not required).
///
/// Per-package failures are printed inline as they happen; a single summary
/// with the aggregated counts is printed at the end.
///
/// # Errors
///
/// Returns an error if the package names cannot be expanded, or if any of the
/// requested packages failed to update.
pub fn run(
    all: bool,
    package_names: &[String],
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<()> {
    run_scoped(
        None,
        all,
        package_names,
        yes,
        dry_run,
        explain,
        plan_json,
        verbose,
        interactive
    )
}

/// Same as [`run`], restricted to packages installed in `scope`.
///
/// `None` keeps the historical behaviour: targeted updates look in the user
/// and system scopes, and `--all` considers every installed package.
///
/// # Errors
///
/// Returns an error if the package names cannot be expanded, or if any of the
/// requested packages failed to update.
pub fn run_scoped(
    scope: Option<types::Scope>,
    all: bool,
    package_names: &[String],
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<()> {
    if download_only() && !all {
        return Err(anyhow!("--download-only works with --all"));
    }
    // Packages that were moved, renamed or retired are dealt with first, so
    // the update below sees their replacements.
    if !plan_json && !download_only() {
        apply_moves_and_obsoletes(
            scope,
            (!all).then_some(package_names),
            yes,
            dry_run
        )?;
    }

    if all {
        return run_update_all_logic(
            scope,
            yes,
            dry_run,
            explain,
            plan_json,
            verbose,
            interactive
        );
    }

    if plan_json && !dry_run {
        return Err(anyhow!("--plan-json requires --dry-run"));
    }

    // Each sub-package upgrade takes its installed siblings along (see
    // `upgrade_targets`), so one is enough per package.
    let mut seen_split_packages = HashSet::new();
    let expanded_package_names: Vec<String> =
        cmd_utils::expand_split_packages(package_names, "Updating", None)?
            .into_iter()
            .filter(|name| {
                let Ok(request) = resolve::parse_source_string(name) else {
                    return true;
                };
                request.sub_package.is_none()
                    || seen_split_packages.insert((
                        request.handle,
                        request.repo,
                        request.name.to_lowercase()
                    ))
            })
            .collect();

    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;

    // Each package is upgraded in a transaction of its own; the global
    // hooks, alternatives and kernel steps run once for all of them, after
    // the last one (and each pre-transaction hook once).
    let batch = (expanded_package_names.len() > 1 && !dry_run && !plan_json)
        .then(crate::cmd::post_transaction::Batch::open);
    // One snapshot of `/` for all of them, before the first one changes.
    let _snapshot = batch
        .is_some()
        .then(crate::cmd::snapshot::PreSnapshot::session);

    for (i, package_name) in expanded_package_names.iter().enumerate() {
        if i > 0 {
            println!();
        }
        match run_update_single_logic(
            package_name,
            scope,
            yes,
            dry_run,
            explain,
            plan_json,
            verbose
        ) {
            Ok(UpdateOutcome::Updated) => succeeded += 1,
            Ok(UpdateOutcome::Skipped) => skipped += 1,
            Err(e) => {
                eprintln!(
                    "{}: Failed to update '{}': {}",
                    "Error".red().bold(),
                    package_name,
                    e
                );
                failed += 1;
            }
        }
    }
    let problems = batch
        .map(crate::cmd::post_transaction::Batch::finish)
        .unwrap_or_default();

    if !package_names.is_empty() && !dry_run && !plan_json {
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "update".to_string(),
            success: succeeded,
            failed,
            skipped
        });
    }

    if failed > 0 {
        return Err(anyhow!(
            "{failed} of {} package(s) failed to update.",
            expanded_package_names.len()
        ));
    }
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The packages were upgraded",
            &problems
        ));
    }
    Ok(())
}

/// Whether `request` names an installed package that came from a local
/// archive or recipe (registry `local`) rather than a registry.
fn installed_from_local_file(request: &str) -> bool {
    let Ok(mut request) = resolve::parse_source_string(request) else {
        return false;
    };
    request.version_spec = None;
    [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ]
    .into_iter()
    .any(|scope| {
        local::find_installed_manifests_matching(&request, scope).is_ok_and(
            |found| found.iter().any(|m| m.registry_handle == "local")
        )
    })
}

/// Prints the `--plan-json` plan of a single-package update that has
/// nothing to do: no package, and why (`pinned`, `up_to_date`).
///
/// # Errors
///
/// Returns an error if the plan cannot be written.
fn emit_no_update_plan(
    package_name: &str,
    dry_run: bool,
    reason: &str
) -> Result<()> {
    ux::emit_plan_json_v1(
        "update",
        json!({
            "dry_run": dry_run,
            "request": package_name,
            "skipped": reason,
            "package": null,
        })
    )
}

/// Logic for updating a single package.
///
/// Returns whether the package was upgraded or skipped (already up to date,
/// pinned, dry run, or aborted by the user).
fn run_update_single_logic(
    package_name: &str,
    scope: Option<types::Scope>,
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool
) -> Result<UpdateOutcome> {
    if !plan_json {
        println!(
            "{} Resolving dependencies for '{}'...",
            "::".bold().blue(),
            package_name.cyan()
        );
    }

    let (new_pkg, new_version, _, _, registry_handle, _, _) =
        resolve::resolve_package_and_version(package_name, None, true, yes)
            .map_err(|e| {
                if installed_from_local_file(package_name) {
                    anyhow!(
                        "'{package_name}' was installed from a local archive \
                         or recipe, which no registry updates. Install the \
                         new file to upgrade it: zoi install <file>"
                    )
                } else {
                    e
                }
            })?;

    // `zoi pin` records the package's name: the request may be `@repo/name`,
    // `name:sub` or another spelling of it. A lock that keeps a version or
    // forbids the package leaves it alone; one that holds it to a range
    // only when the new version is outside it.
    if let Some(lock) = pin::lock_for(&new_pkg.name)?
        && (lock.kind != pin::LockKind::Range
            || !lock.allows(&new_version, |v, req| {
                install::pubgrub::version_in_range(v, Some(req))
            }))
    {
        if plan_json {
            emit_no_update_plan(package_name, dry_run, "pinned")?;
        } else {
            println!(
                "Package '{}' is {} (zoi pin). Skipping update.",
                package_name.yellow(),
                lock.describe()
            );
        }
        return Ok(UpdateOutcome::Skipped);
    }

    let request = resolve::parse_source_string(package_name)?;
    let search_scopes: &[types::Scope] = match scope {
        Some(types::Scope::User) => &[types::Scope::User],
        Some(types::Scope::System) => &[types::Scope::System],
        Some(types::Scope::Project) => &[types::Scope::Project],
        None => &[types::Scope::User, types::Scope::System]
    };
    let mut candidates = Vec::new();
    for search_scope in search_scopes {
        candidates.extend(installed_to_update(
            request.sub_package.as_deref(),
            &new_pkg,
            registry_handle.as_deref().unwrap_or("local"),
            *search_scope
        )?);
    }

    let old_manifest = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        yes
    )
    .map_err(|e| {
        if candidates.is_empty() {
            anyhow!(
                "Package '{package_name}' is not installed. Use 'zoi install' \
                 instead."
            )
        } else {
            e
        }
    })?;

    // Only a newer build is an update: a registry that went back to an
    // older version or revision (or a lower epoch) is not one.
    if !zoi_core::version::is_newer(
        zoi_core::version::FullVersion::new(
            old_manifest.epoch,
            &old_manifest.version,
            &old_manifest.revision
        ),
        zoi_core::version::FullVersion::new(
            new_pkg.epoch,
            &new_version,
            &new_pkg.revision
        )
    ) {
        if plan_json {
            emit_no_update_plan(package_name, dry_run, "up_to_date")?;
        } else {
            println!("\nPackage '{package_name}' is already up to date.");
        }
        return Ok(UpdateOutcome::Skipped);
    }

    if !plan_json {
        println!("{} Looking for conflicts...", "::".bold().blue());
    }

    let targets = upgrade_targets(&old_manifest, &new_pkg, &new_version)?;
    // A split package named without a sub-package: the installed one is
    // asked for, not the ones a new install would bring.
    let first_source = if request.sub_package.is_none()
        && old_manifest.sub_package.is_some()
    {
        let source = unversioned_source(&old_manifest);
        match &request.version_spec {
            Some(version) => format!("{source}@{version}"),
            None => source
        }
    } else {
        package_name.to_string()
    };
    let sources: Vec<String> = std::iter::once(first_source)
        .chain(targets.iter().skip(1).map(unversioned_source))
        .collect();
    let (mut graph, non_zoi_deps) =
        install::resolver::resolve_dependency_graph(
            &sources,
            Some(old_manifest.scope),
            true,
            yes,
            false,
            None,
            true,
            None
        )?;
    drop_installed_dependencies(&mut graph, &targets, old_manifest.scope)?;

    // A new build that drops a library installed packages need breaks
    // them; name them before anything changes.
    let breaks = install::abi_check::planned_breaks(&graph);
    if !breaks.is_empty() {
        eprintln!(
            "{} Updating {package_name} breaks installed packages:\n{}",
            "Warning:".yellow().bold(),
            install::abi_check::describe(&breaks).trim_end()
        );
        if !dry_run && !yes && !plan_json {
            let proceed = dialoguer::Confirm::new()
                .with_prompt("Update anyway?")
                .default(false)
                .interact()
                .unwrap_or(false);
            if !proceed {
                return Err(anyhow!(
                    "Update aborted: it would break installed packages."
                ));
            }
        }
    }

    if !plan_json {
        println!("{} Checking available disk space...", "::".bold().blue());
    }

    if !dry_run {
        let pkgs_to_check: Vec<(&types::Package, Option<&str>)> = graph
            .nodes
            .values()
            .map(|n| (&n.pkg, n.sub_package.as_deref()))
            .collect();
        install::preflight::check_for_conflicts(&pkgs_to_check, yes)?;
        for (pkg, _) in &pkgs_to_check {
            if !install::util::display_updates(pkg, yes)? {
                return Err(anyhow!("Update aborted by user."));
            }
        }
        install::preflight::check_policy_compliance(&graph)?;
        // ZoiOS-only dependencies the host provides are not installed.
        install::preflight::check_zoios_compliance(&graph)?;
        install::preflight::check_scope_compliance(&graph)?;
        install::preflight::check_for_vulnerabilities(&graph, yes)?;

        let m_for_conflict_check = MultiProgress::new();
        install::preflight::check_file_conflicts(
            &graph,
            yes,
            &m_for_conflict_check
        )?;
        let _ = m_for_conflict_check.clear();
    }

    let install_plan =
        install::plan::create_install_plan(&graph.nodes, None, false)?;

    let mut total_download_size: u64 = 0;
    let mut total_installed_size_diff: i64 = 0;
    let mut packages_to_upgrade = Vec::new();
    let config = config::read_config().unwrap_or_default();

    for (pkg_id, node) in &graph.nodes {
        let target = target_of(node, &targets);
        let is_requested = target.is_some();

        let request_source = local::package_source_string(
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref(),
            &node.version
        );
        let request = resolve::parse_source_string(&request_source)?;
        let installed = local::find_installed_manifests_matching(
            &request,
            old_manifest.scope
        )?;

        let (current_version_display, needs_update) = if installed.is_empty() {
            if let Some(target) = target {
                let display = if target.revision == "1" {
                    target.version.clone()
                } else {
                    format!("{}-{}", target.version, target.revision)
                };
                (Some(display), true)
            } else {
                (None, true)
            }
        } else {
            let m = installed
                .first()
                .ok_or_else(|| anyhow!("installed list unexpectedly empty"))?;
            let display = if m.revision == "1" {
                m.version.clone()
            } else {
                format!("{}-{}", m.version, m.revision)
            };
            (
                Some(display),
                zoi_core::version::is_newer(
                    zoi_core::version::FullVersion::new(
                        m.epoch,
                        &m.version,
                        &m.revision
                    ),
                    zoi_core::version::FullVersion::new(
                        node.pkg.epoch,
                        &node.version,
                        &node.revision
                    )
                )
            )
        };

        if needs_update {
            let (down_size, inst_size) = install::util::get_package_sizes(
                &node.pkg,
                &node.registry_handle,
                &node.version
            );
            total_download_size += down_size;

            let old_size = installed
                .first()
                .and_then(|m| m.installed_size)
                .unwrap_or(0);
            total_installed_size_diff += inst_size as i64 - old_size as i64;

            let display_name = ux::format_display_name(
                &node.registry_handle,
                &node.pkg.repo,
                &node.pkg.name,
                node.sub_package.as_deref(),
                &config
            );

            let new_version_display = if node.revision == "1" {
                node.version.clone()
            } else {
                format!("{}-{}", node.version, node.revision)
            };

            packages_to_upgrade.push((
                display_name,
                current_version_display,
                new_version_display,
                pkg_id.clone(),
                !is_requested
            ));
        }
    }

    if !plan_json {
        println!(
            "\n{} Packages ({})\n",
            "::".bold().blue(),
            packages_to_upgrade.len()
        );
    }

    for (name, old_ver, new_ver, pkg_id, is_dep) in &packages_to_upgrade {
        let transition = if let Some(old) = old_ver {
            format!(
                "{} -> {}",
                format!("{name}@{old}").cyan(),
                format!("{name}@{new_ver}").cyan()
            )
        } else {
            format!("{} (new dependency)", format!("{name}@{new_ver}").cyan())
        };
        if !plan_json {
            println!("  {transition}");
        }

        if *is_dep {
            let node = graph.nodes.get(pkg_id).ok_or_else(|| {
                anyhow!("Package node '{pkg_id}' missing from graph")
            })?;
            let pkg_dir = local::get_package_dir(
                old_manifest.scope,
                &node.registry_handle,
                &node.pkg.repo,
                &node.pkg.name
            )?;
            if let Ok(dependents) = local::get_dependents(&pkg_dir) {
                let external_dependents: Vec<_> = dependents
                    .into_iter()
                    .filter(|dep_id| !graph.nodes.contains_key(dep_id))
                    .collect();

                if !external_dependents.is_empty() && !plan_json {
                    println!(
                        "   {} Updating {} may affect: {}",
                        "Warning:".bold().yellow(),
                        node.pkg.name.cyan(),
                        external_dependents.join(", ").dimmed()
                    );
                }
            }
        }
    }

    let down_str = zoi_core::utils::format_bytes(total_download_size);
    let net_str = zoi_core::utils::format_size_diff(total_installed_size_diff);

    if !plan_json {
        println!("\nTotal Download Size: {down_str:>10}");
        println!("Net Upgrade Size:    {net_str:>10}");
    }

    if verbose && !plan_json {
        let preflight = ux::PreflightSummary::new("Update preflight")
            .row("Candidates", packages_to_upgrade.len().to_string())
            .row("Scope", format!("{:?}", old_manifest.scope))
            .row("Download size", &down_str)
            .row("Net size", &net_str);
        ux::print_preflight(&preflight);
    }

    if explain && !plan_json {
        let mut report = ux::ExplainReport::new("Update explanation");
        report = report.item(
            new_pkg.name.clone(),
            format!(
                "selected because newer version {} is available over \
                 installed {}",
                new_version, old_manifest.version
            ),
            Vec::new()
        );
        if let Ok((old_adv, new_adv)) = advisory_counts(
            &old_manifest.registry_handle,
            &new_pkg.name,
            old_manifest.sub_package.as_deref(),
            zoi_core::version::FullVersion::new(
                old_manifest.epoch,
                &old_manifest.version,
                &old_manifest.revision
            ),
            zoi_core::version::FullVersion::new(
                new_pkg.epoch,
                &new_version,
                &new_pkg.revision
            )
        ) {
            report = report.item(
                "advisories",
                format!(
                    "old={}, new={}, delta={}",
                    old_adv,
                    new_adv,
                    (new_adv as i64 - old_adv as i64)
                ),
                Vec::new()
            );
        }
        ux::print_explain(&report);
    }

    if plan_json {
        let plan = json!({
            "dry_run": dry_run,
            "package": {
                "name": new_pkg.name,
                "sub_package": old_manifest.sub_package,
                "registry": old_manifest.registry_handle,
                "repo": old_manifest.repo,
                "scope": format!("{:?}", old_manifest.scope),
                "from_version": old_manifest.version,
                "to_version": new_version,
                "download_bytes": total_download_size,
                "net_size_bytes": total_installed_size_diff,
            }
        });
        ux::emit_plan_json_v1("update", plan)?;
        return Ok(UpdateOutcome::Skipped);
    }

    if dry_run {
        println!(
            "\n{} Dry-run: update plan above would be executed.",
            "::".bold().yellow()
        );
        return Ok(UpdateOutcome::Skipped);
    }

    println!();
    let prompt = if packages_to_upgrade.len() > 1 {
        "Do you want to upgrade these packages?".to_string()
    } else {
        format!("Update from {} to {}?", old_manifest.version, new_version)
    };

    if !crate::utils::ask_for_confirmation(&prompt, yes) {
        return Ok(UpdateOutcome::Skipped);
    }

    perform_transaction(
        &graph,
        &install_plan,
        &non_zoi_deps,
        old_manifest.scope,
        yes,
        verbose,
        &targets,
        &new_pkg,
        plan_json
    )?;
    Ok(UpdateOutcome::Updated)
}

/// Executes the transactional part of the update process.
///
/// This involves creating a transaction, installing the new versions of
/// `targets` (and the dependencies they newly need), recording the
/// operations, and committing the transaction. A failure rolls everything
/// back.
fn perform_transaction(
    graph: &install::resolver::DependencyGraph,
    install_plan: &HashMap<String, install::plan::InstallAction>,
    non_zoi_deps: &[String],
    scope: types::Scope,
    yes: bool,
    verbose: bool,
    targets: &[types::InstallManifest],
    new_pkg_ref: &types::Package,
    plan_json: bool
) -> Result<()> {
    // A snapshot of `/` before system packages change, when the `snapshots`
    // setting asks for one (held until the update ends).
    let _snapshot = (scope == types::Scope::System).then(|| {
        let mut names: Vec<&str> =
            targets.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        crate::cmd::snapshot::PreSnapshot::take(
            zoi_system::snapshot::Trigger::Update,
            &format!("zoi update {}", names.join(" "))
        )
    });
    let transaction = Mutex::new(transaction::begin()?);
    let transaction_id = transaction
        .lock()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?
        .id
        .clone();
    let m = MultiProgress::new();

    // Preserve the current kernel before any file is removed. Must precede the
    // install loop: upgrading the kernel package deletes the previous version,
    // and with it the last copy of the kernel this machine booted from.
    if targets
        .iter()
        .any(crate::cmd::post_transaction::updates_running_kernel)
    {
        crate::cmd::post_transaction::retain_kernels_before_upgrade();
    }
    // Hooks that must see the old version before it is replaced.
    crate::cmd::post_transaction::run_pre_transaction_hooks(
        &targets.iter().collect::<Vec<_>>(),
        "upgrade",
        scope
    );
    if plan_json {
        m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    if let Some(hooks) = &new_pkg_ref.hooks {
        run_pre_upgrade_hooks(hooks, scope)?;
    }

    // Pre-install dependencies (non-zoi)
    if !non_zoi_deps.is_empty() {
        let processed_deps = Mutex::new(HashSet::new());
        let mut installed_deps_ext = Vec::new();
        for dep_str in non_zoi_deps {
            let dep =
                crate::pkg::dependencies::parse_dependency_string(dep_str)?;
            crate::pkg::install::dep_install::install_dependency(
                &dep,
                "update",
                scope,
                yes,
                false,
                &processed_deps,
                &mut installed_deps_ext,
                Some(&m)
            )?;
        }
    }

    let upgrades = match install_upgrade_graph(
        graph,
        install_plan,
        targets,
        &transaction,
        &m,
        yes,
        verbose
    ) {
        Ok(upgrades) => upgrades,
        Err(e) => {
            eprintln!("\nError: Update failed. Rolling back...");
            crate::cmd::post_transaction::rollback(&transaction_id)?;
            return Err(anyhow!("Update failed: {e}"));
        }
    };

    // Global hooks, alternatives and, for a kernel, its initramfs and boot
    // entries. Steps after the upgrade that failed: the command fails with
    // them.
    let problems = crate::cmd::post_transaction::run(&transaction_id, scope);
    transaction::commit(&transaction_id)?;

    finish_upgrades(&upgrades, new_pkg_ref, plan_json)?;

    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The package was upgraded",
            &problems
        ));
    }
    Ok(())
}

/// An installed package `zoi update --all` found an update for.
#[derive(Clone)]
struct UpdateCandidate {
    /// The installed package, as a source (`#handle@repo/name[:sub]`).
    source: String,
    /// The registry's newer package.
    new_pkg: types::Package,
    /// Its version.
    new_version: String,
    /// What is installed.
    old_manifest: types::InstallManifest,
    /// Advisories affecting the installed build.
    old_advisories: usize,
    /// Advisories affecting the update.
    new_advisories: usize,
    /// Bytes to download.
    download_size: u64,
    /// Installed size of the update.
    new_installed_size: u64
}

/// Set by `zoi update --download-only` (see [`set_download_only`]).
static DOWNLOAD_ONLY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Makes `zoi update` (with `--all`) only download and verify the archives
/// of the updates into the archive cache, changing nothing: what zoid's
/// offline updates prepare, for `zoi --offline update` to install at the
/// next boot.
pub fn set_download_only(download_only: bool) {
    DOWNLOAD_ONLY.store(download_only, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `zoi update` only downloads (see [`set_download_only`]).
fn download_only() -> bool {
    DOWNLOAD_ONLY.load(std::sync::atomic::Ordering::Relaxed)
}

/// The environment variable a `zoi update --all` that updated Zoi itself
/// first sets for the new Zoi it re-executes: the sources of the updates
/// the user approved, one per line, to update without asking again. Its
/// presence also keeps the new Zoi from updating itself first again.
pub const SELF_UPDATE_ENV: &str = "ZOI_UPDATE_AFTER_SELF_UPDATE";

/// The updates a parent `zoi update --all` approved before updating Zoi
/// itself and re-executing (see [`SELF_UPDATE_ENV`]); `None` when this run
/// was not started that way.
fn approved_by_parent() -> Option<Vec<String>> {
    std::env::var(SELF_UPDATE_ENV).ok().map(|list| {
        list.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    })
}

/// The running Zoi, when it is an installed package `zoi update --all`
/// should update first (see [`self_update_first`]).
struct SelfPackage {
    /// The running binary, as started: the path the new build replaces.
    exe: std::path::PathBuf,
    /// Its repository, scope and registry.
    owner: types::InstallManifest
}

impl SelfPackage {
    /// Whether `candidate` updates Zoi itself: a sub-package of the package
    /// owning the running binary (`zoi:main`, `zoi:zoid`, ...), or the
    /// daemon packaged on its own (`zoid`).
    fn owns(&self, candidate: &types::InstallManifest) -> bool {
        is_own_package(&self.owner, candidate)
    }
}

/// Whether `candidate` is part of Zoi itself as `owner` (the installed
/// package owning the running binary) is: the same package (any of its
/// sub-packages), or `zoid` from the same repository and scope.
fn is_own_package(
    owner: &types::InstallManifest,
    candidate: &types::InstallManifest
) -> bool {
    candidate.scope == owner.scope
        && candidate
            .registry_handle
            .eq_ignore_ascii_case(&owner.registry_handle)
        && candidate.repo.eq_ignore_ascii_case(&owner.repo)
        && (candidate.name == owner.name || candidate.name == "zoid")
}

/// The running binary's path, without the ` (deleted)` Linux appends once
/// the file was replaced.
fn running_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let text = exe.to_string_lossy();
    Some(
        text.strip_suffix(" (deleted)")
            .map_or(exe.clone(), std::path::PathBuf::from)
    )
}

/// Whether `zoi update --all` updates Zoi itself first, and which package
/// that is: the running binary belongs to an installed package with an
/// update among `candidates`, and this run may re-execute the new Zoi. Not
/// when re-executed already ([`SELF_UPDATE_ENV`]), for a project's
/// packages (Zoi is not one), when installing into another root (`--root`:
/// the binary updated there is not the one running), or when only
/// downloading.
fn self_update_first(
    scope: Option<types::Scope>,
    candidates: &[UpdateCandidate]
) -> Option<SelfPackage> {
    if !cfg!(unix)
        || approved_by_parent().is_some()
        || download_only()
        || scope == Some(types::Scope::Project)
        || zoi_core::sysroot::get_sysroot().is_some()
    {
        return None;
    }
    let exe = running_exe()?;
    let installed = local::get_installed_packages().ok()?;
    let managed = crate::cmd::upgrade::find_managing_package(&exe, &installed)?;
    let owner = installed.into_iter().find(|m| {
        m.scope == managed.scope
            && format!("@{}/{}", m.repo, m.name) == managed.source
    })?;
    candidates
        .iter()
        .any(|c| is_own_package(&owner, &c.old_manifest))
        .then_some(SelfPackage { exe, owner })
}

/// Replaces this process with the Zoi at `exe`, run with the same
/// arguments and [`SELF_UPDATE_ENV`] set to `approved`. Returns only when
/// that failed, with the reason.
#[cfg(unix)]
fn reexec(exe: &std::path::Path, approved: &[String]) -> std::io::Error {
    use std::os::unix::process::CommandExt;

    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new(exe);
    if let Some(arg0) = args.next() {
        cmd.arg0(arg0);
    }
    cmd.args(args).env(SELF_UPDATE_ENV, approved.join("\n"));
    cmd.exec()
}

/// Not on this platform: Zoi is not updated first there (see
/// [`self_update_first`]).
#[cfg(not(unix))]
fn reexec(_exe: &std::path::Path, _approved: &[String]) -> std::io::Error {
    std::io::Error::other("re-executing is not supported here")
}

/// Logic for updating all installed packages.
///
/// When the running Zoi is an installed package with an update
/// ([`self_update_first`]), it is updated first, in a transaction of its
/// own (with its sub-packages, the daemon among them), and the new Zoi is
/// re-executed with the same arguments to update the rest: the rest of the
/// update then runs with the new Zoi's code, keys built into it, and boot
/// setup. The user is asked once, for everything.
fn run_update_all_logic(
    scope: Option<types::Scope>,
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<()> {
    let installed_packages: Vec<types::InstallManifest> =
        local::get_installed_packages()?
            .into_iter()
            .filter(|m| scope.is_none_or(|s| m.scope == s))
            .collect();
    let mut pinned_sources = Vec::new();
    let mut skipped_sources = Vec::new();
    let mut up_to_date_sources = Vec::new();
    let mut candidates: Vec<UpdateCandidate> = Vec::new();

    // --- Phase 1: Upgrade Scanning ---
    // We scan all installed packages and compare them against the latest
    // registry metadata.
    if !plan_json {
        println!("{} Checking for upgrades...", "::".bold().blue());
    }
    let pb = ProgressBar::new(installed_packages.len() as u64);
    if plan_json {
        pb.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    pb.set_style(
        ProgressStyle::default_bar()
            .template(
                "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] \
                 {pos}/{len} ({msg})"
            )?
            .progress_chars("#>-")
    );
    pb.set_message("Checking packages...");

    for manifest in installed_packages {
        let source = if let Some(sub) = &manifest.sub_package {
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

        // `zoi pin` records the package's name; a pin covers every
        // sub-package. A range lock is checked against the new version.
        let lock = pin::lock_for(&manifest.name).unwrap_or(None);
        if lock
            .as_ref()
            .is_some_and(|l| l.kind != pin::LockKind::Range)
        {
            pinned_sources.push(source);
            pb.inc(1);
            continue;
        }

        let (new_pkg, new_version, _, _, _registry_handle, _, _) =
            match resolve::resolve_package_and_version(
                &source,
                Some(manifest.scope),
                true,
                false
            ) {
                Ok(result) => result,
                Err(e) => {
                    skipped_sources.push(format!("{source} ({e})"));
                    pb.inc(1);
                    continue;
                }
            };

        if lock.as_ref().is_some_and(|l| {
            !l.allows(&new_version, |v, req| {
                install::pubgrub::version_in_range(v, Some(req))
            })
        }) {
            pinned_sources.push(source);
            pb.inc(1);
            continue;
        }

        if !zoi_core::version::is_newer(
            zoi_core::version::FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            ),
            zoi_core::version::FullVersion::new(
                new_pkg.epoch,
                &new_version,
                &new_pkg.revision
            )
        ) {
            up_to_date_sources.push(source);
            pb.inc(1);
            continue;
        }

        let (old_adv, new_adv) = advisory_counts(
            &manifest.registry_handle,
            &manifest.name,
            manifest.sub_package.as_deref(),
            zoi_core::version::FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            ),
            zoi_core::version::FullVersion::new(
                new_pkg.epoch,
                &new_version,
                &new_pkg.revision
            )
        )
        .unwrap_or((0, 0));

        let (download_size, new_installed_size) =
            install::util::get_package_sizes(
                &new_pkg,
                &manifest.registry_handle,
                &new_version
            );

        candidates.push(UpdateCandidate {
            source,
            new_pkg,
            new_version,
            old_manifest: manifest,
            old_advisories: old_adv,
            new_advisories: new_adv,
            download_size,
            new_installed_size
        });
        pb.inc(1);
    }
    pb.finish_and_clear();

    // A package that cannot be resolved was not checked at all; saying
    // everything is up to date would hide that (for example when the
    // registry index is missing or in another location).
    if !plan_json && !skipped_sources.is_empty() {
        eprintln!(
            "{} Could not check {} package(s) for upgrades:",
            "Warning:".yellow().bold(),
            skipped_sources.len()
        );
        for skipped in &skipped_sources {
            eprintln!("  - {skipped}");
        }
    }

    // Re-executed after updating Zoi itself (see `self_update_first`): the
    // updates the first run showed and the user approved, nothing else, and
    // without asking again.
    let approved = approved_by_parent();
    if let Some(approved) = &approved {
        candidates.retain(|c| approved.contains(&c.source));
    }
    let yes = yes || approved.is_some();
    let interactive = interactive && approved.is_none();

    if candidates.is_empty() && plan_json {
        // A plan with nothing to do is still a plan.
        let plan = json!({
            "dry_run": dry_run,
            "interactive": interactive,
            "totals": {
                "candidates": 0,
                "pinned_skipped": pinned_sources.len(),
                "other_skipped": skipped_sources.len(),
                "up_to_date": up_to_date_sources.len(),
                "download_bytes": 0,
                "net_size_bytes": 0,
            },
            "pinned": pinned_sources,
            "skipped": skipped_sources,
            "packages": [],
        });
        ux::emit_plan_json_v1("update", plan)?;
        return Ok(());
    }

    if candidates.is_empty() {
        if !plan_json {
            if skipped_sources.is_empty() {
                println!("\nAll packages are up to date.");
            } else {
                println!(
                    "\nAll packages that could be checked are up to date."
                );
            }
        }
        // A Zoi with a newer boot setup than the one the boot files were
        // written with brings them up to date, update or not.
        if !dry_run
            && !download_only()
            && scope.is_none_or(|s| s == types::Scope::System)
        {
            let problems = crate::cmd::post_transaction::refresh_boot_setup();
            if !problems.is_empty() {
                return Err(crate::cmd::post_transaction::failure(
                    "All packages are up to date",
                    &problems
                ));
            }
        }
        return Ok(());
    }

    if interactive && !dry_run {
        let items: Vec<String> = candidates
            .iter()
            .map(|c| {
                format!(
                    "{}  {} -> {}",
                    c.source, c.old_manifest.version, c.new_version
                )
            })
            .collect();
        let selected = MultiSelect::with_theme(&ColorfulTheme::default())
            .with_prompt("Select packages to update")
            .items(&items)
            .interact()
            .map_err(|e| anyhow!("Interactive selection failed: {e}"))?;

        if selected.is_empty() {
            if !plan_json {
                println!("No packages selected.");
            }
            return Ok(());
        }

        let selected_set: HashSet<usize> = selected.into_iter().collect();
        candidates = candidates
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| selected_set.contains(idx))
            .map(|(_, c)| c)
            .collect();
    }

    if !plan_json {
        println!("{} Resolving dependencies...", "::".bold().blue());
        println!("{} Looking for conflicts...", "::".bold().blue());
        println!("{} Checking available disk space...", "::".bold().blue());

        if !pinned_sources.is_empty() {
            println!("\n{} Pinned (skipped)", "::".bold().blue());
            for s in &pinned_sources {
                println!("  - {}", s.yellow());
            }
        }

        println!("\n{} Packages ({})", "::".bold().blue(), candidates.len());
    }
    let config = config::read_config().unwrap_or_default();

    for candidate in &candidates {
        let delta =
            candidate.new_advisories as i64 - candidate.old_advisories as i64;
        let advisory_suffix = match delta.cmp(&0) {
            std::cmp::Ordering::Greater => {
                format!(" (advisories +{delta})").red().to_string()
            }
            std::cmp::Ordering::Less => {
                format!(" (advisories {delta})").green().to_string()
            }
            std::cmp::Ordering::Equal => String::new()
        };

        let display_name = ux::format_display_name(
            &candidate.old_manifest.registry_handle,
            &candidate.old_manifest.repo,
            &candidate.old_manifest.name,
            candidate.old_manifest.sub_package.as_deref(),
            &config
        );
        let old_display = if candidate.old_manifest.revision == "1" {
            candidate.old_manifest.version.clone()
        } else {
            format!(
                "{}-{}",
                candidate.old_manifest.version, candidate.old_manifest.revision
            )
        };
        let new_display = if candidate.new_pkg.revision == "1" {
            candidate.new_version.clone()
        } else {
            format!("{}-{}", candidate.new_version, candidate.new_pkg.revision)
        };

        if !plan_json {
            println!(
                "  {} -> {}{}",
                format!("{display_name}@{old_display}").cyan(),
                format!("{display_name}@{new_display}").cyan(),
                advisory_suffix
            );
        }
    }

    let total_download_size: u64 =
        candidates.iter().map(|c| c.download_size).sum();
    let total_installed_size_diff: i64 = candidates
        .iter()
        .map(|c| {
            c.new_installed_size as i64
                - c.old_manifest.installed_size.unwrap_or(0) as i64
        })
        .sum();

    let down_str = zoi_core::utils::format_bytes(total_download_size);
    let net_str = zoi_core::utils::format_size_diff(total_installed_size_diff);

    if !plan_json {
        println!("\nTotal Download Size: {down_str:>10}");
        println!("Net Upgrade Size:    {net_str:>10}");
    }

    if verbose && !plan_json {
        let preflight = ux::PreflightSummary::new("Update preflight")
            .row("Candidates", candidates.len().to_string())
            .row("Download size", &down_str)
            .row("Net size", &net_str);
        ux::print_preflight(&preflight);
    }

    if explain && !plan_json {
        let mut report = ux::ExplainReport::new("Update explanation");
        for candidate in &candidates {
            report = report.item(
                candidate.source.clone(),
                format!(
                    "selected because {} -> {}",
                    candidate.old_manifest.version, candidate.new_version
                ),
                Vec::new()
            );
        }
        ux::print_explain(&report);
    }

    if plan_json {
        let packages: Vec<_> = candidates
            .iter()
            .map(|c| {
                json!({
                    "source": c.source,
                    "name": c.new_pkg.name,
                    "sub_package": c.old_manifest.sub_package,
                    "from_version": c.old_manifest.version,
                    "to_version": c.new_version,
                    "download_bytes": c.download_size,
                    "net_size_bytes": c.new_installed_size as i64 - c.old_manifest.installed_size.unwrap_or(0) as i64,
                    "advisories_old": c.old_advisories,
                    "advisories_new": c.new_advisories,
                })
            })
            .collect();

        let plan = json!({
            "dry_run": dry_run,
            "interactive": interactive,
            "totals": {
                "candidates": candidates.len(),
                "pinned_skipped": pinned_sources.len(),
                "other_skipped": skipped_sources.len(),
                "up_to_date": up_to_date_sources.len(),
                "download_bytes": total_download_size,
                "net_size_bytes": total_installed_size_diff,
            },
            "pinned": pinned_sources,
            "skipped": skipped_sources,
            "packages": packages,
        });
        ux::emit_plan_json_v1("update", plan)?;
        return Ok(());
    }

    if dry_run {
        println!(
            "\n{} Dry-run: upgrade plan above would be executed.",
            "::".bold().yellow()
        );
        return Ok(());
    }

    if download_only() {
        return download_upgrades(&candidates, yes);
    }

    if !crate::utils::ask_for_confirmation(
        "Do you want to upgrade these packages?",
        yes
    ) {
        return Ok(());
    }

    let skipped =
        pinned_sources.len() + skipped_sources.len() + up_to_date_sources.len();

    // Zoi itself first, in a transaction of its own; then the new Zoi
    // updates the rest (even nothing, to bring the boot setup up to date).
    if let Some(own) = self_update_first(scope, &candidates) {
        let (itself, rest): (Vec<UpdateCandidate>, Vec<UpdateCandidate>) =
            candidates
                .into_iter()
                .partition(|c| own.owns(&c.old_manifest));
        println!(
            "\n{} Updating Zoi itself first, then the rest with the new Zoi.",
            "::".bold().blue()
        );
        apply_upgrades(itself, yes, plan_json, skipped, true)?;
        let sources: Vec<String> =
            rest.iter().map(|c| c.source.clone()).collect();
        println!(
            "\n{} Continuing with the updated Zoi ({})...",
            "::".bold().blue(),
            own.exe.display()
        );
        let error = reexec(&own.exe, &sources);
        eprintln!(
            "{}: could not start the updated Zoi ({error}); this one updates \
             the rest.",
            "Warning".yellow().bold()
        );
        return apply_upgrades(rest, yes, plan_json, skipped, false);
    }
    // The run before the update of Zoi itself took the snapshot of `/`.
    apply_upgrades(candidates, yes, plan_json, skipped, approved.is_none())
}

/// Downloads and verifies the archives `zoi update --all` would install
/// for `candidates` (and the dependencies they newly need) into the archive
/// cache, changing nothing else (`--download-only`). Packages without a
/// pre-built archive are reported: they would be built from source.
///
/// # Errors
///
/// Returns an error if an update cannot be resolved or an archive cannot
/// be downloaded or verified.
fn download_upgrades(candidates: &[UpdateCandidate], yes: bool) -> Result<()> {
    let mut downloaded = 0usize;
    let mut from_source = Vec::new();
    for candidate in candidates {
        let scope = candidate.old_manifest.scope;
        let (mut graph, _) = install::resolver::resolve_dependency_graph(
            std::slice::from_ref(&candidate.source),
            Some(scope),
            true,
            yes,
            false,
            None,
            false,
            None
        )?;
        drop_installed_dependencies(
            &mut graph,
            std::slice::from_ref(&candidate.old_manifest),
            scope
        )?;
        let plan =
            install::plan::create_install_plan(&graph.nodes, None, false)?;
        let mut ids: Vec<&String> = plan.keys().collect();
        ids.sort();
        for id in ids {
            let (Some(action), Some(node)) =
                (plan.get(id), graph.nodes.get(id))
            else {
                continue;
            };
            match action {
                install::plan::InstallAction::DownloadAndInstall(details) => {
                    install::installer::download_and_cache_archive(
                        node, details, None, false, false
                    )?;
                    downloaded += 1;
                }
                _ => from_source.push(node.pkg.name.clone())
            }
        }
    }
    println!(
        "{} {downloaded} archive(s) downloaded and verified; nothing was \
         installed.",
        "::".bold().blue()
    );
    if !from_source.is_empty() {
        from_source.sort();
        from_source.dedup();
        eprintln!(
            "{} No pre-built archive (built from source when installed): {}",
            "Note:".yellow(),
            from_source.join(", ")
        );
    }
    Ok(())
}

/// Upgrades `candidates` in one transaction: Phase 2 of
/// `zoi update --all`. `skipped` counts the packages left out (pinned, not
/// checked, up to date) for the summary; with `snapshot`, a snapshot of
/// `/` is taken first when the `snapshots` setting asks for one.
///
/// # Errors
///
/// Returns an error if a package failed to upgrade (everything is rolled
/// back), or a step after the upgrade failed.
fn apply_upgrades(
    candidates: Vec<UpdateCandidate>,
    yes: bool,
    plan_json: bool,
    skipped: usize,
    snapshot: bool
) -> Result<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    // --- Phase 2: Transactional Upgrade ---
    // The sub-packages of one package are upgraded together, in one graph,
    // so its `latest` link moves once (see `upgrade_targets`).
    let mut groups: Vec<Vec<UpdateCandidate>> = Vec::new();
    for candidate in candidates {
        let m = &candidate.old_manifest;
        let same_package = |other: &UpdateCandidate| {
            let o = &other.old_manifest;
            o.sub_package.is_some()
                && m.sub_package.is_some()
                && o.scope == m.scope
                && o.registry_handle.eq_ignore_ascii_case(&m.registry_handle)
                && o.repo.eq_ignore_ascii_case(&m.repo)
                && o.name.eq_ignore_ascii_case(&m.name)
        };
        match groups
            .iter_mut()
            .find(|group| group.first().is_some_and(same_package))
        {
            Some(group) => group.push(candidate),
            None => groups.push(vec![candidate])
        }
    }

    // A snapshot of `/` before system packages change, when the `snapshots`
    // setting asks for one (held until the upgrade ends).
    let _snapshot = (snapshot
        && groups
            .iter()
            .flatten()
            .any(|c| c.old_manifest.scope == types::Scope::System))
    .then(|| {
        crate::cmd::snapshot::PreSnapshot::take(
            zoi_system::snapshot::Trigger::Update,
            "zoi update --all"
        )
    });

    // Hooks that must see the old versions before they are replaced, once
    // for the whole upgrade (the same scope the PostTransaction run uses).
    crate::cmd::post_transaction::run_pre_transaction_hooks(
        &groups
            .iter()
            .flatten()
            .map(|c| &c.old_manifest)
            .collect::<Vec<_>>(),
        "upgrade",
        groups
            .first()
            .and_then(|g| g.first())
            .map_or(types::Scope::User, |c| c.old_manifest.scope)
    );
    let transaction = Mutex::new(transaction::begin()?);
    let transaction_id = transaction.lock().expect("mutex poisoned").id.clone();
    let failed_updates = Mutex::new(Vec::new());
    let successful_upgrades = Mutex::new(Vec::new());

    let m = MultiProgress::new();

    let upgraded = groups.par_iter().try_for_each(|group| -> Result<()> {
        let Some(first) = group.first() else {
            return Ok(());
        };
        let sources: Vec<String> =
            group.iter().map(|c| c.source.clone()).collect();
        let targets: Vec<types::InstallManifest> =
            group.iter().map(|c| c.old_manifest.clone()).collect();
        let scope = first.old_manifest.scope;
        let label = sources.join(", ");
        let fail = |what: &str, e: &dyn std::fmt::Display| -> Result<()> {
            eprintln!("{}: {what} for '{label}': {e}", "Error".red().bold());
            failed_updates
                .lock()
                .map_err(|e| anyhow!("mutex poisoned: {e}"))?
                .extend(sources.iter().cloned());
            Ok(())
        };

        println!(
            "\n{} Upgrading {} to {}...",
            "::".bold().blue(),
            label.cyan(),
            first.new_version.green()
        );

        if let Some(hooks) = &first.new_pkg.hooks {
            run_pre_upgrade_hooks(hooks, scope)?;
        }

        let (mut graph, _) = match install::resolver::resolve_dependency_graph(
            &sources,
            Some(scope),
            true,
            yes,
            false,
            None,
            false,
            None
        ) {
            Ok(res) => res,
            Err(e) => return fail("Failed to resolve dependencies", &e)
        };
        if let Err(e) = drop_installed_dependencies(&mut graph, &targets, scope)
        {
            return fail("Failed to read installed packages", &e);
        }
        if let Err(e) = zoi_install::preflight::check_policy_compliance(&graph)
        {
            return fail("Policy check failed", &e);
        }

        // ZoiOS-only dependencies the host provides are not installed.
        if let Err(e) = zoi_install::preflight::check_zoios_compliance(&graph) {
            return fail("ZoiOS check failed", &e);
        }
        if let Err(e) = zoi_install::preflight::check_scope_compliance(&graph) {
            return fail("Scope check failed", &e);
        }
        if let Err(e) =
            zoi_install::preflight::check_for_vulnerabilities(&graph, yes)
        {
            return fail("Security check failed", &e);
        }

        let install_plan =
            match install::plan::create_install_plan(&graph.nodes, None, false)
            {
                Ok(plan) => plan,
                Err(e) => return fail("Failed to create install plan", &e)
            };

        // Preserve the current kernel before anything removes it. This has
        // to happen before the first package is installed, because upgrading
        // the kernel package deletes the previous version's files, and with
        // them the only copy of the kernel this machine is currently running.
        if targets
            .iter()
            .any(crate::cmd::post_transaction::updates_running_kernel)
        {
            crate::cmd::post_transaction::retain_kernels_before_upgrade();
        }

        match install_upgrade_graph(
            &graph,
            &install_plan,
            &targets,
            &transaction,
            &m,
            yes,
            false
        ) {
            Ok(upgrades) => {
                successful_upgrades
                    .lock()
                    .map_err(|e| anyhow!("mutex poisoned: {e}"))?
                    .push((upgrades, first.new_pkg.clone()));
                Ok(())
            }
            Err(e) => fail("Failed to upgrade", &e)
        }
    });
    // An error other than a package failing to upgrade (a poisoned lock, a
    // failing pre-upgrade hook) still undoes what was already upgraded.
    if let Err(e) = upgraded {
        eprintln!("\nError: The upgrade stopped. Rolling back all changes...");
        crate::cmd::post_transaction::rollback(&transaction_id)?;
        return Err(e.context("Update failed"));
    }

    let failed = failed_updates
        .into_inner()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
    if !failed.is_empty() {
        eprintln!(
            "\nError: Some packages failed to upgrade. Rolling back all \
             changes..."
        );
        for pkg in &failed {
            eprintln!("  - {pkg}");
        }
        crate::cmd::post_transaction::rollback(&transaction_id)?;
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "update".to_string(),
            success: 0,
            failed: failed.len(),
            skipped
        });
        return Err(anyhow!("Update failed for some packages."));
    }

    let successful_upgrades = successful_upgrades
        .into_inner()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
    let first_scope = successful_upgrades
        .iter()
        .find_map(|(upgrades, _)| upgrades.first())
        .map_or(types::Scope::User, |(old, _)| old.scope);
    // Global hooks, alternatives and, on a ZoiOS system upgrading its kernel,
    // the initramfs and boot entries: `zoi update --all` is its rolling
    // upgrade path.
    let problems =
        crate::cmd::post_transaction::run(&transaction_id, first_scope);
    transaction::commit(&transaction_id)?;

    if !plan_json {
        println!("\n{} The upgrade was committed.", "Success:".green());
    }
    for (upgrades, new_pkg) in &successful_upgrades {
        if let Err(e) = finish_upgrades(upgrades, new_pkg, plan_json) {
            eprintln!(
                "{}: Failed to finish upgrading '{}': {}",
                "Error".red().bold(),
                new_pkg.name,
                e
            );
        }
    }

    if !plan_json {
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "update".to_string(),
            success: successful_upgrades
                .iter()
                .map(|(upgrades, _)| upgrades.len())
                .sum(),
            failed: 0,
            skipped
        });
    }
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The packages were upgraded",
            &problems
        ));
    }
    crate::cmd::update_notice::clear();
    Ok(())
}

/// Calculates the number of security advisories that affect a package at two
/// builds, the installed one (`old`) and the update (`new`).
pub(crate) fn advisory_counts(
    registry_handle: &str,
    package: &str,
    sub_package: Option<&str>,
    old: zoi_core::version::FullVersion<'_>,
    new: zoi_core::version::FullVersion<'_>
) -> Result<(usize, usize)> {
    let advisories =
        db::get_advisories_for_package(registry_handle, package, sub_package)?;
    let affects = |range: &str, build| {
        zoi_core::version::version_in_range(range, build) == Some(true)
    };
    let old_count = advisories
        .iter()
        .filter(|adv| affects(&adv.affected_range, old))
        .count();
    let new_count = advisories
        .iter()
        .filter(|adv| affects(&adv.affected_range, new))
        .count();
    Ok((old_count, new_count))
}

/// Removes store directories for versions of a package that are no longer
/// needed after an upgrade.
///
/// Every build directory holding an install manifest counts, whatever its
/// version looks like (`nightly-1` as much as `1.2.0-1`). Kept are:
/// - the builds still in use: for each sub-package with a manifest in the
///   store, its newest build (a sub-package that was not upgraded is still
///   installed in an older directory);
/// - the newest builds, as many as rollbacks need: three when
///   `rollback_enabled` is set and the recipe does not say `rollback = false`
///   (`package_rollback`), otherwise only the newest.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or the package
/// directory cannot be determined.
pub fn cleanup_old_versions(
    package_name: &str,
    scope: types::Scope,
    repo: &str,
    registry_handle: &str,
    package_rollback: Option<bool>
) -> Result<()> {
    let config = config::read_config()?;
    let keep_previous =
        config.rollback_enabled && package_rollback != Some(false);
    let package_dir =
        local::get_package_dir(scope, registry_handle, repo, package_name)?;

    // (directory, its manifests)
    let mut builds: Vec<(String, Vec<types::InstallManifest>)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&package_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(dir_name) = path.file_name().and_then(|s| s.to_str())
            else {
                continue;
            };
            if dir_name == "latest"
                || dir_name == "dependents"
                || dir_name.starts_with('.')
                || path.is_symlink()
                || !path.is_dir()
            {
                continue;
            }
            let manifests = store_manifests(&path);
            if manifests.is_empty() {
                continue;
            }
            builds.push((dir_name.to_string(), manifests));
        }
    }
    if builds.is_empty() {
        return Ok(());
    }

    // Newest first. Store directories are full versions
    // (`[epoch_]version-revision`): ordered like updates order them, not as
    // semver (`1.10-1`, `2026f-1`).
    let full = |dir: &str| {
        let (epoch, rest) = zoi_core::version::split_epoch(dir);
        let (version, revision) = zoi_core::version::split_revision(rest);
        (
            epoch,
            version.to_string(),
            revision.unwrap_or("1").to_string()
        )
    };
    builds.sort_by(|(a, _), (b, _)| {
        let (a, b) = (full(a), full(b));
        zoi_core::version::FullVersion::new(b.0, &b.1, &b.2)
            .cmp(&zoi_core::version::FullVersion::new(a.0, &a.1, &a.2))
    });

    let mut keep: HashSet<&str> = builds
        .iter()
        .take(if keep_previous { 3 } else { 1 })
        .map(|(dir, _)| dir.as_str())
        .collect();
    // The newest build of each sub-package is in use.
    let mut seen_subs = HashSet::new();
    for (dir, manifests) in &builds {
        for manifest in manifests {
            if seen_subs.insert(manifest.sub_package.clone()) {
                keep.insert(dir.as_str());
            }
        }
    }

    let to_delete: Vec<&str> = builds
        .iter()
        .map(|(dir, _)| dir.as_str())
        .filter(|dir| !keep.contains(dir))
        .collect();
    if !to_delete.is_empty() {
        println!("Cleaning up old versions...");
    }
    for version in to_delete {
        let version_dir_to_delete = package_dir.join(version);
        println!(" - Removing {}", version_dir_to_delete.display());
        let _ = fs::remove_dir_all(version_dir_to_delete);
    }
    Ok(())
}

/// The install manifests in the build directory `dir` (one per installed
/// sub-package of a split package).
fn store_manifests(dir: &std::path::Path) -> Vec<types::InstallManifest> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            let extension = path.extension()?.to_str()?;
            (name.starts_with("manifest")
                && matches!(extension, "json" | "yaml"))
            .then(|| local::read_store_manifest(&path).ok())?
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installed `name` from `repo` in `scope`.
    fn manifest(name: &str, repo: &str, scope: &str) -> types::InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "repo": repo,
            "registry_handle": "zoidberg",
            "scope": scope,
            "reason": "Direct",
            "package_type": "package",
            "description": "",
            "platform": "linux-amd64",
            "installed_files": []
        }))
        .expect("test manifest should deserialize")
    }

    #[test]
    fn zoi_and_its_daemon_are_updated_first_and_nothing_else() {
        let owner = manifest("zoi", "core", "system");
        assert!(is_own_package(&owner, &manifest("zoi", "core", "system")));
        assert!(is_own_package(&owner, &manifest("zoid", "core", "system")));
        assert!(!is_own_package(&owner, &manifest("bash", "core", "system")));
        assert!(!is_own_package(&owner, &manifest("zoi", "extra", "system")));
        assert!(!is_own_package(&owner, &manifest("zoi", "core", "user")));
    }
}
