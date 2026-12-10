//! High-level installation orchestration.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Result, anyhow};
use colored::Colorize;
use indicatif::MultiProgress;
use mlua::LuaSerdeExt;
use rayon::prelude::*;
use serde_json::json;
use zoi_core::types;
use zoi_install::{installer, lockfile, plan, preflight, resolver, util};
use zoi_plugins::PluginManager;
use zoi_project as project;
use zoi_resolver::local;
use zoi_transaction as transaction;

use crate::cmd::ux;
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

/// Installs a prepared node, running its upgrade hooks (`pre_upgrade`,
/// `post_upgrade`) around the install when it replaces an installed build
/// (`--force`, or another version), as the docs promise; install hooks
/// only run on a first install (see `installer::runs_install_hooks`).
///
/// # Errors
///
/// Returns an error if a hook or the install fails.
fn install_with_upgrade_hooks(
    node: &resolver::InstallNode,
    prepared: &installer::PreparedNode,
    m: Option<&MultiProgress>,
    yes: bool,
    verbose: bool
) -> Result<types::InstallManifest> {
    let pkg = &node.pkg;
    let upgrade_hooks = pkg.hooks.as_ref().filter(|_| {
        !pkg.install_private
            && local::is_package_installed(
                &pkg.name,
                Some(&pkg.repo),
                node.sub_package.as_deref(),
                pkg.scope
            )
            .ok()
            .flatten()
            .is_some()
    });
    if let Some(hooks) = upgrade_hooks {
        run_upgrade_hooks(hooks, zoi_hooks::HookType::PreUpgrade, pkg.scope)?;
    }
    let manifest = installer::install_prepared_node(
        node, prepared, m, yes, true, true, verbose
    )?;
    if let Some(hooks) = upgrade_hooks {
        run_upgrade_hooks(hooks, zoi_hooks::HookType::PostUpgrade, pkg.scope)?;
    }
    Ok(manifest)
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
    pub fn run(&self, sources: &[String], repo: Option<String>) -> Result<()> {
        let options = &self.options;
        if options.plan_json && !options.dry_run {
            return Err(anyhow!("--plan-json requires --dry-run"));
        }
        util::set_download_retry_attempts(options.retry);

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
                return Ok(());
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
        let mut _repo_workspace = None;
        let mut project_config = options.project_config.clone();

        if options.frozen {
            let lockfile = project::lockfile::read_zoi_lock()?;
            project::lockfile::ensure_manifest_matches(
                &lockfile,
                std::path::Path::new("zoi.lua")
            )?;
            project::imports::materialize_locked(
                &lockfile,
                std::path::Path::new(".")
            )?;
            let locked_packages = project::lockfile::locked_packages(&lockfile);
            sources_to_process = locked_packages
                .iter()
                .map(|entry| entry.source.clone())
                .collect();
            if sources_to_process.is_empty() {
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
            if !options.dry_run {
                config.apply_registries(std::path::Path::new("."))?;
                project::lockfile::record_project_config(
                    &config,
                    std::path::Path::new(config_file)
                )?;
            }
            let resolved_imports = project::imports::resolve(
                &mut config,
                std::path::Path::new(".")
            )?;
            if !options.dry_run {
                project::lockfile::record_imports(&resolved_imports)?;
            }
            sources_to_process.clone_from(&config.pkgs);
            if scope_override.is_none() {
                scope_override = Some(config.package_scope());
            }
            project_config = Some(config);
            is_project_install = true;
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
            for source in &sources_to_process {
                crate::pkg::repo_install::print_prepared_source(source);
            }
            _repo_workspace = Some(workspace);
        }

        if sources_to_process.is_empty() {
            if is_project_install && !options.plan_json {
                println!(
                    "{} zoi.lua declares no packages. Nothing to install.",
                    "::".bold().blue()
                );
            }
            return Ok(());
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

        let config = zoi_core::config::read_config().unwrap_or_default();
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
                resolver::resolve_dependency_graph(
                    &final_sources,
                    scope_override,
                    options.force,
                    options.yes,
                    options.all_optional,
                    options.build_type,
                    options.plan_json,
                    project_config.clone()
                )?
            };

        let config = zoi_core::config::read_config().unwrap_or_default();
        let mut skipped_existing_count = 0usize;
        if !options.force {
            let mut to_remove = Vec::new();
            for (pkg_id, node) in &graph.nodes {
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
                    let mut found = false;
                    for scope in allowed {
                        if !local::find_installed_manifests_matching(
                            &request_base,
                            *scope
                        )?
                        .is_empty()
                        {
                            found = true;
                            break;
                        }
                    }
                    if found {
                        to_remove.push(pkg_id.clone());
                        continue;
                    }
                }

                let installed = local::find_installed_manifests_matching(
                    &request_base,
                    target_scope
                )?;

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
                if is_direct && is_local && !already_at_target {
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
                // Only the packages the user asked for are reported: an
                // installed dependency being reused is the expected case.
                if !options.plan_json && is_direct {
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
                        println!(
                            "   {} To update it, run: {}",
                            "Hint:".bold().blue(),
                            format!("zoi update {}", node.pkg.name).italic()
                        );
                    }
                }
                to_remove.push(pkg_id.clone());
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
            println!("\nAll requested packages are already installed.");

            // `--save` is still meaningful here. Installing a package into a
            // project does not have to mean it is newly installed, and the
            // common case is recording something already present elsewhere:
            //
            //     zoi install node@20        # installed in user scope
            //     zoi install --save node@20 # now pin it into zoi.lua
            //
            // Returning early without saving would make that silently a no-op.
            if options.save {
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
            return Ok(());
        }

        if !options.dry_run {
            if let Some(pm) = options.plugin_manager {
                pm.set_context(scope_override.unwrap_or_default())?;
            }
            for node in graph.nodes.values() {
                if let Some(pm) = options.plugin_manager {
                    let pkg_val = pm
                        .lua
                        .to_value(&node.pkg)
                        .map_err(|e: mlua::Error| anyhow!(e.to_string()))?;
                    pm.trigger_hook("on_pre_install", Some(&pkg_val))?;
                }
            }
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
        let packages_to_install: Vec<(&types::Package, Option<&str>)> = graph
            .nodes
            .values()
            .map(|n| (&n.pkg, n.sub_package.as_deref()))
            .collect();

        if options.dry_run {
            // A dry run must not report a plan the install would refuse.
            preflight::check_refusals(&graph)?;
        } else {
            for (pkg, _) in &packages_to_install {
                if !util::display_updates(pkg, options.yes)? {
                    return Err(anyhow!("Installation aborted by user."));
                }
            }
            let m_for_conflict_check = MultiProgress::new();
            if options.plan_json {
                m_for_conflict_check
                    .set_draw_target(indicatif::ProgressDrawTarget::hidden());
            }
            preflight::check_graph(&graph, options.yes, &m_for_conflict_check)?;
            let _ = m_for_conflict_check.clear();
        }

        if !options.plan_json {
            println!("{} Checking available disk space...", "::".bold().blue());
        }
        let install_plan = create_plan(
            &graph.nodes,
            project_config.as_ref(),
            options.build_type,
            options.build
        )?;

        // The index can offer a version whose archive CI has not uploaded
        // yet; say so now instead of failing at the download after the
        // user confirmed.
        let unpublished = zoi_install::published::unpublished_downloads(
            &graph.nodes,
            &install_plan
        );
        if !unpublished.is_empty() {
            let unoffered = zoi_install::published::unoffered_versions(
                &graph.nodes,
                &install_plan
            );
            if !unoffered.is_empty() {
                return Err(anyhow!(
                    "No such version: {}.\nAsk for a version the registry \
                     offers, or build this one on this machine with --build.",
                    unoffered.join(", ")
                ));
            }
            return Err(anyhow!(
                "Not published yet: {}.\nThe registry has the new recipe, but \
                 its build has not been uploaded (it is usually still being \
                 built). Try again later, or build it on this machine with \
                 --build.",
                unpublished.join(", ")
            ));
        }

        let mut total_download_size: u64 = 0;
        let mut total_installed_size: u64 = 0;
        let mut unique_downloads = HashSet::new();

        for (id, node) in &graph.nodes {
            match install_plan.get(id) {
                Some(plan::InstallAction::DownloadAndInstall(details)) => {
                    if unique_downloads.insert(details.info.final_url.clone()) {
                        total_download_size += details.download_size;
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
                packages.push(json!({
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
                }));
            }

            let plan_data = json!({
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
                "packages": packages,
                "non_zoi_dependencies": non_zoi_deps,
            });
            println!("{}", serde_json::to_string_pretty(&plan_data)?);
            return Ok(());
        }

        if options.dry_run {
            // The plan itself is listed below the dry-run return otherwise.
            let names = |nodes: &[&resolver::InstallNode]| {
                nodes
                    .iter()
                    .map(|n| format!("{}@{}", n.pkg.name, n.version))
                    .collect::<Vec<_>>()
                    .join("  ")
            };
            println!(
                "\n{} Packages ({}): {}",
                "::".bold().blue(),
                direct_packages.len(),
                names(&direct_packages)
            );
            if !dependencies.is_empty() {
                println!(
                    "{} Dependencies ({}): {}",
                    "::".bold().blue(),
                    dependencies.len(),
                    names(&dependencies)
                );
            }
            println!(
                "\n{} Dry-run: nothing was installed.",
                "::".bold().yellow()
            );
            return Ok(());
        }

        // --- Phase 4: Transactional Execution ---
        let install_path =
            local::get_store_base_dir(scope_override.unwrap_or_default())?;
        std::fs::create_dir_all(&install_path)?;

        let available_space =
            fs2::available_space(&install_path).unwrap_or(u64::MAX);

        if total_installed_size > available_space {
            return Err(anyhow!(
                "Not enough disk space. Required: {}, Available: {}",
                zoi_core::utils::format_bytes(total_installed_size),
                zoi_core::utils::format_bytes(available_space)
            ));
        }

        let config = zoi_core::config::read_config().unwrap_or_default();

        println!(
            "\n{} Packages ({})",
            "::".bold().blue(),
            direct_packages.len()
        );
        let direct_list: Vec<_> = direct_packages
            .iter()
            .map(|n| {
                let display_name = ux::format_display_name(
                    &n.registry_handle,
                    &n.pkg.repo,
                    &n.pkg.name,
                    n.sub_package.as_deref(),
                    &config
                );
                let version_display = if n.revision == "1" {
                    n.version.clone()
                } else {
                    format!("{}-{}", n.version, n.revision)
                };
                format!("{display_name}@{version_display}")
                    .cyan()
                    .to_string()
            })
            .collect();
        println!(" {}", direct_list.join("  "));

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

        if !dependencies.is_empty() || !non_zoi_deps.is_empty() {
            println!(
                "\n{} Dependencies ({})",
                "::".bold().blue(),
                dependencies.len() + non_zoi_deps.len()
            );
            let mut dep_list = Vec::new();
            for n in &dependencies {
                let display_name = ux::format_display_name(
                    &n.registry_handle,
                    &n.pkg.repo,
                    &n.pkg.name,
                    n.sub_package.as_deref(),
                    &config
                );
                let version_display = if n.revision == "1" {
                    n.version.clone()
                } else {
                    format!("{}-{}", n.version, n.revision)
                };
                dep_list.push(
                    format!("zoi:{display_name}@{version_display}")
                        .dimmed()
                        .to_string()
                );
            }
            for d in &non_zoi_deps {
                dep_list.push(d.dimmed().to_string());
            }
            println!(" {}", dep_list.join("  "));
        }

        if total_download_size > 0 {
            println!(
                "\nTotal Download Size:  {}",
                zoi_core::utils::format_bytes(total_download_size)
            );
        }
        if total_installed_size > 0 {
            println!(
                "Total Installed Size: {}",
                zoi_core::utils::format_bytes(total_installed_size)
            );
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
                        zoi_core::utils::format_bytes(total_download_size)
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
        if !zoi_core::utils::ask_for_confirmation(
            "\nProceed with installation?",
            yes
        ) {
            return Ok(());
        }

        // Pre-install external (non-zoi) dependencies through their own
        // package managers, mirroring `update.rs`. Without this they would be
        // listed in the plan but never installed, which is exactly what made
        // `--deps-only` a silent no-op.
        if !non_zoi_deps.is_empty() {
            println!(
                "\n{} Installing external dependencies...",
                "::".bold().blue()
            );
            let m_ext = MultiProgress::new();
            let processed_deps = Mutex::new(HashSet::new());
            let mut installed_deps_ext = Vec::new();
            for dep_str in &non_zoi_deps {
                let dep =
                    crate::pkg::dependencies::parse_dependency_string(dep_str)?;
                crate::pkg::install::dep_install::install_dependency(
                    &dep,
                    "install",
                    scope_override.unwrap_or_default(),
                    yes,
                    options.all_optional,
                    &processed_deps,
                    &mut installed_deps_ext,
                    Some(&m_ext)
                )?;
            }
        }

        let stages = graph.toposort()?;
        let transaction = Mutex::new(transaction::begin()?);
        let transaction_id = transaction
            .lock()
            .expect("Transaction mutex poisoned")
            .id
            .clone();
        let dependency_installed_count = AtomicUsize::new(0);

        println!("\n{} Preparing packages...", "::".bold().blue());
        let m_prep = MultiProgress::new();
        let prepared_nodes = Mutex::new(HashMap::new());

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

        // Archives to download get their own pool of `download_jobs`
        // threads (6 by default): downloads wait on the network, so more of
        // them run at once than the `jobs` that build and install. Builds
        // and local archives stay on the `jobs` pool, alongside.
        let (downloads, others): (Vec<&String>, Vec<&String>) =
            stages.iter().flatten().partition(|id| {
                matches!(
                    install_plan.get(*id),
                    Some(plan::InstallAction::DownloadAndInstall(_))
                )
            });
        let download_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(util::download_jobs())
            .build()
            .map_err(|e| anyhow!("Failed to start the download jobs: {e}"))?;

        let prepare_one = |pkg_id: &&String| -> Result<()> {
            let pkg_id: &String = pkg_id;
            let node = graph.nodes.get(pkg_id).ok_or_else(|| {
                anyhow!(
                    "Package node '{pkg_id}' missing from graph during \
                     preparation"
                )
            })?;
            let action = install_plan.get(pkg_id).ok_or_else(|| {
                anyhow!(
                    "Install action missing for package '{pkg_id}' during \
                     preparation"
                )
            })?;

            let (build_type, _) = node_build_settings(
                project_config_ref,
                node,
                default_build_type,
                default_build
            )?;
            let prepared = installer::prepare_node(
                node,
                action,
                Some(&m_prep),
                build_type,
                verbose,
                force_redownload
            )?;

            let mut lock = prepared_nodes.lock().map_err(|e| {
                anyhow!("Prepared nodes mutex poisoned during preparation: {e}")
            })?;
            lock.insert(pkg_id.clone(), prepared);
            Ok(())
        };
        let (downloaded, built) = rayon::join(
            || {
                download_pool
                    .install(|| downloads.par_iter().try_for_each(prepare_one))
            },
            || others.par_iter().try_for_each(prepare_one)
        );
        downloaded?;
        built?;

        // Before anything is installed: the libraries this system would load
        // must define every symbol version the downloaded packages need.
        {
            let prepared = prepared_nodes.lock().map_err(|e| {
                anyhow!("Prepared nodes mutex poisoned after preparation: {e}")
            })?;
            zoi_install::compat::check_prepared(
                &graph.nodes,
                &prepared,
                &host_provided
            )?;
        }

        // An error other than a package failing to install (a poisoned lock,
        // the transaction log not written): rolled back like a failed
        // package.
        let mut stage_error: Option<anyhow::Error> = None;
        let any_failed = || {
            failed_packages
                .lock()
                .map_or(true, |failed| !failed.is_empty())
        };

        if !dependencies.is_empty() || !non_zoi_deps.is_empty() {
            println!("\n{} Installing dependencies...", "::".bold().blue());
            let m_deps = MultiProgress::new();

            for stage in &stages {
                let res =
                    stage.par_iter().try_for_each(|pkg_id| -> Result<()> {
                        let node =
                            graph.nodes.get(pkg_id).ok_or_else(|| {
                                anyhow!(
                                    "Package node '{pkg_id}' missing from \
                                     graph during installation"
                                )
                            })?;
                        if matches!(node.reason, types::InstallReason::Direct) {
                            return Ok(());
                        }

                        let prepared = {
                            let lock = prepared_nodes.lock().map_err(|e| {
                                anyhow!(
                                    "Prepared nodes mutex poisoned during \
                                     dependency install: {e}"
                                )
                            })?;
                            lock.get(pkg_id).cloned().ok_or_else(|| {
                                anyhow!("Prepared node missing for: {pkg_id}")
                            })?
                        };

                        // Written before the package is touched, so an
                        // interrupted install is found and cleaned up.
                        transaction::record_pending(
                            &mut *transaction.lock().map_err(|e| {
                                anyhow!("Transaction mutex poisoned: {e}")
                            })?,
                            node.pending("install")?
                        )?;

                        match install_with_upgrade_hooks(
                            node,
                            &prepared,
                            Some(&m_deps),
                            yes,
                            verbose
                        ) {
                            Ok(manifest) => {
                                dependency_installed_count
                                    .fetch_add(1, Ordering::Relaxed);
                                let mut tx_lock =
                                    transaction.lock().map_err(|e| {
                                        anyhow!(
                                            "Transaction mutex poisoned \
                                             during installation: {e}"
                                        )
                                    })?;
                                if let Err(e) = transaction::record_operation(
                                    &mut tx_lock,
                                    types::TransactionOperation::Install {
                                        manifest: Box::new(manifest)
                                    }
                                ) {
                                    return Err(anyhow!(
                                        "Transaction recording failed: {e}"
                                    ));
                                }
                            }
                            Err(e) => {
                                let label =
                                    node.sub_package.as_ref().map_or_else(
                                        || node.pkg.name.clone(),
                                        |sub| {
                                            format!("{}:{sub}", node.pkg.name)
                                        }
                                    );
                                failed_packages
                                    .lock()
                                    .expect("Failed packages mutex poisoned")
                                    .push(label.clone());
                                eprintln!("Error installing {label}: {e:#}");
                            }
                        }
                        Ok(())
                    });
                if let Err(e) = res {
                    stage_error = Some(e);
                }
                // A later stage depends on this one: once a dependency has
                // failed, nothing after it is installed.
                if stage_error.is_some() || any_failed() {
                    break;
                }
            }
        }

        if stage_error.is_some() || any_failed() {
            // Rolled back below; direct packages are not installed.
        } else if options.deps_only {
            println!(
                "\n{} Skipping direct packages (--deps-only).",
                "::".bold().yellow()
            );
        } else {
            println!("\n{} Installing packages...", "::".bold().blue());
            let m_pkg = MultiProgress::new();

            for stage in &stages {
                let mut stage_direct_ids = Vec::new();
                for pkg_id in stage {
                    if let Some(node) = graph.nodes.get(pkg_id)
                        && matches!(node.reason, types::InstallReason::Direct)
                    {
                        let name = if let Some(sub) = &node.sub_package {
                            format!("{}:{}", node.pkg.name, sub)
                        } else {
                            node.pkg.name.clone()
                        };
                        let version_display = if node.revision == "1" {
                            node.version.clone()
                        } else {
                            format!("{}-{}", node.version, node.revision)
                        };
                        println!("@{name}:{version_display}");
                        stage_direct_ids.push(pkg_id.clone());
                    }
                }

                if stage_direct_ids.is_empty() {
                    continue;
                }

                let res = stage_direct_ids.par_iter().try_for_each(
                    |pkg_id| -> Result<()> {
                        let node =
                            graph.nodes.get(pkg_id).ok_or_else(|| {
                                anyhow!(
                                    "Package node '{pkg_id}' missing from \
                                     graph during final installation"
                                )
                            })?;

                        let prepared = {
                            let lock = prepared_nodes.lock().map_err(|e| {
                                anyhow!(
                                    "Prepared nodes mutex poisoned during \
                                     package install: {e}"
                                )
                            })?;
                            lock.get(pkg_id).cloned().ok_or_else(|| {
                                anyhow!("Prepared node missing for: {pkg_id}")
                            })?
                        };

                        // Written before the package is touched, so an
                        // interrupted install is found and cleaned up.
                        transaction::record_pending(
                            &mut *transaction.lock().map_err(|e| {
                                anyhow!("Transaction mutex poisoned: {e}")
                            })?,
                            node.pending("install")?
                        )?;

                        match install_with_upgrade_hooks(
                            node,
                            &prepared,
                            Some(&m_pkg),
                            yes,
                            verbose
                        ) {
                            Ok(manifest) => {
                                installed_manifests
                                    .lock()
                                    .expect(
                                        "Installed manifests mutex poisoned"
                                    )
                                    .push(manifest.clone());
                                let mut tx_lock =
                                    transaction.lock().map_err(|e| {
                                        anyhow!(
                                            "Transaction mutex poisoned \
                                             during direct package \
                                             installation: {e}"
                                        )
                                    })?;
                                transaction::record_operation(
                                    &mut tx_lock,
                                    types::TransactionOperation::Install {
                                        manifest: Box::new(manifest)
                                    }
                                )?;
                                successfully_installed_sources
                                    .lock()
                                    .expect(
                                        "Successfully installed sources mutex \
                                         poisoned"
                                    )
                                    .push(InstalledIdentity::of(node));
                                Ok(())
                            }
                            Err(e) => {
                                let label =
                                    node.sub_package.as_ref().map_or_else(
                                        || node.pkg.name.clone(),
                                        |sub| {
                                            format!("{}:{sub}", node.pkg.name)
                                        }
                                    );
                                failed_packages
                                    .lock()
                                    .expect("Failed packages mutex poisoned")
                                    .push(label.clone());
                                eprintln!("Error installing {label}: {e:#}");
                                Err(e)
                            }
                        }
                    }
                );

                if let Err(e) = res {
                    stage_error = Some(e);
                    break;
                }
            }
        }

        let failed = failed_packages
            .lock()
            .expect("Failed packages mutex poisoned")
            .clone();
        if !failed.is_empty() || stage_error.is_some() {
            println!("\n{} Rolling back changes...", "::".bold().yellow());
            transaction::rollback(&transaction_id)?;
            if failed.is_empty()
                && let Some(e) = stage_error
            {
                return Err(e.context("Installation failed"));
            }
            return Err(anyhow!(
                "Installation failed for: {}",
                failed.join(", ")
            ));
        }

        // Global hooks (font cache, ldconfig, ...), alternatives and, for a
        // kernel installed system-wide, its initramfs and boot entry. The
        // packages stay installed if these fail, but the command fails.
        let mut problems = crate::cmd::post_transaction::run(
            &transaction_id,
            "install",
            scope_override.unwrap_or_default()
        );

        if let Err(e) = transaction::commit(&transaction_id) {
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(deps: Vec<String>) -> resolver::InstallNode {
        resolver::InstallNode {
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
}
