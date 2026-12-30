//! Local package management and store interaction.
//!
//! This module provides functions for interacting with the local package store,
//! listing installed packages, and managing package manifests and dependencies.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use sha2::{Digest as _, Sha256};
use walkdir::WalkDir;
use zoi_core::types::{self, InstallManifest, Scope};
use zoi_core::utils::FileStamp;
use zoi_core::{config, utils};

use crate::resolve::{PackageRequest, get_db_root};

/// Returns the base directory of the package store for a given scope.
///
/// # Errors
///
/// Returns an error if the store base directory cannot be determined.
pub fn get_store_base_dir(scope: Scope) -> Result<PathBuf> {
    utils::get_store_base_dir(scope)
}

/// Returns the directory for a specific package in the store.
///
/// # Errors
///
/// Returns an error if the package directory path cannot be constructed.
pub fn get_package_dir(
    scope: Scope,
    registry_handle: &str,
    repo_path: &str,
    package_name: &str
) -> Result<PathBuf> {
    let base_dir = get_store_base_dir(scope)?;
    utils::validate_path_component(package_name)?;
    let package_id =
        utils::generate_package_id(registry_handle, repo_path, package_name);
    let package_dir_name =
        utils::get_package_dir_name(&package_id, package_name);
    utils::safe_join(&base_dir, Path::new(&package_dir_name))
}

/// Returns the directory for a specific version of a package in the store.
///
/// # Errors
///
/// Returns an error if the package version directory path cannot be
/// constructed.
pub fn get_package_version_dir(
    scope: Scope,
    registry_handle: &str,
    repo_path: &str,
    package_name: &str,
    version: &str
) -> Result<PathBuf> {
    let package_dir =
        get_package_dir(scope, registry_handle, repo_path, package_name)?;
    utils::safe_join(&package_dir, Path::new(version))
}

use rayon::prelude::*;

/// Returns the store manifest filename for a (sub-)package.
///
/// Store manifests are machine-generated install records, so they use JSON:
/// `manifest.json` (or `manifest-{sub}.json` for split packages).
#[must_use]
pub fn manifest_filename(sub_package: Option<&str>) -> String {
    if let Some(sub) = sub_package {
        format!("manifest-{sub}.json")
    } else {
        "manifest.json".to_string()
    }
}

/// The file in a package's version directory that keeps what its archive has
/// besides the package's files, for deltas: beside the manifest of the same
/// (sub-)package.
#[must_use]
pub fn archive_record_filename(sub_package: Option<&str>) -> String {
    sub_package.map_or_else(
        || "archive-record.tar.zst".to_string(),
        |sub| format!("archive-record-{sub}.tar.zst")
    )
}

/// Reads a store manifest.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not a manifest.
pub fn read_store_manifest(path: &Path) -> Result<InstallManifest> {
    let content = fs::read_to_string(path)?;
    serde_json::from_str(&content).map_err(|e| {
        anyhow!("Failed to parse store manifest '{}': {e}", path.display())
    })
}

/// Parsed manifests by path, each reused only while its file is unchanged.
type ManifestCache = utils::FileCache<Arc<InstallManifest>>;

/// How many [`KeptManifests`] there are, and what is kept for them.
static KEPT_MANIFESTS: Mutex<(usize, Option<Arc<Kept>>)> =
    Mutex::new((0, None));

/// What is kept in memory of the stores.
#[derive(Default)]
struct Kept {
    /// The parsed manifests.
    manifests: ManifestCache,
    /// The paths of the installed manifests in each package directory.
    listings: Mutex<HashMap<PathBuf, Arc<Listing>>>,
    /// The package directories of each store.
    stores: utils::FileCache<Arc<StoreNames>>
}

/// The installed manifests of one package directory, and what tells that they
/// are still the same.
struct Listing {
    /// The directories they were found in, as they were before that. Whatever
    /// adds, replaces or removes a version, a manifest or the `latest` link
    /// changes one of them.
    dirs: Vec<(PathBuf, Option<FileStamp>)>,
    /// When they were looked for.
    read_at: std::time::SystemTime,
    /// The manifests ([`installed_manifest_paths`]).
    paths: Vec<PathBuf>
}

impl Listing {
    /// Reads the package directory `package_dir`.
    fn read(package_dir: &Path) -> Self {
        let read_at = std::time::SystemTime::now();
        let dirs = std::iter::once(package_dir.to_path_buf())
            .chain(version_dirs_newest_first(package_dir))
            .map(|dir| {
                let stamp = FileStamp::of(&dir);
                (dir, stamp)
            })
            .collect();
        Self {
            dirs,
            read_at,
            paths: installed_manifest_paths(package_dir)
        }
    }

    /// Whether the directories are as they were, and any change since then
    /// would have shown.
    fn is_current(&self) -> bool {
        // Without any, what the lockfile says counts.
        !self.paths.is_empty()
            && self.dirs.iter().all(|(dir, before)| {
                before.is_some_and(|stamp| {
                    stamp.settled_before(self.read_at)
                        && FileStamp::of(dir) == Some(stamp)
                })
            })
    }
}

/// The name of the package whose directory in the store is called
/// `file_name` (`<id>-<name>`).
fn store_dir_name(file_name: &str) -> Option<&str> {
    let (id, name) = file_name.split_once('-')?;
    (id.len() == 32).then_some(name)
}

/// The package directories of a store, by the lower-case name of the package.
type StoreNames = HashMap<String, Vec<PathBuf>>;

/// Reads the names in the store at `store_root`.
///
/// # Errors
///
/// Returns an error if it cannot be read.
fn read_store_names(store_root: &Path) -> Result<StoreNames> {
    let mut names = StoreNames::new();
    for entry in fs::read_dir(store_root)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str().and_then(store_dir_name)
        {
            names
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(entry.path());
        }
    }
    Ok(names)
}

/// What is kept now, if anything is (see [`keep_manifests`]).
fn kept() -> Option<Arc<Kept>> {
    KEPT_MANIFESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .1
        .clone()
}

/// [`installed_manifest_paths`], from memory when they are kept there and the
/// directories are unchanged.
fn listed_manifest_paths(package_dir: &Path) -> Vec<PathBuf> {
    let Some(kept) = kept() else {
        return installed_manifest_paths(package_dir);
    };
    let listings =
        || kept.listings.lock().unwrap_or_else(PoisonError::into_inner);
    let known = listings().get(package_dir).cloned();
    if let Some(known) = known.filter(|known| known.is_current()) {
        return known.paths.clone();
    }
    let listing = Arc::new(Listing::read(package_dir));
    listings().insert(package_dir.to_path_buf(), Arc::clone(&listing));
    listing.paths.clone()
}

/// While one of these exists, the lists of installed packages keep the
/// manifests they parse in memory (see [`keep_manifests`]).
#[derive(Debug)]
#[must_use = "manifests are only kept while this is held"]
pub struct KeptManifests(());

impl Drop for KeptManifests {
    fn drop(&mut self) {
        let mut kept = KEPT_MANIFESTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        kept.0 = kept.0.saturating_sub(1);
        if kept.0 == 0 {
            kept.1 = None;
        }
    }
}

/// Keeps parsed manifests in memory until the result is dropped, for a
/// command that lists the installed packages several times: with their file
/// lists, parsing them is most of the work.
///
/// Every list still looks at the store, each package directory and each
/// manifest file, and reads again those that changed, whoever changed them.
/// Nothing is kept outside
/// such a command, so a long-running process does not hold the file lists of
/// the whole system.
pub fn keep_manifests() -> KeptManifests {
    let mut kept = KEPT_MANIFESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    kept.0 += 1;
    if kept.1.is_none() {
        kept.1 = Some(Arc::default());
    }
    KeptManifests(())
}

/// [`read_store_manifest`], from memory when it is kept there and the file
/// is unchanged (see [`keep_manifests`]).
///
/// # Errors
///
/// Returns an error if the file cannot be read or parsed.
fn read_listed_manifest(path: &Path) -> Result<Arc<InstallManifest>> {
    match kept() {
        Some(kept) => kept
            .manifests
            .get_or_load(path, || read_store_manifest(path).map(Arc::new)),
        None => read_store_manifest(path).map(Arc::new)
    }
}

/// Locates a store manifest inside a version directory.
#[must_use]
pub fn find_store_manifest(
    version_dir: &Path,
    sub_package: Option<&str>
) -> Option<PathBuf> {
    let path = version_dir.join(manifest_filename(sub_package));
    path.exists().then_some(path)
}

/// What is in the directory `dir`; nothing when it does not exist.
///
/// # Errors
///
/// Returns an error naming the directory if it cannot be read.
fn read_dir_entries(dir: &Path) -> Result<Vec<fs::DirEntry>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        entries => entries.and_then(Iterator::collect)
    };
    entries.map_err(|e| anyhow!("Could not read {}: {e}", dir.display()))
}

/// Lists store manifest paths inside a `latest/` directory.
///
/// # Errors
///
/// Returns an error if the directory exists but cannot be read.
fn manifest_paths_in_latest(latest: &Path) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = read_dir_entries(latest)?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| is_store_manifest(path))
        .collect();
    paths.sort();
    Ok(paths)
}

/// Whether the file name of `path` is that of a store manifest.
#[must_use]
pub fn is_store_manifest(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("manifest"))
        && path.extension().is_some_and(|ext| ext == "json")
}

/// The sub-package a store manifest file name records: `Some(sub)` for
/// `manifest-{sub}.json`, `None` for the package's own
/// `manifest.json` and for files that are not manifests.
fn manifest_file_sub(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    stem.strip_prefix("manifest-")
        .filter(|sub| !sub.is_empty())
        .map(ToString::to_string)
}

/// The version directories of a package directory, newest build first; none
/// when it cannot be read.
pub(crate) fn version_dirs_newest_first(package_dir: &Path) -> Vec<PathBuf> {
    read_version_dirs(package_dir).unwrap_or_default()
}

/// The version directories of a package directory, newest build first.
///
/// # Errors
///
/// Returns an error if the directory exists but cannot be read.
fn read_version_dirs(package_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in read_dir_entries(package_dir)? {
        let name = entry.file_name().to_string_lossy().to_string();
        // Links are not followed.
        let is_dir = entry.file_type()?.is_dir();
        if is_dir
            && name != "latest"
            && name != "dependents"
            && !name.starts_with('.')
        {
            dirs.push((name, entry.path()));
        }
    }
    let full = |name: &str| {
        let (epoch, rest) = zoi_core::version::split_epoch(name);
        let (version, revision) = zoi_core::version::split_revision(rest);
        (
            epoch,
            version.to_string(),
            revision.unwrap_or("1").to_string()
        )
    };
    dirs.sort_by(|(a, _), (b, _)| {
        let (ea, va, ra) = full(a);
        let (eb, vb, rb) = full(b);
        zoi_core::version::FullVersion::new(eb, &vb, &rb)
            .cmp(&zoi_core::version::FullVersion::new(ea, &va, &ra))
    });
    Ok(dirs.into_iter().map(|(_, path)| path).collect())
}

/// The manifests of what is installed from one package directory.
///
/// A package's install is the version `latest` points at. A split
/// package's sub-packages can be at different versions, though (one was
/// reinstalled from a newer recipe, the other was not), and `latest` follows
/// the last one written: a sub-package whose manifest is not under `latest`
/// is installed at the newest version directory that holds its manifest.
/// Uninstalling a sub-package removes its manifest from every version, so
/// only installed sub-packages are found there; a whole package's
/// `manifest.json` is only ever read from `latest`, as older builds kept
/// for a rollback are not installed.
///
/// The exception is a package of which `latest` leads nowhere and no
/// sub-package is installed: then it is the build the lockfile records. Zoi
/// 1.38 left that behind when it installed sub-packages over a package in one
/// piece and removed them again because its update failed.
///
/// A directory that cannot be read counts as empty: see [`check_manifests`]
/// for a caller that must not miss a package.
#[must_use]
pub fn installed_manifest_paths(package_dir: &Path) -> Vec<PathBuf> {
    find_installed_manifests(package_dir, |read| Ok(read.unwrap_or_default()))
        .unwrap_or_default()
}

/// [`installed_manifest_paths`], with `checked` deciding what becomes of a
/// directory that cannot be read.
///
/// # Errors
///
/// Returns the error of `checked`.
fn find_installed_manifests(
    package_dir: &Path,
    checked: impl Fn(Result<Vec<PathBuf>>) -> Result<Vec<PathBuf>>
) -> Result<Vec<PathBuf>> {
    let latest = package_dir.join("latest");
    let mut paths = checked(manifest_paths_in_latest(&latest))?;
    let mut seen: std::collections::HashSet<String> = paths
        .iter()
        .filter_map(|path| manifest_file_sub(path))
        .collect();
    let latest_target = fs::canonicalize(&latest).ok();
    let dirs = checked(read_version_dirs(package_dir))?;
    for dir in &dirs {
        if latest_target.is_some()
            && fs::canonicalize(dir).ok() == latest_target
        {
            continue;
        }
        for path in checked(manifest_paths_in_latest(dir))? {
            if let Some(sub) = manifest_file_sub(&path)
                && seen.insert(sub)
            {
                paths.push(path);
            }
        }
    }
    if paths.is_empty() && latest_target.is_none() {
        paths.extend(
            dirs.iter()
                .filter_map(|dir| find_store_manifest(dir, None))
                .find(|path| {
                    read_store_manifest(path).is_ok_and(|manifest| {
                        zoi_core::recorder::is_recorded(&manifest)
                            .unwrap_or(false)
                    })
                })
        );
    }
    Ok(paths)
}

/// Returns a list of all installed packages across all scopes.
///
/// # Errors
///
/// Returns an error if the store cannot be accessed or manifests cannot be
/// read.
pub fn get_installed_packages() -> Result<Vec<InstallManifest>> {
    Ok(installed_manifests()?
        .into_iter()
        .map(Arc::unwrap_or_clone)
        .collect())
}

/// [`get_installed_packages`], sharing the manifests that are kept in memory
/// (see [`keep_manifests`]) instead of copying each with its file list.
///
/// # Errors
///
/// Returns an error in the cases named there.
pub fn installed_manifests() -> Result<Vec<Arc<InstallManifest>>> {
    let scopes = [Scope::User, Scope::System, Scope::Project];

    let installed: Vec<Arc<InstallManifest>> = scopes
        .into_par_iter()
        .map(|scope| {
            let mut dirs = Vec::new();
            if let Ok(store_root) = get_store_base_dir(scope)
                && store_root.exists()
                && let Ok(entries) = fs::read_dir(store_root)
            {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path);
                    }
                }
            }
            // Manifests are read in parallel: with their file lists they
            // are most of the work.
            dirs.into_par_iter()
                .flat_map_iter(|dir| {
                    listed_manifest_paths(&dir).into_iter().filter_map(
                        |manifest_path| {
                            read_listed_manifest(&manifest_path).ok()
                        }
                    )
                })
                .collect::<Vec<_>>()
        })
        .flatten()
        .collect();

    let mut sorted_installed = installed;
    sorted_installed.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(sorted_installed)
}

/// Makes sure that every installed manifest can be read, for a caller that
/// must not miss one: [`get_installed_packages`] leaves out those that
/// cannot, and packages whose directory cannot be read.
///
/// # Errors
///
/// Returns an error naming the first manifest or directory that cannot be
/// read.
pub fn check_manifests() -> Result<()> {
    for scope in [Scope::User, Scope::System, Scope::Project] {
        let Ok(store_root) = get_store_base_dir(scope) else {
            continue;
        };
        for entry in read_dir_entries(&store_root)? {
            let dir = entry.path();
            let metadata = fs::metadata(&dir);
            // A link that leads nowhere is no package.
            if metadata
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            let is_dir = metadata
                .map_err(|e| anyhow!("Could not read {}: {e}", dir.display()))?
                .is_dir();
            if !is_dir {
                continue;
            }
            for path in find_installed_manifests(&dir, |read| read)? {
                read_listed_manifest(&path)?;
            }
        }
    }
    Ok(())
}

/// Represents an installed package with basic metadata.
#[derive(Debug)]
pub struct InstalledPackage {
    /// The name of the package.
    pub name: String,
    /// The sub-package name, if any.
    pub sub_package: Option<String>,
    /// The installed version.
    pub version: String,
    /// The repository the package was installed from.
    pub repo: String,
    /// The type of package.
    pub package_type: zoi_core::types::PackageType
}

/// Returns a list of all installed packages with their basic metadata.
///
/// # Errors
///
/// Returns an error if installed packages cannot be retrieved.
pub fn get_installed_packages_with_type() -> Result<Vec<InstalledPackage>> {
    // From the installed-packages index when it can be used: these fields
    // need no manifest read at all.
    let mut indexed = Some(Vec::new());
    for scope in [Scope::User, Scope::System, Scope::Project] {
        let Ok(store_root) = get_store_base_dir(scope) else {
            continue;
        };
        if !store_root.exists() {
            continue;
        }
        if let (Some(all), Some(found)) = (
            indexed.as_mut(),
            crate::installed_index::lookup(&store_root, &|_| true)
        ) {
            all.extend(found);
        } else {
            indexed = None;
            break;
        }
    }
    if let Some(indexed) = indexed {
        let mut packages: Vec<InstalledPackage> = indexed
            .into_iter()
            .map(|p| InstalledPackage {
                name: p.name,
                sub_package: p.sub_package,
                version: p.version,
                repo: p.repo,
                package_type: p.package_type
            })
            .collect();
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        return Ok(packages);
    }
    let manifests = get_installed_packages()?;
    Ok(manifests
        .into_iter()
        .map(|m| InstalledPackage {
            name: m.name,
            sub_package: m.sub_package,
            version: m.version,
            repo: m.repo,
            package_type: m.package_type
        })
        .collect())
}

/// The directories in the store of `scope` of the packages named `name`, in
/// whatever case, from any registry and repository.
///
/// # Errors
///
/// Returns an error if the store cannot be read.
fn package_dirs_named(scope: Scope, name: &str) -> Result<Vec<PathBuf>> {
    if utils::has_no_place(scope) {
        return Ok(Vec::new());
    }
    let store_root = get_store_base_dir(scope)?;
    if !store_root.exists() {
        return Ok(Vec::new());
    }
    // While packages are installed or removed, the names would be read for
    // one lookup.
    let is_settled = || {
        FileStamp::of(&store_root).is_some_and(|stamp| {
            stamp.settled_before(std::time::SystemTime::now())
        })
    };
    let mut dirs = if let Some(kept) = kept().filter(|_| is_settled()) {
        kept.stores
            .get_or_load(&store_root, || {
                read_store_names(&store_root).map(Arc::new)
            })?
            .get(&name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    } else {
        let mut dirs = Vec::new();
        for entry in fs::read_dir(&store_root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .and_then(store_dir_name)
                .is_some_and(|found| found.eq_ignore_ascii_case(name))
            {
                dirs.push(entry.path());
            }
        }
        dirs
    };
    dirs.retain(|dir| dir.is_dir());
    Ok(dirs)
}

/// The manifests of what is installed from the package directory
/// `package_dir`, of those sub-packages that `wanted` accepts. One that cannot
/// be read is left out with a warning: it must not make every lookup in its
/// scope (install, uninstall, list, rollback) fail.
fn installed_from_dir(
    package_dir: &Path,
    wanted: impl Fn(Option<&str>) -> bool
) -> Vec<Arc<InstallManifest>> {
    listed_manifest_paths(package_dir)
        .into_iter()
        .filter(|path| wanted(manifest_file_sub(path).as_deref()))
        .filter_map(|path| match read_listed_manifest(&path) {
            Ok(manifest) => Some(manifest),
            Err(e) => {
                eprintln!(
                    "{} skipping unreadable install manifest {}: {e}",
                    "Warning:".yellow(),
                    path.display()
                );
                None
            }
        })
        .collect()
}

/// What is installed in `scope` of the package `name` of `repo` from the
/// registry `handle`: it, or its sub-packages.
///
/// # Errors
///
/// Returns an error if the names cannot be those of a package.
pub fn installed_of_package(
    scope: Scope,
    handle: &str,
    repo: &str,
    name: &str
) -> Result<Vec<Arc<InstallManifest>>> {
    let dir = get_package_dir(scope, handle, repo, name)?;
    Ok(installed_from_dir(&dir, |_| true))
}

/// Checks if a package is installed in a given scope and returns its manifest
/// if found.
///
/// `repo` (such as `core` or the nested `core/python`) tells apart packages
/// of the same name from different repositories; `None` matches any.
///
/// # Errors
///
/// Returns an error if the store cannot be accessed or manifests cannot be
/// read.
pub fn is_package_installed(
    package_name: &str,
    repo: Option<&str>,
    sub_package_name: Option<&str>,
    scope: Scope
) -> Result<Option<InstallManifest>> {
    // Only the package's own directories (`<id>-<name>`) are looked at.
    for dir in package_dirs_named(scope, package_name)? {
        let found = installed_from_dir(&dir, |sub| sub == sub_package_name)
            .into_iter()
            .find(|manifest| {
                manifest.name == package_name
                    && manifest.sub_package.as_deref() == sub_package_name
                    && repo.is_none_or(|repo| {
                        manifest.repo.eq_ignore_ascii_case(repo)
                    })
            });
        if let Some(manifest) = found {
            return Ok(Some(Arc::unwrap_or_clone(manifest)));
        }
    }
    Ok(None)
}

/// Returns all installed manifests in a specific scope.
///
/// # Errors
///
/// Returns an error if the store cannot be accessed or manifests cannot be
/// read.
pub fn get_installed_manifests_in_scope(
    scope: Scope
) -> Result<Vec<InstallManifest>> {
    Ok(installed_in_scope(scope)?
        .into_iter()
        .map(Arc::unwrap_or_clone)
        .collect())
}

/// [`get_installed_manifests_in_scope`], sharing the manifests that are kept
/// in memory (see [`keep_manifests`]) instead of copying each with its file
/// list.
///
/// # Errors
///
/// Returns an error if the store cannot be read.
pub fn installed_in_scope(scope: Scope) -> Result<Vec<Arc<InstallManifest>>> {
    if utils::has_no_place(scope) {
        return Ok(Vec::new());
    }
    let store_root = get_store_base_dir(scope)?;
    if !store_root.exists() {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(store_root)? {
        let path = entry?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    // Manifests are read in parallel: with their file lists they are most
    // of the work.
    Ok(dirs
        .into_par_iter()
        .flat_map_iter(|dir| installed_from_dir(&dir, |_| true))
        .collect())
}

/// Finds installed manifests matching a package request in a specific scope.
///
/// Name, repo, and registry handle comparisons are case-insensitive because
/// source strings are normalized to lowercase during parsing while manifests
/// store the original casing from package metadata.
///
/// # Errors
///
/// Returns an error if installed manifests cannot be retrieved.
pub fn find_installed_manifests_matching(
    request: &PackageRequest,
    scope: Scope
) -> Result<Vec<InstallManifest>> {
    let matches = |manifest: &InstallManifest| {
        manifest.name.eq_ignore_ascii_case(&request.name)
            && manifest.sub_package == request.sub_package
            && request.handle.as_ref().is_none_or(|handle| {
                manifest.registry_handle.eq_ignore_ascii_case(handle)
            })
            && request
                .repo
                .as_ref()
                .is_none_or(|repo| manifest.repo.eq_ignore_ascii_case(repo))
            && request.version_spec.as_ref().is_none_or(|version| {
                manifest.version == *version
                    || manifest.store_version() == *version
            })
    };
    let matching = |dir: &Path| -> Vec<InstallManifest> {
        let sub = request.sub_package.as_deref();
        installed_from_dir(dir, |file_sub| file_sub == sub)
            .into_iter()
            .filter(|manifest| matches(manifest))
            .map(Arc::unwrap_or_clone)
            .collect()
    };
    // The one directory a package can be in, when all of its name is given.
    if let (Some(handle), Some(repo)) = (&request.handle, &request.repo)
        && let Ok(dir) = get_package_dir(scope, handle, repo, &request.name)
    {
        let found = matching(&dir);
        if !found.is_empty() {
            return Ok(found);
        }
    }
    // Else those of packages with that name (`<id>-<name>`).
    Ok(package_dirs_named(scope, &request.name)?
        .iter()
        .flat_map(|dir| matching(dir))
        .collect())
}

/// Whether `a` and `b` are the same (sub-)package from two registries, in one
/// scope. Both have the same files, so only one of them can be installed.
#[must_use]
pub fn is_from_another_registry(
    a: &InstallManifest,
    b: &InstallManifest
) -> bool {
    a.scope == b.scope
        && a.sub_package == b.sub_package
        && a.name.eq_ignore_ascii_case(&b.name)
        && a.repo.eq_ignore_ascii_case(&b.repo)
        && !a.registry_handle.eq_ignore_ascii_case(&b.registry_handle)
}

/// The installed builds of the package `name` of `repo` (or its sub-package)
/// in `scope`, whatever registry they are from: more than one only where a
/// Zoi before 1.44 installed one from another registry over it. The one from
/// `registry_handle` comes first.
///
/// # Errors
///
/// Returns an error if installed manifests cannot be retrieved.
pub fn installed_from_any_registry(
    name: &str,
    repo: &str,
    sub_package: Option<&str>,
    scope: Scope,
    registry_handle: &str
) -> Result<Vec<InstallManifest>> {
    let request = PackageRequest {
        handle: None,
        repo: Some(repo.to_string()),
        name: name.to_string(),
        sub_package: sub_package.map(ToString::to_string),
        version_spec: None
    };
    let mut found = find_installed_manifests_matching(&request, scope)?;
    found.sort_by_key(|m| {
        !m.registry_handle.eq_ignore_ascii_case(registry_handle)
    });
    Ok(found)
}

/// The installed packages that meet a dependency on `request`: those it names
/// (see [`find_installed_manifests_matching`]) or, when it names a sub-package
/// that is not installed, the package installed in one piece, from before it
/// was split. That one has the files of all of them, except what is only new
/// since: its build does not say, so it counts as having that too. A
/// dependency that needs such a file has to ask for the version it came with.
///
/// # Errors
///
/// Returns an error if installed manifests cannot be retrieved.
pub fn find_installed_meeting(
    request: &PackageRequest,
    scope: Scope
) -> Result<Vec<InstallManifest>> {
    let found = find_installed_manifests_matching(request, scope)?;
    let is_piece = request
        .sub_package
        .as_deref()
        .is_some_and(|sub| sub != zoi_core::types::DEBUG_SUB_PACKAGE);
    if !found.is_empty() || !is_piece {
        return Ok(found);
    }
    let whole = PackageRequest {
        sub_package: None,
        ..request.clone()
    };
    find_installed_manifests_matching(&whole, scope)
}

/// Formats a package source string from its components.
pub fn package_source_string(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub_package: Option<&str>,
    version: &str
) -> String {
    let registry_handle = registry_handle.trim();
    let repo = repo.trim();
    let name = name.trim();
    let version = version.trim();

    if let Some(sub_package) = sub_package {
        format!(
            "#{}@{}/{}:{}@{}",
            registry_handle,
            repo,
            name,
            sub_package.trim(),
            version
        )
    } else {
        format!("#{registry_handle}@{repo}/{name}@{version}")
    }
}

/// Returns the source string for an installed manifest.
pub fn installed_manifest_source(manifest: &InstallManifest) -> String {
    package_source_string(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref(),
        &manifest.version
    )
}

/// Returns all available packages from a list of repositories.
///
/// # Errors
///
/// Returns an error if the database root cannot be determined or if package
/// files cannot be parsed.
pub fn get_packages_from_repos(
    repos: &[String]
) -> Result<Vec<zoi_core::types::Package>> {
    let db_root = get_db_root()?;
    if !db_root.exists() {
        return Err(anyhow::anyhow!(
            "Package database not found. Please run 'zoi sync' first."
        ));
    }

    let mut available = Vec::new();

    for repo_name in repos {
        let repo_path = db_root.join(repo_name);
        if !repo_path.exists() {
            continue;
        }
        for entry in WalkDir::new(repo_path).into_iter().filter_map(Result::ok)
        {
            if !entry.file_type().is_dir() {
                continue;
            }

            let pkg_name = entry.file_name().to_string_lossy();
            let pkg_file_path =
                entry.path().join(format!("{pkg_name}.pkg.lua"));

            if pkg_file_path.is_file() {
                let pkg_file_path_str =
                    pkg_file_path.to_str().ok_or_else(|| {
                        anyhow::anyhow!(
                            "Package path contains invalid UTF-8: {}",
                            pkg_file_path.display()
                        )
                    })?;
                let mut pkg: zoi_core::types::Package =
                    zoi_lua::parser::parse_lua_package(
                        pkg_file_path_str,
                        None,
                        None,
                        true
                    )?;

                if let Ok(repo_subpath) = entry.path().strip_prefix(&db_root) {
                    let mut repo_path = zoi_core::utils::with_forward_slashes(
                        &repo_subpath.to_string_lossy()
                    );
                    let pkg_name_suffix = format!("/{}", pkg.name);
                    if repo_path.ends_with(&pkg_name_suffix) {
                        repo_path = repo_path
                            [..repo_path.len() - pkg_name_suffix.len()]
                            .to_string();
                    } else if repo_path == pkg.name {
                        repo_path = String::new();
                    }
                    pkg.repo = repo_path;
                }

                available.push(pkg);
            }
        }
    }

    available.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(available)
}

/// Returns all available packages in the default registry.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or available packages
/// cannot be retrieved.
pub fn get_all_available_packages() -> Result<Vec<zoi_core::types::Package>> {
    let config = config::read_config()?;
    if let Some(handle) = config
        .default_registry
        .as_ref()
        .map(|r| &r.handle)
        .filter(|h| !h.is_empty())
    {
        let repos_with_handle: Vec<String> = config
            .repos
            .iter()
            .map(|repo| format!("{handle}/{repo}"))
            .collect();
        get_packages_from_repos(&repos_with_handle)
    } else {
        Ok(Vec::new())
    }
}

/// The name of the file that records `dependent_id`: the ID in hex, or its
/// hash when that is longer than a file name can be. The file then holds the
/// ID (see [`read_dependent`]).
fn dependent_file_name(dependent_id: &str) -> String {
    let name = hex::encode(dependent_id);
    if name.len() <= 255 {
        return name;
    }
    format!("sha256-{}", hex::encode(Sha256::digest(dependent_id)))
}

/// The dependent ID the file at `path`, in a package's `dependents`
/// directory, records. `None` when it is not such a file.
pub fn read_dependent(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with("sha256-") {
        return fs::read_to_string(path).ok().filter(|id| !id.is_empty());
    }
    String::from_utf8(hex::decode(name).ok()?).ok()
}

/// Adds a dependent ID to a package's dependents list.
///
/// # Errors
///
/// Returns an error if the dependent file cannot be written.
pub fn add_dependent(package_dir: &Path, dependent_id: &str) -> Result<()> {
    let dependents_dir = package_dir.join("dependents");
    fs::create_dir_all(&dependents_dir)?;
    let name = dependent_file_name(dependent_id);
    let content = if name.starts_with("sha256-") {
        dependent_id
    } else {
        ""
    };
    fs::write(dependents_dir.join(name), content)?;
    Ok(())
}

/// Removes a dependent ID from a package's dependents list.
///
/// Dependent IDs have been recorded in several shapes over time:
/// `#handle@repo/name@version` (install graph), `#handle@repo/name:sub@version`
/// (lockfile / source strings) and the legacy unversioned
/// `#handle@repo/name`. Besides the exact ID, this also removes recorded
/// entries that refer to the same parent in another shape:
///
/// - the package base (`#handle@repo/name`) must match (case-insensitive);
/// - versions must match when both IDs carry one; a recorded ID without a
///   version matches any version;
/// - sub-packages must match when both IDs carry one; a recorded ID without a
///   sub-package (the install-graph shape, which drops it) matches any
///   sub-package of the same parent. A recorded `:sub` entry is not removed by
///   an ID without a sub-package, so removing `name` never drops the link held
///   by `name:sub`.
///
/// # Errors
///
/// Returns an error if the dependent file cannot be removed.
pub fn remove_dependent(package_dir: &Path, dependent_id: &str) -> Result<()> {
    let dependents_dir = package_dir.join("dependents");
    if !dependents_dir.exists() {
        return Ok(());
    }
    let dependent_file = dependents_dir.join(dependent_file_name(dependent_id));
    if dependent_file.exists() {
        fs::remove_file(dependent_file)?;
    }

    let given = parse_dependent_id(dependent_id);
    for entry in fs::read_dir(&dependents_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(recorded) = read_dependent(&path) else {
            continue;
        };
        if dependent_ids_match(&given, &parse_dependent_id(&recorded)) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Components of a dependent ID such as `#handle@repo/name:sub@version`.
#[derive(Debug)]
struct DependentIdParts<'a> {
    /// Everything up to and including the package name
    /// (`#handle@repo/name`).
    base: String,
    /// Sub-package named by the ID, if any.
    sub_package: Option<&'a str>,
    /// Version named by the ID, if any.
    version: Option<&'a str>
}

/// Splits a dependent ID into its base, sub-package and version.
fn parse_dependent_id(id: &str) -> DependentIdParts<'_> {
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
    DependentIdParts {
        base: format!("{prefix}{name}"),
        sub_package,
        version
    }
}

/// Returns whether a recorded dependent ID refers to the same parent as the
/// ID being removed. See [`remove_dependent`] for the rules.
fn dependent_ids_match(
    given: &DependentIdParts<'_>,
    recorded: &DependentIdParts<'_>
) -> bool {
    if !given.base.eq_ignore_ascii_case(&recorded.base) {
        return false;
    }
    if let (Some(a), Some(b)) = (given.version, recorded.version)
        && a != b
    {
        return false;
    }
    match (given.sub_package, recorded.sub_package) {
        (Some(a), Some(b)) => a == b,
        (None, Some(_)) => false,
        (_, None) => true
    }
}

/// Whether the package a dependent ID (`#handle@repo/name[:sub]@version`)
/// names is installed in `scope`, the scope of the package it depends on:
/// installs link a package's dependencies within its own scope only. (A
/// project-scope package is only visible from its project, so looking at
/// other scopes could take a project's link for a stale one.)
///
/// An install that failed part-way can leave a dependent link to a package
/// that was never installed; such a link must not keep its dependency from
/// being uninstalled. An ID of another shape is taken to be installed.
pub fn dependent_is_installed(id: &str, scope: Scope) -> bool {
    let parts = parse_dependent_id(id);
    let Some((_, repo_and_name)) = parts
        .base
        .strip_prefix('#')
        .and_then(|rest| rest.split_once('@'))
    else {
        return true;
    };
    let Some((repo, name)) = repo_and_name.rsplit_once('/') else {
        return true;
    };
    let request = PackageRequest {
        handle: None,
        repo: Some(repo.trim_start_matches('@').to_lowercase()),
        name: name.to_lowercase(),
        sub_package: parts.sub_package.map(ToString::to_string),
        version_spec: None
    };
    find_installed_manifests_matching(&request, scope)
        .map_or(true, |found| !found.is_empty())
}

/// Returns a list of all dependent IDs for a package.
///
/// # Errors
///
/// Returns an error if the dependents directory cannot be read.
pub fn get_dependents(package_dir: &Path) -> Result<Vec<String>> {
    let dependents_dir = package_dir.join("dependents");
    let mut dependents = Vec::new();
    if dependents_dir.exists() {
        for entry in fs::read_dir(dependents_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file()
                && let Some(dependent_id) = read_dependent(&path)
            {
                dependents.push(dependent_id);
            }
        }
    }
    Ok(dependents)
}

/// Writes `contents` to `path` atomically.
///
/// The data is written to a temporary file in the same directory, flushed to
/// disk, and then renamed over `path`, so readers either see the old file or
/// the complete new one - never a truncated file left behind by a crash or a
/// full disk.
///
/// # Errors
///
/// Returns an error if the temporary file cannot be written or renamed.
pub fn write_file_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| anyhow!("Invalid file path: {}", path.display()))?
        .to_string_lossy();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let tmp_path =
        parent.join(format!(".{file_name}.tmp-{}-{nanos}", std::process::id()));

    let result = write_and_rename(&tmp_path, path, contents);
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

/// Writes `contents` to `tmp_path`, syncs it, and renames it over `path`.
fn write_and_rename(
    tmp_path: &Path,
    path: &Path,
    contents: &[u8]
) -> Result<()> {
    use std::io::Write;

    let mut file = fs::File::create(tmp_path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp_path, path)?;
    Ok(())
}

/// Writes an installation manifest to the store and updates the 'latest'
/// symlink.
///
/// # Errors
///
/// Returns an error if the manifest cannot be serialized or written.
pub fn write_manifest(manifest: &InstallManifest) -> Result<()> {
    save_manifest(manifest, true)
}

/// Writes an installation manifest to the store, and with `activate` points
/// the 'latest' symlink at its version.
///
/// # Errors
///
/// Returns an error if the manifest cannot be serialized or written.
fn save_manifest(manifest: &InstallManifest, activate: bool) -> Result<()> {
    let version_dir = get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )?;
    fs::create_dir_all(&version_dir)?;

    let manifest_path =
        version_dir.join(manifest_filename(manifest.sub_package.as_deref()));

    let content = serde_json::to_string_pretty(&manifest)?;
    write_file_atomic(&manifest_path, content.as_bytes())?;

    let package_dir = get_package_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )?;
    if activate {
        zoi_core::utils::link_latest(&package_dir, &manifest.store_version())?;
    }

    // The installed-packages index is updated in the same step, so the
    // next lookup need not read the directory again.
    crate::installed_index::refresh(
        &get_store_base_dir(manifest.scope)?,
        &package_dir
    );

    Ok(())
}

/// Tells the installed-packages index that the manifests in `package_dir`
/// changed (a sub-package or the package was uninstalled), so the next
/// lookup reads the directory again. The index would notice anyway; this
/// spares it the check.
pub fn forget_installed(package_dir: &Path) {
    crate::installed_index::forget(package_dir);
}

/// Returns the path where the package source file should be stored.
///
/// # Errors
///
/// Returns an error if the source path cannot be constructed.
pub fn get_package_source_path(manifest: &InstallManifest) -> Result<PathBuf> {
    let version_dir = get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )?;
    Ok(version_dir.join("package.pkg.lua"))
}

/// Persists the package source file to the store.
///
/// # Errors
///
/// Returns an error if the source file cannot be copied.
pub fn persist_package_source(
    manifest: &InstallManifest,
    source_path: &Path
) -> Result<()> {
    let stored_source_path = get_package_source_path(manifest)?;
    if let Some(parent) = stored_source_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source_path, &stored_source_path).with_context(|| {
        format!(
            "copying {} to {}",
            source_path.display(),
            stored_source_path.display()
        )
    })?;
    Ok(())
}

/// Updates the installation reason in a package's manifest. The active
/// version stays: another sub-package may be installed at a newer one.
///
/// # Errors
///
/// Returns an error if the manifest cannot be updated.
pub fn update_manifest_reason(
    manifest: &InstallManifest,
    new_reason: types::InstallReason
) -> Result<()> {
    let mut updated_manifest = manifest.clone();
    updated_manifest.reason = new_reason;
    save_manifest(&updated_manifest, false)
}
