//! The last published build of packages whose newest is not published yet.
//!
//! A recipe reaches the registry before the build of it does. Until that is
//! there, the registry's index also has the package's last published build
//! (see [`zoi_db::PublishedBuild`]). A resolution that would download
//! something that is not published is made again with the registries as if
//! such packages were still at that build ([`settle`]). Its result counts
//! only if all of it can be installed: every archive is there and every
//! library that is needed is known. Otherwise the newest builds stay, and
//! what reports that they are not published also says why the older ones do
//! not do.
//!
//! An exact version stays what it is, whether it was asked for or is locked,
//! and what is installed is never replaced by an older build.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use anyhow::{Result, anyhow, bail};
use colored::Colorize;
use rayon::prelude::*;
use zoi_core::types::{self, InstallReason};
use zoi_core::version::{FullVersion, display_version, is_newer};
use zoi_db::OlderPackage;
use zoi_resolver::{local, older, resolve};

use crate::resolver::{
    DependencyGraph, Inputs, InstallNode, Resolved, outdated_dependencies
};
use crate::util;

/// How often a resolution with older builds is made again without some of
/// them.
const MAX_ROUNDS: usize = 4;

/// What is installed again although it is installed already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reinstall {
    /// Nothing: `zoi install`, dependencies.
    #[default]
    Nothing,
    /// The packages asked for, when there is a newer build: `zoi update`.
    Requested,
    /// Everything: `zoi install --force`.
    Everything
}

/// Tells about a package of the graph.
pub type Tells<'a> = &'a dyn Fn(&InstallNode) -> bool;

/// How older builds may be used in a resolution.
#[derive(Clone, Copy, Default)]
pub struct Policy<'a> {
    /// What is installed again.
    pub reinstall: Reinstall,
    /// The packages of which only the newest build does: those that are
    /// built here, or locked to it.
    pub newest_only: Option<Tells<'a>>,
    /// Whether nothing is said about the older builds taken, as the caller
    /// may still leave some out (see [`DependencyGraph::announce_older`]).
    pub silent: bool
}

/// A package that a graph has at its last published build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderBuild {
    /// The registry it is from.
    pub registry: String,
    /// Its repository there.
    pub repo: String,
    /// Its name.
    pub name: String,
    /// Its sub-package, if it is one.
    pub sub_package: Option<String>,
    /// The full version of the newest build, which is not published yet.
    pub newest: String,
    /// The full version of the build taken.
    pub build: String
}

impl OlderBuild {
    /// Whether this is about the build `node` installs.
    #[must_use]
    pub fn is(&self, node: &InstallNode) -> bool {
        self.registry == node.registry_handle
            && self.repo == node.pkg.repo
            && self.name == node.pkg.name
            && self.sub_package == node.sub_package
            && self.build == node.store_version()
    }

    /// `name[:sub] 1.20 is still being built`.
    #[must_use]
    pub fn being_built(&self) -> String {
        being_built(&self.name, self.sub_package.as_deref(), &self.newest)
    }
}

/// `name[:sub] 1.20 is still being built`, about the build with the full
/// version `version`.
#[must_use]
pub fn being_built(name: &str, sub: Option<&str>, version: &str) -> String {
    let sub = sub.map_or_else(String::new, |sub| format!(":{sub}"));
    format!("{name}{sub} {} is still being built", shown(version))
}

impl DependencyGraph {
    /// What the graph says about `node` being an older build, if it is one.
    #[must_use]
    pub fn older_build(&self, node: &InstallNode) -> Option<&OlderBuild> {
        self.older.iter().find(|older| older.is(node))
    }

    /// Says which packages of the graph are installed at an older build, for
    /// a resolution that was [`Policy::silent`].
    pub fn announce_older(&self) {
        let mut taken: Vec<(&OlderBuild, &InstallNode)> = self
            .nodes
            .values()
            .filter_map(|node| Some((self.older_build(node)?, node)))
            .collect();
        taken.sort_by_key(|(_, node)| label(node));
        for (older, node) in taken {
            announce(older, node);
        }
    }

    /// What to add to the error that builds are not published: why their
    /// last published ones are not installed instead, if there are any.
    #[must_use]
    pub fn older_refusal(&self) -> String {
        self.older_refused.as_ref().map_or_else(String::new, |why| {
            format!("\nThe last published builds cannot be used instead: {why}")
        })
    }
}

/// A full version as shown to people.
fn shown(full: &str) -> String {
    let version = FullVersion::parse(full);
    display_version(version.epoch, version.version, version.revision)
}

/// `name[:sub] version` of `node`, for messages.
fn label(node: &InstallNode) -> String {
    let version =
        display_version(node.pkg.epoch, &node.version, &node.revision);
    match &node.sub_package {
        Some(sub) => format!("{}:{sub} {version}", node.pkg.name),
        None => format!("{} {version}", node.pkg.name)
    }
}

/// The registry, repository and name of a package.
type PackageKey = (String, String, String);

/// The key of `node`'s package.
fn key_of(node: &InstallNode) -> PackageKey {
    (
        node.registry_handle.clone(),
        node.pkg.repo.clone(),
        node.pkg.name.clone()
    )
}

/// The published checksums of older builds this process resolved, by package
/// and full version. The synced index only gives that of the newest.
static CHECKSUMS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(Mutex::default);

/// What the checksum of `node`'s archive is kept under in [`CHECKSUMS`].
fn checksum_key(node: &InstallNode) -> String {
    format!("{} {}", node.progress_name(), node.store_version())
}

/// The checksum the registry's index has for the older build `node`
/// installs.
pub(crate) fn checksum(node: &InstallNode) -> Option<String> {
    CHECKSUMS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&checksum_key(node))
        .cloned()
}

/// A package that can be taken at its last published build.
#[derive(Clone)]
struct Candidate {
    /// The registry it is from.
    registry: String,
    /// The build, as the index gives it.
    older: OlderPackage,
    /// The recipe of that build.
    recipe: PathBuf,
    /// The package the recipe describes.
    pkg: types::Package,
    /// The full version of the newest build.
    newest: String
}

impl Candidate {
    /// The key of its package.
    fn key(&self) -> PackageKey {
        (
            self.registry.clone(),
            self.older.repo.clone(),
            self.older.name.clone()
        )
    }

    /// Whether `node` is this build.
    fn is(&self, node: &InstallNode) -> bool {
        Path::new(&node.source) == self.recipe
            && node.store_version() == self.older.build.version
    }

    /// Reads the build `older` of a package of `registry`, if its recipe
    /// describes it here too.
    ///
    /// # Errors
    ///
    /// Returns an error if the recipe cannot be evaluated or is of another
    /// build.
    fn read(registry: &str, older: OlderPackage) -> Result<Self> {
        let recipe = recipe_file(&older)?;
        let mut pkg = resolve::parse_recipe(&recipe, None, None, true)?;
        let version = pkg.version.as_deref().unwrap_or_default();
        let full = FullVersion::new(pkg.epoch, version, &pkg.revision);
        if pkg.name != older.name
            || full != FullVersion::parse(&older.build.version)
        {
            bail!("the recipe is of another build");
        }
        if pkg.repo.is_empty() {
            pkg.repo.clone_from(&older.repo);
        }
        let deps = |key: &str| older.build.archives.get(key)?.deps.clone();
        pkg.detected_deps = deps("");
        let of_subs: std::collections::BTreeMap<_, _> = pkg
            .sub_packages
            .iter()
            .flatten()
            .filter_map(|sub| Some((sub.clone(), deps(sub)?)))
            .collect();
        pkg.sub_detected_deps = (!of_subs.is_empty()).then_some(of_subs);
        let newest = zoi_db::get_indexed_full_version(
            registry,
            &older.name,
            None,
            &older.repo
        )?
        .ok_or_else(|| anyhow!("the package is gone"))?;
        Ok(Self {
            registry: registry.to_string(),
            older,
            recipe,
            pkg,
            newest
        })
    }
}

/// The file in Zoi's cache with the recipe of `older`, named by its digest.
/// The index is what is trusted: a file with other content is replaced.
///
/// # Errors
///
/// Returns an error if it cannot be written.
fn recipe_file(older: &OlderPackage) -> Result<PathBuf> {
    let text = older.build.recipe.as_bytes();
    let digest = zoi_core::hash::bytes_digest(text);
    let hex = digest.trim_start_matches("sha512-");
    let name = Path::new(&older.path)
        .file_name()
        .ok_or_else(|| anyhow!("'{}' is no recipe", older.path))?;
    let path = zoi_core::cache::get_cache_root()?
        .join("older-recipes")
        .join(hex.get(..32).unwrap_or(hex))
        .join(name);
    if std::fs::read(&path).ok().as_deref() != Some(text) {
        zoi_core::atomic::write(&path, text, 0o644)?;
    }
    Ok(path)
}

/// Whether this thread resolves with older builds, until it is dropped.
struct Opened {
    /// The view it reads the registries through.
    _entered: older::Entered,
    /// The databases of that view.
    _databases: tempfile::TempDir
}

impl Opened {
    /// Begins it, with `candidates` at their older builds.
    ///
    /// # Errors
    ///
    /// Returns an error if a database cannot be read or written.
    fn open(candidates: &[Candidate]) -> Result<Self> {
        let databases =
            tempfile::Builder::new().prefix("zoi-older-").tempdir()?;
        let mut view = older::View::default();
        let mut by_registry: HashMap<&str, Vec<_>> = HashMap::new();
        for candidate in candidates {
            let recipe = resolve::registry_dir(&candidate.registry)?
                .join(&candidate.older.path);
            view.recipes.insert(recipe, candidate.recipe.clone());
            by_registry
                .entry(&candidate.registry)
                .or_default()
                .push((candidate.older.clone(), candidate.pkg.clone()));
        }
        for (index, (registry, packages)) in by_registry.iter().enumerate() {
            let path = databases.path().join(format!("{index}.db"));
            zoi_db::write_older_index(registry, packages, &path)?;
            view.databases.insert((*registry).to_string(), path);
        }
        Ok(Self {
            _entered: older::enter(view),
            _databases: databases
        })
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // Those of its databases, before they are removed.
        zoi_db::close_cached_connections();
    }
}

/// What is installed of `node`'s package in the scope it goes to (`scope`,
/// or the package's own), or for a dependency in one that it may be in.
fn installed_build(
    node: &InstallNode,
    scope: Option<types::Scope>
) -> Option<types::InstallManifest> {
    let request = resolve::PackageRequest {
        handle: None,
        repo: (!node.pkg.repo.is_empty()).then(|| node.pkg.repo.to_lowercase()),
        name: node.pkg.name.to_lowercase(),
        sub_package: node.sub_package.clone(),
        version_spec: None
    };
    let scope = scope.unwrap_or(node.pkg.scope);
    let elsewhere = node
        .pkg
        .scopes
        .iter()
        .flatten()
        .filter(|_| !matches!(node.reason, InstallReason::Direct));
    std::iter::once(&scope).chain(elsewhere).find_map(|scope| {
        local::find_installed_meeting(&request, *scope)
            .ok()?
            .into_iter()
            .next()
    })
}

/// The packages of `graph` (node IDs) that are installed: those that are not
/// yet, those installed again, and those too old for one of them.
fn to_install(
    graph: &DependencyGraph,
    scope: Option<types::Scope>,
    reinstall: Reinstall
) -> HashSet<String> {
    if reinstall == Reinstall::Everything {
        return graph.nodes.keys().cloned().collect();
    }
    let mut wanted = HashSet::new();
    let mut kept = Vec::new();
    for (id, node) in &graph.nodes {
        let Some(installed) = installed_build(node, scope) else {
            wanted.insert(id.clone());
            continue;
        };
        let updated = reinstall == Reinstall::Requested
            && matches!(node.reason, InstallReason::Direct)
            && is_newer(
                FullVersion::new(
                    installed.epoch,
                    &installed.version,
                    &installed.revision
                ),
                FullVersion::new(node.pkg.epoch, &node.version, &node.revision)
            );
        if updated {
            wanted.insert(id.clone());
        } else {
            kept.push((id.clone(), installed));
        }
    }
    let outdated = outdated_dependencies(graph, &kept);
    wanted.extend(
        kept.into_iter()
            .filter(|(_, installed)| {
                outdated.iter().any(|dep| {
                    dep.installed.name == installed.name
                        && dep.installed.repo == installed.repo
                        && dep.installed.sub_package == installed.sub_package
                        && dep.installed.scope == installed.scope
                })
            })
            .map(|(id, _)| id)
    );
    wanted
}

/// Whether `node` is downloaded to be installed, and its archive is neither
/// here nor published. Offline, nothing is but what is here.
fn is_unpublished(node: &InstallNode) -> bool {
    let is_file = Path::new(&node.source).extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("zpa") || ext.eq_ignore_ascii_case("zsa")
    });
    if is_file || node.registry_handle == "local" || node.pkg.is_zpa_disabled()
    {
        return false;
    }
    let Ok(Some(info)) = util::find_prebuilt_info(node) else {
        return false;
    };
    let is_here = util::get_filename_from_url(&info.final_url)
        .is_some_and(crate::plan::file_is_here);
    !is_here
        && (zoi_core::offline::is_offline()
            || util::archive_missing_cached(&info))
}

/// The resolution `first` of `inputs`, or, when that downloads something that
/// is not published yet, one with the last published builds instead, if those
/// can all be installed. If they cannot, `first` says why
/// ([`DependencyGraph::older_refused`]).
pub(crate) fn settle(
    mut first: Resolved,
    inputs: &Inputs<'_>,
    policy: &Policy<'_>
) -> Resolved {
    let builds = inputs
        .build_type
        .is_some_and(|kind| !matches!(kind, "pre-compiled" | "pre-built"));
    // zoi-mini has no synced index.
    if builds || zoi_core::utils::is_mini_mode() {
        return first;
    }
    let registries: HashSet<&str> = first
        .graph
        .nodes
        .values()
        .map(|node| node.registry_handle.as_str())
        .filter(|registry| *registry != "local")
        .collect();
    let older: Vec<(String, OlderPackage)> = registries
        .into_iter()
        .flat_map(|registry| {
            zoi_db::older_packages(registry)
                .unwrap_or_default()
                .into_iter()
                .map(|older| (registry.to_string(), older))
        })
        .collect();
    if older.is_empty() {
        return first;
    }
    let newest_only = |node: &InstallNode| {
        policy.newest_only.is_some_and(|tells| tells(node))
    };
    let downloads: Vec<&InstallNode> =
        to_install(&first.graph, inputs.scope, policy.reinstall)
            .iter()
            .filter_map(|id| first.graph.nodes.get(id))
            .filter(|node| !newest_only(node))
            .collect();
    let unpublished: HashSet<PackageKey> = crate::published::asking(|| {
        downloads
            .par_iter()
            .filter(|node| is_unpublished(node))
            .map(|node| key_of(node))
            .collect()
    });
    if unpublished.is_empty() {
        return first;
    }

    let mut exact = first.exact.clone();
    exact.extend(
        first
            .graph
            .nodes
            .values()
            .filter(|node| newest_only(node))
            .map(key_of)
    );
    let candidates = candidates(older, &exact, inputs.scope);
    // Without an earlier build of any of them there is nothing to try.
    if !candidates.iter().any(|c| unpublished.contains(&c.key())) {
        return first;
    }
    // With the packages that others here need as they are first, then with
    // all of them: an older build can need the older one of a package whose
    // newest is published but for another of its parts.
    let there: HashSet<PackageKey> =
        first.graph.nodes.values().map(key_of).collect();
    let fewer: Vec<Candidate> = candidates
        .iter()
        .filter(|candidate| {
            let key = candidate.key();
            unpublished.contains(&key) || !there.contains(&key)
        })
        .cloned()
        .collect();
    let more = candidates.len() > fewer.len();
    let mut refused = None;
    for tried in [Some(fewer), more.then_some(candidates)] {
        let Some(tried) = tried.filter(|tried| !tried.is_empty()) else {
            continue;
        };
        match attempt(&first, inputs, policy, tried) {
            Ok(second) => return second,
            Err(why) => {
                refused.get_or_insert_with(|| format!("{why:#}"));
            }
        }
    }
    first.graph.older_refused = refused;
    first
}

/// The packages of `older` that may be taken at their older build: not those
/// asked for at an `exact` version, nor those installed in `scope` at a later
/// one.
fn candidates(
    older: Vec<(String, OlderPackage)>,
    exact: &HashSet<PackageKey>,
    scope: Option<types::Scope>
) -> Vec<Candidate> {
    let installed = local::get_installed_packages().unwrap_or_default();
    older
        .into_iter()
        .filter(|(registry, package)| {
            let later = installed.iter().any(|manifest| {
                scope.is_none_or(|scope| manifest.scope == scope)
                    && manifest.registry_handle.eq_ignore_ascii_case(registry)
                    && manifest.repo == package.repo
                    && manifest.name == package.name
                    && is_newer(
                        FullVersion::parse(&package.build.version),
                        FullVersion::new(
                            manifest.epoch,
                            &manifest.version,
                            &manifest.revision
                        )
                    )
            });
            !later
                && !exact.contains(&(
                    registry.clone(),
                    package.repo.clone(),
                    package.name.clone()
                ))
        })
        .filter_map(|(registry, package)| {
            Candidate::read(&registry, package).ok()
        })
        .collect()
}

/// Resolves `inputs` again with `candidates` at their older builds.
///
/// # Errors
///
/// Returns why the result cannot be installed.
fn attempt(
    first: &Resolved,
    inputs: &Inputs<'_>,
    policy: &Policy<'_>,
    mut candidates: Vec<Candidate>
) -> Result<Resolved> {
    for _ in 0..MAX_ROUNDS {
        let _opened = Opened::open(&candidates)?;
        let mut second = inputs.resolve(Some(first.choices.clone()))?;
        let is_older = |node: &InstallNode| {
            candidates.iter().any(|candidate| candidate.is(node))
        };
        // Those in the first resolution were asked about.
        let newest: HashSet<PackageKey> = second
            .graph
            .nodes
            .values()
            .filter(|node| {
                is_older(node)
                    && policy.newest_only.is_some_and(|tells| tells(node))
            })
            .map(key_of)
            .filter(|key| {
                !first.graph.nodes.values().any(|n| key_of(n) == *key)
            })
            .collect();
        if !newest.is_empty() {
            candidates.retain(|candidate| !newest.contains(&candidate.key()));
            continue;
        }
        let installs =
            to_install(&second.graph, inputs.scope, policy.reinstall);
        check(first, &second, &installs, &candidates)?;
        take(&mut second, &installs, &candidates, policy.silent);
        return Ok(second);
    }
    bail!("they do not fit together")
}

/// Checks that everything `second` installs (`installs`) is there, and that
/// it needs no library the resolution `first`, with the newest builds, did
/// not miss as well.
///
/// # Errors
///
/// Returns what does not fit.
fn check(
    first: &Resolved,
    second: &Resolved,
    installs: &HashSet<String>,
    candidates: &[Candidate]
) -> Result<()> {
    let missed = |message: &String| {
        first.unknown.iter().any(|(_, known)| known == message)
    };
    for (node, message) in &second.unknown {
        let matters = node.as_ref().is_none_or(|id| installs.contains(id));
        if matters && !missed(message) {
            bail!("{message}");
        }
    }
    let mut nodes: Vec<&InstallNode> = second
        .graph
        .nodes
        .iter()
        .filter(|(id, _)| installs.contains(*id))
        .map(|(_, node)| node)
        .collect();
    nodes.sort_by_key(|node| label(node));
    let mut newest = Vec::new();
    for node in nodes {
        let Some(candidate) = candidates.iter().find(|c| c.is(node)) else {
            newest.push(node);
            continue;
        };
        if archive_of(candidate, node).is_none() {
            bail!("{} is not published", label(node));
        }
        // The registry keeps a build only for so long, whatever its index
        // says, so it is asked.
        let info = util::find_prebuilt_info(node)?
            .ok_or_else(|| anyhow!("{} has no archive", label(node)))?;
        let is_here = util::get_filename_from_url(&info.final_url)
            .is_some_and(crate::plan::file_is_here);
        if is_here {
            continue;
        }
        if zoi_core::offline::is_offline() {
            bail!("the archive of {} is not here", label(node));
        }
        let gone = crate::published::carefully_missing(&info)
            .unwrap_or_else(|| crate::published::archive_missing(&info));
        if gone {
            bail!("the registry no longer has {}", label(node));
        }
    }
    let missing = crate::published::asking(|| {
        newest
            .par_iter()
            .find_map_first(|node| is_unpublished(node).then(|| label(node)))
    });
    if let Some(missing) = missing {
        bail!(
            "{missing} is not published, and no earlier build of it is known"
        );
    }
    Ok(())
}

/// What the index says about the archive of `candidate` that `node`
/// installs.
fn archive_of<'a>(
    candidate: &'a Candidate,
    node: &InstallNode
) -> Option<&'a zoi_db::ArchiveInfo> {
    let sub = node
        .pkg
        .effective_sub_package(node.sub_package.as_deref())
        .unwrap_or_default();
    candidate.older.build.archives.get(sub)
}

/// Completes `second` with what the index says about the older builds in it,
/// and tells of those that are installed (`installs`), unless `silent`.
fn take(
    second: &mut Resolved,
    installs: &HashSet<String>,
    candidates: &[Candidate],
    silent: bool
) {
    let mut taken = Vec::new();
    for (id, node) in &mut second.graph.nodes {
        let Some(candidate) = candidates.iter().find(|c| c.is(node)) else {
            continue;
        };
        let archive = archive_of(candidate, node);
        if let Some((download, installed)) = archive.and_then(|a| a.size) {
            node.pkg.archive_size = Some(download);
            node.pkg.installed_size = Some(installed);
        }
        if let Some(hash) = archive.and_then(|a| a.hash.clone()) {
            CHECKSUMS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(checksum_key(node), hash);
        }
        let older = OlderBuild {
            registry: node.registry_handle.clone(),
            repo: node.pkg.repo.clone(),
            name: node.pkg.name.clone(),
            sub_package: node.sub_package.clone(),
            newest: candidate.newest.clone(),
            build: node.store_version()
        };
        if !silent && installs.contains(id) {
            announce(&older, node);
        }
        taken.push(older);
    }
    taken.sort_by(|a, b| {
        (&a.repo, &a.name, &a.sub_package).cmp(&(
            &b.repo,
            &b.name,
            &b.sub_package
        ))
    });
    second.graph.older = taken;
}

/// Says, once per run, that the build `older` of `node` is installed instead
/// of the newest, and which known security problems it has.
fn announce(older: &OlderBuild, node: &InstallNode) {
    /// What was said.
    static SAID: LazyLock<Mutex<HashSet<String>>> =
        LazyLock::new(Mutex::default);
    let line = format!(
        "{}, installing {}",
        older.being_built(),
        shown(&older.build)
    );
    if !SAID
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(line.clone())
    {
        return;
    }
    eprintln!("{} {line}", "::".bold().yellow());
    let problems = crate::preflight::known_problems(&[node.into()]);
    for problem in problems.affected {
        eprintln!(
            "{} {} {} is affected by {} ({}): {}",
            "Warning:".yellow().bold(),
            older.name,
            shown(&older.build),
            problem.id,
            problem.severity,
            problem.summary
        );
    }
}
