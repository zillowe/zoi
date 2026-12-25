//! Package URL (PURL) resolution for Zoi.
//!
//! This crate implements the resolution of PURLs in the `pkg:zoi/` namespace.
//! It allows Zoi to discover, resolve, and fetch package definitions from
//! decentralized Git-backed registries.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use purl::GenericPurl;
use serde::{Deserialize, Serialize};
use zoi_core::types::MiniVulnerability;

/// Where this run put the recipes it fetched by PURL, by registry handle.
static FETCHED: Mutex<BTreeMap<String, PathBuf>> = Mutex::new(BTreeMap::new());

/// The directory with the recipes of the registry `handle` that this run
/// fetched by PURL. They were not verified as a sync does, so they are kept
/// out of the package database, and no other run finds them.
#[must_use]
pub fn fetched_registry(handle: &str) -> Option<PathBuf> {
    FETCHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(handle)
        .cloned()
}

/// Returns the default version ("1") for the central database.
fn default_version() -> String {
    "1".to_string()
}

/// Returns the default revision ("1") for a package index.
fn default_revision() -> String {
    "1".to_string()
}

/// Specification for the Central Registry Database.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CentralDbSpec {
    /// Version of the database format.
    #[serde(default = "default_version")]
    pub version: String,
    /// Map of registry handles to their connection information.
    #[serde(flatten)]
    pub registries: HashMap<String, RegistryInfo>
}

/// Connection information for a Zoi package registry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RegistryInfo {
    /// Human-readable name of the registry.
    pub name: String,
    /// Brief description of the registry's purpose or content.
    pub description: String,
    /// URL to the Git repository containing the package definitions.
    pub git: String,
    /// Branch name to use when fetching data from the Git repository.
    pub branch: String
}

/// Index entry for a specific package in a registry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PurlPackageIndex {
    /// Repository path within the registry (e.g. "base", "extra").
    pub repo: String,
    /// Type of the repository.
    pub repo_type: String,
    /// Latest version of the package.
    pub version: String,
    /// Revision of the package version.
    #[serde(default = "default_revision")]
    pub revision: String,
    /// Brief description of the package.
    pub description: String,
    /// List of sub-packages included in this package.
    pub sub_packages: Vec<String>,
    /// List of main sub-packages.
    pub main_sub_packages: Vec<String>,
    /// Known vulnerabilities for this package.
    pub vuln: Vec<MiniVulnerability>,
    /// Dependencies required by this package.
    pub dependencies: Option<zoi_core::types::Dependencies>
}

/// The full index of a Zoi registry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RegistryIndex {
    /// Version of the registry index format.
    pub version: String,
    /// Map of package identifiers to their index entries.
    pub packages: BTreeMap<String, PurlPackageIndex>
}

/// Builds the registry database used for PURL resolution.
///
/// The registry list is assembled from:
/// - All pre-defined built-in registries (embedded at compile time).
/// - The configured `default_registry` and `added_registries`, which override
///   or extend the built-in list.
///
/// # Errors
///
/// Returns an error if the configured registries cannot be read.
pub fn fetch_central_db() -> Result<HashMap<String, RegistryInfo>> {
    // Start from the pre-defined built-in registries.
    let mut registries: HashMap<String, RegistryInfo> = HashMap::new();
    for r in zoi_core::builtin::registry::load_all() {
        registries.insert(
            r.handle.clone(),
            RegistryInfo {
                name: r.name,
                description: r.description,
                git: r.git,
                branch: r.branch
            }
        );
    }

    // Overlay and extend with the configured registries. The configured
    // entries take precedence and may add previously unseen handles.
    let config = zoi_core::config::read_config().unwrap_or_default();
    let mut apply = |reg: &zoi_core::types::Registry| {
        if reg.handle.is_empty() {
            return;
        }
        let entry = registries.entry(reg.handle.clone()).or_insert_with(|| {
            RegistryInfo {
                name: reg.handle.clone(),
                description: String::new(),
                git: reg.url.clone(),
                branch: "main".to_string()
            }
        });
        if !reg.url.is_empty() {
            entry.git.clone_from(&reg.url);
        }
        if let Some(n) = &reg.name {
            entry.name.clone_from(n);
        }
        if let Some(d) = &reg.description {
            entry.description.clone_from(d);
        }
    };
    if let Some(default) = &config.default_registry {
        apply(default);
    }
    for added in &config.added_registries {
        apply(added);
    }

    Ok(registries)
}

/// Constructs a raw content URL for a file in a Git repository.
///
/// Supports GitHub, GitLab, and Codeberg.
///
/// # Errors
/// Returns an error if the Git provider is unsupported.
pub fn construct_raw_url(
    git_url: &str,
    branch: &str,
    file_path: &str
) -> Result<String> {
    let url = git_url.trim_end_matches(".git").trim_end_matches('/');

    if let Some(path) = url.strip_prefix("https://github.com/") {
        Ok(format!(
            "https://raw.githubusercontent.com/{path}/{branch}/{file_path}"
        ))
    } else if let Some(path) = url.strip_prefix("https://gitlab.com/") {
        Ok(format!(
            "https://gitlab.com/{path}/-/raw/{branch}/{file_path}"
        ))
    } else if let Some(path) = url.strip_prefix("https://codeberg.org/") {
        Ok(format!(
            "https://codeberg.org/{path}/raw/branch/{branch}/{file_path}"
        ))
    } else {
        Err(anyhow!(
            "Unsupported git provider for PURL resolution: {git_url}"
        ))
    }
}

/// Fetches the `packages.json` index from a specific registry.
///
/// # Errors
/// Returns an error if the index cannot be fetched or parsed.
pub fn fetch_registry_index(registry: &RegistryInfo) -> Result<RegistryIndex> {
    let data = if registry.git.starts_with("http") {
        let url = construct_raw_url(
            &registry.git,
            &registry.branch,
            "packages.json"
        )?;
        let client = zoi_core::utils::get_http_client()?;
        let response = client.get(url).send()?;

        if !response.status().is_success() {
            return Err(anyhow!(
                "Failed to fetch packages.json from registry {}: {}",
                registry.name,
                response.status()
            ));
        }
        response.bytes()?.to_vec()
    } else {
        let path = Path::new(&registry.git).join("packages.json");
        std::fs::read(&path).map_err(|e| {
            anyhow!(
                "Failed to read registry index from {}: {}",
                path.display(),
                e
            )
        })?
    };

    Ok(serde_json::from_slice(&data)?)
}

/// Fetches the `.pkg.lua` definition for a package from a registry.
///
/// # Errors
/// Returns an error if the file cannot be fetched or read.
pub fn fetch_package_lua(
    registry: &RegistryInfo,
    repo: &str,
    name: &str
) -> Result<String> {
    let file_path = if repo.is_empty() {
        format!("{name}/{name}.pkg.lua")
    } else {
        format!("{repo}/{name}/{name}.pkg.lua")
    };

    if !registry.git.starts_with("http") {
        let path = Path::new(&registry.git).join(&file_path);
        return std::fs::read_to_string(&path).map_err(|e| {
            anyhow!("Failed to read pkg.lua from {}: {}", path.display(), e)
        });
    }

    let url = construct_raw_url(&registry.git, &registry.branch, &file_path)?;
    let client = zoi_core::utils::get_http_client()?;
    let response = client.get(url).send()?;

    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch pkg.lua for package {} from registry {}: {}",
            name,
            registry.name,
            response.status()
        ));
    }

    Ok(response.text()?)
}

/// Details of a successfully resolved PURL.
#[derive(Debug)]
pub struct ResolvedPurl {
    /// The handle of the registry where the package was found.
    pub registry_handle: String,
    /// Connection info for the registry.
    pub registry: RegistryInfo,
    /// Path to the package within the registry.
    pub package_path: String,
    /// Index entry for the package.
    pub package_info: PurlPackageIndex,
    /// The specific version resolved.
    pub version: String,
    /// The full registry index.
    pub index: RegistryIndex
}

/// Resolves a Zoi PURL string to its registry and package information.
///
/// Expected format: `pkg:zoi/[registry-handle]/[repo]/[package]`
///
/// This reads the central registry database from the environment and
/// delegates to [`resolve_purl_with_db`].
///
/// # Errors
/// Returns an error if the PURL is invalid, unsupported, or cannot be found in
/// the registry.
pub fn resolve_purl(purl_str: &str) -> Result<ResolvedPurl> {
    let central_db = fetch_central_db()?;
    resolve_purl_with_db(purl_str, &central_db)
}

/// Resolves a Zoi PURL string against a caller-provided registry database.
///
/// Expected format: `pkg:zoi/[registry-handle]/[repo]/[package]`
///
/// Unlike [`resolve_purl`], this performs no environment lookup, so it can
/// resolve against local directory registries (where `git` is a filesystem
/// path) without any network access.
///
/// # Errors
/// Returns an error if the PURL is invalid, unsupported, or cannot be found in
/// the registry.
pub fn resolve_purl_with_db<S: ::std::hash::BuildHasher>(
    purl_str: &str,
    central_db: &HashMap<String, RegistryInfo, S>
) -> Result<ResolvedPurl> {
    let purl: GenericPurl<String> =
        purl_str.parse().map_err(|e| anyhow!("Invalid PURL: {e}"))?;

    if purl.package_type() != "zoi" {
        return Err(anyhow!(
            "Unsupported PURL type: {}. Expected 'zoi'.",
            purl.package_type()
        ));
    }

    let namespace = purl
        .namespace()
        .ok_or_else(|| anyhow!("PURL missing registry handle in namespace"))?;
    let mut ns_parts = namespace.split('/');
    let registry_handle = ns_parts
        .next()
        .ok_or_else(|| anyhow!("PURL missing registry handle"))?;
    let package_path = purl.name();
    let version = purl.version().unwrap_or("latest");

    let remaining_ns: Vec<&str> = ns_parts.collect();
    if remaining_ns.is_empty() {
        return Err(anyhow!(
            "PURL missing repository path. Expected format: \
             pkg:zoi/[registry-handle]/[repo]/[package]"
        ));
    }
    let expected_repo = remaining_ns.join("/");

    let registry = central_db.get(registry_handle).ok_or_else(|| {
        // If the handle is a known built-in registry, guide the user to add it.
        if let Some(builtin) = zoi_core::builtin::registry::get(registry_handle)
        {
            return anyhow!(
                "This package is from registry '{}' which you haven't added. \
                 Run 'zoi sync add {}' to add it.",
                builtin.handle,
                builtin.handle
            );
        }
        anyhow!(
            "Registry handle '{registry_handle}' not found in resolved \
             registry database"
        )
    })?;

    let index = fetch_registry_index(registry)?;

    let packages_key = format!("@{expected_repo}/{package_path}");
    let package_info = index.packages.get(&packages_key).ok_or_else(|| {
        anyhow!(
            "Package '{package_path}' not found in registry \
             '{registry_handle}' within repository '{expected_repo}'"
        )
    })?;

    let resolved_version = if version == "latest" {
        package_info.version.clone()
    } else {
        version.to_string()
    };

    Ok(ResolvedPurl {
        registry_handle: registry_handle.to_string(),
        registry: registry.clone(),
        package_path: package_path.to_string(),
        package_info: package_info.clone(),
        version: resolved_version,
        index
    })
}

/// Fetches a package and all its Zoi dependencies by PURL and stores them
/// locally.
///
/// This reads the central registry database from the environment and
/// delegates to [`fetch_and_store_purl_package_with_db`].
///
/// # Errors
/// Returns an error if resolution, fetching, or local storage fails.
pub fn fetch_and_store_purl_package(purl_str: &str) -> Result<String> {
    let central_db = fetch_central_db()?;
    fetch_and_store_purl_package_with_db(purl_str, &central_db)
}

/// Fetches a package and all its Zoi dependencies by PURL against a
/// caller-provided registry database, and stores them locally.
///
/// Unlike [`fetch_and_store_purl_package`], this performs no environment
/// lookup, so it can fetch from local directory registries (where `git`
/// is a filesystem path) without any network access.
///
/// # Errors
/// Returns an error if resolution, fetching, or local storage fails.
pub fn fetch_and_store_purl_package_with_db<S: ::std::hash::BuildHasher>(
    purl_str: &str,
    central_db: &HashMap<String, RegistryInfo, S>
) -> Result<String> {
    let resolved = resolve_purl_with_db(purl_str, central_db)?;
    let db_root = zoi_core::utils::get_db_root()?;

    check_relative(&resolved.registry_handle)?;
    let repo_path =
        format!("{}/{}", resolved.package_info.repo, resolved.package_path);

    // `zoi sync` verified what is in a synced registry: nothing from the
    // network goes in there unverified.
    let registry_dir = db_root.join(&resolved.registry_handle);
    if is_synced(&registry_dir) {
        check_relative(&repo_path)?;
        let recipe = registry_dir
            .join(&repo_path)
            .join(format!("{}.pkg.lua", resolved.package_path));
        if !recipe.is_file() {
            return Err(anyhow!(
                "Package '@{repo_path}' is not in the synced registry '{}'. \
                 Run 'zoi sync' to update it.",
                resolved.registry_handle
            ));
        }
        let purl: GenericPurl<String> =
            purl_str.parse().map_err(|e| anyhow!("Invalid PURL: {e}"))?;
        // The newest version is the synced one, not the one of the index.
        let version = purl
            .version()
            .filter(|version| *version != "latest")
            .map(|version| format!("@{version}"))
            .unwrap_or_default();
        return Ok(format!(
            "#{}@{repo_path}{version}",
            resolved.registry_handle
        ));
    }

    // The recipes of another registry that had this handle stay apart.
    let fetched_dir = zoi_core::cache::get_pkgdef_cache_root()?
        .join("purl")
        .join(zoi_core::hash::calculate_string_hash(
            &resolved.registry.git,
            zoi_core::hash::DEFAULT_ALGORITHM
        ))
        .join(&resolved.registry_handle);
    let mut fetched = std::collections::HashSet::new();
    // The leading `@` marks the key as repo-scoped for the index lookup.
    let packages_key = format!("@{repo_path}");
    fetch_and_store_recursive(
        &resolved.registry_handle,
        &resolved.registry,
        &resolved.index,
        &packages_key,
        &fetched_dir,
        &mut fetched
    )?;
    FETCHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(resolved.registry_handle.clone(), fetched_dir);

    let ident = format!(
        "#{}@{repo_path}@{}",
        resolved.registry_handle, resolved.version
    );
    Ok(ident)
}

/// Whether `registry_dir` holds a registry that `zoi sync` fetched, rather
/// than recipes that earlier versions of Zoi put there for a PURL.
#[must_use]
pub fn is_synced(registry_dir: &Path) -> bool {
    [".git", "repo.yaml", "packages.json"]
        .iter()
        .any(|name| registry_dir.join(name).exists())
}

/// Makes sure that `path`, which a downloaded index names, stays below the
/// directory it is joined to.
///
/// # Errors
///
/// Returns an error if it is empty or holds anything but plain names
/// separated by `/`.
fn check_relative(path: &str) -> Result<()> {
    let plain = !path.is_empty()
        && !path.contains(['\\', ':'])
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(())
    } else {
        Err(anyhow!(
            "The registry index names an invalid package path: '{path}'"
        ))
    }
}

/// The key in `index` of the package a `zoi` dependency of a package in
/// `current_repo` stands for: `@repo/name` or `name`, with or without a
/// sub-package, a version requirement and a description. `None` when the
/// index has none (another registry's package, or a name that packages
/// provide).
fn dependency_key(
    index: &RegistryIndex,
    current_repo: &str,
    dependency: &str
) -> Option<String> {
    let (scoped, spec) = match dependency.strip_prefix('@') {
        Some(spec) => (true, spec),
        None => (false, dependency)
    };
    let path = spec
        .split(|c: char| "@:=<>^~".contains(c) || c.is_whitespace())
        .next()
        .filter(|path| !path.is_empty())?;
    if scoped {
        let key = format!("@{path}");
        return index.packages.contains_key(&key).then_some(key);
    }
    let key = format!("@{current_repo}/{path}");
    if index.packages.contains_key(&key) {
        return Some(key);
    }
    let suffix = format!("/{path}");
    index
        .packages
        .keys()
        .find(|key| key.ends_with(&suffix))
        .cloned()
}

/// Recursively fetches package definitions and stores them in
/// `registry_dir`.
///
/// # Errors
/// Returns an error if the index names a path outside the registry, or
/// fetching or writing to disk fails.
fn fetch_and_store_recursive(
    registry_handle: &str,
    registry: &RegistryInfo,
    index: &RegistryIndex,
    packages_key: &str,
    registry_dir: &Path,
    fetched: &mut std::collections::HashSet<String>
) -> Result<()> {
    if fetched.contains(packages_key) {
        return Ok(());
    }
    fetched.insert(packages_key.to_string());

    let pkg_info = index.packages.get(packages_key).ok_or_else(|| {
        anyhow!(
            "Dependency '{packages_key}' not found in registry \
             '{registry_handle}'"
        )
    })?;

    let package_name =
        packages_key.split('/').next_back().unwrap_or(packages_key);

    if !pkg_info.repo.is_empty() {
        check_relative(&pkg_info.repo)?;
    }
    check_relative(package_name)?;

    let lua_content =
        fetch_package_lua(registry, &pkg_info.repo, package_name)?;

    let mut dest_dir = registry_dir.to_path_buf();
    if !pkg_info.repo.is_empty() {
        dest_dir = dest_dir.join(&pkg_info.repo);
    }
    dest_dir = dest_dir.join(package_name);

    std::fs::create_dir_all(&dest_dir)?;
    let dest_file = dest_dir.join(format!("{package_name}.pkg.lua"));
    std::fs::write(&dest_file, lua_content)?;

    if let Some(deps) = &pkg_info.dependencies {
        let mut to_fetch = Vec::new();
        if let Some(runtime) = &deps.runtime {
            match runtime {
                zoi_core::types::DependencyGroup::Simple(d) => {
                    to_fetch.extend(d.clone());
                }
                zoi_core::types::DependencyGroup::Complex(c) => {
                    to_fetch.extend(c.required.clone());
                    to_fetch.extend(c.optional.clone());
                    for opt in &c.options {
                        to_fetch.extend(opt.depends.clone());
                    }
                }
            }
        }

        let current_repo = packages_key
            .strip_prefix('@')
            .and_then(|k| k.rsplit_once('/'))
            .map_or("", |(repo, _)| repo);

        for dep_str in to_fetch {
            if let Some(zoi_dep) = dep_str.strip_prefix("zoi:")
                && let Some(key) = dependency_key(index, current_repo, zoi_dep)
            {
                fetch_and_store_recursive(
                    registry_handle,
                    registry,
                    index,
                    &key,
                    registry_dir,
                    fetched
                )?;
            }
        }
    }
    Ok(())
}
