use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;
use std::path::Path;

use colored::Colorize;
use pubgrub::{Dependencies, DependencyProvider, Ranges};
use rusqlite::params;
use rustc_hash::FxHashMap;
use semver::Version;
use thiserror::Error;
use zoi_core::types;
use zoi_db as db;
use zoi_resolver::resolve;

/// Parses a package key from the `pkgs_v2` section of a `zoi.lua` file.
///
/// Keys are typically in the format `@repo/name` or `@repo/name:sub_package`.
fn parse_pkgs_v2_key(key: &str) -> (String, String) {
    let key = key.trim_start_matches('#');
    let key = key.trim_start_matches('@');
    if let Some((repo, name)) = key.split_once('/') {
        let name = name.split(':').next().unwrap_or(name);
        (repo.to_string(), name.to_string())
    } else {
        (String::new(), key.to_string())
    }
}

/// The sub-package a request for `source` installs: `sub` when one was
/// named, otherwise, for a split package, its default sub-package (see
/// `Package::effective_sub_package`), so that `@core/zoi` and
/// `@core/zoi:main` are one package to the solver instead of two that
/// install the same files. `None` for a package without sub-packages, or
/// when the package cannot be resolved (the solver reports that itself).
pub fn requested_sub_package(
    source: &str,
    sub: Option<String>,
    scope: Option<types::Scope>,
    yes: bool
) -> Option<String> {
    if sub.as_deref().is_some_and(|s| !s.is_empty()) {
        return sub;
    }
    let (pkg, ..) =
        resolve::resolve_package_and_version(source, scope, true, yes).ok()?;
    pkg.effective_sub_package(None).map(ToString::to_string)
}

/// Uniquely identifies a package within the `PubGrub` solver.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct PkgName {
    /// The name of the package.
    pub name: String,
    /// An optional sub-package name.
    pub sub_package: Option<String>,
    /// The repository name where the package is hosted.
    pub repo: String,
    /// The registry handle (e.g. "zoidberg").
    pub registry: String,
    /// An explicit source URL, file path, or git reference, if provided.
    pub explicit_source: Option<String>
}

/// Resolves a local package dependency relative to its declaring package.
fn normalize_local_dependency(
    source: &str,
    parent_source: Option<&str>
) -> Result<String, String> {
    if !(source.starts_with("./") || source.starts_with("../")) {
        return Ok(source.to_string());
    }
    let parent_source = parent_source.ok_or_else(|| {
        format!("relative dependency '{source}' has no local parent source")
    })?;
    let parent_path = Path::new(parent_source);
    let parent_dir = parent_path.parent().ok_or_else(|| {
        format!("cannot determine parent directory for '{parent_source}'")
    })?;
    let (source_path, suffix) = source
        .rsplit_once('@')
        .map_or((source, None), |(path, version)| {
            (path, Some(format!("@{version}")))
        });
    let mut resolved = parent_dir.join(source_path);
    if resolved.is_dir() {
        let folder_name = resolved
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
            format!("invalid package folder '{}'", resolved.display())
        })?;
        let conventional = resolved.join(format!("{folder_name}.pkg.lua"));
        if conventional.is_file() {
            resolved = conventional;
        } else {
            let mut candidates = std::fs::read_dir(&resolved)
                .map_err(|error| error.to_string())?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path.extension().and_then(|ext| ext.to_str())
                            == Some("lua")
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.ends_with(".pkg.lua"))
                })
                .collect::<Vec<_>>();
            candidates.sort();
            if candidates.len() != 1 {
                return Err(format!(
                    "package folder '{}' must contain exactly one .pkg.lua \
                     file",
                    resolved.display()
                ));
            }
            resolved = candidates.first().cloned().ok_or_else(|| {
                format!("no package definition in '{}'", resolved.display())
            })?;
        }
    }
    resolved = resolved.canonicalize().map_err(|error| {
        format!("failed to resolve '{}': {error}", resolved.display())
    })?;
    let mut normalized = resolved.to_string_lossy().into_owned();
    if let Some(suffix) = suffix {
        normalized.push_str(&suffix);
    }
    Ok(normalized)
}

impl Display for PkgName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(source) = &self.explicit_source {
            return write!(f, "{source}");
        }
        if let Some(sub) = &self.sub_package {
            write!(f, "#{}@{}/{}:{}", self.registry, self.repo, self.name, sub)
        } else {
            write!(f, "#{}@{}/{}", self.registry, self.repo, self.name)
        }
    }
}

/// A semantic version with an optional epoch for ordering.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SemVersion {
    /// The version epoch. Versions with higher epochs always sort higher.
    pub epoch: u32,
    /// The underlying semantic version.
    pub v: Version,
    /// The original raw version string before parsing and sanitization.
    pub original: String
}

impl SemVersion {
    /// Creates a new `SemVersion`.
    pub fn new(epoch: u32, v: Version, original: String) -> Self {
        Self { epoch, v, original }
    }

    /// Parses a version string into a `SemVersion`.
    ///
    /// Handles epoch prefixes (e.g. "1:1.2.3") and sanitizes non-standard
    /// strings.
    ///
    /// # Errors
    ///
    /// Returns an error if the version string is not a valid semver.
    pub fn parse(v: &str) -> Result<Self, anyhow::Error> {
        let (epoch, version_str) =
            if let Some((e_str, v_str)) = v.split_once(':') {
                if let Ok(e) = e_str.parse::<u32>() {
                    (e, v_str)
                } else {
                    (0, v)
                }
            } else {
                (0, v)
            };

        let clean = sanitize_version_string(version_str);
        let parsed = Version::parse(&clean)?;
        Ok(SemVersion {
            epoch,
            v: parsed,
            original: v.to_string()
        })
    }
}

impl Ord for SemVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.epoch
            .cmp(&other.epoch)
            .then_with(|| self.v.cmp(&other.v))
    }
}

impl PartialOrd for SemVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Display for SemVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.original)
    }
}

/// Whether `version` is in the range `req` (dependency syntax, such as
/// `<=0.17031` or `>=1, <2`); `None` is every version. A version Zoi cannot
/// order is in no range.
#[must_use]
pub fn version_in_range(version: &str, req: Option<&str>) -> bool {
    let Some(req) = req else {
        return true;
    };
    SemVersion::parse(version)
        .is_ok_and(|v| semver_to_range(req.trim()).contains(&v))
}

/// Sanitizes non-standard version strings into valid `SemVer` format.
///
/// Logic:
/// - Pads missing parts (e.g. "2.41" -> "2.41.0").
/// - Drops leading zeros, which `SemVer` forbids ("2.03.44" -> "2.3.44").
/// - Moves letters after a part's number into build metadata, in order ("2026f"
///   -> "2026.0.0+f", "10.6p2" -> "10.6.0+p2"), so such versions still parse
///   and compare.
/// - Converts extra parts into build metadata (e.g. "7.1.4.arch1" ->
///   "7.1.4+arch1").
/// - Joins several `+` sections, as in git snapshot versions such as
///   "2.44+r50+g1848099f063e", into one build metadata
///   ("2.44.0+r50.g1848099f063e"); `SemVer` allows a single `+`.
/// - Drops characters build metadata cannot hold.
fn sanitize_version_string(v: &str) -> String {
    let v = v.trim_start_matches('v').replace('-', "+");
    let (core, build) = v.split_once('+').unwrap_or((v.as_str(), ""));

    let mut parts: Vec<&str> = core.split('.').collect();
    let extra: Vec<&str> = if parts.len() > 3 {
        parts.split_off(3)
    } else {
        Vec::new()
    };

    let mut numbers = Vec::new();
    let mut suffixes = Vec::new();
    for part in parts {
        let digits_end = part
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(part.len());
        let (digits, suffix) = part.split_at(digits_end);
        if digits.is_empty() {
            // Not a version part ("^1", "beta"): keep it so parsing fails
            // and callers such as `semver_to_range` read it as a
            // requirement instead.
            numbers.push(part.to_string());
            continue;
        }
        let number = digits.trim_start_matches('0');
        numbers.push(if number.is_empty() {
            "0".to_string()
        } else {
            number.to_string()
        });
        if !suffix.is_empty() {
            suffixes.push(suffix);
        }
    }
    while numbers.len() < 3 {
        numbers.push("0".to_string());
    }

    let metadata: Vec<String> = suffixes
        .into_iter()
        .chain(extra)
        .chain(build.split(['+', '.']))
        .map(|id| {
            id.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
        })
        .filter(|id| !id.is_empty())
        .collect();

    let core = numbers.join(".");
    if metadata.is_empty() {
        core
    } else {
        format!("{core}+{}", metadata.join("."))
    }
}

/// A recipe evaluated with its default version, reused for the rest of the
/// run: the solver lists a package's versions many times, and a recipe does
/// not change meanwhile. `None` when it cannot be evaluated.
fn parse_recipe_cached(
    path: &std::path::Path,
    scope: Option<zoi_core::types::Scope>
) -> Option<zoi_core::types::Package> {
    type Key = (std::path::PathBuf, String, Option<std::path::PathBuf>);
    static PARSED: std::sync::OnceLock<
        std::sync::Mutex<FxHashMap<Key, zoi_core::types::Package>>
    > = std::sync::OnceLock::new();
    let key = (
        path.to_path_buf(),
        format!("{scope:?}"),
        zoi_core::sysroot::get_sysroot()
    );
    let cache = PARSED.get_or_init(std::sync::Mutex::default);
    if let Some(pkg) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Some(pkg.clone());
    }
    let pkg = zoi_lua::parser::parse_lua_package(
        &path.to_string_lossy(),
        None,
        scope,
        true
    )
    .ok()?;
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, pkg.clone());
    Some(pkg)
}

/// Errors that can occur during dependency resolution using the `PubGrub`
/// solver.
#[derive(Error, Debug)]
pub enum ZoiSolverError {
    /// A general dependency error with a descriptive message.
    #[error("Dependency error: {0}")]
    Dependency(String),
    /// A version-related error.
    #[error("Version error: {0}")]
    Version(String),
    /// An unexpected error from another part of the system.
    #[error("Anyhow error: {0}")]
    Anyhow(#[from] anyhow::Error),
    /// Other miscellaneous errors.
    #[error("Other error: {0}")]
    Other(String)
}

/// Adapts Zoi's package and registry model to the `PubGrub` SAT solver.
///
/// This is the most performance-critical part of the resolution logic.
/// It implements the `DependencyProvider` trait, which allows the solver
/// to "ask" Zoi:
/// - "What versions are available for this package?"
/// - "What are the dependencies for this specific version?"
///
/// The adapter handles querying the local `SQLite` index, remote registries,
/// and project-local `zoi.lua` overrides in a unified way.
pub struct ZoiDependencyProvider {
    /// The initial set of direct dependencies requested by the user.
    pub root_deps: FxHashMap<PkgName, Ranges<SemVersion>>,
    /// The raw string sources (e.g. "#reg@repo/pkg@ver") provided to the CLI.
    pub initial_sources: Vec<String>,
    /// The target installation scope (User, System, Project).
    pub scope: Option<types::Scope>,
    /// Whether to suppress non-critical warnings during resolution.
    pub quiet: bool,
    /// Automatically accept default choices for interactive dependency
    /// options.
    pub yes: bool,
    /// Automatically include all optional dependencies.
    pub all_optional: bool,
    /// An in-memory cache of the registry used in 'mini' mode to avoid disk
    /// I/O.
    pub mini_index: Option<zoi_resolver::mini_resolve::MiniRegistryIndex>,
    /// The loaded `zoi.lua` project configuration, if applicable.
    pub project_config: Option<zoi_project::config::ProjectConfig>,
    /// Hard version constraints enforced by a project's lockfile or
    /// configuration.
    pub pkgs_v2_constraints: HashMap<(String, String), String>,
    /// Build type used for selecting typed build dependencies.
    pub build_type: Option<String>,
    /// Memoization cache mapping a package+version to its resolved dependency
    /// requirements. The `RefCell` allows interior mutability since the
    /// `PubGrub` solver requires `&self`.
    pub deps_cache: RefCell<
        FxHashMap<
            (PkgName, SemVersion),
            FxHashMap<PkgName, Ranges<SemVersion>>
        >
    >,
    /// Memoization cache storing the explicit options and optional
    /// dependencies chosen by the user.
    pub chosen_cache: RefCell<
        FxHashMap<
            (PkgName, SemVersion),
            (Vec<String>, Vec<String>, Vec<String>)
        >
    >
}

/// Converts a `SemVer` requirement string into a `PubGrub` version range.
///
/// This function bridges the gap between the `semver` crate's flexible
/// requirement strings and `pubgrub`'s mathematical version ranges.
///
/// Mapping Examples:
/// - `1.2.3` -> `Ranges::singleton(1.2.3)` (Exact match)
/// - `^1.2.3` -> `[1.2.3, 2.0.0)` (Caret: compatible updates)
/// - `~1.2.3` -> `[1.2.3, 1.3.0)` (Tilde: patch-level updates)
/// - `>=1.0.0, <2.0.0` -> `[1.0.0, 2.0.0)` (Intersection of ranges)
///
/// If a version string is not a valid `SemVer` requirement (e.g. a channel name
/// like `@stable`), it is treated as a `Ranges::full()` to let Zoi's
/// higher-level resolver handle the channel-to-version mapping.
pub fn semver_to_range(req_str: &str) -> Ranges<SemVersion> {
    let req_str_clean = req_str.trim_start_matches('@').trim_start_matches('v');

    if let Ok(version) = SemVersion::parse(req_str_clean) {
        return Ranges::singleton(version);
    }

    if let Ok(req) = semver::VersionReq::parse(req_str_clean) {
        let mut range = Ranges::full();
        for comparator in &req.comparators {
            let v_str = format!(
                "{}.{}.{}",
                comparator.major,
                comparator.minor.unwrap_or(0),
                comparator.patch.unwrap_or(0)
            );
            let v = SemVersion {
                epoch: 0,
                v: Version {
                    major: comparator.major,
                    minor: comparator.minor.unwrap_or(0),
                    patch: comparator.patch.unwrap_or(0),
                    pre: comparator.pre.clone(),
                    build: semver::BuildMetadata::EMPTY
                },
                original: v_str
            };

            let comp_range = match comparator.op {
                semver::Op::Exact => Ranges::singleton(v),
                semver::Op::Greater => Ranges::strictly_higher_than(v),
                semver::Op::GreaterEq => Ranges::higher_than(v),
                semver::Op::Less => Ranges::strictly_lower_than(v),
                semver::Op::LessEq => Ranges::lower_than(v),
                semver::Op::Tilde => {
                    let next_minor_v = Version {
                        major: comparator.major,
                        minor: comparator.minor.unwrap_or(0) + 1,
                        patch: 0,
                        pre: semver::Prerelease::EMPTY,
                        build: semver::BuildMetadata::EMPTY
                    };
                    let next_minor = SemVersion {
                        epoch: 0,
                        v: next_minor_v.clone(),
                        original: next_minor_v.to_string()
                    };
                    Ranges::higher_than(v)
                        .intersection(&Ranges::strictly_lower_than(next_minor))
                }
                semver::Op::Caret => {
                    let next_v = if comparator.major > 0 {
                        Version {
                            major: comparator.major + 1,
                            minor: 0,
                            patch: 0,
                            pre: semver::Prerelease::EMPTY,
                            build: semver::BuildMetadata::EMPTY
                        }
                    } else if let Some(minor) = comparator.minor {
                        if minor > 0 {
                            Version {
                                major: 0,
                                minor: minor + 1,
                                patch: 0,
                                pre: semver::Prerelease::EMPTY,
                                build: semver::BuildMetadata::EMPTY
                            }
                        } else {
                            Version {
                                major: 0,
                                minor: 0,
                                patch: comparator.patch.unwrap_or(0) + 1,
                                pre: semver::Prerelease::EMPTY,
                                build: semver::BuildMetadata::EMPTY
                            }
                        }
                    } else {
                        Version {
                            major: 1,
                            minor: 0,
                            patch: 0,
                            pre: semver::Prerelease::EMPTY,
                            build: semver::BuildMetadata::EMPTY
                        }
                    };
                    let next = SemVersion {
                        epoch: 0,
                        v: next_v.clone(),
                        original: next_v.to_string()
                    };
                    Ranges::higher_than(v)
                        .intersection(&Ranges::strictly_lower_than(next))
                }
                _ => Ranges::full()
            };
            range = range.intersection(&comp_range);
        }
        return range;
    }

    Ranges::full()
}

impl ZoiDependencyProvider {
    /// Creates a new `ZoiDependencyProvider`.
    ///
    /// # Errors
    ///
    /// Returns an error if the registry index cannot be fetched in mini mode.
    pub fn new(
        root_deps: FxHashMap<PkgName, Ranges<SemVersion>>,
        initial_sources: Vec<String>,
        scope: Option<types::Scope>,
        quiet: bool,
        yes: bool,
        all_optional: bool,
        project_config: Option<zoi_project::config::ProjectConfig>,
        build_type: Option<String>
    ) -> Result<Self, anyhow::Error> {
        let mini_index = if zoi_core::utils::is_mini_mode() {
            Some(zoi_resolver::mini_resolve::fetch_registry_index()?)
        } else {
            None
        };

        let pkgs_v2_constraints = project_config
            .as_ref()
            .map(|config| {
                config
                    .pkgs_v2
                    .iter()
                    .filter_map(|(key, spec)| {
                        spec.version
                            .as_ref()
                            .map(|v| (parse_pkgs_v2_key(key), v.clone()))
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();

        Ok(Self {
            root_deps,
            initial_sources,
            scope,
            quiet,
            yes,
            all_optional,
            mini_index,
            project_config,
            pkgs_v2_constraints,
            build_type,
            deps_cache: RefCell::new(FxHashMap::default()),
            chosen_cache: RefCell::new(FxHashMap::default())
        })
    }

    /// Internal helper to convert a requirement string to a `PubGrub` range.
    fn semver_to_range(req_str: &str) -> Ranges<SemVersion> {
        semver_to_range(req_str)
    }

    /// Resolves a package's declared dependencies for the sub-packages the
    /// request stands for.
    ///
    /// A request naming a sub-package (`pkg:sub`) gets that sub-package's
    /// dependencies. A request without one, for a split package, installs
    /// its `main_subs` (or `main`), so it gets theirs, merged: otherwise
    /// `@core/base` would resolve only the shared top-level list, which is
    /// empty when every dependency is declared per sub-package.
    fn resolve_for_package(
        &self,
        deps: &types::Dependencies,
        package: &PkgName,
        version: &str,
        chosen_opts: &[String],
        chosen_opts_opt: &[String]
    ) -> types::DependenciesV2 {
        let resolve_sub = |sub: Option<&str>| {
            deps.resolve(
                chosen_opts,
                chosen_opts_opt,
                sub,
                self.all_optional,
                self.build_type.as_deref()
            )
        };

        let has_sub_deps = |group: Option<&types::DependencyGroup>| {
            matches!(
                group,
                Some(types::DependencyGroup::Complex(c))
                    if c.sub_packages.as_ref().is_some_and(|m| !m.is_empty())
            )
        };
        if package.sub_package.is_some() || !has_sub_deps(deps.runtime.as_ref())
        {
            return resolve_sub(package.sub_package.as_deref());
        }

        let subs = self.default_subs(package, version);
        let mut merged = resolve_sub(subs.first().map(String::as_str));
        for sub in subs.iter().skip(1) {
            let more = resolve_sub(Some(sub));
            for dep in more.runtime {
                if !merged.runtime.contains(&dep) {
                    merged.runtime.push(dep);
                }
            }
            merged.build.extend(more.build);
            for dep in more.test {
                if !merged.test.contains(&dep) {
                    merged.test.push(dep);
                }
            }
        }
        merged
    }

    /// The sub-packages installed when a split package is requested without
    /// one: its `main_subs`, or `main` when it declares none.
    fn default_subs(&self, package: &PkgName, version: &str) -> Vec<String> {
        let source = package.explicit_source.clone().unwrap_or_else(|| {
            format!(
                "#{}@{}/{}@{version}",
                package.registry, package.repo, package.name
            )
        });
        resolve::resolve_package_and_version(&source, self.scope, true, true)
            .ok()
            .and_then(|(pkg, ..)| pkg.main_subs)
            .filter(|subs| !subs.is_empty())
            .unwrap_or_else(|| vec!["main".to_string()])
    }

    /// Determines if a raw source string matches a resolved `PkgName`.
    fn source_matches_package(&self, package: &PkgName, source: &str) -> bool {
        if let Some(explicit_source) = &package.explicit_source {
            let explicit_base = explicit_source
                .rsplit_once('@')
                .map_or(explicit_source.as_str(), |(base, _)| base);
            let source_base =
                source.rsplit_once('@').map_or(source, |(base, _)| base);
            return explicit_base == source_base;
        }

        let Ok(req) = resolve::parse_source_string(source) else {
            return false;
        };

        if req.name != package.name || req.sub_package != package.sub_package {
            return false;
        }

        let Ok(resolved_source) =
            resolve::resolve_source(source, self.scope, true, true)
        else {
            return false;
        };

        resolved_source.repo_name.unwrap_or_default() == package.repo
            && resolved_source
                .registry_handle
                .unwrap_or_else(|| "zoidberg".to_string())
                == package.registry
    }

    /// Retrieves all available versions for a given package from registries and
    /// sources.
    ///
    /// # Errors
    ///
    /// Returns a `ZoiSolverError` if database queries fail.
    pub fn get_versions(
        &self,
        package: &PkgName
    ) -> Result<Vec<SemVersion>, ZoiSolverError> {
        let mut all_versions = Vec::new();

        if let Some(index) = &self.mini_index
            && let Some(pkg_info) = index.packages.get(&package.name)
            && let Ok(v) =
                SemVersion::parse(pkg_info.version.trim_start_matches('v'))
        {
            all_versions.push(v);
        }

        if let Ok(version_strings) = db::get_all_versions(
            &package.registry,
            &package.name,
            &package.repo
        ) {
            for v_str in version_strings {
                if let Ok(v) = SemVersion::parse(&v_str) {
                    all_versions.push(v);
                }
            }
        }

        for source in &self.initial_sources {
            if self.source_matches_package(package, source)
                && let Ok(req) = resolve::parse_source_string(source)
                && let Some(v_spec) = req.version_spec
                && let Ok(v) = SemVersion::parse(&v_spec)
            {
                all_versions.push(v);
            }
        }

        let source_str = package.explicit_source.clone().unwrap_or_else(|| {
            if let Some(sub) = &package.sub_package {
                format!(
                    "#{}@{}/{}:{}",
                    package.registry, package.repo, package.name, sub
                )
            } else {
                format!(
                    "#{}@{}/{}",
                    package.registry, package.repo, package.name
                )
            }
        });

        if let Ok(resolved) =
            resolve::resolve_source(&source_str, self.scope, true, true)
            && let Some(pkg) = parse_recipe_cached(&resolved.path, self.scope)
        {
            if let Some(v_str) = &pkg.version
                && let Ok(v) = SemVersion::parse(v_str)
            {
                all_versions.push(v);
            }
            if let Some(versions_map) = &pkg.versions {
                for channel in versions_map.keys() {
                    if let Ok(v_str) =
                        resolve::resolve_channel(versions_map, channel)
                        && let Ok(v) = SemVersion::parse(&v_str)
                    {
                        all_versions.push(v);
                    }
                }
            }
        }

        if all_versions.is_empty()
            && let Ok(conn) = db::open_connection(&package.registry)
        {
            let mut stmt = conn
                .prepare("SELECT version FROM packages WHERE name = ?1")
                .map_err(|e| ZoiSolverError::Other(e.to_string()))?;
            let rows = stmt
                .query_map(params![package.name], |row| {
                    row.get::<_, Option<String>>(0)
                })
                .map_err(|e| ZoiSolverError::Other(e.to_string()))?;

            for v_res in rows {
                if let Ok(Some(v_str)) = v_res
                    && let Ok(v) = SemVersion::parse(&v_str)
                {
                    all_versions.push(v);
                }
            }
        }

        all_versions.sort();
        all_versions.dedup();

        if let Some(version_spec) = self
            .pkgs_v2_constraints
            .get(&(package.repo.clone(), package.name.clone()))
        {
            let range = semver_to_range(version_spec);
            all_versions.retain(|v| range.contains(v));
        }

        Ok(all_versions)
    }
}

impl DependencyProvider for ZoiDependencyProvider {
    type P = PkgName;
    type V = SemVersion;
    type VS = Ranges<SemVersion>;
    type M = String;
    type Priority = i32;
    type Err = ZoiSolverError;

    fn get_dependencies(
        &self,
        package: &Self::P,
        version: &Self::V
    ) -> Result<Dependencies<Self::P, Self::VS, Self::M>, Self::Err> {
        if package.name == "$root" {
            return Ok(Dependencies::Available(
                pubgrub::DependencyConstraints::from_iter(
                    self.root_deps.clone()
                )
            ));
        }

        let cache_key = (package.clone(), version.clone());
        if let Some(cached) = self.deps_cache.borrow().get(&cache_key) {
            return Ok(Dependencies::Available(
                pubgrub::DependencyConstraints::from_iter(cached.clone())
            ));
        }

        let version_str = version.to_string();

        let mut chosen_opts = Vec::new();
        let mut chosen_opts_opt = Vec::new();

        if let Some(config) = &self.project_config {
            let packages_key = if let Some(sub) = &package.sub_package {
                format!("@{}/{}:{}", package.repo, package.name, sub)
            } else {
                format!("@{}/{}", package.repo, package.name)
            };

            if let Some(spec) = config.pkgs_v2.get(&packages_key) {
                if let Some(opts) = &spec.options {
                    chosen_opts.extend(opts.clone());
                }
                if let Some(opt_optionals) = &spec.optionals {
                    chosen_opts_opt.extend(opt_optionals.clone());
                }
            }
        }

        let mut package_deps: Option<types::DependenciesV2> = None;

        if let Some(config) = &self.project_config {
            let packages_key = if let Some(sub) = &package.sub_package {
                format!("@{}/{}:{}", package.repo, package.name, sub)
            } else {
                format!("@{}/{}", package.repo, package.name)
            };

            if let Some(spec) = config.pkgs_v2.get(&packages_key)
                && spec.version.as_ref().is_none_or(|v| {
                    let range = semver_to_range(v);
                    if let Ok(pv) = SemVersion::parse(&version_str) {
                        range.contains(&pv) || v == &version_str
                    } else {
                        v == &version_str
                    }
                })
                && let Some(v1_deps) = &spec.dependencies
            {
                package_deps = Some(self.resolve_for_package(
                    v1_deps,
                    package,
                    &version_str,
                    &chosen_opts,
                    &chosen_opts_opt
                ));
            }
        }

        if package_deps.is_none() {
            let dependencies_opt = db::get_package_dependencies(
                &package.registry,
                &package.name,
                &version_str,
                package.sub_package.as_deref(),
                &package.repo
            )
            .ok()
            .flatten();

            let v1_deps = if let Some(deps_json) = dependencies_opt
                && !deps_json.is_empty()
            {
                serde_json::from_str::<types::Dependencies>(&deps_json).ok()
            } else {
                let source =
                    package.explicit_source.clone().unwrap_or_else(|| {
                        if let Some(sub) = &package.sub_package {
                            format!(
                                "#{}@{}/{}:{}@{}",
                                package.registry,
                                package.repo,
                                package.name,
                                sub,
                                version_str
                            )
                        } else {
                            format!(
                                "#{}@{}/{}@{}",
                                package.registry,
                                package.repo,
                                package.name,
                                version_str
                            )
                        }
                    });

                let pkg_res = resolve::resolve_package_and_version(
                    &source, self.scope, self.quiet, self.yes
                );

                match pkg_res {
                    Ok((pkg, _, _, _, _, _, _)) => pkg.dependencies,
                    Err(e) => {
                        println!(
                            "{} Failed to resolve source for deps: {}",
                            "::".bold().red(),
                            e
                        );
                        None
                    }
                }
            };

            package_deps = v1_deps.map(|d| {
                self.resolve_for_package(
                    &d,
                    package,
                    &version_str,
                    &chosen_opts,
                    &chosen_opts_opt
                )
            });
        }

        let mut deps = FxHashMap::default();
        let mut all_req = Vec::new();

        if let Some(dependencies) = package_deps {
            // Runtime dependencies only. A package installed from its
            // archive never needs its build dependencies, and one built here
            // installs them itself before the build (`build_archive`). With
            // them in the graph, every install also resolved the whole build
            // closure, and failed on its cycles (gcc builds with gcc,
            // Python's build tools run on Python) as soon as build
            // dependencies were Zoi packages.
            let groups = [&dependencies.runtime];

            for group_pkgs in groups {
                for dep_str in group_pkgs {
                    let dep_req = zoi_deps::parse_dependency_string(dep_str)
                        .map_err(|e| {
                            ZoiSolverError::Dependency(format!(
                                "parse fail for '{dep_str}': {e}"
                            ))
                        })?;

                    if dep_req.manager == "zoi" {
                        let mut dep_source = dep_req.package.to_string();
                        if let Some(version) = &dep_req.version_str {
                            dep_source.push('@');
                            dep_source.push_str(version);
                        }
                        let dep_source = normalize_local_dependency(
                            &dep_source,
                            package.explicit_source.as_deref()
                        )
                        .map_err(|error| {
                            ZoiSolverError::Dependency(format!(
                                "normalize local dependency fail for '{}': {}",
                                dep_req.package, error
                            ))
                        })?;
                        let req =
                            match resolve::parse_source_string(&dep_source) {
                                Ok(r) => r,
                                Err(e) => {
                                    println!(
                                        "{} Dependency parse failed for '{}': \
                                         {}",
                                        "::".bold().red(),
                                        dep_source,
                                        e
                                    );
                                    return Err(ZoiSolverError::Dependency(
                                        format!(
                                            "parse source fail for \
                                             '{dep_source}': {e}"
                                        )
                                    ));
                                }
                            };

                        let resolved_dep = match resolve::resolve_source(
                            &dep_source,
                            self.scope,
                            false,
                            self.yes
                        ) {
                            Ok(r) => r,
                            Err(e) => {
                                println!(
                                    "{} Dependency resolution failed for \
                                     '{}': {}",
                                    "::".bold().red(),
                                    dep_source,
                                    e
                                );
                                return Err(ZoiSolverError::Dependency(
                                    format!(
                                        "resolve fail for '{dep_source}': {e}"
                                    )
                                ));
                            }
                        };

                        let dep_name = PkgName {
                            name: req.name,
                            sub_package: requested_sub_package(
                                &dep_source,
                                req.sub_package,
                                self.scope,
                                self.yes
                            ),
                            repo: resolved_dep
                                .repo_name
                                .clone()
                                .unwrap_or_default(),
                            registry: resolved_dep
                                .registry_handle
                                .clone()
                                .unwrap_or_else(|| "zoidberg".to_string()),
                            explicit_source: matches!(
                                resolved_dep.source_type,
                                zoi_core::types::SourceType::LocalFile
                                    | zoi_core::types::SourceType::Url
                                    | zoi_core::types::SourceType::GitRepo(_)
                            )
                            .then(|| dep_source.clone())
                        };

                        let range = if req.version_spec.is_some() {
                            match resolve::resolve_requested_version_spec(
                                &dep_source,
                                self.scope,
                                false,
                                true
                            ) {
                                Ok(Some(v)) => Self::semver_to_range(&v),
                                Ok(None) => Ranges::full(),
                                Err(e) => {
                                    println!(
                                        "{} Version resolution failed for \
                                         '{}': {}",
                                        "::".bold().red(),
                                        dep_source,
                                        e
                                    );
                                    return Err(ZoiSolverError::Dependency(
                                        format!(
                                            "version resolve fail for \
                                             '{dep_source}': {e}"
                                        )
                                    ));
                                }
                            }
                        } else {
                            Ranges::full()
                        };

                        deps.insert(dep_name, range);
                    }
                }
            }
            all_req.clone_from(&dependencies.runtime);
            for requirement in &mut all_req {
                if let Ok(parsed) =
                    zoi_deps::parse_dependency_string(requirement)
                    && parsed.manager == "zoi"
                {
                    let mut source = parsed.package.to_string();
                    if let Some(version) = &parsed.version_str {
                        source.push('@');
                        source.push_str(version);
                    }
                    *requirement = normalize_local_dependency(
                        &source,
                        package.explicit_source.as_deref()
                    )
                    .map_err(ZoiSolverError::Dependency)?;
                }
            }
        }

        self.deps_cache
            .borrow_mut()
            .insert(cache_key.clone(), deps.clone());
        self.chosen_cache
            .borrow_mut()
            .insert(cache_key, (chosen_opts, chosen_opts_opt, all_req));
        Ok(Dependencies::Available(
            pubgrub::DependencyConstraints::from_iter(deps)
        ))
    }

    fn choose_version(
        &self,
        package: &Self::P,
        versions: &pubgrub::Ranges<Self::V>
    ) -> Result<Option<Self::V>, Self::Err> {
        if package.name == "$root" {
            return Ok(Some(SemVersion {
                epoch: 0,
                v: Version::new(0, 0, 0),
                original: "0.0.0".to_string()
            }));
        }
        let all_versions = self.get_versions(package)?;
        let best_version =
            all_versions.into_iter().rfind(|v| versions.contains(v));
        Ok(best_version)
    }

    fn prioritize(
        &self,
        _package: &Self::P,
        _range: &Self::VS,
        _stats: &pubgrub::PackageResolutionStatistics
    ) -> Self::Priority {
        0
    }
}
