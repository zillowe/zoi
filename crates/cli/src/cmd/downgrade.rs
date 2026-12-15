//! Implementation of the `downgrade` command for switching to older package
//! versions.

use std::collections::HashSet;
use std::fs;

use anyhow::{Result, anyhow};
use colored::Colorize;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;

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

/// Runs the `downgrade` command to switch to an older version of a package.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, no other versions are
/// found, or the installation of the selected version fails.
pub fn run(
    package_name: &str,
    yes: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>
) -> Result<()> {
    println!(
        "{} Downgrading package '{}'...",
        "::".bold().blue(),
        package_name.cyan().bold()
    );

    // The installation to downgrade, in whichever scope it is: its store
    // holds the versions to offer, and the downgrade installs there.
    let request = resolve::parse_source_string(package_name)?;
    let mut candidates = Vec::new();
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        candidates
            .extend(local::find_installed_manifests_matching(&request, scope)?);
    }
    if candidates.is_empty() {
        return Err(anyhow!(
            "Package '{package_name}' is not installed. Use 'zoi install' \
             instead."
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

    if versions.is_empty() {
        return Err(anyhow!(
            "No older versions of '{}' found in the local store or cache.",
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

    if yes {
        return Err(anyhow!(
            "Downgrade requires interactive version selection. Use 'zoi \
             install {}@<version>' for non-interactive scripts.",
            installed.name
        ));
    }

    let selection = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("Select version to install")
        .items(&sorted_versions)
        .default(0)
        .interact_opt()?
        .ok_or_else(|| anyhow!("No version selected."))?;

    let selected_version = sorted_versions
        .get(selection)
        .ok_or_else(|| anyhow!("Invalid selection index"))?;

    if selected_version == &current_version {
        println!("Version {selected_version} is already installed.");
        return Ok(());
    }

    // Built from the resolved parts: splitting the request on `@` cannot
    // tell a version from the `@` of `@core/zoi` or `#zoidberg@core/zoi`.
    let install_source = local::package_source_string(
        handle,
        &installed.repo,
        &installed.name,
        installed.sub_package.as_deref(),
        selected_version
    );

    println!(
        "
Initiating install for {}...",
        install_source.cyan()
    );

    crate::cmd::install::run(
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
}
