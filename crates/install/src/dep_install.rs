//! Dependency installation logic.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use colored::Colorize;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
pub use zoi_core::dependency::Dependency;
use zoi_core::{types, utils};
use zoi_deps::MANAGERS;
use zoi_resolver::{local, resolve};

use crate::installer::PreparedNode;
use crate::plan::InstallAction;
use crate::resolver::InstallNode;

/// Installs a dependency using the appropriate package manager.
///
/// The Native Bridge:
/// This function acts as the bridge between Zoi and the host system.
/// - If the manager is "zoi", it performs a Zoi-native install.
/// - If the manager is "native", it detects the system's manager and redirects.
/// - Otherwise, it constructs a command using templates from `managers.json`
///   and executes it, potentially with `sudo` escalation.
///
/// Important: External package managers are not atomic within Zoi's
/// transaction system. Zoi will try to uninstall them on failure, but
/// cannot guarantee a clean revert of the host's state.
///
/// # Errors
///
/// Returns an error if:
/// - The mutex is poisoned.
/// - The package manager is not found or fails to install the package.
/// - The installation command is not configured.
/// - Root privileges are required but not available.
pub fn install_dependency<S: std::hash::BuildHasher>(
    dep: &Dependency,
    parent_id: &str,
    scope: types::Scope,
    yes: bool,
    all_optional: bool,
    processed_deps: &Mutex<HashSet<String, S>>,
    installed_deps: &mut Vec<String>,
    m: Option<&MultiProgress>
) -> Result<()> {
    if dep.manager != "zoi" && zoi_core::sysroot::host_managers_denied() {
        return Err(anyhow!(
            "Dependency '{}:{}' (required by '{}') would be installed on the \
             host by '{}', which is not allowed in an isolated (--pure) \
             build. Declare it as a Zoi package (e.g. 'zoi:@core/<name>').",
            dep.manager,
            dep.package,
            parent_id,
            dep.manager
        ));
    }

    let dep_id = format!("{}:{}", dep.manager, dep.package);
    {
        let mut lock = processed_deps
            .lock()
            .map_err(|e| anyhow!("Mutex poisoned: {e}"))?;
        if !lock.insert(dep_id.clone()) {
            return Ok(());
        }
    }

    let pb_style = ProgressStyle::default_bar()
        .template(
            "{spinner:.green} {msg:30.cyan} [{bar:40.cyan/blue}] {percent}%"
        )?
        .progress_chars("#>-");

    let pb = if let Some(m_inner) = m {
        let pb = m_inner.add(ProgressBar::new(100));
        pb.set_style(pb_style);
        let version_info = dep
            .version_str
            .as_ref()
            .map_or("any".to_string(), std::clone::Clone::clone);
        pb.set_message(format!(
            "{}: {}:{}",
            dep.manager, dep.package, version_info
        ));
        Some(pb)
    } else {
        let version_info = dep
            .version_str
            .as_ref()
            .map_or("any".to_string(), std::clone::Clone::clone);
        println!(
            "-> Checking dependency: {} (version: {}) via {}",
            dep.package.cyan(),
            version_info.yellow(),
            dep.manager.yellow()
        );
        None
    };

    installed_deps.push(dep_id.clone());

    if dep.manager == "zoi" {
        let res = install_zoi_dependency(
            dep,
            parent_id,
            scope,
            yes,
            all_optional,
            processed_deps,
            m
        );
        if let Some(p) = pb {
            p.finish();
        }
        return res;
    }

    if let Some(pm_commands) = MANAGERS.get(dep.manager) {
        let is_available = match dep.manager {
            "apt" | "apt-get" => {
                utils::command_exists("apt-get") || utils::command_exists("apt")
            }
            "dnf" | "yum" => {
                utils::command_exists("dnf") || utils::command_exists("yum")
            }
            "xbps" | "xbps-install" => utils::command_exists("xbps-install"),
            "aur" => {
                utils::command_exists("makepkg")
                    && utils::command_exists("pacman")
            }
            _ => utils::command_exists(dep.manager)
        };

        let allowed = zoi_core::config::package_manager_allowed(dep.manager);
        if !is_available || !allowed {
            let msg = if allowed {
                format!(
                    "Package manager '{}' not found on this system. Skipping \
                     dependency '{}'.",
                    dep.manager, dep.package
                )
            } else {
                format!(
                    "Package manager '{}' is not in the configured \
                     'package_managers'. Skipping dependency '{}'.",
                    dep.manager, dep.package
                )
            };
            if let Some(p) = pb {
                p.println(format!("{}: {}", "Warning".yellow(), msg));
            } else {
                println!("{}: {}", "Warning".yellow(), msg);
            }
            return Ok(());
        }

        if let Some(check_cmd_template) = pm_commands.is_installed {
            let check_cmd =
                check_cmd_template.replace("{package}", dep.package);
            if utils::run_shell_command_quietly(&check_cmd).is_ok() {
                if let Some(p) = pb {
                    p.set_message(format!(
                        "{} (already installed)",
                        dep.package
                    ));
                    p.finish();
                } else {
                    println!("Already installed. Skipping.");
                }
                return Ok(());
            }
        }

        if let Some(p) = &pb {
            p.set_position(20);
        }

        // Every external manager installs from the network.
        if zoi_core::offline::is_offline() {
            if let Some(p) = pb {
                p.abandon();
            }
            return Err(anyhow!(
                "Cannot install dependency '{}:{}': Zoi is offline.",
                dep.manager,
                dep.package
            ));
        }

        if dep.manager == "aur" {
            let res = install_aur_dependency(dep, yes);
            if let Some(p) = pb {
                p.finish();
            }
            return res;
        }

        let package_with_version = if let Some(v) = &dep.version_str {
            match dep.manager {
                "apt" | "apt-get" | "zypper" => {
                    format!("{}={}", dep.package, v)
                }
                "dnf" | "yum" => format!("{}-{}", dep.package, v),
                "pip" | "pipx" => format!("{}=={}", dep.package, v),
                _ => format!("{}@{}", dep.package, v)
            }
        } else {
            dep.package.to_string()
        };

        let mut install_cmd = pm_commands
            .install
            .replace("{package}", dep.package)
            .replace("{package_with_version}", &package_with_version);

        if install_cmd.starts_with('#') {
            return Err(anyhow!(
                "Installation command for '{}' is not configured: {}",
                dep.manager,
                install_cmd
            ));
        }

        if pm_commands.sudo_install && !utils::is_admin() {
            if let Some(escalator) = utils::get_privilege_escalator() {
                install_cmd = format!("{escalator} {install_cmd}");
            } else {
                eprintln!(
                    "{}: root privileges are required for '{}' but neither \
                     'sudo' nor 'doas' was found. Attempting to run without \
                     escalation...",
                    "Warning".yellow(),
                    dep.manager
                );
            }
        }

        if pb.is_none() {
            println!("Running install command: {}", install_cmd.italic());
        }
        let res = utils::run_shell_command(&install_cmd);
        if let Some(p) = pb {
            p.set_position(100);
            p.finish();
        }
        res
    } else if dep.manager == "native" {
        let is_available = utils::command_exists(dep.package)
            || match dep.package {
                "bubblewrap" => utils::command_exists("bwrap"),
                _ => false
            };

        if is_available {
            if let Some(p) = pb {
                p.set_message(format!("{} (already available)", dep.package));
                p.finish();
            } else {
                println!(
                    "-> '{}' is already available in PATH. Skipping.",
                    dep.package.cyan()
                );
            }
            return Ok(());
        }

        // The configured `native_package_manager`, else the detected one.
        let pm =
            zoi_core::config::native_package_manager().ok_or_else(|| {
                anyhow!(
                    "Native dependency '{}' is not available in PATH and no \
                     supported native package manager was detected for this \
                     OS. Please install '{}' using your system's package \
                     manager.",
                    dep.package,
                    dep.package
                )
            })?;
        if pb.is_none() {
            println!("-> Using native package manager: {}", pm.cyan());
        }
        let native_dep_str = format!("{}:{}", pm, dep.package);
        let native_dep = zoi_deps::parse_dependency_string(&native_dep_str)?;
        if let Some(p) = pb {
            p.finish_and_clear();
        }
        install_dependency(
            &native_dep,
            parent_id,
            scope,
            yes,
            all_optional,
            processed_deps,
            installed_deps,
            m
        )
    } else {
        Err(anyhow!(
            "Unknown or unsupported package manager in dependency: {}",
            dep.manager
        ))
    }
}

/// Installs a dependency from the Arch User Repository (AUR).
fn install_aur_dependency(dep: &Dependency, yes: bool) -> Result<()> {
    if zoi_core::offline::is_offline() {
        return Err(anyhow!(
            "Cannot clone AUR package '{}': Zoi is offline.",
            dep.package
        ));
    }
    if !utils::command_exists("git") {
        return Err(anyhow!(
            "'git' command not found. Needed for AUR installation."
        ));
    }
    if !utils::command_exists("makepkg") {
        return Err(anyhow!(
            "'makepkg' command not found. Are you on Arch Linux?"
        ));
    }

    let temp_dir = tempfile::Builder::new().prefix("zoi-aur-").tempdir()?;
    let repo_url = format!("https://aur.archlinux.org/{}.git", dep.package);

    println!("-> Cloning {}...", repo_url.cyan());
    let clone_status = std::process::Command::new("git")
        .arg("clone")
        .arg("--depth=1")
        .arg(&repo_url)
        .arg(temp_dir.path())
        .status()?;

    if !clone_status.success() {
        return Err(anyhow!(
            "Failed to clone AUR repository for {}",
            dep.package
        ));
    }

    println!("-> Building and installing with makepkg...");
    let mut makepkg_cmd = std::process::Command::new("makepkg");
    makepkg_cmd.arg("-si").current_dir(temp_dir.path());
    if yes {
        makepkg_cmd.arg("--noconfirm");
    }

    let install_status = makepkg_cmd.status()?;
    if !install_status.success() {
        return Err(anyhow!("makepkg failed for {}", dep.package));
    }

    Ok(())
}

/// Whether `node` is already installed exactly as resolved: the same
/// registry, package, sub-package, version and revision, with its store
/// directory present.
///
/// A dependency's graph covers its whole closure, much of which is usually
/// installed already (in a `--pure` sysroot, by the root package). Without
/// this check every node was installed again: each archive re-extracted and
/// each hook re-run.
pub fn is_installed_exactly(
    node: &crate::resolver::InstallNode,
    installed: &[types::InstallManifest]
) -> bool {
    let ident = local::package_source_string(
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        node.sub_package.as_deref(),
        &node.version
    );
    installed.iter().any(|manifest| {
        manifest.scope == node.pkg.scope
            && manifest.revision == node.revision
            && local::installed_manifest_source(manifest) == ident
    }) && local::get_package_version_dir(
        node.pkg.scope,
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        &node.store_version()
    )
    .is_ok_and(|dir| dir.exists())
}

thread_local! {
    /// The Zoi dependencies being installed on this thread, outermost
    /// first. Installing one can build another from source, which installs
    /// that one's build dependencies in turn.
    static INSTALLING: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Removes the innermost entry of `INSTALLING` when an installation ends.
struct InstallingGuard;

impl Drop for InstallingGuard {
    fn drop(&mut self) {
        INSTALLING.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

/// Marks `package` as being installed on this thread until the returned
/// guard is dropped.
///
/// # Errors
///
/// Returns an error if `package` is already being installed further up:
/// building it needs itself (for example curl, whose build downloads with
/// curl), which used to recurse until the stack overflowed.
fn enter_installation(package: &str) -> Result<InstallingGuard> {
    let cycle = INSTALLING.with(|stack| {
        let stack = stack.borrow();
        stack
            .iter()
            .position(|p| p == package)
            .and_then(|start| stack.get(start..))
            .map(|chain| chain.join(" -> "))
    });
    if let Some(chain) = cycle {
        return Err(anyhow!(
            "Dependency cycle: installing '{package}' needs '{package}' \
             itself ({chain} -> {package}). It has to be built from source \
             because no prebuilt archive was found for it; check that the \
             registry publishes one."
        ));
    }
    INSTALLING.with(|stack| stack.borrow_mut().push(package.to_string()));
    Ok(InstallingGuard)
}

/// Installs a Zoi-native dependency.
fn install_zoi_dependency<S: std::hash::BuildHasher>(
    dep: &Dependency,
    parent_id: &str,
    scope: types::Scope,
    yes: bool,
    all_optional: bool,
    _processed_deps: &Mutex<HashSet<String, S>>,
    m: Option<&MultiProgress>
) -> Result<()> {
    let zoi_dep_name = if let Some(v) = &dep.version_str {
        format!("{}@{}", dep.package, v)
    } else {
        dep.package.to_string()
    };
    let req = resolve::parse_source_string(&zoi_dep_name)?;
    let mut manifests = local::find_installed_manifests_matching(&req, scope)?;
    if let Some(manifest) = if manifests.len() == 1 {
        Some(manifests.remove(0))
    } else {
        None
    } {
        println!(
            "Zoi package '{}' is already installed (version {}). Skipping.",
            dep.package, manifest.version
        );
        let package_dir = local::get_package_dir(
            scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name
        )?;
        local::add_dependent(&package_dir, parent_id)?;
        return Ok(());
    }

    println!("Not installed. Proceeding with zoi installation...");
    let _installing = enter_installation(dep.package)?;

    let (graph, _) = match crate::resolver::resolve_dependency_graph(
        std::slice::from_ref(&zoi_dep_name),
        Some(scope),
        false,
        yes,
        all_optional,
        None,
        true,
        None
    ) {
        Ok(res) => res,
        Err(e) => {
            return Err(anyhow!(
                "Failed to resolve dependency graph for '{zoi_dep_name}': {e}"
            ));
        }
    };

    if graph.nodes.is_empty() {
        return Ok(());
    }

    let install_plan =
        match crate::plan::create_install_plan(&graph.nodes, None, false) {
            Ok(plan) => plan,
            Err(e) => {
                return Err(anyhow!(
                    "Failed to create install plan for '{zoi_dep_name}': {e}"
                ));
            }
        };

    // The package's own cycle guard is held above.
    install_graph(&graph, &install_plan, yes, m, false, false).map(|_| ())
}

/// Installs the Zoi packages `deps` names, and everything they need, as one
/// dependency graph: one download phase and one install phase, instead of
/// one of each per dependency. Dependencies from other package managers are
/// installed one by one, as [`install_dependency`] does. Packages already
/// installed are linked to `parent_id` as before.
///
/// On a terminal, unless `verbose`, progress is shown as summary bars (the
/// archives being downloaded, how many are ready, how many are installed)
/// instead of a few lines per package; warnings and errors still show.
///
/// # Errors
///
/// Returns an error if a dependency cannot be parsed, resolved, downloaded,
/// verified or installed.
pub fn install_zoi_dependencies(
    deps: &[Dependency],
    parent_id: &str,
    scope: types::Scope,
    yes: bool,
    verbose: bool
) -> Result<()> {
    let processed = Mutex::new(HashSet::new());
    let mut installed_ids = Vec::new();
    let mut names = Vec::new();
    for dep in deps {
        if dep.manager != "zoi" {
            install_dependency(
                dep,
                parent_id,
                scope,
                yes,
                false,
                &processed,
                &mut installed_ids,
                None
            )?;
            continue;
        }
        let name = dep.version_str.as_ref().map_or_else(
            || dep.package.to_string(),
            |v| format!("{}@{v}", dep.package)
        );
        let req = resolve::parse_source_string(&name)?;
        let mut manifests =
            local::find_installed_manifests_matching(&req, scope)?;
        if manifests.len() == 1
            && let Some(manifest) = manifests.pop()
        {
            if verbose {
                println!(
                    "Zoi package '{}' is already installed (version {}). \
                     Skipping.",
                    dep.package, manifest.version
                );
            }
            let package_dir = local::get_package_dir(
                scope,
                &manifest.registry_handle,
                &manifest.repo,
                &manifest.name
            )?;
            local::add_dependent(&package_dir, parent_id)?;
            continue;
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Ok(());
    }

    let (graph, _) = crate::resolver::resolve_dependency_graph(
        &names,
        Some(scope),
        false,
        yes,
        false,
        None,
        true,
        None
    )
    .map_err(|e| {
        anyhow!("Failed to resolve dependencies {}: {e}", names.join(", "))
    })?;
    if graph.nodes.is_empty() {
        return Ok(());
    }
    let install_plan =
        crate::plan::create_install_plan(&graph.nodes, None, false)
            .map_err(|e| anyhow!("Failed to create install plan: {e}"))?;

    let summary =
        !verbose && std::io::IsTerminal::is_terminal(&std::io::stdout());
    if !summary {
        return install_graph(&graph, &install_plan, yes, None, false, true)
            .map(|_| ());
    }
    let started = std::time::Instant::now();
    let multi = MultiProgress::new();
    let _quiet = crate::installer::quiet_progress(true);
    let count =
        install_graph(&graph, &install_plan, yes, Some(&multi), true, true)?;
    if count > 0 {
        println!(
            "{} Installed {count} package{} in {}",
            "::".bold().green(),
            if count == 1 { "" } else { "s" },
            human_duration(started.elapsed())
        );
    }
    Ok(())
}

/// `duration` as people read it: `42s`, `6m 4s`, `1h 2m`.
fn human_duration(duration: std::time::Duration) -> String {
    let secs = duration.as_secs();
    match (secs / 3600, secs % 3600 / 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m")
    }
}

/// A bar counting `len` items, labelled `label`, for the summary view.
fn summary_bar(
    multi: &MultiProgress,
    len: usize,
    label: &str
) -> Result<ProgressBar> {
    let bar = multi.add(ProgressBar::new(u64::try_from(len).unwrap_or(0)));
    bar.set_style(
        ProgressStyle::default_bar()
            .template(&format!(
                "   [{{bar:30.cyan/blue}}] {{pos}}/{{len}} {label} \
                 {{msg:.dim}}"
            ))?
            .progress_chars("=>-")
    );
    Ok(bar)
}

/// The `@repo/name[:sub]` of `node`, as dependency strings name it (and so
/// the cycle check in [`enter_installation`]).
fn dependency_name(node: &InstallNode) -> String {
    node.sub_package.as_ref().map_or_else(
        || format!("@{}/{}", node.pkg.repo, node.pkg.name),
        |sub| format!("@{}/{}:{sub}", node.pkg.repo, node.pkg.name)
    )
}

/// Installs the packages of `graph` that are not installed yet, following
/// `install_plan`, and returns how many it installed. With `summary` (and a
/// `m` to draw on), prints a heading per phase and shows summary bars;
/// otherwise every package reports itself as it goes. With `guard_builds`,
/// each package built from source holds the cycle guard while it builds
/// (callers installing a single package hold it for that package already).
fn install_graph(
    graph: &crate::resolver::DependencyGraph,
    install_plan: &HashMap<String, InstallAction>,
    yes: bool,
    m: Option<&MultiProgress>,
    summary: bool,
    guard_builds: bool
) -> Result<usize> {
    let installed = local::get_installed_packages().unwrap_or_default();
    let stages = graph.toposort()?;

    // As many at a time as `zoi install` runs (the `jobs` setting, 3 by
    // default), whichever command got here: rayon's default pool has a
    // thread per CPU, too many at once on a small machine.
    // `jobs: 0` asks for that pool size (one per CPU), as `zoi install` does:
    // rayon takes 0 to mean its default.
    let jobs = zoi_core::config::read_config()
        .ok()
        .and_then(|config| config.jobs)
        .unwrap_or(3);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs)
        .build()
        .map_err(|e| anyhow!("Failed to start {jobs} install jobs: {e}"))?;

    // What each missing package installs as: its planned action, or in a
    // `--pure` sysroot its last published build when the new version is not
    // built yet (to build that very version). Each may ask the registry, so
    // they are worked out in parallel.
    let pending: Vec<&String> = stages
        .iter()
        .flatten()
        .filter(|id| {
            graph
                .nodes
                .get(*id)
                .is_some_and(|node| !is_installed_exactly(node, &installed))
        })
        .collect();
    let resolved: HashMap<String, (InstallNode, InstallAction)> = pool
        .install(|| {
            pending
                .par_iter()
                .map(|id| -> Result<(String, (InstallNode, InstallAction))> {
                    let node = graph.nodes.get(*id).ok_or_else(|| {
                        anyhow!("Package not found in graph: {id}")
                    })?;
                    let action = install_plan.get(*id).ok_or_else(|| {
                        anyhow!("Could not find install action for {id}")
                    })?;
                    let fallback = if zoi_core::sysroot::host_managers_denied()
                    {
                        crate::published::last_published_fallback(node, action)
                    } else {
                        None
                    };
                    Ok((
                        (*id).clone(),
                        fallback
                            .unwrap_or_else(|| (node.clone(), action.clone()))
                    ))
                })
                .collect::<Result<_>>()
        })?;

    // As `zoi install`: every archive is downloaded and verified, in
    // parallel, before anything is installed. Packages built from source
    // are prepared when they are installed, on this thread: building one
    // installs its own dependencies, and the cycle check follows this
    // thread.
    let downloads = resolved
        .values()
        .filter(|(_, action)| {
            matches!(action, InstallAction::DownloadAndInstall(_))
        })
        .count();
    let summary = summary.then_some(m).flatten();
    if summary.is_some() && downloads > 0 {
        println!(
            "{} Downloading and verifying {downloads} archive{}",
            "::".bold().blue(),
            if downloads == 1 { "" } else { "s" }
        );
    }
    let ready_bar = match summary {
        Some(multi) if downloads > 0 => {
            Some(summary_bar(multi, downloads, "archives ready")?)
        }
        _ => None
    };
    // Downloads wait on the network, not the CPU: they get their own pool
    // of `download_jobs` (6 by default), apart from the `jobs` that install.
    let download_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(crate::util::download_jobs())
        .build()
        .map_err(|e| anyhow!("Failed to start the download jobs: {e}"))?;
    let prepared: HashMap<String, PreparedNode> =
        download_pool.install(|| {
            resolved
                .par_iter()
                .filter(|(_, (_, action))| {
                    matches!(action, InstallAction::DownloadAndInstall(_))
                })
                .map(|(id, (node, action))| {
                    let prepared = crate::installer::prepare_node(
                        node, action, m, None, false, false
                    )
                    .map(|prepared| (id.clone(), prepared));
                    if let Some(bar) = &ready_bar {
                        bar.inc(1);
                    }
                    prepared
                })
                .collect::<Result<_>>()
        })?;
    if let Some(bar) = &ready_bar {
        bar.finish_and_clear();
        let signed = prepared.values().filter(|p| p.signature_verified).count();
        let checks = if signed == prepared.len() {
            "hash and signature".to_string()
        } else {
            format!("hash; signature for {signed}")
        };
        println!(
            "{} Verified {} archive{} ({checks})",
            "::".bold().green(),
            prepared.len(),
            if prepared.len() == 1 { "" } else { "s" }
        );
    }
    if summary.is_some() && !resolved.is_empty() {
        println!(
            "{} Installing {} package{}",
            "::".bold().blue(),
            resolved.len(),
            if resolved.len() == 1 { "" } else { "s" }
        );
    }
    let install_bar = match summary {
        Some(multi) if !resolved.is_empty() => {
            Some(summary_bar(multi, resolved.len(), "installed")?)
        }
        _ => None
    };

    for stage in &stages {
        // The packages of a stage do not depend on each other.
        pool.install(|| {
            stage
                .par_iter()
                .filter_map(|id| Some((resolved.get(id)?, prepared.get(id)?)))
                .try_for_each(|((node, _), prepared)| -> Result<()> {
                    if let Some(bar) = &install_bar {
                        bar.set_message(node.pkg.name.clone());
                    }
                    crate::installer::install_prepared_node(
                        node, prepared, m, yes, true, true, false
                    )?;
                    if let Some(bar) = &install_bar {
                        bar.inc(1);
                    }
                    Ok(())
                })
        })?;
        for id in stage {
            if prepared.contains_key(id) {
                continue;
            }
            // Already installed when it is not in `resolved`.
            if let Some((node, action)) = resolved.get(id) {
                if let Some(bar) = &install_bar {
                    bar.set_message(node.pkg.name.clone());
                }
                // Building it may need it again: a cycle (see
                // `enter_installation`).
                let _building = if guard_builds {
                    Some(enter_installation(&dependency_name(node))?)
                } else {
                    None
                };
                crate::installer::install_node(
                    node, action, m, None, yes, true, true, false, false
                )?;
                if let Some(bar) = &install_bar {
                    bar.inc(1);
                }
            }
        }
    }

    if let Some(bar) = &install_bar {
        bar.finish_and_clear();
    }
    Ok(resolved.len())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::human_duration;

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(human_duration(Duration::from_secs(42)), "42s");
        assert_eq!(human_duration(Duration::from_secs(364)), "6m 4s");
        assert_eq!(human_duration(Duration::from_mins(62)), "1h 2m");
    }
}
