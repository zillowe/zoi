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
//!
//! A version that is asked for and is not the newest is resolved the same
//! way ([`asked`], [`resolve_asked`]): with that build in the place of the
//! newest, from the list of those the registry still keeps (see
//! [`crate::versions`]). What it needs that only older builds have, such as
//! the library of an earlier version, is taken from that list too. If not
//! everything fits, that is an error, as nothing else was asked for.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use anyhow::{Context as _, Result, anyhow, bail};
use colored::Colorize;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use zoi_core::progress::Code;
use zoi_core::types::{self, InstallReason};
use zoi_core::version::{FullVersion, is_newer};
use zoi_db::OlderPackage;
use zoi_resolver::{local, older, resolve};

use crate::resolution_case::answer;
use crate::resolver::{
    DependencyGraph, Inputs, InstallNode, Resolved, outdated_dependencies
};
use crate::util;
use crate::versions::{self, Fetch, shown};

/// How often a resolution with older builds is made again without some of
/// them.
const MAX_ROUNDS: usize = 4;

/// What is installed again although it is installed already.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum Reinstall {
    /// Nothing: `zoi install`, dependencies.
    #[default]
    Nothing,
    /// The packages asked for, when there is a newer build: `zoi update`.
    Requested,
    /// The packages asked for, as they are: `zoi install --force`.
    Named,
    /// Everything: `zoi install --force --deps-only`, `zoi download --deps`.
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

/// `name[:sub] version` of `node`, for messages.
fn label(node: &InstallNode) -> String {
    let version = shown(&node.store_version());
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

/// What the registries say about the archives of older builds this process
/// resolved, by package and full version. The synced index only has that of
/// the newest.
static ARCHIVES: LazyLock<Mutex<HashMap<String, zoi_db::ArchiveInfo>>> =
    LazyLock::new(Mutex::default);

/// What the archive of `node` is kept under in [`ARCHIVES`].
fn archive_key(node: &InstallNode) -> String {
    format!("{} {}", node.progress_name(), node.store_version())
}

/// What the registry says about the archive of the older build `node`
/// installs.
fn archive(node: &InstallNode) -> Option<zoi_db::ArchiveInfo> {
    ARCHIVES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&archive_key(node))
        .cloned()
}

/// The checksum the registry's index has for the older build `node`
/// installs.
pub(crate) fn checksum(node: &InstallNode) -> Option<String> {
    archive(node)?.hash
}

/// The deltas that lead to the archive `node` installs (see
/// [`zoi_db::ArchiveInfo::deltas`]), from its registry's index. `newest`
/// gives those to the newest builds of the registry. `None` when they are not
/// known.
pub(crate) fn deltas(
    node: &InstallNode,
    newest: impl FnOnce() -> std::sync::Arc<zoi_db::Deltas>
) -> Option<Vec<zoi_db::DeltaStep>> {
    // They become parts of file names.
    let are_versions = |deltas: &Vec<zoi_db::DeltaStep>| {
        deltas.iter().all(|delta| !delta.from.contains(['/', '\\']))
    };
    if let Some(archive) = archive(node) {
        return archive.deltas.filter(are_versions);
    }
    let sub = node
        .pkg
        .effective_sub_package(node.sub_package.as_deref())
        .unwrap_or_default();
    newest()
        .get(&format!("{}/{}", node.pkg.repo, node.pkg.name))?
        .get(sub)
        .filter(|(newest, _)| *newest == node.store_version())
        .map(|(_, deltas)| deltas.clone())
        .filter(are_versions)
}

/// Why a package is taken at an older build.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    /// Its newest is not published yet.
    Unpublished,
    /// It was asked for.
    Asked,
    /// Another older build (`name version`) needs something only it has.
    NeededBy(String)
}

/// A package that can be taken at an older build.
#[derive(Clone)]
pub(crate) struct Candidate {
    /// The registry it is from.
    registry: String,
    /// The build, as the index gives it.
    older: OlderPackage,
    /// The recipe of that build.
    recipe: PathBuf,
    /// The package the recipe describes.
    pkg: types::Package,
    /// The full version of the newest build.
    newest: String,
    /// Why it is taken.
    why: Why,
    /// The archives of it that are meant, by sub-package.
    archives: Vec<String>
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

    /// `name version`, for messages.
    fn label(&self) -> String {
        format!("{} {}", self.older.name, shown(&self.older.build.version))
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
            newest,
            why: Why::Unpublished,
            archives: Vec::new()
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
        let is_direct = matches!(node.reason, InstallReason::Direct);
        if reinstall == Reinstall::Named && is_direct {
            wanted.insert(id.clone());
            continue;
        }
        let updated = reinstall == Reinstall::Requested
            && is_direct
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
    let is_here = crate::plan::info_is_here(&info);
    answer(
        || format!("unpublished {}", label(node)),
        || {
            !is_here
                && (zoi_core::offline::is_offline()
                    || util::archive_missing_cached(&info))
        }
    )
}

/// Whether an archive can be had.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
enum Availability {
    /// It is here, or the registry has it.
    #[default]
    Available,
    /// It is not here, and Zoi is offline.
    NotHere,
    /// The registry does not have it any more.
    Gone
}

/// Whether the archive `info` can be had.
fn availability(info: &types::PrebuiltInfo) -> Availability {
    if crate::plan::info_is_here(info) {
        return Availability::Available;
    }
    if zoi_core::offline::is_offline() {
        return Availability::NotHere;
    }
    let gone = crate::published::carefully_missing(info)
        .unwrap_or_else(|| crate::published::archive_missing(info));
    if gone {
        Availability::Gone
    } else {
        Availability::Available
    }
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
            let later = has_later(&installed, registry, package, scope);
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
        check(&first.unknown, &second, &installs, &candidates)?;
        take(&mut second, &installs, &candidates, policy.silent);
        return Ok(second);
    }
    bail!("they do not fit together")
}

/// Checks that everything `second` installs (`installs`) is there, and that
/// it needs no library but those that the newest builds miss as well
/// (`missed`).
///
/// # Errors
///
/// Returns what does not fit.
fn check(
    missed: &[(Option<String>, String)],
    second: &Resolved,
    installs: &HashSet<String>,
    candidates: &[Candidate]
) -> Result<()> {
    let missed =
        |message: &String| missed.iter().any(|(_, known)| known == message);
    for (node, message) in &second.unknown {
        let matters = node.as_ref().is_none_or(|id| installs.contains(id));
        if matters && !missed(message) {
            // Not followed by what an install goes on with.
            let what = message.split("; ").next().unwrap_or(message);
            bail!("{what}");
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
        match answer(
            || format!("available {}", label(node)),
            || availability(&info)
        ) {
            Availability::Available => {}
            Availability::NotHere => {
                bail!("the archive of {} is not here", label(node))
            }
            Availability::Gone => {
                return Err(Code::NotFound.mark(anyhow!(
                    "the registry no longer has {}",
                    label(node)
                )));
            }
        }
    }
    let missing = crate::published::asking(|| {
        newest
            .par_iter()
            .find_map_first(|node| is_unpublished(node).then(|| label(node)))
    });
    if let Some(missing) = missing {
        return Err(Code::NotPublished.mark(anyhow!(
            "{missing} is not published, and no earlier build of it is known"
        )));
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
        if let Some(archive) = archive {
            ARCHIVES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(archive_key(node), archive.clone());
        }
        match &candidate.why {
            Why::Unpublished => {}
            Why::Asked => continue,
            Why::NeededBy(by) => {
                if !silent && installs.contains(id) {
                    eprintln!(
                        "{} {by} needs {}, installing that instead of {}",
                        "::".bold().yellow(),
                        label(node),
                        shown(&candidate.newest)
                    );
                }
                continue;
            }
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

/// How many older builds one resolution takes for others at most.
const MAX_NEEDED: usize = 64;

/// The older build that the request `source` asks for, if it names a version
/// that is not the registry's newest and the registry still has one. With
/// `dependency` the request is of another package.
///
/// # Errors
///
/// Returns an error if there is no such version: the registry does not have
/// it, nor is it installed or in the archive cache. Also if the recipe of the
/// build cannot be read here.
fn asked_for(
    source: &str,
    dependency: bool,
    scope: Option<types::Scope>
) -> Result<Option<Candidate>> {
    let is_zoi = zoi_deps::parse_dependency_string(source)
        .map_or(true, |dep| dep.manager == "zoi");
    let Ok(request) = resolve::parse_source_string(source) else {
        return Ok(None);
    };
    let Some(spec) = request.version_spec.as_deref().filter(|_| is_zoi) else {
        return Ok(None);
    };
    // What cannot be resolved is reported by the resolution itself.
    let asked = resolve::Asked {
        dependency,
        with: &[]
    };
    let Ok(resolved) =
        resolve::resolve_source_for(source, asked, scope, true, true)
    else {
        return Ok(None);
    };
    let (Some(registry), Some(repo)) =
        (&resolved.registry_handle, &resolved.repo_name)
    else {
        return Ok(None);
    };
    let in_registry = resolve::registry_dir(registry)
        .is_ok_and(|dir| resolved.path.starts_with(dir));
    if !in_registry {
        return Ok(None);
    }
    let pkg = resolve::parse_recipe(&resolved.path, None, scope, true)?;
    // A channel, or a version the recipe has.
    let of_recipe = |version: &str| {
        versions::accepts(
            spec,
            &zoi_core::version::file_version(pkg.epoch, version, &pkg.revision)
        )
    };
    let channels = pkg.versions.iter().flatten();
    let channel = spec.trim_start_matches('@');
    let newest = pkg.version.clone().or_else(|| {
        resolve::get_default_version(&pkg, Some(registry.as_str())).ok()
    });
    if resolve::is_default_channel(channel)
        || pkg
            .versions
            .as_ref()
            .is_some_and(|v| v.contains_key(channel))
        || newest.is_some_and(|version| of_recipe(&version))
        || channels.map(|(_, version)| version).any(|v| of_recipe(v))
    {
        return Ok(None);
    }

    let key = pkg
        .effective_sub_package(request.sub_package.as_deref())
        .unwrap_or_default()
        .to_string();
    let is_it = |package: &OlderPackage| {
        package.name == pkg.name
            && package.repo == *repo
            && versions::accepts(spec, &package.build.version)
            // Before a package was split it had one archive.
            && (package.build.archives.contains_key(&key)
                || (request.sub_package.is_none()
                    && package.build.archives.contains_key("")))
    };
    // The build that stands in for an unpublished one is in the index.
    let known = zoi_db::older_packages(registry).unwrap_or_default();
    let folder = zoi_core::cache::archive_folder(registry, repo);
    let is_cached = resolve::cached_build_exists(&folder, &pkg.name, spec)
        || is_in_pkg_dir(&pkg, &folder, spec, &key);
    let fetch = if is_cached {
        Fetch::Never
    } else {
        Fetch::IfNeeded
    };
    let mut listed = None;
    let found = known.into_iter().find(is_it).or_else(|| {
        listed = versions::of(registry, repo, &pkg.name, fetch);
        listed
            .iter()
            .flatten()
            .find(|package| is_it(package))
            .cloned()
    });
    let Some(found) = found else {
        // One that Zoi does not know may still be there if the registry has
        // no list. Offline there is only what is known. What builds a
        // package needs no archive of it.
        if (listed.is_some() || zoi_core::offline::is_offline())
            && !is_cached
            && !pkg.is_zpa_disabled()
            && !is_installed(&request, spec, scope)
        {
            let is_complete = listed.is_some();
            return Err(no_such_version(
                registry,
                repo,
                &pkg,
                spec,
                is_complete
            ));
        }
        return Ok(None);
    };
    let label = format!("{} {}", found.name, shown(&found.build.version));
    let mut candidate =
        Candidate::read(registry, found).with_context(|| {
            format!("the recipe of {label} cannot be used on this system")
        })?;
    candidate.why = Why::Asked;
    candidate.archives =
        vec![if candidate.older.build.archives.contains_key(&key) {
            key
        } else {
            String::new()
        }];
    Ok(Some(candidate))
}

/// Whether an archive of `pkg` (of its sub-package `sub`, unless that is
/// empty), whose archives have the folder `folder`, is in a `--pkg-dir` at
/// the version or full version `spec`.
fn is_in_pkg_dir(
    pkg: &types::Package,
    folder: &Path,
    spec: &str,
    sub: &str
) -> bool {
    let Ok(platform) = zoi_core::utils::get_platform() else {
        return false;
    };
    let dot = if sub.is_empty() { "" } else { "." };
    let own = zoi_core::version::file_version(pkg.epoch, spec, &pkg.revision);
    [spec, &own].iter().any(|version| {
        let file = format!("{}-{version}-{platform}{dot}{sub}.zpa", pkg.name);
        crate::plan::file_is_here(folder, &file)
    })
}

/// Whether a build that `spec` accepts of the package `request` names is
/// installed, in `scope` or in any.
fn is_installed(
    request: &resolve::PackageRequest,
    spec: &str,
    scope: Option<types::Scope>
) -> bool {
    use types::Scope::{Project, System, User};

    let request = resolve::PackageRequest {
        version_spec: None,
        ..request.clone()
    };
    let scopes = scope.map_or_else(|| vec![User, System, Project], |s| vec![s]);
    scopes
        .into_iter()
        .filter_map(|scope| local::find_installed_meeting(&request, scope).ok())
        .flatten()
        .any(|manifest| versions::accepts(spec, &manifest.store_version()))
}

/// The error that the registry has no version `spec` of `pkg`, or only that
/// none is known unless the list of its versions `is_complete`.
fn no_such_version(
    registry: &str,
    repo: &str,
    pkg: &types::Package,
    spec: &str,
    is_complete: bool
) -> anyhow::Error {
    let mut channels: Vec<&str> = pkg
        .versions
        .iter()
        .flatten()
        .map(|(c, _)| c.as_str())
        .collect();
    channels.sort_unstable();
    let channels = if channels.is_empty() {
        String::new()
    } else {
        format!(", and the channels {}", channels.join(", "))
    };
    let note = if is_complete {
        ""
    } else {
        " Zoi is offline: it only knows what the registry had when it was last \
         synced, or put into the package set."
    };
    Code::NotFound.mark(anyhow!(
        "No such version: {} {spec} (the registry offers {}{channels}).{note}",
        pkg.name,
        versions::offered(registry, repo, &pkg.name).join(", ")
    ))
}

/// A build that was asked for by its version.
#[derive(Debug, Clone)]
pub struct Requested {
    /// The package, as the recipe of that build describes it.
    pub pkg: types::Package,
    /// Its version.
    pub version: String,
    /// The registry it is from.
    pub registry: String
}

/// The build that the request `source` asks for, if it names an older version
/// or a range, for commands that look at one package. `None` when the request
/// itself says which it is: no version, the newest one or a channel.
///
/// # Errors
///
/// Returns an error if there is no such version, or if its recipe cannot be
/// read here.
pub fn requested(source: &str) -> Result<Option<Requested>> {
    if zoi_core::utils::is_mini_mode() {
        return Ok(None);
    }
    if let Some(older) = asked_for(source, false, None)? {
        let build = FullVersion::parse(&older.older.build.version);
        return Ok(Some(Requested {
            version: build.version.to_string(),
            registry: older.registry,
            pkg: older.pkg
        }));
    }
    let request = resolve::parse_source_string(source)?;
    let Some(spec) = request.version_spec.filter(|s| versions::is_range(s))
    else {
        return Ok(None);
    };
    let Some(plain) = source
        .strip_suffix(spec.as_str())
        .and_then(|source| source.strip_suffix('@'))
    else {
        return Ok(None);
    };
    let (pkg, version, _, _, registry, ..) =
        resolve::resolve_package_and_version(plain, None, true, true)?;
    let Some(registry) = registry else {
        return Ok(None);
    };
    let full =
        zoi_core::version::file_version(pkg.epoch, &version, &pkg.revision);
    if !versions::accepts(&spec, &full) {
        return Err(no_such_version(&registry, &pkg.repo, &pkg, &spec, true));
    }
    Ok(Some(Requested {
        pkg,
        version,
        registry
    }))
}

/// The older builds that `inputs` asks for by their version.
///
/// # Errors
///
/// Returns an error if one of them is known not to exist, or cannot be
/// installed here.
pub(crate) fn asked(inputs: &Inputs<'_>) -> Result<Vec<Candidate>> {
    let builds = inputs
        .build_type
        .is_some_and(|kind| !matches!(kind, "pre-compiled" | "pre-built"));
    if builds || zoi_core::utils::is_mini_mode() {
        return Ok(Vec::new());
    }
    let mut asked: Vec<Candidate> = Vec::new();
    for source in inputs.sources {
        let Some(candidate) = asked_for(source, false, inputs.scope)? else {
            continue;
        };
        let known = asked.iter_mut().find(|c| c.key() == candidate.key());
        match known {
            // Two sub-packages of one build.
            Some(known)
                if known.older.build.version
                    == candidate.older.build.version =>
            {
                known.archives.extend(candidate.archives);
            }
            Some(known) => bail!(
                "{} and {} cannot be installed together",
                known.label(),
                candidate.label()
            ),
            None => asked.push(candidate)
        }
    }
    Ok(asked)
}

/// Adds to `candidates` the older builds of other packages that they need:
/// of declared dependencies whose newest version is not accepted, and of
/// libraries (and pkg-config packages) that no newest build and nothing
/// installed provides. What is installed at a later build is left alone;
/// what does not fit then is found when all of it was resolved.
///
/// # Errors
///
/// Returns an error if the recipe of such a build cannot be read here, or if
/// there are too many.
fn add_needed(
    candidates: &mut Vec<Candidate>,
    from: usize,
    scope: Option<types::Scope>
) -> Result<()> {
    let mut next = from;
    while let Some(candidate) = candidates.get(next).cloned() {
        next += 1;
        if candidates.len() > MAX_NEEDED {
            bail!("{} needs too many older builds", candidate.label());
        }
        let mut groups: Vec<&types::DependencyGroup> = candidate
            .pkg
            .dependencies
            .iter()
            .filter_map(|deps| deps.runtime.as_ref())
            .collect();
        if let Some(types::DependencyGroup::Complex(all)) = groups.first()
            && let Some(of_subs) = &all.sub_packages
        {
            groups.extend(
                candidate.archives.iter().filter_map(|sub| of_subs.get(sub))
            );
        }
        let mut found = Vec::new();
        for entry in groups.iter().flat_map(|group| group.required()) {
            // Of alternatives, another one may do.
            if !zoi_deps::is_rich_dependency(entry)
                && let Some(needed) = zoi_deps::parse_dependency_string(entry)
                    .ok()
                    .map(|dep| match dep.version_str {
                        Some(version) => format!("{}@{version}", dep.package),
                        None => dep.package.to_string()
                    })
                && let Ok(Some(needed)) = asked_for(&needed, true, scope)
            {
                found.push(needed);
            }
        }
        let needs = candidate
            .archives
            .iter()
            .filter_map(|key| candidate.older.build.archives.get(key))
            .filter_map(|archive| archive.deps.as_ref())
            .flat_map(zoi_core::autodeps::DetectedDeps::requirements);
        for need in needs {
            if is_met(&need, candidates) {
                continue;
            }
            let Some((package, key)) =
                versions::provider(&candidate.registry, &need)
            else {
                continue;
            };
            let mut provider = Candidate::read(&candidate.registry, package)?;
            provider.archives = vec![key];
            found.push(provider);
        }
        for mut needed in found {
            let is_known = candidates.iter().any(|c| c.key() == needed.key());
            if !is_known && !is_installed_later(&needed, scope) {
                needed.why = Why::NeededBy(candidate.label());
                candidates.push(needed);
            }
        }
    }
    Ok(())
}

/// Whether one of `candidates`, a newest build, something installed or the
/// host meets `need`.
fn is_met(
    need: &zoi_core::autodeps::Requirement,
    candidates: &[Candidate]
) -> bool {
    let wanted = need.capabilities();
    let by_candidate = candidates.iter().any(|candidate| {
        candidate.older.build.archives.values().any(|archive| {
            archive.deps.as_ref().is_some_and(|deps| {
                wanted.iter().all(|cap| deps.provides.contains(cap))
            })
        })
    });
    by_candidate
        || crate::pubgrub::newest_provide(need, |registry, repo, name| {
            // Not a package that is taken at an older build.
            !candidates.iter().any(|candidate| {
                candidate.registry == registry
                    && candidate.older.repo == repo
                    && candidate.older.name == name
            })
        })
        || crate::pubgrub::installed_provide(need)
        || crate::pubgrub::ZoiDependencyProvider::host_meets(need)
}

/// Whether the package of `candidate` is installed (in `scope`) at a later
/// build.
fn is_installed_later(
    candidate: &Candidate,
    scope: Option<types::Scope>
) -> bool {
    let installed = local::get_installed_packages().unwrap_or_default();
    has_later(&installed, &candidate.registry, &candidate.older, scope)
}

/// Whether `installed` has a later build of `package` of `registry` (in
/// `scope`).
fn has_later(
    installed: &[types::InstallManifest],
    registry: &str,
    package: &OlderPackage,
    scope: Option<types::Scope>
) -> bool {
    installed.iter().any(|manifest| {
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
    })
}

/// Resolves `inputs` with the older builds `asked` (see [`asked`]) in the
/// place of the newest ones, and with those they need.
///
/// # Errors
///
/// Returns an error if it cannot be resolved, or if not everything it
/// installs is there and fits together.
pub(crate) fn resolve_asked(
    inputs: &Inputs<'_>,
    policy: &Policy<'_>,
    asked: Vec<Candidate>
) -> Result<Resolved> {
    let labels: Vec<String> = asked.iter().map(Candidate::label).collect();
    let refused = |error: anyhow::Error| {
        let message =
            anyhow!("{} cannot be installed: {error:#}", labels.join(" and "));
        Code::Dependencies.mark(Code::keep(&error, message))
    };
    let mut candidates = asked;
    add_needed(&mut candidates, 0, inputs.scope).map_err(refused)?;
    let mut choices = None;
    for _ in 0..MAX_ROUNDS {
        let opened = Opened::open(&candidates)?;
        let mut resolved = inputs.resolve(choices.take())?;
        choices = Some(resolved.choices.clone());
        let mut installs =
            to_install(&resolved.graph, inputs.scope, policy.reinstall);
        // What is asked for is installed whatever is there now.
        installs.extend(
            resolved
                .graph
                .nodes
                .iter()
                .filter(|(_, node)| {
                    candidates.iter().any(|c| c.why == Why::Asked && c.is(node))
                        && installed_build(node, inputs.scope).is_none_or(
                            |installed| {
                                installed.store_version()
                                    != node.store_version()
                            }
                        )
                })
                .map(|(id, _)| id.clone())
        );
        drop(opened);

        // The others may wait for their newest build, as always.
        let more = instead_of_unpublished(
            &resolved,
            &installs,
            &candidates,
            inputs.scope,
            policy
        );
        if !more.is_empty() {
            let from = candidates.len();
            candidates.extend(more);
            add_needed(&mut candidates, from, inputs.scope).map_err(refused)?;
            continue;
        }
        let missed = if resolved.unknown.is_empty() {
            Vec::new()
        } else {
            missed_by_newest(inputs)
        };
        check(&missed, &resolved, &installs, &candidates).map_err(refused)?;
        take(&mut resolved, &installs, &candidates, policy.silent);
        return Ok(resolved);
    }
    Err(refused(anyhow!("what it needs does not fit together")))
}

/// The last published builds of the packages that `resolved` installs
/// (`installs`) and whose newest is not published, besides `candidates`.
fn instead_of_unpublished(
    resolved: &Resolved,
    installs: &HashSet<String>,
    candidates: &[Candidate],
    scope: Option<types::Scope>,
    policy: &Policy<'_>
) -> Vec<Candidate> {
    let others: Vec<&InstallNode> = resolved
        .graph
        .nodes
        .iter()
        .filter(|(id, node)| {
            installs.contains(*id)
                && !candidates.iter().any(|c| c.is(node))
                && !policy.newest_only.is_some_and(|tells| tells(node))
        })
        .map(|(_, node)| node)
        .collect();
    let unpublished: HashSet<PackageKey> = crate::published::asking(|| {
        others
            .par_iter()
            .filter(|node| is_unpublished(node))
            .map(|node| key_of(node))
            .collect()
    });
    let older = unpublished
        .iter()
        .flat_map(|key| {
            zoi_db::older_packages(&key.0)
                .unwrap_or_default()
                .into_iter()
                .filter(|package| {
                    package.repo == key.1 && package.name == key.2
                })
                .map(|package| (key.0.clone(), package))
        })
        .collect();
    let mut more = self::candidates(older, &resolved.exact, scope);
    for candidate in &mut more {
        candidate.archives =
            candidate.older.build.archives.keys().cloned().collect();
    }
    more
}

/// The requirements nothing is known to provide when what `inputs` asks for
/// is resolved with the newest builds: those are nothing about the older
/// ones.
fn missed_by_newest(inputs: &Inputs<'_>) -> Vec<(Option<String>, String)> {
    let sources: Vec<String> = inputs
        .sources
        .iter()
        .map(|source| {
            resolve::parse_source_string(source)
                .ok()
                .and_then(|request| request.version_spec)
                .and_then(|spec| source.strip_suffix(&format!("@{spec}")))
                .map_or_else(|| source.clone(), str::to_string)
        })
        .collect();
    Inputs {
        sources: &sources,
        scope: inputs.scope,
        yes: inputs.yes,
        all_optional: inputs.all_optional,
        build_type: inputs.build_type,
        quiet: true,
        project_config: inputs.project_config.clone()
    }
    .resolve(Some(crate::resolver::Choices::default()))
    .map(|resolved| resolved.unknown)
    .unwrap_or_default()
}
