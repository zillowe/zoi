//! Command for listing installed or available packages.
//!
//! This module provides functionality to list packages based on various
//! filters like registry, repository, package type, and outdated status.

use std::collections::HashSet;

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, Color, ContentArrangement, Table};
use rayon::prelude::*;
use zoi_core::version::FullVersion;

use crate::cmd::package_json;
use crate::cmd::search::of_registry;
use crate::pkg::{config, local, types};

/// The package type that `--type` names.
///
/// # Errors
///
/// Returns an error if there is no such type.
fn parse_type(name: Option<&str>) -> Result<Option<types::PackageType>> {
    match name {
        Some("package") => Ok(Some(types::PackageType::Package)),
        Some("collection") => Ok(Some(types::PackageType::Collection)),
        Some("app") => Ok(Some(types::PackageType::App)),
        Some("extension") => Ok(Some(types::PackageType::Extension)),
        Some(other) => Err(anyhow!("Invalid package type: {other}")),
        None => Ok(None)
    }
}

/// Whether the installed package `manifest` passes the filters.
fn is_wanted(
    manifest: &types::InstallManifest,
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>
) -> bool {
    registry_filter.is_none_or(|wanted| manifest.registry_handle == wanted)
        && repo_filter.is_none_or(|wanted| {
            if wanted.contains('/') {
                manifest.repo == wanted
            } else {
                manifest.repo.split('/').any(|part| part == wanted)
            }
        })
        && type_filter.is_none_or(|wanted| manifest.package_type == wanted)
}

/// What `zoi list --json` prints for these filters and options (see
/// [`run`]).
///
/// # Errors
///
/// Returns an error if a filter is not valid, or the packages cannot be read.
pub fn report(
    all: bool,
    outdated: bool,
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<&str>,
    foreign: bool,
    signed_by: Option<&str>,
    show_sub_packages: bool
) -> Result<serde_json::Value> {
    let package_type = parse_type(type_filter)?;
    let packages: Vec<_> = if outdated {
        find_outdated(registry_filter, repo_filter, package_type)?
            .iter()
            .map(|(manifest, latest)| {
                let mut package = package_json::installed(manifest);
                if let Some(fields) = package.as_object_mut() {
                    fields.insert(
                        "available_version".to_string(),
                        latest.clone().into()
                    );
                }
                package
            })
            .collect()
    } else if all {
        if foreign {
            return Err(foreign_with_all());
        }
        find_all(
            registry_filter,
            repo_filter,
            package_type,
            show_sub_packages
        )?
        .iter()
        .map(|listed| {
            let version =
                Some(&listed.version).filter(|v| *v != UNKNOWN_VERSION);
            let mut package = package_json::available(
                &listed.pkg,
                version.map(String::as_str),
                None
            );
            if let Some(fields) = package.as_object_mut() {
                fields.insert("installed".to_string(), listed.installed.into());
            }
            package
        })
        .collect()
    } else {
        find_installed(
            registry_filter,
            repo_filter,
            package_type,
            foreign,
            signed_by
        )?
        .iter()
        .map(package_json::installed)
        .collect()
    };
    Ok(package_json::document("list", &packages))
}

/// `--foreign` is about installed packages.
fn foreign_with_all() -> anyhow::Error {
    anyhow!("The --foreign flag cannot be used with --all.")
}

/// Runs the list command with the provided filters and options.
///
/// # Errors
///
/// Returns an error if:
/// - The package type filter is invalid.
/// - The `--foreign` flag is used with `--all`.
/// - There is an error reading the configuration or interacting with the
///   database.
/// - There is an error fetching installed or available packages.
pub fn run(
    all: bool,
    outdated: bool,
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<&str>,
    foreign: bool,
    signed_by: Option<&str>,
    names_only: bool,
    completion: bool,
    show_sub_packages: bool
) -> Result<()> {
    let package_type = parse_type(type_filter)?;

    if outdated {
        return run_list_outdated(registry_filter, repo_filter, package_type);
    }

    if names_only || completion {
        return run_list_names(
            all,
            registry_filter,
            repo_filter,
            package_type,
            completion
        );
    }

    if all {
        if foreign {
            return Err(foreign_with_all());
        }
        run_list_all(
            registry_filter,
            repo_filter,
            package_type,
            show_sub_packages
        )?;
    } else {
        run_list_installed(
            registry_filter,
            repo_filter,
            package_type,
            foreign,
            signed_by
        )?;
    }
    Ok(())
}

/// Lists outdated packages.
fn run_list_outdated(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>
) -> Result<()> {
    match outdated_table(registry_filter, repo_filter, type_filter)? {
        Some((table, _)) => println!("{table}"),
        None => println!("No outdated packages found.")
    }
    Ok(())
}

/// After `zoi sync`: the installed packages the new index has updates for,
/// as `zoi list --outdated` lists them, with how to update them. A failure
/// here does not fail the sync; it is reported as a warning.
pub fn show_outdated_after_sync() {
    match outdated_table(None, None, None) {
        Ok(Some((table, count))) => {
            println!(
                "\n{} {count} installed package{} can be updated:",
                "::".bold().blue(),
                if count == 1 { "" } else { "s" }
            );
            println!("{table}");
            println!("Run {} to update them.", "zoi update --all".cyan());
        }
        Ok(None) => println!(
            "{} All installed packages are up to date.",
            "::".bold().blue()
        ),
        Err(e) => eprintln!(
            "{}: could not check for outdated packages: {e}",
            "Warning".yellow()
        )
    }
}

/// The table of installed packages that have a newer version in their
/// registry, and how many there are; `None` when there are none.
fn outdated_table(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>
) -> Result<Option<(Table, usize)>> {
    let outdated = find_outdated(registry_filter, repo_filter, type_filter)?;
    if outdated.is_empty() {
        return Ok(None);
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Current").add_attribute(Attribute::Bold),
            Cell::new("Latest").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
            Cell::new("Registry").add_attribute(Attribute::Bold),
            Cell::new("Scope").add_attribute(Attribute::Bold),
        ]);

    for (manifest, latest) in &outdated {
        let latest = FullVersion::parse(latest);
        let latest_display = if latest.revision == "1" {
            latest.version.to_string()
        } else {
            format!("{}-{}", latest.version, latest.revision)
        };
        let current_display = if manifest.revision == "1" {
            manifest.version.clone()
        } else {
            format!("{}-{}", manifest.version, manifest.revision)
        };
        table.add_row(vec![
            Cell::new(manifest.name.clone()).fg(Color::Cyan),
            Cell::new(current_display).fg(Color::Yellow),
            Cell::new(latest_display).fg(Color::Green),
            Cell::new(manifest.repo.clone()).fg(Color::DarkGrey),
            Cell::new(manifest.registry_handle.clone()).fg(Color::DarkGrey),
            Cell::new(manifest.scope.to_string()).fg(Color::DarkGrey),
        ]);
    }
    Ok(Some((table, outdated.len())))
}

/// The installed packages that have a newer version in their registry, each
/// with that version in full.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn find_outdated(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>
) -> Result<Vec<(types::InstallManifest, String)>> {
    let mut outdated = Vec::new();
    let mut published = zoi_db::LastPublished::default();
    for manifest in local::get_installed_packages()? {
        if !is_wanted(&manifest, registry_filter, repo_filter, type_filter) {
            continue;
        }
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

        let Ok((pkg, version, ..)) =
            crate::pkg::resolve::resolve_package_and_version(
                &source, None, true, false
            )
        else {
            continue;
        };
        let latest = published
            .instead_of_newest(
                &manifest.registry_handle,
                &manifest.repo,
                &manifest.name,
                manifest.sub_package.as_deref()
            )
            .unwrap_or_else(|| {
                zoi_core::version::file_version(
                    pkg.epoch,
                    &version,
                    &pkg.revision
                )
            });
        let current = FullVersion::new(
            manifest.epoch,
            &manifest.version,
            &manifest.revision
        );
        if zoi_core::version::is_newer(current, FullVersion::parse(&latest)) {
            outdated.push((manifest, latest));
        }
    }
    Ok(outdated)
}

/// The installed packages that pass the filters; with `foreign`, only those
/// from no configured registry, and with `signed_by`, only those whose
/// archive that key signed.
///
/// What is installed is what the stores hold (the install manifests), not the
/// `local` database's rows: those can be left behind by a removed store, or
/// be missing for a package that is installed. The project scope's store is
/// the current project's.
///
/// # Errors
///
/// Returns an error if the configuration or the packages cannot be read.
fn find_installed(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>,
    foreign: bool,
    signed_by: Option<&str>
) -> Result<Vec<types::InstallManifest>> {
    let signer = signed_by.map(key_fingerprint).transpose()?;
    let config = config::read_config()?;
    let registries: HashSet<&str> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|registry| registry.handle.as_str())
        .collect();
    let mut seen = HashSet::new();
    let mut packages = local::get_installed_packages()?;
    packages.retain(|m| {
        !(foreign && registries.contains(m.registry_handle.as_str()))
            && is_wanted(m, registry_filter, repo_filter, type_filter)
            && signer.as_ref().is_none_or(|signer| {
                m.archive
                    .as_ref()
                    .is_some_and(|archive| archive.signers.contains(signer))
            })
            && seen.insert((
                m.registry_handle.clone(),
                m.repo.clone(),
                m.name.clone(),
                m.sub_package.clone(),
                m.scope,
                m.store_version()
            ))
    });
    Ok(packages)
}

/// The fingerprint of the key `key`: the name of one in the keyring, or a
/// full fingerprint, also of a key that was removed since.
///
/// # Errors
///
/// Returns an error if there is no such key.
pub fn key_fingerprint(key: &str) -> Result<String> {
    if let Some(fingerprint) = crate::pkg::pgp::normalize_full_fingerprint(key)
    {
        return Ok(fingerprint);
    }
    crate::pkg::pgp::get_all_local_keys_info()?
        .iter()
        .find(|known| known.name == key)
        .map(|known| known.cert.fingerprint().to_hex())
        .ok_or_else(|| {
            anyhow!(
                "There is no key '{key}'. Give the name of a key in 'zoi pgp \
                 list', or a full fingerprint."
            )
        })
}

/// Lists installed packages.
fn run_list_installed(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>,
    foreign: bool,
    signed_by: Option<&str>
) -> Result<()> {
    let packages = find_installed(
        registry_filter,
        repo_filter,
        type_filter,
        foreign,
        signed_by
    )?;
    if packages.is_empty() {
        if local::get_installed_packages()?.is_empty() {
            println!("No packages installed by Zoi.");
        } else {
            println!("No installed packages match your criteria.");
        }
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Version").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
            Cell::new("Registry").add_attribute(Attribute::Bold),
            Cell::new("Type").add_attribute(Attribute::Bold),
            Cell::new("Scope").add_attribute(Attribute::Bold),
        ]);
    for m in packages {
        let version = zoi_core::version::display_version(
            m.epoch,
            &m.version,
            &m.revision
        );
        let package = match &m.sub_package {
            Some(sub) => format!("{}:{sub}", m.name),
            None => m.name
        };
        table.add_row(vec![
            Cell::new(package).fg(Color::Cyan),
            Cell::new(version).fg(Color::Yellow),
            Cell::new(m.repo).fg(Color::Green),
            Cell::new(m.registry_handle).fg(Color::DarkGrey),
            Cell::new(format!("{:?}", m.package_type)).fg(Color::DarkGrey),
            Cell::new(m.scope.to_string()).fg(Color::DarkGrey),
        ]);
    }
    println!("{table}");
    Ok(())
}

/// Lists package names for completion or simple output.
fn run_list_names(
    all: bool,
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>,
    completion: bool
) -> Result<()> {
    let mut entries = Vec::new();
    let config = config::read_config()?;

    if all {
        let mut registries = Vec::new();
        if let Some(reg) = registry_filter {
            registries.push(reg.to_string());
        } else {
            if let Some(default) = &config.default_registry {
                registries.push(default.handle.clone());
            }
            for reg in &config.added_registries {
                registries.push(reg.handle.clone());
            }
        }

        let default_handle =
            config.default_registry.as_ref().map(|r| &r.handle);

        for handle in registries {
            if let Ok(pkgs) =
                crate::pkg::db::get_packages_for_completion(&handle)
            {
                let is_default = default_handle == Some(&handle);
                for pkg in pkgs {
                    if let Some(repo_f) = repo_filter
                        && !pkg.repo.contains(repo_f)
                    {
                        continue;
                    }

                    let base_name = if is_default {
                        format!("@{}/{}", pkg.repo, pkg.name)
                    } else {
                        format!("#{}@{}/{}", handle, pkg.repo, pkg.name)
                    };

                    let name_with_sub = if let Some(sub) = &pkg.sub_package {
                        format!("{base_name}:{sub}")
                    } else {
                        base_name
                    };

                    let entry = if completion {
                        format!(
                            "{}:{}",
                            name_with_sub,
                            pkg.description.replace(':', " ")
                        )
                    } else {
                        name_with_sub
                    };
                    entries.push(entry);
                }
            }
        }
    } else {
        // From the store: the database still has a package that is not
        // completely split yet.
        for mut manifest in local::get_installed_packages()? {
            let description = std::mem::take(&mut manifest.description);
            let pkg = manifest.into_package();
            if let Some(type_f) = type_filter
                && pkg.package_type != type_f
            {
                continue;
            }

            if let Some(reg_f) = registry_filter
                && pkg.registry_handle.as_deref() != Some(reg_f)
            {
                continue;
            }

            if let Some(repo_f) = repo_filter
                && pkg.repo != repo_f
            {
                continue;
            }

            let name = if let Some(sub) = pkg.sub_package {
                format!("{}:{}", pkg.name, sub)
            } else {
                pkg.name
            };

            let entry = if completion {
                format!("{}:{}", name, description.replace(':', " "))
            } else {
                name
            };
            entries.push(entry);
        }
    }

    entries.sort();
    entries.dedup();
    for entry in entries {
        println!("{entry}");
    }

    Ok(())
}

/// What is listed for a package whose version is not known.
const UNKNOWN_VERSION: &str = "N/A";

/// A package of a registry, as `zoi list --all` lists it.
struct Listed {
    /// The package. Its `sub_package` is the listed one.
    pkg: types::Package,
    /// Its version, without epoch and revision.
    version: String,
    /// Whether it is installed.
    installed: bool
}

/// The packages of all active registries that pass the filters, with
/// `show_sub_packages` each sub-package on its own.
///
/// # Errors
///
/// Returns an error if the configuration or the packages cannot be read.
fn find_all(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>,
    show_sub_packages: bool
) -> Result<Vec<Listed>> {
    let installed_pkgs = local::get_installed_packages()?
        .into_iter()
        .map(|p| {
            if let Some(sub) = p.sub_package {
                format!("{}:{}", p.name, sub)
            } else {
                p.name
            }
        })
        .collect::<HashSet<_>>();

    let config = config::read_config()?;

    let mut all_available = Vec::new();
    let mut db_failed = false;

    if let Some(reg_handle) = registry_filter {
        match crate::pkg::db::list_all_packages(reg_handle) {
            Ok(pkgs) => all_available.extend(of_registry(pkgs, reg_handle)),
            Err(_) => db_failed = true
        }
    } else {
        let mut registries = Vec::new();
        if let Some(default) = &config.default_registry {
            registries.push(default.handle.clone());
        }
        for reg in &config.added_registries {
            registries.push(reg.handle.clone());
        }

        let results: Vec<Result<Vec<types::Package>>> = registries
            .into_par_iter()
            .filter(|h| !h.is_empty())
            .map(|handle| {
                crate::pkg::db::list_all_packages(&handle)
                    .map(|pkgs| of_registry(pkgs, &handle))
            })
            .collect();

        for res in results {
            if let Ok(pkgs) = res {
                all_available.extend(pkgs);
            } else {
                db_failed = true;
                break;
            }
        }
    }

    let available_pkgs = if db_failed
        || (all_available.is_empty()
            && repo_filter.is_none()
            && registry_filter.is_none())
    {
        if let Some(reg_handle) = registry_filter {
            let all_repo_names = config::get_all_repos()?;
            let full_repos: Vec<String> = all_repo_names
                .into_iter()
                .map(|r_name| format!("{reg_handle}/{r_name}"))
                .filter(|full_repo_name| {
                    if let Some(repo_f) = repo_filter {
                        if repo_f.contains('/') {
                            full_repo_name == repo_f
                        } else {
                            full_repo_name.split('/').any(|part| part == repo_f)
                        }
                    } else {
                        true
                    }
                })
                .collect();
            local::get_packages_from_repos(&full_repos)?
        } else if let Some(repo_f) = repo_filter {
            let handle = if let Some(reg) = &config.default_registry {
                reg.handle.clone()
            } else {
                return Err(anyhow!("Default registry not configured."));
            };
            if handle.is_empty() {
                return Err(anyhow!(
                    "Default registry handle is not set. Please run 'zoi \
                     sync'.."
                ));
            }
            let all_repo_names = config::get_all_repos()?;
            let repos_to_search: Vec<String> = all_repo_names
                .into_iter()
                .map(|r_name| format!("{handle}/{r_name}"))
                .filter(|full_repo_name| {
                    if repo_f.contains('/') {
                        full_repo_name == repo_f
                    } else {
                        full_repo_name.split('/').any(|part| part == repo_f)
                    }
                })
                .collect();
            local::get_packages_from_repos(&repos_to_search)?
        } else {
            local::get_all_available_packages()?
        }
    } else {
        if let Some(rf) = repo_filter {
            all_available.retain(|p| {
                if rf.contains('/') {
                    p.repo == rf
                } else {
                    p.repo.split('/').any(|part| part == rf)
                }
            });
        }
        all_available
    };

    let handle_for_version = registry_filter.or(config
        .default_registry
        .as_ref()
        .map(|reg| reg.handle.as_str()));

    let available_pkgs = crate::cmd::search::collapse_sub_packages(
        available_pkgs,
        show_sub_packages
    );
    // A split package counts as installed when any of its sub-packages is.
    let installed_any = |name: &str| {
        installed_pkgs.contains(name)
            || installed_pkgs
                .iter()
                .any(|p| p.split_once(':').is_some_and(|(n, _)| n == name))
    };

    let mut listed = Vec::new();
    for pkg in available_pkgs {
        if type_filter.is_some_and(|wanted| pkg.package_type != wanted) {
            continue;
        }
        let version =
            crate::pkg::resolve::get_default_version(&pkg, handle_for_version)
                .unwrap_or_else(|_| UNKNOWN_VERSION.to_string());
        if show_sub_packages && let Some(subs) = &pkg.sub_packages {
            listed.extend(subs.iter().map(|sub| Listed {
                pkg: types::Package {
                    sub_package: Some(sub.clone()),
                    ..pkg.clone()
                },
                version: version.clone(),
                installed:
                    installed_pkgs.contains(&format!("{}:{sub}", pkg.name))
            }));
            continue;
        }
        let name = full_name(&pkg);
        let installed = if show_sub_packages {
            installed_pkgs.contains(&name)
        } else {
            installed_any(&name)
        };
        listed.push(Listed {
            pkg,
            version,
            installed
        });
    }
    Ok(listed)
}

/// `name[:sub]` of `pkg`.
fn full_name(pkg: &types::Package) -> String {
    match &pkg.sub_package {
        Some(sub) => format!("{}:{sub}", pkg.name),
        None => pkg.name.clone()
    }
}

/// Lists all available packages from all active registries.
fn run_list_all(
    registry_filter: Option<&str>,
    repo_filter: Option<&str>,
    type_filter: Option<types::PackageType>,
    show_sub_packages: bool
) -> Result<()> {
    let listed =
        find_all(registry_filter, repo_filter, type_filter, show_sub_packages)?;
    if listed.is_empty() {
        if let Some(repo) = repo_filter {
            println!("No packages found in repo '{repo}'.");
        } else {
            println!("No packages found in active repositories.");
        }
        let config = config::read_config()?;
        crate::cmd::search::hint_without_lists(&config, registry_filter);
        return Ok(());
    }
    // Repos are shown whole (`core/python`); recipes read from a registry's
    // checkout may carry its handle in front (`zoidberg/core`), which goes.
    let config = config::read_config()?;
    let handles: Vec<String> = config
        .default_registry
        .iter()
        .chain(config.added_registries.iter())
        .map(|r| format!("{}/", r.handle))
        .collect();

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Status").add_attribute(Attribute::Bold),
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Version").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
            Cell::new("Type").add_attribute(Attribute::Bold),
        ]);
    for Listed {
        pkg,
        version,
        installed
    } in listed
    {
        let version = if pkg.revision == "1" {
            version
        } else {
            format!("{version}-{}", pkg.revision)
        };
        let repo = handles
            .iter()
            .find_map(|h| pkg.repo.strip_prefix(h.as_str()))
            .unwrap_or(pkg.repo.as_str());
        let (status, color) = if installed {
            ("✓", Color::Green)
        } else {
            ("", Color::Reset)
        };
        table.add_row(vec![
            Cell::new(status).fg(color),
            Cell::new(full_name(&pkg)).fg(Color::Cyan),
            Cell::new(version).fg(Color::Yellow),
            Cell::new(repo).fg(Color::Green),
            Cell::new(format!("{:?}", pkg.package_type)).fg(Color::DarkGrey),
        ]);
    }

    println!("{table}");
    Ok(())
}
