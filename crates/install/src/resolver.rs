use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Result, anyhow};
use colored::Colorize;
use pubgrub::{DependencyProvider, Ranges, resolve as pubgrub_resolve};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use zoi_core::autodeps::DetectedDeps;
use zoi_core::cache::UNNAMED_REGISTRY;
use zoi_core::progress::Code;
use zoi_core::types::{self, InstallReason, Package};
use zoi_deps as dependencies;
use zoi_project::lockfile::FrozenLockPackage;
use zoi_resolver::resolve;

use crate::pubgrub::{
    PkgName, SemVersion, ZoiDependencyProvider, ZoiSolverError
};

/// Represents a single package node within the resolved dependency graph.
///
/// This node encapsulates everything needed to install the package, including:
/// - The fully parsed package metadata.
/// - The exact resolved version and sub-package selection.
/// - The reason it was included (Direct request vs. Dependency).
/// - The specific options and optionals chosen by the user/resolver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallNode {
    /// The core metadata definition for the package.
    pub pkg: Package,
    /// The exact resolved `SemVer` version.
    pub version: String,
    /// The package revision number (used for packaging updates).
    pub revision: String,
    /// The selected sub-package, if applicable (e.g. `Some("docs")`).
    pub sub_package: Option<String>,
    /// The tier of the repository this package belongs to (e.g. "official",
    /// "community").
    pub repo_type: String,
    /// A short description of the package.
    pub description: String,
    /// Why this package is being installed (e.g. Direct request vs
    /// Dependency).
    pub reason: InstallReason,
    /// The original source string used to request this package.
    pub source: String,
    /// The handle of the registry this package was resolved from.
    pub registry_handle: String,
    /// The names of explicit dependency options chosen by the user.
    pub chosen_options: Vec<String>,
    /// The names of optional dependencies chosen by the user.
    pub chosen_optionals: Vec<String>,
    /// The final list of runtime dependency source strings required by this
    /// node.
    pub dependencies: Vec<String>,
    /// What it only recommends (see [`types::InstallManifest::recommended`]).
    #[serde(default)]
    pub recommended: Vec<String>,
    /// The Git commit SHA of the repository when this package was resolved
    /// (used for lockfiles).
    pub git_sha: Option<String>
}

impl InstallNode {
    /// How [`zoi_core::progress`] names the package.
    pub fn progress_name(&self) -> String {
        zoi_core::progress::package_name(
            &self.registry_handle,
            &self.pkg.repo,
            &self.pkg.name,
            self.sub_package.as_deref()
        )
    }

    /// Its dependencies as the package declares them; its registry's index
    /// has them where its recipe was not read.
    #[must_use]
    pub fn declared_dependencies(&self) -> Option<types::Dependencies> {
        self.pkg.dependencies.clone().or_else(|| {
            let text = zoi_db::get_package_dependencies(
                &self.registry_handle,
                &self.pkg.name,
                &self.version,
                self.sub_package.as_deref(),
                &self.pkg.repo
            )
            .ok()
            .flatten()?;
            serde_json::from_str(&text).ok()
        })
    }

    /// The name of this build's directory in the store: the full version,
    /// `[epoch_]version-revision`.
    pub fn store_version(&self) -> String {
        zoi_core::version::file_version(
            self.pkg.epoch,
            &self.version,
            &self.revision
        )
    }

    /// The transaction intent for `action` (`install` or `upgrade`) on this
    /// node, recorded before it is installed, with the build it replaces.
    ///
    /// # Errors
    ///
    /// Returns an error if its store directory cannot be determined or the
    /// installed packages cannot be read.
    pub fn pending(
        &self,
        action: &str
    ) -> anyhow::Result<zoi_core::types::PendingOperation> {
        let store_dir = zoi_resolver::local::get_package_version_dir(
            self.pkg.scope,
            &self.registry_handle,
            &self.pkg.repo,
            &self.pkg.name,
            &self.store_version()
        )?;
        let name = self.sub_package.as_ref().map_or_else(
            || self.pkg.name.clone(),
            |sub| format!("{}:{sub}", self.pkg.name)
        );
        let previous = zoi_resolver::local::is_package_installed(
            &self.pkg.name,
            Some(&self.pkg.repo),
            self.sub_package.as_deref(),
            self.pkg.scope
        )?;
        let whole = previous
            .is_none()
            .then(|| crate::split::whole_before_node(self))
            .flatten()
            .filter(|_| !crate::split::joins_unfinished(self));
        let previous_whole = whole.is_some();
        let previous = previous.or(whole);
        Ok(zoi_core::types::PendingOperation {
            action: action.to_string(),
            label: format!(
                "@{}/{name} {}",
                self.pkg.repo,
                self.store_version()
            ),
            store_dir: store_dir.to_string_lossy().into_owned(),
            sub_package: self.sub_package.clone(),
            previous: previous.map(|installed| installed.store_version()),
            previous_whole,
            removed: None
        })
    }
}

/// A Directed Acyclic Graph (DAG) representing the installation plan.
///
/// The graph ensures that dependencies are installed before the packages
/// that require them. The `$root` node acts as the entry point linking
/// all direct user requests.
#[derive(Default, Debug)]
pub struct DependencyGraph {
    /// A map of package IDs to their complete installation data.
    pub nodes: HashMap<String, InstallNode>,
    /// The adjacency list representing the directed edges (dependencies)
    /// between packages.
    pub adj: HashMap<String, HashSet<String>>,
    /// The `ZoiOS`-only dependencies the host provides, left out when the
    /// graph was resolved (see [`crate::compat::prune_host_provided`]).
    pub host_provided: Vec<crate::compat::HostProvided>,
    /// The packages marked for a private install when the graph was
    /// resolved (see [`crate::compat::mark_private`]).
    pub private: Vec<String>,
    /// The edges (dependent, dependency) that are only recommendations or
    /// supplements, not requirements.
    pub recommended: HashSet<(String, String)>,
    /// The edges (dependent, dependency) added for a requirement detected
    /// in the dependent's archive rather than declared, with the
    /// capability (`so:libssl.so.3`) the dependency provides.
    pub auto: HashMap<(String, String), String>,
    /// The versions each dependency edge (dependent, dependency) accepts.
    /// Recommendations and supplements are not in it.
    pub ranges: HashMap<(String, String), Ranges<SemVersion>>,
    /// The packages it has at their last published build, as their newest is
    /// not published yet (see [`crate::older`]).
    pub older: Vec<crate::older::OlderBuild>,
    /// Why it has the newest builds although some are not published: what
    /// does not fit with the last published ones.
    pub older_refused: Option<String>
}

/// An installed package that a package about to be installed cannot use: it
/// needs another version.
#[derive(Debug, Clone)]
pub struct OutdatedDependency {
    /// The installed package.
    pub installed: types::InstallManifest,
    /// The version of it that was resolved.
    pub resolved: String,
    /// The package that needs another version, as `@repo/name[:sub]`.
    pub needed_by: String,
    /// The graph node ID of that package.
    pub parent: String,
    /// The versions it accepts, or the library it needs from it.
    pub needs: String
}

impl OutdatedDependency {
    /// `@repo/name[:sub]` of the installed package.
    #[must_use]
    pub fn name(&self) -> String {
        let name = format!("@{}/{}", self.installed.repo, self.installed.name);
        match &self.installed.sub_package {
            Some(sub) => format!("{name}:{sub}"),
            None => name
        }
    }
}

impl std::fmt::Display for OutdatedDependency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} needs {} {}, but {} is installed",
            self.needed_by,
            self.name(),
            self.needs,
            zoi_core::version::display_version(
                self.installed.epoch,
                &self.installed.version,
                &self.installed.revision
            )
        )
    }
}

/// The packages in `kept` (graph node IDs, each with the installed package
/// used instead of installing the node) whose installed version a package
/// that `graph` does install cannot use: it is outside the declared range,
/// or lacks a library (or a symbol version of one) that the package was
/// linked against and the resolved version has.
#[must_use]
pub fn outdated_dependencies(
    graph: &DependencyGraph,
    kept: &[(String, types::InstallManifest)]
) -> Vec<OutdatedDependency> {
    // What will be there: the installed packages that stay, and the new ones.
    let provided: Vec<&DetectedDeps> = kept
        .iter()
        .filter_map(|(_, installed)| installed.detected_deps.as_ref())
        .chain(
            graph
                .nodes
                .iter()
                .filter(|(id, _)| !kept.iter().any(|(kept, _)| kept == *id))
                .filter_map(|(_, node)| node.pkg.detected_deps.as_ref())
        )
        .collect();
    let kept: HashMap<&str, &types::InstallManifest> = kept
        .iter()
        .map(|(id, installed)| (id.as_str(), installed))
        .collect();
    let mut outdated: Vec<OutdatedDependency> = Vec::new();
    for (from, to) in graph
        .adj
        .iter()
        .flat_map(|(from, children)| children.iter().map(move |to| (from, to)))
    {
        // A package that is not installed anew has what it had before.
        if kept.contains_key(from.as_str()) {
            continue;
        }
        let (Some(installed), Some(parent), Some(node)) = (
            kept.get(to.as_str()),
            graph.nodes.get(from),
            graph.nodes.get(to)
        ) else {
            continue;
        };
        let edge = (from.clone(), to.clone());
        let needs = graph
            .ranges
            .get(&edge)
            .filter(|range| !fits(installed, node, range))
            .map(ToString::to_string)
            .or_else(|| {
                if graph.recommended.contains(&edge) {
                    return None;
                }
                let library =
                    missing_library(parent, node, installed, &provided)?;
                Some(format!("with {library}"))
            });
        if let Some(needs) = needs {
            outdated.push(OutdatedDependency {
                installed: (*installed).clone(),
                resolved: node.version.clone(),
                needed_by: crate::compat::display_name(parent),
                parent: from.clone(),
                needs
            });
        }
    }
    outdated.sort_by_key(|o| (o.name(), o.needed_by.clone()));
    outdated
}

/// Whether the installed build is in `range`, which was read for the epoch of
/// `node`, the build that was resolved. Versions of an earlier epoch cannot
/// be compared with it, so only a range that allows everything has them.
fn fits(
    installed: &types::InstallManifest,
    node: &InstallNode,
    range: &Ranges<SemVersion>
) -> bool {
    if installed.epoch < node.pkg.epoch {
        return *range == Ranges::full();
    }
    SemVersion::parse(&installed.version)
        .map_or(true, |version| range.contains(&version))
}

/// The first library that `parent` was linked against and `node`, the
/// resolved build of a package, provides, but neither its `installed` build
/// nor anything in `provided` nor the host. `None` also when nothing was
/// recorded about the installed build.
fn missing_library(
    parent: &InstallNode,
    node: &InstallNode,
    installed: &types::InstallManifest,
    provided: &[&DetectedDeps]
) -> Option<String> {
    installed.detected_deps.as_ref()?;
    let new = node.pkg.detected_deps.as_ref()?;
    let requirements = parent.pkg.detected_deps.as_ref()?.requirements();
    requirements
        .into_iter()
        .find(|req| {
            let has = |build: &DetectedDeps| {
                req.capabilities()
                    .iter()
                    .all(|capability| build.provides.contains(capability))
            };
            has(new)
                && !provided.iter().any(|build| has(build))
                && !ZoiDependencyProvider::host_meets(req)
        })
        .map(|req| {
            let versions: Vec<&str> =
                req.symbol_versions.iter().map(String::as_str).collect();
            if versions.is_empty() {
                req.describe()
            } else {
                format!("{} ({})", req.describe(), versions.join(", "))
            }
        })
}

impl DependencyGraph {
    /// Creates a new, empty `DependencyGraph`.
    pub fn new() -> Self {
        Self::default()
    }

    /// What each package is installed after: its dependencies that are part
    /// of the graph.
    ///
    /// Packages can need each other. All of them are installed in the end,
    /// so one dependency of such a circle is left out here: a recommendation
    /// if there is one, else the one that leads back to where the circle is
    /// entered from the requested packages.
    #[must_use]
    pub fn install_order(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut order: BTreeMap<String, BTreeSet<String>> = self
            .nodes
            .keys()
            .map(|id| (id.clone(), BTreeSet::new()))
            .collect();
        let mut required: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut recommended: BTreeSet<(&str, &str)> = BTreeSet::new();
        for (from, children) in &self.adj {
            for to in children.iter().filter(|to| order.contains_key(*to)) {
                let edge = (from.clone(), to.clone());
                if order.contains_key(from) && self.recommended.contains(&edge)
                {
                    recommended.insert((from.as_str(), to.as_str()));
                } else {
                    required
                        .entry(from.as_str())
                        .or_default()
                        .insert(to.as_str());
                }
            }
        }

        let needs = |id: &str| {
            required.get(id).cloned().unwrap_or_default().into_iter()
        };
        // Depth first: a dependency on a package still open closes a circle.
        let mut open: HashMap<&str, bool> = HashMap::new();
        let ids: BTreeSet<&str> =
            self.nodes.keys().map(String::as_str).collect();
        for start in needs("$root").chain(ids) {
            if open.contains_key(start) {
                continue;
            }
            open.insert(start, true);
            let mut path = vec![(start, needs(start))];
            while let Some((id, rest)) = path.last_mut() {
                let id = *id;
                let Some(to) = rest.next() else {
                    open.insert(id, false);
                    path.pop();
                    continue;
                };
                let known = open.get(to).copied();
                if known == Some(true) {
                    continue;
                }
                if let Some(after) = order.get_mut(id) {
                    after.insert(to.to_string());
                }
                if known.is_none() {
                    open.insert(to, true);
                    path.push((to, needs(to)));
                }
            }
        }

        for (from, to) in recommended {
            let closes_a_circle = leads_to(to, from, |id| {
                order.get(id).into_iter().flatten().collect()
            });
            if !closes_a_circle && let Some(after) = order.get_mut(from) {
                after.insert(to.to_string());
            }
        }
        order
    }

    /// The packages grouped into installation stages, in
    /// [`Self::install_order`]: the packages of a stage only need those of
    /// earlier ones.
    #[must_use]
    pub fn toposort(&self) -> Vec<Vec<String>> {
        let order = self.install_order();
        let mut dependents: BTreeMap<&str, usize> =
            order.keys().map(|id| (id.as_str(), 0)).collect();
        for id in order.values().flatten() {
            if let Some(count) = dependents.get_mut(id.as_str()) {
                *count += 1;
            }
        }
        let mut stage: Vec<&str> = dependents
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut stages = Vec::new();
        while !stage.is_empty() {
            let mut next = Vec::new();
            for to in stage.iter().filter_map(|id| order.get(*id)).flatten() {
                if let Some(count) = dependents.get_mut(to.as_str()) {
                    *count -= 1;
                    if *count == 0 {
                        next.push(to.as_str());
                    }
                }
            }
            stages.push(stage.iter().map(|id| (*id).to_string()).collect());
            stage = next;
        }
        stages.reverse();
        stages
    }

    /// Whether the package `from` is or needs `to`, directly or through
    /// others.
    #[must_use]
    pub fn reaches<'a>(&'a self, from: &'a str, to: &str) -> bool {
        leads_to(from, to, |id| {
            self.adj.get(id).into_iter().flatten().collect()
        })
    }
}

/// Whether `from` is `to` or leads to it, where `next` lists what a package
/// leads to.
fn leads_to<'a>(
    from: &'a str,
    to: &str,
    next: impl Fn(&str) -> Vec<&'a String>
) -> bool {
    let mut seen = HashSet::from([from]);
    let mut open = vec![from];
    while let Some(id) = open.pop() {
        if id == to {
            return true;
        }
        for id in next(id) {
            if seen.insert(id.as_str()) {
                open.push(id);
            }
        }
    }
    false
}

/// The sources of the Zoi packages among the dependencies `deps`.
fn extract_zoi_dependencies(deps: &[String]) -> Vec<String> {
    let mut zoi_deps = Vec::new();

    for dep_str in deps {
        if let Ok(dep) = dependencies::parse_dependency_string(dep_str)
            && dep.manager == "zoi"
        {
            let mut source = dep.package.to_string();
            if let Some(version) = &dep.version_str {
                source.push('@');
                source.push_str(version);
            }
            zoi_deps.push(source);
        }
    }
    zoi_deps
}

/// The ID in a graph of the package `name` (with its sub-package `sub`) at
/// `version`, from `repo` of `registry`. It names the repository when `nodes`
/// has another one's package of the same name at the same version.
fn node_id(
    nodes: &HashMap<String, InstallNode>,
    registry: &str,
    repo: &str,
    name: &str,
    sub: Option<&str>,
    version: &str
) -> String {
    let id = match sub {
        Some(sub) => format!("{name}@{version}:{sub}"),
        None => format!("{name}@{version}")
    };
    let is_taken = nodes.get(&id).is_some_and(|other| {
        other.pkg.repo != repo || other.registry_handle != registry
    });
    if is_taken {
        format!("#{registry}@{repo}/{id}")
    } else {
        id
    }
}

/// Whether `node` is the package that zoi.lock names as the dependency
/// `request`. It has one version of each, so that need not be compared.
fn is_locked_dependency(
    node: &InstallNode,
    request: &resolve::PackageRequest
) -> bool {
    node.pkg.name.eq_ignore_ascii_case(&request.name)
        && node.sub_package == request.sub_package
        && request
            .repo
            .as_ref()
            .is_none_or(|repo| node.pkg.repo.eq_ignore_ascii_case(repo))
        && request.handle.as_ref().is_none_or(|handle| {
            node.registry_handle.eq_ignore_ascii_case(handle)
        })
}

/// Builds a dependency graph from a list of locked packages.
///
/// # Errors
///
/// Returns an error if any package in the lockfile cannot be resolved or if
/// there are issues parsing dependency strings.
pub fn build_graph_from_locked_packages(
    locked_packages: &[FrozenLockPackage],
    scope_override: Option<types::Scope>,
    quiet: bool,
    yes: bool
) -> Result<(DependencyGraph, Vec<String>)> {
    if !quiet {
        println!(":: Resolving dependencies from zoi.lock...");
    }

    let mut graph = DependencyGraph::new();
    let mut reverse_deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut pkg_id_to_locked_deps: HashMap<String, Vec<String>> =
        HashMap::new();
    let mut pkg_id_to_locked_deps_v2: HashMap<
        String,
        Option<types::DependenciesV2>
    > = HashMap::new();

    for locked in locked_packages {
        let mut request = resolve::parse_source_string(&locked.source)?;
        // A package moved since it was locked: its new ID says which
        // sub-package it is now.
        if let Some(moved) =
            resolve::resolve_source(&locked.source, scope_override, true, yes)?
                .moved_source(&request)
        {
            request = resolve::parse_source_string(&moved)?;
        }
        let (pkg, version_str, _, pkg_lua_path, handle, repo_type, git_sha) =
            resolve::resolve_package_and_version(
                &locked.source,
                scope_override,
                quiet,
                yes
            )?;

        // zoi.lock pins a build, not just a version: a registry that has
        // moved on to another revision cannot reproduce it.
        if !locked.revision.is_empty() && locked.revision != pkg.revision {
            return Err(anyhow!(
                "zoi.lock pins revision {} of '{}' {version_str}, but the \
                 registry has revision {}. Update the lockfile (install \
                 without --frozen) to move to it.",
                locked.revision,
                pkg.name,
                pkg.revision
            ));
        }

        let mut pkg = pkg;
        if let Some(scope) = scope_override {
            pkg.scope = scope;
        }
        // A sub-package can declare its own binaries and provides.
        pkg.apply_sub_package(request.sub_package.as_deref());

        let registry_handle =
            handle.unwrap_or_else(|| UNNAMED_REGISTRY.to_string());
        let pkg_id = node_id(
            &graph.nodes,
            &registry_handle,
            &pkg.repo,
            &pkg.name,
            request.sub_package.as_deref(),
            &version_str
        );

        // What was chosen for it, else what its recipe asks for at runtime:
        // build dependencies are installed by the build that needs them.
        let mut flattened_deps =
            extract_zoi_dependencies(&locked.resolved_dependencies);
        if flattened_deps.is_empty()
            && let Some(deps) = &locked.dependencies
        {
            flattened_deps = extract_zoi_dependencies(&deps.runtime);
        }

        pkg_id_to_locked_deps.insert(pkg_id.clone(), flattened_deps);
        pkg_id_to_locked_deps_v2
            .insert(pkg_id.clone(), locked.dependencies.clone());

        graph.nodes.insert(
            pkg_id.clone(),
            InstallNode {
                recommended: Vec::new(),
                description: pkg.description.clone(),
                repo_type: repo_type
                    .unwrap_or_else(|| "unofficial".to_string()),
                pkg,
                version: version_str,
                revision: locked.revision.clone(),
                sub_package: request.sub_package.clone(),
                reason: if locked.direct {
                    InstallReason::Direct
                } else {
                    InstallReason::Dependency {
                        parent: "unknown".to_string()
                    }
                },
                source: pkg_lua_path.to_string_lossy().to_string(),
                registry_handle,
                chosen_options: locked.chosen_options.clone(),
                chosen_optionals: locked.chosen_optionals.clone(),
                dependencies: Vec::new(),
                git_sha: locked.git_sha.clone().or(git_sha)
            }
        );
    }

    for pkg_id in graph.nodes.keys() {
        let mut children = HashSet::new();
        if let Some(locked_deps) = pkg_id_to_locked_deps.get(pkg_id) {
            for dep_pkg_source in locked_deps {
                let dep_req = resolve::parse_source_string(dep_pkg_source)?;
                for (dep_id, node) in &graph.nodes {
                    if dep_id != pkg_id
                        && is_locked_dependency(node, &dep_req)
                        && children.insert(dep_id.clone())
                    {
                        reverse_deps
                            .entry(dep_id.clone())
                            .or_default()
                            .push(pkg_id.clone());
                    }
                }
            }
        }
        graph.adj.insert(pkg_id.clone(), children);
    }

    let direct_ids: Vec<String> = graph
        .nodes
        .iter()
        .filter_map(|(pkg_id, node)| {
            let is_direct = matches!(node.reason, InstallReason::Direct)
                || !reverse_deps.contains_key(pkg_id);
            is_direct.then(|| pkg_id.clone())
        })
        .collect();

    graph
        .adj
        .insert("$root".to_string(), direct_ids.iter().cloned().collect());

    let direct_id_set: HashSet<String> = direct_ids.iter().cloned().collect();

    // The reason records a single parent for display, in the same
    // dependent-ID format (`#handle@repo/name[:sub]@version`) the normal
    // resolution path, uninstall and rollback use; every
    // parent gets its own dependent link at install time
    // (`installer::link_dependents`). The smallest ID is picked so the
    // choice does not depend on hash-map iteration order.
    let mut parent_map = HashMap::new();
    for (pkg_id, parents) in &reverse_deps {
        if direct_id_set.contains(pkg_id) {
            continue;
        }
        let parent_source = parents
            .iter()
            .filter_map(|parent_id| graph.nodes.get(parent_id))
            .map(|parent_node| {
                crate::installer::dependent_id(
                    &parent_node.registry_handle,
                    &parent_node.pkg.repo,
                    &parent_node.pkg.name,
                    parent_node.sub_package.as_deref(),
                    &parent_node.version
                )
            })
            .min();
        if let Some(parent_source) = parent_source {
            parent_map.insert(pkg_id.clone(), parent_source);
        }
    }

    let resolved_child_sources: HashMap<String, Vec<String>> = graph
        .adj
        .iter()
        .map(|(pkg_id, children)| {
            let deps = children
                .iter()
                .filter_map(|child| {
                    graph.nodes.get(child).map(|child_node| {
                        format!(
                            "zoi:{}",
                            zoi_resolver::local::package_source_string(
                                &child_node.registry_handle,
                                &child_node.pkg.repo,
                                &child_node.pkg.name,
                                child_node.sub_package.as_deref(),
                                &child_node.version,
                            )
                        )
                    })
                })
                .collect::<Vec<_>>();
            (pkg_id.clone(), deps)
        })
        .collect();

    for (pkg_id, node) in &mut graph.nodes {
        if direct_id_set.contains(pkg_id) {
            node.reason = InstallReason::Direct;
        } else if let Some(parent_source) =
            parent_map.get(pkg_key_as_str(pkg_id))
        {
            node.reason = InstallReason::Dependency {
                parent: parent_source.clone()
            };
        }

        let mut resolved_deps = resolved_child_sources
            .get(pkg_id)
            .cloned()
            .unwrap_or_default();

        if let Some(Some(deps_v2)) = pkg_id_to_locked_deps_v2.get(pkg_id) {
            for dep_str in &deps_v2.runtime {
                if let Ok(dep_req) =
                    dependencies::parse_dependency_string(dep_str)
                    && dep_req.manager != "zoi"
                {
                    resolved_deps.push(dep_str.clone());
                }
            }
        }
        node.dependencies = resolved_deps;
    }

    Ok((graph, Vec::new()))
}

/// Helper function to return a reference to a string.
fn pkg_key_as_str(s: &String) -> &String {
    s
}

/// Whether the version request `spec` (`1.2.0`, `1.2.0-2`, `1_1.2.0-2`)
/// asks for the solved `version`.
fn pin_names_version(spec: &str, version: &SemVersion) -> bool {
    let solved = version.to_string();
    if spec == solved {
        return true;
    }
    let (_, rest) = zoi_core::version::split_epoch(spec);
    zoi_core::version::split_revision(rest).0 == solved
}

/// Fails unless `pkg` has the sub-package `sub`.
///
/// # Errors
///
/// Returns an error naming the package's sub-packages when it has no `sub`,
/// or saying it is not a split package.
pub fn check_sub_package(pkg: &Package, sub: &str) -> Result<()> {
    match pkg.sub_packages.as_ref().filter(|subs| !subs.is_empty()) {
        Some(subs) if subs.iter().any(|s| s == sub) => Ok(()),
        Some(subs) => Err(Code::NotFound.mark(anyhow!(
            "'{}' has no sub-package '{sub}'. Its sub-packages are: {}.",
            pkg.name,
            subs.join(", ")
        ))),
        None => Err(Code::NotFound.mark(anyhow!(
            "'{}' is not a split package, so it has no sub-package '{sub}'.",
            pkg.name
        )))
    }
}

/// Fails unless the synced registries have the package `source`, with the
/// sub-package it names, if any.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, or has no such
/// sub-package.
pub fn check_published(source: &str) -> Result<()> {
    let (pkg, ..) =
        resolve::resolve_package_and_version(source, None, true, true)?;
    match resolve::parse_source_string(source)?.sub_package {
        Some(sub) => check_sub_package(&pkg, &sub),
        None => Ok(())
    }
}

/// For a split package requested without a sub-package, the `main_subs`
/// entries after the first (which the request itself stands for, see
/// `pubgrub::requested_sub_package`); empty for any other package.
fn other_main_subs(
    source: &str,
    scope: Option<types::Scope>,
    yes: bool
) -> Vec<String> {
    let Ok((pkg, ..)) =
        resolve::resolve_package_and_version(source, scope, true, yes)
    else {
        return Vec::new();
    };
    if pkg.sub_packages.as_ref().is_none_or(Vec::is_empty) {
        return Vec::new();
    }
    let first = pkg.effective_sub_package(None).map(str::to_string);
    let mut subs: Vec<String> = Vec::new();
    for sub in pkg.main_subs.iter().flatten() {
        if Some(sub) != first.as_ref() && !subs.contains(sub) {
            subs.push(sub.clone());
        }
    }
    subs
}

/// The graph node ID of the solved package `name` at `version`: the one
/// recorded when its node was built, else `name@version[:sub]`.
fn solved_node_id(
    node_ids: &HashMap<PkgName, String>,
    name: &PkgName,
    version: &SemVersion
) -> String {
    if let Some(id) = node_ids.get(name) {
        return id.clone();
    }
    if let Some(sub) = &name.sub_package {
        format!("{}@{}:{}", name.name, version, sub)
    } else {
        format!("{}@{}", name.name, version)
    }
}

/// The exact source of the Zoi dependency `source` when it names a package
/// that several match or that others only provide: such a dependency is met
/// by one of them (see [`resolve::Asked`]), where the same name typed by the
/// user could be an error. `others` are the dependencies installed with it.
/// `source` itself when it is exact or cannot be resolved, which the install
/// then reports.
#[must_use]
pub fn exact_dependency(
    source: &str,
    others: &[String],
    scope: Option<types::Scope>,
    yes: bool
) -> String {
    let with = resolve::requested_packages(others);
    let asked = resolve::Asked {
        dependency: true,
        with: &with
    };
    let Ok(request) = resolve::parse_source_string(source) else {
        return source.to_string();
    };
    let Ok(resolved) =
        resolve::resolve_source_for(source, asked, scope, true, yes)
    else {
        return source.to_string();
    };
    if let Some(choice) = &resolved.choice {
        choice.announce();
    }
    resolved
        .moved_source(&request)
        .unwrap_or_else(|| source.to_string())
}

/// Computes the complete dependency graph for a set of input sources.
///
/// This is the core "Resolution Engine" of Zoi. It:
/// - Maps each source string to a `PkgName` in the `PubGrub` solver.
/// - Uses the `PubGrub` SAT algorithm to find a set of versions that satisfy
///   all `SemVer` requirements and constraints.
/// - Handles backtracking and human-readable error reporting on failure.
/// - Returns a `DependencyGraph` containing all nodes (packages) and edges
///   (dependencies).
///
/// A package whose newest build is not published yet is in it at its last
/// published build when that fits, and one asked for at an older version at
/// that build (see [`crate::older`]). `update` tells that the packages asked
/// for are installed, and to be updated.
///
/// # Errors
///
/// Returns an error if dependency resolution fails, if any source strings are
/// invalid, or if version requirements cannot be satisfied.
pub fn resolve_dependency_graph(
    initial_sources: &[String],
    scope_override: Option<types::Scope>,
    update: bool,
    yes: bool,
    all_optional: bool,
    build_type: Option<&str>,
    quiet: bool,
    project_config: Option<zoi_project::config::ProjectConfig>
) -> Result<(DependencyGraph, Vec<String>)> {
    let reinstall = if update {
        crate::older::Reinstall::Requested
    } else {
        crate::older::Reinstall::Nothing
    };
    resolve_with(
        &Inputs {
            sources: initial_sources,
            scope: scope_override,
            yes,
            all_optional,
            build_type,
            quiet,
            project_config
        },
        &crate::older::Policy {
            reinstall,
            ..Default::default()
        }
    )
}

/// [`resolve_dependency_graph`] of `inputs`, with `policy` telling which
/// packages may be at an older build.
///
/// # Errors
///
/// Returns an error in the cases named there.
pub fn resolve_with(
    inputs: &Inputs<'_>,
    policy: &crate::older::Policy<'_>
) -> Result<(DependencyGraph, Vec<String>)> {
    match crate::resolution_case::wanted() {
        Some(file) => {
            crate::resolution_case::resolve_and_save(&file, inputs, policy)
        }
        None => resolve_now(inputs, policy)
    }
}

/// Does the work of [`resolve_with`].
///
/// # Errors
///
/// Returns an error in the cases named there.
pub(crate) fn resolve_now(
    inputs: &Inputs<'_>,
    policy: &crate::older::Policy<'_>
) -> Result<(DependencyGraph, Vec<String>)> {
    // The solver looks at what is installed for several reasons.
    let _kept = zoi_resolver::local::keep_manifests();
    let asked = crate::older::asked(inputs)?;
    let resolved = if asked.is_empty() {
        crate::older::settle(inputs.resolve(None)?, inputs, policy)
    } else {
        crate::older::resolve_asked(inputs, policy, asked)?
    };
    for (_, message) in &resolved.unknown {
        print_unknown(message);
    }
    Ok((resolved.graph, resolved.external))
}

/// Prints the warning `message` about a requirement no known package
/// provides.
fn print_unknown(message: &str) {
    eprintln!("{} {message}", "Warning:".yellow().bold());
}

/// What a resolution is asked for.
pub struct Inputs<'a> {
    /// The sources asked for.
    pub sources: &'a [String],
    /// The scope installed into, if not each package's own.
    pub scope: Option<types::Scope>,
    /// Whether to accept defaults without asking.
    pub yes: bool,
    /// Whether every optional dependency is included.
    pub all_optional: bool,
    /// The build type whose build dependencies are meant.
    pub build_type: Option<&'a str>,
    /// Whether to print less.
    pub quiet: bool,
    /// The project's `zoi.lua`; that of the current directory when `None`.
    pub project_config: Option<zoi_project::config::ProjectConfig>
}

/// What was picked in each `options` group, by package and group name.
pub(crate) type Choices = FxHashMap<(String, String), Vec<String>>;

/// A finished resolution.
pub(crate) struct Resolved {
    /// The packages.
    pub(crate) graph: DependencyGraph,
    /// The dependencies other package managers provide.
    pub(crate) external: Vec<String>,
    /// Requirements no known package provides, with the node of the package
    /// that has them.
    pub(crate) unknown: Vec<(Option<String>, String)>,
    /// What was picked in the `options` groups.
    pub(crate) choices: Choices,
    /// The registry, repository and name of the packages asked for at a
    /// version.
    pub(crate) exact: HashSet<(String, String, String)>
}

impl Inputs<'_> {
    /// Resolves it with what the registries of this thread have (see
    /// [`zoi_resolver::older`]). `again` has the choices of an earlier
    /// resolution, of which this one is another try: it asks and says
    /// nothing, and suggests no fixes.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be resolved.
    pub(crate) fn resolve(&self, again: Option<Choices>) -> Result<Resolved> {
        resolve_once(self, again)
    }
}

/// See [`Inputs::resolve`].
fn resolve_once(
    inputs: &Inputs<'_>,
    again: Option<Choices>
) -> Result<Resolved> {
    let &Inputs {
        sources: initial_sources,
        scope: scope_override,
        all_optional,
        build_type,
        ..
    } = inputs;
    let is_again = again.is_some();
    let quiet = inputs.quiet || is_again;
    let yes = inputs.yes || is_again;
    let project_config = inputs.project_config.clone();
    if !quiet {
        println!(":: Resolving dependencies...");
    }

    let mut non_zoi_deps = Vec::new();
    let mut root_deps = FxHashMap::default();
    // The version each requested package was asked for, as typed: the
    // solver works with versions alone, so a pinned build (`1.2.0-2`) is
    // resolved again from it once solved.
    let mut root_specs: HashMap<PkgName, String> = HashMap::new();

    // What was asked for, with the old IDs of moved packages replaced by
    // their new ones.
    let mut sources = initial_sources.to_vec();
    // A requested package goes first where another name asked for is only
    // provided by several.
    let requested = resolve::requested_packages(initial_sources);

    for source in &mut sources {
        let parse_result = dependencies::parse_dependency_string(source);
        if let Ok(dep) = parse_result
            && dep.manager != "zoi"
        {
            non_zoi_deps.push(source.clone());
            continue;
        }

        let mut request = resolve::parse_source_string(source)?;
        let resolved = resolve::resolve_source_for(
            source,
            resolve::Asked {
                dependency: false,
                with: &requested
            },
            scope_override,
            quiet,
            yes
        )?;
        if let Some(choice) = &resolved.choice
            && !is_again
        {
            choice.announce();
        }
        if let Some(moved) = resolved.moved_source(&request) {
            request = resolve::parse_source_string(&moved)?;
            *source = moved;
        }
        let source: &String = source;

        let named_sub = request.sub_package.clone().filter(|s| !s.is_empty());
        // Checked before solving, so the user gets the reason (no such
        // sub-package, a build the registry no longer has) instead of a
        // failure about some other version later.
        let (requested_pkg, ..) = resolve::resolve_package_and_version(
            source,
            scope_override,
            true,
            yes
        )?;
        if let Some(sub) = &named_sub {
            check_sub_package(&requested_pkg, sub)?;
        }
        let version_spec = request.version_spec.clone();
        let pkg_name = PkgName {
            name: request.name,
            sub_package: crate::pubgrub::requested_sub_package(
                source,
                request.sub_package,
                scope_override,
                yes
            ),
            repo: resolved.repo_name.unwrap_or_default(),
            registry: resolved
                .registry_handle
                .unwrap_or_else(|| UNNAMED_REGISTRY.to_string()),
            explicit_source: matches!(
                resolved.source_type,
                zoi_core::types::SourceType::LocalFile
                    | zoi_core::types::SourceType::Url
                    | zoi_core::types::SourceType::GitRepo(_)
            )
            .then(|| source.clone())
        };
        // A split package asked for without a sub-package installs every
        // sub-package its `main_subs` lists; the first is `pkg_name` itself.
        let extra_subs = if named_sub.is_none() {
            other_main_subs(source, scope_override, yes)
        } else {
            Vec::new()
        };

        let range = if request.version_spec.is_some() {
            let resolved_version = resolve::resolve_requested_version_spec(
                source,
                scope_override,
                true,
                true
            )?
            .ok_or_else(|| {
                anyhow!("version spec missing despite check for '{source}'")
            })?;
            crate::pubgrub::requirement_range_for(
                &resolved_version,
                requested_pkg.epoch
            )
            .map_err(|e| anyhow!("{source}: {e}"))?
        } else {
            Ranges::full()
        };

        for sub in extra_subs {
            let mut sub_name = pkg_name.clone();
            sub_name.sub_package = Some(sub);
            if let Some(spec) = &version_spec {
                root_specs.insert(sub_name.clone(), spec.clone());
            }
            root_deps.insert(sub_name, range.clone());
        }
        if let Some(spec) = version_spec {
            root_specs.insert(pkg_name.clone(), spec);
        }
        root_deps.insert(pkg_name, range);
    }

    let project_config =
        project_config.or_else(|| zoi_project::config::load().ok());

    let request = SolveRequest {
        root_sources: root_sources_of(&root_deps, &sources),
        root_deps,
        initial_sources: sources,
        scope: scope_override,
        quiet,
        yes,
        all_optional,
        project_config,
        build_type: build_type.map(std::string::ToString::to_string),
        is_again
    };
    let exact = root_specs
        .keys()
        .map(|name| {
            (name.registry.clone(), name.repo.clone(), name.name.clone())
        })
        .collect();

    let mut final_nodes: HashMap<String, InstallNode> = HashMap::new();
    let mut final_adj: HashMap<String, HashSet<String>> = HashMap::new();
    let mut recommended: HashSet<(String, String)> = HashSet::new();
    let mut auto: HashMap<(String, String), String> = HashMap::new();
    let mut ranges: HashMap<(String, String), Ranges<SemVersion>> =
        HashMap::new();

    let given = Relaxation {
        choices: again.unwrap_or_default(),
        ..Relaxation::default()
    };
    let mut choices = Choices::default();
    let provider = request.provider(&given, None)?;
    // Warnings about libraries no known package provides, with the node of
    // the package that needs them: printed once host-provided packages
    // are left out, for those that are installed only.
    let unknown_provider_warnings: Vec<(Option<String>, String)> =
        match solve(provider) {
            Ok((provider, solution)) => {
                let picked: Vec<(PkgName, SemVersion)> = solution
                    .iter()
                    .map(|(name, version)| (name.clone(), version.clone()))
                    .collect();
                provider.announce_provider_choices(&picked);
                choices.clone_from(&provider.option_choices.borrow());
                // The node ID of each solved package. It is built from the
                // resolved recipe (its real name and version), which for an
                // archive or a local recipe is not the name the request was
                // parsed into, so edges must be looked up here rather than
                // rebuilt from the solver's names.
                let mut node_ids: HashMap<PkgName, String> = HashMap::new();
                for (name, version) in solution.iter() {
                    if name.is_root() || name.is_virtual() {
                        continue;
                    }

                    let source =
                        name.explicit_source.clone().unwrap_or_else(|| {
                            match root_specs.get(name) {
                                Some(spec)
                                    if pin_names_version(spec, version) =>
                                {
                                    format!("{name}@{spec}")
                                }
                                _ => format!("{name}@{version}")
                            }
                        });
                    let (
                        pkg,
                        version_str,
                        _,
                        pkg_lua_path,
                        handle,
                        repo_type,
                        git_sha
                    ) = resolve::resolve_package_and_version(
                        &source,
                        scope_override,
                        quiet,
                        yes
                    )?;

                    let mut pkg = pkg;
                    if let Some(s) = scope_override {
                        pkg.scope = s;
                    }
                    // A sub-package can declare its own binaries and provides.
                    pkg.apply_sub_package(name.sub_package.as_deref());
                    // What its archive provides and needs, recorded in its
                    // manifest for later solves and ABI checks.
                    if pkg.detected_deps.is_none() {
                        pkg.detected_deps = provider
                            .detected_deps_for(name, &version.to_string());
                    }
                    // A local archive says itself.
                    if pkg.detected_deps.is_none()
                        && let Some(source) = &name.explicit_source
                    {
                        pkg.detected_deps =
                            crate::installer::archive_detected_deps(
                                std::path::Path::new(source),
                                name.sub_package.as_deref()
                            );
                    }

                    let pkg_id = node_id(
                        &final_nodes,
                        handle.as_deref().unwrap_or(UNNAMED_REGISTRY),
                        &pkg.repo,
                        &pkg.name,
                        name.sub_package.as_deref(),
                        &version_str
                    );

                    let cache_key = (name.clone(), version.clone());
                    let (chosen_options, chosen_optionals, all_req_deps) =
                        provider
                            .chosen_cache
                            .borrow()
                            .get(&cache_key)
                            .cloned()
                            .unwrap_or_default();

                    for dep_str in &all_req_deps {
                        if let Ok(dep_req) =
                            zoi_deps::parse_dependency_string(dep_str)
                            && dep_req.manager != "zoi"
                        {
                            non_zoi_deps.push(dep_str.clone());
                        }
                    }

                    let node = InstallNode {
                        recommended: Vec::new(),
                        description: pkg.description.clone(),
                        repo_type: repo_type
                            .unwrap_or_else(|| "unofficial".to_string()),
                        pkg: pkg.clone(),
                        version: version_str,
                        revision: pkg.revision.clone(),
                        sub_package: name.sub_package.clone(),
                        reason: InstallReason::Direct,
                        source: pkg_lua_path.to_string_lossy().to_string(),
                        registry_handle: handle
                            .unwrap_or_else(|| UNNAMED_REGISTRY.to_string()),
                        chosen_options,
                        chosen_optionals,
                        dependencies: all_req_deps,
                        git_sha
                    };
                    node_ids.insert(name.clone(), pkg_id.clone());
                    final_nodes.insert(pkg_id, node);
                }

                // Other managers' packages that the chosen alternatives of `or`
                // dependencies need, by the node that depends on them.
                let mut chosen_external: HashMap<String, Vec<String>> =
                    HashMap::new();
                for (name, version) in solution.iter() {
                    if name.is_virtual() {
                        continue;
                    }
                    let from_id = if name.is_root() {
                        "$root".to_string()
                    } else {
                        solved_node_id(&node_ids, name, version)
                    };

                    if let Ok(pubgrub::Dependencies::Available(deps)) =
                        provider.get_dependencies(name, version)
                    {
                        for (dep_name, range) in deps {
                            let weak = provider.is_weak(name, &dep_name);
                            let capability =
                                provider.auto_capability(name, &dep_name);
                            // A supplement hangs off the package it
                            // supplements, not the request.
                            let parent_id = if name.is_root() {
                                provider
                                    .supplement_parents
                                    .get(&dep_name)
                                    .cloned()
                                    .flatten()
                                    .and_then(|p| {
                                        solution.get(&p).map(|v| {
                                            solved_node_id(&node_ids, &p, v)
                                        })
                                    })
                                    .unwrap_or_else(|| from_id.clone())
                            } else {
                                from_id.clone()
                            };
                            let mut externals = Vec::new();
                            for (target, target_version, accepted) in
                                solved_targets(
                                    &provider,
                                    &solution,
                                    &dep_name,
                                    &range,
                                    &mut externals
                                )
                            {
                                let to_id = solved_node_id(
                                    &node_ids,
                                    &target,
                                    &target_version
                                );
                                if weak {
                                    recommended.insert((
                                        parent_id.clone(),
                                        to_id.clone()
                                    ));
                                } else if !name.is_root() {
                                    ranges
                                        .entry((
                                            parent_id.clone(),
                                            to_id.clone()
                                        ))
                                        .and_modify(|r| {
                                            *r = r.intersection(&accepted);
                                        })
                                        .or_insert(accepted);
                                }
                                if let Some(capability) = &capability {
                                    auto.insert(
                                        (parent_id.clone(), to_id.clone()),
                                        capability.clone()
                                    );
                                }
                                final_adj
                                    .entry(parent_id.clone())
                                    .or_default()
                                    .insert(to_id);
                            }
                            if !externals.is_empty() {
                                chosen_external
                                    .entry(from_id.clone())
                                    .or_default()
                                    .extend(externals);
                            }
                        }
                    }
                }
                for (node_id, externals) in chosen_external {
                    if let Some(node) = final_nodes.get_mut(&node_id) {
                        for dep in externals {
                            if !node.dependencies.contains(&dep) {
                                non_zoi_deps.push(dep.clone());
                                node.dependencies.push(dep);
                            }
                        }
                    }
                }
                let mut direct_ids = HashSet::new();
                if let Some(root_children) = final_adj.get("$root") {
                    direct_ids.clone_from(root_children);
                }

                // Every parent of a node is tracked, not just the first one
                // seen. The reason stores one of them (the smallest, so the
                // choice is deterministic) for display; each parent records its
                // own dependent link at install time
                // (`installer::link_dependents`).
                let mut parent_map: HashMap<String, BTreeSet<String>> =
                    HashMap::new();
                for (from, to_set) in &final_adj {
                    if from != "$root"
                        && let Some(parent_node) = final_nodes.get(from)
                    {
                        let parent_id = crate::installer::dependent_id(
                            &parent_node.registry_handle,
                            &parent_node.pkg.repo,
                            &parent_node.pkg.name,
                            parent_node.sub_package.as_deref(),
                            &parent_node.version
                        );
                        for to in to_set {
                            parent_map
                                .entry(to.clone())
                                .or_default()
                                .insert(parent_id.clone());
                        }
                    }
                }

                // Each with whether it is only recommended.
                let resolved_child_sources: HashMap<
                    String,
                    Vec<(String, bool)>
                > = final_adj
                    .iter()
                    .map(|(pkg_id, children)| {
                        let deps = children
                            .iter()
                            .filter_map(|child| {
                                let edge = (pkg_id.clone(), child.clone());
                                let weak = recommended.contains(&edge);
                                final_nodes.get(child).map(|child_node| {
                                    (
                                        format!(
                                    "zoi:{}",
                                    zoi_resolver::local::package_source_string(
                                        &child_node.registry_handle,
                                        &child_node.pkg.repo,
                                        &child_node.pkg.name,
                                        child_node.sub_package.as_deref(),
                                        &child_node.version,
                                    )
                                ),
                                        weak
                                    )
                                })
                            })
                            .collect::<Vec<_>>();
                        (pkg_id.clone(), deps)
                    })
                    .collect();

                for (pkg_id, node) in &mut final_nodes {
                    let child_sources = resolved_child_sources
                        .get(pkg_id)
                        .cloned()
                        .unwrap_or_default();

                    if direct_ids.contains(pkg_id) {
                        node.reason = InstallReason::Direct;
                    } else {
                        let parent_id = parent_map
                            .get(pkg_id)
                            .and_then(|parents| parents.iter().next().cloned())
                            .unwrap_or_else(|| "unknown".to_string());
                        node.reason =
                            InstallReason::Dependency { parent: parent_id };
                    }

                    node.recommended = node
                        .declared_dependencies()
                        .and_then(|deps| deps.runtime)
                        .map(|runtime| {
                            runtime
                                .resolve_recommends(node.sub_package.as_deref())
                        })
                        .unwrap_or_default();
                    node.recommended.extend(
                        child_sources
                            .iter()
                            .filter(|(_, weak)| *weak)
                            .map(|(source, _)| source.clone())
                    );
                    node.recommended.sort();
                    node.recommended.dedup();
                    let mut resolved_deps: Vec<String> = child_sources
                        .into_iter()
                        .map(|(source, _)| source)
                        .collect();
                    for dep_str in &node.dependencies {
                        if let Ok(dep_req) =
                            zoi_deps::parse_dependency_string(dep_str)
                            && dep_req.manager != "zoi"
                        {
                            resolved_deps.push(dep_str.clone());
                        }
                    }
                    node.dependencies = resolved_deps;
                }

                provider
                    .take_unknown_provider_warnings()
                    .into_iter()
                    .map(|(name, message)| {
                        (node_ids.get(&name).cloned(), message)
                    })
                    .collect()
            }
            Err(SolveFailure::Error(e)) => return Err(e),
            Err(SolveFailure::NoSolution(failure)) => {
                let (provider, tree) = *failure;
                let mut message = explain_failure(&provider, &tree);
                if is_again {
                    return Err(anyhow!("{message}"));
                }
                for (_, unknown) in provider.take_unknown_provider_warnings() {
                    print_unknown(&unknown);
                }
                let fixes = suggest_fixes(&request, &provider, &tree);
                if !fixes.is_empty() {
                    message.push_str("\n\nPossible solutions:");
                    for (i, (what, command)) in fixes.iter().enumerate() {
                        let _ = std::fmt::Write::write_fmt(
                            &mut message,
                            format_args!(
                                "\n  {}. {what}:\n       {command}",
                                i + 1
                            )
                        );
                    }
                }
                return Err(Code::Dependencies
                    .mark(anyhow!("Dependency resolution failed: {message}")));
            }
        };

    let mut graph = DependencyGraph {
        nodes: final_nodes,
        adj: final_adj,
        recommended,
        auto,
        ranges,
        ..DependencyGraph::default()
    };
    // Every install installs what this host needs: on a system other than
    // ZoiOS, ZoiOS-only dependencies the host provides (its C library) are
    // left out, and the libraries left that may be are installed privately.
    // Done here so that no caller (install, exec, shell, dev, build
    // dependencies, rollbacks) can install them by mistake.
    graph.host_provided = crate::compat::prune_host_provided(&mut graph);
    graph.private = crate::compat::mark_private(&mut graph);
    // A package the host provides is not installed: what it would need
    // does not matter here.
    let mut unknown = unknown_provider_warnings;
    unknown.retain(|(node, _)| {
        node.as_ref().is_none_or(|id| graph.nodes.contains_key(id))
    });
    Ok(Resolved {
        graph,
        external: non_zoi_deps,
        unknown,
        choices,
        exact
    })
}

/// How many times one resolution may solve again: after leaving out a
/// recommendation that made it fail, or because a condition or a
/// supplement changed with what the previous solve picked.
const MAX_SOLVE_ROUNDS: usize = 32;

/// The most alternative solves tried to find suggested fixes for a
/// failure, and the time they may take together.
const MAX_FIX_ATTEMPTS: usize = 8;

/// See [`MAX_FIX_ATTEMPTS`].
const FIX_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// What a resolution starts from: the requested packages and how to solve
/// for them. Kept so the failure can be solved again with a constraint
/// relaxed (see [`suggest_fixes`]).
struct SolveRequest {
    /// The requested packages and their version ranges.
    root_deps: FxHashMap<PkgName, Ranges<SemVersion>>,
    /// Each requested package with the source it was requested by.
    root_sources: Vec<(PkgName, String)>,
    /// The sources as given.
    initial_sources: Vec<String>,
    /// The scope installed into.
    scope: Option<types::Scope>,
    /// Whether to print less.
    quiet: bool,
    /// Whether to accept defaults without asking.
    yes: bool,
    /// Whether every optional dependency is included.
    all_optional: bool,
    /// The project's `zoi.lua`, if any.
    project_config: Option<zoi_project::config::ProjectConfig>,
    /// The build type whose build dependencies are meant.
    build_type: Option<String>,
    /// Whether this is another try, which asks and says nothing (see
    /// [`Inputs::resolve`]).
    is_again: bool
}

impl SolveRequest {
    /// A provider for this request with `relax` applied. A `deadline`
    /// marks a solve looking for fixes: it is silent and asks nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider cannot be created.
    fn provider(
        &self,
        relax: &Relaxation,
        deadline: Option<std::time::Instant>
    ) -> Result<ZoiDependencyProvider> {
        let mut root_deps = self.root_deps.clone();
        if let Some(name) = &relax.any_version
            && let Some(range) = root_deps.get_mut(name)
        {
            *range = Ranges::full();
        }
        if let Some(dropped) = &relax.drop_root {
            root_deps.retain(|name, _| {
                !(name.name == dropped.name
                    && name.repo == dropped.repo
                    && name.registry == dropped.registry
                    && name.explicit_source == dropped.explicit_source)
            });
        }
        let silent = deadline.is_some() || self.is_again;
        let mut provider = ZoiDependencyProvider::new(
            root_deps,
            self.initial_sources.clone(),
            self.scope,
            self.quiet || silent,
            self.yes || silent,
            self.all_optional && !relax.no_all_optional,
            self.project_config.clone(),
            self.build_type.clone()
        )?;
        provider.silent = silent;
        provider.notes_unknown = self.is_again;
        provider.deadline = deadline;
        if let Some(name) = &relax.unlock {
            provider.locks.retain(|lock| !lock.is_for(name));
        }
        provider
            .option_choices
            .borrow_mut()
            .clone_from(&relax.choices);
        if let Some((key, choice)) = &relax.choose {
            provider
                .option_choices
                .borrow_mut()
                .insert(key.clone(), vec![choice.clone()]);
        }
        Ok(provider)
    }
}

/// One constraint of a failed resolution relaxed, to see whether that
/// makes it solvable (see [`suggest_fixes`]).
#[derive(Debug, Clone, Default)]
struct Relaxation {
    /// Drop the lock on this package.
    unlock: Option<String>,
    /// Allow any version of this requested package.
    any_version: Option<PkgName>,
    /// Leave out this requested package.
    drop_root: Option<PkgName>,
    /// Do not include every optional dependency.
    no_all_optional: bool,
    /// The `options` group choices the failed solve made, kept so the
    /// solve asks nothing.
    choices: FxHashMap<(String, String), Vec<String>>,
    /// Pick this entry in this `options` group instead.
    choose: Option<((String, String), String)>
}

/// Why a solve failed.
enum SolveFailure {
    /// The requests conflict: the provider that found it, and the
    /// solver's derivation of the conflict.
    NoSolution(
        Box<(
            ZoiDependencyProvider,
            pubgrub::NoSolutionError<ZoiDependencyProvider>
        )>
    ),
    /// Something else went wrong (a dependency could not be read).
    Error(anyhow::Error)
}

/// The solved packages, by solver package.
type Solution = pubgrub::SelectedDependencies<PkgName, SemVersion>;

/// Pairs each requested package with the source that asked for it (a
/// split package's other `main_subs` with its own request).
fn root_sources_of(
    root_deps: &FxHashMap<PkgName, Ranges<SemVersion>>,
    initial_sources: &[String]
) -> Vec<(PkgName, String)> {
    let mut out: Vec<(PkgName, String)> = Vec::new();
    for name in root_deps.keys() {
        let source = initial_sources.iter().find(|source| {
            name.explicit_source.as_deref() == Some(source.as_str())
                || resolve::parse_source_string(source)
                    .is_ok_and(|req| req.name == name.name)
        });
        if let Some(source) = source
            && !out.iter().any(|(_, s)| s == source)
        {
            out.push((name.clone(), source.clone()));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// The solver's root package.
fn root_package() -> PkgName {
    PkgName {
        name: "$root".to_string(),
        sub_package: None,
        repo: String::new(),
        registry: String::new(),
        explicit_source: None
    }
}

/// Reads a solver error other than a conflict, with its causes: "Retrieving
/// dependencies of X failed" alone does not say which dependency, or why.
/// It has [`Code::Dependencies`] when they cannot be satisfied, not when that
/// could not be found out.
fn solver_error(
    e: &pubgrub::PubGrubError<ZoiDependencyProvider>
) -> anyhow::Error {
    let mark = |error| match e {
        pubgrub::PubGrubError::ErrorRetrievingDependencies {
            source: ZoiSolverError::Dependency(_) | ZoiSolverError::Version(_),
            ..
        } => Code::Dependencies.mark(error),
        _ => error
    };
    let error_msg = format!("{e:?}");
    if error_msg.contains("DependencyProviderError") {
        return mark(anyhow!("Dependency resolution failed: {error_msg}"));
    }
    let mut message = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        let _ =
            std::fmt::Write::write_fmt(&mut message, format_args!(": {cause}"));
        source = cause.source();
    }
    mark(anyhow!("Dependency resolution failed: {message}"))
}

/// The recommended (weak) edges a conflict's derivation goes through.
fn weak_edges_in(
    provider: &ZoiDependencyProvider,
    tree: &pubgrub::NoSolutionError<ZoiDependencyProvider>,
    out: &mut Vec<(PkgName, PkgName)>
) {
    match tree {
        pubgrub::DerivationTree::External(
            pubgrub::External::FromDependencyOf(parent, _, dep, _)
        ) => {
            let edge = (parent.clone(), dep.clone());
            if provider.is_weak(parent, dep) && !out.contains(&edge) {
                out.push(edge);
            }
        }
        pubgrub::DerivationTree::External(_) => {}
        pubgrub::DerivationTree::Derived(derived) => {
            weak_edges_in(provider, &derived.cause1, out);
            weak_edges_in(provider, &derived.cause2, out);
        }
    }
}

/// Solves `provider`'s request. A conflict that goes through a
/// recommendation leaves it out and solves again; a solution that makes a
/// condition (`if`/`unless`) come out differently, or that a registry
/// package supplements, is solved again with that taken into account.
///
/// # Errors
///
/// Returns the conflict, or the error that stopped the solver.
fn solve(
    mut provider: ZoiDependencyProvider
) -> Result<(ZoiDependencyProvider, Solution), SolveFailure> {
    let mut rounds = 0;
    // The dependency that could not be resolved, while solving around it.
    let mut unresolvable: Option<anyhow::Error> = None;
    loop {
        rounds += 1;
        let result = pubgrub_resolve::<ZoiDependencyProvider>(
            &provider,
            root_package(),
            SemVersion::new(0, "0.0.0")
        );
        match result {
            Ok(solution) => {
                if rounds < MAX_SOLVE_ROUNDS {
                    let picked: Vec<(PkgName, SemVersion)> = solution
                        .iter()
                        .map(|(name, version)| (name.clone(), version.clone()))
                        .collect();
                    if provider.update_provider_choices(&picked) {
                        provider.reset_solve();
                        continue;
                    }
                    let names: Vec<PkgName> = solution
                        .iter()
                        .map(|(name, _)| name)
                        .filter(|n| !n.is_root())
                        .cloned()
                        .collect();
                    let changed = provider.update_conditions(&names);
                    let added = provider.add_supplements(&names);
                    if changed || added {
                        provider.reset_solve();
                        continue;
                    }
                }
                return Ok((provider, solution));
            }
            Err(pubgrub::PubGrubError::NoSolution(tree)) => {
                let mut weak = Vec::new();
                weak_edges_in(&provider, &tree, &mut weak);
                if weak.is_empty() || rounds >= MAX_SOLVE_ROUNDS {
                    // Nothing goes around it: it is what has to be fixed.
                    if let Some(e) = unresolvable {
                        return Err(SolveFailure::Error(e));
                    }
                    return Err(SolveFailure::NoSolution(Box::new((
                        provider, tree
                    ))));
                }
                for (parent, dep) in weak {
                    if parent.is_root() {
                        provider.root_deps.remove(&dep);
                        provider.supplement_parents.remove(&dep);
                    }
                    if !provider.silent {
                        eprintln!(
                            "{} Leaving out {dep}, recommended by {parent}: \
                             it cannot be installed with the rest.",
                            "::".yellow()
                        );
                    }
                    provider.dropped_weak.insert((parent, dep));
                }
                provider.reset_solve();
            }
            Err(e) => {
                let is_dependency = matches!(
                    &e,
                    pubgrub::PubGrubError::ErrorRetrievingDependencies {
                        source: ZoiSolverError::Dependency(_)
                            | ZoiSolverError::LookUp(_),
                        ..
                    }
                );
                if is_dependency
                    && !provider.skip_unresolvable
                    && provider.has_choices()
                {
                    unresolvable = Some(solver_error(&e));
                    provider.skip_unresolvable = true;
                    provider.reset_solve();
                    continue;
                }
                return Err(SolveFailure::Error(solver_error(&e)));
            }
        }
    }
}

/// The packages the solved dependency `dep`, needed in `range`, stands for,
/// with their versions and the versions accepted of each: itself, or for an
/// `or` dependency what its chosen alternative needs (whose other managers'
/// packages are added to `externals`).
fn solved_targets(
    provider: &ZoiDependencyProvider,
    solution: &Solution,
    dep: &PkgName,
    range: &Ranges<SemVersion>,
    externals: &mut Vec<String>
) -> Vec<(PkgName, SemVersion, Ranges<SemVersion>)> {
    let Some(version) = solution.get(dep) else {
        return Vec::new();
    };
    if !dep.is_virtual() {
        return vec![(dep.clone(), version.clone(), range.clone())];
    }
    let Some(alternative) = provider.alternative(dep, version) else {
        return Vec::new();
    };
    externals.extend(alternative.external.iter().cloned());
    let mut out = Vec::new();
    for (name, range) in &alternative.deps {
        out.extend(solved_targets(provider, solution, name, range, externals));
    }
    out
}

/// The solver's explanation of a conflict, with the locks (`zoi pin`)
/// that took versions away from packages in it.
fn explain_failure(
    provider: &ZoiDependencyProvider,
    tree: &pubgrub::NoSolutionError<ZoiDependencyProvider>
) -> String {
    let mut message = crate::explain::conflict(tree);
    let hits = provider.lock_hits.borrow();
    let mut notes: Vec<String> = tree
        .packages()
        .into_iter()
        .filter_map(|name| hits.get(name))
        .map(|lock| {
            format!(
                "{} is {} by `zoi pin` (`{}` removes the lock).",
                lock.source,
                lock.describe(),
                lock.unpin_command()
            )
        })
        .collect();
    notes.sort();
    notes.dedup();
    for note in notes {
        message.push('\n');
        message.push_str(&note);
    }
    message
}

/// The command the user ran, as words, when it can be told: this process's
/// arguments, if it is Zoi and every requested source is one of them.
/// Otherwise `zoi install` with the sources.
fn original_command(request: &SolveRequest) -> Vec<String> {
    let args: Vec<String> = std::env::args().collect();
    let is_zoi = args.first().is_some_and(|arg0| {
        std::path::Path::new(arg0)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("zoi"))
    });
    if is_zoi
        && request
            .initial_sources
            .iter()
            .all(|source| args.iter().skip(1).any(|a| a == source))
    {
        let mut words = vec!["zoi".to_string()];
        words.extend(args.into_iter().skip(1));
        return words;
    }
    let mut words = vec!["zoi".to_string(), "install".to_string()];
    words.extend(request.initial_sources.iter().cloned());
    if request.all_optional {
        words.push("--all-optional".to_string());
    }
    words
}

/// `words` as a shell command line.
fn command_line(words: &[String]) -> String {
    words
        .iter()
        .map(|w| zoi_core::utils::shell_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `source` without the version it asks for (`foo@>=2` -> `foo`).
fn source_without_version(source: &str) -> String {
    match resolve::parse_source_string(source)
        .ok()
        .and_then(|req| req.version_spec)
    {
        Some(spec) => source
            .strip_suffix(&format!("@{spec}"))
            .unwrap_or(source)
            .to_string(),
        None => source.to_string()
    }
}

/// A fix to try, with how to describe it.
struct Candidate {
    /// The constraint relaxed.
    relax: Relaxation,
    /// What it does, for people.
    what: String
}

/// The constraints of a failed resolution worth relaxing: the locks,
/// requested versions and requested packages the conflict involves, all
/// optional dependencies, and each other entry of the single-choice
/// `options` groups asked about.
fn fix_candidates(
    request: &SolveRequest,
    failed: &ZoiDependencyProvider,
    involved: &FxHashSet<PkgName>
) -> Vec<Candidate> {
    let choices = failed.option_choices.borrow().clone();
    let base = Relaxation {
        choices: choices.clone(),
        ..Relaxation::default()
    };
    let mut out = Vec::new();

    let mut locks: Vec<(PkgName, zoi_core::pin::PinnedPackage)> = failed
        .lock_hits
        .borrow()
        .iter()
        .filter(|(name, _)| involved.contains(*name))
        .map(|(name, lock)| (name.clone(), lock.clone()))
        .collect();
    locks.sort_by(|a, b| a.1.source.cmp(&b.1.source));
    locks.dedup_by(|a, b| a.1.source == b.1.source);
    for (_, lock) in locks {
        out.push(Candidate {
            what: format!(
                "remove the lock on {} ({})",
                lock.source,
                lock.describe()
            ),
            relax: Relaxation {
                unlock: Some(lock.source.clone()),
                ..base.clone()
            }
        });
    }

    for (name, _) in &request.root_sources {
        let restricted = request
            .root_deps
            .get(name)
            .is_some_and(|range| *range != Ranges::full());
        if restricted && involved.contains(name) {
            out.push(Candidate {
                what: format!("install another version of {}", name.name),
                relax: Relaxation {
                    any_version: Some(name.clone()),
                    ..base.clone()
                }
            });
        }
    }

    if request.all_optional {
        out.push(Candidate {
            what: "leave out the optional dependencies".to_string(),
            relax: Relaxation {
                no_all_optional: true,
                ..base.clone()
            }
        });
    }

    let mut groups: Vec<((String, String), (bool, Vec<String>))> = failed
        .option_groups
        .borrow()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    groups.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, (all, entries)) in groups {
        if all {
            continue;
        }
        let picked = choices.get(&key).cloned().unwrap_or_default();
        for entry in entries.iter().filter(|e| !picked.contains(e)) {
            out.push(Candidate {
                what: format!(
                    "choose {} for {}'s '{}' option",
                    choice_label(entry),
                    key.0,
                    key.1
                ),
                relax: Relaxation {
                    choose: Some((key.clone(), entry.clone())),
                    ..base.clone()
                }
            });
        }
    }

    if request.root_sources.len() > 1 {
        for (name, source) in &request.root_sources {
            if involved.contains(name) {
                out.push(Candidate {
                    what: format!("skip {source}"),
                    relax: Relaxation {
                        drop_root: Some(name.clone()),
                        ..base.clone()
                    }
                });
            }
        }
    }
    out
}

/// How `--choose` names an `options` entry: its package as written
/// (`@core/foo`), or the entry itself for another manager.
fn choice_label(entry: &str) -> String {
    match dependencies::parse_dependency_string(entry) {
        Ok(dep) if dep.manager == "zoi" => dep.package.to_string(),
        Ok(dep) => format!("{}:{}", dep.manager, dep.package),
        Err(_) => entry.to_string()
    }
}

/// The command that applies `relax` to the request, given the solution it
/// led to.
fn fix_command(
    request: &SolveRequest,
    relax: &Relaxation,
    solution: &Solution
) -> String {
    let mut words = original_command(request);
    if let Some(name) = &relax.any_version
        && let Some((_, source)) =
            request.root_sources.iter().find(|(n, _)| n == name)
        && let Some(version) = solution.get(name)
    {
        let replacement =
            format!("{}@{version}", source_without_version(source));
        for word in &mut words {
            if word == source {
                word.clone_from(&replacement);
            }
        }
    }
    if let Some(name) = &relax.drop_root
        && let Some((_, source)) =
            request.root_sources.iter().find(|(n, _)| n == name)
    {
        words.retain(|w| w != source);
    }
    if relax.no_all_optional {
        words.retain(|w| w != "--all-optional");
    }
    if let Some((_, entry)) = &relax.choose {
        words.push("--choose".to_string());
        words.push(choice_label(entry));
    }
    let line = command_line(&words);
    match &relax.unlock {
        Some(name) => {
            format!(
                "zoi unpin {} && {line}",
                zoi_core::utils::shell_quote(name)
            )
        }
        None => line
    }
}

/// Fixes for a failed resolution, like zypper's and libsolv's solutions:
/// each constraint the conflict involves is relaxed in turn (see
/// [`fix_candidates`]), and those that make the request solvable are
/// returned, each with what it does and the command that applies it. At
/// most [`MAX_FIX_ATTEMPTS`] solves are tried, within [`FIX_TIME_LIMIT`].
fn suggest_fixes(
    request: &SolveRequest,
    failed: &ZoiDependencyProvider,
    tree: &pubgrub::NoSolutionError<ZoiDependencyProvider>
) -> Vec<(String, String)> {
    let involved: FxHashSet<PkgName> =
        tree.packages().into_iter().cloned().collect();
    let deadline = std::time::Instant::now() + FIX_TIME_LIMIT;
    let mut fixes = Vec::new();
    for candidate in fix_candidates(request, failed, &involved)
        .into_iter()
        .take(MAX_FIX_ATTEMPTS)
    {
        if std::time::Instant::now() > deadline {
            break;
        }
        let Ok(provider) = request.provider(&candidate.relax, Some(deadline))
        else {
            continue;
        };
        if let Ok((_, solution)) = solve(provider) {
            let command = fix_command(request, &candidate.relax, &solution);
            fixes.push((candidate.what, command));
        }
    }
    fixes
}
