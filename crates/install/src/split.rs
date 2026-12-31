//! Packages that were installed in one piece and are split now.
//!
//! A registry can split a package: `acl` becomes `acl:main` and `acl:libs`.
//! Where the earlier build is installed, it has the files of all of them. It
//! is one more build of the same package, so its update replaces it with the
//! sub-packages the new build stands for (`main_subs`, or `main`) and the
//! ones these need. Until then it meets every dependency on one of them (see
//! [`local::find_installed_meeting`]).
//!
//! The first sub-package that is installed takes the place of the whole one:
//! `latest` points to its build, and the manifest of the whole package is no
//! longer that of an installed one. The others come after it in the same
//! transaction and still have to know what they replace, for changed
//! configuration files and services, so it is remembered here.
//!
//! The whole package stays on record, with the files no sub-package has taken
//! yet, until all of `main_subs` are installed. Whatever interrupts that, the
//! next update finds it (see [`lost`]) and installs the missing ones. After
//! that it is off the record: one the user removes then does not come back.
//!
//! `acl:libs` can also have been installed over `acl` as a package of its own,
//! for something that needed it, with the programs of `acl` left behind
//! without a package. The records still have the whole package then, which is
//! how it is found (see [`lost`]).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use zoi_core::types::{
    DEBUG_SUB_PACKAGE, InstallManifest, InstallReason, Package, Scope
};
use zoi_db as db;
use zoi_resolver::local;
use zoi_resolver::resolve::PackageRequest;

use crate::resolver::InstallNode;

/// A whole package that was replaced in this transaction.
struct Replaced {
    /// It, as it was installed.
    whole: InstallManifest,
    /// The full version of the build that is split.
    by: String,
    /// The sub-packages of that build that were installed.
    installed: BTreeSet<String>,
    /// Whether it was not installed any more before that (see [`lost`]).
    was_lost: bool
}

/// The whole packages replaced in this transaction.
static REPLACED: Mutex<Vec<Replaced>> = Mutex::new(Vec::new());

/// Whether `sub` is one of the pieces a package is split into. Debug
/// information is not: it is an addition to a package that is in one piece.
fn is_piece(sub: Option<&str>) -> bool {
    sub.is_some_and(|sub| !sub.is_empty() && sub != DEBUG_SUB_PACKAGE)
}

/// Whether the installed `manifest` is of the package `pkg`, in its scope and
/// from the registry `handle`.
fn is_package(manifest: &InstallManifest, pkg: &Package, handle: &str) -> bool {
    manifest.scope == pkg.scope
        && manifest.name.eq_ignore_ascii_case(&pkg.name)
        && manifest.repo.eq_ignore_ascii_case(&pkg.repo)
        && manifest.registry_handle.eq_ignore_ascii_case(handle)
}

/// Whether `node` installs a piece of the package that `manifest` has
/// installed in one piece.
#[must_use]
pub fn is_piece_of(node: &InstallNode, manifest: &InstallManifest) -> bool {
    manifest.sub_package.is_none()
        && is_piece(node.sub_package.as_deref())
        && is_package(manifest, &node.pkg, &node.registry_handle)
}

/// Whether the installed `manifest` is what (sub-)package `sub` of `pkg`
/// takes the place of: its own earlier build, or the package in one piece it
/// was split off.
pub(crate) fn is_earlier_build(
    pkg: &Package,
    sub: Option<&str>,
    manifest: &InstallManifest
) -> bool {
    manifest.name == pkg.name
        && manifest.repo == pkg.repo
        && manifest.scope == pkg.scope
        && (manifest.sub_package.as_deref() == sub
            || (manifest.sub_package.is_none() && is_piece(sub)))
}

/// Whether `manifest`, of a package that is installed in pieces, is a piece
/// of the package `whole` is all of.
#[must_use]
pub fn is_piece_of_installed(
    manifest: &InstallManifest,
    whole: &InstallManifest
) -> bool {
    whole.sub_package.is_none()
        && is_piece(manifest.sub_package.as_deref())
        && manifest.scope == whole.scope
        && manifest.name.eq_ignore_ascii_case(&whole.name)
        && manifest.repo.eq_ignore_ascii_case(&whole.repo)
        && manifest
            .registry_handle
            .eq_ignore_ascii_case(&whole.registry_handle)
}

/// The sub-packages a request for `pkg` without one installs, which together
/// stand for the whole package. Empty when `pkg` is not split.
fn mains(pkg: &Package) -> Vec<&str> {
    let mut subs: Vec<&str> =
        pkg.effective_sub_package(None).into_iter().collect();
    if !subs.is_empty() {
        for sub in pkg.main_subs.iter().flatten() {
            if !subs.contains(&sub.as_str()) {
                subs.push(sub);
            }
        }
    }
    subs
}

/// Whether a request for `pkg` without a sub-package installs `sub`, so that
/// it is there for the reason the whole package was.
#[must_use]
pub fn is_main(pkg: &Package, sub: Option<&str>) -> bool {
    match sub {
        Some(sub) => mains(pkg).contains(&sub),
        None => mains(pkg).is_empty()
    }
}

/// The installed ones of the sub-packages that stand for all of `pkg`, or
/// `None` while one of them is missing.
#[must_use]
pub fn installed_mains(
    pkg: &Package,
    handle: &str
) -> Option<Vec<InstallManifest>> {
    let installed = pieces_before(pkg, handle);
    let mains = mains(pkg);
    let found: Vec<InstallManifest> = mains
        .iter()
        .filter_map(|main| {
            installed
                .iter()
                .find(|piece| piece.sub_package.as_deref() == Some(*main))
                .cloned()
        })
        .collect();
    (!mains.is_empty() && found.len() == mains.len()).then_some(found)
}

/// Whether the installed piece `installed` of `pkg` completes what stands for
/// the whole package: it is one of those, and all of them are installed.
fn completes(pkg: &Package, installed: &InstallManifest) -> bool {
    is_piece(installed.sub_package.as_deref())
        && is_main(pkg, installed.sub_package.as_deref())
        && is_replaced(installed, pkg)
}

/// `node`, there for the reason `whole` is, if it stands for it.
#[must_use]
pub fn with_reason_of(
    node: &InstallNode,
    whole: &InstallManifest
) -> InstallNode {
    let mut node = node.clone();
    if is_main(&node.pkg, node.sub_package.as_deref()) {
        node.reason = whole.reason.clone();
    }
    node
}

/// The package that is installed in one piece where the build `by` (its full
/// version) of `pkg` installs the piece `sub`: the installed one, or the one
/// another piece of the same build replaced before in this transaction.
#[must_use]
pub fn whole_before(
    pkg: &Package,
    handle: &str,
    sub: Option<&str>,
    by: &str
) -> Option<InstallManifest> {
    if !is_piece(sub) {
        return None;
    }
    let request = PackageRequest {
        handle: Some(handle.to_string()),
        repo: Some(pkg.repo.clone()),
        name: pkg.name.clone(),
        sub_package: None,
        version_spec: None
    };
    let installed =
        local::find_installed_manifests_matching(&request, pkg.scope)
            .unwrap_or_default()
            .into_iter()
            .find(|whole| whole.store_version() != by);
    if installed.is_some() {
        return installed;
    }
    let lost = lost_whole(pkg, handle).filter(|whole| {
        whole.store_version() != by && installed_mains(pkg, handle).is_none()
    });
    if lost.is_some() {
        return lost;
    }
    REPLACED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|replaced| {
            replaced.by == by
                && is_package(&replaced.whole, pkg, handle)
                && sub.is_some_and(|sub| !replaced.installed.contains(sub))
        })
        .map(|replaced| replaced.whole.clone())
}

/// [`whole_before`] for the piece `node` installs.
#[must_use]
pub fn whole_before_node(node: &InstallNode) -> Option<InstallManifest> {
    whole_before(
        &node.pkg,
        &node.registry_handle,
        node.sub_package.as_deref(),
        &node.store_version()
    )
}

/// Whether `node` installs a piece that does not stand for the whole package,
/// of one whose split another transaction began and did not finish. The whole
/// package was not installed any more before that, so an undo of the install
/// does not bring it back.
#[must_use]
pub fn joins_unfinished(node: &InstallNode) -> bool {
    let (pkg, handle) = (&node.pkg, &node.registry_handle);
    let sub = node.sub_package.as_deref();
    if !is_piece(sub) || is_main(pkg, sub) || lost_whole(pkg, handle).is_none()
    {
        return false;
    }
    let by = node.store_version();
    !REPLACED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|replaced| {
            replaced.by == by
                && !replaced.was_lost
                && is_package(&replaced.whole, pkg, handle)
        })
}

/// The package `pkg` in one piece, if it is not installed any more but the
/// records say that it is: a piece of it was installed as a package of its
/// own, or its update did not get to all of them.
fn lost_whole(pkg: &Package, handle: &str) -> Option<InstallManifest> {
    let dir =
        local::get_package_dir(pkg.scope, handle, &pkg.repo, &pkg.name).ok()?;
    let active = std::fs::canonicalize(dir.join("latest")).ok()?;
    if local::find_store_manifest(&active, None).is_some() {
        return None;
    }
    std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| local::find_store_manifest(&entry.path(), None))
        .filter_map(|path| local::read_store_manifest(&path).ok())
        .filter(|whole| is_package(whole, pkg, handle))
        .max_by(|a, b| full_version(a).cmp(&full_version(b)))
        .filter(is_on_record)
}

/// The full version of the build `manifest` describes.
fn full_version(
    manifest: &InstallManifest
) -> zoi_core::version::FullVersion<'_> {
    zoi_core::version::FullVersion::new(
        manifest.epoch,
        &manifest.version,
        &manifest.revision
    )
}

/// Whether the lockfile or the database lists `manifest` as installed. For a
/// user who may not write system packages it is only the lockfile: root does
/// not change their database, which can still list what root replaced.
fn is_on_record(manifest: &InstallManifest) -> bool {
    if zoi_core::recorder::is_recorded(manifest).unwrap_or(false) {
        return true;
    }
    !zoi_core::utils::system_scope_needs_escalation(manifest.scope)
        && db::open_connection("local").is_ok_and(|conn| {
            db::get_package_id_scoped(
                &conn,
                &manifest.name,
                manifest.sub_package.as_deref(),
                &manifest.repo,
                &manifest.registry_handle,
                Some(manifest.scope)
            )
            .is_ok()
        })
}

/// The packages in one piece that were replaced with only some of their
/// pieces, which are among `installed`, such as by an update that was
/// interrupted. The rest of their files is still there, and is theirs.
#[must_use]
pub fn lost(installed: &[InstallManifest]) -> Vec<InstallManifest> {
    let mut found: Vec<InstallManifest> = Vec::new();
    for piece in installed {
        if !is_piece(piece.sub_package.as_deref())
            || found
                .iter()
                .any(|whole| is_piece_of_installed(piece, whole))
        {
            continue;
        }
        let pkg = Package {
            name: piece.name.clone(),
            repo: piece.repo.clone(),
            scope: piece.scope,
            ..Default::default()
        };
        found.extend(lost_whole(&pkg, &piece.registry_handle));
    }
    found
}

/// Has the pieces among `installed` count as packages the user asked for when
/// that is what the whole package was that is not completely replaced (see
/// [`lost`]). They can be recorded as something others need, and the next
/// update corrects that. Until then they are not unused.
pub fn take_over_reasons(installed: &mut [InstallManifest]) {
    let wholes = lost(installed);
    for whole in wholes
        .iter()
        .filter(|whole| matches!(whole.reason, InstallReason::Direct))
    {
        for piece in installed
            .iter_mut()
            .filter(|piece| is_piece_of_installed(piece, whole))
        {
            piece.reason = InstallReason::Direct;
        }
    }
}

/// Remembers that pieces of the build `by` (its full version) take the place
/// of `whole`, before the first of them does. What this
/// process installed for `whole` before is no longer claimed for it.
pub fn remember(whole: &InstallManifest, by: &str) {
    crate::stale_files::unclaim(whole);
    let is_installed = local::installed_of_package(
        whole.scope,
        &whole.registry_handle,
        &whole.repo,
        &whole.name
    )
    .is_ok_and(|builds| builds.iter().any(|build| build.sub_package.is_none()));
    let mut replaced = REPLACED.lock().unwrap_or_else(PoisonError::into_inner);
    let is_known = replaced.iter().any(|known| {
        known.by == by
            && known.whole.scope == whole.scope
            && known.whole.registry_handle == whole.registry_handle
            && known.whole.repo == whole.repo
            && known.whole.name == whole.name
    });
    if !is_known {
        replaced.push(Replaced {
            whole: whole.clone(),
            by: by.to_string(),
            installed: BTreeSet::new(),
            was_lost: !is_installed
        });
    }
}

/// Notes that the piece `sub` of the build `by` is installed: installing it
/// once more replaces itself, not the whole package.
pub(crate) fn note_installed(
    pkg: &Package,
    handle: &str,
    sub: Option<&str>,
    by: &str
) {
    let Some(sub) = sub else {
        return;
    };
    let mut replaced = REPLACED.lock().unwrap_or_else(PoisonError::into_inner);
    for known in replaced
        .iter_mut()
        .filter(|known| known.by == by && is_package(&known.whole, pkg, handle))
    {
        known.installed.insert(sub.to_string());
    }
}

/// Forgets the packages replaced so far: another transaction starts.
pub fn forget() {
    REPLACED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// The installed pieces of the package of which `pkg` is a build in one
/// piece, which an undo puts back.
#[must_use]
pub fn pieces_before(pkg: &Package, handle: &str) -> Vec<InstallManifest> {
    pieces_in(pkg.scope, handle, &pkg.repo, &pkg.name)
}

/// The installed pieces of the package `name` of `repo`, from the registry
/// `handle`, in `scope`.
fn pieces_in(
    scope: Scope,
    handle: &str,
    repo: &str,
    name: &str
) -> Vec<InstallManifest> {
    local::installed_of_package(scope, handle, repo, name)
        .unwrap_or_default()
        .into_iter()
        .filter(|manifest| is_piece(manifest.sub_package.as_deref()))
        .map(Arc::unwrap_or_clone)
        .collect()
}

/// The installed pieces of the package that `whole` is all of.
fn pieces_of(whole: &InstallManifest) -> Vec<InstallManifest> {
    pieces_in(
        whole.scope,
        &whole.registry_handle,
        &whole.repo,
        &whole.name
    )
}

/// What the records say of the whole package that the piece `installed`
/// belongs to, `None` when it is no piece.
fn record_of_whole(installed: &InstallManifest) -> Option<InstallManifest> {
    is_piece(installed.sub_package.as_deref()).then(|| InstallManifest {
        sub_package: None,
        ..installed.clone()
    })
}

/// Takes the (sub-)package of `manifest` out of the database of who owns
/// which file.
pub fn disown(manifest: &InstallManifest) {
    let dropped = db::open_connection("local").and_then(|conn| {
        db::delete_package(
            &conn,
            &manifest.name,
            manifest.sub_package.as_deref(),
            &manifest.repo,
            Some(manifest.scope),
            Some(&manifest.registry_handle)
        )
    });
    if let Err(e) = dropped {
        eprintln!(
            "Warning: the database still lists the replaced '{}': {e:#}",
            manifest.name
        );
    }
}

/// [`disown`] for the whole package, once the piece `installed` of `pkg` is
/// the last of those that stand for all of it: as the owner of its files it
/// would keep the ones the pieces do not have. Until then the records are how
/// it is found after an interruption (see [`lost`]).
pub fn disown_whole(pkg: &Package, installed: &InstallManifest) {
    if completes(pkg, installed)
        && let Some(whole) = record_of_whole(installed)
    {
        disown(&whole);
    }
}

/// Takes the piece `manifest` out of all records of what is installed: an
/// undo put the package back in one piece.
pub fn forget_piece(manifest: &InstallManifest) {
    disown(manifest);
    crate::stale_files::unclaim(manifest);
    unrecord(manifest);
}

/// [`disown_whole`] for the lockfile.
pub(crate) fn unrecord_whole(pkg: &Package, installed: &InstallManifest) {
    if completes(pkg, installed)
        && let Some(whole) = record_of_whole(installed)
    {
        unrecord(&whole);
    }
}

/// [`disown_whole`] and the same for the lockfile, for a piece whose
/// installation was interrupted before its records were written.
pub fn complete_records(installed: &InstallManifest) {
    if !is_piece(installed.sub_package.as_deref()) {
        return;
    }
    if let Some(pkg) = recipe_of(installed) {
        disown_whole(&pkg, installed);
        unrecord_whole(&pkg, installed);
    }
}

/// The recipe kept with the installed `manifest`.
fn recipe_of(manifest: &InstallManifest) -> Option<Package> {
    let recipe = local::get_package_source_path(manifest).ok()?;
    let mut pkg = zoi_lua::parser::parse_lua_package(
        recipe.to_str()?,
        None,
        Some(manifest.scope),
        true
    )
    .ok()?;
    pkg.scope = manifest.scope;
    Some(pkg)
}

/// The recipe kept with the newest installed piece of the package `whole`.
#[must_use]
pub fn kept_recipe(whole: &InstallManifest) -> Option<Package> {
    pieces_of(whole)
        .iter()
        .max_by(|a, b| full_version(a).cmp(&full_version(b)))
        .and_then(recipe_of)
}

/// [`is_main`] for the installed `manifest`, by the recipe kept with it.
#[must_use]
pub fn is_installed_main(manifest: &InstallManifest) -> bool {
    recipe_of(manifest)
        .is_some_and(|pkg| is_main(&pkg, manifest.sub_package.as_deref()))
}

/// Whether the build `whole` of a package in one piece is still needed
/// although pieces of the package are installed: one that stands for all of
/// it is missing, and the next update installs it (see [`lost`]).
#[must_use]
pub fn is_unfinished(whole: &InstallManifest) -> bool {
    pieces_of(whole)
        .first()
        .and_then(recipe_of)
        .is_some_and(|pkg| {
            installed_mains(&pkg, &whole.registry_handle).is_none()
        })
        && is_on_record(whole)
}

/// Takes the replaced (sub-)package of `manifest` out of the lockfile.
fn unrecord(manifest: &InstallManifest) {
    if let Err(e) = zoi_core::recorder::remove_package_from_record(manifest) {
        eprintln!(
            "Warning: the lockfile still lists the replaced '{}': {e:#}",
            manifest.name
        );
    }
}

/// The build whose files are gone once `node` is installed over it: `old`,
/// which it replaces. For a whole package that is up to the last of the pieces
/// that stand for all of it: until then its files can be those of one that is
/// not installed yet.
#[must_use]
pub fn to_clear<'a>(
    node: &InstallNode,
    old: Option<&'a InstallManifest>
) -> Option<Cow<'a, InstallManifest>> {
    let old = old?;
    if !is_piece_of(node, old) {
        return Some(Cow::Borrowed(old));
    }
    let is_last = is_main(&node.pkg, node.sub_package.as_deref())
        && installed_mains(&node.pkg, &node.registry_handle).is_some();
    is_last.then(|| Cow::Owned(without_pieces(old)))
}

/// `whole` without the files its installed pieces have. They are read from
/// what is installed: the database may not know the owner of a library that
/// everything needs.
fn without_pieces(whole: &InstallManifest) -> InstallManifest {
    let place = |file: &String| {
        zoi_core::utils::expand_placeholders(file, Path::new(""), whole.scope)
            .map(|path| zoi_core::utils::real_location(Path::new(&path)))
            .ok()
    };
    let kept: BTreeSet<PathBuf> = pieces_of(whole)
        .iter()
        .flat_map(|piece| &piece.installed_files)
        .filter_map(place)
        .collect();
    let mut left = whole.clone();
    left.installed_files
        .retain(|file| place(file).is_none_or(|path| !kept.contains(&path)));
    left
}

/// Whether everything that stands for all of the package `whole` in its new
/// build `pkg` is installed.
#[must_use]
pub fn is_replaced(whole: &InstallManifest, pkg: &Package) -> bool {
    mains_of(whole, pkg).is_some()
}

/// [`installed_mains`] of `pkg`, the new build of `whole`, in its scope.
#[must_use]
pub fn mains_of(
    whole: &InstallManifest,
    pkg: &Package
) -> Option<Vec<InstallManifest>> {
    let pkg = Package {
        scope: whole.scope,
        ..pkg.clone()
    };
    installed_mains(&pkg, &whole.registry_handle)
}

/// Finishes what is left of the package `whole` (see [`lost`]): files only it
/// had, and the records of it. For a system package this needs the right to
/// write the system.
///
/// Changes nothing unless [`is_replaced`]: the files can be those of a piece
/// that is missing.
pub fn finish_lost(whole: &InstallManifest, pkg: &Package) {
    let mains = mains_of(whole, pkg).unwrap_or_default();
    let Some(first) = mains.first() else {
        return;
    };
    // First: what has an owner on record is not removed.
    disown(whole);
    crate::stale_files::remove_dropped_after_install(
        Some(&without_pieces(whole)),
        first,
        true
    );
    unrecord(whole);
}

/// Takes the package `whole`, which a root helper finished (see
/// [`finish_lost`]), out of the records of this user.
pub fn forget_lost(whole: &InstallManifest) {
    disown(whole);
    unrecord(whole);
}

/// The installed whole package among `installed` that `node` installs a piece
/// of, if it stays although `node` would be installed: `nodes` does not have
/// everything that stands for all of it, so some of it would be gone.
#[must_use]
pub fn staying_whole<'a, 'n>(
    node: &InstallNode,
    nodes: impl IntoIterator<Item = &'n InstallNode>,
    installed: &'a [InstallManifest]
) -> Option<&'a InstallManifest> {
    let whole = installed.iter().find(|m| is_piece_of(node, m))?;
    let new: BTreeSet<&str> = nodes
        .into_iter()
        .filter(|other| is_piece_of(other, whole))
        .filter_map(|other| other.sub_package.as_deref())
        .collect();
    let is_replaced = mains(&node.pkg).iter().all(|main| new.contains(main));
    (!is_replaced).then_some(whole)
}

/// What to do about `whole`, installed in one piece, where the user asks for
/// `node`, one of the sub-packages it was split into: it counts as having that,
/// but cannot have what was only added since.
#[must_use]
pub fn update_first(node: &InstallNode, whole: &InstallManifest) -> String {
    let name = &whole.name;
    let piece = node
        .sub_package
        .as_ref()
        .map_or_else(|| name.clone(), |sub| format!("{name}:{sub}"));
    format!(
        "'{name}' {} is installed in one piece, from before it was split, and \
         may not have everything '{piece}' has. Update it first, which splits \
         it (zoi update {name}), then install '{piece}' if it is still missing",
        whole.store_version()
    )
}

/// Whether `node` is the one of `nodes` that stands for the package in one
/// piece it was split off: the first of those a request for the package
/// installs that is new here. `is_update` says of a node that it is the new
/// build of a sub-package that is installed already.
#[must_use]
pub fn stands_for_whole<'n>(
    node: &InstallNode,
    nodes: impl IntoIterator<Item = &'n InstallNode>,
    is_update: impl Fn(&InstallNode) -> bool
) -> bool {
    let new: BTreeSet<&str> = nodes
        .into_iter()
        .filter(|other| {
            is_package_of(other, &node.pkg, &node.registry_handle)
                && !is_update(other)
        })
        .filter_map(|other| other.sub_package.as_deref())
        .collect();
    let first = mains(&node.pkg).into_iter().find(|main| new.contains(main));
    first.is_some() && first == node.sub_package.as_deref()
}

/// Whether `node` installs (a piece of) the package `pkg` of the registry
/// `handle`.
fn is_package_of(node: &InstallNode, pkg: &Package, handle: &str) -> bool {
    node.pkg.scope == pkg.scope
        && node.pkg.name.eq_ignore_ascii_case(&pkg.name)
        && node.pkg.repo.eq_ignore_ascii_case(&pkg.repo)
        && node.registry_handle.eq_ignore_ascii_case(handle)
}
