use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;
use std::path::Path;

use colored::Colorize;
use pubgrub::{Dependencies, DependencyProvider, Ranges};
use rusqlite::params;
use rustc_hash::FxHashMap;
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

/// A package version as the solver orders it: an optional epoch, then the
/// version compared segment by segment like
/// [`zoi_core::version::vercmp`] (RPM and pacman rules), the same ordering
/// updates and advisories use. `1.0~rc1` is older than `1.0`; `2026f`,
/// `10.6p2` and `2.44+r50+g1848099f063e` order without being semver.
#[derive(Clone, Debug)]
pub struct SemVersion {
    /// The version epoch. Versions with higher epochs always sort higher.
    pub epoch: u32,
    /// The version without its epoch or a leading `v`.
    pub version: String,
    /// The version as written, shown to people.
    pub original: String
}

impl SemVersion {
    /// Creates a version with `epoch` from `version` (no epoch prefix).
    pub fn new(epoch: u32, version: &str) -> Self {
        Self {
            epoch,
            version: version.to_string(),
            original: version.to_string()
        }
    }

    /// Parses a version: `[epoch:|epoch_]version`, with an optional leading
    /// `v`. The version must start with a digit and hold only letters,
    /// digits and `.`, `_`, `+`, `-`, `~`, so channel names (`stable`) and
    /// requirements (`>=1.0`, `^1.2`, `*`) are not versions. An `epoch_`
    /// prefix has at most three digits: `20260512_3.1` is a version, not
    /// epoch 20260512.
    ///
    /// # Errors
    ///
    /// Returns an error if `v` is not a version.
    pub fn parse(v: &str) -> Result<Self, anyhow::Error> {
        let (epoch, rest) = match v.split_once(':') {
            Some((e, rest)) => match e.parse::<u32>() {
                Ok(e) => (e, rest),
                Err(_) => (0, v)
            },
            None => zoi_core::version::split_epoch(v)
        };
        let version = rest.strip_prefix('v').unwrap_or(rest);
        let valid = version.starts_with(|c: char| c.is_ascii_digit())
            && version.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '.' | '_' | '+' | '-' | '~')
            });
        if !valid {
            return Err(anyhow::anyhow!("'{v}' is not a version"));
        }
        Ok(Self {
            epoch,
            version: version.to_string(),
            original: v.to_string()
        })
    }
}

impl Ord for SemVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.epoch.cmp(&other.epoch).then_with(|| {
            zoi_core::version::vercmp(&self.version, &other.version)
        })
    }
}

impl PartialOrd for SemVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for SemVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for SemVersion {}

impl std::hash::Hash for SemVersion {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Equal versions (`1.02` and `1.2`) hash alike.
        self.epoch.hash(state);
        zoi_core::version::canonical(&self.version).hash(state);
    }
}

impl Display for SemVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.original)
    }
}

/// Whether `version` is in the range `req` (dependency syntax, such as
/// `<=0.17031` or `>=1, <2`); `None` is every version. A version Zoi cannot
/// read is in no range, and a requirement it cannot read matches nothing.
#[must_use]
pub fn version_in_range(version: &str, req: Option<&str>) -> bool {
    let Some(req) = req else {
        return true;
    };
    match (SemVersion::parse(version), requirement_range(req)) {
        (Ok(v), Ok(range)) => range.contains(&v),
        _ => false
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
    let pkg = resolve::parse_recipe(path, None, scope, true).ok()?;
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
    >,
    /// What the user picked in each `options` group, by package and group
    /// name, so a group is asked about once however many versions the
    /// solver tries.
    pub option_choices: RefCell<FxHashMap<(String, String), Vec<String>>>,
    /// The solver package and range each dependency source stands for
    /// (see [`Self::dependency_target`]), kept for the solve.
    dependency_targets:
        RefCell<FxHashMap<String, (PkgName, Ranges<SemVersion>)>>,
    /// Each package's available versions (see [`Self::get_versions`]),
    /// kept for the solve: the solver asks every time it picks a version.
    versions: RefCell<FxHashMap<PkgName, Vec<SemVersion>>>
}

/// Whether `req` names a channel (`stable`, `lts`, `latest`): those are
/// mapped to versions elsewhere, so as a range they allow every version.
fn is_channel_name(req: &str) -> bool {
    req.starts_with(|c: char| c.is_ascii_alphabetic())
        && !(req.starts_with('v')
            && req
                .get(1..2)
                .is_some_and(|c| c.starts_with(|c: char| c.is_ascii_digit())))
        && req
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The leading numeric components of `version` (`1.2.3p1` -> `[1, 2, 3]`),
/// which semver's `^`, `~` and `.*` work on.
fn numeric_components(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map_while(|part| {
            let digits: String =
                part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .collect()
}

/// `components` up to `index`, with the one at `index` raised by one
/// (`[1, 2, 3]`, 1 -> `1.3`): the first version past a `^`/`~` range.
fn bump(components: &[u64], index: usize) -> String {
    components
        .iter()
        .take(index + 1)
        .enumerate()
        .map(|(i, c)| if i == index { c + 1 } else { *c })
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(".")
}

/// The range `[low, high)`.
fn half_open(low: SemVersion, high: SemVersion) -> Ranges<SemVersion> {
    Ranges::higher_than(low).intersection(&Ranges::strictly_lower_than(high))
}

/// The range of one comparison (`>=1.2`, `^1.2`, `!=2.0`, `1.2.*`, `1.2`).
fn comparator_range(comparator: &str) -> Result<Ranges<SemVersion>, String> {
    if comparator == "*" {
        return Ok(Ranges::full());
    }
    let (op, bound) = [">=", "<=", "==", "!=", ">", "<", "=", "^", "~"]
        .iter()
        .find_map(|op| comparator.strip_prefix(op).map(|b| (*op, b)))
        .unwrap_or(("=", comparator));
    let wildcard = [".*", ".x", ".X"]
        .iter()
        .find_map(|suffix| bound.strip_suffix(suffix));
    if let Some(prefix) = wildcard
        && matches!(op, "=" | "==")
    {
        let low = SemVersion::parse(prefix).map_err(|e| e.to_string())?;
        let components = numeric_components(&low.version);
        let Some(last) = components.len().checked_sub(1) else {
            return Err(format!("'{comparator}' is not a version range"));
        };
        let high = SemVersion::new(low.epoch, &bump(&components, last));
        return Ok(half_open(low, high));
    }
    let version = SemVersion::parse(bound)
        .map_err(|_| format!("'{comparator}' is not a version comparison"))?;
    Ok(match op {
        ">=" => Ranges::higher_than(version),
        ">" => Ranges::strictly_higher_than(version),
        "<=" => Ranges::lower_than(version),
        "<" => Ranges::strictly_lower_than(version),
        "!=" => Ranges::singleton(version).complement(),
        "^" | "~" => {
            let components = numeric_components(&version.version);
            if components.is_empty() {
                return Err(format!("'{comparator}' is not a version range"));
            }
            let index = if op == "~" {
                usize::from(components.len() >= 2)
            } else {
                // The first non-zero component, or the last one given
                // (`^0.0` -> `<0.1`, `^0` -> `<1`).
                components
                    .iter()
                    .position(|c| *c != 0)
                    .unwrap_or(components.len().saturating_sub(1).min(2))
            };
            let high =
                SemVersion::new(version.epoch, &bump(&components, index));
            half_open(version, high)
        }
        _ => Ranges::singleton(version)
    })
}

/// Reads a version requirement into a `PubGrub` range.
///
/// Versions compare like [`zoi_core::version::vercmp`], so `>=10.6p2` or
/// `<2026f` work. Accepted:
/// - an exact version (`1.2.3`, `=1.2.3`, `1_2.0` with epoch 1);
/// - comparisons `>=`, `>`, `<=`, `<`, `=`, `==`, `!=`, joined by `,` or spaces
///   (all must hold);
/// - semver's `^1.2.3` (`[1.2.3, 2)`), `~1.2.3` (`[1.2.3, 1.3)`) and `1.2.*`;
/// - alternatives joined by `||`, and `*` for every version;
/// - a channel name (`stable`), which allows every version: channels are mapped
///   to versions before solving.
///
/// # Errors
///
/// Returns an error for anything else, such as `>=` without a version or
/// `>=1.0 <`: a requirement Zoi cannot read is not "any version".
pub fn requirement_range(req: &str) -> Result<Ranges<SemVersion>, String> {
    let req = req.trim();
    let req = req.strip_prefix('@').unwrap_or(req).trim();
    if req.is_empty() {
        return Err("empty version requirement".to_string());
    }
    if let Ok(version) = SemVersion::parse(req) {
        return Ok(Ranges::singleton(version));
    }
    if is_channel_name(req) {
        return Ok(Ranges::full());
    }
    // `>= 1.2` as `>=1.2`, so splitting on spaces keeps a comparison whole.
    let mut spaced = req.to_string();
    for op in [">=", "<=", "==", "!=", ">", "<", "=", "^", "~"] {
        let with_space = format!("{op} ");
        while spaced.contains(&with_space) {
            spaced = spaced.replace(&with_space, op);
        }
    }
    let mut range = Ranges::empty();
    for alternative in spaced.split("||") {
        let mut all = Ranges::full();
        let mut seen = false;
        for comparator in alternative
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|c| !c.is_empty())
        {
            seen = true;
            all = all.intersection(
                &comparator_range(comparator)
                    .map_err(|e| format!("{e} in '{req}'"))?
            );
        }
        if !seen {
            return Err(format!("'{req}' has an empty alternative"));
        }
        range = range.union(&all);
    }
    Ok(range)
}

/// Reads a version requirement into a `PubGrub` range, like
/// [`requirement_range`], for callers that cannot report errors: one Zoi
/// cannot read allows no version, so the solver reports the package as
/// unsatisfiable instead of picking any version.
#[must_use]
pub fn semver_to_range(req_str: &str) -> Ranges<SemVersion> {
    requirement_range(req_str).unwrap_or_else(|e| {
        eprintln!("{} Invalid version requirement: {e}", "::".bold().red());
        Ranges::empty()
    })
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
            chosen_cache: RefCell::new(FxHashMap::default()),
            option_choices: RefCell::new(FxHashMap::default()),
            dependency_targets: RefCell::new(FxHashMap::default()),
            versions: RefCell::new(FxHashMap::default())
        })
    }

    /// Settles each runtime `options` group of `deps` that nothing in
    /// `chosen` (the project's `packages({ options = ... })`) answers yet:
    /// the user picks one dependency (`all = false`) or any number of them
    /// (`all = true`). With `-y`, or without a terminal to ask on, a group
    /// that needs exactly one choice is an error rather than silently left
    /// out; a multiple-choice group is then left empty.
    ///
    /// # Errors
    ///
    /// Returns an error when a required choice cannot be asked for, or the
    /// prompt fails.
    fn choose_options(
        &self,
        deps: &types::Dependencies,
        package: &PkgName,
        version: &str,
        chosen: &mut Vec<String>
    ) -> Result<(), ZoiSolverError> {
        let Some(types::DependencyGroup::Complex(runtime)) = &deps.runtime
        else {
            return Ok(());
        };
        let mut groups: Vec<&types::DependencyOptionGroup> =
            runtime.options.iter().collect();
        let subs = match &package.sub_package {
            Some(sub) => vec![sub.clone()],
            None => self.default_subs(package, version)
        };
        for sub in &subs {
            if let Some(types::DependencyGroup::Complex(group)) =
                runtime.sub_packages.as_ref().and_then(|map| map.get(sub))
            {
                groups.extend(group.options.iter());
            }
        }
        for group in groups {
            if group.depends.is_empty()
                || group.depends.iter().any(|dep| chosen.contains(dep))
            {
                continue;
            }
            let key = (package.name.clone(), group.name.clone());
            if let Some(picked) = self.option_choices.borrow().get(&key) {
                chosen.extend(picked.iter().cloned());
                continue;
            }
            let picked = self.ask_option_group(package, group)?;
            chosen.extend(picked.iter().cloned());
            self.option_choices.borrow_mut().insert(key, picked);
        }
        Ok(())
    }

    /// Asks which dependencies of `group` to install (see
    /// [`Self::choose_options`]).
    ///
    /// # Errors
    ///
    /// Returns an error when the choice cannot be asked for, or the prompt
    /// fails.
    fn ask_option_group(
        &self,
        package: &PkgName,
        group: &types::DependencyOptionGroup
    ) -> Result<Vec<String>, ZoiSolverError> {
        use std::io::IsTerminal;
        let can_ask = !self.yes && std::io::stdin().is_terminal();
        if !can_ask {
            if group.all {
                return Ok(Vec::new());
            }
            return Err(ZoiSolverError::Dependency(format!(
                "'{}' needs a choice in its options group '{}' ({}): one of \
                 {}. {} Name the choice in the project's packages({{ options \
                 = {{ ... }} }}), or install interactively.",
                package.name,
                group.name,
                group.desc,
                group.depends.join(", "),
                if self.yes {
                    "-y does not choose for you."
                } else {
                    "There is no terminal to ask on."
                }
            )));
        }
        let prompt =
            format!("{}: {} ({})", package.name, group.name, group.desc);
        let theme = dialoguer::theme::ColorfulTheme::default();
        let picked: Vec<usize> = if group.all {
            dialoguer::MultiSelect::with_theme(&theme)
                .with_prompt(prompt)
                .items(&group.depends)
                .interact()
                .map_err(|e| ZoiSolverError::Other(e.to_string()))?
        } else {
            vec![
                dialoguer::Select::with_theme(&theme)
                    .with_prompt(prompt)
                    .items(&group.depends)
                    .default(0)
                    .interact()
                    .map_err(|e| ZoiSolverError::Other(e.to_string()))?,
            ]
        };
        Ok(picked
            .into_iter()
            .filter_map(|i| group.depends.get(i).cloned())
            .collect())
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

    /// The solver package and version range a dependency on `dep_source`
    /// (a `zoi` dependency, relative paths already made absolute) of
    /// `package` stands for. Kept for the rest of the solve: the same
    /// dependencies appear in many packages (every package needs the C
    /// library), and resolving one reads the configuration, the registry
    /// and the recipe.
    ///
    /// # Errors
    ///
    /// Returns an error if the dependency cannot be parsed or resolved, or
    /// its version requirement cannot be read.
    fn dependency_target(
        &self,
        dep_source: &str,
        package: &PkgName
    ) -> Result<(PkgName, Ranges<SemVersion>), ZoiSolverError> {
        if let Some(hit) = self.dependency_targets.borrow().get(dep_source) {
            return Ok(hit.clone());
        }
        let dep_source = dep_source.to_string();
        let req = match resolve::parse_source_string(&dep_source) {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "{} Dependency parse failed for '{}': {}",
                    "::".bold().red(),
                    dep_source,
                    e
                );
                return Err(ZoiSolverError::Dependency(format!(
                    "parse source fail for '{dep_source}': {e}"
                )));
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
                eprintln!(
                    "{} Dependency resolution failed for '{}': {}",
                    "::".bold().red(),
                    dep_source,
                    e
                );
                return Err(ZoiSolverError::Dependency(format!(
                    "resolve fail for '{dep_source}': {e}"
                )));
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
            repo: resolved_dep.repo_name.clone().unwrap_or_default(),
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
                Ok(Some(v)) => requirement_range(&v).map_err(|e| {
                    ZoiSolverError::Version(format!(
                        "dependency '{dep_source}' of {package}: {e}"
                    ))
                })?,
                Ok(None) => Ranges::full(),
                Err(e) => {
                    eprintln!(
                        "{} Version resolution failed for '{}': {}",
                        "::".bold().red(),
                        dep_source,
                        e
                    );
                    return Err(ZoiSolverError::Dependency(format!(
                        "version resolve fail for '{dep_source}': {e}"
                    )));
                }
            }
        } else {
            Ranges::full()
        };

        self.dependency_targets
            .borrow_mut()
            .insert(dep_source, (dep_name.clone(), range.clone()));
        Ok((dep_name, range))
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
        if let Some(hit) = self.versions.borrow().get(package) {
            return Ok(hit.clone());
        }
        let versions = self.list_versions(package)?;
        self.versions
            .borrow_mut()
            .insert(package.clone(), versions.clone());
        Ok(versions)
    }

    /// [`Self::get_versions`] without the cache.
    ///
    /// # Errors
    ///
    /// Returns a `ZoiSolverError` if database queries fail.
    fn list_versions(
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
            let range = requirement_range(version_spec).map_err(|e| {
                ZoiSolverError::Version(format!(
                    "zoi.lua constraint for {}/{}: {e}",
                    package.repo, package.name
                ))
            })?;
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
    /// Whether the package is pinned (an explicit source, or a single
    /// version allowed), then how often it took part in a conflict; ties
    /// go to the package discovered first (`PubGrub` breaks them so).
    type Priority = (bool, u32);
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

        // The `packages({...})` entry for this package: its sub-package's
        // own entry, else the base package's (which also covers the
        // sub-packages it lists in `sub_packages`).
        let project_spec = self.project_config.as_ref().and_then(|config| {
            config.package_spec(
                &package.repo,
                &package.name,
                package.sub_package.as_deref()
            )
        });

        if let Some(spec) = project_spec {
            if let Some(opts) = &spec.options {
                chosen_opts.extend(opts.clone());
            }
            if let Some(opt_optionals) = &spec.optionals {
                chosen_opts_opt.extend(opt_optionals.clone());
            }
        }

        let mut package_deps: Option<types::DependenciesV2> = None;

        if let Some(spec) = project_spec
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
            self.choose_options(
                v1_deps,
                package,
                &version_str,
                &mut chosen_opts
            )?;
            package_deps = Some(self.resolve_for_package(
                v1_deps,
                package,
                &version_str,
                &chosen_opts,
                &chosen_opts_opt
            ));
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
                        eprintln!(
                            "{} Failed to resolve source for deps: {}",
                            "::".bold().red(),
                            e
                        );
                        None
                    }
                }
            };

            if let Some(d) = v1_deps {
                self.choose_options(
                    &d,
                    package,
                    &version_str,
                    &mut chosen_opts
                )?;
                package_deps = Some(self.resolve_for_package(
                    &d,
                    package,
                    &version_str,
                    &chosen_opts,
                    &chosen_opts_opt
                ));
            }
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
                        let (dep_name, range) =
                            self.dependency_target(&dep_source, package)?;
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
            return Ok(Some(SemVersion::new(0, "0.0.0")));
        }
        let all_versions = self.get_versions(package)?;
        let best_version =
            all_versions.into_iter().rfind(|v| versions.contains(v));
        Ok(best_version)
    }

    /// Decides pinned packages first (they leave no choice, and constrain
    /// the rest early), then the packages that conflicted most, as uv
    /// does: settling a contested package first saves backtracking.
    fn prioritize(
        &self,
        package: &Self::P,
        range: &Self::VS,
        stats: &pubgrub::PackageResolutionStatistics
    ) -> Self::Priority {
        let pinned =
            package.explicit_source.is_some() || range.as_singleton().is_some();
        (pinned, stats.conflict_count())
    }
}
