use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

/// Implements proactive "System Health Checks" for the Zoi environment.
///
/// These checks (run via `zoi doctor`) help users identify and fix:
/// - Orphaned Packages: Dependencies no longer required by any package.
/// - Broken Symlinks: Stale binary shims in the PATH.
/// - Integrity Issues: Mismatches between the store and the lockfile.
/// - Path Configuration: Missing Zoi binary directories in the host PATH.
/// - Registry Staleness: Repositories that haven't been synced recently.
use anyhow::Result;
use rayon::prelude::*;
use walkdir::WalkDir;
use zoi_core::types::{InstallManifest, InstallReason, Scope};
use zoi_core::{config, pgp, recorder, sysroot, utils};
use zoi_resolver::{local, resolve};

/// Returns the root directory for binary shims for a given scope.
fn get_bin_root(scope: Scope) -> Result<PathBuf> {
    match scope {
        Scope::User => utils::get_user_bin_dir(),
        Scope::System => Ok(utils::get_system_bin_dir()),
        Scope::Project => {
            let current_dir = zoi_core::utils::current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("bin"))
        }
    }
}

/// Whether the symlink `link` in `scope`'s binary directory is one Zoi
/// made: a shim (a link to the `zoi` binary) or a link into the scope's
/// store. The directory is shared (`/usr/bin`, `~/.local/bin`), so other
/// programs' broken links are not Zoi's to report.
fn is_zoi_link(link: &std::path::Path, scope: Scope) -> bool {
    let Ok(target) = fs::read_link(link) else {
        return false;
    };
    let is_zoi_binary = target
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "zoi" || name == "zoi.exe");
    if is_zoi_binary {
        return true;
    }
    let target = if target.is_relative() {
        link.parent()
            .map_or(target.clone(), |dir| dir.join(&target))
    } else {
        target
    };
    local::get_store_base_dir(scope)
        .is_ok_and(|store| target.starts_with(store))
}

/// Checks for broken symlinks Zoi made in all binary shim directories.
///
/// Returns a list of paths to Zoi's shims and links that point to
/// non-existent locations.
///
/// # Errors
///
/// Returns an error if any of the binary shim directories cannot be read.
pub fn check_broken_symlinks() -> Result<Vec<PathBuf>> {
    let scopes = [Scope::User, Scope::System, Scope::Project];

    let broken_links: Vec<PathBuf> = scopes
        .into_par_iter()
        .map(|scope| {
            let mut links = Vec::new();
            if let Ok(root) = get_bin_root(scope)
                && root.exists()
                && let Ok(entries) = fs::read_dir(root)
            {
                for entry in entries.flatten() {
                    if let Ok(ft) = entry.file_type()
                        && ft.is_symlink()
                    {
                        let path = entry.path();
                        if !path.exists() && is_zoi_link(&path, scope) {
                            links.push(path);
                        }
                    }
                }
            }
            links
        })
        .flatten()
        .collect();

    Ok(broken_links)
}

/// Checks if Zoi's binary directory is in the system PATH.
///
/// Returns a warning message if the directory is missing from PATH.
///
/// # Errors
///
/// Returns an error if the user's home directory cannot be found.
pub fn check_path_configuration() -> Result<Option<String>> {
    if let Ok(zoi_bin_dir) = utils::get_user_bin_dir() {
        if !zoi_bin_dir.exists() {
            return Ok(None);
        }

        if let Ok(path_var) = std::env::var("PATH")
            && !std::env::split_paths(&path_var).any(|p| p == zoi_bin_dir)
        {
            return Ok(Some(format!(
                "Zoi's user binary directory ({}) is not in your PATH.",
                zoi_bin_dir.display()
            )));
        }
    }
    Ok(None)
}

/// Checks if any repositories are significantly out of date.
///
/// Returns a warning message if the default registry hasn't been synced in over
/// a week.
///
/// # Errors
///
/// Returns an error if the database root cannot be resolved or if the
/// repository metadata cannot be read.
pub fn check_outdated_repos() -> Result<Option<String>> {
    let db_root = sysroot::apply_sysroot(resolve::get_db_root()?);
    let config = config::read_config()?;

    if let Some(default_reg) = config.default_registry
        && !default_reg.handle.is_empty()
    {
        let repo_path = db_root.join(default_reg.handle);
        let fetch_head = repo_path.join(".git/FETCH_HEAD");
        if fetch_head.exists() {
            let metadata = fs::metadata(fetch_head)?;
            if let Ok(modified) = metadata.modified()
                && let Ok(since_modified) =
                    SystemTime::now().duration_since(modified)
                && since_modified.as_secs() > 60 * 60 * 24 * 7
            {
                let days = since_modified.as_secs() / (60 * 60 * 24);
                return Ok(Some(format!(
                    "Default repository has not been synced in over a week \
                     (last sync: {days} days ago)."
                )));
            }
        } else if repo_path.join(".git").exists() {
            return Ok(Some(
                "Default repository has never been synced.".to_string()
            ));
        }
    }

    Ok(None)
}

/// Finds packages that are defined in multiple registries.
///
/// Returns a list of package IDs and the registries they are defined in.
///
/// # Errors
///
/// Returns an error if the database root cannot be resolved or if the registry
/// directories cannot be read.
pub fn check_duplicate_packages() -> Result<Vec<(String, Vec<String>)>> {
    let db_root = sysroot::apply_sysroot(resolve::get_db_root()?);
    if !db_root.exists() {
        return Ok(Vec::new());
    }

    let mut package_map: HashMap<String, Vec<String>> = HashMap::new();

    if let Ok(entries) = fs::read_dir(&db_root) {
        for entry in entries.flatten() {
            let registry_handle =
                entry.file_name().to_string_lossy().to_string();
            if !entry.path().is_dir()
                || registry_handle.starts_with('.')
                || registry_handle == "git"
            {
                continue;
            }

            for pkg_entry in WalkDir::new(entry.path())
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_name().to_string_lossy().ends_with(".pkg.lua")
                })
            {
                let pkg_path = pkg_entry.path();
                if let Ok(rel_path) = pkg_path.strip_prefix(entry.path()) {
                    let pkg_id = zoi_core::utils::with_forward_slashes(
                        &rel_path.to_string_lossy()
                    );
                    package_map
                        .entry(pkg_id)
                        .or_default()
                        .push(registry_handle.clone());
                }
            }
        }
    }

    let mut duplicates: Vec<_> = package_map
        .into_iter()
        .filter(|(_, registries)| registries.len() > 1)
        .collect();
    duplicates.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(duplicates)
}

/// Checks if PGP keys required by security policy are present in the keyring.
///
/// Returns a list of missing key fingerprints.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read.
pub fn check_pgp_configuration() -> Result<Vec<String>> {
    let config = config::read_config()?;
    let mut missing_keys = Vec::new();

    if let Some(enforcement) = config.policy.signature_enforcement
        && enforcement.enable
    {
        for key in enforcement.trusted_keys {
            match pgp::get_certs_by_name_or_fingerprint(std::slice::from_ref(
                &key
            )) {
                Ok(certs) if certs.is_empty() => {
                    missing_keys.push(key);
                }
                Err(_) => {
                    missing_keys.push(key);
                }
                _ => {}
            }
        }
    }

    Ok(missing_keys)
}

/// Validates that all packages recorded in the lockfile are actually installed.
///
/// Returns a list of names for missing packages. Those in one piece that are
/// not completely split yet, `unfinished`, are meant to be recorded still.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read.
pub fn validate_lockfile_integrity(
    unfinished: &[InstallManifest]
) -> Result<Vec<String>> {
    let recorded_packages = recorder::get_recorded_packages()?;

    let missing_packages: Vec<String> = recorded_packages
        .into_par_iter()
        .filter(|record| {
            record.sub_package.is_some()
                || !unfinished.iter().any(|whole| {
                    whole.name == record.name && whole.repo == record.repo
                })
        })
        .filter_map(|pkg_record| {
            let manifest = local::is_package_installed(
                &pkg_record.name,
                Some(&pkg_record.repo),
                pkg_record.sub_package.as_deref(),
                Scope::User
            )
            .ok()
            .flatten()
            .or_else(|| {
                local::is_package_installed(
                    &pkg_record.name,
                    Some(&pkg_record.repo),
                    pkg_record.sub_package.as_deref(),
                    Scope::System
                )
                .ok()
                .flatten()
            })
            .or_else(|| {
                local::is_package_installed(
                    &pkg_record.name,
                    Some(&pkg_record.repo),
                    pkg_record.sub_package.as_deref(),
                    Scope::Project
                )
                .ok()
                .flatten()
            });

            if manifest.is_none() {
                let name = if let Some(sub) = pkg_record.sub_package {
                    format!("{}:{}", pkg_record.name, sub)
                } else {
                    pkg_record.name
                };
                Some(name)
            } else {
                None
            }
        })
        .collect();

    Ok(missing_packages)
}

/// Finds orphaned packages (dependencies no longer required by any package).
///
/// Returns a list of names for orphaned packages.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be retrieved.
pub fn check_orphaned_packages() -> Result<Vec<String>> {
    let all_installed = local::get_installed_packages()?;

    let orphaned: Vec<String> = all_installed
        .into_par_iter()
        .filter_map(|package| {
            if !matches!(package.reason, InstallReason::Dependency { .. }) {
                return None;
            }

            let package_dir = local::get_package_dir(
                package.scope,
                &package.registry_handle,
                &package.repo,
                &package.name
            )
            .ok()?;

            let dependents = local::get_dependents(&package_dir).ok()?;

            if dependents.is_empty() {
                let name = if let Some(sub) = package.sub_package {
                    format!("{}:{}", package.name, sub)
                } else {
                    package.name
                };
                Some(name)
            } else {
                None
            }
        })
        .collect();

    Ok(orphaned)
}

/// Finds "ghost" dependent links (links from packages that are no longer
/// installed). Those of packages in one piece that are not completely split
/// yet, `unfinished`, are needed until they are.
///
/// Returns a list of (path, `parent_id`) pairs for stale dependent links.
///
/// # Errors
///
/// Returns an error if the store directories or dependent files cannot be read.
pub fn check_ghost_dependents(
    unfinished: &[InstallManifest]
) -> Result<Vec<(PathBuf, String)>> {
    let scopes = [Scope::User, Scope::System, Scope::Project];
    let mut ghost_links = Vec::new();

    let all_installed = local::get_installed_packages()?;

    for scope in scopes {
        if let Ok(store_root) = local::get_store_base_dir(scope)
            && store_root.exists()
        {
            for entry in fs::read_dir(store_root)? {
                let path = entry?.path();
                if path.is_dir() {
                    let dependents_dir = path.join("dependents");
                    if dependents_dir.exists() {
                        for dep_entry in fs::read_dir(dependents_dir)? {
                            let dep_path = dep_entry?.path();
                            if dep_path.is_file()
                                && let Some(parent_id) =
                                    local::read_dependent(&dep_path)
                                && !all_installed
                                    .iter()
                                    .chain(unfinished)
                                    .any(|m| dependent_id_names(&parent_id, m))
                            {
                                ghost_links.push((dep_path, parent_id));
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(ghost_links)
}

/// Whether the recorded dependent link `id` names the installed package
/// `manifest`, matched the way `local::remove_dependent` matches links: the
/// `#handle@repo/name` part case-insensitively, the version only when the
/// link records one (legacy links do not), and the sub-package only when the
/// link records one (install-graph links drop it).
fn dependent_id_names(id: &str, manifest: &InstallManifest) -> bool {
    // The version separator is the first `@` after the last `/`; the `@`
    // after `#handle` belongs to the prefix.
    let split_pos = if let Some(pos) = id.rfind('/') {
        pos + 1
    } else if id.starts_with('#') {
        id.find('@').map_or(0, |pos| pos + 1)
    } else {
        0
    };
    let (prefix, tail) = id.split_at(split_pos);
    let (name_sub, version) = match tail.split_once('@') {
        Some((name_sub, version)) => {
            (name_sub, Some(version).filter(|v| !v.is_empty()))
        }
        None => (tail, None)
    };
    let (name, sub_package) = match name_sub.split_once(':') {
        Some((name, sub)) => (name, Some(sub).filter(|s| !s.is_empty())),
        None => (name_sub, None)
    };
    let base = format!(
        "#{}@{}/{}",
        manifest.registry_handle, manifest.repo, manifest.name
    );
    format!("{prefix}{name}").eq_ignore_ascii_case(&base)
        && version.is_none_or(|v| {
            v == manifest.version || v == manifest.store_version()
        })
        && sub_package
            .is_none_or(|s| manifest.sub_package.as_deref() == Some(s))
}

/// Removes stale dependent links identified by `check_ghost_dependents`.
///
/// # Errors
///
/// Returns an error if any of the ghost links cannot be removed.
pub fn prune_ghost_dependents(ghost_links: &[(PathBuf, String)]) -> Result<()> {
    for (path, _) in ghost_links {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Result of checking for external tool dependencies.
pub struct ToolCheckResult {
    /// List of essential tools (e.g. git) that are missing.
    pub essential_missing: Vec<String>,
    /// List of recommended tools (e.g. bwrap) that are missing.
    pub recommended_missing: Vec<String>
}

/// Checks if essential and recommended external tools are available in PATH.
pub fn check_external_tools() -> ToolCheckResult {
    let mut essential_missing = Vec::new();
    let mut recommended_missing = Vec::new();

    let essential = ["git"];
    let recommended = ["bwrap"];

    for tool in essential {
        if !utils::command_exists(tool) {
            essential_missing.push(tool.to_string());
        }
    }

    for tool in recommended {
        if !utils::command_exists(tool) {
            recommended_missing.push(tool.to_string());
        }
    }

    ToolCheckResult {
        essential_missing,
        recommended_missing
    }
}

/// Checks for "Registry Drift": an installed package whose definition
/// differs from the registry's, although the registry still lists the same
/// version and revision. (A newer version or revision is an update, not
/// drift.)
///
/// # Errors
///
/// Returns an error if installed packages cannot be retrieved or if
/// a package source path cannot be determined.
pub fn check_registry_drift() -> Result<Vec<String>> {
    let all_installed = local::get_installed_packages()?;
    let db_root = zoi_resolver::resolve::get_db_root()?;
    let mut drifted = Vec::new();

    for manifest in all_installed {
        let pkg_lua_path = local::get_package_source_path(&manifest)?;
        let registry_lua = db_root
            .join(&manifest.registry_handle)
            .join(&manifest.repo)
            .join(&manifest.name)
            .join(format!("{}.pkg.lua", manifest.name));
        if !pkg_lua_path.exists() || !registry_lua.exists() {
            continue;
        }

        let Ok(Some((Some(version), revision))) =
            zoi_db::get_package_version_from_db(
                &manifest.registry_handle,
                &manifest.name,
                manifest.sub_package.as_deref(),
                &manifest.repo
            )
        else {
            continue;
        };
        if version != manifest.version
            || revision.unwrap_or_else(|| "1".to_string()) != manifest.revision
        {
            continue;
        }

        let (Ok(local_hash), Ok(registry_hash)) = (
            zoi_core::hash::file_digest(&pkg_lua_path),
            zoi_core::hash::file_digest(&registry_lua)
        ) else {
            continue;
        };
        if local_hash != registry_hash {
            let name = if let Some(sub) = manifest.sub_package {
                format!("{}:{}", manifest.name, sub)
            } else {
                manifest.name
            };
            let short = |digest: &str| {
                digest
                    .strip_prefix("sha512-")
                    .and_then(|hex| hex.get(..8))
                    .unwrap_or_default()
                    .to_string()
            };
            drifted.push(format!(
                "{name} (Registry: {}, Local: {})",
                short(&registry_hash),
                short(&local_hash)
            ));
        }
    }

    Ok(drifted)
}

/// Checks for "Lockfile Mismatch" (zoi.lock targets a different platform).
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read or if the current platform
/// cannot be determined.
pub fn check_lockfile_mismatch() -> Result<Option<String>> {
    if !std::path::Path::new("zoi.lock").exists() {
        return Ok(None);
    }

    let lockfile = zoi_project::lockfile::read_zoi_lock()?;
    let current_platform = utils::get_platform()?;

    if let Some(target_platform) = lockfile.platform
        && target_platform != current_platform
    {
        return Ok(Some(format!(
            "Lockfile targets '{target_platform}', but current host is \
             '{current_platform}'."
        )));
    }

    Ok(None)
}
