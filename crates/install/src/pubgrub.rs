use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::ops::ControlFlow;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use colored::Colorize;
use pubgrub::{Dependencies, DependencyProvider, Ranges};
use rusqlite::params;
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;
use zoi_core::types;
use zoi_db as db;
use zoi_deps::DepExpr;
use zoi_resolver::resolve;

/// The repository (empty when not named) and name, in lower case, of a
/// package key from the `pkgs_v2` section of a `zoi.lua` file.
///
/// A key is a package source: `name`, `@repo/name`, `@repo/nested/name` or
/// `#handle@repo/name`, each with an optional `:sub_package`.
fn parse_pkgs_v2_key(key: &str) -> (String, String) {
    let key = key.strip_prefix('#').map_or(key, |rest| {
        rest.split_once('@').map_or(rest, |(_, after)| after)
    });
    let key = key.strip_prefix('@').unwrap_or(key);
    let (repo, name) = key.rsplit_once('/').unwrap_or(("", key));
    let name = name.split([':', '@']).next().unwrap_or(name);
    (repo.to_lowercase(), name.to_lowercase())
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

/// The name of the solver packages that stand for a choice between the
/// alternatives of an `or` dependency (see [`PkgName::is_virtual`]).
pub const ANY_OF: &str = "$any";

impl PkgName {
    /// Whether this is the solver's root (the request itself).
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.name == "$root"
    }

    /// Whether this stands for an `or` dependency rather than a package:
    /// its versions are its alternatives, numbered from 1, and each version
    /// depends on what that alternative needs.
    #[must_use]
    pub fn is_virtual(&self) -> bool {
        self.name == ANY_OF
    }

    /// The request that names this package and its sub-package.
    fn as_request(&self) -> resolve::PackageRequest {
        resolve::PackageRequest {
            handle: Some(self.registry.clone()),
            repo: Some(self.repo.to_lowercase()),
            name: self.name.to_lowercase(),
            sub_package: self.sub_package.clone(),
            version_spec: None
        }
    }

    /// Whether `request` names this package, whatever its sub-package.
    fn is_named_by(&self, request: &resolve::PackageRequest) -> bool {
        self.explicit_source.is_none()
            && self.name.eq_ignore_ascii_case(&request.name)
            && request
                .repo
                .as_ref()
                .is_none_or(|repo| repo.eq_ignore_ascii_case(&self.repo))
            && request
                .handle
                .as_ref()
                .is_none_or(|handle| *handle == self.registry)
    }

    /// Whether `request` names this very sub-package, or the package without
    /// one.
    fn is_part_named_by(&self, request: &resolve::PackageRequest) -> bool {
        self.is_named_by(request)
            && request.sub_package.as_ref().is_none_or(|sub| {
                self.sub_package
                    .as_ref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(sub))
            })
    }

    /// Whether `installed` is a build of this very (sub-)package.
    fn is_build(&self, installed: &types::InstallManifest) -> bool {
        installed.sub_package == self.sub_package
            && installed.name.eq_ignore_ascii_case(&self.name)
            && installed.repo.eq_ignore_ascii_case(&self.repo)
            && installed
                .registry_handle
                .eq_ignore_ascii_case(&self.registry)
    }

    /// The names a condition (`if`/`unless`) or a supplement entry can
    /// match this package by: `name`, and `name:sub` for a sub-package,
    /// lowercase.
    fn presence_keys(&self) -> Vec<String> {
        let name = self.name.to_ascii_lowercase();
        match &self.sub_package {
            Some(sub) => {
                vec![format!("{name}:{}", sub.to_ascii_lowercase()), name]
            }
            None => vec![name]
        }
    }
}

impl Display for PkgName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_root() {
            return write!(f, "the request");
        }
        if self.is_virtual() {
            return write!(
                f,
                "one of {}",
                self.sub_package.as_deref().unwrap_or_default()
            );
        }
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
    build_in_range(version, 0, req)
}

/// [`version_in_range`] for a package whose builds have the epoch `epoch`,
/// which `version` does not carry. `req` may name an epoch or not (see
/// [`requirement_range_for`]).
#[must_use]
pub fn build_in_range(version: &str, epoch: u32, req: Option<&str>) -> bool {
    let Some(req) = req else {
        return true;
    };
    match (
        SemVersion::parse(version),
        requirement_range_for(req, epoch)
    ) {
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
    /// A dependency that could not be looked up, which says nothing about
    /// whether it exists: its registry is not synced, or its recipe could
    /// not be downloaded.
    #[error("Dependency error: {0}")]
    LookUp(String),
    /// A version-related error.
    #[error("Version error: {0}")]
    Version(String),
    /// An unexpected error from another part of the system.
    #[error("Anyhow error: {0}")]
    Anyhow(#[from] anyhow::Error),
    /// Other miscellaneous errors.
    #[error("Other error: {0}")]
    Other(String),
    /// The solve ran past its time limit (see
    /// [`ZoiDependencyProvider::deadline`]).
    #[error("the solver ran out of time")]
    Cancelled
}

impl ZoiSolverError {
    /// The error for a dependency that did not resolve because of `e`, as
    /// `message` tells.
    fn unresolved(e: &anyhow::Error, message: String) -> Self {
        use zoi_core::progress::Code;
        match Code::of(e) {
            Some(Code::NotFound) => Self::Dependency(message),
            _ => Self::LookUp(message)
        }
    }
}

/// Choices the command line makes for every resolution in this run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SolverOptions {
    /// Leave out recommended packages and supplements
    /// (`--no-recommends`).
    pub no_recommends: bool,
    /// Dependencies to pick in `options` groups (`--choose`): a group
    /// takes those of its entries that one of these names, as written
    /// (`zoi:@core/foo`), as a source (`@core/foo`) or by package name
    /// (`foo`).
    pub choose: Vec<String>,
    /// Optional dependencies to install (`--with`), named as in `choose`.
    pub with: Vec<String>,
    /// Take the first entry of a group nobody chose from, instead of
    /// failing: for a plan, which tells of the choice ([`offers`]).
    pub presume: bool
}

/// Something a package leaves to whoever installs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The dependency as its package writes it, which `--choose` and
    /// `--with` take.
    pub entry: String,
    /// The package (`@main/gmic`), or another manager's (`native:gmic`).
    pub package: String,
    /// What it is for, if its package says so.
    pub about: Option<String>,
    /// Whether it is installed as things are.
    pub picked: bool
}

/// An `options` group: a choice to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Its name.
    pub name: String,
    /// What is asked.
    pub question: String,
    /// Whether any number of them can be picked, not exactly one.
    pub many: bool,
    /// What there is to pick from.
    pub options: Vec<Offer>
}

/// The dependency `entry`, `picked` or not. `None` for one that only holds
/// under conditions, which nobody can pick.
fn offer(entry: &str, picked: bool) -> Option<Offer> {
    if zoi_deps::is_rich_dependency(entry) {
        return None;
    }
    let parsed = zoi_deps::parse_dependency_string(entry).ok()?;
    Some(Offer {
        entry: entry.to_string(),
        package: if parsed.manager == "zoi" {
            parsed.package.to_string()
        } else {
            format!("{}:{}", parsed.manager, parsed.package)
        },
        about: parsed.description.map(str::to_string),
        picked
    })
}

/// The choices that `deps` leaves to whoever installs the sub-packages
/// `subs` of a package (none, for one that is not split), and its optional
/// dependencies, with what `chosen` and `optionals` picked.
#[must_use]
pub fn offers(
    deps: &types::Dependencies,
    subs: &[String],
    chosen: &[String],
    optionals: &[String]
) -> (Vec<Choice>, Vec<Offer>) {
    let Some(types::DependencyGroup::Complex(runtime)) = &deps.runtime else {
        return (Vec::new(), Vec::new());
    };
    let mut groups = vec![runtime];
    for sub in subs {
        if let Some(types::DependencyGroup::Complex(group)) =
            runtime.sub_packages.as_ref().and_then(|map| map.get(sub))
        {
            groups.push(group);
        }
    }
    let choices = groups
        .iter()
        .flat_map(|group| &group.options)
        .map(|group| Choice {
            name: group.name.clone(),
            question: group.desc.clone(),
            many: group.all,
            options: group
                .depends
                .iter()
                .filter_map(|entry| offer(entry, chosen.contains(entry)))
                .collect()
        })
        .filter(|choice| !choice.options.is_empty())
        .collect();
    let mut extras: Vec<Offer> = Vec::new();
    for entry in groups.iter().flat_map(|group| &group.optional) {
        if extras.iter().all(|known| known.entry != *entry) {
            extras.extend(offer(entry, optionals.contains(entry)));
        }
    }
    (choices, extras)
}

/// The options set by [`set_solver_options`].
static SOLVER_OPTIONS: std::sync::Mutex<Option<SolverOptions>> =
    std::sync::Mutex::new(None);

/// Sets the options every resolution in this process uses.
pub fn set_solver_options(options: SolverOptions) {
    *SOLVER_OPTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(options);
}

/// The options set by [`set_solver_options`]; `ZOI_NO_RECOMMENDS=1` also
/// turns recommendations off.
#[must_use]
pub fn solver_options() -> SolverOptions {
    let mut options = SOLVER_OPTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    if std::env::var("ZOI_NO_RECOMMENDS").is_ok_and(|v| v == "1") {
        options.no_recommends = true;
    }
    options
}

/// What a dependency expression asks of the solver, for one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lowered {
    /// Solver packages (real or [`PkgName::is_virtual`]) and their ranges.
    pub deps: FxHashMap<PkgName, Ranges<SemVersion>>,
    /// Other managers' dependency strings (`native:openssl`).
    pub external: Vec<String>
}

impl Lowered {
    /// Adds `other`'s requirements; ranges on the same package intersect.
    fn merge(&mut self, other: Lowered) {
        for (name, range) in other.deps {
            match self.deps.get_mut(&name) {
                Some(existing) => *existing = existing.intersection(&range),
                None => {
                    self.deps.insert(name, range);
                }
            }
        }
        for dep in other.external {
            if !self.external.contains(&dep) {
                self.external.push(dep);
            }
        }
    }
}

/// The keys of every installed package, for preferring installed
/// alternatives and evaluating conditions (see
/// [`PkgName::presence_keys`]).
pub(crate) fn installed_keys() -> FxHashSet<String> {
    let mut keys = FxHashSet::default();
    if let Ok(installed) =
        zoi_resolver::local::get_installed_packages_with_type()
    {
        for pkg in installed {
            let name = pkg.name.to_ascii_lowercase();
            if let Some(sub) = &pkg.sub_package {
                keys.insert(format!("{name}:{}", sub.to_ascii_lowercase()));
            }
            keys.insert(name);
        }
    }
    keys
}

/// The dependencies that were chosen for an installed package, which its next
/// build keeps.
struct KeptChoices {
    /// The package.
    package: Arc<types::InstallManifest>,
    /// Of its `options` groups.
    options: Vec<String>,
    /// Its optional dependencies.
    optionals: Vec<String>
}

/// What was chosen for the packages installed in `scope` (in any without
/// one).
fn kept_choices(scope: Option<types::Scope>) -> Vec<KeptChoices> {
    zoi_resolver::local::installed_manifests()
        .unwrap_or_default()
        .into_iter()
        .filter(|package| scope.is_none_or(|scope| scope == package.scope))
        .filter(|package| {
            !package.chosen_options.is_empty()
                || !package.chosen_optionals.is_empty()
        })
        .map(|package| KeptChoices {
            options: package.chosen_options.clone(),
            optionals: package.chosen_optionals.clone(),
            package
        })
        .collect()
}

/// The recommendations of an installed package that are not installed: they
/// were removed, or left out when it was installed.
struct Declined {
    /// The package.
    package: types::InstallManifest,
    /// Them, as in its recipe, and the supplements it had.
    entries: Vec<String>
}

/// What was declined of the packages installed in `scope` (in any without
/// one). `present` are the keys of all installed packages.
fn declined_recommendations(
    scope: Option<types::Scope>,
    present: &FxHashSet<String>
) -> Vec<Declined> {
    zoi_resolver::local::get_installed_packages()
        .unwrap_or_default()
        .into_iter()
        .filter(|package| scope.is_none_or(|scope| scope == package.scope))
        .filter_map(|mut package| {
            let mut entries = std::mem::take(&mut package.recommended);
            entries.retain(|entry| {
                entry_expr(entry)
                    .is_ok_and(|expr| !condition_holds(&expr, present))
            });
            (!entries.is_empty()).then_some(Declined { package, entries })
        })
        .collect()
}

/// Whether two entries of dependency lists name the same package: the
/// description behind it can change from one build to the next.
fn is_same_entry(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (
        zoi_deps::parse_dependency_string(a),
        zoi_deps::parse_dependency_string(b)
    ) {
        (Ok(a), Ok(b)) => a.manager == b.manager && a.package == b.package,
        _ => false
    }
}

/// The keys a dependency term matches (see [`PkgName::presence_keys`]):
/// `name:sub` when it names a sub-package, else `name`. `None` for another
/// manager's package or a term that cannot be read.
fn term_key(term: &str) -> Option<String> {
    let dep = zoi_deps::parse_dependency_string(term).ok()?;
    if dep.manager != "zoi" {
        return None;
    }
    let req = resolve::parse_source_string(dep.package).ok()?;
    let name = req.name.to_ascii_lowercase();
    Some(match req.sub_package.filter(|s| !s.is_empty()) {
        Some(sub) => format!("{name}:{}", sub.to_ascii_lowercase()),
        None => name
    })
}

/// Whether the condition `expr` holds when the packages with the keys
/// `present` are installed or being installed. A term holds when its
/// package (and sub-package, if it names one) is present; versions in
/// conditions are not compared.
#[must_use]
pub fn condition_holds<S: std::hash::BuildHasher>(
    expr: &DepExpr,
    present: &std::collections::HashSet<String, S>
) -> bool {
    match expr {
        DepExpr::Term(term) => {
            term_key(term).is_some_and(|k| present.contains(&k))
        }
        DepExpr::Or(items) => items.iter().any(|i| condition_holds(i, present)),
        DepExpr::And(items) | DepExpr::With(items) => {
            items.iter().all(|i| condition_holds(i, present))
        }
        DepExpr::If {
            then,
            condition,
            otherwise
        } => {
            if condition_holds(condition, present) {
                condition_holds(then, present)
            } else {
                otherwise
                    .as_ref()
                    .is_some_and(|o| condition_holds(o, present))
            }
        }
        DepExpr::Unless {
            then,
            condition,
            otherwise
        } => {
            if condition_holds(condition, present) {
                otherwise
                    .as_ref()
                    .is_some_and(|o| condition_holds(o, present))
            } else {
                condition_holds(then, present)
            }
        }
    }
}

/// Whether the `--choose` value `choice` names the options-group entry
/// `dep`: as written (`zoi:@core/foo:desc`), as its package
/// (`@core/foo`, `@core/foo:sub`) or by the package's name (`foo`,
/// `foo:sub`).
#[must_use]
pub fn choice_names(choice: &str, dep: &str) -> bool {
    if choice == dep {
        return true;
    }
    let Ok(parsed) = zoi_deps::parse_dependency_string(dep) else {
        return false;
    };
    if choice == parsed.package {
        return true;
    }
    if parsed.manager != "zoi" {
        return choice == format!("{}:{}", parsed.manager, parsed.package);
    }
    term_key(dep).is_some_and(|key| key.eq_ignore_ascii_case(choice))
}

/// Reads a dependency entry as an expression: a boolean dependency's, or
/// a plain string as a single term.
///
/// # Errors
///
/// Returns an error if a boolean dependency is malformed.
pub(crate) fn entry_expr(entry: &str) -> Result<DepExpr, ZoiSolverError> {
    if zoi_deps::is_rich_dependency(entry) {
        zoi_deps::parse_rich_dependency(entry)
            .map(|rich| rich.expr)
            .map_err(|e| ZoiSolverError::Dependency(e.to_string()))
    } else {
        Ok(DepExpr::Term(entry.to_string()))
    }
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
    versions: RefCell<FxHashMap<PkgName, Rc<[SemVersion]>>>,
    /// The packages this solve has decided on so far. One it went back on
    /// can still be in it, so this only orders choices.
    decided: RefCell<FxHashSet<PkgName>>,
    /// See [`Self::versioned_sources`].
    versioned_sources: std::cell::OnceCell<Vec<String>>,
    /// The handles of the configured registries, read when first needed.
    handles: std::cell::OnceCell<Vec<String>>,
    /// The order of each registry's repositories (see
    /// [`resolve::repo_order`]), by its handle.
    repo_orders: RefCell<FxHashMap<String, Rc<[String]>>>,
    /// The repository and name, in lower case, of the installed packages, read
    /// when first needed.
    installed_ids: std::cell::OnceCell<FxHashSet<(String, String)>>,
    /// The command line's choices (`--no-recommends`, `--choose`).
    pub options: SolverOptions,
    /// The locks (`zoi pin`) the solve respects.
    pub locks: Vec<zoi_core::pin::PinnedPackage>,
    /// The packages a lock took versions away from, with the lock: named
    /// when the solve fails.
    pub lock_hits: RefCell<FxHashMap<PkgName, zoi_core::pin::PinnedPackage>>,
    /// The alternatives of each `or` dependency (see
    /// [`PkgName::is_virtual`]): what each needs, or `None` when it cannot
    /// be resolved (a package that does not exist).
    pub virtuals: RefCell<FxHashMap<PkgName, Vec<Option<Lowered>>>>,
    /// Dependencies that are only recommended (parent, dependency): the
    /// solve leaves them out instead of failing over them.
    pub weak_edges: RefCell<FxHashSet<(PkgName, PkgName)>>,
    /// Recommended dependencies left out after they made the solve fail.
    pub dropped_weak: FxHashSet<(PkgName, PkgName)>,
    /// Packages present besides the installed ones and the request, for
    /// conditions: what earlier solves of this request picked.
    pub extra_present: FxHashSet<String>,
    /// Each condition evaluated during the solve, with its result.
    pub conditions: RefCell<Vec<(DepExpr, bool)>>,
    /// What was chosen for the installed packages (read once).
    kept_choices: std::cell::OnceCell<Vec<KeptChoices>>,
    /// What was declined for the installed packages (read once).
    declined: std::cell::OnceCell<Vec<Declined>>,
    /// The installed packages' keys, read when first needed.
    installed: std::cell::OnceCell<FxHashSet<String>>,
    /// The packages added because they supplement a package in the
    /// solution, with that package when it is known.
    pub supplement_parents: FxHashMap<PkgName, Option<PkgName>>,
    /// Each `options` group asked about, by package and group name, with
    /// its entries: the choices failing solves may suggest instead.
    pub option_groups:
        RefCell<FxHashMap<(String, String), (bool, Vec<String>)>>,
    /// Do not print warnings (the solves that look for suggested fixes).
    pub silent: bool,
    /// Note the requirements no known package provides even when silent (see
    /// [`ZoiDependencyProvider::take_unknown_provider_warnings`]).
    pub notes_unknown: bool,
    /// Give up past this instant (see [`ZoiSolverError::Cancelled`]).
    pub deadline: Option<std::time::Instant>,
    /// Treat a version of a package whose dependencies cannot be resolved as
    /// one that cannot be installed, instead of ending the solve: another
    /// alternative of an `or` dependency, or leaving out a recommendation,
    /// may still work.
    pub skip_unresolvable: bool,
    /// While positive, failures to resolve a dependency are expected (an
    /// `or` alternative or a recommendation) and not printed.
    quiet_depth: std::cell::Cell<u32>,
    /// The packages of the synced registries that supplement others, with
    /// what they supplement, read when first needed.
    supplements: std::cell::OnceCell<Vec<(String, Vec<DepExpr>)>>,
    /// The packages known to be in the transaction: the requested ones, and
    /// what earlier solves picked for other reasons. Among several providers
    /// of one name, they go first.
    in_transaction: Vec<resolve::PackageRequest>,
    /// The choice made for each dependency that several packages match, by
    /// its source, with the solver package taken.
    provider_choices:
        RefCell<BTreeMap<String, (PkgName, resolve::ProviderChoice)>>,
    /// Dependencies added for a detected requirement (parent, dependency),
    /// with the capability (`so:libssl.so.3`) they provide: shown apart
    /// from declared dependencies.
    pub auto_edges: RefCell<FxHashMap<(PkgName, PkgName), String>>,
    /// The packages of the synced registries that provide each capability,
    /// as looked up during the solve.
    capability_providers:
        RefCell<FxHashMap<String, Vec<(String, db::CapabilityProvider)>>>,
    /// The capabilities installed packages provide, read when first
    /// needed.
    installed_capabilities: std::cell::OnceCell<FxHashSet<String>>,
    /// Whether a detected requirement no known package provides is an
    /// error rather than a warning (see [`strict_auto_deps`]).
    pub strict_auto_deps: bool,
    /// The detected requirements already warned about, so a solve that
    /// runs again does not repeat them.
    warned_requirements: RefCell<FxHashSet<String>>,
    /// The warnings about requirements no package records as provided, by the
    /// package that has them, held until the resolution is done: a
    /// package the host turns out to provide itself is not installed, so
    /// its warnings are dropped (see
    /// [`ZoiDependencyProvider::take_unknown_provider_warnings`]).
    unknown_provider_warnings: RefCell<Vec<(PkgName, String)>>
}

/// Whether a detected requirement that no known package provides fails
/// the solve: `strict_auto_deps: true` in the configuration, or
/// `ZOI_STRICT_AUTO_DEPS=1`. Off by default, so packages keep installing
/// with their declared dependencies while a registry's providers have not
/// been rebuilt to record what they provide.
#[must_use]
pub fn strict_auto_deps() -> bool {
    std::env::var("ZOI_STRICT_AUTO_DEPS").is_ok_and(|v| v == "1")
        || zoi_core::config::read_config().is_ok_and(|c| c.strict_auto_deps)
}

/// The prefix of the keys [`ZoiDependencyProvider::providers_of`] caches
/// the packages shipping a library file under (see
/// [`db::find_library_file_providers`]).
const LIBRARY_FILE: &str = "file:";

/// Like [`LIBRARY_FILE`], for the packages shipping a pkg-config file (see
/// [`db::find_pkgconfig_file_providers`]).
const PKGCONFIG_FILE: &str = "pcfile:";

/// Like [`LIBRARY_FILE`], for the packages whose recipe lists a library in
/// its `provides` (see [`db::find_declared_library_providers`]).
const LIBRARY_NAME: &str = "name:";

/// Who has a library or pkg-config file that no package records as provided
/// (see [`ZoiDependencyProvider::unrecorded_provider`]).
enum Unrecorded {
    /// The package that needs it, or one its recipe declares, required or
    /// not: only the record is missing.
    Declared,
    /// This package (`@core/foo`), which the recipe does not declare.
    Undeclared(String),
    /// No package known.
    Unknown
}

/// The handles of the configured registries, the default one first.
fn registry_handles() -> Vec<String> {
    let Ok(config) = zoi_core::config::read_config() else {
        return Vec::new();
    };
    config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|registry| registry.handle.clone())
        .filter(|handle| !handle.is_empty())
        .collect()
}

/// The solver package for the package `row` of the registry `handle`.
fn provider_name(handle: &str, row: &db::CapabilityProvider) -> PkgName {
    PkgName {
        name: row.name.clone(),
        sub_package: row.sub_package.clone(),
        repo: row.repo.clone(),
        registry: handle.to_string(),
        explicit_source: None
    }
}

/// The capabilities the installed packages provide: what their archives
/// were detected to provide, and the `so:`/`pkgconfig:` entries of their
/// `provides`, as capability keys (`so:libc.so.6`,
/// `so:libc.so.6(GLIBC_2.34)`, `pkgconfig:zlib`).
fn installed_capabilities() -> FxHashSet<String> {
    let mut caps = FxHashSet::default();
    let Ok(installed) = zoi_resolver::local::installed_manifests() else {
        return caps;
    };
    for manifest in &installed {
        let detected = manifest
            .detected_deps
            .iter()
            .flat_map(|d| d.provides.iter());
        let declared = manifest.provides.iter().flatten();
        for provide in detected.chain(declared) {
            if let Some(cap) = zoi_core::autodeps::Capability::parse(provide) {
                caps.insert(match &cap.symbol_version {
                    Some(version) => format!("{}({version})", cap.key()),
                    None => cap.key()
                });
            }
        }
    }
    caps
}

/// Whether something installed provides all that `need` asks for.
pub(crate) fn installed_provide(
    need: &zoi_core::autodeps::Requirement
) -> bool {
    let installed = installed_capabilities();
    need.capabilities()
        .iter()
        .all(|cap| installed.contains(cap))
}

/// Whether the newest builds of the synced registries provide all that `need`
/// asks for. Only packages that `counts` accepts (registry, repository and
/// name) are looked at. One whose build did not record what it provides is
/// found by the library file it ships.
pub(crate) fn newest_provide(
    need: &zoi_core::autodeps::Requirement,
    counts: impl Fn(&str, &str, &str) -> bool
) -> bool {
    let handles = registry_handles();
    let any =
        |rows: &dyn Fn(&str) -> anyhow::Result<Vec<db::CapabilityProvider>>| {
            handles.iter().any(|handle| {
                rows(handle).is_ok_and(|rows| {
                    rows.iter().any(|row| counts(handle, &row.repo, &row.name))
                })
            })
        };
    let recorded = need
        .capabilities()
        .iter()
        .all(|cap| any(&|handle| db::find_capability_providers(handle, cap)));
    recorded
        || need
            .key
            .strip_prefix(zoi_core::autodeps::SO_PREFIX)
            .is_some_and(|file| {
                any(&|handle| {
                    let mut rows =
                        db::find_library_file_providers(handle, file)?;
                    rows.retain(|row| !row.recorded);
                    Ok(rows)
                })
            })
}

/// A staged path (`pkgstore/bin/foo`) as people know it (`bin/foo`).
fn display_needed_by(path: &str) -> &str {
    ["pkgstore/", "usrroot/", "usrhome/"]
        .iter()
        .find_map(|prefix| path.strip_prefix(prefix))
        .unwrap_or(path)
}

/// The packages of every synced registry that supplement others: each as
/// a source (`#handle@repo/name[:sub]`) with the expressions it
/// supplements.
pub fn registry_supplements() -> Vec<(String, Vec<DepExpr>)> {
    let handles = registry_handles();
    let mut out = Vec::new();
    for handle in handles {
        let Ok(entries) = db::list_supplements(&handle) else {
            continue;
        };
        for entry in entries {
            let source = match &entry.sub_package {
                Some(sub) => {
                    format!("#{handle}@{}/{}:{sub}", entry.repo, entry.name)
                }
                None => format!("#{handle}@{}/{}", entry.repo, entry.name)
            };
            let exprs: Vec<DepExpr> = entry
                .supplements
                .iter()
                .filter_map(|s| entry_expr(s).ok())
                .collect();
            if !exprs.is_empty() {
                out.push((source, exprs));
            }
        }
    }
    out
}

/// Whether `req` names a channel (`stable`, `lts`, `latest`): those are
/// mapped to versions elsewhere, so as a range they allow every version.
pub(crate) fn is_channel_name(req: &str) -> bool {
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

/// What the bound `version` of a comparison with `op` is for a package with
/// the epoch `epoch`, whose versions the solver knows without it: the version
/// to compare with, or the whole answer when the epochs already decide.
fn bound_for(
    op: &str,
    mut version: SemVersion,
    epoch: u32
) -> ControlFlow<Ranges<SemVersion>, SemVersion> {
    if version.epoch == epoch {
        version.epoch = 0;
        return ControlFlow::Continue(version);
    }
    if version.epoch == 0 || version.epoch > epoch {
        // Without an epoch only the version counts. One the package has not
        // reached yet is above all its versions, as it orders already.
        return ControlFlow::Continue(version);
    }
    // Every build is newer than one of an earlier epoch.
    ControlFlow::Break(match op {
        ">=" | ">" | "!=" => Ranges::full(),
        _ => Ranges::empty()
    })
}

/// The range of one comparison (`>=1.2`, `^1.2`, `!=2.0`, `1.2.*`, `1.2`)
/// for a package with the epoch `epoch`.
fn comparator_range(
    comparator: &str,
    epoch: u32
) -> Result<Ranges<SemVersion>, String> {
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
        let low = match bound_for(op, low, epoch) {
            ControlFlow::Continue(low) => low,
            ControlFlow::Break(decided) => return Ok(decided)
        };
        let components = numeric_components(&low.version);
        let Some(last) = components.len().checked_sub(1) else {
            return Err(format!("'{comparator}' is not a version range"));
        };
        let high = SemVersion::new(low.epoch, &bump(&components, last));
        return Ok(half_open(low, high));
    }
    let version = SemVersion::parse(bound)
        .map_err(|_| format!("'{comparator}' is not a version comparison"))?;
    let version = match bound_for(op, version, epoch) {
        ControlFlow::Continue(version) => version,
        ControlFlow::Break(decided) => return Ok(decided)
    };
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
    requirement_range_for(req, 0)
}

/// [`requirement_range`] on a package with the epoch `epoch`, for versions
/// that do not carry it (the solver's candidates, a manifest's `version`).
///
/// A bound without an epoch compares the version alone (`<3` allows 2.0 of
/// any epoch); one with an epoch compares both (`>=1_2.0` allows 2.0 of epoch
/// 1 and every version of epoch 2).
///
/// # Errors
///
/// Returns an error in the cases [`requirement_range`] does.
pub fn requirement_range_for(
    req: &str,
    epoch: u32
) -> Result<Ranges<SemVersion>, String> {
    let req = req.trim();
    let req = req.strip_prefix('@').unwrap_or(req).trim();
    if req.is_empty() {
        return Err("empty version requirement".to_string());
    }
    if let Ok(version) = SemVersion::parse(req) {
        return Ok(match bound_for("=", version, epoch) {
            ControlFlow::Continue(version) => Ranges::singleton(version),
            ControlFlow::Break(decided) => decided
        });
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
                &comparator_range(comparator, epoch)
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

        // A damaged file must not let pinned packages be upgraded. A system
        // without a home directory just has no pins.
        let read = |locks: std::io::Result<Vec<_>>| match locks {
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(e),
            locks => Ok(locks.unwrap_or_default())
        };
        let mut locks = read(zoi_core::pin::get_pinned_packages())?;
        // Root's hold the system's packages for everyone. The user's own
        // come first: the first one on a package counts.
        if scope == Some(types::Scope::System) {
            locks.extend(read(zoi_core::pin::get_system_pinned_packages())?);
        }

        let in_transaction: Vec<resolve::PackageRequest> = root_deps
            .keys()
            .filter(|name| name.explicit_source.is_none())
            .map(PkgName::as_request)
            .collect();

        Ok(Self {
            in_transaction,
            provider_choices: RefCell::new(BTreeMap::new()),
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
            versions: RefCell::new(FxHashMap::default()),
            decided: RefCell::new(FxHashSet::default()),
            versioned_sources: std::cell::OnceCell::new(),
            handles: std::cell::OnceCell::new(),
            repo_orders: RefCell::new(FxHashMap::default()),
            installed_ids: std::cell::OnceCell::new(),
            options: solver_options(),
            locks,
            lock_hits: RefCell::new(FxHashMap::default()),
            virtuals: RefCell::new(FxHashMap::default()),
            weak_edges: RefCell::new(FxHashSet::default()),
            dropped_weak: FxHashSet::default(),
            extra_present: FxHashSet::default(),
            conditions: RefCell::new(Vec::new()),
            kept_choices: std::cell::OnceCell::new(),
            declined: std::cell::OnceCell::new(),
            installed: std::cell::OnceCell::new(),
            supplement_parents: FxHashMap::default(),
            option_groups: RefCell::new(FxHashMap::default()),
            silent: false,
            notes_unknown: false,
            deadline: None,
            skip_unresolvable: false,
            quiet_depth: std::cell::Cell::new(0),
            supplements: std::cell::OnceCell::new(),
            auto_edges: RefCell::new(FxHashMap::default()),
            capability_providers: RefCell::new(FxHashMap::default()),
            installed_capabilities: std::cell::OnceCell::new(),
            strict_auto_deps: strict_auto_deps(),
            warned_requirements: RefCell::new(FxHashSet::default()),
            unknown_provider_warnings: RefCell::new(Vec::new())
        })
    }

    /// After a solve that picked `solution`: whether a condition evaluated
    /// during it would now come out differently, because a package the
    /// solve picked makes it hold (or no longer hold). The picked packages
    /// are added to [`Self::extra_present`] either way, so the next solve
    /// sees them.
    pub fn update_conditions(&mut self, solution: &[PkgName]) -> bool {
        for name in solution {
            self.extra_present.extend(name.presence_keys());
        }
        if self.conditions.borrow().is_empty() {
            return false;
        }
        let present = self.present();
        self.conditions.borrow().iter().any(|(condition, was)| {
            condition_holds(condition, &present) != *was
        })
    }

    /// The packages `solution` took for the dependencies that several
    /// packages match: declared on a name, or detected (a library).
    fn choices_made(
        &self,
        solution: &[(PkgName, SemVersion)]
    ) -> Vec<(PkgName, resolve::ProviderChoice)> {
        let mut made: Vec<(PkgName, resolve::ProviderChoice)> = self
            .provider_choices
            .borrow()
            .values()
            .filter(|(name, _)| solution.iter().any(|(n, _)| n == name))
            .cloned()
            .collect();
        let auto_edges = self.auto_edges.borrow();
        let mut detected: BTreeMap<String, (PkgName, Vec<PkgName>)> =
            BTreeMap::new();
        for ((_, dep), key) in &*auto_edges {
            let Some((_, version)) = solution
                .iter()
                .find(|(name, _)| name == dep && name.is_virtual())
            else {
                continue;
            };
            let Some(taken) = self
                .alternative(dep, version)
                .and_then(|alt| alt.deps.into_keys().next())
            else {
                continue;
            };
            let others: Vec<PkgName> = self
                .virtuals
                .borrow()
                .get(dep)
                .into_iter()
                .flatten()
                .flatten()
                .flat_map(|alt| alt.deps.keys())
                .filter(|name| **name != taken)
                .cloned()
                .collect();
            detected.insert(format!("{key} {dep}"), (taken, others));
        }
        for (key, (taken, others)) in detected {
            let id = |name: &PkgName| {
                let id = format!("@{}/{}", name.repo, name.name);
                let id = match &name.sub_package {
                    Some(sub) => format!("{id}:{sub}"),
                    None => id
                };
                if name.registry == taken.registry {
                    id
                } else {
                    format!("#{}{id}", name.registry)
                }
            };
            let choice = resolve::ProviderChoice {
                wanted: key
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                chosen: id(&taken),
                others: others.iter().map(id).collect(),
                picked: false
            };
            made.push((taken, choice));
        }
        made
    }

    /// After a solve that picked `solution`: whether a dependency that
    /// several packages match got one of them while another is in the
    /// solution anyway. That one is then part of the transaction, and the
    /// next solve takes it. An installed package and one the user picked
    /// stay. Two sub-packages of one package count as different ones here:
    /// they can conflict (`iptables:main` and `iptables:legacy`).
    pub fn update_provider_choices(
        &mut self,
        solution: &[(PkgName, SemVersion)]
    ) -> bool {
        let mut found: Vec<resolve::PackageRequest> = Vec::new();
        for (name, choice) in self.choices_made(solution) {
            let known = || self.in_transaction.iter().chain(&found);
            if choice.picked
                || known().any(|known| name.is_part_named_by(known))
                || self.is_installed(&name)
            {
                continue;
            }
            // With the package itself part of the transaction, only another
            // sub-package of it is a better choice.
            let package_known = known().any(|known| name.is_named_by(known));
            let better = choice.others.iter().find_map(|id| {
                let mut request = resolve::parse_source_string(id).ok()?;
                request.handle.get_or_insert_with(|| name.registry.clone());
                (!name.is_part_named_by(&request)
                    && (!package_known || name.is_named_by(&request))
                    && solution.iter().any(|(n, _)| {
                        n.is_part_named_by(&request)
                            && !known().any(|k| n.is_part_named_by(k))
                    }))
                .then_some(request)
            });
            found.extend(better);
        }
        if found.is_empty() {
            return false;
        }
        self.in_transaction.extend(found);
        self.dependency_targets.borrow_mut().clear();
        self.provider_choices.borrow_mut().clear();
        true
    }

    /// Says which package was taken for each dependency of `solution` that
    /// several packages match, unless this solve is silent.
    pub fn announce_provider_choices(
        &self,
        solution: &[(PkgName, SemVersion)]
    ) {
        if self.silent {
            return;
        }
        for (_, choice) in self.choices_made(solution) {
            choice.announce();
        }
    }

    /// Whether a package of `name`'s repository and name is installed.
    fn is_installed(&self, name: &PkgName) -> bool {
        self.installed_ids
            .get_or_init(|| {
                zoi_resolver::local::get_installed_packages_with_type()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| {
                        (
                            p.repo.to_ascii_lowercase(),
                            p.name.to_ascii_lowercase()
                        )
                    })
                    .collect()
            })
            .contains(&(
                name.repo.to_ascii_lowercase(),
                name.name.to_ascii_lowercase()
            ))
    }

    /// The handles of the configured registries, the default one first.
    fn handles(&self) -> &[String] {
        self.handles.get_or_init(registry_handles)
    }

    /// The order of the repositories of the registry `handle`; empty when it
    /// is not known.
    fn repo_order(&self, handle: &str) -> Rc<[String]> {
        if let Some(order) = self.repo_orders.borrow().get(handle) {
            return Rc::clone(order);
        }
        let order: Rc<[String]> = resolve::registry_dir(handle)
            .ok()
            .and_then(|dir| resolve::repo_order(&dir))
            .unwrap_or_default()
            .into();
        self.repo_orders
            .borrow_mut()
            .insert(handle.to_string(), Rc::clone(&order));
        order
    }

    /// Adds, as recommended requests, the packages that supplement one in
    /// `solution` and are not in it yet; returns whether any was added.
    /// Nothing is added with `--no-recommends`, and a supplement that once
    /// made the solve fail is not added again.
    pub fn add_supplements(&mut self, solution: &[PkgName]) -> bool {
        if self.options.no_recommends {
            return false;
        }
        let candidates = self.supplements.get_or_init(registry_supplements);
        if candidates.is_empty() {
            return false;
        }
        let mut keys: FxHashMap<String, &PkgName> = FxHashMap::default();
        for name in solution.iter().filter(|n| !n.is_virtual()) {
            for key in name.presence_keys() {
                keys.entry(key).or_insert(name);
            }
        }
        let present: FxHashSet<String> = keys.keys().cloned().collect();
        let mut added = Vec::new();
        for (source, exprs) in candidates {
            let Some(trigger) =
                exprs.iter().find(|e| condition_holds(e, &present))
            else {
                continue;
            };
            let root = PkgName {
                name: "$root".to_string(),
                sub_package: None,
                repo: String::new(),
                registry: String::new(),
                explicit_source: None
            };
            let Ok((name, _)) =
                self.quietly(|| self.dependency_target(source, &root))
            else {
                continue;
            };
            if solution.contains(&name)
                || self.root_deps.contains_key(&name)
                || self.dropped_weak.contains(&(root, name.clone()))
            {
                continue;
            }
            // The package the trigger names, as the supplement's parent.
            let parent = trigger
                .terms()
                .iter()
                .filter_map(|t| term_key(t))
                .find_map(|k| keys.get(&k).map(|p| (*p).clone()));
            let own = name.presence_keys();
            if parent.as_ref().is_some_and(|parent| {
                self.declined(parent)
                    .iter()
                    .filter_map(|entry| term_key(entry))
                    .any(|key| own.first() == Some(&key))
            }) {
                continue;
            }
            added.push((name, parent));
        }
        let any = !added.is_empty();
        for (name, parent) in added {
            self.supplement_parents.insert(name.clone(), parent);
            self.root_deps.insert(name, Ranges::full());
        }
        any
    }

    /// Whether `name` is a recommended (weak) dependency of `parent` in
    /// the last solve, or a supplement `$root` requests.
    #[must_use]
    pub fn is_weak(&self, parent: &PkgName, name: &PkgName) -> bool {
        (parent.is_root() && self.supplement_parents.contains_key(name))
            || self
                .weak_edges
                .borrow()
                .contains(&(parent.clone(), name.clone()))
    }

    /// Forgets what the last solve worked out from the current inputs
    /// (dependencies, `or` alternatives, conditions), before solving again
    /// with changed ones: a recommendation dropped, a condition that now
    /// holds, a supplement added. What does not depend on them (versions,
    /// dependency targets, option choices) is kept.
    pub fn reset_solve(&self) {
        self.deps_cache.borrow_mut().clear();
        self.chosen_cache.borrow_mut().clear();
        self.virtuals.borrow_mut().clear();
        self.weak_edges.borrow_mut().clear();
        self.conditions.borrow_mut().clear();
        self.auto_edges.borrow_mut().clear();
        self.decided.borrow_mut().clear();
    }

    /// Whether the solve so far had a choice: an `or` dependency, several
    /// providers of a library, or a recommendation.
    #[must_use]
    pub fn has_choices(&self) -> bool {
        !self.virtuals.borrow().is_empty()
            || !self.weak_edges.borrow().is_empty()
            || !self.supplement_parents.is_empty()
    }

    /// Prints a warning, unless this solve is silent or the failure is
    /// expected (see [`Self::quiet_depth`]).
    fn warn(&self, message: &str) {
        if !self.silent && self.quiet_depth.get() == 0 {
            eprintln!("{} {message}", "::".bold().red());
        }
    }

    /// Runs `f` with dependency failures not printed (see
    /// [`Self::quiet_depth`]).
    fn quietly<T>(&self, f: impl FnOnce() -> T) -> T {
        self.quiet_depth.set(self.quiet_depth.get() + 1);
        let result = f();
        self.quiet_depth
            .set(self.quiet_depth.get().saturating_sub(1));
        result
    }

    /// The version `zoi.lua` asks for `package`, if it names one: the entry
    /// with its repository goes before one with the bare name.
    fn project_constraint(&self, package: &PkgName) -> Option<&String> {
        let name = package.name.to_lowercase();
        self.pkgs_v2_constraints
            .get(&(package.repo.to_lowercase(), name.clone()))
            .or_else(|| self.pkgs_v2_constraints.get(&(String::new(), name)))
    }

    /// The lock on `package`, if one applies to it.
    #[must_use]
    pub fn lock_for(
        &self,
        package: &PkgName
    ) -> Option<&zoi_core::pin::PinnedPackage> {
        if package.is_root() || package.is_virtual() {
            return None;
        }
        self.locks.iter().find(|lock| lock.is_for(&package.name))
    }

    /// The keys of the installed packages (read once).
    fn installed(&self) -> &FxHashSet<String> {
        self.installed.get_or_init(installed_keys)
    }

    /// The keys of the packages a condition sees as present: the installed
    /// ones, the requested ones, and what earlier solves picked.
    fn present(&self) -> FxHashSet<String> {
        let mut present = self.installed().clone();
        for name in self.root_deps.keys() {
            present.extend(name.presence_keys());
        }
        present.extend(self.extra_present.iter().cloned());
        present
    }

    /// Evaluates the condition of an `if`/`unless` dependency, and records
    /// it so a later solve can tell whether it changed.
    fn holds(&self, condition: &DepExpr) -> bool {
        let result = condition_holds(condition, &self.present());
        self.conditions
            .borrow_mut()
            .push((condition.clone(), result));
        result
    }

    /// The solver package an `or` dependency of `package` stands for. Its
    /// key is the expression, with the declaring recipe when a term is a
    /// relative path (which resolves against it).
    fn virtual_name(expr: &DepExpr, package: &PkgName) -> PkgName {
        let text = expr.to_string();
        let relative = expr
            .terms()
            .iter()
            .any(|t| t.contains("./") || t.contains("../"));
        let key = match (&package.explicit_source, relative) {
            (Some(parent), true) => format!("{text} [{parent}]"),
            _ => text
        };
        PkgName {
            name: ANY_OF.to_string(),
            sub_package: Some(key),
            repo: String::new(),
            registry: String::new(),
            explicit_source: None
        }
    }

    /// The Zoi source a dependency string names, with a relative path made
    /// absolute against `package`'s recipe; `None` for another manager's
    /// package.
    ///
    /// # Errors
    ///
    /// Returns an error if the string cannot be parsed or a relative path
    /// cannot be resolved.
    fn zoi_source(
        dep_str: &str,
        package: &PkgName
    ) -> Result<Option<String>, ZoiSolverError> {
        let dep_req =
            zoi_deps::parse_dependency_string(dep_str).map_err(|e| {
                ZoiSolverError::Dependency(format!(
                    "parse fail for '{dep_str}': {e}"
                ))
            })?;
        if dep_req.manager != "zoi" {
            return Ok(None);
        }
        let mut dep_source = dep_req.package.to_string();
        if let Some(version) = &dep_req.version_str {
            dep_source.push('@');
            dep_source.push_str(version);
        }
        normalize_local_dependency(
            &dep_source,
            package.explicit_source.as_deref()
        )
        .map(Some)
        .map_err(|error| {
            ZoiSolverError::Dependency(format!(
                "normalize local dependency fail for '{}': {}",
                dep_req.package, error
            ))
        })
    }

    /// What the dependency expression `expr` of `package` asks of the
    /// solver: each Zoi term becomes a requirement, another manager's term
    /// an external dependency, an `or` a choice between its alternatives
    /// (see [`PkgName::is_virtual`]), and an `if`/`unless` the branch its
    /// condition selects.
    ///
    /// # Errors
    ///
    /// Returns an error if a term cannot be parsed or resolved.
    pub fn lower(
        &self,
        expr: &DepExpr,
        package: &PkgName
    ) -> Result<Lowered, ZoiSolverError> {
        let mut lowered = Lowered::default();
        match expr {
            DepExpr::Term(term) => match Self::zoi_source(term, package)? {
                Some(source) => {
                    let (name, range) =
                        self.dependency_target(&source, package)?;
                    lowered.deps.insert(name, range);
                }
                None => lowered.external.push(term.clone())
            },
            DepExpr::And(items) | DepExpr::With(items) => {
                for item in items {
                    lowered.merge(self.lower(item, package)?);
                }
            }
            DepExpr::Or(items) => {
                let name = Self::virtual_name(expr, package);
                if !self.virtuals.borrow().contains_key(&name) {
                    let alternatives = self.quietly(|| {
                        items
                            .iter()
                            .map(|item| self.lower(item, package).ok())
                            .collect::<Vec<_>>()
                    });
                    self.virtuals
                        .borrow_mut()
                        .insert(name.clone(), alternatives);
                }
                lowered.deps.insert(name, Ranges::full());
            }
            DepExpr::If {
                then,
                condition,
                otherwise
            } => {
                if self.holds(condition) {
                    lowered = self.lower(then, package)?;
                } else if let Some(otherwise) = otherwise {
                    lowered = self.lower(otherwise, package)?;
                }
            }
            DepExpr::Unless {
                then,
                condition,
                otherwise
            } => {
                if !self.holds(condition) {
                    lowered = self.lower(then, package)?;
                } else if let Some(otherwise) = otherwise {
                    lowered = self.lower(otherwise, package)?;
                }
            }
        }
        Ok(lowered)
    }

    /// Whether the solver could pick a version of `name` in `range` (for a
    /// virtual package, whether any alternative resolved).
    fn available(&self, name: &PkgName, range: &Ranges<SemVersion>) -> bool {
        self.get_versions(name)
            .is_ok_and(|versions| versions.iter().any(|v| range.contains(v)))
    }

    /// The sub-packages whose dependencies in `runtime` a request for
    /// `package` stands for: its own, or the default ones of a split package
    /// requested whole. `None` alone when there are none.
    fn requested_subs(
        &self,
        runtime: &types::DependencyGroup,
        package: &PkgName,
        version: &str
    ) -> Vec<Option<String>> {
        match (&package.sub_package, runtime) {
            (Some(sub), _) => vec![Some(sub.clone())],
            (None, types::DependencyGroup::Complex(group))
                if group
                    .sub_packages
                    .as_ref()
                    .is_some_and(|m| !m.is_empty()) =>
            {
                self.default_subs(package, version)
                    .into_iter()
                    .map(Some)
                    .collect()
            }
            _ => vec![None]
        }
    }

    /// The recommended dependencies of `package` (its sub-packages', for a
    /// split package requested whole, as for [`Self::resolve_for_package`]).
    fn recommends_for(
        &self,
        deps: &types::Dependencies,
        package: &PkgName,
        version: &str
    ) -> Vec<String> {
        let Some(runtime) = &deps.runtime else {
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        for sub in self.requested_subs(runtime, package, version) {
            for dep in runtime.resolve_recommends(sub.as_deref()) {
                if !out.contains(&dep) {
                    out.push(dep);
                }
            }
        }
        out
    }

    /// Adds `package`'s recommended dependencies `recommends` to `deps` as
    /// weak edges: those already required, left out earlier, or that
    /// cannot be resolved or have no version available are skipped, and
    /// another manager's packages are never recommended.
    fn add_recommends(
        &self,
        recommends: &[String],
        package: &PkgName,
        deps: &mut FxHashMap<PkgName, Ranges<SemVersion>>
    ) {
        let declined = self.declined(package);
        for entry in recommends {
            if declined.iter().any(|known| is_same_entry(known, entry)) {
                continue;
            }
            let lowered = self.quietly(|| {
                entry_expr(entry).and_then(|expr| self.lower(&expr, package))
            });
            let Ok(lowered) = lowered else {
                continue;
            };
            for (name, range) in lowered.deps {
                let edge = (package.clone(), name.clone());
                if deps.contains_key(&name)
                    || self.dropped_weak.contains(&edge)
                    || !self.quietly(|| self.available(&name, &range))
                {
                    continue;
                }
                self.weak_edges.borrow_mut().insert(edge);
                deps.insert(name, range);
            }
        }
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
            self.option_groups
                .borrow_mut()
                .insert(key.clone(), (group.all, group.depends.clone()));
            if let Some(picked) = self.option_choices.borrow().get(&key) {
                chosen.extend(picked.iter().cloned());
                continue;
            }
            let named: Vec<String> = group
                .depends
                .iter()
                .filter(|dep| {
                    self.options.choose.iter().any(|c| choice_names(c, dep))
                })
                .cloned()
                .collect();
            if !named.is_empty() {
                let picked = if group.all {
                    named
                } else {
                    named.into_iter().take(1).collect()
                };
                chosen.extend(picked.iter().cloned());
                self.option_choices.borrow_mut().insert(key, picked);
                continue;
            }
            // The installed build's choice, if the new one still has it.
            let kept: Vec<String> = self
                .kept_choices(package)
                .into_iter()
                .flat_map(|kept| &kept.options)
                .filter_map(|old| {
                    group.depends.iter().find(|dep| is_same_entry(old, dep))
                })
                .cloned()
                .collect();
            let picked = if kept.is_empty() {
                self.ask_option_group(package, group)?
            } else {
                kept
            };
            chosen.extend(picked.iter().cloned());
            self.option_choices.borrow_mut().insert(key, picked);
        }
        Ok(())
    }

    /// What was chosen for `package` when its installed build was, if it is
    /// installed and there was something to choose.
    fn kept_choices(&self, package: &PkgName) -> Option<&KeptChoices> {
        self.kept_choices
            .get_or_init(|| kept_choices(self.scope))
            .iter()
            .find(|kept| package.is_build(&kept.package))
    }

    /// The recommendations of `package` that whoever installed it does not
    /// want: its next build does not bring them back.
    fn declined(&self, package: &PkgName) -> &[String] {
        self.declined
            .get_or_init(|| {
                declined_recommendations(self.scope, self.installed())
            })
            .iter()
            .find(|declined| package.is_build(&declined.package))
            .map_or(&[], |declined| &declined.entries)
    }

    /// Whether the dependency `entry` of `package` can be resolved.
    fn can_have(&self, entry: &str, package: &PkgName) -> bool {
        self.quietly(|| {
            entry_expr(entry)
                .and_then(|expr| self.lower(&expr, package))
                .is_ok_and(|lowered| {
                    lowered
                        .deps
                        .iter()
                        .all(|(name, range)| self.available(name, range))
                })
        })
    }

    /// Adds the optional dependencies of `deps` that `--with` names to
    /// `optionals`, and those the installed build of `package` has.
    fn add_wanted_optionals(
        &self,
        deps: &types::Dependencies,
        package: &PkgName,
        version: &str,
        optionals: &mut Vec<String>
    ) {
        let kept = self
            .kept_choices(package)
            .map(|kept| kept.optionals.as_slice())
            .unwrap_or_default();
        if self.options.with.is_empty() && kept.is_empty() {
            return;
        }
        let subs = match &package.sub_package {
            Some(sub) => vec![sub.clone()],
            None => self.default_subs(package, version)
        };
        for extra in offers(deps, &subs, &[], &[]).1 {
            let is_wanted = self
                .options
                .with
                .iter()
                .any(|wanted| choice_names(wanted, &extra.entry));
            // One that is gone from the registry does not stop an update.
            let is_kept = || {
                kept.iter().any(|entry| is_same_entry(entry, &extra.entry))
                    && self.can_have(&extra.entry, package)
            };
            if !optionals.contains(&extra.entry) && (is_wanted || is_kept()) {
                optionals.push(extra.entry);
            }
        }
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
        if self.options.presume {
            return Ok(if group.all {
                Vec::new()
            } else {
                group.depends.first().cloned().into_iter().collect()
            });
        }
        let can_ask = !self.yes && std::io::stdin().is_terminal();
        if !can_ask {
            if group.all {
                return Ok(Vec::new());
            }
            return Err(ZoiSolverError::Dependency(format!(
                "'{}' needs a choice in its options group '{}' ({}): one of \
                 {}. {} Name the choice in the project's packages({{ options \
                 = {{ ... }} }}) or with --choose, or install interactively.",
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
        let asked = dep_source.to_string();
        let mut dep_source = asked.clone();
        let mut req = match resolve::parse_source_string(&dep_source) {
            Ok(r) => r,
            Err(e) => {
                self.warn(&format!(
                    "Dependency parse failed for '{dep_source}': {e}"
                ));
                return Err(ZoiSolverError::Dependency(format!(
                    "parse source fail for '{dep_source}': {e}"
                )));
            }
        };

        let resolved_dep = match resolve::resolve_source_for(
            &dep_source,
            resolve::Asked {
                dependency: true,
                with: &self.in_transaction
            },
            self.scope,
            false,
            self.yes
        ) {
            Ok(r) => r,
            Err(e) => {
                self.warn(&format!(
                    "Dependency resolution failed for '{dep_source}': {e}"
                ));
                return Err(ZoiSolverError::unresolved(
                    &e,
                    format!("resolve fail for '{dep_source}': {e}")
                ));
            }
        };
        // A dependency on a moved package's old ID is one on its new ID, so
        // both are the same package to the solver.
        if let Some(moved) = resolved_dep.moved_source(&req) {
            req = resolve::parse_source_string(&moved).map_err(|e| {
                ZoiSolverError::Dependency(format!(
                    "parse source fail for '{moved}': {e}"
                ))
            })?;
            dep_source = moved;
        }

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
                Ok(Some(v)) => {
                    let epoch =
                        parse_recipe_cached(&resolved_dep.path, self.scope)
                            .map_or(0, |pkg| pkg.epoch);
                    requirement_range_for(&v, epoch).map_err(|e| {
                        ZoiSolverError::Version(format!(
                            "dependency '{dep_source}' of {package}: {e}"
                        ))
                    })?
                }
                Ok(None) => Ranges::full(),
                Err(e) => {
                    self.warn(&format!(
                        "Version resolution failed for '{dep_source}': {e}"
                    ));
                    return Err(ZoiSolverError::unresolved(
                        &e,
                        format!("version resolve fail for '{dep_source}': {e}")
                    ));
                }
            }
        } else {
            Ranges::full()
        };

        if let Some(choice) = resolved_dep.choice {
            self.provider_choices
                .borrow_mut()
                .insert(asked.clone(), (dep_name.clone(), choice));
        }
        self.dependency_targets
            .borrow_mut()
            .insert(asked, (dep_name.clone(), range.clone()));
        Ok((dep_name, range))
    }

    /// The sources that ask for a version, worked out once: there can be as
    /// many sources as packages installed.
    fn versioned_sources(&self) -> &[String] {
        self.versioned_sources.get_or_init(|| {
            self.initial_sources
                .iter()
                .filter(|source| {
                    resolve::parse_source_string(source).is_ok_and(|req| {
                        req.version_spec.is_some_and(|spec| {
                            SemVersion::parse(&spec).is_ok()
                        })
                    })
                })
                .cloned()
                .collect()
        })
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
    ) -> Result<Rc<[SemVersion]>, ZoiSolverError> {
        if package.is_virtual() {
            // Alternative `i` (from 1) is version `i`; those that could not
            // be resolved are left out.
            return Ok(self
                .virtuals
                .borrow()
                .get(package)
                .map(|alternatives| {
                    alternatives
                        .iter()
                        .enumerate()
                        .filter(|(_, alt)| alt.is_some())
                        .map(|(i, _)| SemVersion::new(0, &(i + 1).to_string()))
                        .collect()
                })
                .unwrap_or_default());
        }
        if let Some(hit) = self.versions.borrow().get(package) {
            return Ok(Rc::clone(hit));
        }
        let versions: Rc<[SemVersion]> = self.list_versions(package)?.into();
        self.versions
            .borrow_mut()
            .insert(package.clone(), Rc::clone(&versions));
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
        // The package's epoch, for requirements that name one: the versions
        // are listed without it, as they are looked up.
        let mut epoch = 0;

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

        for source in self.versioned_sources() {
            if self.source_matches_package(package, source)
                // Without the epoch and revision of a pinned build
                // (`1.0.0-2`), as the request's own range has it.
                && let Ok(Some(version)) =
                    resolve::resolve_requested_version_spec(
                        source, self.scope, true, true
                    )
                && let Ok(v) = SemVersion::parse(&version)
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
            epoch = pkg.epoch;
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

        if let Some(version_spec) = self.project_constraint(package) {
            let range =
                requirement_range_for(version_spec, epoch).map_err(|e| {
                    ZoiSolverError::Version(format!(
                        "zoi.lua constraint for {}/{}: {e}",
                        package.repo, package.name
                    ))
                })?;
            all_versions.retain(|v| range.contains(v));
        }

        if let Some(lock) = self.lock_for(package) {
            // The version a `Keep` lock holds stays available even when the
            // registry has moved on: it is the one installed.
            if lock.kind == zoi_core::pin::LockKind::Keep
                && package.explicit_source.is_none()
                && let Ok(kept) = SemVersion::parse(
                    zoi_core::version::split_revision(&lock.version).0
                )
                && !all_versions.contains(&kept)
            {
                all_versions.push(kept);
                all_versions.sort();
            }
            let before = all_versions.len();
            all_versions.retain(|v| {
                lock.allows(&v.to_string(), |version, req| {
                    build_in_range(version, epoch, Some(req))
                })
            });
            if all_versions.len() != before {
                self.lock_hits
                    .borrow_mut()
                    .insert(package.clone(), lock.clone());
            }
        }

        Ok(all_versions)
    }

    /// The alternative of the `or` dependency `package` that version
    /// `version` stands for.
    #[must_use]
    pub fn alternative(
        &self,
        package: &PkgName,
        version: &SemVersion
    ) -> Option<Lowered> {
        let index = version.version.parse::<usize>().ok()?.checked_sub(1)?;
        self.virtuals
            .borrow()
            .get(package)?
            .get(index)
            .cloned()
            .flatten()
    }

    /// Whether `is_there` holds for every package alternative `alt` needs (and
    /// it needs one).
    fn needs_only(alt: &Lowered, is_there: impl Fn(&PkgName) -> bool) -> bool {
        let mut real = alt.deps.keys().filter(|n| !n.is_virtual()).peekable();
        real.peek().is_some() && real.all(is_there)
    }

    /// Which of the alternatives `allowed` of the choice `package` is best:
    /// one that is installed, then one that is being installed anyway, else
    /// the first as written.
    fn best_alternative(
        &self,
        package: &PkgName,
        allowed: &[&SemVersion]
    ) -> Option<SemVersion> {
        let first_with = |is_there: &dyn Fn(&PkgName) -> bool| {
            allowed.iter().find(|version| {
                self.alternative(package, version)
                    .is_some_and(|alt| Self::needs_only(&alt, is_there))
            })
        };
        let is_installed = |name: &PkgName| {
            name.presence_keys()
                .first()
                .is_some_and(|key| self.installed().contains(key))
        };
        let decided = self.decided.borrow();
        first_with(&is_installed)
            .or_else(|| first_with(&|name| decided.contains(name)))
            .or_else(|| allowed.first())
            .map(|version| (*version).clone())
    }
}

impl ZoiDependencyProvider {
    /// What the archive of `package` at `version` was detected to provide
    /// and need (see [`zoi_core::autodeps`]), from its registry's index.
    /// `None` for packages from a recipe file or URL, and for archives
    /// built without detection.
    #[must_use]
    pub fn detected_deps_for(
        &self,
        package: &PkgName,
        version: &str
    ) -> Option<zoi_core::autodeps::DetectedDeps> {
        if package.is_root()
            || package.is_virtual()
            || package.explicit_source.is_some()
        {
            return None;
        }
        db::get_detected_deps(
            &package.registry,
            &package.repo,
            &package.name,
            package.sub_package.as_deref(),
            Some(version)
        )
        .ok()
        .flatten()
    }

    /// The capability a dependency of `parent` on `dependency` was added
    /// for, when it was added for a detected requirement rather than
    /// declared.
    #[must_use]
    pub fn auto_capability(
        &self,
        parent: &PkgName,
        dependency: &PkgName
    ) -> Option<String> {
        self.auto_edges
            .borrow()
            .get(&(parent.clone(), dependency.clone()))
            .cloned()
    }

    /// The packages of the synced registries (handle, row) that provide
    /// `capability` (looked up once per solve).
    fn providers_of(
        &self,
        capability: &str
    ) -> Vec<(String, db::CapabilityProvider)> {
        if let Some(hit) = self.capability_providers.borrow().get(capability) {
            return hit.clone();
        }
        let mut found = Vec::new();
        for handle in self.handles() {
            let rows = if let Some(file) = capability.strip_prefix(LIBRARY_FILE)
            {
                db::find_library_file_providers(handle, file)
            } else if let Some(name) = capability.strip_prefix(PKGCONFIG_FILE) {
                db::find_pkgconfig_file_providers(handle, name)
            } else if let Some(name) = capability.strip_prefix(LIBRARY_NAME) {
                db::find_declared_library_providers(handle, name)
            } else {
                db::find_capability_providers(handle, capability)
            };
            if let Ok(rows) = rows {
                found.extend(rows.into_iter().map(|row| (handle.clone(), row)));
            }
        }
        self.capability_providers
            .borrow_mut()
            .insert(capability.to_string(), found.clone());
        found
    }

    /// The packages that meet `req`: they provide its key and every
    /// symbol version it needs, in a version its constraints allow. A
    /// package's row without a sub-package is left out when a sub-package
    /// row of it qualifies too (it installs that sub-package).
    fn requirement_providers(
        &self,
        req: &zoi_core::autodeps::Requirement
    ) -> Vec<(String, db::CapabilityProvider)> {
        let identity = |(handle, row): &(String, db::CapabilityProvider)| {
            (
                handle.clone(),
                row.repo.clone(),
                row.name.clone(),
                row.sub_package.clone()
            )
        };
        let mut providers: Vec<(String, db::CapabilityProvider)> = self
            .providers_of(&req.key)
            .into_iter()
            .filter(|(_, row)| {
                req.version_satisfied(row.capability_version.as_deref())
            })
            .collect();
        // Packages built before builds recorded what they provide are found
        // by the library file they ship; their symbol versions are unknown.
        let mut by_file = false;
        if providers.is_empty() {
            if let Some(name) =
                req.key.strip_prefix(zoi_core::autodeps::SO_PREFIX)
            {
                providers = self.providers_of(&format!("{LIBRARY_FILE}{name}"));
                by_file = true;
            } else if let Some(name) =
                req.key.strip_prefix(zoi_core::autodeps::PKGCONFIG_PREFIX)
                && req.constraints.is_empty()
            {
                providers =
                    self.providers_of(&format!("{PKGCONFIG_FILE}{name}"));
                by_file = true;
            }
            // One that did record what it provides does not provide this as
            // far as it knows, so it is not pulled in for it (see
            // `unrecorded_provider`).
            providers.retain(|(_, row)| !row.recorded);
        }
        let unknown = std::collections::BTreeSet::new();
        let versions = if by_file {
            &unknown
        } else {
            &req.symbol_versions
        };
        for version in versions {
            let with: FxHashSet<_> = self
                .providers_of(&format!("{}({version})", req.key))
                .iter()
                .map(identity)
                .collect();
            providers.retain(|p| with.contains(&identity(p)));
        }
        let with_sub: FxHashSet<(String, String, String)> = providers
            .iter()
            .filter(|(_, row)| row.sub_package.is_some())
            .map(|(handle, row)| {
                (handle.clone(), row.repo.clone(), row.name.clone())
            })
            .collect();
        providers.retain(|(handle, row)| {
            row.sub_package.is_some()
                || !with_sub.contains(&(
                    handle.clone(),
                    row.repo.clone(),
                    row.name.clone()
                ))
        });
        providers
    }

    /// Whether the host (a system other than `ZoiOS`, outside a sysroot)
    /// meets `req` itself: it has the library, defining every symbol
    /// version needed, or the pkg-config file.
    pub(crate) fn host_meets(req: &zoi_core::autodeps::Requirement) -> bool {
        if zoi_core::utils::is_zoios()
            || zoi_core::sysroot::get_sysroot().is_some()
        {
            return false;
        }
        let Some(cap) = zoi_core::autodeps::Capability::parse(&req.key) else {
            return false;
        };
        match cap.kind {
            zoi_core::autodeps::Kind::So => {
                crate::compat::host_has_library(&cap.name)
                    && (req.symbol_versions.is_empty()
                        || crate::compat::missing_library_versions(
                            &std::collections::BTreeMap::from([(
                                cap.name.clone(),
                                req.symbol_versions
                                    .iter()
                                    .cloned()
                                    .collect::<std::collections::BTreeSet<_>>()
                            )]),
                            &[]
                        )
                        .is_empty())
            }
            zoi_core::autodeps::Kind::PkgConfig => {
                crate::compat::host_has_pkgconfig(&cap.name)
            }
        }
    }

    /// The packages the runtime dependencies `deps` of `package` name,
    /// required or not (`optional`, `options`, `recommends`), with those of
    /// the sub-packages of its own that it requires.
    fn declared_packages(
        &self,
        deps: &types::Dependencies,
        package: &PkgName,
        version: &str
    ) -> Vec<resolve::PackageRequest> {
        let Some(runtime) = &deps.runtime else {
            return Vec::new();
        };
        let requests = |entries: &[String]| -> Vec<resolve::PackageRequest> {
            entries
                .iter()
                .flat_map(|entry| zoi_deps::dependency_terms(entry))
                .filter_map(|term| {
                    let dep = zoi_deps::parse_dependency_string(&term).ok()?;
                    (dep.manager == "zoi")
                        .then(|| resolve::parse_source_string(dep.package).ok())
                        .flatten()
                })
                .collect()
        };
        let mut subs: Vec<String> = self
            .requested_subs(runtime, package, version)
            .into_iter()
            .flatten()
            .collect();
        let mut groups = vec![runtime];
        let mut out = Vec::new();
        let mut next = 0;
        while let Some(group) = groups.pop() {
            let required = requests(group.required());
            for request in &required {
                if package.is_named_by(request)
                    && let Some(sub) = &request.sub_package
                    && !subs.contains(sub)
                {
                    subs.push(sub.clone());
                }
            }
            out.extend(required);
            out.extend(requests(group.optional()));
            out.extend(requests(group.recommends()));
            for options in group.options() {
                out.extend(requests(&options.depends));
            }
            if let types::DependencyGroup::Complex(all) = runtime
                && let Some(groups_of_subs) = &all.sub_packages
            {
                groups.extend(
                    subs.iter()
                        .skip(next)
                        .filter_map(|sub| groups_of_subs.get(sub))
                );
            }
            next = subs.len();
        }
        out
    }

    /// Who has what `package` needs for `req`, which no package records as
    /// provided: its archive may have been built before builds recorded it,
    /// or the library be one they do not record. Found by the `provides` of
    /// the recipes and by the file lists, when they are loaded. Nothing is
    /// installed because of it: `declared`, the package's declared
    /// dependencies, say whether that package is needed or optional.
    fn unrecorded_provider(
        &self,
        package: &PkgName,
        version: &str,
        declared: Option<&types::Dependencies>,
        req: &zoi_core::autodeps::Requirement
    ) -> Unrecorded {
        let mut found = Vec::new();
        if let Some(name) = req.key.strip_prefix(zoi_core::autodeps::SO_PREFIX)
        {
            found = self.providers_of(&format!("{LIBRARY_NAME}{name}"));
            found.extend(self.providers_of(&format!("{LIBRARY_FILE}{name}")));
        } else if let Some(name) =
            req.key.strip_prefix(zoi_core::autodeps::PKGCONFIG_PREFIX)
        {
            found = self.providers_of(&format!("{PKGCONFIG_FILE}{name}"));
        }
        if found.is_empty() {
            return Unrecorded::Unknown;
        }
        let declared = declared.map_or_else(Vec::new, |deps| {
            self.declared_packages(deps, package, version)
        });
        if found.iter().any(|(handle, row)| {
            let name = provider_name(handle, row);
            name == *package
                || declared.iter().any(|dep| name.is_part_named_by(dep))
        }) {
            return Unrecorded::Declared;
        }
        found
            .iter()
            .filter(|(_, row)| row.public)
            .min_by_key(|(handle, row)| self.provider_place(handle, row))
            .map_or(Unrecorded::Unknown, |(_, row)| {
                let sub = row
                    .sub_package
                    .as_ref()
                    .filter(|sub| *sub != "main")
                    .map_or_else(String::new, |sub| format!(":{sub}"));
                Unrecorded::Undeclared(format!(
                    "@{}/{}{sub}",
                    row.repo, row.name
                ))
            })
    }

    /// Warns, once per package and requirement, that no package records that
    /// it provides `req`, which `package` (its files `by`) needs: `has_it`
    /// is the one that has it all the same, if one is known.
    fn warn_unknown_provider(
        &self,
        package: &PkgName,
        req: &zoi_core::autodeps::Requirement,
        by: &[&str],
        has_it: Option<&str>
    ) {
        let key = format!("{package} {}", req.key);
        if !self.warned_requirements.borrow_mut().insert(key)
            || (self.silent && !self.notes_unknown)
            || self.quiet_depth.get() > 0
        {
            return;
        }
        let who = match by.first() {
            Some(file) => format!("{package} ({file})"),
            None => package.to_string()
        };
        let what = req.describe();
        let message = match has_it {
            Some(provider) => format!(
                "{who} needs {what}; {provider} has it, but the recipe of {} \
                 does not declare it",
                package.name
            ),
            None => format!(
                "{who} needs {what}, which no known package provides; \
                 continuing because its declared dependencies are used"
            )
        };
        self.unknown_provider_warnings
            .borrow_mut()
            .push((package.clone(), message));
    }

    /// The warnings about requirements no known package provides, each
    /// with the package that has them, taken out to be printed once the
    /// resolution knows which packages are installed.
    pub fn take_unknown_provider_warnings(&self) -> Vec<(PkgName, String)> {
        std::mem::take(&mut *self.unknown_provider_warnings.borrow_mut())
    }

    /// Whether the installed packages provide every capability `req`
    /// needs.
    fn installed_meet(&self, req: &zoi_core::autodeps::Requirement) -> bool {
        let caps = self
            .installed_capabilities
            .get_or_init(installed_capabilities);
        req.capabilities().iter().all(|cap| caps.contains(cap))
    }

    /// Where the package `row` of the registry `handle` stands among those
    /// that provide a requirement, the lowest first: one of this
    /// transaction (the very sub-package, then another one of the package),
    /// then the order of the registries, of the registry's repositories, and
    /// the name (as for a virtual name, see [`resolve::Asked`]; installed
    /// ones are preferred before this). Of a package's sub-packages, `main`
    /// comes first.
    fn provider_place(
        &self,
        handle: &str,
        row: &db::CapabilityProvider
    ) -> (u8, usize, usize, String, String, bool, Option<String>) {
        let name = provider_name(handle, row);
        let repos = self.repo_order(handle);
        let transaction = || self.in_transaction.iter();
        let in_transaction = if transaction().any(|k| name.is_part_named_by(k))
        {
            0
        } else if transaction().any(|k| name.is_named_by(k)) {
            1
        } else {
            2
        };
        (
            in_transaction,
            self.handles()
                .iter()
                .position(|h| h == handle)
                .unwrap_or(usize::MAX),
            resolve::repo_place(&repos, &row.repo),
            row.name.to_lowercase(),
            row.repo.to_lowercase(),
            row.sub_package.as_deref().is_some_and(|sub| sub != "main"),
            row.sub_package.clone()
        )
    }

    /// The solver package for the choice between `alternatives`, which all
    /// provide `key` for `package` at `version`.
    ///
    /// Packages with the same alternatives share one, so that they get the
    /// same provider. The alternatives can differ, as one package needs a
    /// newer symbol version than another; such a package gets a choice of
    /// its own, since the version of a choice is a place in its list.
    fn providers_choice(
        &self,
        key: &str,
        package: &PkgName,
        version: &str,
        alternatives: Vec<Option<Lowered>>
    ) -> PkgName {
        let choice = |label: String| PkgName {
            name: ANY_OF.to_string(),
            sub_package: Some(label),
            repo: String::new(),
            registry: String::new(),
            explicit_source: None
        };
        let mut virtuals = self.virtuals.borrow_mut();
        let mut name = choice(format!("{key} providers"));
        if virtuals
            .get(&name)
            .is_some_and(|known| *known != alternatives)
        {
            name = choice(format!("{key} providers for {package} {version}"));
        }
        virtuals.insert(name.clone(), alternatives);
        name
    }

    /// Adds to `deps` a dependency for each requirement `package`'s archive
    /// was detected to have (see [`zoi_core::autodeps`]), on a package that
    /// provides it. On a system other than `ZoiOS`, what the host's own
    /// libraries meet needs nothing. Among several providers, one from the
    /// same package (another sub-package of its build) is taken, else an
    /// installed one, else the first by [`Self::provider_place`] that fits.
    /// `declared` are the package's declared dependencies.
    ///
    /// # Errors
    ///
    /// Returns an error naming the library and the files that need it when
    /// nothing provides a requirement.
    fn add_detected_requirements(
        &self,
        package: &PkgName,
        version: &str,
        declared: Option<&types::Dependencies>,
        deps: &mut FxHashMap<PkgName, Ranges<SemVersion>>
    ) -> Result<(), ZoiSolverError> {
        let Some(detected) = self.detected_deps_for(package, version) else {
            return Ok(());
        };
        for req in detected.requirements() {
            if Self::host_meets(&req) {
                continue;
            }
            let providers = self.requirement_providers(&req);
            let is_self = |(handle, row): &(String, db::CapabilityProvider)| {
                handle == &package.registry
                    && row.repo == package.repo
                    && row.name == package.name
                    && (row.sub_package == package.sub_package
                        || row.sub_package.is_none())
            };
            if providers.iter().any(is_self) {
                continue;
            }
            let same_package: Vec<&(String, db::CapabilityProvider)> =
                providers
                    .iter()
                    .filter(|(handle, row)| {
                        handle == &package.registry
                            && row.repo == package.repo
                            && row.name == package.name
                    })
                    .collect();
            let installed: Vec<&(String, db::CapabilityProvider)> = providers
                .iter()
                .filter(|(_, row)| {
                    let name = row.name.to_ascii_lowercase();
                    let key = match &row.sub_package {
                        Some(sub) => {
                            format!("{name}:{}", sub.to_ascii_lowercase())
                        }
                        None => name
                    };
                    self.installed().contains(&key)
                })
                .collect();
            let mut chosen: Vec<&(String, db::CapabilityProvider)> =
                if !same_package.is_empty() {
                    same_package
                } else if !installed.is_empty() {
                    installed
                } else {
                    providers.iter().collect()
                };
            if chosen.is_empty() {
                if self.installed_meet(&req) {
                    continue;
                }
                let by: Vec<&str> = req
                    .needed_by
                    .iter()
                    .map(|p| display_needed_by(p))
                    .collect();
                // No package records the capability at all: its provider
                // may not have been rebuilt to record it yet. Unless strict,
                // the package installs with its declared dependencies. A
                // known provider lacking a needed symbol version or version
                // is a real incompatibility, always an error.
                let mut has_it = None;
                if self.providers_of(&req.key).is_empty() {
                    match self
                        .unrecorded_provider(package, version, declared, &req)
                    {
                        Unrecorded::Declared => continue,
                        Unrecorded::Undeclared(name) => has_it = Some(name),
                        Unrecorded::Unknown => {}
                    }
                    if !self.strict_auto_deps {
                        self.warn_unknown_provider(
                            package,
                            &req,
                            &by,
                            has_it.as_deref()
                        );
                        continue;
                    }
                }
                let needed = if req.symbol_versions.is_empty() {
                    req.describe()
                } else {
                    format!(
                        "{} with symbol version{} {}",
                        req.describe(),
                        if req.symbol_versions.len() == 1 {
                            ""
                        } else {
                            "s"
                        },
                        req.symbol_versions
                            .iter()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let files = if by.is_empty() {
                    String::new()
                } else {
                    format!(" (for {})", by.join(", "))
                };
                if let Some(provider) = has_it {
                    return Err(ZoiSolverError::Dependency(format!(
                        "{package} needs {needed}{files}; {provider} has it, \
                         but the recipe of {} does not declare it",
                        package.name
                    )));
                }
                return Err(ZoiSolverError::Dependency(format!(
                    "{package} needs {needed}{files}, but no package in the \
                     synced registries provides it{}",
                    if zoi_core::utils::is_zoios() {
                        ""
                    } else {
                        " and this system does not have it"
                    }
                )));
            }
            // The solver tries them in this order.
            chosen.sort_by_cached_key(|(handle, row)| {
                self.provider_place(handle, row)
            });
            let mut alternatives: Vec<(PkgName, Ranges<SemVersion>)> =
                Vec::new();
            for (handle, row) in chosen {
                let source = match &row.sub_package {
                    Some(sub) => {
                        format!("#{handle}@{}/{}:{sub}", row.repo, row.name)
                    }
                    None => format!("#{handle}@{}/{}", row.repo, row.name)
                };
                if let Ok(target) =
                    self.quietly(|| self.dependency_target(&source, package))
                {
                    alternatives.push(target);
                }
            }
            let (name, range) = if alternatives.len() <= 1 {
                alternatives.pop().ok_or_else(|| {
                    ZoiSolverError::Dependency(format!(
                        "{package} needs {}, but the packages providing it \
                         cannot be resolved",
                        req.describe()
                    ))
                })?
            } else {
                let lowered: Vec<Option<Lowered>> = alternatives
                    .into_iter()
                    .map(|(dep, range)| {
                        let mut alt = Lowered::default();
                        alt.deps.insert(dep, range);
                        Some(alt)
                    })
                    .collect();
                (
                    self.providers_choice(&req.key, package, version, lowered),
                    Ranges::full()
                )
            };
            if name == *package || deps.contains_key(&name) {
                continue;
            }
            self.auto_edges
                .borrow_mut()
                .insert((package.clone(), name.clone()), req.key.clone());
            deps.insert(name, range);
        }
        Ok(())
    }
}

impl ZoiDependencyProvider {
    /// What `package` needs at `version`, for the solver.
    ///
    /// # Errors
    ///
    /// Returns an error if a dependency cannot be read or resolved, or an
    /// `options` group needs a choice that cannot be asked for.
    pub fn dependencies_of(
        &self,
        package: &PkgName,
        version: &SemVersion
    ) -> Result<Dependencies<PkgName, Ranges<SemVersion>, String>, ZoiSolverError>
    {
        if package.name == "$root" {
            return Ok(Dependencies::Available(
                pubgrub::DependencyConstraints::from_iter(
                    self.root_deps.clone()
                )
            ));
        }
        self.decided.borrow_mut().insert(package.clone());
        if package.is_virtual() {
            let deps = self
                .alternative(package, version)
                .map(|alt| alt.deps)
                .unwrap_or_default();
            return Ok(Dependencies::Available(
                pubgrub::DependencyConstraints::from_iter(deps)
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
        let mut recommends: Vec<String> = Vec::new();
        let mut declared: Option<types::Dependencies> = None;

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
            self.add_wanted_optionals(
                v1_deps,
                package,
                &version_str,
                &mut chosen_opts_opt
            );
            package_deps = Some(self.resolve_for_package(
                v1_deps,
                package,
                &version_str,
                &chosen_opts,
                &chosen_opts_opt
            ));
            if !self.options.no_recommends {
                recommends =
                    self.recommends_for(v1_deps, package, &version_str);
            }
            declared = Some(v1_deps.clone());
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
                        self.warn(&format!(
                            "Failed to resolve source for deps: {e}"
                        ));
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
                self.add_wanted_optionals(
                    &d,
                    package,
                    &version_str,
                    &mut chosen_opts_opt
                );
                package_deps = Some(self.resolve_for_package(
                    &d,
                    package,
                    &version_str,
                    &chosen_opts,
                    &chosen_opts_opt
                ));
                if !self.options.no_recommends {
                    recommends = self.recommends_for(&d, package, &version_str);
                }
                declared = Some(d);
            }
        }

        let mut deps: FxHashMap<PkgName, Ranges<SemVersion>> =
            FxHashMap::default();
        let mut all_req = Vec::new();

        if let Some(dependencies) = package_deps {
            // Runtime dependencies only. A package installed from its
            // archive never needs its build dependencies, and one built here
            // installs them itself before the build (`build_archive`). With
            // them in the graph, every install also resolved the whole build
            // closure, and failed on its cycles (gcc builds with gcc,
            // Python's build tools run on Python) as soon as build
            // dependencies were Zoi packages.
            // Boolean dependencies, lowered together after the plain ones
            // so a plain requirement on the same package keeps its range
            // (ranges from both intersect).
            let mut rich = Lowered::default();
            for dep_str in &dependencies.runtime {
                if zoi_deps::is_rich_dependency(dep_str) {
                    let expr = entry_expr(dep_str)?;
                    rich.merge(self.lower(&expr, package)?);
                    continue;
                }
                if let Some(dep_source) = Self::zoi_source(dep_str, package)? {
                    let (dep_name, range) =
                        self.dependency_target(&dep_source, package)?;
                    // The package can be listed twice, for example with
                    // `>=1` and with `<2`: both have to hold.
                    let range = match deps.get(&dep_name) {
                        Some(existing) => range.intersection(existing),
                        None => range
                    };
                    deps.insert(dep_name, range);
                }
            }
            for (name, range) in rich.deps {
                match deps.get_mut(&name) {
                    Some(existing) => *existing = existing.intersection(&range),
                    None => {
                        deps.insert(name, range);
                    }
                }
            }
            // Other managers' packages that boolean dependencies need.
            let rich_external = rich.external;
            all_req = dependencies
                .runtime
                .iter()
                .filter(|dep| !zoi_deps::is_rich_dependency(dep))
                .cloned()
                .collect();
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
            for dep in rich_external {
                if !all_req.contains(&dep) {
                    all_req.push(dep);
                }
            }
        }
        self.add_recommends(&recommends, package, &mut deps);
        self.add_detected_requirements(
            package,
            &version_str,
            declared.as_ref(),
            &mut deps
        )?;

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
}

impl DependencyProvider for ZoiDependencyProvider {
    type P = PkgName;
    type V = SemVersion;
    type VS = Ranges<SemVersion>;
    type M = String;
    /// Whether the package is pinned (an explicit source, or a single
    /// version allowed), then how often it took part in a conflict, then
    /// whether it is a package and not a choice between some; ties go to the
    /// package discovered first (`PubGrub` breaks them so).
    type Priority = (bool, u32, bool);
    type Err = ZoiSolverError;

    fn get_dependencies(
        &self,
        package: &Self::P,
        version: &Self::V
    ) -> Result<Dependencies<Self::P, Self::VS, Self::M>, Self::Err> {
        if !self.skip_unresolvable {
            return self.dependencies_of(package, version);
        }
        match self.quietly(|| self.dependencies_of(package, version)) {
            Err(
                ZoiSolverError::Dependency(reason)
                | ZoiSolverError::LookUp(reason)
            ) => Ok(Dependencies::Unavailable(reason)),
            result => result
        }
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
        if package.is_virtual() {
            let allowed: Vec<&SemVersion> = all_versions
                .iter()
                .filter(|v| versions.contains(v))
                .collect();
            return Ok(self.best_alternative(package, &allowed));
        }
        Ok(all_versions.iter().rfind(|v| versions.contains(v)).cloned())
    }

    fn should_cancel(&self) -> Result<(), Self::Err> {
        match self.deadline {
            Some(deadline) if std::time::Instant::now() > deadline => {
                Err(ZoiSolverError::Cancelled)
            }
            _ => Ok(())
        }
    }

    /// Decides pinned packages first (they leave no choice, and constrain
    /// the rest early), then the packages that conflicted most, as uv
    /// does: settling a contested package first saves backtracking. Choices
    /// between packages come last, when it is known what is installed anyway.
    fn prioritize(
        &self,
        package: &Self::P,
        range: &Self::VS,
        stats: &pubgrub::PackageResolutionStatistics
    ) -> Self::Priority {
        let pinned =
            package.explicit_source.is_some() || range.as_singleton().is_some();
        (pinned, stats.conflict_count(), !package.is_virtual())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_pkgs_v2_key;

    /// Every way to write a package in `zoi.lua` names the same one.
    #[test]
    fn project_package_keys_are_read_in_every_form() {
        let parsed = |key: &str| {
            let (repo, name) = parse_pkgs_v2_key(key);
            format!("{repo} {name}")
        };
        for key in [
            "@core/foo",
            "@core/foo:docs",
            "#zoidberg@core/foo",
            "@Core/Foo"
        ] {
            assert_eq!(parsed(key), "core foo", "{key}");
        }
        assert_eq!(parsed("foo"), " foo");
        assert_eq!(parsed("foo:docs"), " foo");
        assert_eq!(parsed("@core/perl/yaml-tiny"), "core/perl yaml-tiny");
    }
}
