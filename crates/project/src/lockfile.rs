//! Project lockfile persistence and package snapshot extraction.

use std::fs;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use serde::Serialize;
use zoi_core::types;

use crate::config::ProjectConfig;

/// Returns the path of the current project's lockfile for this platform.
///
/// # Errors
///
/// Returns an error if the current working directory cannot be determined.
fn get_lockfile_path() -> Result<PathBuf> {
    zoi_core::recorder::project_lockfile_path(&std::env::current_dir()?)
}

/// Computes the prefixed SHA-512 hash of byte content.
pub(crate) fn hash_bytes(content: &[u8]) -> String {
    zoi_core::project_trust::content_hash(content)
}

/// Serializes a value and computes its prefixed SHA-512 hash.
///
/// # Errors
///
/// Returns an error if the value cannot be serialized.
fn hash_serializable<T: Serialize>(value: &T) -> Result<String> {
    Ok(hash_bytes(&serde_json::to_vec(value)?))
}

/// Records the evaluated project manifest and its configuration sections.
///
/// # Errors
///
/// Returns an error if the manifest cannot be read or the lockfile cannot be
/// updated.
pub fn record_project_config(
    config: &ProjectConfig,
    manifest_path: &std::path::Path
) -> Result<()> {
    if zoi_core::frozen::is_frozen() {
        return Ok(());
    }

    let manifest = fs::read(manifest_path)?;
    let mut lockfile = read_zoi_lock()?;
    let manifest_hash = hash_bytes(&manifest);
    lockfile.version = "2".to_string();
    lockfile.platform = Some(zoi_core::utils::get_platform()?);
    lockfile.manifest = Some(types::LockManifestV2 {
        path: manifest_path
            .file_name()
            .unwrap_or(manifest_path.as_os_str())
            .to_string_lossy()
            .into_owned(),
        hash: manifest_hash.clone()
    });
    lockfile.project = Some(types::LockProjectV2 {
        manifest_hash,
        tasks_hash: hash_serializable(&config.commands)?,
        environments_hash: hash_serializable(&config.environments)?,
        shell_hash: hash_serializable(&config.shell)?,
        checks_hash: hash_serializable(&config.packages)?,
        local: config.config.local
    });
    lockfile.root_requirements = config
        .pkgs_v2
        .iter()
        .map(|(source, spec)| {
            Ok(types::LockRequirementV2 {
                source: source.clone(),
                declared_by: "packages".to_string(),
                spec: serde_json::to_value(spec)?
            })
        })
        .collect::<Result<Vec<_>>>()?;
    lockfile
        .root_requirements
        .sort_by(|left, right| left.source.cmp(&right.source));
    write_zoi_lock(&mut lockfile)
}

/// Checks that `zoi.lock` was written for the `zoi.lua` at `manifest_path`
/// as it is now, for `zoi install --frozen`.
///
/// A lockfile that records no manifest hash (written before hashes were
/// recorded) is accepted.
///
/// # Errors
///
/// Returns an error if the manifest cannot be read or its hash differs from
/// the one `zoi.lock` recorded.
pub fn ensure_manifest_matches(
    lockfile: &types::ZoiLockV2,
    manifest_path: &std::path::Path
) -> Result<()> {
    let Some(recorded) = &lockfile.manifest else {
        return Ok(());
    };
    let current = hash_bytes(&fs::read(manifest_path)?);
    if current != recorded.hash {
        return Err(anyhow!(
            "{} changed since zoi.lock was written, so --frozen cannot use \
             it. Run a normal 'zoi install' to update zoi.lock, or restore \
             the {} the lockfile was made from.",
            manifest_path.display(),
            recorded.path
        ));
    }
    Ok(())
}

/// Records resolved project imports in `zoi.lock`.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be updated.
pub fn record_imports(
    imports: &std::collections::BTreeMap<String, types::LockImportV2>
) -> Result<()> {
    if zoi_core::frozen::is_frozen() {
        return Ok(());
    }
    let mut lockfile = read_zoi_lock()?;
    lockfile.imports = imports.clone();
    write_zoi_lock(&mut lockfile)
}

/// Reads and parses a lockfile from a specific path.
///
/// # Errors
///
/// Returns an error if an existing lockfile cannot be read or parsed.
fn read_lockfile_from(
    path: &std::path::Path
) -> Result<Option<types::ZoiLockV2>> {
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path)?;
    if content.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&content).map(Some).map_err(|error| {
        anyhow!(
            "Failed to parse {}. It might be corrupted or in an old format. \
             Error: {}",
            path.display(),
            error
        )
    })
}

/// Reads and parses the project's lockfile for this platform: `zoi.lock`, or
/// `zoi.<platform>.lock` when `zoi.lock` was written on another platform.
/// The lockfile is empty when there is none yet.
///
/// # Errors
///
/// Returns an error if the lockfile is malformed, or in frozen mode if the
/// project was never locked for this platform.
pub fn read_zoi_lock() -> Result<types::ZoiLockV2> {
    let path = get_lockfile_path()?;
    if let Some(lockfile) = read_lockfile_from(&path)? {
        return Ok(lockfile);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if zoi_core::frozen::is_frozen() && name != "zoi.lock" {
        return Err(anyhow!(
            "zoi.lock was written on another platform and there is no {name} \
             for this one. Run 'zoi install' without --frozen to create it."
        ));
    }
    Ok(types::ZoiLockV2 {
        version: "2".to_string(),
        ..Default::default()
    })
}

/// Writes the project's lockfile for this platform (see [`read_zoi_lock`]).
///
/// # Errors
///
/// Returns an error if there is an issue writing the lockfile to disk.
pub fn write_zoi_lock(lockfile: &mut types::ZoiLockV2) -> Result<()> {
    if zoi_core::frozen::is_frozen() {
        return Ok(());
    }
    let content = serde_json::to_string_pretty(lockfile)?;
    zoi_core::atomic::write(&get_lockfile_path()?, content, 0o644)
}

/// Represents a package in a frozen lockfile state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenLockPackage {
    /// The package source string.
    pub source: String,
    /// The specific revision or commit.
    pub revision: String,
    /// Whether this was a direct project dependency.
    pub direct: bool,
    /// List of enabled build/install options.
    pub chosen_options: Vec<String>,
    /// List of enabled optional features.
    pub chosen_optionals: Vec<String>,
    /// Declared dependencies for this frozen package.
    pub dependencies: Option<types::DependenciesV2>,
    /// Exact package identifiers selected as dependencies.
    pub resolved_dependencies: Vec<String>,
    /// Optional Git SHA if applicable.
    pub git_sha: Option<String>
}

/// Returns a list of all packages currently recorded in the lockfile.
pub fn locked_packages(lockfile: &types::ZoiLockV2) -> Vec<FrozenLockPackage> {
    let mut packages = Vec::new();

    for detail in lockfile.installed_packages.values() {
        let legacy_source = if let Some(sub_package) = &detail.sub_package {
            format!(
                "#{}@{}/{}:{}@{}",
                detail.registry,
                detail.repo,
                detail.name,
                sub_package,
                detail.version
            )
        } else {
            format!(
                "#{}@{}/{}@{}",
                detail.registry, detail.repo, detail.name, detail.version
            )
        };
        let from_registry =
            !detail.registry.is_empty() && detail.registry != "local";
        let source = match detail.source.as_ref() {
            // Older lockfiles recorded a registry package by the path of its
            // recipe in the local copy of the registry (`kind: local`, an
            // absolute path under the home directory); it is installed from
            // its registry like any other.
            Some(source) if source.kind == "local" && from_registry => {
                legacy_source
            }
            Some(source) if source.kind == "local" => source
                .path
                .clone()
                .filter(|path| !path.is_empty())
                .or_else(|| {
                    (!source.request.is_empty()).then(|| source.request.clone())
                })
                .unwrap_or(legacy_source),
            Some(source) if !source.request.is_empty() => {
                source.request.clone()
            }
            _ => legacy_source
        };
        let git_sha = detail.git_sha.clone().or_else(|| {
            detail
                .source
                .as_ref()
                .and_then(|source| source.revision.clone())
        });
        packages.push(FrozenLockPackage {
            source,
            revision: detail.revision.clone(),
            direct: detail.why == "direct",
            chosen_options: detail.chosen_options.clone(),
            chosen_optionals: detail.chosen_optionals.clone(),
            dependencies: detail.dependencies.clone(),
            resolved_dependencies: detail.resolved_dependencies.clone(),
            git_sha
        });
    }

    packages.sort_by(|left, right| left.source.cmp(&right.source));
    packages
}

/// Returns a list of all package source strings from the lockfile.
pub fn sources_from_lock(lockfile: &types::ZoiLockV2) -> Vec<String> {
    locked_packages(lockfile)
        .into_iter()
        .map(|entry| entry.source)
        .collect()
}
