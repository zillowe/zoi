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
//! Zoi before 1.40.1 did not know any of this. It installed `acl:libs` over
//! `acl` as a package of its own, for something that needed it, and the
//! programs of `acl` stayed behind without a package. The records still have
//! the whole package then, which is how it is found (see [`lost`]).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use zoi_core::types::{DEBUG_SUB_PACKAGE, InstallManifest, Package};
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
    installed: BTreeSet<String>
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

/// Whether `sub` is what a request for `pkg` without a sub-package installs
/// first. It takes over what is left of a whole package.
#[must_use]
pub fn is_first(pkg: &Package, sub: Option<&str>) -> bool {
    pkg.effective_sub_package(None) == sub
}

/// Whether a request for `pkg` without a sub-package installs `sub`, so that
/// it is there for the reason the whole package was.
#[must_use]
pub fn is_main(pkg: &Package, sub: Option<&str>) -> bool {
    is_first(pkg, sub)
        || sub.is_some_and(|sub| {
            pkg.main_subs.iter().flatten().any(|main| main == sub)
        })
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
        whole.store_version() != by && !is_first_installed(pkg, handle)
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

/// Whether what a request for `pkg` without a sub-package installs first is
/// installed.
#[must_use]
pub fn is_first_installed(pkg: &Package, handle: &str) -> bool {
    let request = PackageRequest {
        handle: Some(handle.to_string()),
        repo: Some(pkg.repo.clone()),
        name: pkg.name.clone(),
        sub_package: pkg.effective_sub_package(None).map(str::to_string),
        version_spec: None
    };
    local::find_installed_manifests_matching(&request, pkg.scope)
        .is_ok_and(|found| !found.is_empty())
}

/// The package `pkg` in one piece, if it is not installed any more but the
/// records say that it is, because an earlier version of Zoi installed a
/// piece of it as a package of its own.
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

/// Whether the lockfile or the database lists `manifest` as installed.
fn is_on_record(manifest: &InstallManifest) -> bool {
    zoi_core::recorder::is_recorded(manifest).unwrap_or(false)
        || db::open_connection("local").is_ok_and(|conn| {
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

/// The packages in one piece that an earlier version of Zoi replaced with
/// only some of their pieces, which are among `installed`. The rest of their
/// files is still there, and is theirs.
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

/// Remembers that pieces of the build `by` (its full version) take the place
/// of `whole`, before the first of them does. What this
/// process installed for `whole` before is no longer claimed for it.
pub fn remember(whole: &InstallManifest, by: &str) {
    crate::stale_files::unclaim(whole);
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
            installed: BTreeSet::new()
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
    let mut installed =
        local::get_installed_manifests_in_scope(pkg.scope).unwrap_or_default();
    installed.retain(|manifest| {
        is_piece(manifest.sub_package.as_deref())
            && is_package(manifest, pkg, handle)
    });
    installed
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

/// [`disown`] for the whole package, once the piece `installed` of `pkg` that
/// stands for all of it has its place: as the owner of its files it would keep
/// the ones the pieces do not have. Until then the records are how it is found
/// after an interruption (see [`lost`]).
pub fn disown_whole(pkg: &Package, installed: &InstallManifest) {
    if is_first(pkg, installed.sub_package.as_deref())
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

/// Takes the whole package out of the lockfile, once the piece `installed` of
/// `pkg` that stands for all of it has its place.
pub(crate) fn unrecord_whole(pkg: &Package, installed: &InstallManifest) {
    if is_first(pkg, installed.sub_package.as_deref())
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
    let recipe = local::get_package_source_path(installed);
    if let Ok(recipe) = recipe
        && let Some(recipe) = recipe.to_str()
        && let Ok(pkg) = zoi_lua::parser::parse_lua_package(
            recipe,
            None,
            Some(installed.scope),
            true
        )
    {
        disown_whole(&pkg, installed);
        unrecord_whole(&pkg, installed);
    }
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
/// which it replaces. For a whole package that is up to the piece that stands
/// for all of it, as the others come before it and do not have its files.
#[must_use]
pub fn to_clear<'a>(
    node: &InstallNode,
    old: Option<&'a InstallManifest>
) -> Option<Cow<'a, InstallManifest>> {
    let old = old?;
    if !is_piece_of(node, old) {
        return Some(Cow::Borrowed(old));
    }
    is_first(&node.pkg, node.sub_package.as_deref())
        .then(|| Cow::Owned(without_pieces(old)))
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
    let kept: BTreeSet<PathBuf> =
        local::get_installed_manifests_in_scope(whole.scope)
            .unwrap_or_default()
            .iter()
            .filter(|piece| is_piece_of_installed(piece, whole))
            .flat_map(|piece| &piece.installed_files)
            .filter_map(place)
            .collect();
    let mut left = whole.clone();
    left.installed_files
        .retain(|file| place(file).is_none_or(|path| !kept.contains(&path)));
    left
}

/// Finishes what an earlier version of Zoi left of the package `whole` (see
/// [`lost`]), whose pieces are all installed, `first` among them: files only
/// it had, and the records of it.
pub fn finish_lost(whole: &InstallManifest, first: &InstallManifest) {
    // First: what has an owner on record is not removed.
    disown(whole);
    crate::stale_files::remove_dropped_after_install(
        Some(&without_pieces(whole)),
        first,
        true
    );
    unrecord(whole);
}

/// The installed whole package among `installed` that `node` installs a piece
/// of, if it stays although `node` would be installed: `nodes` does not have
/// what stands for all of it, so its programs would be gone.
#[must_use]
pub fn staying_whole<'a, 'n>(
    node: &InstallNode,
    nodes: impl IntoIterator<Item = &'n InstallNode>,
    installed: &'a [InstallManifest]
) -> Option<&'a InstallManifest> {
    let whole = installed.iter().find(|m| is_piece_of(node, m))?;
    let is_replaced = nodes.into_iter().any(|other| {
        is_piece_of(other, whole)
            && is_first(&other.pkg, other.sub_package.as_deref())
    });
    (!is_replaced).then_some(whole)
}
