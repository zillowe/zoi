//! Implementation of the `dev` command for project development environments.

use std::collections::HashMap;
use std::process::Command;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::screen::{Live, Stage};
use zoi_project::config as project_config;

use crate::pkg::{install, resolve};

/// Runs the `dev` command to enter a development shell for a project.
/// # Errors
///
/// Returns an error if the development shell cannot be entered or dependencies
/// cannot be resolved.
pub fn run(run_cmd: Option<String>, repo: Option<String>) -> Result<()> {
    let is_repo = repo.is_some();
    let temp_dir = if let Some(repo_url) = repo {
        // A repository on this machine (an existing path, or a `file://`
        // URL) is cloned from where it is: never sent to a hosting
        // provider as if it were a `user/repo` name.
        let local_path = repo_url
            .strip_prefix("file://")
            // `file:///C:/repo` names the Windows path `C:/repo`.
            .map(|path| {
                path.strip_prefix('/')
                    .filter(|path| cfg!(windows) && path.contains(':'))
                    .unwrap_or(path)
            })
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::path::Path::new(&repo_url)
                    .exists()
                    .then(|| std::path::PathBuf::from(&repo_url))
            });
        let full_url = if let Some(path) = local_path {
            if !path.exists() {
                return Err(anyhow!(
                    "Repository '{}' does not exist.",
                    path.display()
                ));
            }
            path.canonicalize()?.to_string_lossy().into_owned()
        } else if repo_url.starts_with("http://")
            || repo_url.starts_with("https://")
            || repo_url.contains('@')
        {
            repo_url
        } else if let Some((provider, path)) = repo_url.split_once(':') {
            match provider {
                "gh" | "github" => format!("https://github.com/{path}.git"),
                "gl" | "gitlab" => format!("https://gitlab.com/{path}.git"),
                "cb" | "codeberg" => format!("https://codeberg.org/{path}.git"),
                _ => return Err(anyhow!("Unknown provider: {provider}"))
            }
        } else {
            format!("https://github.com/{repo_url}.git")
        };

        println!(
            "{} Cloning repository: {}...",
            "::".bold().blue(),
            full_url.cyan()
        );

        // Reject option-like URLs and end option parsing with `--`, so a
        // value such as `--upload-pack=...` can never reach git as an option.
        if full_url.starts_with('-') {
            return Err(anyhow!(
                "Refusing to clone '{full_url}': a git URL must not start \
                 with '-'."
            ));
        }

        let temp = tempfile::Builder::new().prefix("zoi-dev-").tempdir()?;
        let status = zoi_core::git::command()
            .arg("clone")
            .arg("--depth")
            .arg("1")
            .arg("--")
            .arg(full_url)
            .arg(temp.path())
            .status()?;

        if !status.success() {
            return Err(anyhow!("Failed to clone repository."));
        }

        std::env::set_current_dir(temp.path())?;
        Some(temp)
    } else {
        None
    };

    let mut config = if is_repo {
        project_config::load_with_env(&HashMap::new())?
    } else {
        project_config::load()?
    };
    config.apply_registries()?;
    zoi_project::lockfile::record_project_config(
        &config,
        std::path::Path::new("zoi.lua")
    )?;
    let resolved_imports =
        zoi_project::imports::resolve(&mut config, std::path::Path::new("."))?;
    zoi_project::lockfile::record_imports(&resolved_imports)?;
    println!(
        "{} Entering development shell for project: {}",
        "::".bold().blue(),
        config.name.cyan().bold()
    );

    // The project's store, or the user's when zoi.lua sets
    // `config.local = false`.
    let scope = config.package_scope();

    // Packages are installed into the store under its lock, which is
    // released before the shell starts: holding it for the whole session
    // would block every other Zoi command.
    let install_lock = crate::cmd::transaction::lock_store(false)?;
    // A closed terminal must not end Zoi while it installs.
    let unattended = crate::unattended::start();

    let (graph, _non_zoi_deps) = install::resolver::resolve_dependency_graph(
        &config.pkgs,
        Some(scope),
        false,
        true,
        // Optional dependencies only when chosen, as `zoi install` does.
        false,
        None,
        true,
        Some(config.clone())
    )?;

    let mut missing_nodes = HashMap::new();
    // The store version of the packages already installed, which can be
    // another revision than the registry's.
    let mut kept = HashMap::new();
    for (id, node) in &graph.nodes {
        let request_source = crate::pkg::local::package_source_string(
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref(),
            &node.version
        );
        if let Ok(request) = resolve::parse_source_string(&request_source) {
            let matches = crate::pkg::local::find_installed_manifests_matching(
                &request, scope
            )?;
            if let Some(manifest) = matches
                .iter()
                .find(|manifest| manifest.version == node.version)
            {
                kept.insert(id.clone(), manifest.store_version());
            } else {
                missing_nodes.insert(id.clone(), node.clone());
            }
        } else {
            missing_nodes.insert(id.clone(), node.clone());
        }
    }

    // What `zoi install` checks, `zoi dev` checks, for what it installs.
    if !missing_nodes.is_empty() {
        let to_install = install::resolver::DependencyGraph {
            nodes: missing_nodes.clone(),
            adj: graph.adj.clone(),
            host_provided: graph.host_provided.clone(),
            private: graph.private.clone(),
            recommended: graph.recommended.clone(),
            auto: graph.auto.clone(),
            ranges: graph.ranges.clone(),
            older: graph.older.clone(),
            older_refused: graph.older_refused.clone()
        };
        install::preflight::check_graph(
            &to_install,
            &crate::pkg::local::get_installed_packages()?,
            false
        )?;
    }

    let install_plan =
        install::plan::create_install_plan(&missing_nodes, None, false)?;
    if !install_plan.is_empty() {
        use std::sync::Mutex;

        use rayon::prelude::*;

        println!(
            "{} Ensuring project dependencies are installed...",
            "::".bold().blue()
        );

        let live = Live::packages(install_plan.len(), false);
        let prepared_nodes = Mutex::new(HashMap::new());

        missing_nodes.par_iter().try_for_each(
            |(pkg_id, node)| -> Result<()> {
                let action = install_plan.get(pkg_id).ok_or_else(|| {
                    anyhow!("Install action not found for: {pkg_id}")
                })?;

                let prepared = install::installer::prepare_node(
                    node,
                    action,
                    Some(&live),
                    None,
                    false,
                    false
                )?;

                let mut lock = prepared_nodes.lock().map_err(|e| {
                    anyhow!(
                        "Prepared nodes mutex poisoned during preparation: {e}"
                    )
                })?;
                lock.insert(pkg_id.clone(), prepared);
                Ok(())
            }
        )?;

        live.enter(Stage::Check);
        // The libraries this system would load must define the symbol
        // versions the downloaded programs need.
        {
            let prepared = prepared_nodes.lock().map_err(|e| {
                anyhow!("Prepared nodes mutex poisoned after preparation: {e}")
            })?;
            install::compat::check_prepared(
                &graph.nodes,
                &prepared,
                &graph.host_provided
            )?;
            install::file_conflicts::check_prepared(
                prepared.iter().filter_map(|(id, prepared)| {
                    Some((graph.nodes.get(id)?, prepared))
                }),
                false
            )?;
        }

        let stages = graph.toposort();
        for stage in stages {
            stage.into_par_iter().try_for_each(|pkg_id| -> Result<()> {
                let prepared = {
                    let lock = prepared_nodes.lock().map_err(|e| {
                        anyhow!(
                            "Prepared nodes mutex poisoned during install: {e}"
                        )
                    })?;
                    lock.get(&pkg_id).cloned()
                };

                if let Some(prepared) = prepared {
                    let node = graph.nodes.get(&pkg_id).ok_or_else(|| {
                        anyhow!("Package not found in graph: {pkg_id}")
                    })?;

                    install::installer::install_prepared_node(
                        node,
                        &prepared,
                        Some(&live),
                        true,
                        true,
                        true,
                        false
                    )?;
                }
                Ok(())
            })?;
        }
        live.summarize("Installed", install_plan.len());
    }

    drop(install_lock);

    let mut env_vars: HashMap<String, String> = HashMap::new();

    let mut bin_paths = Vec::new();
    let mut lib_paths = Vec::new();
    let mut include_paths = Vec::new();
    let mut pkg_config_paths = Vec::new();

    let sep = if cfg!(windows) { ";" } else { ":" };

    let ordered =
        crate::cmd::shell::nodes_by_priority(&graph.nodes, &config.pkgs);
    for (id, node) in ordered {
        let version_dir = crate::cmd::shell::node_version_dir(id, node, &kept)?;

        bin_paths.extend(crate::cmd::shell::store_bin_dirs(&version_dir));

        let lib_dir = version_dir.join("lib");
        if lib_dir.exists() {
            lib_paths.push(lib_dir.clone());
            let pkgconfig_dir = lib_dir.join("pkgconfig");
            if pkgconfig_dir.exists() {
                pkg_config_paths.push(pkgconfig_dir);
            }
        }

        let include_dir = version_dir.join("include");
        if include_dir.exists() {
            include_paths.push(include_dir);
        }

        let share_dir = version_dir.join("share");
        if share_dir.exists() {
            let pkgconfig_dir = share_dir.join("pkgconfig");
            if pkgconfig_dir.exists() {
                pkg_config_paths.push(pkgconfig_dir);
            }
        }
    }

    if !bin_paths.is_empty() {
        let mut path = bin_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(sep);
        if let Ok(old_path) = std::env::var("PATH") {
            path = format!("{path}{sep}{old_path}");
        }
        env_vars.insert("PATH".to_string(), path);
    }

    if !lib_paths.is_empty() {
        let lib_path_var = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let mut path = lib_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(sep);
        if let Ok(old_path) = std::env::var(lib_path_var) {
            path = format!("{path}{sep}{old_path}");
        }
        env_vars.insert(lib_path_var.to_string(), path);
    }

    if !include_paths.is_empty() {
        let path = include_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(sep);
        for var in &["CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH"] {
            let mut full_path = path.clone();
            if let Ok(old_path) = std::env::var(var) {
                full_path = format!("{full_path}{sep}{old_path}");
            }
            env_vars.insert(var.to_string(), full_path);
        }
    }

    if !pkg_config_paths.is_empty() {
        let mut path = pkg_config_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(sep);
        if let Ok(old_path) = std::env::var("PKG_CONFIG_PATH") {
            path = format!("{path}{sep}{old_path}");
        }
        env_vars.insert("PKG_CONFIG_PATH".to_string(), path);
    }

    if let Some(shell_spec) = &config.shell {
        let platform = crate::pkg::utils::get_platform()?;
        let extra_env = match &shell_spec.env {
            project_config::PlatformOrEnvMap::EnvMap(m) => m.clone(),
            project_config::PlatformOrEnvMap::Platform(p) => p
                .get(&platform)
                .or_else(|| p.get("default"))
                .cloned()
                .unwrap_or_default()
        };
        for (k, v) in extra_env {
            env_vars.insert(k, v);
        }
    }

    if let Some(cmd_str) = run_cmd {
        println!("{} Running: {}", "::".bold().blue(), cmd_str.cyan());
        unattended.hand_over();
        let mut child = if cfg!(windows) {
            Command::new("pwsh")
                .arg("-Command")
                .arg(&cmd_str)
                .envs(&env_vars)
                .spawn()?
        } else {
            Command::new("bash")
                .arg("-c")
                .arg(&cmd_str)
                .envs(&env_vars)
                .spawn()?
        };
        let status = child.wait()?;
        let unattended = crate::unattended::start();
        // `process::exit` runs no destructors: the clone of `--repo` is
        // removed first.
        drop(temp_dir);
        drop(unattended);
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
    } else {
        // `SHELL` is environment-controlled, so it goes through the validated
        // resolver instead of being executed directly.
        let shell_bin = zoi_core::utils::resolve_shell_binary()?;

        println!(
            "{} Entering dev shell (type 'exit' to leave)...",
            "::".bold().green()
        );
        unattended.hand_over();

        let mut child = Command::new(&shell_bin)
            .envs(&env_vars)
            .env("ZOI_SHELL", "dev")
            .spawn()?;

        let _ = child.wait()?;
        let _unattended = crate::unattended::start();
        drop(temp_dir);
        println!("{} Exited dev shell.", "::".bold().blue());
    }

    Ok(())
}
