//! Undoing the operations of a transaction.
//!
//! Everything is worked out ([`plan`]) and fetched ([`fetch`]) first: a
//! package comes back from the store, or from an archive that was resolved,
//! downloaded and verified. Only when every package can come back is anything
//! changed ([`Step::run`]), and an old build is installed over the new one, as
//! an upgrade is, so a package the system needs is never gone in between.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use zoi_core::types;
use zoi_install::installer::{self, PreparedNode};
use zoi_install::plan::{InstallAction, archive_is_here, create_install_plan};
use zoi_install::resolver::{InstallNode, resolve_dependency_graph};
use zoi_install::stale_files::remove_dropped_after_install;
use zoi_install::{prebuilt, split};
use zoi_resolver::{local, resolve};
use zoi_uninstall as uninstall;

use crate::{
    PackageKey, dependency_key, dependency_matches, manifest_key,
    manifest_label
};

/// How one operation is undone.
pub(crate) enum Step<'a> {
    /// The transaction installed this package: it is removed.
    Remove(&'a types::InstallManifest),
    /// This build is installed already; its install reason and links are
    /// set back.
    Keep {
        /// The build to have.
        old: &'a types::InstallManifest,
        /// The same build, as installed.
        build: Box<types::InstallManifest>,
        /// The newer build, or the sub-packages it was split into, of which
        /// something can be left: an undo that was interrupted put this
        /// build back.
        pieces: Vec<types::InstallManifest>
    },
    /// This build is in the store: it is activated.
    Activate {
        /// The build to restore.
        old: &'a types::InstallManifest,
        /// The build it replaces, if one is installed.
        current: Option<Box<types::InstallManifest>>,
        /// The sub-packages it was split into, which it replaces.
        pieces: Vec<types::InstallManifest>
    },
    /// This build is installed again from its archive.
    Reinstall {
        /// The build to restore.
        old: &'a types::InstallManifest,
        /// The build it replaces, if one is installed.
        current: Option<Box<types::InstallManifest>>,
        /// The sub-packages it was split into, which it replaces.
        pieces: Vec<types::InstallManifest>,
        /// What to install, dependencies first: the build itself, and
        /// dependencies of it that are missing.
        builds: Vec<Build>
    }
}

/// A build an undo installs.
pub(crate) struct Build {
    /// The build.
    node: InstallNode,
    /// Where it comes from.
    action: InstallAction,
    /// Its verified archive, once it was fetched.
    prepared: Option<PreparedNode>
}

impl Build {
    /// Downloads and verifies its archive, or builds it.
    ///
    /// # Errors
    ///
    /// Returns an error if that fails. Offline nothing is built.
    fn fetch(&mut self) -> Result<()> {
        if zoi_core::offline::is_offline()
            && matches!(self.action, InstallAction::BuildAndInstall)
        {
            return Err(anyhow!(
                "{} would have to be built from source, which is not done \
                 offline",
                self.node.pkg.name
            ));
        }
        let prepared = installer::prepare_node(
            &self.node,
            &self.action,
            None,
            None,
            false,
            false
        )
        .with_context(|| {
            format!("{} could not be fetched", self.node.pkg.name)
        })?;
        self.prepared = Some(prepared);
        Ok(())
    }

    /// Where it comes from, for messages.
    fn origin(&self) -> &'static str {
        match &self.action {
            InstallAction::DownloadAndInstall(details)
                if !archive_is_here(details) =>
            {
                "an archive that is downloaded"
            }
            InstallAction::BuildAndInstall => "its source, which is built",
            _ => "an archive that is here"
        }
    }
}

/// Works out how to undo `operations`, in this order. Nothing is downloaded,
/// and nothing installed is changed.
///
/// # Errors
///
/// Returns an error naming every package that cannot be restored.
pub(crate) fn plan<'a>(
    operations: &[&'a types::TransactionOperation]
) -> Result<Vec<Step<'a>>> {
    // What the undo itself puts back need not be brought in as a missing
    // dependency of something else.
    let restored: Vec<PackageKey> = operations
        .iter()
        .filter_map(|op| match op {
            types::TransactionOperation::Install { .. } => None,
            types::TransactionOperation::Uninstall { manifest } => {
                Some(manifest_key(manifest))
            }
            types::TransactionOperation::Upgrade { old_manifest, .. } => {
                Some(manifest_key(old_manifest))
            }
        })
        .collect();
    let mut steps = Vec::new();
    let mut problems = Vec::new();
    let mut found = HashSet::new();
    // What the steps so far put back, for a package the transaction changed
    // twice.
    let mut put_back: Vec<&types::InstallManifest> = Vec::new();
    // The packages in one piece that come back.
    let wholes: Vec<&types::InstallManifest> = operations
        .iter()
        .filter_map(|operation| match operation {
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } if split::is_piece_of_installed(new_manifest, old_manifest) => {
                Some(&**old_manifest)
            }
            _ => None
        })
        .collect();
    for operation in operations {
        let mut pieces = Vec::new();
        let old = match operation {
            types::TransactionOperation::Install { manifest } => {
                // It is cleared away with the other pieces.
                let is_piece = wholes
                    .iter()
                    .any(|whole| split::is_piece_of_installed(manifest, whole));
                if !is_piece {
                    steps.push(Step::Remove(manifest));
                }
                continue;
            }
            types::TransactionOperation::Uninstall { manifest } => manifest,
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                // The package was split. In one piece it takes the place of
                // all its sub-packages at once, which are cleared away after
                // that (see [`finish`]): what they have in common with it is
                // never gone.
                if split::is_piece_of_installed(new_manifest, old_manifest) {
                    let is_back = put_back.iter().any(|build| {
                        uninstall::plan::same_package(build, old_manifest)
                    });
                    if is_back {
                        continue;
                    }
                    pieces = installed_pieces(old_manifest)?;
                }
                old_manifest
            }
        };
        // Looked up now, not when the step runs: once a sub-package of a
        // split package is back, the old builds of the others in the store
        // look installed.
        let current = put_back
            .iter()
            .rev()
            .find(|build| uninstall::plan::same_package(build, old))
            .map(|build| (*build).clone())
            .or_else(|| uninstall::installed_build(old));
        // The build that took its place, when that is from another registry:
        // it has a record of its own, which goes after `old` is back.
        let other = match operation {
            types::TransactionOperation::Upgrade { new_manifest, .. }
                if local::is_from_another_registry(new_manifest, old) =>
            {
                Some(new_manifest)
            }
            _ => None
        };
        // A removal that was interrupted can have left some of the package,
        // and so has the other build.
        let removed =
            matches!(operation, types::TransactionOperation::Uninstall { .. });
        let damaged = (removed || other.is_some())
            && !put_back
                .iter()
                .any(|b| uninstall::plan::same_package(b, old))
            && !is_intact(old);
        match restore(old, current, damaged, &restored, &mut found) {
            Ok(mut step) => {
                if matches!(step, Step::Keep { .. }) {
                    pieces = pieces_of(operations, old);
                    // An undo that was interrupted put it back, and did not
                    // get to clearing the newer build away.
                    if let types::TransactionOperation::Upgrade {
                        new_manifest,
                        ..
                    } = operation
                        && uninstall::plan::same_package(new_manifest, old)
                        && !uninstall::same_build(new_manifest, old)
                    {
                        pieces.push((**new_manifest).clone());
                    }
                }
                step.set_pieces(pieces);
                put_back.push(old);
                steps.push(step);
                steps.extend(other.map(|other| Step::Remove(other)));
            }
            Err(e) => {
                // Once for a package that was split into several.
                let line = problem(old, &e);
                if !problems.contains(&line) {
                    problems.push(line);
                }
            }
        }
    }
    if problems.is_empty() {
        return Ok(steps);
    }
    Err(cannot_undo(&problems))
}

/// The installed sub-packages of the package that `whole` is a build of in
/// one piece.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn installed_pieces(
    whole: &types::InstallManifest
) -> Result<Vec<types::InstallManifest>> {
    let mut installed = local::get_installed_manifests_in_scope(whole.scope)?;
    installed.retain(|m| split::is_piece_of_installed(m, whole));
    Ok(installed)
}

/// The sub-packages that `operations` replaced the package `whole` with. They
/// do not count as installed once it is back in one piece.
fn pieces_of(
    operations: &[&types::TransactionOperation],
    whole: &types::InstallManifest
) -> Vec<types::InstallManifest> {
    operations
        .iter()
        .filter_map(|operation| match operation {
            types::TransactionOperation::Install {
                manifest: new_manifest
            }
            | types::TransactionOperation::Upgrade { new_manifest, .. } => {
                Some(&**new_manifest)
            }
            types::TransactionOperation::Uninstall { .. } => None
        })
        .filter(|new| split::is_piece_of_installed(new, whole))
        .cloned()
        .collect()
}

/// Why `old` cannot be put back, as a line of [`cannot_undo`].
fn problem(old: &types::InstallManifest, error: &anyhow::Error) -> String {
    format!("{} {}: {error:#}", manifest_label(old), old.store_version())
}

/// Builds a transaction replaced or removed cannot come back, so nothing was
/// undone. Says which.
#[derive(Debug)]
pub struct CannotUndo(String);

impl std::fmt::Display for CannotUndo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CannotUndo {}

/// The error that names every package that cannot be put back.
fn cannot_undo(problems: &[String]) -> anyhow::Error {
    let mut lines =
        vec!["These packages cannot be put back, so nothing was undone:"];
    lines.extend(problems.iter().map(String::as_str));
    CannotUndo(lines.join("\n  - ")).into()
}

/// Fetches and verifies every archive `steps` need, so that they can run.
///
/// # Errors
///
/// Returns an error naming every package whose archive cannot be fetched.
pub(crate) fn fetch(steps: &mut [Step<'_>]) -> Result<()> {
    let mut problems = Vec::new();
    for step in &mut *steps {
        let Step::Reinstall { old, builds, .. } = step else {
            continue;
        };
        println!(
            "Fetching {} {}...",
            manifest_label(old),
            old.store_version()
        );
        if let Err(e) = builds.iter_mut().try_for_each(Build::fetch) {
            problems.push(problem(old, &e));
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    for step in &*steps {
        if let Step::Reinstall { builds, .. } = step {
            for prepared in builds
                .iter()
                .filter_map(|build| build.prepared.as_ref())
                .filter(|prepared| prepared.is_build)
            {
                prebuilt::remove_built_archive(&prepared.archive_path);
            }
        }
    }
    Err(cannot_undo(&problems))
}

/// How the build `old` comes back, with `current` installed. `damaged` when
/// some of its files are gone, so that it has to be installed again.
///
/// # Errors
///
/// Returns an error if it is neither installed nor in the store, and no
/// archive of it is found.
fn restore<'a>(
    old: &'a types::InstallManifest,
    current: Option<types::InstallManifest>,
    damaged: bool,
    restored: &[PackageKey],
    found: &mut HashSet<String>
) -> Result<Step<'a>> {
    let current = current.map(Box::new);
    let current = match current {
        Some(build) if uninstall::same_build(&build, old) => {
            if !damaged {
                return Ok(Step::Keep {
                    old,
                    build,
                    pieces: Vec::new()
                });
            }
            None
        }
        other => other
    };
    // Activating a version writes to the store. With another version
    // installed the uninstall does that, as root when needed.
    let can_activate = current.is_some()
        || !zoi_core::utils::system_scope_needs_escalation(old.scope);
    if can_activate && is_stored(old) {
        return Ok(Step::Activate {
            old,
            current,
            pieces: Vec::new()
        });
    }
    let builds = find_builds(old, restored, found)?;
    Ok(Step::Reinstall {
        old,
        current,
        pieces: Vec::new(),
        builds
    })
}

/// Whether every file of the build `manifest` describes is there.
#[must_use]
pub fn is_intact(manifest: &types::InstallManifest) -> bool {
    missing_files(manifest) == Some(0)
}

/// How many files of the build `manifest` describes are gone, or `None` when
/// its manifest is not in the store.
#[must_use]
pub fn missing_files(manifest: &types::InstallManifest) -> Option<usize> {
    let version_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .ok()?;
    local::find_store_manifest(&version_dir, manifest.sub_package.as_deref())?;
    let is_gone = |file: &String| {
        zoi_core::utils::expand_placeholders(file, &version_dir, manifest.scope)
            .map_or(true, |path| {
                // One this user may not look at is not gone.
                std::fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            })
    };
    Some(
        manifest
            .installed_files
            .iter()
            .filter(|f| is_gone(f))
            .count()
    )
}

/// Whether the store holds all of the build `manifest` describes. It keeps
/// no copy of files outside it, which another version replaced: those come
/// from its archive.
fn is_stored(manifest: &types::InstallManifest) -> bool {
    uninstall::files_outside_store(manifest).is_empty()
        && is_intact(manifest)
        && local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        )
        .is_ok_and(|dir| {
            local::find_store_manifest(&dir, manifest.sub_package.as_deref())
                .is_some_and(|path| local::read_store_manifest(&path).is_ok())
        })
}

/// Resolves exactly the build `old` describes, with the dependencies it had
/// that are not installed now. `found` holds the dependencies earlier steps
/// already install.
///
/// # Errors
///
/// Returns an error if the registry and the archive cache do not have this
/// build.
fn find_builds(
    old: &types::InstallManifest,
    restored: &[PackageKey],
    found: &mut HashSet<String>
) -> Result<Vec<Build>> {
    // The full version: another revision is another build.
    let source = local::package_source_string(
        &old.registry_handle,
        &old.repo,
        &old.name,
        old.sub_package.as_deref(),
        &old.store_version()
    );
    let resolve = |sources: &[String]| {
        resolve_dependency_graph(
            sources,
            Some(old.scope),
            true,
            true,
            false,
            None,
            true,
            None
        )
        .map(|(graph, _)| graph)
    };
    // The build as it was: the options chosen then, not today's defaults.
    let had: Vec<PackageKey> = old
        .installed_dependencies
        .iter()
        .filter_map(|dep| dependency_key(dep))
        .collect();
    let mut graph = resolve(std::slice::from_ref(&source))?;
    let chosen = missing_choices(old, &graph.nodes, restored)?;
    if !chosen.is_empty() {
        let with = |chosen: &mut dyn Iterator<Item = String>| -> Vec<String> {
            std::iter::once(source.clone()).chain(chosen).collect()
        };
        // At the version it had, else at one there is now.
        graph = resolve(&with(&mut chosen.iter().map(|(_, dep)| dep.clone())))
            .or_else(|_| {
                resolve(&with(&mut chosen.iter().map(|(key, _)| {
                    let (handle, repo, name, sub) = key;
                    let sub = sub
                        .as_ref()
                        .map_or_else(String::new, |sub| format!(":{sub}"));
                    format!("#{handle}@{repo}/{name}{sub}")
                })))
            })
            .context("a dependency that was chosen for it is missing")?;
    }
    let root = graph
        .nodes
        .iter()
        .find(|(_, node)| is_build(node, old))
        .map(|(id, _)| id.clone())
        .ok_or_else(|| anyhow!("no archive of this build was found"))?;
    // They were asked for by name here, but it is this build that needs them.
    for (id, node) in &mut graph.nodes {
        let key = node_key(node);
        if *id != root
            && chosen.iter().any(|(dep, _)| dependency_matches(dep, &key))
        {
            node.reason = types::InstallReason::Dependency {
                parent: source.clone()
            };
            graph
                .adj
                .entry(root.clone())
                .or_default()
                .insert(id.clone());
        }
    }

    let mut wanted = HashMap::new();
    let mut open = vec![root.clone()];
    while let Some(id) = open.pop() {
        let Some(node) = graph.nodes.get(&id) else {
            continue;
        };
        if wanted.contains_key(&id) {
            continue;
        }
        if id != root
            && (found.contains(&id)
                || restored
                    .iter()
                    .any(|key| dependency_matches(&node_key(node), key))
                || is_installed(node)?)
        {
            continue;
        }
        let mut node = node.clone();
        if id == root {
            node.reason.clone_from(&old.reason);
            node.chosen_options.clone_from(&old.chosen_options);
            node.chosen_optionals.clone_from(&old.chosen_optionals);
            node.dependencies.clone_from(&old.installed_dependencies);
            if old.sub_package.is_none() {
                as_it_was(&mut node.pkg, old);
            }
        }
        wanted.insert(id.clone(), node);
        for dep in graph.adj.get(&id).into_iter().flatten() {
            let needed = id != root
                || graph.nodes.get(dep).is_some_and(|node| {
                    let key = node_key(node);
                    had.iter().any(|dep| dependency_matches(dep, &key))
                });
            if needed {
                open.push(dep.clone());
            }
        }
    }

    let mut actions = create_install_plan(&wanted, None, false)?;
    let mut builds = Vec::new();
    for id in graph.toposort().into_iter().flatten() {
        if let (Some(node), Some(action)) =
            (wanted.remove(&id), actions.remove(&id))
        {
            builds.push(Build {
                node,
                action,
                prepared: None
            });
            found.insert(id);
        }
    }
    Ok(builds)
}

/// Gives `pkg`, read from a recipe that can have been split since, what its
/// build `old` declared for itself.
fn as_it_was(pkg: &mut types::Package, old: &types::InstallManifest) {
    pkg.bins.clone_from(&old.bins);
    pkg.backup.clone_from(&old.backup);
    pkg.conflicts.clone_from(&old.conflicts);
    pkg.replaces.clone_from(&old.replaces);
    pkg.provides.clone_from(&old.provides);
    pkg.detected_deps.clone_from(&old.detected_deps);
    pkg.service.clone_from(&old.service);
}

/// The dependencies `old` had that resolving it again did not bring
/// (`nodes`), as an optional one that was chosen, and that are not installed
/// or restored by an earlier step either. Each with its source.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn missing_choices(
    old: &types::InstallManifest,
    nodes: &HashMap<String, InstallNode>,
    restored: &[PackageKey]
) -> Result<Vec<(PackageKey, String)>> {
    let mut missing = Vec::new();
    // It works without what it only recommends.
    for dep in old
        .installed_dependencies
        .iter()
        .filter(|dep| !old.recommended.contains(dep))
    {
        let Some(key) = dependency_key(dep) else {
            continue;
        };
        let is_known = nodes
            .values()
            .any(|node| dependency_matches(&key, &node_key(node)))
            || restored.iter().any(|other| dependency_matches(&key, other));
        if is_known || is_in_scopes(&key.1, &key.2, key.3.clone(), SCOPES)? {
            continue;
        }
        let source = dep.trim_start_matches("zoi:").trim().to_string();
        missing.push((key, source));
    }
    Ok(missing)
}

/// Every scope a package can be installed in.
const SCOPES: [types::Scope; 3] = [
    types::Scope::Project,
    types::Scope::User,
    types::Scope::System
];

/// The identity of the package `node` installs.
fn node_key(node: &InstallNode) -> PackageKey {
    (
        node.registry_handle.clone(),
        node.pkg.repo.clone(),
        node.pkg.name.clone(),
        node.sub_package.clone()
    )
}

/// Whether `node` is the build `manifest` describes.
fn is_build(node: &InstallNode, manifest: &types::InstallManifest) -> bool {
    node.pkg.name.eq_ignore_ascii_case(&manifest.name)
        && node.pkg.repo.eq_ignore_ascii_case(&manifest.repo)
        && node
            .registry_handle
            .eq_ignore_ascii_case(&manifest.registry_handle)
        && node.sub_package == manifest.sub_package
        && node.pkg.epoch == manifest.epoch
        && node.version == manifest.version
        && node.revision == manifest.revision
}

/// Whether the package `node` installs is installed, at any version, in its
/// scope or another one it allows.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn is_installed(node: &InstallNode) -> Result<bool> {
    let allowed = node.pkg.scopes.iter().flatten().copied();
    is_in_scopes(
        &node.pkg.repo,
        &node.pkg.name,
        node.sub_package.clone(),
        std::iter::once(node.pkg.scope).chain(allowed)
    )
}

/// Whether the package `name` of `repo`, or its sub-package, is installed in
/// one of `scopes`, at any version.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn is_in_scopes(
    repo: &str,
    name: &str,
    sub_package: Option<String>,
    scopes: impl IntoIterator<Item = types::Scope>
) -> Result<bool> {
    let request = resolve::PackageRequest {
        handle: None,
        repo: (!repo.is_empty()).then(|| repo.to_lowercase()),
        name: name.to_lowercase(),
        sub_package,
        version_spec: None
    };
    for scope in scopes {
        if !local::find_installed_meeting(&request, scope)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A build that was replaced, and the one restored in its place.
pub type Replaced = (types::InstallManifest, types::InstallManifest);

impl Step<'_> {
    /// Has the build this step puts back take the place of `installed`, the
    /// sub-packages the package was split into.
    fn set_pieces(&mut self, installed: Vec<types::InstallManifest>) {
        if let Self::Keep { pieces, .. }
        | Self::Activate { pieces, .. }
        | Self::Reinstall { pieces, .. } = self
        {
            *pieces = installed;
        }
    }

    /// What this step would do, for a dry run.
    pub(crate) fn describe(&self) -> String {
        let build = |manifest: &types::InstallManifest| {
            format!(
                "{} {}",
                manifest_label(manifest).cyan(),
                manifest.store_version().yellow()
            )
        };
        match self {
            Self::Remove(manifest) => {
                format!("Would remove {}", build(manifest))
            }
            Self::Keep { old, .. } => format!("Would keep {}", build(old)),
            Self::Activate { old, .. } => {
                format!("Would restore {} from the store", build(old))
            }
            Self::Reinstall { old, builds, .. } => {
                let mut lines = Vec::new();
                for found in builds {
                    let what = if is_build(&found.node, old) {
                        format!("Would restore {}", build(old))
                    } else {
                        format!(
                            "Would install {} {}, which it needs,",
                            found.node.pkg.name.cyan(),
                            found.node.store_version().yellow()
                        )
                    };
                    lines.push(format!("{what} from {}", found.origin()));
                }
                lines.join("\n")
            }
        }
    }

    /// The build this step removes or puts back.
    pub(crate) fn manifest(&self) -> &types::InstallManifest {
        match self {
            Self::Remove(manifest) => manifest,
            Self::Keep { old, .. }
            | Self::Activate { old, .. }
            | Self::Reinstall { old, .. } => old
        }
    }

    /// Says what this step does, then does it. Returns the builds it
    /// replaced for [`finish`].
    ///
    /// # Errors
    ///
    /// Returns an error if the package cannot be removed or put back.
    pub(crate) fn run(self) -> Result<Vec<Replaced>> {
        let doing = match &self {
            Self::Remove(_) => "Removing",
            Self::Keep { .. } => "Keeping",
            Self::Activate { .. } | Self::Reinstall { .. } => "Restoring"
        };
        let label = manifest_label(self.manifest());
        if !zoi_core::screen::is_condensed() {
            println!(
                "{doing} {} {}...",
                label.cyan(),
                self.manifest().store_version().yellow()
            );
        }
        self.apply().with_context(|| format!("'{label}'"))
    }

    /// Does this step.
    ///
    /// # Errors
    ///
    /// Returns an error if the package cannot be removed or put back.
    fn apply(self) -> Result<Vec<Replaced>> {
        let (old, current, pieces) = match self {
            Self::Remove(manifest) => {
                hand_back_configs(manifest)?;
                uninstall::rollback_install(manifest, false)?;
                return Ok(Vec::new());
            }
            Self::Keep {
                old,
                mut build,
                pieces
            } => {
                if !zoi_core::utils::system_scope_needs_escalation(old.scope) {
                    build.reason.clone_from(&old.reason);
                    uninstall::activate_stored_manifest(&build, true)?;
                }
                return Ok(pieces
                    .into_iter()
                    .map(|piece| (piece, old.clone()))
                    .collect());
            }
            Self::Activate {
                old,
                current,
                pieces
            } => {
                match &current {
                    Some(current) => uninstall::replace_with_stored(
                        current,
                        &old.store_version(),
                        false
                    )?,
                    None => uninstall::activate_stored_manifest(old, false)?
                }
                (old, current, pieces)
            }
            Self::Reinstall {
                old,
                current,
                pieces,
                builds
            } => {
                for build in &builds {
                    let node = &build.node;
                    let prepared =
                        build.prepared.as_ref().ok_or_else(|| {
                            anyhow!("{} was not fetched", node.pkg.name)
                        })?;
                    // It was there before, and a rollback has to finish.
                    zoi_install::file_conflicts::settle(&prepared.archive_path);
                    installer::install_prepared_node(
                        node, prepared, None, true, true, true, false
                    )
                    .with_context(|| {
                        format!("{} could not be installed", node.pkg.name)
                    })?;
                }
                (old, current, pieces)
            }
        };
        if current.is_none() && pieces.is_empty() {
            crate::rollback::restore_saved_configs(old);
        }
        Ok(current
            .map(|build| *build)
            .into_iter()
            .chain(pieces)
            .map(|build| (build, old.clone()))
            .collect())
    }
}

/// Gives the packages that `manifest` replaced, or the same one from another
/// registry, and that are back, the changed configuration files it has of them
/// in the store. Files outside it are the same ones for both.
///
/// Without the right to write a system package's store, the removal saves
/// them as `.zoisave`.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or a file
/// cannot be written.
fn hand_back_configs(manifest: &types::InstallManifest) -> Result<()> {
    let is_there = uninstall::installed_build(manifest)
        .is_some_and(|build| uninstall::same_build(&build, manifest));
    if !is_there
        || zoi_core::utils::system_scope_needs_escalation(manifest.scope)
    {
        return Ok(());
    }
    for old in local::get_installed_manifests_in_scope(manifest.scope)? {
        if local::is_from_another_registry(&old, manifest)
            || zoi_resolver::moved::is_replaced_by(&old, manifest)
        {
            zoi_install::pkg_install::hand_back_store_configs(manifest, &old)?;
        }
    }
    Ok(())
}

/// Clears away what is left of the builds an undo replaced, once every
/// package is back: files only they installed, their links and their store
/// directories. Changes to configuration files in the store are carried
/// over to the restored builds.
///
/// Run as root, through `zoi helper finish-undo`, when a system package is
/// among them and this process may not write there.
///
/// # Errors
///
/// Returns an error if a directory or link cannot be removed, or the helper
/// fails.
pub fn finish(replaced: &[Replaced]) -> Result<()> {
    if replaced.is_empty() {
        return Ok(());
    }
    let (as_root, here): (Vec<&Replaced>, Vec<&Replaced>) =
        replaced.iter().partition(|(old, _)| {
            zoi_core::utils::system_scope_needs_escalation(old.scope)
        });
    if !as_root.is_empty() {
        uninstall::run_helper_as_root(
            "finish-undo",
            &serde_json::to_string(&as_root)?
        )?;
    }
    // The sub-packages of a package that is in one piece again would keep
    // their files as if they were still installed. Root does it too, for its
    // own records.
    for (old, restored) in replaced {
        if split::is_piece_of_installed(old, restored) {
            split::forget_piece(old);
        }
    }
    if here.is_empty() {
        return Ok(());
    }
    // Until their builds are gone, the sub-packages of a package that is in
    // one piece again still count as installed.
    let is_piece = |package: &types::InstallManifest| {
        replaced
            .iter()
            .any(|(_, whole)| split::is_piece_of_installed(package, whole))
    };
    let owned: BTreeSet<(types::Scope, String)> =
        local::get_installed_packages()?
            .into_iter()
            .filter(|package| !is_piece(package))
            .flat_map(|package| {
                let scope = package.scope;
                package
                    .installed_files
                    .into_iter()
                    .filter(|file| !file.starts_with("${pkgstore}"))
                    .map(move |file| (scope, file))
            })
            .collect();
    for (old, restored) in here {
        // A file can have moved between the sub-packages of a split
        // package; what any installed package lists stays.
        let mut dropped = old.clone();
        dropped
            .installed_files
            .retain(|file| !owned.contains(&(old.scope, file.clone())));
        remove_dropped_after_install(Some(&dropped), restored, false);
        uninstall::finish_replacement(old, restored, false)?;
        crate::rollback::restore_saved_configs(restored);
    }
    Ok(())
}
