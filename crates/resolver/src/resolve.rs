//! Main dependency resolution logic.
//!
//! This module implements the core resolution algorithm for Zoi, handling
//! various source types (registries, local files, URLs, Git repositories)
//! and version specifications.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{IsTerminal as _, Read};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::Table;
use comfy_table::presets::UTF8_FULL;
use dialoguer::Select;
use dialoguer::theme::ColorfulTheme;
use regex::Regex;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;
use zoi_core::progress::Code;
use zoi_core::types::SourceType;
use zoi_core::utils::FileStamp;
use zoi_core::{cache, config, types};

/// Represents a source that has been resolved to a local path.
#[derive(Debug, Clone)]
pub struct ResolvedSource {
    /// The path to the resolved `.pkg.lua` or manifest file.
    pub path: PathBuf,
    /// The type of the source.
    pub source_type: SourceType,
    /// The name of the repository, if applicable.
    pub repo_name: Option<String>,
    /// The type of the repository (e.g. official, unofficial).
    pub repo_type: Option<String>,
    /// The handle of the registry.
    pub registry_handle: Option<String>,
    /// An optional sharable manifest associated with the source.
    pub sharable_manifest: Option<types::SharableInstallManifest>,
    /// The Git SHA if the source is from a Git repository.
    pub git_sha: Option<String>,
    /// The ID (`@repo/name[:sub]`) of the package the name asked for stands
    /// for, when that is not its own: the one that replaces a moved package
    /// (see [`crate::moved`]), that provides a virtual name, or that was
    /// taken among several of the same name.
    pub moved_to: Option<String>,
    /// The choice made, when several packages matched the name.
    pub choice: Option<ProviderChoice>
}

/// The package taken among several that match one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderChoice {
    /// The name asked for.
    pub wanted: String,
    /// The ID (`@repo/name`) of the package taken.
    pub chosen: String,
    /// The IDs of the others, best first.
    pub others: Vec<String>,
    /// Whether the user picked it when asked.
    pub picked: bool
}

impl ProviderChoice {
    /// Says which package was taken and what the others are, in one line,
    /// once per run. Says nothing when the user picked it.
    pub fn announce(&self) {
        /// The lines already printed.
        static ANNOUNCED: LazyLock<Mutex<HashSet<String>>> =
            LazyLock::new(|| Mutex::new(HashSet::new()));
        if self.picked || self.others.is_empty() {
            return;
        }
        let line = format!(
            "Using {} for '{}' (alternatives: {}).",
            self.chosen,
            self.wanted,
            self.others.join(", ")
        );
        if ANNOUNCED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(line.clone())
        {
            eprintln!("{} {line}", "::".bold().blue());
        }
    }
}

/// Who asks for a package, which decides what several matches mean.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked<'a> {
    /// Another package depends on it. Several packages of that name are then
    /// a choice like several providers, not something to ask the user to be
    /// exact about.
    pub dependency: bool,
    /// The packages that are part of the same transaction.
    pub with: &'a [PackageRequest]
}

impl ResolvedSource {
    /// The source `request` stands for when its name is not the package's own
    /// (see [`Self::moved_to`]): the ID, its sub-package included, with the
    /// same version requirement. `None` when it is.
    #[must_use]
    pub fn moved_source(&self, request: &PackageRequest) -> Option<String> {
        let id = self.moved_to.as_ref()?;
        let handle = self
            .registry_handle
            .as_ref()
            .map(|h| format!("#{h}"))
            .unwrap_or_default();
        let version = request
            .version_spec
            .as_ref()
            .map(|v| format!("@{v}"))
            .unwrap_or_default();
        Some(format!("{handle}{id}{version}"))
    }
}

/// Represents a request for a package, parsed from a source string.
#[derive(Debug, Clone, Default)]
pub struct PackageRequest {
    /// The registry handle (e.g. 'zoidberg').
    pub handle: Option<String>,
    /// The repository name (e.g. 'core').
    pub repo: Option<String>,
    /// The name of the package.
    pub name: String,
    /// The sub-package name, if any.
    pub sub_package: Option<String>,
    /// The version or channel specification.
    pub version_spec: Option<String>
}

use std::sync::{LazyLock, Mutex};

/// Regex for parsing the registry handle from a source string.
static HANDLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:#(?P<handle>[^@]+))?(?P<main_part>.*)$")
        .expect("Static HANDLE_RE regex is valid")
});

/// Regex for parsing the repository, package name, and version from a source
/// string.
static MAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@?(?P<repo_and_name>[^@]+)(?:@(?P<version>.+))?$")
        .expect("Static MAIN_RE regex is valid")
});

/// A set of untrusted sources that have been confirmed by the user in the
/// current session.
static CONFIRMED_UNTRUSTED_SOURCES: LazyLock<
    Mutex<std::collections::HashSet<String>>
> = LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

/// Identifies one evaluation of a recipe: its path, the version it was
/// evaluated for, the scope, the sysroot and the working directory (a
/// project's configuration is visible to recipes).
type RecipeKey = (
    PathBuf,
    Option<String>,
    String,
    Option<PathBuf>,
    Option<PathBuf>
);

/// One recipe evaluation [`parse_recipe`] keeps for the run.
struct ParsedRecipe {
    /// The recipe file's stamp when it was evaluated.
    stamp: FileStamp,
    /// Whether it was evaluated quietly. `quiet` only silences messages, so
    /// a loud evaluation serves quiet requests too, but not the reverse.
    quiet: bool,
    /// [`zoi_core::utils::run_cache_generation`] then.
    generation: u64,
    /// The evaluated package.
    pkg: types::Package
}

/// Recipe evaluations of this run.
static PARSED_RECIPES: LazyLock<Mutex<HashMap<RecipeKey, ParsedRecipe>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Evaluates the recipe at `path` (as `zoi_lua::parser::parse_lua_package`
/// does), reusing an earlier evaluation of this run with the same inputs
/// while the file is unchanged.
///
/// Resolving one package used to evaluate its recipe up to five times
/// (finding it, checking for an `alt` source, picking the version, then
/// evaluating that version), and the solver resolves each package many
/// times. A recipe written moments ago (a downloaded or test recipe) is
/// evaluated every time, as its timestamp cannot tell a rewrite apart.
///
/// While this thread resolves with older builds, the recipe of a package's
/// older build is evaluated instead (see [`crate::older`]).
///
/// # Errors
///
/// Returns an error if the path is not UTF-8 or the recipe fails to
/// evaluate.
pub fn parse_recipe(
    path: &Path,
    version: Option<&str>,
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<types::Package> {
    let older = crate::older::recipe(path);
    let path = older.as_deref().unwrap_or(path);
    let path_str = path.to_str().ok_or_else(|| {
        anyhow!("Path contains invalid UTF-8 characters: {}", path.display())
    })?;
    let stamp = FileStamp::of(path);
    let generation = zoi_core::utils::run_cache_generation();
    let key: RecipeKey = (
        path.to_path_buf(),
        version.map(ToString::to_string),
        format!("{scope:?}"),
        zoi_core::sysroot::get_sysroot(),
        std::env::current_dir().ok()
    );
    if let Some(stamp) = stamp
        && let Some(hit) = PARSED_RECIPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .filter(|hit| {
                hit.stamp == stamp
                    && hit.generation == generation
                    && (quiet || !hit.quiet)
            })
    {
        return Ok(hit.pkg.clone());
    }
    let loaded_at = std::time::SystemTime::now();
    let pkg =
        zoi_lua::parser::parse_lua_package(path_str, version, scope, quiet)?;
    if let Some(stamp) = stamp
        && stamp.settled_before(loaded_at)
        && FileStamp::of(path) == Some(stamp)
    {
        PARSED_RECIPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                key,
                ParsedRecipe {
                    stamp,
                    quiet,
                    generation,
                    pkg: pkg.clone()
                }
            );
    }
    Ok(pkg)
}

/// Identifies one source resolution: the source string, scope, sysroot,
/// database root, configuration token, run cache generation and view of older
/// builds.
type SourceKey = (String, String, Option<PathBuf>, PathBuf, u64, u64, u64);

/// One registry source resolution [`resolve_source`] keeps for the run,
/// with the stamp of the recipe it found.
type CachedSource = (ResolvedSource, FileStamp);

/// Registry source resolutions of this run.
static RESOLVED_SOURCES: LazyLock<Mutex<HashMap<SourceKey, CachedSource>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The recipes [`download_from_url`] fetched, with the
/// [`zoi_core::utils::run_cache_generation`] then: only those are current.
static DOWNLOADED_RECIPES: LazyLock<Mutex<HashSet<(PathBuf, u64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// The recipes picked in [`find_package_in_db`] among several with the same
/// name, by the registry's directory, the repository asked for and the
/// name, so that one run asks once.
static PICKED_RECIPES: LazyLock<
    Mutex<HashMap<(PathBuf, Option<String>, String), PathBuf>>
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether `source` is the URL of a recipe.
fn is_url(source: &str) -> bool {
    source.starts_with("http://") || source.starts_with("https://")
}

/// Splits the URL of a recipe into what to download (with its
/// `#sha256-<hash>` or `#sha512-<hash>`, if it has one), the sub-package and
/// the version. The last two follow the file name (`x.pkg.lua:sub@1.0`) or
/// the hash; anywhere else, `:` and `@` belong to the URL. `None` when
/// `source` is no URL.
fn split_url_source(
    source: &str
) -> Option<(String, Option<String>, Option<String>)> {
    if !is_url(source) {
        return None;
    }
    let (address, hash) = match source.rsplit_once('#') {
        Some((address, hash))
            if hash.starts_with("sha256-") || hash.starts_with("sha512-") =>
        {
            (address, Some(hash))
        }
        _ => (source, None)
    };
    let (mut url, mut sub_package, mut version) =
        match split_explicit_file_source(address) {
            Some((url, sub_package, version)) => {
                (url.to_string(), sub_package, version)
            }
            None => (address.to_string(), None, None)
        };
    if let Some(hash) = hash {
        let (hash, wanted) = match hash.split_once('@') {
            Some((hash, wanted)) => (hash, Some(wanted.to_string())),
            None => (hash, None)
        };
        let (hash, sub) = match hash.split_once(':') {
            Some((hash, sub)) => (hash, Some(sub.to_string())),
            None => (hash, None)
        };
        url.push('#');
        url.push_str(hash);
        sub_package = sub.or(sub_package);
        version = wanted.or(version);
    }
    Some((url, sub_package, version))
}

/// The name the file at `path` stands for: its file name without
/// `.pkg.lua`, `.manifest.yaml` or another extension.
fn name_from_file(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    stem.strip_suffix(".manifest")
        .or_else(|| stem.strip_suffix(".pkg"))
        .unwrap_or(&stem)
        .to_string()
}

/// Splits a source string that explicitly points to a file into its components.
fn split_explicit_file_source(
    source_str: &str
) -> Option<(&str, Option<String>, Option<String>)> {
    let (main_part, version_spec) =
        if let Some((base, version)) = source_str.rsplit_once('@') {
            let base_path = if let Some((path, sub)) = base.rsplit_once(':') {
                if (path.ends_with(".pkg.lua")
                    || path.ends_with(".manifest.yaml")
                    || path.ends_with(".manifest.json")
                    || std::path::Path::new(path)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
                    || std::path::Path::new(path)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zsa")))
                    && !sub.contains('/')
                {
                    path
                } else {
                    base
                }
            } else {
                base
            };

            if base_path.ends_with(".pkg.lua")
                || base_path.ends_with(".manifest.yaml")
                || base_path.ends_with(".manifest.json")
                || std::path::Path::new(base_path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
                || std::path::Path::new(base_path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zsa"))
            {
                (base, Some(version.to_string()))
            } else {
                (source_str, None)
            }
        } else {
            (source_str, None)
        };

    let (path_part, sub_package) =
        if let Some((base, sub)) = main_part.rsplit_once(':') {
            if (base.ends_with(".pkg.lua")
                || base.ends_with(".manifest.yaml")
                || base.ends_with(".manifest.json")
                || std::path::Path::new(base)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
                || std::path::Path::new(base)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zsa")))
                && !sub.contains('/')
            {
                (base, Some(sub.to_string()))
            } else {
                (main_part, None)
            }
        } else {
            (main_part, None)
        };

    if path_part.ends_with(".pkg.lua")
        || path_part.ends_with(".manifest.yaml")
        || path_part.ends_with(".manifest.json")
        || std::path::Path::new(path_part)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
        || std::path::Path::new(path_part)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zsa"))
    {
        Some((path_part, sub_package, version_spec))
    } else {
        None
    }
}

/// Returns the HEAD SHA of a local Git repository.
fn get_git_head_sha(repo_path: &Path) -> Option<String> {
    let repo = git2::Repository::open(repo_path).ok()?;
    let head = repo.head().ok()?;
    let target = head.target()?;
    Some(target.to_string())
}

/// Returns the root directory of the package database: the one of the project
/// in the current directory when the user synced it or approved the project
/// ([`zoi_core::project_trust::usable_project_db`]), else the global one.
///
/// # Errors
///
/// Returns an error if the current directory cannot be retrieved or the
/// configuration cannot be read.
pub fn get_db_root() -> Result<PathBuf> {
    match zoi_core::utils::db_dir_override() {
        Some(path) => Ok(path),
        None => installed_db_root()
    }
}

/// The directory of the database of installed packages (`local.db`):
/// [`get_db_root`], but never one set in-process
/// ([`zoi_core::utils::set_db_dir_override`]), as an offline package set's
/// registries are gone when Zoi ends.
///
/// # Errors
///
/// Returns an error in the cases of [`get_db_root`].
pub fn installed_db_root() -> Result<PathBuf> {
    if let Some(path) = zoi_core::utils::db_dir_from_env() {
        return Ok(path);
    }

    if let Some(dir) = zoi_core::utils::current_dir_if_any()?
        && let Some(local_db) =
            zoi_core::project_trust::usable_project_db(&dir)?
    {
        return Ok(local_db);
    }

    // The scope `zoi sync` writes to (system as root or on a sysroot).
    zoi_core::utils::get_db_base_dir(zoi_core::utils::default_db_scope())
}

/// The database root a global `zoi sync` writes to: `ZOI_DB_DIR`, else the
/// default scope's database directory. Unlike [`get_db_root`], never a
/// project's `.zoi/pkgs/db`.
///
/// # Errors
///
/// Returns an error if the database directory cannot be determined.
pub fn global_db_root() -> Result<PathBuf> {
    if let Some(path) = zoi_core::utils::db_dir_override() {
        return Ok(path);
    }
    zoi_core::utils::get_db_base_dir(zoi_core::utils::default_db_scope())
}

/// Where registry `handle` is synced: under `db_root`, or, when resolution
/// may fall back (on a sysroot or as root), in the system database or the
/// invoking user's. Returns the `db_root` path when it is found nowhere, so
/// the caller reports it as not synced.
///
/// A registry that is not synced is where this run put the recipes it
/// fetched from it by PURL, if it did ([`zoi_purl::fetched_registry`]).
///
/// # Errors
///
/// Returns an error if a database directory cannot be determined.
fn synced_registry_path(db_root: &Path, handle: &str) -> Result<PathBuf> {
    let path = database_path_of(db_root, handle)?;
    if zoi_purl::is_synced(&path) {
        return Ok(path);
    }
    Ok(zoi_purl::fetched_registry(handle).unwrap_or(path))
}

/// The directory of the registry `handle` in the first database that has
/// it; the one in `db_root` when none does. A user without lists of their own
/// has the system's ([`zoi_core::utils::system_lists`]).
///
/// # Errors
///
/// Returns an error if a database directory cannot be determined.
fn database_path_of(db_root: &Path, handle: &str) -> Result<PathBuf> {
    if let Some(system) = zoi_core::utils::system_lists(db_root, handle) {
        return Ok(system.join(handle));
    }
    let path = db_root.join(handle);
    if path.exists() {
        return Ok(path);
    }
    // A project's database only holds the registries its `zoi.lua` declares;
    // every other registry is the one `zoi sync` keeps globally.
    let global = global_db_root()?.join(handle);
    if global.exists() {
        return Ok(global);
    }
    if !host_registry_fallback() {
        return Ok(path);
    }
    let mut candidates = vec![zoi_core::utils::get_db_base_dir(
        zoi_core::types::Scope::System
    )?];
    candidates.extend(get_host_db_roots()?);
    Ok(candidates
        .iter()
        .map(|root| root.join(handle))
        .find(|candidate| candidate.exists())
        .unwrap_or(path))
}

/// The database root the lists of the registry `handle` are read from:
/// [`get_db_root`], or the system's for a user who has none (see
/// [`zoi_core::utils::system_lists`]).
///
/// # Errors
///
/// Returns an error in the cases of [`get_db_root`].
pub fn lists_root(handle: &str) -> Result<PathBuf> {
    let root = get_db_root()?;
    Ok(zoi_core::utils::system_lists(&root, handle).unwrap_or(root))
}

/// The directory registry `handle` is synced to, as package resolution finds
/// it. It may not exist if the registry was never synced.
///
/// # Errors
///
/// Returns an error if a database directory cannot be determined.
pub fn registry_dir(handle: &str) -> Result<PathBuf> {
    synced_registry_path(&get_db_root()?, handle)
}

/// Whether resolution may fall back to the invoking user's synced registry
/// (`get_host_db_root`) when the default one has none. Never with a
/// database set in-process ([`zoi_core::utils::set_db_dir_override`]).
///
/// True on a sysroot, whose own database may still be empty, and when
/// running as root: the default database is then the system one, but the
/// registry may have been synced as the user who ran `sudo` (for example
/// before `sudo zoi system distro build`).
fn host_registry_fallback() -> bool {
    // An offline package set's database is the only one that counts.
    !zoi_core::utils::db_dir_is_exclusive()
        && (zoi_core::sysroot::get_sysroot().is_some()
            || zoi_core::utils::is_admin())
}

/// The host's databases a sysroot (or root) falls back to, ignoring any
/// sysroot: the system one, where `zoi sync` as root writes, then the
/// invoking user's.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found.
pub fn get_host_db_roots() -> Result<Vec<PathBuf>> {
    let mut roots = vec![
        zoi_core::utils::get_host_system_data_dir()
            .join("pkgs")
            .join("db"),
        get_host_db_root()?,
    ];
    roots.dedup();
    Ok(roots)
}

/// Returns the root directory of the package database on the host system.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found.
pub fn get_host_db_root() -> Result<PathBuf> {
    // Not `get_db_base_dir(Scope::User)`: that applies the sysroot, so inside
    // a fresh target it pointed at the target's own (empty) database and
    // `zoi system distro build` failed with "No synced registries found".
    Ok(zoi_core::utils::get_host_user_data_dir()?
        .join("pkgs")
        .join("db"))
}

/// What installing `pkg` without naming a sub-package provides: its default
/// sub-package's `sub_provides` entry, or the package-wide `provides`.
fn default_install_provides(pkg: &types::Package) -> Option<Vec<String>> {
    let mut pkg = pkg.clone();
    pkg.apply_sub_package(None);
    pkg.provides
}

/// The sub-package a package archive holds, from its file name: a
/// sub-package's archive is `{name}-{version}-{platform}.{sub}.zpa`, so the
/// part after the last `-` (the platform's architecture) carries a `.sub`
/// suffix that a whole package's `{name}-{version}-{platform}.zpa` lacks.
#[must_use]
pub fn archive_sub_package(path: &Path) -> Option<String> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
    {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let (_, last) = stem.rsplit_once('-')?;
    let (_, sub) = last.split_once('.')?;
    (!sub.is_empty() && !sub.contains('.')).then(|| sub.to_string())
}

/// Checks the parts of `request`, which `source` names: they become
/// directories of a registry and of the store, and must not lead out of them.
///
/// # Errors
///
/// Returns an error that names `source` and what is wrong with it.
fn check_names(source: &str, request: &PackageRequest) -> Result<()> {
    let check = || {
        if let Some(handle) = &request.handle {
            zoi_core::utils::validate_relative_name(handle)?;
        }
        // The recipe of a local file may be of no repository.
        let is_local = request.handle.as_deref() == Some("local");
        if let Some(repo) = &request.repo
            && !(is_local && repo.is_empty())
        {
            zoi_core::utils::validate_relative_name(repo)?;
        }
        zoi_core::utils::validate_path_component(&request.name)?;
        if let Some(sub_package) = &request.sub_package {
            zoi_core::utils::validate_path_component(sub_package)?;
        }
        match &request.version_spec {
            Some(version) => {
                if version.contains(['/', '\\'])
                    || version.contains(char::is_control)
                {
                    return Err(anyhow!("its version cannot be one"));
                }
                Ok(())
            }
            None => Ok(())
        }
    };
    check().map_err(|e| invalid_name(source, &e))
}

/// The error that `source` names no package, because of `why`.
fn invalid_name(source: &str, why: &anyhow::Error) -> anyhow::Error {
    anyhow!("Invalid package name '{}': {why}.", source.escape_debug())
}

/// Parses a source string into a `PackageRequest`.
///
/// Every name of a package goes through here, wherever it is from (the
/// command line, a recipe, `zoi.lua`, `system.lua`, a lockfile), so what
/// comes out can be made a path of (see [`check_names`]).
///
/// # Errors
///
/// Returns an error if the source string format is invalid, or a part of it
/// would lead out of its registry.
pub fn parse_source_string(source_str: &str) -> Result<PackageRequest> {
    if let Some((url, sub_package, version_spec)) = split_url_source(source_str)
    {
        let address = url.split(['?', '#']).next().unwrap_or_default();
        let path = Path::new(address);
        return Ok(PackageRequest {
            handle: None,
            repo: None,
            name: name_from_file(path),
            sub_package: sub_package.or_else(|| archive_sub_package(path)),
            version_spec
        });
    }

    if let Some((path_part, sub_package_from_path, version_spec)) =
        split_explicit_file_source(source_str)
    {
        let path = std::path::Path::new(path_part);
        let sub_package =
            sub_package_from_path.or_else(|| archive_sub_package(path));
        return Ok(PackageRequest {
            handle: None,
            repo: None,
            name: name_from_file(path),
            sub_package,
            version_spec
        });
    }

    let caps = HANDLE_RE.captures(source_str).ok_or_else(|| {
        invalid_name(source_str, &anyhow!("a line break is in it"))
    })?;
    let handle = caps.name("handle").map(|m| m.as_str().to_string());
    let main_part = caps
        .name("main_part")
        .ok_or_else(|| {
            anyhow!(
                "Regex matched but main_part group not found in '{source_str}'"
            )
        })?
        .as_str();

    let caps_main = MAIN_RE.captures(main_part).ok_or_else(|| {
        invalid_name(source_str, &anyhow!("expected @repo/name"))
    })?;

    let repo_and_name = caps_main
        .name("repo_and_name")
        .ok_or_else(|| {
            anyhow!(
                "Regex matched but repo_and_name group not found in \
                 '{main_part}'"
            )
        })?
        .as_str();
    let version_spec =
        caps_main.name("version").map(|m| m.as_str().to_string());

    // The name is the last path component: `@core/python/six` is `six` in the
    // nested repository `core/python`, as installed manifests and lockfiles
    // record it.
    let (repo, name_and_sub) = if main_part.starts_with('@') {
        if let Some(slash_pos) = repo_and_name.rfind('/') {
            let (repo_str, name_str) = repo_and_name.split_at(slash_pos);
            (Some(repo_str.to_lowercase()), &name_str[1..])
        } else {
            return Err(invalid_name(
                source_str,
                &anyhow!("expected @repo/name")
            ));
        }
    } else {
        (None, repo_and_name)
    };

    let (name, sub_package) =
        if let Some((n, s)) = name_and_sub.rsplit_once(':') {
            (n, Some(s.to_string()))
        } else {
            (name_and_sub, None)
        };

    let request = PackageRequest {
        handle,
        repo,
        name: name.to_lowercase(),
        sub_package,
        version_spec
    };
    check_names(source_str, &request)?;
    Ok(request)
}

/// The recipes of the registry checked out at `registry_path` whose
/// package, as the last sync indexed it, mentions `name` (a superset of
/// those that provide it, sorted), from the registry's index next to it
/// (`<registry>.db`). `None` when there is no usable index: the caller
/// then looks at every recipe.
fn indexed_provider_candidates(
    registry_path: &Path,
    name: &str
) -> Option<Vec<PathBuf>> {
    let older = registry_path
        .file_name()
        .and_then(|handle| crate::older::database(handle.to_str()?));
    let db_path = older.unwrap_or_else(|| {
        let mut db_path = registry_path.as_os_str().to_owned();
        db_path.push(".db");
        PathBuf::from(db_path)
    });
    if !db_path.is_file() {
        return None;
    }
    let conn = crate::sqlite::open_to_read(&db_path).ok()?;
    let indexed: i64 = conn
        .query_row("SELECT COUNT(*) FROM index_cache", [], |row| row.get(0))
        .ok()?;
    if indexed == 0 {
        return None;
    }
    // Names are plain (letters, digits, `.`, `_`, `+`, `-`), so JSON holds
    // them unescaped. A provided name may have capitals (`libGL.so`).
    let quoted = serde_json::to_string(&name.to_ascii_lowercase()).ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT path FROM index_cache WHERE instr(lower(package_json), \
             ?1) > 0"
        )
        .ok()?;
    let mut paths: Vec<PathBuf> = stmt
        .query_map([quoted], |row| row.get::<_, String>(0))
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|rel| registry_path.join(rel))
        .collect();
    paths.sort();
    Some(paths)
}

/// Where a package stands among those that match one name: the lowest is
/// taken. An installed one, one of the same transaction, one with that very
/// name, then the registry's order of its repositories, then the name.
type ProviderRank = (bool, bool, bool, usize, String, String);

/// The order of the packages of one registry that match the name asked for.
struct ProviderOrder<'a> {
    /// The name asked for.
    wanted: &'a str,
    /// The registry's handle.
    handle: Option<&'a str>,
    /// The other packages of the transaction.
    with: &'a [PackageRequest],
    /// The registry's repositories, in its own order.
    repos: Vec<String>,
    /// The repository and name of each package installed from this registry.
    installed: HashSet<(String, String)>
}

impl<'a> ProviderOrder<'a> {
    /// The order for `wanted` in the registry at `registry_path`. The
    /// repositories are in the order of its `repo.yaml`, else of `searched`.
    fn new(
        wanted: &'a str,
        handle: Option<&'a str>,
        with: &'a [PackageRequest],
        registry_path: &Path,
        searched: &[String]
    ) -> Self {
        let installed = crate::local::get_installed_packages()
            .unwrap_or_default()
            .into_iter()
            // Another registry may have a package of the same name.
            .filter(|p| {
                handle.is_none_or(|handle| {
                    p.registry_handle.eq_ignore_ascii_case(handle)
                })
            })
            .map(|p| (p.repo.to_lowercase(), p.name.to_lowercase()))
            .collect();
        Self {
            wanted,
            handle,
            with,
            repos: repo_order(registry_path)
                .unwrap_or_else(|| searched.to_vec()),
            installed
        }
    }

    /// The rank of the package `name` in the repository `repo`.
    fn rank(&self, repo: &str, name: &str) -> ProviderRank {
        let repo = repo.to_lowercase();
        let name = name.to_lowercase();
        let in_transaction = self.with.iter().any(|other| {
            other.name == name
                && other.repo.as_ref().is_none_or(|r| *r == repo)
                && (other.handle.is_none()
                    || other.handle.as_deref() == self.handle)
        });
        (
            !self.installed.contains(&(repo.clone(), name.clone())),
            !in_transaction,
            name != self.wanted,
            repo_place(&self.repos, &repo),
            name,
            repo
        )
    }
}

/// The names of the repositories of the registry at `registry_path`, in the
/// order its `repo.yaml` lists them; `None` when it cannot be read.
#[must_use]
pub fn repo_order(registry_path: &Path) -> Option<Vec<String>> {
    let config = config::read_repo_config(registry_path).ok()?;
    Some(config.repos.into_iter().map(|r| r.name).collect())
}

/// The place of `repo` in `repos` (see [`repo_order`]): that of the
/// repository it is nested in, and after all of them when it is in none.
#[must_use]
pub fn repo_place(repos: &[String], repo: &str) -> usize {
    let major = repo.split('/').next().unwrap_or_default();
    repos
        .iter()
        .position(|r| r.eq_ignore_ascii_case(major))
        .unwrap_or(usize::MAX)
}

/// The packages `sources` name, for [`Asked::with`]: those of registries,
/// not recipe files, archives or URLs.
#[must_use]
pub fn requested_packages(sources: &[String]) -> Vec<PackageRequest> {
    sources
        .iter()
        .filter(|source| {
            split_url_source(source).is_none()
                && split_explicit_file_source(source).is_none()
        })
        .filter_map(|source| parse_source_string(source).ok())
        .collect()
}

/// Whether `request` is for one build that is not the one the recipe `pkg`
/// describes: that can have sub-packages by other names.
fn names_another_build(request: &PackageRequest, pkg: &types::Package) -> bool {
    let version = pkg.version.as_deref().unwrap_or_default();
    let full =
        zoi_core::version::file_version(pkg.epoch, version, &pkg.revision);
    request.version_spec.as_deref().is_some_and(|spec| {
        spec.starts_with(|c: char| c.is_ascii_digit())
            && spec != version
            && spec != full
    })
}

/// Searches for a package in the synced package database: one with the name
/// asked for, else one that provides it.
///
/// When several match, the user picks one. With `quiet` or `yes`, or without
/// a terminal, the first in [`ProviderOrder`] is taken, but a name the user
/// typed that is a package in several repositories is an error, which names
/// them.
///
/// # Errors
///
/// Returns an error if the registry is not synced, the package is not in it,
/// its recipe cannot be read or no package was picked.
fn find_package_in_db(
    request: &PackageRequest,
    asked: Asked<'_>,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedSource> {
    /// Internal structure to hold metadata of a found package during
    /// resolution.
    struct FoundPackage {
        path: PathBuf,
        source_type: SourceType,
        repo_name: String,
        repo_type: String,
        description: String,
        license: String,
        size: Option<u64>,
        /// The name the sub-package asked for has now, if it was renamed.
        renamed_sub: Option<String>
    }

    /// Processes a `.pkg.lua` file to extract its metadata. `asked` is the
    /// registry it is in and what is asked for, if it is by its name.
    fn process_found_package(
        path: PathBuf,
        asked: Option<(&str, &PackageRequest)>,
        repo_name: &str,
        is_default_registry: bool,
        registry_db_path: &Path,
        scope: Option<types::Scope>,
        quiet: bool
    ) -> Result<FoundPackage> {
        // For the scope it is resolved in, so the recipe is evaluated once.
        let pkg: types::Package = parse_recipe(&path, None, scope, quiet)?;
        let renamed_sub = asked
            .filter(|(_, request)| !names_another_build(request, &pkg))
            .and_then(|(handle, request)| {
                let sub = request.sub_package.as_deref();
                crate::moved::renamed_sub(&pkg, handle, sub)
            });
        let major_repo = repo_name
            .split('/')
            .next()
            .unwrap_or_default()
            .to_lowercase();

        let repo_config = config::read_repo_config(registry_db_path).ok();
        let repo_type = if let Some(ref cfg) = repo_config {
            cfg.repos.iter().find(|r| r.name == major_repo).map_or_else(
                || "unofficial".to_string(),
                |r| r.repo_type.clone()
            )
        } else {
            "unofficial".to_string()
        };

        let source_type = if is_default_registry && repo_type == "official" {
            SourceType::OfficialRepo
        } else {
            SourceType::UntrustedRepo(repo_name.to_string())
        };

        Ok(FoundPackage {
            path,
            source_type,
            repo_name: pkg.repo.clone(),
            repo_type,
            description: pkg.description,
            license: pkg.license,
            size: pkg.installed_size,
            renamed_sub
        })
    }

    let db_root = get_db_root()?;
    let config = config::read_config()?;

    let (registry_db_path, search_repos, is_default_registry, registry_handle) =
        if let Some(h) = &request.handle {
            let is_default = config
                .default_registry
                .as_ref()
                .is_some_and(|reg| reg.handle == *h);

            if is_default {
                let default_registry = config
                    .default_registry
                    .as_ref()
                    .ok_or_else(|| anyhow!("Default registry not found"))?;

                let default_path =
                    synced_registry_path(&db_root, &default_registry.handle)?;

                (
                    default_path,
                    config.repos,
                    true,
                    Some(default_registry.handle.clone())
                )
            } else if let Some(registry) =
                config.added_registries.iter().find(|r| r.handle == *h)
            {
                let repo_path =
                    synced_registry_path(&db_root, &registry.handle)?;

                let all_sub_repos = if repo_path.exists() {
                    fs::read_dir(&repo_path)?
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry.path().is_dir() && entry.file_name() != ".git"
                        })
                        .map(|entry| {
                            entry.file_name().to_string_lossy().into_owned()
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                (
                    repo_path,
                    all_sub_repos,
                    false,
                    Some(registry.handle.clone())
                )
            } else {
                // The handle is neither the default nor an added registry. If
                // it corresponds to a known built-in registry, guide the user
                // to add it.
                if let Some(builtin) = zoi_core::builtin::registry::get(h) {
                    return Err(anyhow!(
                        "This package is from registry '{}' which you haven't \
                         added. Run 'zoi sync add {}' to add it.",
                        builtin.handle,
                        builtin.handle
                    ));
                }
                return Err(anyhow!("Registry with handle '{h}' not found."));
            }
        } else {
            let default_registry = config
                .default_registry
                .as_ref()
                .ok_or_else(|| anyhow!("No default registry set."))?;

            let default_handle = default_registry.handle.clone();
            // The project's copy, else the global one, else (on a sysroot or
            // as root) the host's.
            let default_path = synced_registry_path(&db_root, &default_handle)?;

            let (registry_path, effective_handle) = if default_path.exists()
                && (default_path.join("repo.yaml").exists()
                    || default_path.join("packages.json").exists()
                    || zoi_purl::fetched_registry(&default_handle).as_ref()
                        == Some(&default_path))
            {
                (default_path, default_handle)
            } else {
                let mut found_path = default_path.clone();
                let mut found_handle = default_handle.clone();
                let mut found = false;

                // Never a project's database: it holds the registries the
                // project declares, and taking the first of them as the
                // default would resolve `@core/x` from a project's own
                // registry.
                let global_root = global_db_root()?;
                let roots_to_check = if host_registry_fallback() {
                    // When running inside a sysroot, sync targets the
                    // System scope, so the synced registry may live in the
                    // system DB root rather than the user DB root.
                    let mut roots = vec![global_root];
                    roots.extend(get_host_db_roots()?);
                    roots.push(zoi_core::utils::get_db_base_dir(
                        zoi_core::types::Scope::System
                    )?);
                    roots.dedup();
                    roots
                } else {
                    vec![global_root]
                };

                for root in roots_to_check {
                    if let Ok(entries) = fs::read_dir(&root) {
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if !path.is_dir() {
                                continue;
                            }
                            let name = entry.file_name();
                            if name == ".git" {
                                continue;
                            }
                            let candidate = name.to_string_lossy().to_string();
                            let candidate_path = root.join(&candidate);
                            if candidate_path.join("repo.yaml").exists()
                                || candidate_path.join("packages.json").exists()
                            {
                                found_path = candidate_path;
                                found_handle = candidate;
                                found = true;
                                break;
                            }
                        }
                    }
                    if found {
                        break;
                    }
                }

                if !found {
                    return Err(anyhow!(
                        "No synced registries found. Please run 'zoi sync' to \
                         download the package database."
                    ));
                }
                (found_path, found_handle)
            };

            (registry_path, config.repos, true, Some(effective_handle))
        };

    if !registry_db_path.exists() {
        return Err(anyhow!(
            "Registry '{}' is not synced. Please run 'zoi sync' to download \
             the package database.",
            registry_handle.unwrap_or_else(|| "default".to_string())
        ));
    }

    let repos_to_search = if let Some(r) = &request.repo {
        vec![r.clone()]
    } else {
        search_repos
    };

    let mut found_packages = Vec::new();
    // Why the first recipe with this name that cannot be used cannot.
    let mut broken = None;
    let mut look_at = |path: PathBuf, repo_name: &str| {
        if !path.exists() {
            return;
        }
        match process_found_package(
            path.clone(),
            Some((registry_handle.as_deref().unwrap_or_default(), request)),
            repo_name,
            is_default_registry,
            &registry_db_path,
            scope,
            quiet
        ) {
            Ok(found) => found_packages.push(found),
            Err(e) => {
                broken.get_or_insert_with(|| {
                    e.context(format!(
                        "The recipe of '{}' cannot be used: {}",
                        request.name,
                        path.display()
                    ))
                });
            }
        }
    };

    if request.name.contains('/') {
        let pkg_name = Path::new(&request.name)
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("Invalid package path: {}", request.name))?;

        for repo_name in &repos_to_search {
            let path = registry_db_path
                .join(repo_name)
                .join(&request.name)
                .join(format!("{pkg_name}.pkg.lua"));
            look_at(path, repo_name);
        }
    } else {
        for repo_name in &repos_to_search {
            let pkg_dir_path =
                registry_db_path.join(repo_name).join(&request.name);
            let pkg_file_path =
                pkg_dir_path.join(format!("{}.pkg.lua", request.name));
            look_at(pkg_file_path, repo_name);
        }
    }
    // Not another package that provides the name, and not "not found".
    if found_packages.is_empty()
        && let Some(e) = broken
    {
        return Err(e);
    }

    let by_name = !found_packages.is_empty();
    // A dependency on a plain name is met by a provider too, which goes
    // first when it is installed or being installed. With a version, it means
    // the versions of the package itself.
    let providers_too = asked.dependency
        && request.repo.is_none()
        && request.version_spec.is_none();
    if !by_name || providers_too {
        // The recipes that may provide the name: those the last sync's index
        // mentions it in, else (no usable index) every recipe.
        let indexed =
            indexed_provider_candidates(&registry_db_path, &request.name);
        for repo_name in &repos_to_search {
            let repo_path = registry_db_path.join(repo_name);
            if !repo_path.is_dir() {
                continue;
            }
            let recipes: Vec<PathBuf> = match &indexed {
                Some(candidates) => candidates
                    .iter()
                    .filter(|path| {
                        path.starts_with(&repo_path) && path.is_file()
                    })
                    .cloned()
                    .collect(),
                None => WalkDir::new(&repo_path)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                    .filter(|e| {
                        e.file_type().is_file()
                            && e.file_name()
                                .to_string_lossy()
                                .ends_with(".pkg.lua")
                    })
                    .map(walkdir::DirEntry::into_path)
                    .collect()
            };
            for recipe in recipes {
                let parsed = if indexed.is_some() {
                    parse_recipe(&recipe, None, scope, true)
                } else {
                    // Nobody asked for most of these.
                    zoi_lua::parser::parse_lua_package_for_index(
                        &recipe.to_string_lossy()
                    )
                };
                if let Ok(pkg) = parsed
                    && default_install_provides(&pkg).is_some_and(|provides| {
                        // The requested name is in lowercase.
                        provides.iter().any(|provided| {
                            provided.eq_ignore_ascii_case(&request.name)
                        })
                    })
                {
                    let major_repo = repo_name
                        .split('/')
                        .next()
                        .unwrap_or_default()
                        .to_lowercase();
                    let repo_config =
                        config::read_repo_config(&registry_db_path).ok();
                    let repo_type = if let Some(ref cfg) = repo_config {
                        cfg.repos
                            .iter()
                            .find(|r| r.name == major_repo)
                            .map_or_else(
                                || "unofficial".to_string(),
                                |r| r.repo_type.clone()
                            )
                    } else {
                        "unofficial".to_string()
                    };
                    let source_type =
                        if is_default_registry && repo_type == "official" {
                            SourceType::OfficialRepo
                        } else {
                            SourceType::UntrustedRepo(repo_name.clone())
                        };
                    found_packages.push(FoundPackage {
                        path: recipe.clone(),
                        source_type,
                        repo_name: pkg.repo.clone(),
                        repo_type,
                        description: pkg.description,
                        license: pkg.license,
                        size: pkg.installed_size,
                        renamed_sub: None
                    });
                }
            }
        }
    }

    // A package that was moved, renamed or retired: its old ID resolves to
    // the package that replaces it, or fails with the reason it was retired.
    let mut moved_to = None;
    if found_packages.is_empty() {
        let handle = registry_handle.as_deref().unwrap_or_default();
        let repo = request.repo.as_deref();
        let sub = request.sub_package.as_deref();
        if let Some(obsolete) = crate::moved::find_obsolete(
            &registry_db_path,
            handle,
            repo,
            &request.name,
            sub
        )?
        .into_iter()
        .next()
        {
            return Err(Code::NotFound.mark(anyhow!(
                "Package '{}' is obsolete{}: {}",
                obsolete.matcher.id(),
                obsolete
                    .date
                    .as_deref()
                    .map(|d| format!(" since {d}"))
                    .unwrap_or_default(),
                obsolete.reason
            )));
        }
        let replacements = crate::moved::find_replacements(
            &registry_db_path,
            handle,
            repo,
            &request.name,
            sub
        );
        match replacements.as_slice() {
            [] => {}
            [replacement] => {
                let new_id = replacement.new_id(sub);
                if !quiet {
                    println!(
                        "{} {} was moved to {new_id}.",
                        "::".bold().yellow(),
                        replacement.entry.matcher.id()
                    );
                }
                moved_to = Some(new_id);
                found_packages.push(process_found_package(
                    replacement.recipe.clone(),
                    None,
                    &replacement.pkg.repo,
                    is_default_registry,
                    &registry_db_path,
                    scope,
                    quiet
                )?);
            }
            several => {
                return Err(Code::NotFound.mark(anyhow!(
                    "Package '{}' was replaced by several packages: {}. \
                     Install the one you need.",
                    request.name,
                    several
                        .iter()
                        .map(|r| r.new_id(sub))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
    }

    // A repository and one nested in it can both be searched.
    let mut seen = HashSet::new();
    found_packages.retain(|p| seen.insert(p.path.clone()));
    let plain_id = |p: &FoundPackage| {
        format!("@{}/{}", p.repo_name, name_from_file(&p.path))
    };
    let id_of = |p: &FoundPackage| match p
        .renamed_sub
        .as_ref()
        .or(request.sub_package.as_ref())
    {
        Some(sub) => format!("{}:{sub}", plain_id(p)),
        None => plain_id(p)
    };

    if found_packages.is_empty() {
        if let Some(repo) = &request.repo {
            Err(Code::NotFound.mark(anyhow!(
                "Package '{}' not found in repository '@{}'.",
                request.name,
                repo
            )))
        } else {
            Err(Code::NotFound.mark(anyhow!(
                "Package '{}' not found in any active repositories.",
                request.name
            )))
        }
    } else if found_packages.len() == 1 {
        let chosen = found_packages.first().ok_or_else(|| {
            anyhow!("Found packages list is unexpectedly empty")
        })?;

        // One of its sub-packages has another name now.
        let renamed = chosen.renamed_sub.is_some() && moved_to.is_none();
        if renamed && !quiet {
            println!(
                "{} {}:{} was moved to {}.",
                "::".bold().yellow(),
                plain_id(chosen),
                request.sub_package.as_deref().unwrap_or_default(),
                id_of(chosen)
            );
        }

        Ok(ResolvedSource {
            path: chosen.path.clone(),
            source_type: chosen.source_type.clone(),
            repo_name: Some(chosen.repo_name.clone()),
            repo_type: Some(chosen.repo_type.clone()),
            registry_handle: registry_handle.clone(),
            sharable_manifest: None,
            git_sha: None,
            moved_to: moved_to
                .or_else(|| (!by_name || renamed).then(|| id_of(chosen))),
            choice: None
        })
    } else {
        let order = ProviderOrder::new(
            &request.name,
            registry_handle.as_deref(),
            asked.with,
            &registry_db_path,
            &repos_to_search
        );
        found_packages.sort_by_cached_key(|p| {
            order.rank(&p.repo_name, &name_from_file(&p.path))
        });
        let resolved = |chosen: &FoundPackage, picked: bool| ResolvedSource {
            path: chosen.path.clone(),
            source_type: chosen.source_type.clone(),
            repo_name: Some(chosen.repo_name.clone()),
            repo_type: Some(chosen.repo_type.clone()),
            registry_handle: registry_handle.clone(),
            sharable_manifest: None,
            git_sha: None,
            moved_to: Some(id_of(chosen)),
            choice: Some(ProviderChoice {
                wanted: request.name.clone(),
                chosen: plain_id(chosen),
                others: found_packages
                    .iter()
                    .filter(|p| p.path != chosen.path)
                    .map(plain_id)
                    .collect(),
                picked
            })
        };
        let question = (
            registry_db_path.clone(),
            request.repo.clone(),
            request.name.clone()
        );
        let picked = PICKED_RECIPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&question)
            .cloned();
        if let Some(chosen) = found_packages
            .iter()
            .find(|p| Some(&p.path) == picked.as_ref())
        {
            return Ok(resolved(chosen, true));
        }
        if quiet || yes || !std::io::stdin().is_terminal() {
            if by_name && !asked.dependency {
                let ids: Vec<String> =
                    found_packages.iter().map(plain_id).collect();
                return Err(anyhow!(
                    "Several packages are named '{}': {}. Name the one you \
                     want.",
                    request.name,
                    ids.join(", ")
                ));
            }
            let first = found_packages.first().ok_or_else(|| {
                anyhow!("Found packages list is unexpectedly empty")
            })?;
            return Ok(resolved(first, false));
        }

        println!(
            "Found multiple packages named or providing '{}'. Please choose \
             one:",
            request.name.cyan()
        );

        let mut table = Table::new();
        table.load_style(UTF8_FULL);
        table.set_header(vec![
            "#",
            "Package",
            "License",
            "Size",
            "Description",
        ]);

        for (i, p) in found_packages.iter().enumerate() {
            table.add_row(vec![
                (i + 1).to_string(),
                plain_id(p),
                p.license.clone(),
                p.size.map_or_else(
                    || "unknown".to_string(),
                    zoi_core::utils::format_bytes
                ),
                p.description.clone(),
            ]);
        }
        println!("{table}");

        let items: Vec<String> = found_packages.iter().map(plain_id).collect();

        let selection = zoi_core::screen::suspend(|| {
            Select::with_theme(&ColorfulTheme::default())
                .with_prompt("Select a provider")
                .items(&items)
                .default(0)
                .interact()
        })?;

        let chosen = found_packages
            .get(selection)
            .ok_or_else(|| anyhow!("Invalid selection"))?;
        println!("Selected package '{}'", plain_id(chosen));
        PICKED_RECIPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(question, chosen.path.clone());

        Ok(resolved(chosen, true))
    }
}

/// The recipe at `path`, downloaded from a URL.
fn downloaded_recipe(path: PathBuf) -> ResolvedSource {
    ResolvedSource {
        path,
        source_type: SourceType::Url,
        repo_name: None,
        repo_type: None,
        registry_handle: Some("local".to_string()),
        sharable_manifest: None,
        git_sha: None,
        moved_to: None,
        choice: None
    }
}

/// Downloads a package definition from a URL into the cache, and checks it
/// against the hash the URL ends in (`#sha256-<hash>`), if any.
///
/// The cached file is used instead when it has that hash, or was downloaded
/// earlier in this run. Offline, an older one is used with a warning.
///
/// # Errors
///
/// Returns an error if the download fails, the hash does not match, or Zoi
/// is offline and the recipe is not in the cache.
fn download_from_url(url: &str) -> Result<ResolvedSource> {
    let (base_url, expected_hash) = match url.split_once('#') {
        Some((base, hash))
            if hash.starts_with("sha256-") || hash.starts_with("sha512-") =>
        {
            (base, Some(hash))
        }
        _ => (url, None)
    };

    let cache_dir = cache::get_pkgdef_cache_root()?;
    fs::create_dir_all(&cache_dir)?;

    let url_hash = zoi_core::hash::calculate_string_hash(
        base_url,
        zoi_core::hash::DEFAULT_ALGORITHM
    );
    let cache_path = cache_dir.join(format!("{url_hash}.pkg.lua"));
    let this_run =
        (cache_path.clone(), zoi_core::utils::run_cache_generation());

    if cache_path.exists() {
        if let Some(hash) = expected_hash {
            if verify_content_hash(&fs::read(&cache_path)?, hash)? {
                return Ok(downloaded_recipe(cache_path));
            }
        } else if DOWNLOADED_RECIPES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&this_run)
        {
            return Ok(downloaded_recipe(cache_path));
        } else if zoi_core::offline::is_offline() {
            eprintln!(
                "{}: Zoi is in offline mode. Using the copy of {base_url} \
                 downloaded earlier, which may be out of date.",
                "Warning".yellow()
            );
            return Ok(downloaded_recipe(cache_path));
        }
    }
    if zoi_core::offline::is_offline() {
        return Err(anyhow!(
            "Cannot download package definition from URL '{url}': Zoi is in \
             offline mode."
        ));
    }

    println!("Downloading package definition from URL...");
    let client = zoi_core::utils::get_http_client()?;
    let mut attempt = 0u32;
    let mut response = loop {
        attempt += 1;
        match client.get(base_url).send() {
            Ok(resp) => break resp,
            Err(e) => {
                if attempt < 3 {
                    eprintln!(
                        "{}: download failed ({}). Retrying...",
                        "Network".yellow(),
                        e
                    );
                    zoi_core::utils::retry_backoff_sleep(attempt);
                    continue;
                }
                return Err(anyhow!(
                    "Failed to download file after {attempt} attempts: {e}"
                ));
            }
        }
    };
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to download file (HTTP {}): {}",
            response.status(),
            base_url
        ));
    }

    let total_size = response.content_length().unwrap_or(0);
    let live = zoi_core::screen::Live::new("Downloading", 0);
    let step = live.step(zoi_core::download::download_label(base_url));
    step.count_bytes(true);
    step.set_length(total_size);
    step.set_row(true);

    let mut downloaded_bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let bytes_read = response.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        downloaded_bytes.extend_from_slice(
            buffer
                .get(..bytes_read)
                .ok_or_else(|| anyhow!("Buffer slice out of bounds"))?
        );
        step.inc(bytes_read as u64);
    }
    drop(live);

    if let Some(hash) = expected_hash {
        if !verify_content_hash(&downloaded_bytes, hash)? {
            return Err(anyhow!(
                "Integrity verification failed for remote package definition."
            ));
        }
        println!("{} Integrity verified.", "::".green());
    }

    zoi_core::atomic::replace(&cache_path, &downloaded_bytes, 0o644)?;
    DOWNLOADED_RECIPES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(this_run);

    Ok(downloaded_recipe(cache_path))
}

/// Verifies the hash of the given content against a hash specification.
fn verify_content_hash(content: &[u8], hash_spec: &str) -> Result<bool> {
    let (algo, expected_hex) = hash_spec
        .split_once('-')
        .ok_or_else(|| anyhow!("Invalid hash format"))?;
    let actual_hex = match algo {
        "sha256" => {
            let mut hasher = Sha256::new();
            hasher.update(content);
            hex::encode(hasher.finalize())
        }
        "sha512" => {
            let mut hasher = sha2::Sha512::new();
            hasher.update(content);
            hex::encode(hasher.finalize())
        }
        _ => return Err(anyhow!("Unsupported hash algorithm: {algo}"))
    };

    Ok(actual_hex.eq_ignore_ascii_case(expected_hex))
}

/// Downloads content from a URL as a string.
fn download_content_from_url(url: &str) -> Result<String> {
    println!("Downloading from: {}", url.cyan());
    let client = zoi_core::utils::get_http_client()?;
    let mut attempt = 0u32;
    let response = loop {
        attempt += 1;
        match client.get(url).send() {
            Ok(resp) => break resp,
            Err(e) => {
                if attempt < 3 {
                    eprintln!(
                        "{}: download failed ({}). Retrying...",
                        "Network".yellow(),
                        e
                    );
                    zoi_core::utils::retry_backoff_sleep(attempt);
                    continue;
                }
                return Err(anyhow!(
                    "Failed to download from {url} after {attempt} attempts: \
                     {e}"
                ));
            }
        }
    };

    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to download from {} (HTTP {}). Content: {}",
            url,
            response.status(),
            response
                .text()
                .unwrap_or_else(|_| "Could not read response body".to_string())
        ));
    }

    Ok(response.text()?)
}

/// Resolves a version from a JSON URL for a given channel.
///
/// # Errors
///
/// Returns an error if the request fails or the response cannot be parsed.
pub fn resolve_version_from_url(url: &str, channel: &str) -> Result<String> {
    println!(
        "Resolving version for channel '{}' from {}",
        channel.cyan(),
        url.cyan()
    );
    let client = zoi_core::utils::get_http_client()?;
    let mut attempt = 0u32;
    let resp = loop {
        attempt += 1;
        match client.get(url).send() {
            // An error page is not a version.
            Ok(r) if !r.status().is_success() => {
                return Err(anyhow!(
                    "Failed to fetch a version from {url} (HTTP {})",
                    r.status()
                ));
            }
            Ok(r) => match r.text() {
                Ok(t) => break t,
                Err(e) => {
                    if attempt < 3 {
                        eprintln!(
                            "{}: read failed ({}). Retrying...",
                            "Network".yellow(),
                            e
                        );
                        zoi_core::utils::retry_backoff_sleep(attempt);
                        continue;
                    }
                    return Err(anyhow!(
                        "Failed to read response after {attempt} attempts: {e}"
                    ));
                }
            },
            Err(e) => {
                if attempt < 3 {
                    eprintln!(
                        "{}: fetch failed ({}). Retrying...",
                        "Network".yellow(),
                        e
                    );
                    zoi_core::utils::retry_backoff_sleep(attempt);
                    continue;
                }
                return Err(anyhow!(
                    "Failed to fetch after {attempt} attempts: {e}"
                ));
            }
        }
    };
    let json: serde_json::Value = serde_json::from_str(&resp)?;

    if let Some(version) = json
        .get("versions")
        .and_then(|v| v.get(channel))
        .and_then(|c| c.as_str())
    {
        return Ok(version.to_string());
    }

    Err(anyhow!(
        "Failed to extract version for channel '{channel}' from JSON URL: \
         {url}"
    ))
}

/// Resolves a channel name to a concrete version.
///
/// # Errors
///
/// Returns an error if the channel name is not found in the versions map.
pub fn resolve_channel<S: ::std::hash::BuildHasher>(
    versions: &HashMap<String, String, S>,
    channel: &str
) -> Result<String> {
    if let Some(url_or_version) = versions.get(channel) {
        if url_or_version.starts_with("http") {
            resolve_version_from_url(url_or_version, channel)
        } else {
            Ok(url_or_version.clone())
        }
    } else {
        Err(anyhow!("Channel '@{channel}' not found in versions map."))
    }
}

/// Returns the default version for a package: its `stable` channel, or the
/// first channel, or the version its recipe declares.
///
/// A pin (`zoi pin`) does not change it: pins only keep `zoi update` from
/// upgrading a package and choose the version a shim launches.
/// `_registry_handle` is kept for callers.
///
/// # Errors
///
/// Returns an error if the version cannot be determined.
pub fn get_default_version(
    pkg: &types::Package,
    _registry_handle: Option<&str>
) -> Result<String> {
    if let Some(versions) = &pkg.versions {
        if versions.contains_key("stable") {
            return resolve_channel(versions, "stable");
        }
        let mut channels: Vec<_> = versions.keys().collect();
        channels.sort();
        if let Some(channel) = channels.first() {
            println!(
                "No 'stable' channel found, using first available channel: \
                 '@{}'",
                channel.cyan()
            );
            return resolve_channel(versions, channel);
        }
        return Err(anyhow!(
            "Package has a 'versions' map but no versions were found in it."
        ));
    }

    if let Some(ver) = &pkg.version {
        if ver.starts_with("http") {
            let client = zoi_core::utils::get_http_client()?;
            let mut attempt = 0u32;
            let resp = loop {
                attempt += 1;
                match client.get(ver).send() {
                    // An error page is not a version.
                    Ok(r) if !r.status().is_success() => {
                        return Err(anyhow!(
                            "Failed to fetch a version from {ver} (HTTP {})",
                            r.status()
                        ));
                    }
                    Ok(r) => match r.text() {
                        Ok(t) => break t,
                        Err(e) => {
                            if attempt < 3 {
                                eprintln!(
                                    "{}: read failed ({}). Retrying...",
                                    "Network".yellow(),
                                    e
                                );
                                zoi_core::utils::retry_backoff_sleep(attempt);
                                continue;
                            }
                            return Err(anyhow!(
                                "Failed to read response after {attempt} \
                                 attempts: {e}"
                            ));
                        }
                    },
                    Err(e) => {
                        if attempt < 3 {
                            eprintln!(
                                "{}: fetch failed ({}). Retrying...",
                                "Network".yellow(),
                                e
                            );
                            zoi_core::utils::retry_backoff_sleep(attempt);
                            continue;
                        }
                        return Err(anyhow!(
                            "Failed to fetch after {attempt} attempts: {e}"
                        ));
                    }
                }
            };
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&resp) {
                if let Some(version) = json
                    .get("versions")
                    .and_then(|v| v.get("stable"))
                    .and_then(|s| s.as_str())
                {
                    return Ok(version.to_string());
                }

                if let Some(tag) = json
                    .get("latest")
                    .and_then(|l| l.get("production"))
                    .and_then(|p| p.get("tag"))
                    .and_then(|t| t.as_str())
                {
                    return Ok(tag.to_string());
                }
                return Err(anyhow!(
                    "Could not determine a version from the JSON content at \
                     {ver}"
                ));
            }
            return Ok(resp.trim().to_string());
        }
        return Ok(ver.clone());
    }

    Err(anyhow!(
        "Could not determine a version for package '{}'.",
        pkg.name
    ))
}

/// Whether `spec` is written like a channel (`stable`, `lts`, `nightly`), not
/// like a version.
#[must_use]
pub fn is_channel_name(spec: &str) -> bool {
    spec.starts_with(|c: char| c.is_ascii_alphabetic())
        && !(spec.starts_with('v')
            && spec
                .get(1..2)
                .is_some_and(|c| c.starts_with(|c: char| c.is_ascii_digit())))
        && spec
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Whether the channel `name` means the version a package has when none is
/// asked for: every package has these, whether it lists them or not.
#[must_use]
pub fn is_default_channel(name: &str) -> bool {
    matches!(name, "stable" | "latest")
}

/// The version the channel `name` of `pkg` stands for. A version can be
/// written like one (`r42`).
///
/// # Errors
///
/// Returns an error if `pkg` has no such channel, or its version cannot be
/// looked up.
fn resolve_named_channel(
    pkg: &types::Package,
    name: &str,
    registry_handle: Option<&str>
) -> Result<String> {
    if let Some(versions) = &pkg.versions
        && versions.contains_key(name)
    {
        return resolve_channel(versions, name);
    }
    let own = get_default_version(pkg, registry_handle)?;
    let full = zoi_core::version::file_version(pkg.epoch, &own, &pkg.revision);
    if is_default_channel(name) || own == name || full == name {
        return Ok(own);
    }
    let mut channels: Vec<&str> = pkg
        .versions
        .iter()
        .flatten()
        .map(|(c, _)| c.as_str())
        .collect();
    channels.sort_unstable();
    Err(Code::NotFound.mark(anyhow!(
        "No such version: {} {name} (the newest is {own}{}).",
        pkg.name,
        if channels.is_empty() {
            String::new()
        } else {
            format!("; its channels are {}", channels.join(", "))
        }
    )))
}

/// The `name@channel` requests already reported as channels.
static REPORTED_CHANNELS: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Returns the specific version to install based on a version specification.
fn get_version_for_install(
    pkg: &types::Package,
    version_spec: Option<&String>,
    registry_handle: Option<&str>
) -> Result<String> {
    if let Some(spec) = version_spec {
        if let Some(channel) = spec.strip_prefix('@') {
            return resolve_named_channel(pkg, channel, registry_handle);
        }

        if let Some(versions) = &pkg.versions
            && versions.contains_key(spec)
        {
            // A package is resolved more than once (the request, then the
            // solved graph): say so the first time only.
            let first = REPORTED_CHANNELS.lock().map_or(true, |mut seen| {
                seen.insert(format!("{}@{spec}", pkg.name))
            });
            if first {
                println!("Found '{}' as a channel, resolving...", spec.cyan());
            }
            return resolve_channel(versions, spec);
        }

        // A recipe in a file may take any version it is given.
        let is_published =
            registry_handle.is_some_and(|handle| handle != "local");
        if is_published && is_channel_name(spec) {
            return resolve_named_channel(pkg, spec, registry_handle);
        }
        return Ok(spec.clone());
    }

    get_default_version(pkg, registry_handle)
}

/// A version request split into the version to evaluate the recipe with and
/// the build it pins, read from the right: `1.29.26-2` pins revision 2 of
/// 1.29.26 and `1_2.0-1` also epoch 1.
struct VersionPin {
    /// The upstream version.
    version: String,
    /// The pinned revision, if the request named one.
    revision: Option<String>,
    /// The pinned epoch, if the request named one.
    epoch: Option<u32>
}

/// Splits an explicit version request into version, revision and epoch.
///
/// A trailing `-<integer>` is a revision unless the whole request is a
/// version the package already offers (its current version or one of its
/// channels), so versions that end in `-N` themselves still work. Channels
/// (`@nightly`) are never split.
fn split_version_pin(
    pkg: &types::Package,
    spec: &str,
    resolved: &str,
    registry_handle: Option<&str>
) -> VersionPin {
    let plain = VersionPin {
        version: resolved.to_string(),
        revision: None,
        epoch: None
    };
    // Only a channel stands for something else than what was asked for.
    let is_channel = resolved != spec
        || pkg.versions.as_ref().is_some_and(|v| v.contains_key(spec));
    if is_channel {
        return plain;
    }
    let offered = get_default_version(pkg, registry_handle)
        .ok()
        .into_iter()
        .chain(pkg.versions.iter().flat_map(|v| v.values().cloned()))
        .any(|v| v == spec);
    if offered {
        return plain;
    }
    let (epoch, rest) = zoi_core::version::split_epoch(spec);
    // Pinned only when the request carried an `epoch_` prefix.
    let epoch = (rest.len() != spec.len()).then_some(epoch);
    match zoi_core::version::split_revision(rest) {
        (version, Some(revision)) => VersionPin {
            version: version.to_string(),
            revision: Some(revision.to_string()),
            epoch
        },
        (version, None) => VersionPin {
            version: version.to_string(),
            revision: None,
            epoch
        }
    }
}

/// Resolves the requested version specification from a source string.
///
/// # Errors
///
/// Returns an error if the source string format is invalid or if resolution
/// fails.
pub fn resolve_requested_version_spec(
    source_str: &str,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<Option<String>> {
    let request = parse_source_string(source_str)?;
    let Some(_) = request.version_spec else {
        return Ok(None);
    };

    let resolved_source = resolve_source(source_str, scope, quiet, yes)?;
    let mut pkg = parse_recipe(&resolved_source.path, None, scope, quiet)?;

    if let Some(repo_name) = resolved_source.repo_name {
        pkg.repo = repo_name;
    }

    let resolved = get_version_for_install(
        &pkg,
        request.version_spec.as_ref(),
        resolved_source.registry_handle.as_deref()
    )?;
    // A pinned build (`1.29.26-2`) still names the version 1.29.26.
    let version = match request.version_spec.as_deref() {
        Some(spec) => {
            split_version_pin(
                &pkg,
                spec,
                &resolved,
                resolved_source.registry_handle.as_deref()
            )
            .version
        }
        None => resolved
    };
    Ok(Some(version))
}

/// The key [`resolve_source`] keeps a lookup under. A registry lookup reads
/// the registry handle, repository, name and sub-package only (the version
/// is picked from the recipe afterwards), so `@core/glibc`,
/// `#zoidberg@core/glibc@2.44` and the other spellings the solver meets
/// share one lookup. Any other source (a file, a URL, git, a manifest) is
/// kept under the source as written.
fn source_cache_key(source: &str) -> String {
    let registry_lookup = !(source.ends_with(".manifest.json")
        || source.ends_with(".manifest.yaml")
        || is_url(source)
        || source.starts_with("#git@")
        || split_explicit_file_source(source).is_some());
    if registry_lookup
        && let Ok(request) = parse_source_string(source)
        && !request
            .handle
            .as_deref()
            .is_some_and(|handle| handle.starts_with("git:"))
    {
        return format!(
            "\u{1}{:?}\u{1}{:?}\u{1}{}\u{1}{:?}",
            request.handle, request.repo, request.name, request.sub_package
        );
    }
    source.to_string()
}

/// Resolves a source identifier into a concrete local path to a `.pkg.lua`
/// file.
///
/// This is the primary entry point for package discovery. It handles:
/// - Parsing the source string (e.g. #reg@repo/name@version).
/// - Deciding if the source is a local file, a URL, or a registry-backed
///   package.
/// - Recursively following 'alt' references if the package definition points
///   elsewhere.
/// - Confirming trust for untrusted sources (URLs/local files).
///
/// # Errors
///
/// Returns an error if resolution fails or if an untrusted source is rejected.
pub fn resolve_source(
    source: &str,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedSource> {
    let resolved =
        resolve_source_for(source, Asked::default(), scope, quiet, yes)?;
    if let Some(choice) = &resolved.choice {
        choice.announce();
    }
    Ok(resolved)
}

/// [`resolve_source`] for a source that is a dependency or part of a
/// transaction (see [`Asked`]). A choice among several packages is not
/// announced: the caller may still make another one.
///
/// # Errors
///
/// Returns an error if resolution fails or if an untrusted source is rejected.
pub fn resolve_source_for(
    source: &str,
    asked: Asked<'_>,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedSource> {
    let (config, config_token) =
        config::read_config_versioned().unwrap_or_default();
    let max_depth = config.max_resolution_depth.unwrap_or(7);
    // Registry lookups are reused for the run: the solver resolves the same
    // sources many times. The key holds everything the lookup reads (the
    // configuration's state through its token); a result is reused only
    // while its recipe is unchanged.
    // What a plain name stands for differs between a dependency and a typed
    // name.
    let reusable = !asked.dependency
        || parse_source_string(source).is_ok_and(|r| r.repo.is_some());
    let key = config_token
        .filter(|_| reusable)
        .zip(get_db_root().ok())
        .map(|(token, db_root)| {
            (
                source_cache_key(source),
                format!("{scope:?}"),
                zoi_core::sysroot::get_sysroot(),
                db_root,
                token,
                zoi_core::utils::run_cache_generation(),
                crate::older::number()
            )
        });
    let cached = key.as_ref().and_then(|key| {
        RESOLVED_SOURCES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .filter(|(hit, stamp)| FileStamp::of(&hit.path) == Some(*stamp))
            .map(|(hit, _)| hit.clone())
    });
    let mut resolved = if let Some(hit) = cached {
        hit
    } else {
        let loaded_at = std::time::SystemTime::now();
        let resolved = resolve_source_recursive(
            source, asked, 0, max_depth, scope, quiet, yes
        )?;
        if let Some(key) = key
            && matches!(
                resolved.source_type,
                SourceType::OfficialRepo | SourceType::UntrustedRepo(_)
            )
            && resolved.sharable_manifest.is_none()
            && resolved.choice.is_none()
            && let Some(stamp) = FileStamp::of(&resolved.path)
            && stamp.settled_before(loaded_at)
        {
            RESOLVED_SOURCES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, (resolved.clone(), stamp));
        }
        resolved
    };
    if let Some(older) = crate::older::recipe(&resolved.path) {
        resolved.path = older;
    }

    if !quiet {
        let confirmation_key = match &resolved.source_type {
            SourceType::LocalFile => Some(
                resolved
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| resolved.path.clone())
                    .to_string_lossy()
                    .to_string()
            ),
            SourceType::Url => Some(source.to_string()),
            _ => None
        };

        let confirmation_key = if let Some(key) = confirmation_key {
            let confirmed =
                CONFIRMED_UNTRUSTED_SOURCES.lock().map_err(|e| {
                    anyhow!("Failed to lock trust confirmation cache: {e}")
                })?;
            if confirmed.contains(&key) {
                None
            } else {
                Some(key)
            }
        } else {
            None
        };

        if let Some(key) = confirmation_key {
            zoi_core::utils::confirm_untrusted_source(
                &resolved.source_type,
                yes
            )?;
            let mut confirmed =
                CONFIRMED_UNTRUSTED_SOURCES.lock().map_err(|e| {
                    anyhow!("Failed to lock trust confirmation cache: {e}")
                })?;
            confirmed.insert(key);
        }
    }

    if let Ok(_request) = parse_source_string(source)
        && !matches!(
            &resolved.source_type,
            SourceType::LocalFile | SourceType::Url
        )
        && let Some(_repo_name) = &resolved.repo_name
    {}

    Ok(resolved)
}

/// Resolves a package and its version from a source string.
///
/// # Errors
///
/// Returns an error if parsing or resolution fails.
pub fn resolve_package_and_version(
    source_str: &str,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedPackage> {
    // The dependency solver asks about the same packages many times, and
    // each resolution evaluates the recipe twice. A recipe does not change
    // during one run, so the result is reused; the sysroot is part of the
    // key, as a target root resolves against its own registries.
    let key = (
        source_str.to_string(),
        format!("{scope:?}"),
        zoi_core::sysroot::get_sysroot(),
        zoi_core::utils::run_cache_generation(),
        crate::older::number()
    );
    let cache = RESOLVED_PACKAGES.get_or_init(Mutex::default);
    // A recipe fetched from a URL can live in a temporary file that is gone
    // by now: only reuse a result whose recipe is still there.
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .filter(|hit| hit.3.exists())
    {
        return Ok(hit.clone());
    }
    let resolved =
        resolve_package_and_version_uncached(source_str, scope, quiet, yes)?;
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, resolved.clone());
    Ok(resolved)
}

/// The prebuilt archives of `name`, whose archives have the folder `folder`
/// ([`zoi_core::cache::archive_folder`]), at the full version `full_version`
/// in the archive cache (`{name}-{full_version}-{platform}[.sub].zpa`): the
/// `{platform}[.sub]` of each.
fn cached_builds(folder: &Path, name: &str, full_version: &str) -> Vec<String> {
    let prefix = format!("{name}-{full_version}-");
    zoi_core::cache::cached_names(folder)
        .into_iter()
        .filter_map(|file_name| {
            let build =
                file_name.strip_prefix(&prefix)?.strip_suffix(".zpa")?;
            build
                .starts_with(|c: char| c.is_ascii_alphabetic())
                .then(|| build.to_string())
        })
        .collect()
}

/// Whether the archive cache holds a prebuilt archive of `name`, whose
/// archives have the folder `folder`, at the full version `full_version`, or
/// of one of its sub-packages.
pub fn cached_build_exists(
    folder: &Path,
    name: &str,
    full_version: &str
) -> bool {
    !cached_builds(folder, name, full_version).is_empty()
}

/// Whether the archive cache holds `name` at the full version `full_version`
/// in one piece: that build is from before the package was split.
fn is_cached_whole(folder: &Path, name: &str, full_version: &str) -> bool {
    let builds = cached_builds(folder, name, full_version);
    !builds.is_empty() && builds.iter().all(|build| !build.contains('.'))
}

/// Makes `pkg`, read from the recipe of the split package, the package in one
/// piece that an earlier build was.
fn put_together(pkg: &mut types::Package) {
    pkg.sub_packages = None;
    pkg.main_subs = None;
    if let Some(types::DependencyGroup::Complex(runtime)) = pkg
        .dependencies
        .as_mut()
        .and_then(|dependencies| dependencies.runtime.as_mut())
    {
        runtime.sub_packages = None;
    }
}

/// What [`resolve_package_and_version`] returns: the package, its version,
/// the shared install manifest (if any), the recipe path, the registry
/// handle, the repository type and the registry's git revision.
pub type ResolvedPackage = (
    types::Package,
    String,
    Option<types::SharableInstallManifest>,
    PathBuf,
    Option<String>,
    Option<String>,
    Option<String>
);

/// Identifies one resolution: source, scope, sysroot, run cache generation (a
/// sync or configuration write starts a new one) and view of older builds.
type PackageKey = (String, String, Option<PathBuf>, u64, u64);

/// Packages resolved during this run.
static RESOLVED_PACKAGES: std::sync::OnceLock<
    Mutex<HashMap<PackageKey, ResolvedPackage>>
> = std::sync::OnceLock::new();

/// [`resolve_package_and_version`] without the per-run cache.
fn resolve_package_and_version_uncached(
    source_str: &str,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedPackage> {
    let request = parse_source_string(source_str)?;
    let resolved_source = resolve_source(source_str, scope, quiet, yes)?;
    let registry_handle = resolved_source.registry_handle.clone();
    let repo_type = resolved_source.repo_type.clone();
    let pkg_lua_path = resolved_source.path.clone();
    let git_sha = resolved_source.git_sha.clone();

    let pkg_template = parse_recipe(&resolved_source.path, None, scope, quiet)?;

    let mut pkg_with_repo = pkg_template;
    if let Some(repo_name) = resolved_source.repo_name.clone() {
        pkg_with_repo.repo = repo_name;
    }

    let resolved_version = get_version_for_install(
        &pkg_with_repo,
        request.version_spec.as_ref(),
        registry_handle.as_deref()
    )?;
    // `@pkg@1.29.26-2` pins a build: the recipe sees the version, and the
    // registry's revision (and epoch) must match the pin.
    let pin = match request.version_spec.as_deref() {
        Some(spec) => split_version_pin(
            &pkg_with_repo,
            spec,
            &resolved_version,
            registry_handle.as_deref()
        ),
        None => VersionPin {
            version: resolved_version,
            revision: None,
            epoch: None
        }
    };
    let version_string = pin.version.clone();

    // For its own version the recipe has just been read: it says the same
    // when it is asked for that one, as the registry's index relies on too.
    // One with channels may only know its version when it is told.
    let mut pkg = if pkg_with_repo.versions.is_none()
        && pkg_with_repo.version.as_ref() == Some(&version_string)
    {
        pkg_with_repo.clone()
    } else {
        parse_recipe(
            &resolved_source.path,
            Some(&version_string),
            scope,
            quiet
        )?
    };
    if let Some(repo_name) = resolved_source.repo_name.clone() {
        pkg.repo = repo_name;
    }
    pkg.version = Some(version_string.clone());

    let folder = zoi_core::cache::archive_folder(
        registry_handle
            .as_deref()
            .unwrap_or(zoi_core::cache::UNNAMED_REGISTRY),
        &pkg.repo
    );

    // An earlier build the registry has moved on from can still be
    // installed from its archive when that is in the cache (as `zoi
    // downgrade` offers it).
    if let Some(revision) = &pin.revision {
        let is_cached = |epoch: u32| {
            cached_build_exists(
                &folder,
                &pkg.name,
                &zoi_core::version::file_version(
                    epoch,
                    &version_string,
                    revision
                )
            )
        };
        let epoch = pin.epoch.unwrap_or(pkg.epoch);
        if (epoch != pkg.epoch || *revision != pkg.revision) && is_cached(epoch)
        {
            pkg.epoch = epoch;
            pkg.revision.clone_from(revision);
        } else if pin.epoch.is_none()
            && pkg.epoch != 0
            && pkg_with_repo.version.as_ref() != Some(&version_string)
            && !is_cached(pkg.epoch)
            && is_cached(0)
        {
            // From before the package had an epoch, which full versions
            // leave out.
            pkg.epoch = 0;
            pkg.revision.clone_from(revision);
        }
    }
    let other_revision =
        pin.revision.as_ref().is_some_and(|r| *r != pkg.revision);
    let other_epoch = pin.epoch.is_some_and(|e| e != pkg.epoch);
    if other_revision || other_epoch {
        return Err(anyhow!(
            "'{source_str}' asks for build {} of '{}', but the registry has \
             {}.",
            zoi_core::version::file_version(
                pin.epoch.unwrap_or(pkg.epoch),
                &version_string,
                pin.revision.as_deref().unwrap_or(&pkg.revision)
            ),
            pkg.name,
            zoi_core::version::file_version(
                pkg.epoch,
                &version_string,
                &pkg.revision
            )
        ));
    }

    // One of its sub-packages had another name in that build.
    if pin.revision.is_some()
        && let Some(old) = request.sub_package.as_deref()
        && let Some(new) = crate::moved::renamed_sub(
            &pkg,
            registry_handle.as_deref().unwrap_or_default(),
            Some(old)
        )
        && cached_builds(
            &folder,
            &pkg.name,
            &zoi_core::version::file_version(
                pkg.epoch,
                &version_string,
                &pkg.revision
            )
        )
        .iter()
        .any(|build| build.split_once('.').is_some_and(|(_, sub)| sub == old))
    {
        crate::moved::restore_sub_name(&mut pkg, &new, old);
    }

    if pin.revision.is_some()
        && request.sub_package.is_none()
        && pkg.sub_packages.as_ref().is_some_and(|s| !s.is_empty())
        && is_cached_whole(
            &folder,
            &pkg.name,
            &zoi_core::version::file_version(
                pkg.epoch,
                &version_string,
                &pkg.revision
            )
        )
    {
        put_together(&mut pkg);
    }

    let registry_handle = resolved_source.registry_handle.clone();

    Ok((
        pkg,
        version_string,
        resolved_source.sharable_manifest,
        pkg_lua_path,
        registry_handle,
        repo_type,
        git_sha
    ))
}

/// Recursively resolves a source identifier.
fn resolve_source_recursive(
    source: &str,
    asked: Asked<'_>,
    depth: u8,
    max_depth: u8,
    scope: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<ResolvedSource> {
    if max_depth > 0 && depth > max_depth {
        let msg = format!(
            "Resolution depth {depth} exceeds limit {max_depth}. Potential \
             circular 'alt' reference."
        );
        if quiet
            || !zoi_core::utils::ask_for_confirmation(
                &format!("{msg} Continue anyway?"),
                false
            )
        {
            return Err(anyhow!("Exceeded max resolution depth."));
        }
    }

    if source.ends_with(".manifest.json") || source.ends_with(".manifest.yaml")
    {
        let path = PathBuf::from(source);
        if !path.exists() {
            if path.is_relative() {
                zoi_core::utils::current_dir()?;
            }
            return Err(anyhow!("Local file not found at '{source}'"));
        }
        println!("Using local sharable manifest file: {}", path.display());
        let content = fs::read_to_string(&path)?;
        let sharable_manifest: types::SharableInstallManifest =
            if source.ends_with(".manifest.json") {
                serde_json::from_str(&content)?
            } else {
                serde_yaml::from_str(&content)?
            };
        let new_source = format!(
            "#{}@{}/{}@{}",
            sharable_manifest.registry_handle,
            sharable_manifest.repo,
            sharable_manifest.name,
            sharable_manifest.version
        );
        let mut resolved_source = resolve_source_recursive(
            &new_source,
            asked,
            depth + 1,
            max_depth,
            scope,
            quiet,
            yes
        )?;
        resolved_source.sharable_manifest = Some(sharable_manifest);
        return Ok(resolved_source);
    }

    let url = split_url_source(source).map(|(url, _, _)| url);
    let path_part = split_explicit_file_source(source).map(|(path, _, _)| path);

    let request = parse_source_string(source)?;

    if let Some(handle) = &request.handle
        && handle.starts_with("git:")
    {
        if zoi_core::offline::is_offline() {
            return Err(anyhow!(
                "Cannot resolve remote git repo '{handle}': Zoi is in offline \
                 mode."
            ));
        }
        let git_source = handle.strip_prefix("git:").ok_or_else(|| {
            anyhow!("Handle '{handle}' unexpectedly missing 'git:' prefix")
        })?;
        println!(
            "Warning: using remote git repo '{}' not from official Zoi \
             database.",
            git_source.yellow()
        );

        let (host, repo_path) =
            git_source.split_once('/').ok_or_else(|| {
                anyhow!("Invalid git source format. Expected host/owner/repo.")
            })?;

        let (base_url, branch_sep) = match host {
            "github.com" => (
                format!("https://raw.githubusercontent.com/{repo_path}"),
                "/"
            ),
            "gitlab.com" => {
                (format!("https://gitlab.com/{repo_path}/-/raw"), "/")
            }
            "codeberg.org" => {
                (format!("https://codeberg.org/{repo_path}/raw/branch"), "/")
            }
            _ => return Err(anyhow!("Unsupported git host: {host}"))
        };

        let (_, branch) = {
            let mut last_error = None;
            let mut content = None;
            for b in ["main", "master"] {
                let repo_yaml_url =
                    format!("{base_url}{branch_sep}{b}/repo.yaml");
                match download_content_from_url(&repo_yaml_url) {
                    Ok(c) => {
                        content = Some((c, b.to_string()));
                        break;
                    }
                    Err(e) => {
                        last_error = Some(e);
                    }
                }
            }
            content.ok_or_else(|| {
                last_error.unwrap_or_else(|| {
                    anyhow!("Could not find repo.yaml on main or master branch")
                })
            })?
        };

        let full_pkg_path = if let Some(r) = &request.repo {
            format!("{}/{}", r, request.name)
        } else {
            request.name.clone()
        };

        let pkg_name = Path::new(&full_pkg_path)
            .file_name()
            .ok_or_else(|| anyhow!("Invalid package path: {full_pkg_path}"))?
            .to_str()
            .ok_or_else(|| {
                anyhow!("Package name contains invalid UTF-8: {full_pkg_path}")
            })?;
        let pkg_lua_filename = format!("{pkg_name}.pkg.lua");
        let pkg_lua_path_in_repo =
            Path::new(&full_pkg_path).join(pkg_lua_filename);

        let pkg_lua_url = format!(
            "{}{}{}/{}",
            base_url,
            branch_sep,
            branch,
            zoi_core::utils::with_forward_slashes(
                pkg_lua_path_in_repo.to_str().ok_or_else(|| anyhow!(
                    "Package path contains invalid UTF-8"
                ))?
            )
        );

        let pkg_lua_content = download_content_from_url(&pkg_lua_url)?;

        let cache_dir = cache::get_pkgdef_cache_root()?;
        fs::create_dir_all(&cache_dir)?;

        let hash = zoi_core::hash::calculate_string_hash(
            &pkg_lua_url,
            zoi_core::hash::DEFAULT_ALGORITHM
        );
        let cache_path = cache_dir.join(format!("{hash}.pkg.lua"));

        fs::write(&cache_path, pkg_lua_content.as_bytes())?;

        let repo_name = format!("git:{git_source}");

        return Ok(ResolvedSource {
            path: cache_path,
            source_type: SourceType::GitRepo(repo_name.clone()),
            repo_name: Some(repo_name),
            repo_type: Some("unofficial".to_string()),
            registry_handle: None,
            sharable_manifest: None,
            git_sha: None,
            moved_to: None,
            choice: None
        });
    }

    let resolved_source = if source.starts_with("#git@") {
        let full_path_str = source.trim_start_matches("#git@");
        let parts: Vec<&str> = full_path_str.split('/').collect();

        if parts.len() < 2 {
            return Err(anyhow!(
                "Invalid git source. Use #git@<repo-name>/<path/to/pkg>"
            ));
        }

        let repo_name =
            parts.first().ok_or_else(|| anyhow!("Invalid git source"))?;
        for part in &parts {
            zoi_core::utils::validate_path_component(part)
                .map_err(|e| invalid_name(source, &e))?;
        }
        let nested_path_parts = parts
            .get(1..)
            .ok_or_else(|| anyhow!("Invalid git source path"))?;
        let pkg_name = nested_path_parts
            .last()
            .ok_or_else(|| anyhow!("Empty path in git source"))?;

        let mut path =
            zoi_core::utils::get_git_base_dir(zoi_core::types::Scope::User)?
                .join(repo_name);

        for part in nested_path_parts.iter().take(nested_path_parts.len() - 1) {
            path = path.join(part);
        }

        path = path.join(format!("{pkg_name}.pkg.lua"));

        if !path.exists() {
            let nested_path_str = nested_path_parts.join("/");
            return Err(anyhow!(
                "Package '{}' not found in git repo '{}' (expected: {})",
                nested_path_str,
                repo_name,
                path.display()
            ));
        }
        println!(
            "Warning: using external git repo '{}{}' not from official Zoi \
             database.",
            "#git@".yellow(),
            repo_name.yellow()
        );
        let git_repo_root =
            zoi_core::utils::get_git_base_dir(zoi_core::types::Scope::User)?
                .join(repo_name);
        let git_sha = get_git_head_sha(&git_repo_root);

        ResolvedSource {
            path,
            source_type: SourceType::GitRepo(repo_name.to_string()),
            repo_name: Some(format!("git/{repo_name}")),
            repo_type: Some("unofficial".to_string()),
            registry_handle: Some("local".to_string()),
            sharable_manifest: None,
            git_sha,
            moved_to: None,
            choice: None
        }
    } else if let Some(url) = url {
        download_from_url(&url)?
    } else if let Some(path_part) = path_part {
        let path = zoi_core::utils::expand_tilde(path_part);
        if !path.exists() {
            if path.is_relative() {
                zoi_core::utils::current_dir()?;
            }
            return Err(anyhow!(
                "Local file not found at '{}'",
                path.display()
            ));
        }
        ResolvedSource {
            path,
            source_type: SourceType::LocalFile,
            repo_name: None,
            repo_type: None,
            registry_handle: Some("local".to_string()),
            sharable_manifest: None,
            git_sha: None,
            moved_to: None,
            choice: None
        }
    } else if zoi_core::utils::is_mini_mode() {
        let set_reg = zoi_core::builtin::registry::get_set()?;
        let registry_handle = set_reg
            .as_ref()
            .map_or_else(|| "default".to_string(), |r| r.handle.clone());

        let index = crate::mini_resolve::fetch_registry_index()?;

        let (repo, repo_type) = if let Some(r) = &request.repo {
            let r_type = index
                .packages
                .get(&request.name)
                .filter(|p| &p.repo == r)
                .map_or_else(
                    || "unofficial".to_string(),
                    |p| p.repo_type.clone()
                );
            (r.clone(), r_type)
        } else {
            let pkg_info =
                index.packages.get(&request.name).ok_or_else(|| {
                    anyhow!(
                        "Package '{}' not found in registry index",
                        request.name
                    )
                })?;
            (pkg_info.repo.clone(), pkg_info.repo_type.clone())
        };

        let lua_url =
            crate::mini_resolve::get_package_lua_url(&repo, &request.name);
        let mut resolved = download_from_url(&lua_url)?;
        resolved.repo_name = Some(repo.clone());
        resolved.repo_type = Some(repo_type.clone());
        resolved.registry_handle = Some(registry_handle);

        resolved.source_type = if repo_type == "official" {
            SourceType::OfficialRepo
        } else {
            SourceType::UntrustedRepo(repo)
        };
        resolved
    } else {
        find_package_in_db(&request, asked, scope, quiet, yes)?
    };

    let pkg_for_alt_check =
        parse_recipe(&resolved_source.path, None, scope, quiet)?;

    if let Some(alt_source) = pkg_for_alt_check.alt {
        println!("Found 'alt' source. Resolving from: {}", alt_source.cyan());

        // A URL is downloaded, and checked against its hash, here; the recipe
        // it leads to may have an `alt` of its own.
        let next = if is_url(&alt_source) {
            let downloaded = download_from_url(&alt_source)?.path;
            downloaded
                .to_str()
                .ok_or_else(|| {
                    anyhow!(
                        "Cache path contains invalid UTF-8 characters: {}",
                        downloaded.display()
                    )
                })?
                .to_string()
        } else {
            alt_source
        };
        return resolve_source_recursive(
            &next,
            asked,
            depth + 1,
            max_depth,
            scope,
            quiet,
            yes
        );
    }

    Ok(resolved_source)
}

#[cfg(test)]
mod tests {
    use super::{parse_source_string, split_url_source, split_version_pin};

    /// A package whose current version is `version`.
    fn pkg(version: &str) -> zoi_core::types::Package {
        zoi_core::types::Package {
            name: "tool".to_string(),
            version: Some(version.to_string()),
            revision: "1".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn sub_package_archives_name_their_sub_package() {
        use std::path::Path;

        use super::archive_sub_package;
        assert_eq!(
            archive_sub_package(Path::new(
                "./zt-split-2.0.0-1-linux-amd64.cli.zpa"
            ))
            .as_deref(),
            Some("cli")
        );
        assert_eq!(
            archive_sub_package(Path::new("eza-0.23.5-3-linux-amd64.zpa")),
            None
        );
        assert_eq!(
            archive_sub_package(Path::new("tool-1.0.0-1-linux-amd64.zsa")),
            None
        );
        let request =
            parse_source_string("./base-2026.11-1-linux-amd64.main.zpa")
                .expect("archive source should parse");
        assert_eq!(request.sub_package.as_deref(), Some("main"));
        let request =
            parse_source_string("./zt-1.0-1-linux-amd64.main.zpa:dev")
                .expect("archive source should parse");
        assert_eq!(request.sub_package.as_deref(), Some("dev"));
    }

    #[test]
    fn version_pins_read_revision_and_epoch_from_the_right() {
        let p = pkg("1.29.30");
        let pin = split_version_pin(&p, "1.29.26-2", "1.29.26-2", None);
        assert_eq!(pin.version, "1.29.26");
        assert_eq!(pin.revision.as_deref(), Some("2"));
        assert_eq!(pin.epoch, None);

        let pin = split_version_pin(&p, "1_2.0-3", "1_2.0-3", None);
        assert_eq!(pin.version, "2.0");
        assert_eq!(pin.revision.as_deref(), Some("3"));
        assert_eq!(pin.epoch, Some(1));

        // No trailing integer: the whole request is the version.
        let pin = split_version_pin(&p, "1.0-rc1", "1.0-rc1", None);
        assert_eq!(pin.version, "1.0-rc1");
        assert_eq!(pin.revision, None);
    }

    #[test]
    fn a_version_the_package_offers_is_not_split() {
        // The current version itself ends in `-1`.
        let p = pkg("2026.12.03-1");
        let pin = split_version_pin(&p, "2026.12.03-1", "2026.12.03-1", None);
        assert_eq!(pin.version, "2026.12.03-1");
        assert_eq!(pin.revision, None);
        // Naming its revision explicitly still works.
        let pin =
            split_version_pin(&p, "2026.12.03-1-1", "2026.12.03-1-1", None);
        assert_eq!(pin.version, "2026.12.03-1");
        assert_eq!(pin.revision.as_deref(), Some("1"));
    }

    /// A URL is downloaded with its hash and without the sub-package and
    /// version that follow it, and `https:` is not taken for a name.
    #[test]
    fn urls_are_split_after_the_file_name_or_the_hash() {
        for (source, url, sub, version) in [
            ("https://h/x.pkg.lua", "https://h/x.pkg.lua", None, None),
            (
                "http://127.0.0.1:80/x.pkg.lua@stable",
                "http://127.0.0.1:80/x.pkg.lua",
                None,
                Some("stable")
            ),
            (
                "https://h/x.pkg.lua:cli@1.0",
                "https://h/x.pkg.lua",
                Some("cli"),
                Some("1.0")
            ),
            (
                "https://h/x.pkg.lua#sha256-ab",
                "https://h/x.pkg.lua#sha256-ab",
                None,
                None
            ),
            (
                "https://h/x.pkg.lua#sha256-ab:cli@1.0",
                "https://h/x.pkg.lua#sha256-ab",
                Some("cli"),
                Some("1.0")
            ),
            (
                "https://h/x.pkg.lua:cli@1.0#sha512-ab",
                "https://h/x.pkg.lua#sha512-ab",
                Some("cli"),
                Some("1.0")
            ),
            (
                "https://me@h:8080/x.pkg.lua?raw=1",
                "https://me@h:8080/x.pkg.lua?raw=1",
                None,
                None
            )
        ] {
            let (found, _, _) = split_url_source(source).expect("a URL");
            assert_eq!(found, url, "{source}");
            let request = parse_source_string(source).expect("parses");
            assert_eq!(request.name, "x", "{source}");
            assert_eq!(request.sub_package.as_deref(), sub, "{source}");
            assert_eq!(request.version_spec.as_deref(), version, "{source}");
        }
        assert!(split_url_source("@core/x").is_none());
    }
}
