//! High-level installation orchestration.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow};
use colored::Colorize;
use mlua::LuaSerdeExt;
use serde_json::json;
use zoi_core::progress::{self, Code, Phase};
use zoi_core::screen::{Live, Stage};
use zoi_core::types;
use zoi_install::older::Reinstall;
use zoi_install::pubgrub::{
    Offer, SolverOptions, offers, set_solver_options, solver_options
};
use zoi_install::{
    installer, lockfile, pipeline, plan, preflight, resolver, split, util
};
use zoi_plugins::PluginManager;
use zoi_project as project;
use zoi_resolver::local;
use zoi_transaction as transaction;

use super::Outcome;
use crate::cmd::{listing, ux};
use crate::utils as cli_utils;

/// Options for the installation orchestrator.
pub struct InstallOptions<'a> {
    /// The scope to install the packages into.
    pub scope: types::Scope,
    /// Whether to force the installation.
    pub force: bool,
    /// Whether to install all optional dependencies.
    pub all_optional: bool,
    /// Whether to skip confirmation prompts.
    pub yes: bool,
    /// Whether to save the installation to the project file.
    pub save: bool,
    /// Whether to install only the dependency nodes, skipping direct
    /// packages.
    pub deps_only: bool,
    /// The build type to use.
    pub build_type: Option<&'a str>,
    /// Whether to perform a dry run.
    pub dry_run: bool,
    /// The plugin manager to use.
    pub plugin_manager: Option<&'a PluginManager>,
    /// Whether to force building from source.
    pub build: bool,
    /// Whether to use the lockfile exactly (frozen).
    pub frozen: bool,
    /// Whether to explain decisions.
    pub explain: bool,
    /// Whether to emit machine-readable plan JSON.
    pub plan_json: bool,
    /// Number of download retry attempts.
    pub retry: u32,
    /// Whether to show verbose output.
    pub verbose: bool,
    /// Whether to use PURL (Package URL) specification.
    pub purl: bool,
    /// Whether to leave installed sub-packages of the packages installed
    /// at their build (`--keep-siblings`) instead of updating them to it.
    pub keep_siblings: bool,
    /// Optional project configuration override.
    pub project_config: Option<project::config::ProjectConfig>
}

/// The installation orchestrator.
pub struct Orchestrator<'a> {
    /// The options used for the installation.
    options: InstallOptions<'a>
}

/// A package the installer finished: its repository, name, sub-package and
/// the source it was installed from (a recipe path, typically).
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledIdentity {
    /// The repository, e.g. `main` or `core/python`.
    repo: String,
    /// The package name.
    name: String,
    /// The sub-package installed, if any.
    sub_package: Option<String>,
    /// The resolved source (`InstallNode::source`).
    source: String
}

impl InstalledIdentity {
    /// The identity of the package `node` installs.
    fn of(node: &resolver::InstallNode) -> Self {
        Self {
            repo: node.pkg.repo.clone(),
            name: node.pkg.name.clone(),
            sub_package: node.sub_package.clone(),
            source: node.source.clone()
        }
    }

    /// Whether the user's request `requested` names this package: the same
    /// name, the same repository when it names one, the same sub-package
    /// when it names one, or the very source it was installed from.
    fn matches(&self, requested: &str) -> bool {
        if requested == self.source {
            return true;
        }
        let Ok(request) = zoi_resolver::resolve::parse_source_string(requested)
        else {
            return false;
        };
        let repo_matches = request.repo.as_deref().is_none_or(|repo| {
            repo.trim_start_matches('@')
                .eq_ignore_ascii_case(self.repo.trim_start_matches('@'))
        });
        let sub_matches = request
            .sub_package
            .as_deref()
            .is_none_or(|sub| self.sub_package.as_deref() == Some(sub));
        request.name.eq_ignore_ascii_case(&self.name)
            && repo_matches
            && sub_matches
    }
}

/// Whether the installed build `installed` is one that `spec` asks for: a
/// version, a full version, a range, or a channel. `channels` is the
/// recipe's `versions` map. A channel is satisfied by every version: that it
/// has moved on since is an update, not a mismatch.
fn satisfies_spec(
    installed: &types::InstallManifest,
    spec: &str,
    channels: Option<&HashMap<String, String>>
) -> bool {
    let spec = spec.strip_prefix('@').unwrap_or(spec);
    let with_epoch = format!("{}_{}", installed.epoch, installed.version);
    channels.is_some_and(|channels| channels.contains_key(spec))
        || installed.version == spec
        || installed.store_version() == spec
        || [installed.version.as_str(), with_epoch.as_str()]
            .iter()
            .any(|v| zoi_install::pubgrub::version_in_range(v, Some(spec)))
}

/// Whether one of the packages `requested` is the sub-package `node` installs,
/// by its name.
fn names_sub_package(
    requested: &[String],
    node: &resolver::InstallNode
) -> bool {
    requested.iter().any(|source| {
        zoi_resolver::resolve::parse_source_string(source).is_ok_and(
            |request| {
                request.name.eq_ignore_ascii_case(&node.pkg.name)
                    && request.sub_package.is_some()
                    && request.sub_package == node.sub_package
            }
        )
    })
}

/// What the project asks for when none of the builds of `node` in
/// `installed` satisfies it: the file that asks (`zoi.lua` before
/// `zoi.lock`) and the version. `requested` are the packages of `zoi.lua`.
/// `None` when the installed build is fine.
fn unsatisfied_request(
    installed: &[types::InstallManifest],
    node: &resolver::InstallNode,
    requested: &[String],
    lock: &types::ZoiLockV2
) -> Option<(&'static str, String)> {
    let is_resolved = installed.iter().any(|m| {
        m.epoch == node.pkg.epoch
            && m.version == node.version
            && m.revision == node.revision
    });
    let identity = InstalledIdentity::of(node);
    let spec = requested
        .iter()
        .filter(|source| !is_resolved && identity.matches(source))
        .filter_map(|source| {
            zoi_resolver::resolve::parse_source_string(source)
                .ok()?
                .version_spec
        })
        .find(|spec| {
            !installed
                .iter()
                .any(|m| satisfies_spec(m, spec, node.pkg.versions.as_ref()))
        });
    if let Some(spec) = spec {
        return Some(("zoi.lua", spec));
    }

    let repo = node.pkg.repo.trim_start_matches('@');
    let locked = lock.installed_packages.values().find(|locked| {
        locked.name.eq_ignore_ascii_case(&node.pkg.name)
            && locked
                .repo
                .trim_start_matches('@')
                .eq_ignore_ascii_case(repo)
            && locked.sub_package == node.sub_package
    })?;
    let is_locked = installed.iter().any(|m| {
        m.epoch == locked.epoch
            && m.version == locked.version
            && (locked.revision.is_empty() || m.revision == locked.revision)
    });
    (!is_locked).then(|| {
        (
            "zoi.lock",
            zoi_core::version::file_version(
                locked.epoch,
                &locked.version,
                &locked.revision
            )
        )
    })
}

/// Whether the user asked, with one of the sources `requested`, for a version
/// of the package `node` that none of the builds in `installed` is.
fn asks_for_another(
    installed: &[types::InstallManifest],
    node: &resolver::InstallNode,
    requested: &[String]
) -> bool {
    let identity = InstalledIdentity::of(node);
    requested
        .iter()
        .filter(|source| identity.matches(source))
        .filter_map(|source| {
            zoi_resolver::resolve::parse_source_string(source)
                .ok()?
                .version_spec
        })
        .any(|spec| {
            !installed
                .iter()
                .any(|m| satisfies_spec(m, &spec, node.pkg.versions.as_ref()))
        })
}

/// Whether the project's `lock` names the very build `node` installs.
fn is_locked(lock: &types::ZoiLockV2, node: &resolver::InstallNode) -> bool {
    lock.installed_packages.values().any(|locked| {
        locked.name.eq_ignore_ascii_case(&node.pkg.name)
            && locked
                .repo
                .trim_start_matches('@')
                .eq_ignore_ascii_case(&node.pkg.repo)
            && locked.sub_package == node.sub_package
            && locked.epoch == node.pkg.epoch
            && locked.version == node.version
            && (locked.revision.is_empty() || locked.revision == node.revision)
    })
}

/// The command that updates the package of `node` installed in `scope`.
/// `zoi update` only looks in a project when it is told to.
fn update_command(node: &resolver::InstallNode, scope: types::Scope) -> String {
    if scope == types::Scope::Project {
        format!("zoi update --scope project {}", node.pkg.name)
    } else {
        format!("zoi update {}", node.pkg.name)
    }
}

/// Installs a prepared node, running its upgrade hooks (`pre_upgrade`,
/// `post_upgrade`) around the install when it replaces an installed build
/// (`--force`, or another version), as the docs promise; install hooks
/// only run on a first install (see `installer::runs_install_hooks`).
///
/// `record` puts what was done in the transaction log. It is called as soon
/// as the new build is in place, also when a hook fails after that, so that
/// rolling back undoes it.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or a hook, the
/// install or `record` fails.
fn install_with_upgrade_hooks(
    node: &resolver::InstallNode,
    prepared: &installer::PreparedNode,
    live: Option<&Live>,
    yes: bool,
    verbose: bool,
    record: impl FnOnce(types::TransactionOperation) -> Result<()>
) -> Result<types::InstallManifest> {
    let pkg = &node.pkg;
    let installed = || {
        local::installed_from_any_registry(
            &pkg.name,
            &pkg.repo,
            node.sub_package.as_deref(),
            pkg.scope,
            &node.registry_handle
        )
        .map(|builds| builds.into_iter().next())
    };
    // Not knowing whether it was installed must stop the install: rolling
    // it back would remove a package that was there before.
    let previous = installed()?;
    // A package can have been split since.
    let whole = previous
        .is_none()
        .then(|| split::whole_before_node(node))
        .flatten();
    if let Some(whole) = &whole {
        split::remember(whole, &node.store_version());
    }
    let previous = previous.or(whole);
    let upgrade_hooks = pkg
        .hooks
        .as_ref()
        .filter(|_| !pkg.install_private && previous.is_some());
    if let Some(hooks) = upgrade_hooks {
        run_upgrade_hooks(hooks, zoi_hooks::HookType::PreUpgrade, pkg.scope)?;
    }
    let node = &match &previous {
        // Only what stands for the whole package was asked for with it.
        Some(old) if split::is_piece_of(node, old) => {
            if split::is_main(&node.pkg, node.sub_package.as_deref()) {
                keeping_direct(node, Some(old))
            } else {
                Cow::Borrowed(node)
            }
        }
        previous => keeping_direct(node, previous.as_ref())
    };
    let manifest = match installer::install_prepared_node(
        node, prepared, live, yes, true, true, verbose
    ) {
        Ok(manifest) => manifest,
        Err(e) => {
            // A post-install hook that fails leaves the package installed.
            if let Ok(Some(now)) = installed()
                && now.version == node.version
                && now.revision == node.revision
                && previous.as_ref().is_none_or(|old| {
                    old.store_version() != now.store_version()
                })
            {
                record(finished_operation(previous, now))?;
            }
            return Err(e);
        }
    };
    // One from another registry is removed first, once every package is there.
    if let Some(old) = &previous
        && !local::is_from_another_registry(old, &manifest)
    {
        crate::cmd::post_transaction::restore_replaced_kernel(old);
    }
    record(finished_operation(previous, manifest.clone()))?;
    if let Some(hooks) = upgrade_hooks {
        run_upgrade_hooks(hooks, zoi_hooks::HookType::PostUpgrade, pkg.scope)?;
    }
    Ok(manifest)
}

/// `node`, installed over the build `previous`: reinstalled along with a
/// package that needs it, a package the user asked for before stays one.
///
/// Decided before the install, as root's helper writes the manifest of a
/// system package.
fn keeping_direct<'n>(
    node: &'n resolver::InstallNode,
    previous: Option<&types::InstallManifest>
) -> Cow<'n, resolver::InstallNode> {
    let was_direct = previous
        .is_some_and(|old| matches!(old.reason, types::InstallReason::Direct));
    if !was_direct || matches!(node.reason, types::InstallReason::Direct) {
        return Cow::Borrowed(node);
    }
    let mut node = node.clone();
    node.reason = types::InstallReason::Direct;
    Cow::Owned(node)
}

/// What the transaction log records for the installed `manifest`: an
/// upgrade when it replaced the build `previous`, so that rolling back
/// brings that one back instead of removing the package.
fn finished_operation(
    previous: Option<types::InstallManifest>,
    manifest: types::InstallManifest
) -> types::TransactionOperation {
    match previous {
        Some(old) => types::TransactionOperation::Upgrade {
            old_manifest: Box::new(old),
            new_manifest: Box::new(manifest)
        },
        None => types::TransactionOperation::Install {
            manifest: Box::new(manifest)
        }
    }
}

/// Runs upgrade hooks, as root through `zoi helper` for a system package
/// installed without root.
///
/// # Errors
///
/// Returns an error if a hook fails.
fn run_upgrade_hooks(
    hooks: &types::Hooks,
    hook_type: zoi_hooks::HookType,
    scope: types::Scope
) -> Result<()> {
    if zoi_core::utils::system_scope_needs_escalation(scope) {
        let helper = match hook_type {
            zoi_hooks::HookType::PostUpgrade => "post-upgrade-hooks",
            _ => "pre-upgrade-hooks"
        };
        crate::pkg::helper::run_helper_as_root(helper, hooks)
    } else {
        zoi_hooks::run_hooks(hooks, hook_type, scope)
    }
}

/// An installed package that is updated before an install, because of what
/// is installed.
#[derive(Clone)]
struct FirstUpdate {
    /// The build that is installed now.
    installed: types::InstallManifest,
    /// Its scope.
    scope: types::Scope,
    /// Why it has to be updated, for one a new package cannot use as it is:
    /// the message, and the version it needs. `None` for a sub-package that
    /// only follows its siblings.
    needed: Option<(String, String)>
}

impl FirstUpdate {
    /// Whether `manifest` is this package, as installed.
    fn is_of(&self, manifest: &types::InstallManifest) -> bool {
        self.scope == manifest.scope && same_package(&self.installed, manifest)
    }

    /// The error for an update that failed with `e`.
    fn failed(&self, e: &anyhow::Error) -> anyhow::Error {
        let label = installed_label(&self.installed);
        let message = if self.needed.is_some() {
            anyhow!("could not update @{}/{label}: {e}", self.installed.repo)
        } else {
            anyhow!(
                "could not update '{label}' to the build being installed: \
                 {e}. To install without updating it, use --keep-siblings."
            )
        };
        Code::keep(e, message)
    }

    /// Updates it with `zoi update`, which also carries its configuration
    /// over.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails or, when it is needed, is
    /// declined.
    fn run(&self, options: &InstallOptions<'_>) -> Result<()> {
        let updated = crate::cmd::update::run_scoped(
            Some(self.scope),
            false,
            std::slice::from_ref(&installed_source(&self.installed)),
            options.yes,
            options.dry_run,
            options.explain,
            false,
            options.verbose,
            false
        );
        updated.map_err(|e| self.failed(&e))?;
        if options.dry_run {
            return Ok(());
        }
        self.check_updated()
    }

    /// Checks that it was updated, if it has to be.
    ///
    /// # Errors
    ///
    /// Returns an error if it was not.
    fn check_updated(&self) -> Result<()> {
        let Some((reason, version)) = &self.needed else {
            return Ok(());
        };
        // An update the user declines is not an error to `zoi update`.
        let still_old = local::is_package_installed(
            &self.installed.name,
            Some(&self.installed.repo),
            self.installed.sub_package.as_deref(),
            self.scope
        )?
        .is_none_or(|now| {
            now.version != *version
                || now.store_version() == self.installed.store_version()
        });
        if still_old {
            return Err(anyhow!("{reason}, and it was not updated."));
        }
        Ok(())
    }
}

/// Whether two nodes are builds of the same package, in the same scope.
fn is_same_node(a: &resolver::InstallNode, b: &resolver::InstallNode) -> bool {
    a.pkg.scope == b.pkg.scope
        && a.registry_handle == b.registry_handle
        && a.pkg.repo == b.pkg.repo
        && a.pkg.name == b.pkg.name
        && a.sub_package == b.sub_package
}

/// The list of what an install of `graph` with `actions` does, for the user to
/// agree to: what they asked for, what comes with it, the packages of other
/// managers (`external`), and what it takes.
fn listing_of(
    graph: &resolver::DependencyGraph,
    actions: &HashMap<String, plan::InstallAction>,
    external: &[String],
    download: plan::DownloadSize,
    installed_size: u64,
    space: &[zoi_install::space::FileSystemNeed],
    config: &zoi_core::types::Config
) -> listing::Listing {
    let mut packages = Vec::new();
    let mut dependencies = Vec::new();
    for (id, node) in &graph.nodes {
        let action = actions.get(id);
        let known = match action {
            Some(plan::InstallAction::DownloadAndInstall(details)) => {
                details.installed_size
            }
            _ => 0
        };
        let size = if known > 0 {
            known
        } else {
            node.pkg.installed_size.unwrap_or(0)
        };
        let mut package = listing::Package::of_node(node, size, config);
        if matches!(action, Some(plan::InstallAction::BuildAndInstall)) {
            package = package.marked("built from source");
        }
        if matches!(node.reason, types::InstallReason::Direct) {
            packages.push(package);
        } else {
            dependencies.push(package);
        }
    }
    let mut list = listing::Listing::default();
    list.table("Packages", listing::Kind::Coming, &packages);
    list.columns("Dependencies", &dependencies, external);
    if download != plan::DownloadSize::default() {
        list.total(
            "Download",
            format!("{}{}", listing::size(download.download), download.note())
        );
    }
    let unknown = listing::unknown_note(packages.iter().chain(&dependencies));
    if installed_size > 0 || !unknown.is_empty() {
        list.total(
            "Disk space",
            format!("{}{unknown}", listing::size(installed_size))
        );
    }
    list.needs(space);
    list
}

/// What `updates` install before the packages of `graph`, for the checks of
/// both. Puts them in an order in which each finds what it needs.
///
/// Only looked at, never installed from: it has no edges, and leaves out what
/// `graph` installs too.
///
/// # Errors
///
/// Returns an error if one cannot be resolved, or needs a newer build of an
/// installed package that is not updated either.
fn resolve_first_updates(
    updates: &mut Vec<FirstUpdate>,
    graph: &resolver::DependencyGraph,
    yes: bool
) -> Result<resolver::DependencyGraph> {
    let mut all = resolver::DependencyGraph::new();
    let mut waiting = Vec::new();
    for update in updates.drain(..) {
        let upgrade = crate::cmd::update::upgrade_of(&update.installed, yes)
            .map_err(|e| update.failed(&e))?;
        // A lock keeps it as it is, which `zoi update` says.
        let mut outdated = Vec::new();
        if let Some(upgrade) = upgrade {
            for node in upgrade.graph.nodes.into_values() {
                let is_known = |other| is_same_node(&node, other);
                if !graph.nodes.values().any(is_known)
                    && !all.nodes.values().any(is_known)
                {
                    all.nodes
                        .insert(format!("update/{}", all.nodes.len()), node);
                }
            }
            outdated = upgrade.outdated;
        }
        waiting.push((update, outdated));
    }
    // An older dependency has to be one of the others, and goes first.
    for (update, outdated) in &waiting {
        let left: Vec<_> = outdated
            .iter()
            .filter(|dep| {
                !waiting.iter().any(|(other, _)| other.is_of(&dep.installed))
            })
            .collect();
        crate::cmd::update::refuse_outdated(&left)
            .map_err(|e| update.failed(&e))?;
    }
    while !waiting.is_empty() {
        let next = waiting
            .iter()
            .position(|(_, outdated)| {
                !outdated.iter().any(|dep| {
                    waiting.iter().any(|(other, _)| other.is_of(&dep.installed))
                })
            })
            // They need each other: `zoi update` refuses the first one.
            .unwrap_or(0);
        updates.push(waiting.remove(next).0);
    }
    Ok(all)
}

/// What `graph` installs and the `updates` made before it, to look at. `None`
/// when there are no updates.
fn with_updates(
    graph: &resolver::DependencyGraph,
    updates: &resolver::DependencyGraph
) -> Option<resolver::DependencyGraph> {
    if updates.nodes.is_empty() {
        return None;
    }
    let mut all = resolver::DependencyGraph::new();
    for (id, node) in graph.nodes.iter().chain(&updates.nodes) {
        all.nodes.insert(id.clone(), node.clone());
    }
    Some(all)
}

/// What an install breaks of what is installed.
struct Broken {
    /// The libraries installed packages were linked against that are gone.
    libraries: Vec<zoi_install::abi_check::PlannedBreak>,
    /// The builds that a package does not accept.
    requirements: Vec<zoi_install::requirements::BrokenRequirement>
}

impl Broken {
    /// What installing `graph` after `updates` breaks of `installed`.
    fn by(
        graph: &resolver::DependencyGraph,
        updates: &resolver::DependencyGraph,
        installed: &[types::InstallManifest]
    ) -> Self {
        let all = with_updates(graph, updates);
        let checked = all.as_ref().unwrap_or(graph);
        let mut requirements = zoi_install::requirements::broken_requirements(
            &checked.nodes,
            installed
        );
        // The updates and the install were resolved apart from each other.
        if all.is_some() {
            requirements.extend(zoi_install::requirements::unmet_together(
                &checked.nodes,
                installed
            ));
        }
        Self {
            libraries: zoi_install::abi_check::planned_breaks(
                checked, installed
            ),
            requirements
        }
    }

    /// The packages of `installed` that stop working.
    fn packages<'a>(
        &self,
        installed: &'a [types::InstallManifest]
    ) -> Vec<(&'a types::InstallManifest, String)> {
        zoi_install::requirements::in_the_way(
            &self.requirements,
            &self.libraries,
            installed
        )
    }
}

/// Adds to `first` the updates of the installed packages that would not work
/// with what is installed or updated, but whose newest builds do, and theirs.
/// Lists them. Returns what is updated with them, or `None`, with nothing
/// added, when that does not help: what is broken is reported as it is.
///
/// Nothing is ever downgraded or removed for it, and a package that is locked
/// (`zoi pin`) or in no registry stays.
fn update_what_is_in_the_way(
    first: &mut Vec<FirstUpdate>,
    graph: &resolver::DependencyGraph,
    updates: &resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    yes: bool
) -> Option<resolver::DependencyGraph> {
    let mut broken = Broken::by(graph, updates, installed);
    let before = broken.packages(installed).len();
    if before == 0 {
        return None;
    }
    let mut trial = first.clone();
    let mut lines = Vec::new();
    let mut result = None;
    loop {
        let mut is_changed = false;
        for (manifest, needs) in broken.packages(installed) {
            if manifest.registry_handle == "local"
                || trial.iter().any(|update| update.is_of(manifest))
            {
                continue;
            }
            let Ok(Some(upgrade)) =
                crate::cmd::update::upgrade_of(manifest, yes)
            else {
                continue;
            };
            let Some(build) =
                crate::cmd::update::new_build(&upgrade.graph, manifest)
            else {
                continue;
            };
            let reason = format!(
                "'{}' {} needs {needs}",
                installed_label(manifest),
                manifest.store_version()
            );
            lines.push(format!(
                "{} {} -> {} (now needs {needs})",
                zoi_install::compat::display_name(build),
                manifest.store_version(),
                build.store_version()
            ));
            trial.push(FirstUpdate {
                installed: manifest.clone(),
                scope: manifest.scope,
                needed: Some((reason, build.version.clone()))
            });
            is_changed = true;
        }
        if !is_changed {
            break;
        }
        let all = resolve_first_updates(&mut trial, graph, yes).ok()?;
        broken = Broken::by(graph, &all, installed);
        result = Some(all);
    }
    let helps = broken.requirements.is_empty()
        && broken.packages(installed).len() < before;
    let result = result.filter(|_| helps)?;
    println!(
        "{} These installed packages do not work with the new versions and \
         are updated too:",
        "::".bold().blue()
    );
    for line in lines {
        println!("  {line}");
    }
    *first = trial;
    Some(result)
}

/// Downloads and verifies the archives of an install and of the updates made
/// before it (`groups`), and checks the files of all of them together, so a
/// problem with one is found before the first update. Packages that are built
/// here are left out: their build may need what the updates install, and
/// installs things itself.
///
/// The user is not asked again about what they agree to overwrite here, for
/// as long as what this returns is kept.
///
/// # Errors
///
/// Returns an error if an archive cannot be fetched or verified, or files may
/// not be overwritten.
fn check_archives_ahead(
    groups: &[(
        &resolver::DependencyGraph,
        &HashMap<String, plan::InstallAction>
    )],
    options: &InstallOptions<'_>
) -> Result<zoi_install::file_conflicts::Agreed> {
    let downloads: Vec<HashMap<String, plan::InstallAction>> = groups
        .iter()
        .map(|(_, actions)| {
            actions
                .iter()
                .filter(|(_, action)| !crate::cmd::update::is_build(action))
                .map(|(id, action)| (id.clone(), action.clone()))
                .collect()
        })
        .collect();
    let groups: Vec<_> = groups
        .iter()
        .zip(&downloads)
        .map(|((graph, _), actions)| (*graph, actions))
        .collect();
    let count = groups.iter().map(|(_, actions)| actions.len()).sum();
    let live = Live::packages(count, options.verbose);
    let prepared = crate::cmd::update::prepare_upgrades(
        &groups,
        &[],
        options.verbose,
        &live
    )?;
    live.enter(Stage::Check);
    zoi_install::file_conflicts::check_ahead(
        groups
            .iter()
            .zip(&prepared)
            .flat_map(|((graph, _), prepared)| {
                prepared.iter().filter_map(|(id, prepared)| {
                    Some((graph.nodes.get(id)?, prepared))
                })
            }),
        options.yes
    )
}

/// The updates that were made before an install. Dropped without
/// [`FirstUpdates::keep`], they are undone: nothing was installed that needs
/// them.
#[derive(Default)]
struct FirstUpdates {
    /// Their transactions, the oldest first.
    transactions: Vec<String>
}

impl FirstUpdates {
    /// Makes `updates`: several in one transaction, as files can move between
    /// them, when all of them can be updated like that.
    ///
    /// # Errors
    ///
    /// Returns an error if an update fails.
    fn make(
        updates: &[FirstUpdate],
        options: &InstallOptions<'_>
    ) -> Result<Self> {
        let mut made = Self::default();
        if updates.is_empty() {
            return Ok(made);
        }
        let logs = || -> Result<HashSet<String>> {
            Ok(transaction::list_transactions()?
                .into_iter()
                .map(|transaction| transaction.id)
                .collect())
        };
        let before = logs()?;
        let result = Self::run(updates, options);
        made.transactions = logs()?.difference(&before).cloned().collect();
        // The IDs sort by the time they were made.
        made.transactions.sort_unstable();
        result.map(|()| made)
    }

    /// Does the work of [`FirstUpdates::make`].
    ///
    /// # Errors
    ///
    /// Returns an error if an update fails.
    fn run(
        updates: &[FirstUpdate],
        options: &InstallOptions<'_>
    ) -> Result<()> {
        // `update_together` knows no dry run.
        if updates.len() > 1 && !options.dry_run {
            let installed: Vec<types::InstallManifest> = updates
                .iter()
                .map(|update| types::InstallManifest {
                    scope: update.scope,
                    ..update.installed.clone()
                })
                .collect();
            let done =
                crate::cmd::update::update_together(&installed, options.yes)
                    .map_err(|e| {
                        let names: Vec<String> =
                            installed.iter().map(installed_label).collect();
                        let message = anyhow!(
                            "could not update {} first: {e:#}",
                            names.join(", ")
                        );
                        Code::keep(&e, message)
                    })?;
            if done {
                return updates.iter().try_for_each(FirstUpdate::check_updated);
            }
        }
        updates.iter().try_for_each(|update| update.run(options))
    }

    /// Keeps them: the install is done.
    fn keep(mut self) {
        self.transactions.clear();
    }
}

impl Drop for FirstUpdates {
    fn drop(&mut self) {
        for id in self.transactions.iter().rev() {
            if let Err(e) = crate::cmd::post_transaction::rollback(id) {
                eprintln!(
                    "{} An update made for this install could not be undone: \
                     {e:#}\n   Run 'zoi transaction undo {id}' to try again.",
                    "Warning:".yellow().bold()
                );
                // An older one may need what this one left.
                return;
            }
        }
    }
}

/// The installed packages in `kept` (used instead of installing their node
/// of `graph`) that are too old for a package being installed, and are to be
/// updated first.
///
/// # Errors
///
/// Returns an error if one of them is not in a registry or its newest build
/// is not the one needed.
fn outdated_dependencies(
    graph: &resolver::DependencyGraph,
    kept: &[(String, types::InstallManifest)],
    options: &InstallOptions<'_>
) -> Result<Vec<FirstUpdate>> {
    let outdated = resolver::outdated_dependencies(graph, kept);
    if outdated.is_empty() {
        return Ok(Vec::new());
    }
    // `zoi update` installs the newest build, and a frozen install only
    // what the lockfile names.
    let cannot: Vec<String> = outdated
        .iter()
        .filter(|dep| {
            options.frozen
                || dep.installed.registry_handle == "local"
                || !zoi_resolver::resolve::resolve_package_and_version(
                    &installed_source(&dep.installed),
                    None,
                    true,
                    options.yes
                )
                .is_ok_and(|(_, version, ..)| {
                    version == dep.resolved
                        // Or its last published build, which `zoi update`
                        // takes as well.
                        || graph.older.iter().any(|older| {
                            older.name == dep.installed.name
                                && older.repo == dep.installed.repo
                                && older.sub_package
                                    == dep.installed.sub_package
                        })
                })
        })
        .map(ToString::to_string)
        .collect();
    if !cannot.is_empty() {
        return Err(anyhow!(
            "{}.\nInstall a version that fits first, or use --force to \
             install the needed version over the installed one.",
            cannot.join(";\n")
        ));
    }
    println!(
        "{} These installed packages are too old and are updated first:",
        "::".bold().blue()
    );
    for dep in &outdated {
        println!("  {dep}");
    }
    let mut updates: Vec<FirstUpdate> = Vec::new();
    for dep in &outdated {
        if !updates.iter().any(|update| update.is_of(&dep.installed)) {
            updates.push(FirstUpdate {
                installed: dep.installed.clone(),
                scope: dep.installed.scope,
                needed: Some((dep.to_string(), dep.resolved.clone()))
            });
        }
    }
    Ok(updates)
}

/// The installed packages that have a file of a package `graph` installs, and
/// whose newest build no longer has it: it moved from one to the other, as
/// `libverto.so.1` did from krb5 to libverto. They are updated first.
///
/// Found by the file lists of the registry's index. Without them the check of
/// the archives refuses the install.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn owners_of_moved_files(
    graph: &resolver::DependencyGraph,
    options: &InstallOptions<'_>
) -> Result<Vec<FirstUpdate>> {
    use zoi_install::file_conflicts::listed_files;

    let place = |file: &str, scope| {
        zoi_core::utils::expand_placeholders(
            file,
            std::path::Path::new(""),
            scope
        )
        .ok()
    };
    let name_of = |file: &str| file.rsplit('/').next().map(str::to_string);
    let mut wanted: HashMap<(types::Scope, String), &resolver::InstallNode> =
        HashMap::new();
    // To leave out most files of the installed packages quickly.
    let mut names: HashSet<String> = HashSet::new();
    for node in graph.nodes.values().filter(|n| !n.pkg.install_private) {
        let scope = node.pkg.scope;
        for file in listed_files(node).unwrap_or_default() {
            let is_elsewhere = file.starts_with("${pkgstore}")
                || (file.starts_with("${usrroot}")
                    && scope != types::Scope::System);
            if !is_elsewhere && let Some(path) = place(&file, scope) {
                names.extend(name_of(&file));
                wanted.insert((scope, path), node);
            }
        }
    }
    let mut found: Vec<FirstUpdate> = Vec::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    for manifest in local::get_installed_packages()? {
        let is_same = |node: &resolver::InstallNode| {
            node.pkg.scope == manifest.scope
                && node.registry_handle == manifest.registry_handle
                && node.pkg.repo.eq_ignore_ascii_case(&manifest.repo)
                && node.pkg.name.eq_ignore_ascii_case(&manifest.name)
        };
        if manifest.registry_handle == "local"
            || graph.nodes.values().any(is_same)
            || found.iter().any(|update| update.is_of(&manifest))
        {
            continue;
        }
        let taken: HashMap<(types::Scope, String), &resolver::InstallNode> =
            manifest
                .installed_files
                .iter()
                .filter(|file| {
                    !file.starts_with("${pkgstore}")
                        && name_of(file).is_some_and(|n| names.contains(&n))
                })
                .filter_map(|file| {
                    let at = (manifest.scope, place(file, manifest.scope)?);
                    let node = *wanted.get(&at)?;
                    Some((at, node))
                })
                .collect();
        let Some(new_owner) = taken.values().next() else {
            continue;
        };
        let Ok(Some(upgrade)) =
            crate::cmd::update::upgrade_of(&manifest, options.yes)
        else {
            continue;
        };
        let builds: Vec<&resolver::InstallNode> = upgrade
            .graph
            .nodes
            .values()
            .filter(|n| is_same(n))
            .collect();
        let gives_up = builds.iter().all(|build| {
            build.store_version() != manifest.store_version()
                && listed_files(build).is_some_and(|files| {
                    !files.iter().any(|file| {
                        place(file, manifest.scope).is_some_and(|path| {
                            taken.contains_key(&(manifest.scope, path))
                        })
                    })
                })
        });
        if let Some(build) = builds.first().filter(|_| gives_up) {
            let reason = format!(
                "'{}' {} has files that are now in '{}'",
                installed_label(&manifest),
                manifest.store_version(),
                zoi_install::compat::display_name(new_owner)
            );
            println!("{} {reason}. It is updated first.", "::".bold().blue());
            found.push(FirstUpdate {
                scope: manifest.scope,
                needed: Some((reason, build.version.clone())),
                installed: manifest
            });
        }
    }
    Ok(found)
}

/// Has the solver take the first entry of an options group nobody chose
/// from, until it is dropped.
struct Presuming(SolverOptions);

impl Presuming {
    /// Starts it.
    fn start() -> Self {
        let before = solver_options();
        set_solver_options(SolverOptions {
            presume: true,
            ..before.clone()
        });
        Self(before)
    }
}

impl Drop for Presuming {
    fn drop(&mut self) {
        set_solver_options(self.0.clone());
    }
}

/// The `choices` of an install plan, those of every package of `graph`, and
/// its `extras`, the optional dependencies of the packages asked for that
/// are not installed.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn offers_json(
    graph: &resolver::DependencyGraph,
    all_optional: bool
) -> Result<(Vec<serde_json::Value>, Vec<serde_json::Value>)> {
    let installed = local::get_installed_packages()?;
    let mut choices = Vec::new();
    let mut extras = Vec::new();
    let mut nodes: Vec<_> = graph.nodes.iter().collect();
    nodes.sort_by_key(|(id, _)| *id);
    for (_, node) in nodes {
        let Some(deps) = node.declared_dependencies() else {
            continue;
        };
        let subs: Vec<String> = node
            .pkg
            .effective_sub_package(node.sub_package.as_deref())
            .map(str::to_string)
            .into_iter()
            .collect();
        let (groups, optional) =
            offers(&deps, &subs, &node.chosen_options, &node.chosen_optionals);
        let id = node.progress_name();
        let entry = |offer: &Offer| {
            json!({
                "entry": offer.entry,
                "package": offer.package,
                "about": offer.about,
                "picked": offer.picked,
            })
        };
        choices.extend(groups.iter().map(|group| {
            json!({
                "for": id,
                "name": group.name,
                "question": group.question,
                "many": group.many,
                "options": group.options.iter().map(entry).collect::<Vec<_>>(),
            })
        }));
        if !matches!(node.reason, types::InstallReason::Direct) {
            continue;
        }
        for mut offer in optional {
            let is_there = installed.iter().any(|manifest| {
                let sub = manifest
                    .sub_package
                    .as_ref()
                    .map_or_else(String::new, |sub| format!(":{sub}"));
                let source =
                    format!("@{}/{}{sub}", manifest.repo, manifest.name);
                offer.package == source
                    || offer.package
                        == format!("@{}/{}", manifest.repo, manifest.name)
            });
            if is_there {
                continue;
            }
            offer.picked |= all_optional;
            let mut extra = entry(&offer);
            if let Some(extra) = extra.as_object_mut() {
                extra.insert("for".to_string(), json!(id));
            }
            extras.push(extra);
        }
    }
    Ok((choices, extras))
}

/// Prints the `--plan-json` plan of an install with nothing to do: no
/// packages, and how many of the requested ones are installed already
/// (`skipped`). Returns [`Outcome::Planned`].
///
/// # Errors
///
/// Returns an error if the plan cannot be written.
pub(crate) fn emit_empty_plan(
    scope: types::Scope,
    frozen: bool,
    retry: u32,
    skipped: usize
) -> Result<Outcome> {
    ux::emit_plan_json_v1(
        "install",
        empty_plan(scope, frozen, retry, skipped)
    )?;
    Ok(Outcome::Planned)
}

/// The plan [`emit_empty_plan`] prints, with the fields of every install
/// plan.
fn empty_plan(
    scope: types::Scope,
    frozen: bool,
    retry: u32,
    skipped: usize
) -> serde_json::Value {
    json!({
        "dry_run": true,
        "frozen": frozen,
        "retry_attempts": retry,
        "scope": format!("{scope:?}"),
        "totals": {
            "direct_packages": 0,
            "dependencies": 0,
            "download_bytes": 0,
            "installed_bytes": 0,
            "skipped_existing": skipped,
        },
        "packages": [],
        "choices": [],
        "extras": [],
        "non_zoi_dependencies": [],
    })
}

/// Records the requested packages in the project's `zoi.lua` for `--save`.
///
/// `installed` is every package the installer actually finished, which
/// includes transitive dependencies. Only the packages the user asked for
/// are recorded, as the user typed them: writing the whole graph into
/// `packages({...})` would pin every dependency into the project file and
/// make the project no longer track updates. A request is matched to what
/// was installed by package identity (repository, name, sub-package), since
/// the installer only knows the recipe it resolved the request to.
///
/// Failures are warnings rather than errors, because by the time this runs the
/// packages are installed and the transaction is committed, so there is
/// nothing sensible to roll back to.
fn save_sources_to_zoi_lua(
    requested: &[String],
    installed: &[InstalledIdentity]
) {
    // In the order the user typed them in, rather than the order the
    // parallel install happened to finish in.
    let mut to_save: Vec<String> = requested
        .iter()
        .filter(|src| installed.iter().any(|pkg| pkg.matches(src)))
        .cloned()
        .collect();
    to_save.dedup();
    save_requested_to_zoi_lua(&to_save);
}

/// Writes `to_save` (requests as the user typed them) into the project's
/// `zoi.lua` and reports it; see [`save_sources_to_zoi_lua`].
fn save_requested_to_zoi_lua(to_save: &[String]) {
    if to_save.is_empty() {
        return;
    }

    if let Err(e) = project::config::add_packages_to_config(to_save) {
        eprintln!(
            "{}: Failed to save packages to zoi.lua: {}",
            "Warning".yellow().bold(),
            e
        );
    } else {
        println!(
            "{} Saved to zoi.lua: {}",
            "::".bold().blue(),
            to_save.join(", ").dimmed()
        );
    }
}

/// Installs the dependencies `deps` through their own package managers
/// (`native:`, `npm:`, ...).
///
/// # Errors
///
/// Returns an error if a dependency cannot be read or installed.
fn install_external_dependencies(
    deps: &[String],
    scope: types::Scope,
    yes: bool,
    all_optional: bool
) -> Result<()> {
    if deps.is_empty() {
        return Ok(());
    }
    println!(
        "\n{} Installing external dependencies...",
        "::".bold().blue()
    );
    let live = Live::new("Installing", deps.len());
    let processed = Mutex::new(HashSet::new());
    let mut installed = Vec::new();
    for dep in deps {
        crate::pkg::install::dep_install::install_dependency(
            &crate::pkg::dependencies::parse_dependency_string(dep)?,
            "install",
            scope,
            yes,
            all_optional,
            &processed,
            &mut installed,
            Some(&live)
        )?;
        live.advance();
    }
    Ok(())
}

/// Keeps only the external dependencies still required after pruning
/// already-installed nodes.
///
/// A dependency survives when it is requested directly as a source or is
/// declared by a surviving graph node. With `--deps-only`, dependencies of
/// skipped (already-installed) nodes survive as well, because the caller
/// explicitly wants dependencies installed even when the direct package is
/// already present.
fn filter_relevant_non_zoi_deps(
    non_zoi_deps: Vec<String>,
    sources_to_process: &[String],
    graph: &resolver::DependencyGraph,
    skipped_dep_strings: &[String],
    deps_only: bool
) -> Vec<String> {
    fn insert_external(
        valid: &mut HashSet<String>,
        dep_strings: impl IntoIterator<Item = impl AsRef<str>>
    ) {
        for dep_str in dep_strings {
            if let Ok(dep) = zoi_deps::parse_dependency_string(dep_str.as_ref())
                && dep.manager != "zoi"
            {
                valid.insert(dep_str.as_ref().to_string());
            }
        }
    }

    let mut valid_non_zoi_deps = HashSet::new();
    insert_external(&mut valid_non_zoi_deps, sources_to_process);
    insert_external(
        &mut valid_non_zoi_deps,
        graph
            .nodes
            .values()
            .flat_map(|node| node.dependencies.clone())
    );
    if deps_only {
        insert_external(&mut valid_non_zoi_deps, skipped_dep_strings);
    }
    non_zoi_deps
        .into_iter()
        .filter(|dep| valid_non_zoi_deps.contains(dep))
        .collect()
}

/// The build type and whether to force a build from source for `node`:
/// the `type` and `install_method` of its `packages({...})` entry in
/// zoi.lua, else the command's `--type` and `--build`.
///
/// # Errors
///
/// Returns an error for an `install_method` other than `source`,
/// `pre-compiled` or `pre-built`.
fn node_build_settings<'b>(
    project_config: Option<&'b project::config::ProjectConfig>,
    node: &resolver::InstallNode,
    build_type: Option<&'b str>,
    build: bool
) -> Result<(Option<&'b str>, bool)> {
    let Some(spec) = project_config.and_then(|config| {
        config.package_spec(
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref()
        )
    }) else {
        return Ok((build_type, build));
    };
    let force_build = match spec.install_method.as_deref() {
        None | Some("pre-compiled" | "pre-built") => build,
        Some("source") => true,
        Some(other) => {
            return Err(anyhow!(
                "zoi.lua: unknown install_method '{other}' for '{}' (expected \
                 \"source\" or \"pre-compiled\").",
                node.pkg.name
            ));
        }
    };
    Ok((spec.package_type.as_deref().or(build_type), force_build))
}

/// An installed sub-package at another build than a sub-package of the same
/// package being installed.
#[derive(Debug, Clone)]
struct SiblingMismatch {
    /// The installed sibling.
    installed: types::InstallManifest,
    /// The sub-package being installed, as `name:sub`.
    installing: String,
    /// The build being installed (`[epoch_]version-revision`).
    target: String,
    /// Whether the build being installed is newer than the sibling's, so
    /// updating the sibling brings the two to the same build.
    behind: bool
}

/// `name:sub` (or `name`) of an installed package, for messages.
fn installed_label(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    }
}

/// The request for the installed package `manifest`, without a version:
/// `#handle@repo/name[:sub]`.
fn installed_source(manifest: &types::InstallManifest) -> String {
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

/// Whether `a` and `b` are installs of the same package (registry,
/// repository and name; any sub-package).
fn same_package(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    a.name.eq_ignore_ascii_case(&b.name)
        && a.repo.eq_ignore_ascii_case(&b.repo)
        && a.registry_handle.eq_ignore_ascii_case(&b.registry_handle)
}

/// The sub-packages among `installed` that belong to the same package as
/// `node` (same registry, repository and name; another sub-package, one
/// the new build still provides) and are installed at another build.
///
/// The sub-packages of a package are built together and share its store
/// directory, so they are meant to be installed from the same build: these
/// are the ones installing `node` alone would leave on another one.
fn sibling_mismatches(
    node: &resolver::InstallNode,
    installed: &[types::InstallManifest]
) -> Vec<SiblingMismatch> {
    let Some(sub) = node.sub_package.as_deref() else {
        return Vec::new();
    };
    let target = zoi_core::version::FullVersion::new(
        node.pkg.epoch,
        &node.version,
        &node.revision
    );
    installed
        .iter()
        .filter_map(|manifest| {
            let other = manifest.sub_package.as_deref()?;
            let current = zoi_core::version::FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            );
            let sibling = other != sub
                && manifest.name.eq_ignore_ascii_case(&node.pkg.name)
                && manifest.repo.eq_ignore_ascii_case(&node.pkg.repo)
                && manifest
                    .registry_handle
                    .eq_ignore_ascii_case(&node.registry_handle)
                && node
                    .pkg
                    .sub_packages
                    .as_ref()
                    .is_none_or(|subs| subs.iter().any(|s| s == other));
            (sibling && current.cmp(&target) != std::cmp::Ordering::Equal).then(
                || SiblingMismatch {
                    installed: manifest.clone(),
                    installing: format!("{}:{sub}", node.pkg.name),
                    target: node.store_version(),
                    behind: zoi_core::version::is_newer(current, target)
                }
            )
        })
        .collect()
}

/// The sibling mismatches (see [`sibling_mismatches`]) of the registry
/// sub-packages `graph` installs, each with the scope it is installed in.
/// A sibling the graph installs itself is not left behind, so it is not
/// one.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn graph_sibling_mismatches(
    graph: &resolver::DependencyGraph,
    scope_override: Option<types::Scope>
) -> Result<Vec<(types::Scope, SiblingMismatch)>> {
    let mut installed_by_scope: Vec<(
        types::Scope,
        Vec<types::InstallManifest>
    )> = Vec::new();
    let mut found: Vec<(types::Scope, SiblingMismatch)> = Vec::new();
    for node in graph.nodes.values() {
        // A local archive or recipe is in no registry to update from.
        if node.sub_package.is_none() || node.registry_handle == "local" {
            continue;
        }
        let scope = scope_override.unwrap_or(node.pkg.scope);
        if !installed_by_scope.iter().any(|(s, _)| *s == scope) {
            installed_by_scope
                .push((scope, local::get_installed_manifests_in_scope(scope)?));
        }
        let Some((_, installed)) =
            installed_by_scope.iter().find(|(s, _)| *s == scope)
        else {
            continue;
        };
        for mismatch in sibling_mismatches(node, installed) {
            let in_graph = graph.nodes.values().any(|other| {
                other.sub_package == mismatch.installed.sub_package
                    && other
                        .pkg
                        .name
                        .eq_ignore_ascii_case(&mismatch.installed.name)
                    && other
                        .pkg
                        .repo
                        .eq_ignore_ascii_case(&mismatch.installed.repo)
            });
            let seen = found.iter().any(|(s, m)| {
                *s == scope
                    && same_package(&m.installed, &mismatch.installed)
                    && m.installed.sub_package == mismatch.installed.sub_package
            });
            if !in_graph && !seen {
                found.push((scope, mismatch));
            }
        }
    }
    Ok(found)
}

/// Which installed sub-packages are to be brought to the build of the
/// sub-packages of the same package being installed, before those are: a
/// sibling at an older build is updated (with `zoi update`, which takes all of
/// the package's installed sub-packages along), so the package's sub-packages
/// stay on one build, as Debian's and Fedora's split packages do with
/// exact-version dependencies.
///
/// Only an older sibling is updated, and only when the build being
/// installed is the newest (what the update installs); otherwise, and for a
/// sibling newer than the build being installed, a warning says how to
/// match them. With `--keep-siblings` the siblings are left as they are.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn outdated_siblings(
    graph: &resolver::DependencyGraph,
    scope_override: Option<types::Scope>,
    options: &InstallOptions<'_>
) -> Result<Vec<FirstUpdate>> {
    let mismatches = graph_sibling_mismatches(graph, scope_override)?;
    let mut to_update: Vec<(types::Scope, types::InstallManifest)> = Vec::new();
    for (scope, mismatch) in &mismatches {
        let label = installed_label(&mismatch.installed);
        let current = mismatch.installed.store_version();
        if !mismatch.behind {
            eprintln!(
                "{} '{}' is installed at {}, newer than the {} of '{}' being \
                 installed. Sub-packages of a package are meant to come from \
                 the same build: install '{}' at the version of '{}' to match \
                 them.",
                "Warning:".yellow().bold(),
                label,
                current,
                mismatch.target,
                mismatch.installing,
                mismatch.installing,
                label
            );
            continue;
        }
        if options.keep_siblings {
            println!(
                "{} Keeping '{}' at {} (--keep-siblings); '{}' is installed \
                 at {}.",
                "::".bold().blue(),
                label.cyan(),
                current.yellow(),
                mismatch.installing.cyan(),
                mismatch.target.green()
            );
            continue;
        }
        // `zoi update` installs the newest build: only when that is the one
        // being installed does updating bring the two together.
        let newest = zoi_resolver::resolve::resolve_package_and_version(
            &installed_source(&mismatch.installed),
            None,
            true,
            options.yes
        )
        .ok()
        .map(|(pkg, version, ..)| {
            zoi_core::version::file_version(pkg.epoch, &version, &pkg.revision)
        });
        if newest.as_deref() != Some(mismatch.target.as_str()) {
            eprintln!(
                "{} '{}' stays at {}: '{}' is being installed at {}, which is \
                 not the newest build. Sub-packages of a package are meant to \
                 come from the same build: install '{}' at {} too to match \
                 them.",
                "Warning:".yellow().bold(),
                label,
                current,
                mismatch.installing,
                mismatch.target,
                label,
                mismatch.target
            );
            continue;
        }
        if !to_update
            .iter()
            .any(|(s, m)| s == scope && same_package(m, &mismatch.installed))
        {
            to_update.push((*scope, mismatch.installed.clone()));
        }
    }
    if to_update.is_empty() {
        return Ok(Vec::new());
    }
    println!(
        "{} Sub-packages of a package come from the same build. Updating \
         these first (--keep-siblings leaves them as they are):",
        "::".bold().blue()
    );
    for (_, mismatch) in mismatches.iter().filter(|(scope, m)| {
        m.behind
            && to_update
                .iter()
                .any(|(s, u)| s == scope && same_package(u, &m.installed))
    }) {
        println!(
            "  {} {} -> {} (with '{}')",
            installed_label(&mismatch.installed).cyan(),
            mismatch.installed.store_version().yellow(),
            mismatch.target.green(),
            mismatch.installing
        );
    }
    Ok(to_update
        .into_iter()
        .map(|(scope, installed)| FirstUpdate {
            installed,
            scope,
            needed: None
        })
        .collect())
}

/// Leaves the sub-packages out of `graph` that would replace an installed
/// package from before it was split without all of it: something needs only
/// one of them, which that package meets as it is.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or if the user
/// asked for such a sub-package.
fn keep_whole_packages(graph: &mut resolver::DependencyGraph) -> Result<()> {
    let installed = local::get_installed_packages()?;
    let mut kept = Vec::new();
    for (id, node) in &graph.nodes {
        let Some(whole) =
            split::staying_whole(node, graph.nodes.values(), &installed)
        else {
            continue;
        };
        if matches!(node.reason, types::InstallReason::Direct) {
            return Err(anyhow!("{}.", split::update_first(node, whole)));
        }
        kept.push(id.clone());
    }
    for id in kept {
        graph.nodes.remove(&id);
        let children = graph.adj.remove(&id).unwrap_or_default();
        if let Some(root) = graph.adj.get_mut("$root") {
            root.remove(&id);
            root.extend(children);
        }
    }
    Ok(())
}

/// Creates the install plan, honouring each package's build settings from
/// zoi.lua (see [`node_build_settings`]).
///
/// # Errors
///
/// Returns an error if a package's build settings are invalid or the plan
/// cannot be created.
fn create_plan(
    nodes: &HashMap<String, resolver::InstallNode>,
    project_config: Option<&project::config::ProjectConfig>,
    build_type: Option<&str>,
    build: bool
) -> Result<HashMap<String, plan::InstallAction>> {
    if project_config.is_none() {
        return plan::create_install_plan(nodes, build_type, build);
    }
    let mut groups: HashMap<
        (Option<&str>, bool),
        HashMap<String, resolver::InstallNode>
    > = HashMap::new();
    for (id, node) in nodes {
        let settings =
            node_build_settings(project_config, node, build_type, build)?;
        groups
            .entry(settings)
            .or_default()
            .insert(id.clone(), node.clone());
    }
    let mut install_plan = HashMap::new();
    for ((group_type, group_build), group) in groups {
        install_plan.extend(plan::create_install_plan(
            &group,
            group_type,
            group_build
        )?);
    }
    Ok(install_plan)
}

/// Checks the project against its zoi.lock after a project install
/// (`zoi install` with no names) that went into the project's store.
///
/// The check runs when zoi.lock existed before the install, so there is a
/// record to compare with. A `--frozen` install checks that every locked
/// package is installed at its locked version; the file hashes are only
/// compared otherwise, because they are recorded for the store they were
/// computed in and do not carry over to another checkout.
///
/// # Errors
///
/// Returns an error if the project does not match zoi.lock.
fn verify_project(
    is_project_install: bool,
    lockfile_existed: bool,
    frozen: bool,
    scope: Option<types::Scope>
) -> Result<()> {
    if !is_project_install
        || !(lockfile_existed || frozen)
        || scope != Some(types::Scope::Project)
    {
        return Ok(());
    }
    project::verify::run_with(!frozen)
        .map_err(|e| e.context("The project does not match zoi.lock"))
}

impl<'a> Orchestrator<'a> {
    /// Creates a new orchestrator with the given options.
    pub fn new(options: InstallOptions<'a>) -> Self {
        Self { options }
    }

    /// Runs the installation for the given sources.
    ///
    /// # Errors
    ///
    /// Returns an error if the installation fails at any stage.
    ///
    /// # Panics
    ///
    /// Panics if any of the internal mutexes (failed packages, prepared nodes,
    /// etc.) are poisoned.
    pub fn run(
        &self,
        sources: &[String],
        repo: Option<String>
    ) -> Result<Outcome> {
        let options = &self.options;
        if options.plan_json && !options.dry_run {
            return Err(anyhow!("--plan-json requires --dry-run"));
        }
        util::set_download_retry_attempts(options.retry);
        // The resolution and each package look at what is installed.
        let _kept_manifests = local::keep_manifests();

        // With no names, `zoi install` installs the project's packages from
        // its zoi.lua; without one, a plugin may handle the project (an npm
        // or Python project, say).
        if sources.is_empty()
            && repo.is_none()
            && !options.frozen
            && !std::path::Path::new("zoi.lua").exists()
        {
            if let Some(pm) = options.plugin_manager
                && pm.trigger_project_install_hook()?
            {
                return Ok(Outcome::Installed);
            }
            return Err(anyhow!(
                "No packages specified for installation, and there is no \
                 zoi.lua in this directory to install a project from."
            ));
        }

        let mut scope_override = Some(options.scope);

        if options.frozen {
            if repo.is_some() || !sources.is_empty() {
                return Err(anyhow!(
                    "--frozen can only be used without explicit sources or \
                     --repo."
                ));
            }
            if options.save {
                return Err(anyhow!(
                    "--save cannot be used with --frozen because the lockfile \
                     must remain unchanged."
                ));
            }
            if !std::path::Path::new("zoi.lua").exists() {
                return Err(anyhow!(
                    "--frozen requires a local zoi.lua in the current project."
                ));
            }
            if !std::path::Path::new("zoi.lock").exists() {
                return Err(anyhow!(
                    "--frozen requires zoi.lock. Generate it first with a \
                     normal project install."
                ));
            }
            if let Some(scope) = scope_override
                && scope != types::Scope::Project
            {
                return Err(anyhow!(
                    "--frozen is only supported for project scope installs \
                     (and so not for a project that sets config.local = \
                     false)."
                ));
            }
            scope_override = Some(types::Scope::Project);
            zoi_core::frozen::set_frozen(true);
        }

        // `--save` records the installed packages in the project's `zoi.lua`,
        // so it only makes sense for a project-scope install. Failing loudly
        // beats installing successfully and then silently dropping the user's
        // intent on the floor.
        if options.save {
            // Check for the missing file first. Without a zoi.lua the scope
            // falls back to User, so the scope check below would fire first and
            // send the user to `--local`, only for them to hit the real problem
            // on the next attempt.
            if !std::path::Path::new("zoi.lua").exists() {
                return Err(anyhow!(
                    "--save records packages in this project's zoi.lua, but \
                     no zoi.lua was found in the current directory.\n\nCreate \
                     one with:\n\n    zoi init\n\nOr drop --save to install \
                     without recording the package."
                ));
            }
            if scope_override != Some(types::Scope::Project) {
                return Err(anyhow!(
                    "--save records packages in this project's zoi.lua, so it \
                     only applies to project-scope installs. Drop the scope \
                     override, or pass --local to install into the project."
                ));
            }
        }

        let lockfile_exists = sources.is_empty()
            && repo.is_none()
            && std::path::Path::new("zoi.lock").exists()
            && std::path::Path::new("zoi.lua").exists();

        let mut sources_to_process: Vec<String> = sources.to_vec();
        let mut is_project_install = false;
        let mut frozen_packages = None;
        let mut missing_imports = Vec::new();
        let mut _repo_workspace = None;
        let mut project_config = options.project_config.clone();

        if options.frozen {
            let lockfile = project::lockfile::read_zoi_lock()?;
            project::lockfile::ensure_manifest_matches(
                &lockfile,
                std::path::Path::new("zoi.lua")
            )?;
            let mut locked_packages =
                project::lockfile::locked_packages(&lockfile);
            if options.dry_run {
                missing_imports = project::imports::retain_present_locked(
                    &lockfile,
                    std::path::Path::new("."),
                    &mut locked_packages
                )?;
            } else {
                project::imports::materialize_locked(
                    &lockfile,
                    std::path::Path::new(".")
                )?;
            }
            sources_to_process = locked_packages
                .iter()
                .map(|entry| entry.source.clone())
                .collect();
            if sources_to_process.is_empty() && missing_imports.is_empty() {
                return Err(anyhow!(
                    "zoi.lock is empty. Cannot continue with --frozen."
                ));
            }
            frozen_packages = Some(locked_packages);
            if !options.plan_json {
                println!(
                    "{} --frozen enabled. Installing pinned lockfile sources \
                     only...",
                    "::".bold().blue()
                );
            }
            // Per-package build settings (`type`, `install_method`) still
            // come from zoi.lua, which matches the lockfile.
            if project_config.is_none() {
                project_config = project::config::load().ok();
            }
            is_project_install = true;
        } else if sources.is_empty() && repo.is_none() {
            let mut config = project::config::load()?;
            let config_file = "zoi.lua";
            if !options.plan_json {
                if lockfile_exists {
                    println!(
                        "{} zoi.lock found. Installing from {}, then \
                         verifying the project against zoi.lock...",
                        "::".bold().blue(),
                        config_file
                    );
                } else {
                    println!(
                        "{} Installing project packages from {}...",
                        "::".bold().blue(),
                        config_file
                    );
                }
            }
            config.apply_registries()?;
            if options.dry_run {
                missing_imports = project::imports::resolve_present(
                    &mut config,
                    std::path::Path::new(".")
                )?;
            } else {
                project::lockfile::record_project_config(
                    &config,
                    std::path::Path::new(config_file)
                )?;
                let resolved_imports = project::imports::resolve(
                    &mut config,
                    std::path::Path::new(".")
                )?;
                project::lockfile::record_imports(&resolved_imports)?;
            }
            sources_to_process.clone_from(&config.pkgs);
            if scope_override.is_none() {
                scope_override = Some(config.package_scope());
            }
            project_config = Some(config);
            is_project_install = true;
        }

        for import in &missing_imports {
            eprintln!(
                "{}: import '{import}' is not in .zoi/imports{}. A dry run \
                 does not clone it, so the packages that need it are left out \
                 of the plan.",
                "Note".yellow().bold(),
                if options.frozen {
                    " at the commit zoi.lock pins"
                } else {
                    ""
                }
            );
        }

        if let Some(repo_spec) = repo {
            if scope_override == Some(types::Scope::Project) {
                return Err(anyhow!(
                    "Installing from a repository to a project scope is not \
                     supported."
                ));
            }
            crate::pkg::repo_install::confirm_repository_source(
                &repo_spec,
                options.yes
            )?;
            let workspace =
                crate::pkg::repo_install::RepoWorkspace::prepare(&repo_spec)?;
            if !options.plan_json {
                println!(
                    "{} Cloned repository at commit {}",
                    "::".bold().blue(),
                    workspace.revision().cyan()
                );
            }
            sources_to_process = workspace.sources().to_vec();
            if !options.plan_json {
                for source in &sources_to_process {
                    crate::pkg::repo_install::print_prepared_source(source);
                }
            }
            _repo_workspace = Some(workspace);
        }

        if sources_to_process.is_empty() {
            if options.plan_json {
                return emit_empty_plan(
                    scope_override.unwrap_or_default(),
                    options.frozen,
                    options.retry,
                    0
                );
            }
            if is_project_install && missing_imports.is_empty() {
                println!(
                    "{} zoi.lua declares no packages. Nothing to install.",
                    "::".bold().blue()
                );
            }
            return Ok(Outcome::NothingToDo);
        }

        if options.purl {
            let mut resolved_purls = Vec::new();
            for source in &sources_to_process {
                if !options.plan_json {
                    println!(
                        "{} Fetching PURL package '{}'...",
                        "::".bold().blue(),
                        source
                    );
                }
                let ident = zoi_purl::fetch_and_store_purl_package(source)?;
                resolved_purls.push(ident);
            }
            sources_to_process = resolved_purls;
        }

        let config = zoi_core::config::read_config()?;
        let jobs = config.jobs.unwrap_or(3);
        rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .build_global()
            .ok();

        let failed_packages = Mutex::new(Vec::new());
        let mut temp_files = Vec::new();
        let mut final_sources = Vec::new();

        for source in &sources_to_process {
            if std::path::Path::new(source)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
            {
                lockfile::process_lockfile(
                    source,
                    &mut final_sources,
                    &mut temp_files,
                    scope_override.unwrap_or(types::Scope::User)
                )?;
            } else {
                final_sources.push(source.clone());
            }
        }

        let successfully_installed_sources = Mutex::new(Vec::new());
        let installed_manifests = Mutex::new(Vec::new());

        // `--force` is about the packages that were named, not what they
        // need; with `--deps-only`, about that.
        let reinstall = match (options.force, options.deps_only) {
            (false, _) => Reinstall::Nothing,
            (true, false) => Reinstall::Named,
            (true, true) => Reinstall::Everything
        };

        // --- Phase 2: Dependency Resolution ---
        let (mut graph, mut non_zoi_deps) =
            if let Some(locked_packages) = frozen_packages.as_ref() {
                resolver::build_graph_from_locked_packages(
                    locked_packages,
                    scope_override,
                    options.plan_json,
                    options.yes
                )?
            } else {
                // A plan tells of the choices nobody made yet.
                let _presuming = options.plan_json.then(Presuming::start);
                let locked = if is_project_install && lockfile_exists {
                    Some(project::lockfile::read_zoi_lock()?)
                } else {
                    None
                };
                // What is built here is its newest version, and what zoi.lock
                // names is the version it names.
                let newest_only = |node: &resolver::InstallNode| {
                    locked.as_ref().is_some_and(|lock| is_locked(lock, node))
                        || node_build_settings(
                            project_config.as_ref(),
                            node,
                            options.build_type,
                            options.build
                        )
                        .is_ok_and(|(_, build)| build)
                };
                resolver::resolve_with(
                    &resolver::Inputs {
                        sources: &final_sources,
                        scope: scope_override,
                        yes: options.yes,
                        all_optional: options.all_optional,
                        build_type: options.build_type,
                        quiet: options.plan_json,
                        project_config: project_config.clone()
                    },
                    &zoi_install::older::Policy {
                        reinstall,
                        newest_only: Some(&newest_only),
                        silent: false
                    }
                )?
            };

        let config = zoi_core::config::read_config()?;
        let mut skipped_existing_count = 0usize;
        // What has to be updated before anything is installed.
        let mut first: Vec<FirstUpdate> = Vec::new();
        if reinstall != Reinstall::Everything {
            let mut to_remove = Vec::new();
            // What is installed for each package in `to_remove`.
            let mut kept: Vec<(String, types::InstallManifest)> = Vec::new();
            // A plain project install keeps what is installed, and says so
            // when the project asks for something else.
            let project_lock = if is_project_install
                && !options.frozen
                && !options.plan_json
            {
                Some(project::lockfile::read_zoi_lock()?)
            } else {
                None
            };
            for (pkg_id, node) in &graph.nodes {
                if reinstall == Reinstall::Named
                    && matches!(node.reason, types::InstallReason::Direct)
                {
                    continue;
                }
                // The request is built directly from the node instead of
                // round-tripping through a source string because parsing
                // lowercases identifiers and drops sub-package information,
                // which made already-installed detection unreliable.
                let request_base = zoi_resolver::resolve::PackageRequest {
                    handle: None,
                    repo: (!node.pkg.repo.is_empty())
                        .then(|| node.pkg.repo.to_lowercase()),
                    name: node.pkg.name.to_lowercase(),
                    sub_package: node.sub_package.clone(),
                    version_spec: None
                };

                let target_scope = scope_override.unwrap_or(node.pkg.scope);

                // A dependency that cannot live in the requested scope (a
                // system library under a user install) is satisfied by its
                // install in a scope it allows.
                if !matches!(node.reason, types::InstallReason::Direct)
                    && let Some(allowed) = &node.pkg.scopes
                    && !allowed.contains(&target_scope)
                {
                    let mut found = None;
                    for scope in allowed {
                        found = local::find_installed_meeting(
                            &request_base,
                            *scope
                        )?
                        .into_iter()
                        .next();
                        if found.is_some() {
                            break;
                        }
                    }
                    if let Some(manifest) = found {
                        kept.push((pkg_id.clone(), manifest));
                        to_remove.push(pkg_id.clone());
                        continue;
                    }
                }

                let installed =
                    local::find_installed_meeting(&request_base, target_scope)?;

                if installed.is_empty() {
                    // Not installed in the requested scope. If it exists in
                    // another scope, inform the user but continue installing.
                    let other_scopes = [
                        types::Scope::Project,
                        types::Scope::User,
                        types::Scope::System
                    ]
                    .into_iter()
                    .filter(|s| *s != target_scope);
                    for other_scope in other_scopes {
                        if !local::find_installed_manifests_matching(
                            &request_base,
                            other_scope
                        )?
                        .is_empty()
                        {
                            let display_name = ux::format_display_name(
                                &node.registry_handle,
                                &node.pkg.repo,
                                &node.pkg.name,
                                node.sub_package.as_deref(),
                                &config
                            );
                            if !options.plan_json {
                                println!(
                                    "{} Package '{}' is already installed in \
                                     {:?} scope. Installing into {:?} scope \
                                     anyway.",
                                    "::".bold().blue(),
                                    display_name.cyan(),
                                    other_scope,
                                    target_scope
                                );
                            }
                            break;
                        }
                    }
                    continue;
                }

                let already_at_target = installed.iter().any(|m| {
                    m.version == node.version && m.revision == node.revision
                });

                let display_name = ux::format_display_name(
                    &node.registry_handle,
                    &node.pkg.repo,
                    &node.pkg.name,
                    node.sub_package.as_deref(),
                    &config
                );
                // With --deps-only the direct package is intentionally
                // skipped while its dependencies are still installed, so the
                // update hint would only mislead.
                let is_direct =
                    matches!(node.reason, types::InstallReason::Direct);
                // A local archive or recipe is not in any registry, so
                // `zoi update` cannot find its new version: installing a
                // file with another version is how such a package is
                // upgraded (or downgraded).
                let is_local = node.registry_handle == "local";
                // So does asking for another version than the installed one.
                let is_asked_for = is_direct
                    && !is_project_install
                    && !options.deps_only
                    && !already_at_target
                    && asks_for_another(&installed, node, &sources_to_process);
                // A frozen install brings the project to the locked builds,
                // so another build does not count as installed.
                if ((options.frozen || (is_direct && is_local))
                    && !already_at_target)
                    || is_asked_for
                {
                    if !options.plan_json {
                        let current = installed
                            .first()
                            .map(types::InstallManifest::store_version)
                            .unwrap_or_default();
                        println!(
                            "{} Replacing installed '{}' {} with {}.",
                            "::".bold().blue(),
                            node.pkg.name.cyan(),
                            current.yellow(),
                            zoi_core::version::file_version(
                                node.pkg.epoch,
                                &node.version,
                                &node.revision
                            )
                            .green()
                        );
                    }
                    continue;
                }
                let mismatch = project_lock.as_ref().and_then(|lock| {
                    unsatisfied_request(
                        &installed,
                        node,
                        &sources_to_process,
                        lock
                    )
                });
                // A sub-package the user named, of a package that is still in
                // one piece.
                let whole = installed.first().filter(|m| {
                    is_direct
                        && split::is_piece_of(node, m)
                        && names_sub_package(&sources_to_process, node)
                });
                // Only the packages the user asked for are reported: an
                // installed dependency being reused is the expected case.
                if let Some(whole) = whole {
                    if !options.plan_json {
                        eprintln!(
                            "{} {}.",
                            "Warning:".yellow().bold(),
                            split::update_first(node, whole)
                        );
                    }
                } else if let Some((file, wanted)) = mismatch {
                    let current = installed
                        .first()
                        .map(types::InstallManifest::store_version)
                        .unwrap_or_default();
                    eprintln!(
                        "{} '{}' is installed at {}, but {} asks for {}.",
                        "Warning:".yellow().bold(),
                        display_name.cyan(),
                        current.yellow(),
                        file,
                        wanted.green()
                    );
                    let update = update_command(node, target_scope);
                    // `--frozen` installs into the project only.
                    if target_scope == types::Scope::Project {
                        eprintln!(
                            "   {} Run '{}' to install the version in \
                             zoi.lock, or '{}' to update it.",
                            "Hint:".bold().blue(),
                            "zoi install --frozen".italic(),
                            update.italic()
                        );
                    } else {
                        eprintln!(
                            "   {} Run '{}' to update it.",
                            "Hint:".bold().blue(),
                            update.italic()
                        );
                    }
                } else if !options.plan_json && is_direct {
                    if already_at_target {
                        let full_spec =
                            format!("{}@{}", display_name, node.version);
                        if options.deps_only && is_direct {
                            println!(
                                "{} Package '{}' is already installed. \
                                 Installing its dependencies only \
                                 (--deps-only).",
                                "::".bold().green(),
                                full_spec.cyan()
                            );
                        } else {
                            println!(
                                "{} Package '{}' is already installed. \
                                 Skipping.",
                                "::".bold().green(),
                                full_spec.cyan()
                            );
                        }
                    } else {
                        let current_version = installed
                            .first()
                            .map(|m| m.version.as_str())
                            .unwrap_or_default();

                        let current_spec =
                            format!("{display_name}@{current_version}");
                        let available_spec =
                            format!("{}@{}", display_name, node.version);

                        println!(
                            "{} Package '{}' is already installed (available: \
                             {}).",
                            "::".bold().yellow(),
                            current_spec.cyan(),
                            available_spec.cyan()
                        );
                    }
                    if is_local && !options.deps_only {
                        println!(
                            "   {} To reinstall it, run: {}",
                            "Hint:".bold().blue(),
                            "zoi install --force <file>".italic()
                        );
                    } else if !(options.deps_only && is_direct) {
                        // No registry updates a build from a file.
                        let from_file = installed
                            .first()
                            .is_some_and(|m| m.registry_handle == "local");
                        let command = if from_file {
                            format!(
                                "zoi install {}@{}",
                                node.pkg.name, node.version
                            )
                        } else {
                            update_command(node, target_scope)
                        };
                        println!(
                            "   {} To {} it, run: {}",
                            "Hint:".bold().blue(),
                            if from_file { "replace" } else { "update" },
                            command.italic()
                        );
                    }
                }
                if let Some(manifest) = installed.into_iter().next() {
                    kept.push((pkg_id.clone(), manifest));
                }
                to_remove.push(pkg_id.clone());
            }
            if !options.plan_json {
                first = outdated_dependencies(&graph, &kept, options)?;
            }
            skipped_existing_count = to_remove.len();

            // Snapshot the dependency lists of skipped nodes before removal:
            // with --deps-only the caller explicitly wants dependencies
            // installed even when the direct package is already present.
            let skipped_dep_strings: Vec<String> = if options.deps_only {
                to_remove
                    .iter()
                    .filter_map(|id| graph.nodes.get(id))
                    .flat_map(|node| node.dependencies.clone())
                    .collect()
            } else {
                Vec::new()
            };

            for pkg_id in to_remove {
                graph.nodes.remove(&pkg_id);
                if let Some(children) = graph.adj.remove(&pkg_id)
                    && let Some(root_children) = graph.adj.get_mut("$root")
                {
                    for child in children {
                        root_children.insert(child);
                    }
                }
                if let Some(root_children) = graph.adj.get_mut("$root") {
                    root_children.remove(&pkg_id);
                }
            }

            non_zoi_deps = filter_relevant_non_zoi_deps(
                non_zoi_deps,
                &sources_to_process,
                &graph,
                &skipped_dep_strings,
                options.deps_only
            );
        }

        if options.force {
            keep_whole_packages(&mut graph)?;
        }

        // The sub-packages of a package come from one build: installed
        // siblings of what is installed at an older one are updated first.
        // A frozen install installs exactly the lockfile, and a plan only
        // describes this install.
        // So are packages that have a file which moved to one of these.
        if !options.frozen && !options.plan_json {
            let siblings = outdated_siblings(&graph, scope_override, options)?;
            let owners = owners_of_moved_files(&graph, options)?;
            for update in siblings.into_iter().chain(owners) {
                if !first.iter().any(|f| f.is_of(&update.installed)) {
                    first.push(update);
                }
            }
        }
        // The checks below are about what will be there after them.
        let mut updates =
            resolve_first_updates(&mut first, &graph, options.yes)?;
        // `--force`, a lockfile and a plan are about exactly these builds.
        let mut is_joined = false;
        if !options.force && !options.frozen && !options.plan_json {
            let _kept_manifests = local::keep_manifests();
            let joined = update_what_is_in_the_way(
                &mut first,
                &graph,
                &updates,
                &local::get_installed_packages()?,
                options.yes
            );
            if let Some(joined) = joined {
                updates = joined;
                is_joined = true;
            }
        }
        // They change the system, so they wait for the checks and the
        // question below. A dry run only shows them; those that only work
        // together are listed above.
        if options.dry_run && is_joined {
            first.clear();
        } else if options.dry_run {
            for update in first.drain(..) {
                update.run(options)?;
            }
        }

        // On a system other than ZoiOS, ZoiOS-only dependencies the host
        // provides itself (its C library, say) are left out, with whatever
        // only they needed.
        // Left out by the resolver (see `resolve_dependency_graph`).
        let host_provided = std::mem::take(&mut graph.host_provided);
        if !host_provided.is_empty() && !options.plan_json {
            println!("{} Provided by this system:", "::".bold().blue());
            for provided in &host_provided {
                match &provided.needed_by {
                    Some(parent) => println!(
                        "  {} (needed by {})",
                        provided.name.cyan(),
                        zoi_install::compat::parent_name(parent)
                    ),
                    None => println!("  {}", provided.name.cyan())
                }
            }
        }
        // Everything that is installed or updated.
        let with_updates = with_updates(&graph, &updates);
        let checked = with_updates.as_ref().unwrap_or(&graph);
        // The checks from here to the download each list what is installed.
        let kept_manifests = local::keep_manifests();
        // New builds that drop a library installed packages were linked
        // against would leave those unable to start: say so now.
        let installed = local::get_installed_packages()?;
        let Broken {
            libraries: breaks,
            requirements: broken
        } = Broken::by(&graph, &updates, &installed);
        if !breaks.is_empty() {
            eprintln!(
                "{} These changes break installed packages:\n{}",
                "Warning:".yellow().bold(),
                zoi_install::abi_check::describe(&breaks).trim_end()
            );
        }
        // Neither may a new build be one that an installed package does not
        // accept. `--force` and a lockfile ask for exactly these builds.
        if !broken.is_empty() {
            let reasons = zoi_install::requirements::describe(&broken);
            if !options.force && !options.frozen {
                return Err(Code::Dependencies.mark(anyhow!(
                    "{reasons}.\nNo update of these packages alone helps. Try \
                     'zoi update --all' first, remove the ones that need \
                     something else, or use --force to install this anyway."
                )));
            }
            eprintln!(
                "{} Some installed packages may stop working:\n{reasons}.",
                "Warning:".yellow().bold()
            );
        }
        // The ZoiOS-only libraries left that may be installed privately,
        // for the programs that need them.
        let private: Vec<String> = graph
            .private
            .iter()
            .filter(|name| {
                graph.nodes.values().any(|node| {
                    node.pkg.install_private
                        && zoi_install::compat::display_name(node) == **name
                })
            })
            .cloned()
            .collect();
        if !private.is_empty() && !options.plan_json {
            println!(
                "{} Installed privately (libraries only, in lib/zoi-private):",
                "::".bold().blue()
            );
            for name in &private {
                println!("  {}", name.cyan());
            }
        }

        if graph.nodes.is_empty() && non_zoi_deps.is_empty() {
            if options.plan_json {
                return emit_empty_plan(
                    scope_override.unwrap_or_default(),
                    options.frozen,
                    options.retry,
                    skipped_existing_count
                );
            }
            println!("\nAll requested packages are already installed.");

            // `--save` is still meaningful here. Installing a package into a
            // project does not have to mean it is newly installed, and the
            // common case is recording something already present elsewhere:
            //
            //     zoi install node@20        # installed in user scope
            //     zoi install --save node@20 # now pin it into zoi.lua
            //
            // Returning early without saving would make that silently a no-op.
            if options.save && !options.dry_run {
                // Everything was skipped as already-installed, so every
                // requested source counts as successfully present.
                save_requested_to_zoi_lua(&sources_to_process);
            }
            if !options.dry_run {
                verify_project(
                    is_project_install,
                    lockfile_exists,
                    options.frozen,
                    scope_override
                )?;
            }
            return Ok(Outcome::NothingToDo);
        }

        let mut direct_packages = Vec::new();
        let mut dependencies = Vec::new();

        for node in graph.nodes.values() {
            if matches!(node.reason, types::InstallReason::Direct) {
                direct_packages.push(node);
            } else {
                dependencies.push(node);
            }
        }

        direct_packages.sort_by(|a, b| a.pkg.name.cmp(&b.pkg.name));
        dependencies.sort_by(|a, b| a.pkg.name.cmp(&b.pkg.name));

        for node in graph.nodes.values() {
            cli_utils::print_repo_warning(&node.pkg.repo);
        }

        // --- Phase 3: Safety & Compliance Checks ---
        if !options.plan_json {
            println!("{} Looking for conflicts...", "::".bold().blue());
        }
        if options.dry_run {
            // A dry run must not report a plan the install would refuse.
            preflight::check_refusals(checked, &installed)?;
        } else {
            for node in graph.nodes.values() {
                if !util::display_updates(&node.pkg, options.yes)? {
                    return Err(anyhow!("Installation aborted by user."));
                }
            }
            let check = if with_updates.is_some() {
                preflight::check_graph_with_updates
            } else {
                preflight::check_graph
            };
            check(checked, &installed, options.yes)?;
        }
        drop(kept_manifests);

        if !options.plan_json {
            println!("{} Checking available disk space...", "::".bold().blue());
        }
        let install_plan = create_plan(
            &graph.nodes,
            project_config.as_ref(),
            options.build_type,
            options.build
        )?;
        let update_plan =
            plan::create_install_plan(&updates.nodes, None, false)?;
        // What is downloaded or built for the updates and the install.
        let checked_plan: HashMap<String, plan::InstallAction> = install_plan
            .iter()
            .chain(&update_plan)
            .map(|(id, action)| (id.clone(), action.clone()))
            .collect();

        // Offline, everything has to be here already (an offline package
        // set's archives, or the cache): say what is not, all at once,
        // before anything is installed.
        if zoi_core::offline::is_offline() {
            let missing = zoi_install::plan::missing_offline(
                &checked.nodes,
                &checked_plan
            );
            if !missing.is_empty() {
                return Err(Code::Offline.mark(anyhow!(
                    "Zoi is offline, and these packages are not available \
                     here (not in --archives, a --pkg-dir or the cache):\n  \
                     {}\nAdd them to the package set with 'zoi download \
                     --deps' on a machine that is online.",
                    missing.join("\n  ")
                )));
            }
        }

        // The index can offer a version whose archive CI has not uploaded
        // yet; say so now instead of failing at the download after the
        // user confirmed.
        let unpublished = zoi_install::published::unpublished_downloads(
            &checked.nodes,
            &checked_plan
        );
        if !unpublished.is_empty() {
            let unoffered = zoi_install::published::unoffered_versions(
                &checked.nodes,
                &checked_plan
            );
            if !unoffered.is_empty() {
                return Err(Code::NotFound.mark(anyhow!(
                    "No such version: {}.\nAsk for a version the registry \
                     offers, or build this one on this machine with --build.",
                    unoffered.join(", ")
                )));
            }
            return Err(zoi_install::published::not_published(
                &unpublished,
                &graph,
                "Try again later, or build it on this machine with --build."
            ));
        }

        let mut total_download_size: u64 = 0;
        let mut total_installed_size: u64 = 0;
        let mut unique_downloads = HashSet::new();

        for (id, node) in &graph.nodes {
            match install_plan.get(id) {
                Some(plan::InstallAction::DownloadAndInstall(details)) => {
                    if unique_downloads.insert(details.info.final_url.clone()) {
                        total_download_size +=
                            if plan::reuses_archive(details, options.force) {
                                details.download_size
                            } else {
                                details.to_download(options.force)
                            };
                    }
                    total_installed_size += if details.installed_size > 0 {
                        details.installed_size
                    } else {
                        node.pkg.installed_size.unwrap_or(0)
                    };
                }
                Some(plan::InstallAction::BuildAndInstall) => {
                    total_installed_size +=
                        node.pkg.installed_size.unwrap_or(0);
                }
                _ => {}
            }
        }

        // With --deps-only the direct packages are not installed.
        let done: HashMap<String, plan::InstallAction> = install_plan
            .iter()
            .filter(|(id, _)| {
                !options.deps_only
                    || graph.nodes.get(*id).is_some_and(|node| {
                        !matches!(node.reason, types::InstallReason::Direct)
                    })
            })
            .map(|(id, action)| (id.clone(), action.clone()))
            .collect();
        let space = zoi_install::space::file_system_needs(
            &[
                zoi_install::space::SpacePlan {
                    nodes: &graph.nodes,
                    actions: &done,
                    fresh: options.force
                },
                zoi_install::space::SpacePlan {
                    nodes: &updates.nodes,
                    actions: &update_plan,
                    fresh: false
                }
            ],
            &local::get_installed_packages()?
        )?;

        let download_size =
            plan::DownloadSize::of(done.values(), options.force);

        if options.plan_json {
            let mut packages = Vec::new();
            for (id, node) in &graph.nodes {
                let action_name = match install_plan.get(id) {
                    Some(plan::InstallAction::DownloadAndInstall(_)) => {
                        "download"
                    }
                    Some(plan::InstallAction::InstallFromArchive(_)) => {
                        "archive"
                    }
                    Some(plan::InstallAction::BuildAndInstall) => "build",
                    None => "unknown"
                };
                let reason = match &node.reason {
                    types::InstallReason::Direct => "direct".to_string(),
                    types::InstallReason::Dependency { parent } => {
                        format!("dependency:{parent}")
                    }
                };
                let mut package = json!({
                    "id": id,
                    "name": node.pkg.name,
                    "version": node.version,
                    "revision": node.revision,
                    "sub_package": node.sub_package,
                    "repo": node.pkg.repo,
                    "registry": node.registry_handle,
                    "reason": reason,
                    "action": action_name,
                    "source": node.source,
                });
                if let Some(older) = graph.older_build(node)
                    && let Some(package) = package.as_object_mut()
                {
                    package.insert(
                        "newest_not_published".to_string(),
                        json!(older.newest)
                    );
                }
                packages.push(package);
            }

            let (choices, extras) = offers_json(&graph, options.all_optional)?;
            let mut plan_data = json!({
                "dry_run": options.dry_run,
                "frozen": options.frozen,
                "retry_attempts": options.retry,
                "scope": format!("{:?}", scope_override.unwrap_or(types::Scope::User)),
                "totals": {
                    "direct_packages": direct_packages.len(),
                    "dependencies": dependencies.len() + non_zoi_deps.len(),
                    "download_bytes": total_download_size,
                    "installed_bytes": total_installed_size,
                    "skipped_existing": skipped_existing_count,
                },
                "disk_space": space
                    .iter()
                    .map(|need| json!({
                        "path": need.path,
                        "required_bytes": need.required,
                        "available_bytes": need.available,
                    }))
                    .collect::<Vec<_>>(),
                "packages": packages,
                "choices": choices,
                "extras": extras,
                "non_zoi_dependencies": non_zoi_deps,
            });
            if download_size.here > 0
                && let Some(totals) = plan_data
                    .get_mut("totals")
                    .and_then(serde_json::Value::as_object_mut)
            {
                totals.insert(
                    "already_downloaded_bytes".to_string(),
                    json!(download_size.here)
                );
            }
            ux::emit_plan_json_v1("install", plan_data)?;
            return Ok(Outcome::Planned);
        }

        let config = zoi_core::config::read_config()?;
        let listing = listing_of(
            &graph,
            &install_plan,
            &non_zoi_deps,
            download_size,
            total_installed_size,
            &space,
            &config
        );
        if options.dry_run {
            listing.print();
            println!(
                "\n{} Dry-run: nothing was installed.",
                "::".bold().yellow()
            );
            return Ok(Outcome::Planned);
        }

        zoi_install::space::check(&space)?;

        // --- Phase 4: Transactional Execution ---
        let install_path =
            local::get_store_base_dir(scope_override.unwrap_or_default())?;
        std::fs::create_dir_all(&install_path)?;

        listing.print();

        if options.verbose {
            println!("\n{} Package origins", "::".bold().blue());
            let mut direct_entries: Vec<_> = graph
                .nodes
                .iter()
                .filter(|(_, node)| {
                    matches!(node.reason, types::InstallReason::Direct)
                })
                .collect();
            direct_entries.sort_by(|a, b| a.1.pkg.name.cmp(&b.1.pkg.name));
            for (id, node) in direct_entries {
                let action_name = match install_plan.get(id) {
                    Some(plan::InstallAction::DownloadAndInstall(_)) => {
                        "download"
                    }
                    Some(plan::InstallAction::InstallFromArchive(_)) => {
                        "archive"
                    }
                    Some(plan::InstallAction::BuildAndInstall) => "build",
                    None => "unknown"
                };
                let origin = crate::cmd::ux::classify_source_origin(
                    &node.source,
                    action_name
                );
                let display_name = ux::format_display_name(
                    &node.registry_handle,
                    &node.pkg.repo,
                    &node.pkg.name,
                    node.sub_package.as_deref(),
                    &config
                );
                let version_display = if node.revision == "1" {
                    node.version.clone()
                } else {
                    format!("{}-{}", node.version, node.revision)
                };
                println!(
                    "  - {}@{} -> {} ({})",
                    display_name.cyan(),
                    version_display,
                    origin.as_str(),
                    action_name
                );
            }
        }

        if options.verbose {
            let preflight =
                crate::cmd::ux::PreflightSummary::new("Install preflight")
                    .row(
                        "Scope",
                        format!(
                            "{:?}",
                            scope_override.unwrap_or(types::Scope::User)
                        )
                    )
                    .row("Frozen lockfile", options.frozen.to_string())
                    .row("Deps only", options.deps_only.to_string())
                    .row("Retry attempts", options.retry.to_string())
                    .row("Direct packages", direct_packages.len().to_string())
                    .row(
                        "Dependencies",
                        (dependencies.len() + non_zoi_deps.len()).to_string()
                    )
                    .row(
                        "Download size",
                        zoi_core::utils::format_bytes(download_size.download)
                    )
                    .row(
                        "Installed size",
                        zoi_core::utils::format_bytes(total_installed_size)
                    );
            crate::cmd::ux::print_preflight(&preflight);
        }

        if options.explain {
            let mut report = ux::ExplainReport::new("Install explanation");
            let mut sorted_nodes: Vec<_> = graph.nodes.iter().collect();
            sorted_nodes.sort_by(|a, b| a.1.pkg.name.cmp(&b.1.pkg.name));
            for (id, node) in sorted_nodes {
                let action = match install_plan.get(id) {
                    Some(plan::InstallAction::DownloadAndInstall(_)) => {
                        "download"
                    }
                    Some(plan::InstallAction::InstallFromArchive(_)) => {
                        "archive"
                    }
                    Some(plan::InstallAction::BuildAndInstall) => {
                        "build from source"
                    }
                    None => "unknown"
                };
                let display_name = ux::format_display_name(
                    &node.registry_handle,
                    &node.pkg.repo,
                    &node.pkg.name,
                    node.sub_package.as_deref(),
                    &config
                );
                match &node.reason {
                    types::InstallReason::Direct => {
                        report = report.item(
                            format!("{display_name}@{}", node.version),
                            "explicitly requested",
                            vec![
                                format!("action: {action}"),
                                format!("source: {}", node.source),
                            ]
                        );
                    }
                    types::InstallReason::Dependency { parent } => {
                        report = report.item(
                            format!("{display_name}@{}", node.version),
                            format!("required by {parent}"),
                            Vec::new()
                        );
                    }
                }
            }
            if skipped_existing_count > 0 {
                report = report.item(
                    format!("{skipped_existing_count} already installed"),
                    "skipped (identical version and revision already present)",
                    Vec::new()
                );
            }
            for dep in &non_zoi_deps {
                report = report.item(
                    dep.clone(),
                    "handled by an external package manager",
                    Vec::new()
                );
            }
            if options.deps_only {
                report = report.item(
                    "--deps-only",
                    "direct packages will not be installed",
                    Vec::new()
                );
            }
            ux::print_explain(&report);
        }

        let yes = options.yes;
        if !crate::utils::confirm_command("\n:: Install these packages?", yes)?
        {
            return Ok(Outcome::Declined);
        }

        // Everything that can be known before the first change is.
        let _agreed = if first.is_empty() {
            None
        } else {
            Some(check_archives_ahead(
                &[(&updates, &update_plan), (&graph, &done)],
                options
            )?)
        };
        // Undone if the install fails.
        let first = FirstUpdates::make(&first, options)?;

        // Only now: a plugin's hook can change things, and the checks and
        // the user have agreed.
        if let Some(pm) = options.plugin_manager {
            pm.set_context(scope_override.unwrap_or_default())?;
            for node in graph.nodes.values() {
                let pkg_val = pm
                    .lua
                    .to_value(&node.pkg)
                    .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
                pm.trigger_hook("on_pre_install", Some(&pkg_val))?;
            }
        }

        // A snapshot of `/` before system packages change, when the
        // `snapshots` setting asks for one (held until the command ends).
        let _snapshot = graph
            .nodes
            .values()
            .any(|n| n.pkg.scope == types::Scope::System)
            .then(|| {
                let mut names: Vec<&str> = graph
                    .nodes
                    .values()
                    .filter(|n| {
                        matches!(n.reason, types::InstallReason::Direct)
                    })
                    .map(|n| n.pkg.name.as_str())
                    .collect();
                names.sort_unstable();
                crate::cmd::snapshot::PreSnapshot::take(
                    zoi_system::snapshot::Trigger::Install,
                    &format!("zoi install {}", names.join(" "))
                )
            })
            .transpose()?;
        // Ctrl+C from here on undoes what was installed.
        let _interrupts = crate::interrupt::start();
        let transaction = Mutex::new(transaction::begin()?);
        let transaction_id = transaction
            .lock()
            .expect("Transaction mutex poisoned")
            .id
            .clone();
        // A kernel package installed over an installed one (an upgrade or
        // a reinstall) removes the kernel this machine runs: it is kept
        // bootable first, as `zoi update` does.
        if !options.deps_only
            && graph.nodes.values().any(|node| {
                node.pkg.scope == types::Scope::System
                    && local::is_package_installed(
                        &node.pkg.name,
                        Some(&node.pkg.repo),
                        node.sub_package.as_deref(),
                        types::Scope::System
                    )
                    .ok()
                    .flatten()
                    .is_some_and(|installed| {
                        crate::cmd::post_transaction::updates_running_kernel(
                            &installed
                        )
                    })
            })
        {
            crate::cmd::post_transaction::retain_kernels_before_upgrade()?;
        }

        let verbose = options.verbose;
        // Captured on their own: the parallel closures below cannot borrow
        // `options`, which holds the (single-threaded) plugin manager.
        let project_config_ref = project_config.as_ref();
        let default_build_type = options.build_type;
        let default_build = options.build;
        // `--force` re-installs and also re-downloads archives instead of
        // trusting the cache, so a re-published upstream archive replaces
        // stale cached bytes.
        let force_redownload = options.force;
        let all_optional = options.all_optional;

        // Every package goes download -> verify -> install as soon as it
        // and its dependencies are ready (see `zoi_install::pipeline`).
        // Archives to download get their own `download_jobs` threads;
        // builds, local archives and installs run on the `jobs` threads.
        // With --deps-only the direct packages are neither downloaded nor
        // installed.
        let order = graph.install_order();
        // Those that need not wait for their dependencies, when all are
        // checked before the first is installed.
        let free: BTreeSet<String> = {
            let installed = local::get_installed_packages()?;
            let names: HashSet<String> =
                installed.iter().map(|m| m.name.to_lowercase()).collect();
            graph
                .nodes
                .iter()
                .filter(|(_, node)| {
                    zoi_install::order::only_adds_files(
                        node,
                        names
                            .contains(&node.pkg.name.to_lowercase())
                            .then_some(&installed)
                            .into_iter()
                            .flatten()
                    )
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        let mut tasks: Vec<pipeline::Task> = graph
            .nodes
            .iter()
            .filter(|(_, node)| {
                !(options.deps_only
                    && matches!(node.reason, types::InstallReason::Direct))
            })
            .map(|(id, _)| pipeline::Task {
                id: id.clone(),
                deps: order
                    .get(id)
                    .map(|deps| deps.iter().cloned().collect())
                    .unwrap_or_default(),
                lane: if matches!(
                    install_plan.get(id),
                    Some(plan::InstallAction::DownloadAndInstall(_))
                ) {
                    pipeline::Lane::Download
                } else {
                    pipeline::Lane::Jobs
                },
                size: install_plan.get(id).map_or(0, plan::InstallAction::size)
            })
            .collect();
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        // The system is not changed before every archive verified, and
        // neither are files outside the package store; other user and
        // project installs overlap downloads with installs. Dependencies
        // outside Zoi change the system too, so they wait for the checks.
        let gate = if !non_zoi_deps.is_empty()
            || zoi_install::file_conflicts::gate(graph.nodes.values())
                == pipeline::Gate::VerifyFirst
        {
            pipeline::Gate::VerifyFirst
        } else {
            pipeline::Gate::for_scope(scope_override.unwrap_or_default())
        };
        if options.deps_only {
            println!(
                "\n{} Skipping direct packages (--deps-only).",
                "::".bold().yellow()
            );
        }
        println!(
            "\n{} {} {} package{}...",
            "::".bold().blue(),
            if gate == pipeline::Gate::VerifyFirst {
                "Downloading and verifying, then installing"
            } else {
                "Downloading and installing"
            },
            tasks.len(),
            if tasks.len() == 1 { "" } else { "s" }
        );
        progress::plan(plan::progress_sizes(
            tasks.iter().filter_map(|task| {
                Some((graph.nodes.get(&task.id)?, install_plan.get(&task.id)?))
            }),
            options.force
        ));
        let live = Live::packages(tasks.len(), verbose);
        // Whether anything but downloads happened: the updates above, or a
        // build, which installs what it needs.
        let changed = AtomicBool::new(
            !first.transactions.is_empty()
                || tasks.iter().any(|task| {
                    matches!(
                        install_plan.get(&task.id),
                        Some(plan::InstallAction::BuildAndInstall)
                    )
                })
        );

        let prepare = |pkg_id: &str| -> Result<installer::PreparedNode> {
            let node = graph.nodes.get(pkg_id).ok_or_else(|| {
                anyhow!("Package node '{pkg_id}' missing from graph")
            })?;
            let action = install_plan.get(pkg_id).ok_or_else(|| {
                anyhow!("Install action missing for package '{pkg_id}'")
            })?;
            let (build_type, _) = node_build_settings(
                project_config_ref,
                node,
                default_build_type,
                default_build
            )?;
            installer::prepare_node(
                node,
                action,
                Some(&live),
                build_type,
                verbose,
                force_redownload
            )
        };
        // Before anything is installed: the libraries this system would load
        // must define every symbol version the downloaded packages need, and
        // no file of somebody else may be in the way.
        let verify_all =
            |prepared: &[(&str, &installer::PreparedNode)]|
             -> Result<pipeline::Order> {
                progress::phase(Phase::Verify);
                live.enter(Stage::Check);
                let mut layouts = zoi_install::file_conflicts::check_prepared(
                    prepared.iter().filter_map(|(id, prepared)| {
                        Some((graph.nodes.get(*id)?, *prepared))
                    }),
                    yes
                )?;
                // Nothing is in the way: now what other package managers
                // provide, before the first package that needs it (and with
                // --deps-only, where no package may follow). Before the
                // library check, as it can bring libraries.
                if !non_zoi_deps.is_empty() {
                    changed.store(true, Ordering::Relaxed);
                }
                install_external_dependencies(
                    &non_zoi_deps,
                    scope_override.unwrap_or_default(),
                    yes,
                    all_optional
                )?;
                let prepared: HashMap<String, installer::PreparedNode> =
                    prepared
                        .iter()
                        .map(|(id, p)| ((*id).to_string(), (*p).clone()))
                        .collect();
                zoi_install::compat::check_prepared(
                    &graph.nodes,
                    &prepared,
                    &host_provided
                )?;
                let layouts: HashMap<_, _> = graph
                    .nodes
                    .iter()
                    .filter_map(|(id, node)| {
                        Some((
                            id.clone(),
                            layouts.remove(&node.progress_name())?
                        ))
                    })
                    .collect();
                Ok(zoi_install::order::relaxed(&order, &free, &layouts))
            };
        let install = |pkg_id: &str,
                       prepared: installer::PreparedNode|
         -> Result<()> {
            let node = graph.nodes.get(pkg_id).ok_or_else(|| {
                anyhow!("Package node '{pkg_id}' missing from graph")
            })?;
            // Overlapping, each package is checked on its own before it
            // is installed (with VerifyFirst all of them were, above).
            if gate == pipeline::Gate::Overlap {
                zoi_install::compat::check_prepared(
                    &graph.nodes,
                    &HashMap::from([(pkg_id.to_string(), prepared.clone())]),
                    &host_provided
                )?;
            }
            changed.store(true, Ordering::Relaxed);
            // Written before the package is touched, so an interrupted
            // install is found and cleaned up.
            transaction::record_pending_of(
                &transaction,
                node.pending("install")?
            )?;
            let manifest = install_with_upgrade_hooks(
                node,
                &prepared,
                Some(&live),
                yes,
                verbose,
                |operation| {
                    transaction::record_operation(
                        &mut *transaction.lock().map_err(|e| {
                            anyhow!("Transaction mutex poisoned: {e}")
                        })?,
                        operation
                    )
                    .map_err(|e| anyhow!("Transaction recording failed: {e}"))
                }
            )?;
            let direct = matches!(node.reason, types::InstallReason::Direct);
            if direct {
                installed_manifests
                    .lock()
                    .map_err(|e| anyhow!("Installed manifests poisoned: {e}"))?
                    .push(manifest);
                successfully_installed_sources
                    .lock()
                    .map_err(|e| anyhow!("Installed sources poisoned: {e}"))?
                    .push(InstalledIdentity::of(node));
            }
            Ok(())
        };

        // A failure other than a package's (the final verification, an
        // ordering that cannot work): rolled back like a failed package.
        let mut stage_error: Option<anyhow::Error> = None;
        // Written once, before the transaction is committed or rolled back.
        let records = crate::pkg::recorder::Batch::open();
        let journals = zoi_install::journal::keep_files();
        let scans = zoi_install::archive_trust::keep_scans();
        let installed = pipeline::run(
            &tasks,
            gate,
            pipeline::Workers::from_config(),
            prepare,
            verify_all,
            install
        );
        // A package that went first did not find what it depends on.
        let installed = installed.and_then(|count| {
            tasks
                .iter()
                .filter(|task| {
                    gate == pipeline::Gate::VerifyFirst
                        && free.contains(&task.id)
                })
                .filter_map(|task| graph.nodes.get(&task.id))
                .try_for_each(installer::link_dependents)
                .map(|()| count)
                .map_err(|error| vec![pipeline::Failure { id: None, error }])
        });
        drop((records, journals, scans));
        if installed.is_ok() {
            live.summarize("Installed", tasks.len());
        } else {
            drop(live);
        }
        // Why the package failed, if it is the only one: the reason (and its
        // exit code) then is that of the whole install.
        let mut only_error: Option<anyhow::Error> = None;
        if let Err(failures) = installed {
            let alone = failures.len() == 1;
            for failure in failures {
                let Some(node) =
                    failure.id.as_ref().and_then(|id| graph.nodes.get(id))
                else {
                    stage_error.get_or_insert(failure.error);
                    continue;
                };
                let label = node.sub_package.as_ref().map_or_else(
                    || node.pkg.name.clone(),
                    |sub| format!("{}:{sub}", node.pkg.name)
                );
                if alone {
                    only_error = Some(failure.error);
                } else {
                    eprintln!("Error installing {label}: {:#}", failure.error);
                }
                failed_packages
                    .lock()
                    .expect("Failed packages mutex poisoned")
                    .push(label);
            }
        }

        let failed = failed_packages
            .lock()
            .expect("Failed packages mutex poisoned")
            .clone();
        if !failed.is_empty() || stage_error.is_some() {
            println!("\n{} Rolling back changes...", "::".bold().yellow());
            crate::cmd::post_transaction::rollback(&transaction_id)?;
            if failed.is_empty()
                && let Some(e) = stage_error
            {
                return Err(e.context("Installation failed"));
            }
            let mut message =
                format!("Installation failed for: {}", failed.join(", "));
            if !changed.into_inner() {
                message.push_str(". Nothing was changed");
            }
            return Err(match only_error {
                Some(e) => e.context(message),
                None => anyhow!(message)
            });
        }

        // A build from another registry has given its files to the new one.
        if let Err(e) =
            crate::cmd::update::remove_from_other_registries(&transaction, yes)
        {
            println!("\n{} Rolling back changes...", "::".bold().yellow());
            crate::cmd::post_transaction::rollback(&transaction_id)?;
            return Err(e.context("Installation failed"));
        }

        first.keep();

        // Global hooks (font cache, ldconfig, ...), alternatives and, for a
        // kernel installed system-wide, its initramfs and boot entry. The
        // packages stay installed if these fail, but the command fails.
        let mut problems = crate::cmd::post_transaction::run(
            &transaction_id,
            scope_override.unwrap_or_default()
        );

        if let Err(e) = crate::cmd::post_transaction::commit(&transaction_id) {
            eprintln!("{} Failed to commit transaction: {e}", "Error:".red());
            problems.push(format!("the transaction was not committed: {e}"));
        }

        let installed_manifests_vec = installed_manifests
            .lock()
            .expect("Installed manifests mutex poisoned")
            .clone();

        // Each installed package's dependencies the host provided go into
        // its zoi.lock entry, so `zoi doctor` can tell when the host stops
        // providing them.
        if !host_provided.is_empty() {
            let _records = crate::pkg::recorder::Batch::open();
            for manifest in &installed_manifests_vec {
                let base = format!("@{}/{}", manifest.repo, manifest.name);
                let key = manifest.sub_package.as_ref().map_or_else(
                    || base.clone(),
                    |sub| format!("{base}:{sub}")
                );
                let deps: Vec<types::HostProvidedDep> = host_provided
                    .iter()
                    .filter(|provided| {
                        provided.needed_by.as_deref().is_some_and(|parent| {
                            let parent =
                                zoi_install::compat::parent_name(parent);
                            parent == key || parent == base
                        })
                    })
                    .map(|provided| types::HostProvidedDep {
                        name: provided.name.clone(),
                        compat: provided.compat.clone()
                    })
                    .collect();
                if !deps.is_empty()
                    && let Err(e) = crate::pkg::recorder::record_host_provided(
                        manifest.scope,
                        &key,
                        deps
                    )
                {
                    eprintln!(
                        "{} Could not record what this system provides for \
                         {key}: {e}",
                        "Warning:".yellow()
                    );
                }
            }
        }
        for manifest in &installed_manifests_vec {
            if let Some(pm) = options.plugin_manager {
                let pkg_val = pm
                    .lua
                    .to_value(manifest)
                    .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
                pm.trigger_hook_nonfatal("on_post_install", Some(&pkg_val));
            }
        }

        if options.save {
            let installed = successfully_installed_sources
                .lock()
                .expect("Successfully installed sources mutex poisoned")
                .clone();
            save_sources_to_zoi_lua(&sources_to_process, &installed);
        }

        if !problems.is_empty() {
            return Err(crate::cmd::post_transaction::failure(
                "The packages were installed",
                &problems
            ));
        }
        verify_project(
            is_project_install,
            lockfile_exists,
            options.frozen,
            scope_override
        )?;
        println!("\n{} Installation complete!", "Success:".green().bold());
        if installed_manifests_vec.iter().any(|m| {
            m.scope == types::Scope::User
                && m.bins.as_ref().is_some_and(|bins| !bins.is_empty())
        }) {
            crate::utils::warn_bin_dir_not_in_path();
        }
        Ok(Outcome::Installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(deps: Vec<String>) -> resolver::InstallNode {
        resolver::InstallNode {
            recommended: Vec::new(),
            pkg: types::Package::default(),
            version: "1.0.0".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: String::new(),
            reason: types::InstallReason::Direct,
            source: "test".to_string(),
            registry_handle: "local".to_string(),
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: deps,
            git_sha: None
        }
    }

    fn test_graph(
        nodes: Vec<(&str, Vec<String>)>
    ) -> resolver::DependencyGraph {
        let mut graph = resolver::DependencyGraph::new();
        for (id, deps) in nodes {
            graph.nodes.insert(id.to_string(), test_node(deps));
        }
        graph
    }

    /// `zoi:installer` at `version` (revision 1), from Zoidberg.
    fn installer_node(version: &str) -> resolver::InstallNode {
        let mut node = test_node(Vec::new());
        node.pkg.name = "zoi".to_string();
        node.pkg.repo = "core".to_string();
        node.pkg.sub_packages = Some(vec![
            "main".to_string(),
            "zoid".to_string(),
            "installer".to_string(),
        ]);
        node.version = version.to_string();
        node.sub_package = Some("installer".to_string());
        node.registry_handle = "zoidberg".to_string();
        node
    }

    /// An installed `@core/zoi:sub` (or `@core/zoi`) at `version`.
    fn installed_zoi(
        sub: Option<&str>,
        version: &str
    ) -> types::InstallManifest {
        serde_json::from_value(json!({
            "name": "zoi",
            "version": version,
            "sub_package": sub,
            "repo": "core",
            "registry_handle": "zoidberg",
            "scope": "user",
            "reason": "Direct",
            "package_type": "package",
            "description": "",
            "platform": "linux-amd64",
            "installed_files": []
        }))
        .expect("test manifest should deserialize")
    }

    /// `zoi.lock` with `@core/zoi:installer` at `version`, revision 1.
    fn lock_with_installer(version: &str) -> types::ZoiLockV2 {
        let mut lock = types::ZoiLockV2::default();
        lock.installed_packages.insert(
            "@core/zoi:installer".to_string(),
            types::LockPackageDetailV2 {
                name: "zoi".to_string(),
                sub_package: Some("installer".to_string()),
                repo: "core".to_string(),
                version: version.to_string(),
                revision: "1".to_string(),
                ..Default::default()
            }
        );
        lock
    }

    /// What `zoi.lua` (with the package at `spec`) and `lock` ask for when
    /// `@core/zoi:installer` 1.5.0 is installed and 2.0.0 is the newest.
    fn asked(
        spec: &str,
        lock: &types::ZoiLockV2
    ) -> Option<(&'static str, String)> {
        let mut node = installer_node("2.0.0");
        node.pkg.versions =
            Some(HashMap::from([("2".to_string(), "2.0.0".to_string())]));
        unsatisfied_request(
            &[installed_zoi(Some("installer"), "1.5.0")],
            &node,
            &[
                "@core/other@9".to_string(),
                format!("@core/zoi:installer{spec}")
            ],
            lock
        )
    }

    #[test]
    fn an_installed_version_zoi_lua_allows_is_no_mismatch() {
        let empty = types::ZoiLockV2::default();
        for spec in ["", "@1.5.0", "@1.5.0-1", "@>=1.0", "@stable", "@2"] {
            assert_eq!(asked(spec, &empty), None, "{spec}");
        }
    }

    #[test]
    fn an_installed_version_zoi_lua_excludes_is_a_mismatch() {
        let empty = types::ZoiLockV2::default();
        for spec in ["2.0.0", "1.4.0", ">=2.0"] {
            assert_eq!(
                asked(&format!("@{spec}"), &empty),
                Some(("zoi.lua", spec.to_string()))
            );
        }
    }

    #[test]
    fn an_installed_version_other_than_the_locked_one_is_a_mismatch() {
        assert_eq!(asked("", &lock_with_installer("1.5.0")), None);
        let lock = lock_with_installer("1.4.0");
        assert_eq!(asked("", &lock), Some(("zoi.lock", "1.4.0-1".to_string())));
        // One warning per package: zoi.lua comes first.
        assert_eq!(
            asked("@2.0.0", &lock),
            Some(("zoi.lua", "2.0.0".to_string()))
        );
    }

    #[test]
    fn the_update_command_names_the_project_scope() {
        let node = installer_node("2.0.0");
        assert_eq!(
            update_command(&node, types::Scope::Project),
            "zoi update --scope project zoi"
        );
        assert_eq!(update_command(&node, types::Scope::User), "zoi update zoi");
    }

    /// The sub-packages (as `sub@version`) that installing `node` leaves at
    /// another build, and whether each is behind.
    fn mismatches(
        node: &resolver::InstallNode,
        installed: &[types::InstallManifest]
    ) -> Vec<(String, bool)> {
        sibling_mismatches(node, installed)
            .into_iter()
            .map(|m| {
                (
                    format!(
                        "{}@{}",
                        m.installed.sub_package.unwrap_or_default(),
                        m.installed.version
                    ),
                    m.behind
                )
            })
            .collect()
    }

    /// Installing `zoi:installer` 1.41 next to `zoi:main` 1.40 finds main
    /// behind; siblings already at 1.41 are fine.
    #[test]
    fn an_older_sibling_is_behind() {
        let installed = [
            installed_zoi(Some("main"), "1.40.0"),
            installed_zoi(Some("zoid"), "1.41.0")
        ];
        assert_eq!(
            mismatches(&installer_node("1.41.0"), &installed),
            vec![("main@1.40.0".to_string(), true)]
        );
    }

    /// A sibling at a newer build than the one being installed is reported,
    /// but not as behind: updating it would not match them.
    #[test]
    fn a_newer_sibling_is_not_behind() {
        let installed = [installed_zoi(Some("main"), "1.42.0")];
        assert_eq!(
            mismatches(&installer_node("1.41.0"), &installed),
            vec![("main@1.42.0".to_string(), false)]
        );
    }

    /// A new revision of the same version is another build.
    #[test]
    fn another_revision_is_another_build() {
        let mut old = installed_zoi(Some("main"), "1.41.0");
        old.revision = "1".to_string();
        let mut node = installer_node("1.41.0");
        node.revision = "2".to_string();
        assert_eq!(
            mismatches(&node, &[old]),
            vec![("main@1.41.0".to_string(), true)]
        );
    }

    /// Only other sub-packages of the same package, from the same registry
    /// and still provided by the new build, are siblings.
    #[test]
    fn only_real_siblings_are_considered() {
        let mut other_registry = installed_zoi(Some("main"), "1.40.0");
        other_registry.registry_handle = "mirror".to_string();
        let mut other_package = installed_zoi(Some("main"), "1.40.0");
        other_package.name = "zoi-extra".to_string();
        let installed = [
            other_registry,
            other_package,
            // The same sub-package: an upgrade of it, not a sibling.
            installed_zoi(Some("installer"), "1.40.0"),
            // No longer built by the new version.
            installed_zoi(Some("legacy"), "1.40.0"),
            // A package that is not split has no siblings.
            installed_zoi(None, "1.40.0")
        ];
        assert_eq!(
            mismatches(&installer_node("1.41.0"), &installed),
            Vec::<(String, bool)>::new()
        );
    }

    /// A package that is not split has no siblings to bring along.
    #[test]
    fn a_whole_package_has_no_siblings() {
        let mut node = installer_node("1.41.0");
        node.sub_package = None;
        let installed = [installed_zoi(Some("main"), "1.40.0")];
        assert_eq!(mismatches(&node, &installed), Vec::<(String, bool)>::new());
    }

    /// `--save` matches what the user typed to what was installed by
    /// package identity, not by the recipe path the installer resolved.
    #[test]
    fn save_matches_requests_by_package_identity() {
        let installed = InstalledIdentity {
            repo: "main".to_string(),
            name: "tree".to_string(),
            sub_package: None,
            source: "/db/zoidberg/main/tree/tree.pkg.lua".to_string()
        };
        assert!(installed.matches("tree"));
        assert!(installed.matches("@main/tree"));
        assert!(installed.matches("#zoidberg@main/tree@2.1.0"));
        assert!(installed.matches("/db/zoidberg/main/tree/tree.pkg.lua"));
        assert!(!installed.matches("@core/tree"));
        assert!(!installed.matches("jq"));
        assert!(!installed.matches("tree:docs"));
    }

    #[test]
    fn deps_only_keeps_external_deps_of_skipped_nodes() {
        let graph = test_graph(vec![]);
        let kept = filter_relevant_non_zoi_deps(
            vec!["native:git".to_string()],
            &["@zillowe/gct".to_string()],
            &graph,
            &["native:git".to_string()],
            true
        );
        assert_eq!(kept, vec!["native:git".to_string()]);
    }

    #[test]
    fn default_mode_drops_external_deps_of_skipped_nodes() {
        let graph = test_graph(vec![]);
        let kept = filter_relevant_non_zoi_deps(
            vec!["native:git".to_string()],
            &["@zillowe/gct".to_string()],
            &graph,
            &["native:git".to_string()],
            false
        );
        assert_eq!(kept, &[] as &[String]);
    }

    #[test]
    fn surviving_nodes_keep_their_external_deps_in_both_modes() {
        for deps_only in [false, true] {
            let graph = test_graph(vec![(
                "direct",
                vec!["pacman:go".to_string(), "zoi:helper".to_string()]
            )]);
            let kept = filter_relevant_non_zoi_deps(
                vec!["pacman:go".to_string(), "native:git".to_string()],
                &["pkg".to_string()],
                &graph,
                &["native:git".to_string()],
                deps_only
            );
            // `pacman:go` comes from a surviving node in both modes;
            // `native:git` only belongs to a skipped node.
            if deps_only {
                assert_eq!(
                    kept,
                    vec!["pacman:go".to_string(), "native:git".to_string()]
                );
            } else {
                assert_eq!(kept, vec!["pacman:go".to_string()]);
            }
        }
    }

    #[test]
    fn zoi_managed_strings_are_never_external_deps() {
        let graph = test_graph(vec![]);
        let kept = filter_relevant_non_zoi_deps(
            vec!["zoi:helper".to_string()],
            &["pkg".to_string()],
            &graph,
            &["zoi:helper".to_string()],
            true
        );
        assert_eq!(kept, &[] as &[String]);
    }

    #[test]
    fn direct_external_sources_are_always_kept() {
        let graph = test_graph(vec![]);
        for deps_only in [false, true] {
            let kept = filter_relevant_non_zoi_deps(
                vec!["pacman:go".to_string()],
                &["pacman:go".to_string()],
                &graph,
                &[],
                deps_only
            );
            assert_eq!(kept, vec!["pacman:go".to_string()]);
        }
    }

    /// The installed package `foo` at `version`.
    fn installed_foo(version: &str) -> types::InstallManifest {
        types::InstallManifest {
            name: "foo".to_string(),
            version: version.to_string(),
            epoch: 0,
            revision: "1".to_string(),
            sub_package: None,
            repo: "core".to_string(),
            repo_type: "official".to_string(),
            registry_handle: "zoidberg".to_string(),
            package_type: types::PackageType::Package,
            description: String::new(),
            reason: types::InstallReason::Direct,
            scope: types::Scope::User,
            bins: None,
            alternatives: None,
            conflicts: None,
            replaces: None,
            provides: None,
            detected_deps: None,
            backup: None,
            recommended: Vec::new(),
            protected: false,
            installed_dependencies: Vec::new(),
            dependencies_v2: None,
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            install_method: None,
            platform: String::new(),
            service: None,
            installed_files: Vec::new().into(),
            file_digests: None,
            signature_verified: false,
            archive: None,
            attributes: None,
            installed_size: None,
            sandbox: None,
            completions: None
        }
    }

    /// Root's helper writes what the node says, so it has to say it.
    #[test]
    fn a_reinstalled_package_the_user_asked_for_stays_direct() {
        let dependency = types::InstallReason::Dependency {
            parent: "#zoidberg@core/app@1.0".to_string()
        };
        let mut node = test_node(Vec::new());
        node.reason = dependency.clone();
        let mut old = installed_foo("1.0");
        assert_eq!(
            keeping_direct(&node, Some(&old)).reason,
            types::InstallReason::Direct
        );
        assert_eq!(keeping_direct(&node, None).reason, dependency);
        old.reason = dependency.clone();
        assert_eq!(keeping_direct(&node, Some(&old)).reason, dependency);
    }

    /// Rolling back a package that was installed before has to bring it
    /// back, also when the same version was installed again, not remove it.
    #[test]
    fn installing_over_a_package_is_recorded_as_an_upgrade() {
        for old in ["1.0", "2.0"] {
            let operation = finished_operation(
                Some(installed_foo(old)),
                installed_foo("2.0")
            );
            assert!(
                matches!(
                    &operation,
                    types::TransactionOperation::Upgrade {
                        old_manifest,
                        new_manifest
                    } if old_manifest.version == old
                        && new_manifest.version == "2.0"
                ),
                "{old}"
            );
        }
        assert!(matches!(
            finished_operation(None, installed_foo("2.0")),
            types::TransactionOperation::Install { .. }
        ));
    }

    /// A plan with nothing to do has the fields of every other plan.
    #[test]
    fn an_empty_plan_has_every_field() {
        let plan = empty_plan(types::Scope::User, false, 3, 2);
        let packages =
            plan.get("packages").and_then(serde_json::Value::as_array);
        assert_eq!(packages.map(Vec::len), Some(0));
        assert_eq!(plan.pointer("/totals/skipped_existing"), Some(&json!(2)));
        assert_eq!(plan.get("scope"), Some(&json!("User")));
    }
}
