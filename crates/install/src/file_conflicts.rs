//! Files of other packages or of the user that an install would overwrite.
//!
//! [`check_prepared`] looks at every package of a transaction before the
//! first one is installed, when all archives are there: what they install is
//! compared with what is on the system, with what other packages recorded,
//! and with each other. So a file that moves from one package of the
//! transaction to another is recognised, and a refusal changes nothing. The
//! packages then own their files (see [`stale_files::claim_files`]), so
//! that the one a file moves from does not remove it.
//!
//! `--yes` does not accept overwriting a file: only the user can, when
//! asked, or `--overwrite` (see [`zoi_core::overwrite`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use rayon::prelude::*;
use zoi_core::progress::{BlockedFile, Code, Details};
use zoi_core::utils::real_location;
use zoi_core::{hash, types, utils};
use zoi_db as db;
use zoi_resolver::local;

use crate::installer::PreparedNode;
use crate::pipeline::Gate;
use crate::pkg_install::{
    IncomingFile, expand_pooled_path, narrow_backup_to_subs,
    normalize_backup_entry, replaced_among, retained_module_marker
};
use crate::resolver::InstallNode;
use crate::stale_files;

/// The archives checked with their transaction, and how many installs of each
/// are to come.
static SETTLED: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

/// Lets the next install of `archive` overwrite files without asking: its
/// transaction was checked, or it puts back what was there before.
pub fn settle(archive: &Path) {
    *SETTLED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(archive.to_path_buf())
        .or_default() += 1;
}

/// Whether an install of `archive` was settled (see [`settle`]). This uses it
/// up.
pub(crate) fn take_settled(archive: &Path) -> bool {
    let mut settled = SETTLED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(left) = settled.get_mut(archive) else {
        return false;
    };
    *left = left.saturating_sub(1);
    if *left == 0 {
        settled.remove(archive);
    }
    true
}

/// When a transaction that installs `nodes` may start: not before all of it
/// is prepared and checked if it changes the system, or may write files
/// outside the package store, which can be in somebody's way.
#[must_use]
pub fn gate<'a>(nodes: impl IntoIterator<Item = &'a InstallNode>) -> Gate {
    let overlap = nodes.into_iter().all(|node| {
        node.pkg.scope != types::Scope::System && stays_in_store(node)
    });
    if overlap {
        Gate::Overlap
    } else {
        Gate::VerifyFirst
    }
}

/// Whether the file list published for the build `node` installs says that
/// it only has files in the package store. `false` when there is none.
///
/// The list covers every scope. `${usrroot}` is the system's: other scopes
/// cannot write there.
fn stays_in_store(node: &InstallNode) -> bool {
    node.pkg.install_private
        || listed_files(node).is_some_and(|files| {
            files.iter().all(|file| {
                file.starts_with("${pkgstore}")
                    || file.starts_with("${usrroot}")
            })
        })
}

/// The files the registry's index lists for the build `node` installs, of
/// every scope and with their placeholders. `None` when it lists none, or
/// those of another build.
#[must_use]
pub fn listed_files(node: &InstallNode) -> Option<Vec<String>> {
    let sub = node.sub_package.as_deref();
    let (handle, name, repo) =
        (&node.registry_handle, &node.pkg.name, &node.pkg.repo);
    // The index lists the files of one version.
    let listed = db::get_indexed_full_version(handle, name, sub, repo)
        .ok()
        .flatten();
    if listed.as_deref() != Some(node.store_version().as_str()) {
        return None;
    }
    db::get_package_files_from_db(handle, name, sub, repo)
        .ok()
        .flatten()
}

/// What one package of the transaction installs outside the package store.
struct Incoming<'a> {
    /// The package.
    node: &'a InstallNode,
    /// Its name, for messages.
    label: String,
    /// Its archive.
    archive: &'a Path,
    /// Its files and links, with the place each really has (see
    /// [`real_location`]).
    files: Vec<(IncomingFile, PathBuf)>,
    /// Those of them that the builds it takes the place of have too.
    own: HashSet<PathBuf>
}

impl Incoming<'_> {
    /// Whether `other` is another build of the same package.
    fn is_same_package(&self, other: &Self) -> bool {
        self.node.pkg.scope == other.node.pkg.scope
            && self.node.registry_handle == other.node.registry_handle
            && self.node.pkg.repo == other.node.pkg.repo
            && self.node.pkg.name == other.node.pkg.name
            && self.node.sub_package == other.node.sub_package
    }
}

/// The real places of files, remembered by directory.
#[derive(Default)]
struct Locations(HashMap<PathBuf, PathBuf>);

impl Locations {
    /// [`real_location`] of `path`.
    fn of(&mut self, path: &Path) -> PathBuf {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        else {
            return path.to_path_buf();
        };
        if let Some(known) = self.0.get(parent) {
            return known.join(name);
        }
        let real = real_location(path);
        if let Some(dir) = real.parent() {
            self.0.insert(parent.to_path_buf(), dir.to_path_buf());
        }
        real
    }
}

/// `name`, or `name:sub`.
fn label(name: &str, sub: Option<&str>) -> String {
    sub.map_or_else(|| name.to_string(), |sub| format!("{name}:{sub}"))
}

/// Checks the files of all packages of a transaction before the first one is
/// installed. A file is in the way when it
///
/// - belongs to an installed package the transaction does not replace,
/// - belongs to no package, or
/// - is installed by two packages of the transaction
///
/// and what is there would be lost. That is not so for the same content, a
/// configuration file (`backup`, it is kept), and a file that moves from one
/// package of the transaction to another or to the one that `replaces` it.
/// Two packages that already shared a file are left alone, too.
///
/// The user is asked about the others; with `yes` they are an error, unless
/// `--overwrite` names them. Afterwards the packages' installs do not ask
/// again, and none removes a file that another one installs.
///
/// # Errors
///
/// Returns an error that lists the files and their owners if they may not be
/// overwritten, or if an archive or the installed packages cannot be read.
pub fn check_prepared<'a>(
    packages: impl IntoIterator<Item = (&'a InstallNode, &'a PreparedNode)>,
    yes: bool
) -> Result<()> {
    for package in find_agreed(packages, yes)? {
        settle(package.archive);
        let node = package.node;
        stale_files::claim_real(
            stale_files::claimant(
                &node.registry_handle,
                &node.pkg.repo,
                &node.pkg.name,
                node.sub_package.as_deref(),
                node.pkg.scope
            ),
            package.files.into_iter().map(|(_, real)| real).collect()
        );
    }
    Ok(())
}

/// The files the user agreed to overwrite in a [`check_ahead`].
static AGREED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// While this is kept, the user is not asked again about the files they
/// agreed to overwrite in [`check_ahead`].
#[must_use]
pub struct Agreed(());

impl Drop for Agreed {
    fn drop(&mut self) {
        AGREED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// Only the check of [`check_prepared`], for packages that are installed by
/// several transactions, one after the other: each still makes its own, with
/// what the ones before it left.
///
/// # Errors
///
/// Returns an error under the same conditions as [`check_prepared`].
pub fn check_ahead<'a>(
    packages: impl IntoIterator<Item = (&'a InstallNode, &'a PreparedNode)>,
    yes: bool
) -> Result<Agreed> {
    let mut incoming = find_agreed(packages, yes)?;
    // What is still in the way is what the user just agreed to.
    let agreed = find_conflicts(&mut incoming)?;
    AGREED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(agreed.into_keys());
    Ok(Agreed(()))
}

/// Refuses `packages` when two of them have the same archive file: the cache
/// has one place for archives of the same name, and the later download took
/// that of the other package. One after the other works, as each archive is
/// checked again before it is used.
///
/// # Errors
///
/// Returns an error naming two such packages.
fn refuse_shared_archives(packages: &[(&InstallNode, &Path)]) -> Result<()> {
    let id = |node: &InstallNode| {
        zoi_resolver::moved::package_id(&node.pkg.repo, &node.pkg.name, None)
    };
    let mut seen: HashMap<&Path, String> = HashMap::new();
    for (node, archive) in packages {
        let own = id(node);
        let first = seen.entry(archive).or_insert_with(|| own.clone());
        if !first.eq_ignore_ascii_case(&own) {
            return Err(anyhow!(
                "{first} and {own} have archives of the same name, {}, and \
                 cannot be installed together. Nothing was changed. Install \
                 one of them first, then the other.",
                archive
                    .file_name()
                    .map(std::ffi::OsStr::to_string_lossy)
                    .unwrap_or_default()
            ));
        }
    }
    Ok(())
}

/// What `packages` install, once nothing is in the way or the user agreed to
/// overwrite it.
///
/// # Errors
///
/// Returns an error if files may not be overwritten, or if an archive or the
/// installed packages cannot be read.
fn find_agreed<'a>(
    packages: impl IntoIterator<Item = (&'a InstallNode, &'a PreparedNode)>,
    yes: bool
) -> Result<Vec<Incoming<'a>>> {
    let packages: Vec<(&'a InstallNode, &'a Path)> = packages
        .into_iter()
        .map(|(node, prepared)| (node, prepared.archive_path.as_path()))
        // A private install only has files in its own directory, and a
        // package without files has no archive.
        .filter(|(node, archive)| {
            !node.pkg.install_private && !archive.as_os_str().is_empty()
        })
        .collect();
    refuse_shared_archives(&packages)?;
    let mut incoming = packages
        .par_iter()
        .map(|&(node, archive)| {
            let label = label(&node.pkg.name, node.sub_package.as_deref());
            let files = incoming_files(node, archive)
                .map_err(|e| anyhow!("{label}: {e:#}"))?;
            Ok::<_, anyhow::Error>(Incoming {
                node,
                label,
                archive,
                files: files
                    .into_iter()
                    .map(|file| (file, PathBuf::new()))
                    .collect(),
                own: HashSet::new()
            })
        })
        .collect::<Result<Vec<_>>>()?;
    incoming.sort_by(|a, b| a.label.cmp(&b.label));

    let mut conflicts = find_conflicts(&mut incoming)?;
    {
        let agreed = AGREED.lock().unwrap_or_else(PoisonError::into_inner);
        conflicts.retain(|path, _| !agreed.contains(path));
    }
    if !conflicts.is_empty() {
        if yes {
            return Err(refusal(conflicts));
        }
        println!("\n{}", "File Conflict Detected:".red().bold());
        println!(
            "These files are already there or are installed by two packages, \
             and would be overwritten:"
        );
        for (path, owners) in &conflicts {
            println!("{}", describe(path, owners));
        }
        if !utils::ask_for_confirmation(
            "\nDo you want to overwrite these files and continue? Packages \
             listed above may stop working correctly.",
            false
        ) {
            return Err(Code::FileConflict.mark_with(
                anyhow!("Installation aborted by user due to file conflicts."),
                details(&conflicts)
            ));
        }
    }
    Ok(incoming)
}

/// The files in the way of `incoming`, each with who has it: installed
/// packages, two packages of the transaction, or nobody.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn find_conflicts(
    incoming: &mut [Incoming<'_>]
) -> Result<BTreeMap<PathBuf, Vec<String>>> {
    let mut conflicts = BTreeMap::new();
    let mut locations = Locations::default();
    let mut wanted: HashSet<PathBuf> = HashSet::new();
    for package in incoming.iter_mut() {
        for (file, real) in &mut package.files {
            *real = locations.of(&file.path);
            wanted.insert(real.clone());
        }
    }
    if wanted.is_empty() {
        return Ok(conflicts);
    }

    // Who has these files now: packages that stay as they are, and builds
    // the transaction replaces, whose files are free to take.
    let mut others: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut released: HashSet<PathBuf> = HashSet::new();
    let mut installed = local::get_installed_packages()?;
    let replaced: Vec<Vec<types::InstallManifest>> = incoming
        .iter()
        .map(|package| {
            let pkg = &package.node.pkg;
            let own = installed.iter().filter(|m| m.scope == pkg.scope);
            replaced_among(pkg, package.node.sub_package.as_deref(), &own)
                .into_iter()
                .cloned()
                .collect()
        })
        .collect();
    installed.extend(crate::split::lost(&installed));
    for manifest in installed {
        let successors: Vec<usize> = incoming
            .iter()
            .zip(&replaced)
            .enumerate()
            .filter(|(_, (package, replaced))| {
                is_build_of(package.node, &manifest)
                    || replaced.iter().any(|r| is_same_build(r, &manifest))
            })
            .map(|(index, _)| index)
            .collect();
        for file in &manifest.installed_files {
            if file.starts_with("${pkgstore}") {
                continue;
            }
            let Ok(path) =
                utils::expand_placeholders(file, Path::new(""), manifest.scope)
            else {
                continue;
            };
            let real = locations.of(Path::new(&path));
            if !wanted.contains(&real) {
                continue;
            }
            if successors.is_empty() {
                others.entry(real).or_default().push(label(
                    &manifest.name,
                    manifest.sub_package.as_deref()
                ));
                continue;
            }
            for index in &successors {
                if let Some(package) = incoming.get_mut(*index) {
                    package.own.insert(real.clone());
                }
            }
            released.insert(real);
        }
    }

    // The first package of the transaction that installs each file.
    let mut claims: HashMap<&Path, (&Incoming<'_>, &IncomingFile)> =
        HashMap::new();
    for package in incoming.iter() {
        for (file, real) in &package.files {
            if zoi_core::overwrite::allows(&file.path) {
                continue;
            }
            let own = package.own.contains(real);
            if let Some((first, theirs)) = claims.get(real.as_path()) {
                let shared = own && first.own.contains(real);
                if !shared
                    && !first.is_same_package(package)
                    && !same_file(file, theirs)
                {
                    conflicts.insert(
                        file.path.clone(),
                        vec![first.label.clone(), package.label.clone()]
                    );
                }
            } else {
                claims.insert(real, (package, file));
            }
            if own
                || fs::symlink_metadata(&file.path).is_err()
                || file.leaves_existing()
            {
                continue;
            }
            if let Some(owners) = others.get(real) {
                conflicts
                    .entry(file.path.clone())
                    .or_insert_with(|| owners.clone());
            } else if !released.contains(real) && !is_free(file) {
                conflicts.entry(file.path.clone()).or_default();
            }
        }
    }
    Ok(conflicts)
}

/// Whether what no package owns at the place of `file` may go: a link where a
/// link is installed holds nothing, and a module tree that kernel retention
/// put back is the kernel package's own.
fn is_free(file: &IncomingFile) -> bool {
    (file.link_target.is_some() && file.path.is_symlink())
        || retained_module_marker(&file.path).is_some()
}

/// Whether it does not matter which of two files at one place is installed
/// last: they are the same, or both are configuration files, of which the
/// first is kept.
fn same_file(a: &IncomingFile, b: &IncomingFile) -> bool {
    if a.backup && b.backup {
        return true;
    }
    match (&a.link_target, &b.link_target) {
        (Some(a), Some(b)) => a == b,
        (None, None) => a.digest.is_some() && a.digest == b.digest,
        _ => false
    }
}

/// Whether `manifest` is an installed build of the package `node` installs.
/// A package installed whole takes the place of its sub-packages' files, and a
/// sub-package that of the whole package it was split off.
fn is_build_of(node: &InstallNode, manifest: &types::InstallManifest) -> bool {
    let subs = || {
        node.pkg
            .main_subs
            .as_ref()
            .or(node.pkg.sub_packages.as_ref())
    };
    manifest.name == node.pkg.name
        && manifest.repo == node.pkg.repo
        && manifest.scope == node.pkg.scope
        && (manifest.sub_package == node.sub_package
            || crate::split::is_piece_of(node, manifest)
            || (node.sub_package.is_none()
                && manifest.sub_package.as_ref().is_some_and(|sub| {
                    subs().is_some_and(|subs| subs.contains(sub))
                })))
}

/// Whether two manifests describe the same installed build.
fn is_same_build(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    a.name == b.name
        && a.repo == b.repo
        && a.registry_handle == b.registry_handle
        && a.scope == b.scope
        && a.sub_package == b.sub_package
}

/// A line about the file at `path`, which `owners` have.
fn describe(path: &Path, owners: &[String]) -> String {
    if owners.is_empty() {
        format!("- {} (owned by no package)", path.display())
    } else {
        format!("- {} (owned by {})", path.display(), owners.join(", "))
    }
}

/// The files in the way, for programs.
fn details(files: &BTreeMap<PathBuf, Vec<String>>) -> Details {
    Details {
        files: files
            .iter()
            .map(|(path, owners)| BlockedFile {
                path: path.to_string_lossy().into_owned(),
                owners: owners.clone()
            })
            .collect(),
        ..Details::default()
    }
}

/// The error for files that may not be overwritten, each with its owners
/// (none for a file that belongs to no package).
pub(crate) fn refusal(
    files: impl IntoIterator<Item = (PathBuf, Vec<String>)>
) -> anyhow::Error {
    let files: BTreeMap<PathBuf, Vec<String>> = files.into_iter().collect();
    let lines: Vec<String> = files
        .iter()
        .map(|(path, owners)| describe(path, owners))
        .collect();
    let error = anyhow!(
        "File conflict: these files would be overwritten, which --yes does \
         not accept:\n{}\nMove them away or remove the package that owns \
         them, run this without --yes to be asked, or allow it with \
         --overwrite <GLOB>.",
        lines.join("\n")
    );
    Code::FileConflict.mark_with(error, details(&files))
}

/// The files and links the archive at `archive`, a build of `node`, installs
/// outside the package store.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, or a file would leave the
/// place it belongs to.
fn incoming_files(
    node: &InstallNode,
    archive: &Path
) -> Result<Vec<IncomingFile>> {
    let scope = node.pkg.scope;
    let Ok(manifest) = zoi_package::delta::read_manifest(archive) else {
        return legacy_incoming_files(node, archive);
    };
    let mut pkg = node.pkg.clone();
    narrow_backup_to_subs(&mut pkg, std::slice::from_ref(&node.sub_package));
    let backup: HashSet<String> = pkg
        .backup
        .iter()
        .flatten()
        .map(|entry| normalize_backup_entry(entry))
        .collect();
    let mut incoming = Vec::new();
    for sub in crate::private_lib::subs_for(node, &manifest) {
        let Some(mapping) = manifest
            .mappings
            .get(&sub)
            .and_then(|mapping| mapping.scopes.get(&scope))
        else {
            continue;
        };
        for file in &mapping.files {
            if file.dest.starts_with("${pkgstore}") {
                continue;
            }
            incoming.push(IncomingFile {
                tracked: file.dest.clone(),
                path: expand_pooled_path(&file.dest, Path::new(""), scope)?,
                link_target: None,
                digest: Some(file.hash.clone()),
                backup: backup.contains(&file.dest)
            });
        }
        for link in &mapping.symlinks {
            if link.link.starts_with("${pkgstore}") {
                continue;
            }
            incoming.push(IncomingFile {
                tracked: link.link.clone(),
                path: expand_pooled_path(&link.link, Path::new(""), scope)?,
                link_target: Some(link.target.clone()),
                digest: None,
                backup: false
            });
        }
    }
    Ok(incoming)
}

/// The path of an archive's entry in its parts, if it stays in the archive.
fn parts_of(path: &Path) -> Option<Vec<String>> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir | Component::RootDir))
        .map(|component| match component {
            Component::Normal(part) => {
                Some(part.to_string_lossy().into_owned())
            }
            _ => None
        })
        .collect()
}

/// [`incoming_files`] for an archive with a `data/` directory instead of a
/// pool.
///
/// # Errors
///
/// Returns an error if the archive cannot be read.
fn legacy_incoming_files(
    node: &InstallNode,
    archive: &Path
) -> Result<Vec<IncomingFile>> {
    let subs: Vec<String> = match (&node.sub_package, &node.pkg.sub_packages) {
        (Some(sub), _) => vec![sub.clone()],
        (None, Some(all)) => node.pkg.main_subs.clone().unwrap_or_else(|| {
            std::iter::once(String::new())
                .chain(all.iter().cloned())
                .collect()
        }),
        (None, None) => vec![String::new()]
    };
    let root = zoi_core::sysroot::apply_sysroot(PathBuf::from("/"));
    let home = utils::get_target_user_home();

    let file = fs::File::open(archive)?;
    let decoder = zstd::stream::read::Decoder::new(file)?;
    let mut incoming = Vec::new();
    // What the files hold, for the hard links to them that follow.
    let mut digests: HashMap<Vec<String>, String> = HashMap::new();
    for entry in tar::Archive::new(decoder).entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_hard_link() || kind.is_symlink()) {
            continue;
        }
        let parts = parts_of(&entry.path()?);
        let Some((data, rest)) = parts.as_deref().and_then(<[_]>::split_first)
        else {
            continue;
        };
        if data != "data" {
            continue;
        }
        let place = subs.iter().find_map(|sub| {
            let rest = if sub.is_empty() {
                rest
            } else {
                let (first, rest) = rest.split_first()?;
                (first == sub).then_some(rest)?
            };
            let (area, inside) = rest.split_first()?;
            let (placeholder, base) = match area.as_str() {
                "usrroot" => ("${usrroot}", &root),
                "usrhome" => ("${usrhome}", home.as_ref()?),
                _ => return None
            };
            (!inside.is_empty()).then(|| {
                let relative = inside.join("/");
                (format!("{placeholder}/{relative}"), base.join(relative))
            })
        });
        let Some((tracked, path)) = place else {
            continue;
        };
        let target = entry.link_name()?.map(std::borrow::Cow::into_owned);
        let digest = if kind.is_file() {
            let (_, hex) = hash::calculate_reader_hash(
                &mut entry,
                hash::DEFAULT_ALGORITHM
            )?;
            Some(hash::format_digest(hash::DEFAULT_ALGORITHM, &hex))
        } else if kind.is_hard_link() {
            target
                .as_deref()
                .and_then(parts_of)
                .and_then(|parts| digests.get(&parts).cloned())
        } else {
            None
        };
        if let (Some(parts), Some(digest)) = (&parts, &digest) {
            digests.insert(parts.clone(), digest.clone());
        }
        incoming.push(IncomingFile {
            tracked,
            path,
            link_target: target
                .filter(|_| kind.is_symlink())
                .map(|target| target.to_string_lossy().into_owned()),
            digest,
            backup: false
        });
    }
    Ok(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_counts_for_one_install() {
        let archive = Path::new("/no/such/archive-of-this-test.zpa");
        assert!(!take_settled(archive));
        settle(archive);
        settle(archive);
        assert!(take_settled(archive));
        assert!(take_settled(archive));
        assert!(!take_settled(archive));
    }

    #[test]
    fn a_refusal_names_files_and_owners() {
        let error = refusal([
            (PathBuf::from("/usr/bin/man"), vec!["man-db".to_string()]),
            (PathBuf::from("/etc/mine"), Vec::new())
        ])
        .to_string();
        assert!(error.contains("/usr/bin/man (owned by man-db)"), "{error}");
        assert!(error.contains("/etc/mine (owned by no package)"), "{error}");
        assert!(error.contains("--overwrite"), "{error}");
    }

    #[test]
    fn only_the_same_file_may_come_from_two_packages() {
        let file = |digest: &str, backup: bool| IncomingFile {
            tracked: "${usrroot}/etc/x".to_string(),
            path: PathBuf::from("/etc/x"),
            link_target: None,
            digest: Some(digest.to_string()),
            backup
        };
        let link = |target: &str| IncomingFile {
            link_target: Some(target.to_string()),
            digest: None,
            ..file("", false)
        };
        assert!(same_file(&file("a", false), &file("a", false)));
        assert!(!same_file(&file("a", false), &file("b", false)));
        assert!(!same_file(&file("a", true), &file("b", false)));
        assert!(same_file(&file("a", true), &file("b", true)));
        assert!(same_file(&link("a"), &link("a")));
        assert!(!same_file(&link("a"), &link("b")));
        assert!(!same_file(&link("a"), &file("a", false)));
    }
}
