//! Implementation of the `downgrade` command for switching to older package
//! versions.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::IsTerminal;

use anyhow::{Result, anyhow};
use colored::Colorize;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;
use zoi_core::progress::Code;
use zoi_core::utils::{self as core_utils, format_bytes};
use zoi_install::versions;

use crate::pkg::{cache, local, resolve, types};

/// Extracts the full version (`[epoch_]version-revision`) from a cached
/// archive file name.
///
/// Cached archives are named `{name}-{full_version}-{platform}.zpa`. The
/// version (pre-releases such as `1.0.0-rc.1`) and the platform
/// (`linux-amd64`) may contain dashes, so the name is matched as an exact
/// `{name}-` prefix and the platform is stripped from the right instead of
/// splitting on `-`. Archives of other packages that merely share the prefix
/// (`foo` vs `foo-bar`), sub-package archives, and archives cached before
/// file names carried the revision are rejected.
pub fn version_from_cached_archive(
    file_name: &str,
    package_name: &str,
    platform: &str
) -> Option<String> {
    let rest = file_name.strip_prefix(package_name)?.strip_prefix('-')?;
    let rest = rest.strip_suffix(".zpa")?;
    let full = rest.strip_suffix(platform)?.strip_suffix('-')?;
    parse_full_version(full)?;
    Some(full.to_string())
}

/// Splits a full version (`[epoch_]version-revision`) into its parts. The
/// version must start with a digit (after an optional `v`), which also
/// tells a package's own archives from those of a longer-named one.
fn parse_full_version(
    full: &str
) -> Option<zoi_core::version::FullVersion<'_>> {
    let (epoch, rest) = zoi_core::version::split_epoch(full);
    let (version, revision) = zoi_core::version::split_revision(rest);
    let revision = revision?;
    version
        .trim_start_matches('v')
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| zoi_core::version::FullVersion::new(epoch, version, revision))
}

/// Whether `candidate` (a full version, or a `@channel`) may be offered as a
/// downgrade from `current`: a channel always, a build only when older.
fn is_downgrade_candidate(candidate: &str, current: &str) -> bool {
    if candidate.starts_with('@') {
        return true;
    }
    match (parse_full_version(candidate), parse_full_version(current)) {
        (Some(candidate), Some(current)) => candidate < current,
        _ => candidate != current
    }
}

/// The version of `candidates` (newest first, see [`run`]) that `wanted`
/// names: a full version (`1.2.0-2`), a version without its revision (the
/// newest build of it) or a channel (`nightly` or `@nightly`).
fn matching_candidate<'a>(
    candidates: &'a [String],
    wanted: &str
) -> Option<&'a str> {
    let without_revision = |full: &str| {
        let (epoch, rest) = zoi_core::version::split_epoch(full);
        let (version, _) = zoi_core::version::split_revision(rest);
        zoi_core::version::file_version(epoch, version, "1")
    };
    let exact = candidates
        .iter()
        .find(|c| c.as_str() == wanted || c.strip_prefix('@') == Some(wanted));
    exact
        .or_else(|| {
            // Only a request without a revision means any build.
            let (_, rest) = zoi_core::version::split_epoch(wanted);
            if zoi_core::version::split_revision(rest).1.is_some() {
                return None;
            }
            candidates.iter().find(|c| {
                !c.starts_with('@')
                    && without_revision(c) == without_revision(wanted)
            })
        })
        .map(String::as_str)
}

/// Checks that `wanted`, a version that is neither stored nor cached here,
/// is older than the installed `current`, so that the registry is only asked
/// for a downgrade.
///
/// # Errors
///
/// Returns an error if it is not older, or not a version.
fn check_older(name: &str, wanted: &str, current: &str) -> Result<()> {
    let (_, rest) = zoi_core::version::split_epoch(wanted);
    let has_revision = zoi_core::version::split_revision(rest).1.is_some();
    let full = if has_revision {
        wanted.to_string()
    } else {
        format!("{wanted}-1")
    };
    let (Some(new), Some(old)) =
        (parse_full_version(&full), parse_full_version(current))
    else {
        return Err(anyhow!("'{wanted}' is not a version of '{name}'."));
    };
    // Without a revision, the installed version itself is not older.
    let same_version =
        !has_revision && new.epoch == old.epoch && new.version == old.version;
    if same_version || new >= old {
        return Err(anyhow!(
            "{wanted} is not older than the installed {current} of '{name}'."
        ));
    }
    Ok(())
}

/// Runs the `downgrade` command to switch to an older version of a package
/// (the one in the scope `only`, when it is given): `version`, or the one the
/// user selects among those kept here and those its registry still has.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, no other versions are
/// found, `version` is not an older one, or the installation of the selected
/// version fails.
pub fn run(
    package_name: &str,
    version: Option<&str>,
    only: Option<types::Scope>,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    println!(
        "{} Downgrading package '{}'...",
        "::".bold().blue(),
        package_name.cyan().bold()
    );

    // The installation to downgrade, in the scope it is in: its store
    // holds the versions to offer, and the downgrade installs there.
    let request = resolve::parse_source_string(package_name)?;
    let candidates = crate::cmd::installed_select::candidates(&request, only)?;
    if candidates.is_empty() {
        let missing =
            crate::cmd::installed_select::not_installed(package_name, only);
        return Err(Code::keep(
            &missing,
            anyhow!("{missing} Use 'zoi install' instead.")
        ));
    }
    let installed = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        yes
    )?;
    // The full version (`[epoch_]version-revision`), as the store and the
    // cache name versions.
    let current_version = installed.store_version();
    let handle = installed.registry_handle.as_str();

    let mut versions = HashSet::new();

    if let Ok(package_dir) = local::get_package_dir(
        installed.scope,
        handle,
        &installed.repo,
        &installed.name
    ) && let Ok(entries) = fs::read_dir(package_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && let Some(v_str) = path.file_name().and_then(|s| s.to_str())
                && v_str != "latest"
                && v_str != "dependents"
                && !v_str.starts_with('.')
                && parse_full_version(v_str).is_some()
                // Other sub-packages' builds are not this one's.
                && local::find_store_manifest(
                    &path,
                    installed.sub_package.as_deref()
                )
                .is_some()
            {
                versions.insert(v_str.to_string());
            }
        }
    }

    if let Ok(archive_cache) = cache::get_archive_cache_root()
        && let Ok(platform) = zoi_core::utils::get_platform()
        && let Ok(entries) = fs::read_dir(archive_cache)
    {
        for entry in entries.flatten() {
            let filename = entry.file_name().to_string_lossy().to_string();
            if let Some(v_str) = version_from_cached_archive(
                &filename,
                &installed.name,
                &platform
            ) {
                versions.insert(v_str);
            }
        }
    }

    // The recipe's channels, when it is still in a registry.
    let recipe = resolve::resolve_package_and_version(
        &local::installed_manifest_source(&installed)
            .rsplit_once('@')
            .map_or_else(String::new, |(source, _)| source.to_string()),
        Some(installed.scope),
        true,
        false
    )
    .ok()
    .map(|resolved| resolved.0);
    if let Some(versions_map) =
        recipe.as_ref().and_then(|p| p.versions.as_ref())
    {
        for channel in versions_map.keys() {
            if channel != "stable" {
                versions.insert(format!("@{channel}"));
            }
        }
    }

    // A downgrade offers only older builds: never the installed one, nor a
    // newer one that happens to be cached.
    versions.retain(|v| is_downgrade_candidate(v, &current_version));

    // Those the registry still has. A version that is named and is here does
    // not need the list.
    let is_here = version.is_some_and(|wanted| {
        let here: Vec<String> = versions.iter().cloned().collect();
        matching_candidate(&here, wanted).is_some()
    });
    let mut downloads: HashMap<String, Option<u64>> = HashMap::new();
    if !is_here {
        for (build, size) in in_registry(&installed, recipe.as_ref()) {
            if is_downgrade_candidate(&build, &current_version)
                && versions.insert(build.clone())
            {
                downloads.insert(build, size);
            }
        }
    }

    if versions.is_empty() && version.is_none() {
        return Err(anyhow!(
            "No older versions of '{}' found in the local store or cache, or \
             in registry '{handle}'.",
            installed.name
        ));
    }

    let mut sorted_versions: Vec<String> = versions.into_iter().collect();
    // Newest build first; channels (`@nightly`) after the builds.
    sorted_versions.sort_by(|a, b| {
        match (parse_full_version(a), parse_full_version(b)) {
            (Some(va), Some(vb)) => vb.cmp(&va),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.cmp(a)
        }
    });

    println!("Currently installed: {}", current_version.yellow());

    let selected_version = if let Some(wanted) = version {
        if let Some(kept) = matching_candidate(&sorted_versions, wanted) {
            kept
        } else {
            check_older(&installed.name, wanted, &current_version)?;
            wanted
        }
    } else {
        if yes || !std::io::stdin().is_terminal() {
            let (there, here): (Vec<&str>, Vec<&str>) = sorted_versions
                .iter()
                .map(String::as_str)
                .partition(|build| downloads.contains_key(*build));
            let list = |what: &str, builds: &[&str]| {
                if builds.is_empty() {
                    String::new()
                } else {
                    format!(" Older versions {what}: {}.", builds.join(", "))
                }
            };
            return Err(anyhow!(
                "Name the version to downgrade to: zoi downgrade \
                 {package_name} <version>.{}{}",
                list("here", &here),
                list("to download", &there)
            ));
        }
        let rows: Vec<String> = sorted_versions
            .iter()
            .map(|build| match downloads.get(build) {
                Some(Some(size)) => {
                    format!("{build} (download {})", format_bytes(*size))
                }
                Some(None) => format!("{build} (download)"),
                None => build.clone()
            })
            .collect();
        let selection = Select::with_theme(&ColorfulTheme::default())
            .with_prompt("Select version to install")
            .items(&rows)
            .default(0)
            .interact_opt()?
            .ok_or_else(|| anyhow!("No version selected."))?;
        sorted_versions
            .get(selection)
            .map(String::as_str)
            .ok_or_else(|| anyhow!("Invalid selection index"))?
    };

    // A build kept in the store is activated again from there, as `zoi
    // rollback` does: that needs neither its archive nor a registry.
    let stored = stored_build(&installed, selected_version);
    let not_from_store = stored.as_ref().and_then(why_not_from_store);
    if stored.is_some() && not_from_store.is_none() {
        crate::cmd::rollback::run_installed(
            &installed,
            Some(selected_version),
            yes,
            plugin_manager
        )?;
        return keep_reason(&installed);
    }

    install_version(
        &installed,
        selected_version,
        not_from_store.as_deref(),
        yes,
        plugin_manager
    )
}

/// The older builds of the package `installed` that its registry still has,
/// each with its download size. `recipe` is its recipe there, if there is one.
fn in_registry(
    installed: &types::InstallManifest,
    recipe: Option<&types::Package>
) -> Vec<(String, Option<u64>)> {
    let key = recipe
        .and_then(|pkg| {
            pkg.effective_sub_package(installed.sub_package.as_deref())
        })
        .or(installed.sub_package.as_deref())
        .unwrap_or_default();
    versions::downloads(
        &installed.registry_handle,
        &installed.repo,
        &installed.name,
        key,
        versions::Fetch::IfNeeded
    )
    .unwrap_or_default()
}

/// Why this user cannot activate the stored `build` from the store, or `None`
/// if they can.
pub(crate) fn why_not_from_store(
    build: &types::InstallManifest
) -> Option<String> {
    if core_utils::system_scope_needs_escalation(build.scope) {
        return Some("activating it from there needs root".to_string());
    }
    crate::pkg::uninstall::why_not_activatable(build)
}

/// Installs `version` of the package `installed` over it, from the archive
/// cache or its registry, and keeps its install reason. `not_from_store` says
/// why a stored build of that version could not be used.
///
/// # Errors
///
/// Returns an error if that version cannot be found or installed.
pub(crate) fn install_version(
    installed: &types::InstallManifest,
    version: &str,
    not_from_store: Option<&str>,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    // Built from the resolved parts: splitting the request on `@` cannot
    // tell a version from the `@` of `@core/zoi` or `#zoidberg@core/zoi`.
    let install_source = local::package_source_string(
        &installed.registry_handle,
        &installed.repo,
        &installed.name,
        installed.sub_package.as_deref(),
        version
    );

    println!(
        "
Initiating install for {}...",
        install_source.cyan()
    );

    let outcome = crate::cmd::install::run(
        &[install_source],
        None,
        true,
        false,
        yes,
        Some(match installed.scope {
            types::Scope::User => crate::cli::InstallScope::User,
            types::Scope::System => crate::cli::InstallScope::System,
            types::Scope::Project => crate::cli::InstallScope::Project
        }),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        plugin_manager,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        true,
        None
    )
    .map_err(|e| match not_from_store {
        Some(why) => e.context(format!(
            "Version {version} of '{}' is in the package store, but {why}, \
             and it could not be installed again",
            installed.name
        )),
        None => e
    })?;
    if outcome == crate::cmd::install::Outcome::Declined {
        return Ok(());
    }
    keep_reason(installed)
}

/// The build `version` (a full version) of the package `installed` that is
/// kept in the store, if any.
pub(crate) fn stored_build(
    installed: &types::InstallManifest,
    version: &str
) -> Option<types::InstallManifest> {
    parse_full_version(version)?;
    let dir = local::get_package_version_dir(
        installed.scope,
        &installed.registry_handle,
        &installed.repo,
        &installed.name,
        version
    )
    .ok()?;
    let path =
        local::find_store_manifest(&dir, installed.sub_package.as_deref())?;
    local::read_store_manifest(&path)
        .ok()
        .filter(|manifest| manifest.store_version() == version)
}

/// Gives the build a downgrade put in the place of `old` its install reason:
/// the install made it one the user asked for, and a dependency would never
/// be removed as unused again.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn keep_reason(old: &types::InstallManifest) -> Result<()> {
    let Some(new) = local::is_package_installed(
        &old.name,
        Some(&old.repo),
        old.sub_package.as_deref(),
        old.scope
    )?
    else {
        return Ok(());
    };
    if new.reason != old.reason
        && let Err(e) = crate::cmd::mark::set_reason(&new, &old.reason)
    {
        eprintln!(
            "{} could not keep the install reason of '{}': {e:#}",
            "Warning:".yellow(),
            old.name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_requested_version_picks_the_kept_build() {
        let kept: Vec<String> = ["1.2.0-2", "1.2.0-1", "1.1.0-1", "@nightly"]
            .map(String::from)
            .to_vec();
        assert_eq!(matching_candidate(&kept, "1.2.0"), Some("1.2.0-2"));
        assert_eq!(matching_candidate(&kept, "1.2.0-1"), Some("1.2.0-1"));
        assert_eq!(matching_candidate(&kept, "nightly"), Some("@nightly"));
        assert_eq!(matching_candidate(&kept, "1.1.0-7"), None);
        assert_eq!(matching_candidate(&kept, "1.0.0"), None);
    }

    #[test]
    fn only_an_older_version_is_a_downgrade() {
        assert!(check_older("foo", "1.0.0", "1.2.0-2").is_ok());
        assert!(check_older("foo", "1.2.0-1", "1.2.0-2").is_ok());
        for wanted in ["1.2.0", "1.2.0-2", "1.3.0", "latest"] {
            assert!(check_older("foo", wanted, "1.2.0-2").is_err(), "{wanted}");
        }
    }
}
