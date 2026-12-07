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

        if !is_available {
            let msg = format!(
                "Package manager '{}' not found on this system. Skipping \
                 dependency '{}'.",
                dep.manager, dep.package
            );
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

        let pm = utils::get_native_package_manager().ok_or_else(|| {
            anyhow!(
                "Native dependency '{}' is not available in PATH and no \
                 supported native package manager was detected for this OS. \
                 Please install '{}' using your system's package manager.",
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

    let installed = local::get_installed_packages().unwrap_or_default();
    let stages = graph.toposort()?;

    // As many at a time as `zoi install` runs (the `jobs` setting, 3 by
    // default), whichever command got here: rayon's default pool has a
    // thread per CPU, too many downloads at once on a slow connection.
    let jobs = zoi_core::config::read_config()
        .ok()
        .and_then(|config| config.jobs)
        .unwrap_or(3)
        .max(1);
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
    let prepared: HashMap<String, PreparedNode> = pool.install(|| {
        resolved
            .par_iter()
            .filter(|(_, (_, action))| {
                matches!(action, InstallAction::DownloadAndInstall(_))
            })
            .map(|(id, (node, action))| {
                crate::installer::prepare_node(
                    node, action, m, None, false, false
                )
                .map(|prepared| (id.clone(), prepared))
            })
            .collect::<Result<_>>()
    })?;

    for stage in &stages {
        // The packages of a stage do not depend on each other.
        pool.install(|| {
            stage
                .par_iter()
                .filter_map(|id| Some((resolved.get(id)?, prepared.get(id)?)))
                .try_for_each(|((node, _), prepared)| -> Result<()> {
                    crate::installer::install_prepared_node(
                        node, prepared, m, yes, true, true, false
                    )
                    .map(|_| ())
                })
        })?;
        for id in stage {
            if prepared.contains_key(id) {
                continue;
            }
            // Already installed when it is not in `resolved`.
            if let Some((node, action)) = resolved.get(id) {
                crate::installer::install_node(
                    node, action, m, None, yes, true, true, false, false
                )?;
            }
        }
    }

    Ok(())
}
