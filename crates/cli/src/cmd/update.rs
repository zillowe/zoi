use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::IsTerminal as _;
use std::sync::Mutex;

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use dialoguer::MultiSelect;
use dialoguer::theme::ColorfulTheme;
use rayon::prelude::*;
use serde_json::json;
use zoi_core::progress::{self, Code, Phase, State};
use zoi_core::screen::{Live, Stage};

pub(crate) use self::security::advisory_change;
pub use self::security::set_security_only;
use self::security::{AdvisoryChange, security_only};
use crate::cmd::{listing, utils as cmd_utils, ux};
use crate::pkg::install::{pipeline, split};
use crate::pkg::merge::{carry_to_pieces, handle_backup_files};
use crate::pkg::uninstall::plan::Installed;
use crate::pkg::uninstall::unversioned_manifest_source;
use crate::pkg::{
    config, db, hooks, install, local, pin, resolve, transaction, types
};

mod security;

/// Outcome of attempting to update a single package.
///
/// The targeted `update` loop aggregates these so it can print one summary
/// for all requested packages instead of one per package.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateOutcome {
    /// The package was upgraded to a newer version.
    Updated,
    /// Nothing changed (already up to date, pinned, or a dry run).
    Skipped,
    /// The user did not want it.
    Refused
}

/// The packages a registry replaces and retires, read once per update.
struct RegistryMoves {
    /// Recipes that declare `replaces` or `sub_replaces`, with their entries.
    replacing: Vec<(
        types::Package,
        std::path::PathBuf,
        Vec<zoi_resolver::moved::ReplacesEntry>
    )>,
    /// The entries of the registry's `obsolete.yaml`.
    obsolete: Vec<zoi_resolver::moved::Obsolete>
}

/// What [`apply_moves_and_obsoletes`] did.
#[derive(Default)]
struct Moves {
    /// What went wrong with single packages, each already printed.
    problems: Vec<String>,
    /// The packages that are gone (or would be, in a dry run), each with the
    /// source of the installed package that took its place, if one did.
    gone: Vec<(types::InstallManifest, Option<String>)>,
    /// The packages that another one replaces or that are obsolete, but that
    /// stay.
    kept: Vec<types::InstallManifest>,
    /// The sources of those in `kept` that become a part of a package that is
    /// not split yet, which its own update does.
    waiting: Vec<String>
}

/// Whether `request` names the installed package `m`, whichever of its
/// sub-packages that is.
fn names_package(
    request: &resolve::PackageRequest,
    m: &types::InstallManifest
) -> bool {
    let is = |asked: Option<&String>, own: &str| {
        asked.is_none_or(|asked| asked.eq_ignore_ascii_case(own))
    };
    request.name.eq_ignore_ascii_case(&m.name)
        && is(request.repo.as_ref(), &m.repo)
        && is(request.handle.as_ref(), &m.registry_handle)
}

/// What is left to update of `names` after `moves`: a package that is gone
/// gives way to the one that took its place. Its old recipe can still be
/// published, so its name would be looked up as a package that is not
/// installed. One that stays without a recipe of its own has no update.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn names_after_moves(
    names: &[String],
    moves: &Moves,
    scope: Option<types::Scope>,
    yes: bool
) -> Result<Vec<String>> {
    if moves.gone.is_empty() && moves.kept.is_empty() {
        return Ok(names.to_vec());
    }
    let same = |a: &types::InstallManifest, b: &types::InstallManifest| {
        a.scope == b.scope
            && a.registry_handle == b.registry_handle
            && a.repo == b.repo
            && a.name == b.name
            && a.sub_package == b.sub_package
    };
    let mut installed = match scope {
        Some(s) => local::get_installed_manifests_in_scope(s)?,
        None => local::get_installed_packages()?
    };
    // In a dry run, they are still there.
    installed.retain(|m| !moves.gone.iter().any(|(old, _)| same(old, m)));

    let mut left: Vec<String> = Vec::new();
    let mut add = |name: &String| {
        if !left.contains(name) {
            left.push(name.clone());
        }
    };
    for name in names {
        let Ok(request) = resolve::parse_source_string(name) else {
            add(name);
            continue;
        };
        let is_named = |m: &types::InstallManifest| {
            names_package(&request, m)
                && request.sub_package.as_ref().is_none_or(|sub| {
                    m.sub_package.as_deref().is_some_and(|own| own == sub)
                })
        };
        // One of its sub-packages has another name now, at the new build: the
        // others still have to follow.
        let siblings: Vec<String> = moves
            .gone
            .iter()
            .filter(|(old, _)| is_named(old))
            .filter_map(|(old, successor)| {
                let own: Vec<String> = installed
                    .iter()
                    .filter(|m| same_package(m, old))
                    .map(unversioned_source)
                    .collect();
                own.contains(successor.as_ref()?).then(|| {
                    own.into_iter()
                        .filter(|source| Some(source) != successor.as_ref())
                        .collect::<Vec<_>>()
                })
            })
            .flatten()
            .collect();
        if !siblings.is_empty() {
            siblings.iter().for_each(&mut add);
            continue;
        }
        let mut still = installed.iter().filter(|m| is_named(m)).peekable();
        if still.peek().is_some() {
            let stays = still.all(|m| moves.kept.iter().any(|k| same(k, m)));
            let has_recipe = || {
                resolve::resolve_package_and_version(name, None, true, yes)
                    .is_ok_and(|(pkg, ..)| {
                        pkg.name.eq_ignore_ascii_case(&request.name)
                    })
            };
            if !stays || has_recipe() {
                add(name);
            }
            continue;
        }
        let mut was_named = false;
        for (_, successor) in moves.gone.iter().filter(|(m, _)| is_named(m)) {
            was_named = true;
            if let Some(successor) = successor {
                add(successor);
            }
        }
        if !was_named {
            add(name);
        }
    }
    Ok(left)
}

/// Moves installed packages that another package now replaces, and offers
/// to remove obsolete ones, before updating (see `zoi_resolver::moved`).
///
/// A replaced package (named by another recipe's `replaces`, within its
/// version range) is replaced by installing the new package, handing over
/// its dependents and install reason, and removing it; files the new package
/// installed over it are kept. An obsolete package (listed in its registry's
/// `obsolete.yaml`) is removed if nothing depends on it and the user agrees.
///
/// `only` restricts this to the named packages (a targeted update). With
/// `--download-only` nothing is replaced or removed: the archives of the
/// replacements are downloaded, so the offline update can install them.
///
/// Returns what became of them. Those something went wrong with stay as they
/// are, and the other updates go on.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn apply_moves_and_obsoletes(
    scope: Option<types::Scope>,
    only: Option<&[String]>,
    yes: bool,
    dry_run: bool
) -> Result<Moves> {
    use zoi_install::pubgrub::version_in_range;
    use zoi_resolver::moved::package_id;

    let installed = match scope {
        Some(s) => local::get_installed_manifests_in_scope(s)?,
        None => local::get_installed_packages()?
    };
    let requests: Option<Vec<resolve::PackageRequest>> = only.map(|names| {
        names
            .iter()
            .filter_map(|n| resolve::parse_source_string(n).ok())
            .collect()
    });
    let mut registries: HashMap<String, Option<RegistryMoves>> = HashMap::new();
    let mut done = Moves::default();
    // The steps after the packages run once, when all are moved. Until then
    // no transaction is committed: the removal of an old package belongs to
    // the one that installed the new.
    let batch = (!dry_run && !download_only())
        .then(crate::cmd::post_transaction::Batch::open);
    let mut installs = HashMap::new();

    for m in installed {
        if let Some(requests) = &requests
            && !requests.iter().any(|r| names_package(r, &m))
        {
            continue;
        }
        let moves =
            registries
                .entry(m.registry_handle.clone())
                .or_insert_with(|| {
                    let dir = resolve::registry_dir(&m.registry_handle).ok()?;
                    if !dir.is_dir() {
                        return None;
                    }
                    Some(RegistryMoves {
                        replacing: zoi_resolver::moved::replacing_packages(
                            &dir
                        ),
                        obsolete: zoi_resolver::moved::load_obsolete(&dir)
                            .unwrap_or_else(|e| {
                                eprintln!("{}: {e}", "Warning".yellow());
                                Vec::new()
                            })
                    })
                });
        let Some(moves) = moves else {
            continue;
        };
        let sub = m.sub_package.as_deref();
        let old_id = package_id(&m.repo, &m.name, sub);
        let in_range = |matcher: &zoi_resolver::moved::PackageMatcher| {
            matcher.names(&m.registry_handle, Some(&m.repo), &m.name, sub)
                && version_in_range(&m.version, matcher.version_req.as_deref())
        };

        if let Some(obsolete) =
            moves.obsolete.iter().find(|o| in_range(&o.matcher))
        {
            if download_only() {
                continue;
            }
            if keeps_locked(&m, &old_id, "is obsolete")? {
                done.kept.push(m);
                continue;
            }
            println!(
                "{} {} {} is obsolete{}: {}",
                "::".bold().yellow(),
                old_id.cyan(),
                m.version,
                obsolete
                    .date
                    .as_deref()
                    .map(|d| format!(" since {d}"))
                    .unwrap_or_default(),
                obsolete.reason
            );
            let installed = Installed::new(local::get_installed_packages()?)?;
            let dependents: Vec<String> = installed
                .needed_by(&m, &[])
                .iter()
                .map(local::installed_manifest_source)
                .collect();
            if let Some(why) = installed.protection().why(&m) {
                println!("   Kept: {why}.");
                done.kept.push(m);
            } else if !dependents.is_empty() {
                println!(
                    "   Kept, as other packages depend on it: {}",
                    dependents.join(", ")
                );
                done.kept.push(m);
            } else if dry_run {
                println!("   Would remove it.");
                done.gone.push((m, None));
            } else if !crate::pkg::utils::ask_for_confirmation(
                &format!("Remove {old_id}?"),
                yes
            ) {
                done.kept.push(m);
            } else if let Err(e) = crate::pkg::uninstall::run(
                &unversioned_manifest_source(&m),
                Some(m.scope),
                yes,
                false,
                false
            ) {
                eprintln!(
                    "{}: could not remove {old_id}: {e:#}",
                    "Error".red().bold()
                );
                done.problems
                    .push(format!("{old_id} was not removed: {e:#}"));
                done.kept.push(m);
            } else {
                done.gone.push((m, None));
            }
            continue;
        }

        let replacements: Vec<(&types::Package, Option<&str>)> = moves
            .replacing
            .iter()
            .filter_map(|(pkg, _, entries)| {
                let entry = entries.iter().find(|e| {
                    e.can_move(pkg, Some(&m.repo), &m.name, sub)
                        && in_range(&e.matcher)
                })?;
                Some((pkg, entry.new_sub(sub)))
            })
            .collect();
        if !replacements.is_empty()
            && keeps_locked(&m, &old_id, "was moved to another package")?
        {
            done.kept.push(m);
            continue;
        }
        let (new_pkg, new_sub) = match replacements.as_slice() {
            [] => continue,
            [replacement] => *replacement,
            several => {
                println!(
                    "{} {} {} was replaced by several packages: {}. Install \
                     the one you need, then remove it.",
                    "::".bold().yellow(),
                    old_id.cyan(),
                    m.version,
                    several
                        .iter()
                        .map(|(p, new_sub)| {
                            package_id(&p.repo, &p.name, *new_sub)
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                done.kept.push(m);
                continue;
            }
        };
        let new_id = package_id(&new_pkg.repo, &new_pkg.name, new_sub);
        println!(
            "{} {} {} was moved to {}.",
            "::".bold().yellow(),
            old_id.cyan(),
            m.version,
            new_id.green()
        );
        if dry_run {
            println!("   Would install {new_id} and remove {old_id}.");
            done.gone.push((m, None));
            continue;
        }
        if download_only() {
            let source = format!("#{}{}", m.registry_handle, new_id);
            if let Err(e) = resolve_new(&source, m.scope, yes)
                .and_then(|resolved| download_archives(&resolved))
            {
                eprintln!(
                    "{}: could not download {new_id}: {e:#}. {old_id} is \
                     replaced by the next update with a connection.",
                    "Warning".yellow().bold()
                );
            }
            continue;
        }
        if new_sub.is_some()
            && installed_replacement(&m, new_pkg, None)?
                .iter()
                .any(|new| new.sub_package.is_none())
        {
            println!(
                "   It waits for the update of {}, which is installed in one \
                 piece.",
                package_id(&new_pkg.repo, &new_pkg.name, None)
            );
            done.waiting.push(unversioned_manifest_source(&m));
            done.kept.push(m);
            continue;
        }
        if !crate::pkg::utils::ask_for_confirmation(
            &format!("Replace {old_id} with {new_id}?"),
            yes
        ) {
            done.kept.push(m);
            continue;
        }

        match replace_moved(&m, new_pkg, new_sub, &new_id, yes, &mut installs) {
            Ok(true) => {
                let successor = format!("#{}{new_id}", m.registry_handle);
                done.gone.push((m, Some(successor)));
            }
            Ok(false) => {
                println!("   Kept {old_id}: {new_id} is not installed.");
                done.kept.push(m);
            }
            Err(e) => {
                eprintln!(
                    "{}: could not replace {old_id} with {new_id}: {e:#}",
                    "Error".red().bold()
                );
                done.problems.push(format!(
                    "{old_id} was not replaced with {new_id}: {e:#}"
                ));
                done.kept.push(m);
            }
        }
    }
    if let Some(batch) = batch {
        done.problems.extend(batch.finish());
    }
    Ok(done)
}

/// Whether a lock (`zoi pin`) keeps `m`, whose ID is `id`, although it
/// `fate`: then says so. A lock has the name of its package, so it would not
/// hold what takes its place.
///
/// # Errors
///
/// Returns an error if the locks cannot be read.
fn keeps_locked(
    m: &types::InstallManifest,
    id: &str,
    fate: &str
) -> Result<bool> {
    let Some(lock) = pin::lock_for_scope(&m.name, m.scope)? else {
        return Ok(false);
    };
    println!(
        "{} {} {} {fate}, but stays: it is {}. '{}' lets the next update \
         change it.",
        "::".bold().yellow(),
        id.cyan(),
        m.version,
        lock.describe(),
        lock.unpin_command()
    );
    Ok(true)
}

/// Replaces the installed package `m` with `new_pkg` (sub-package
/// `new_sub`, `new_id` as a source): installs the replacement into the same
/// scope, hands the dependents and install reason over and removes `m`.
///
/// Returns whether it was replaced: not when the user declined the install,
/// and then `m` is left alone. Offline, a replacement whose archives are not
/// here is left for the next update with a connection.
///
/// `installs` has the transaction that installed each replacement so far, for
/// another package it replaces.
///
/// # Errors
///
/// Returns an error if the replacement cannot be resolved or installed, or
/// `m` cannot be removed.
fn replace_moved(
    m: &types::InstallManifest,
    new_pkg: &types::Package,
    new_sub: Option<&str>,
    new_id: &str,
    yes: bool,
    installs: &mut HashMap<(types::Scope, String), String>
) -> Result<bool> {
    let source = format!("#{}{}", m.registry_handle, new_id);
    if zoi_core::offline::is_offline() {
        let resolved = resolve_new(&source, m.scope, yes)?;
        let missing = install::plan::missing_offline(
            &resolved.graph.nodes,
            &resolved.plan
        );
        if !missing.is_empty() {
            println!(
                "   Its archives are not downloaded yet; it is replaced by \
                 the next update with a connection."
            );
            return Ok(false);
        }
    }

    // 1. Install the replacement into the same scope. Its `replaces` lets it
    //    take over the old package's files.
    let before = installed_replacement(m, new_pkg, new_sub)?;
    let install_scope = match m.scope {
        types::Scope::User => crate::cli::InstallScope::User,
        types::Scope::System => crate::cli::InstallScope::System,
        types::Scope::Project => crate::cli::InstallScope::Project
    };
    let outcome = crate::cmd::install::run(
        std::slice::from_ref(&source),
        None,
        false,
        false,
        yes,
        Some(install_scope),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        true,
        None
    )?;
    if outcome == crate::cmd::install::Outcome::Declined {
        return Ok(false);
    }
    let key = (m.scope, source);
    if outcome == crate::cmd::install::Outcome::Installed
        && let Some(id) = transaction::get_last_transaction_id()?
    {
        installs.insert(key.clone(), id);
    }
    let transaction = installs.get(&key).map(String::as_str);

    finish_replacement(m, new_pkg, new_sub, &before, yes, transaction)
}

/// The installed packages that are the replacement `new_pkg` (`new_sub`, or
/// any of its sub-packages) of `m`, in `m`'s scope.
///
/// # Errors
///
/// Returns an error if the installed packages of the scope cannot be read.
fn installed_replacement(
    m: &types::InstallManifest,
    new_pkg: &types::Package,
    new_sub: Option<&str>
) -> Result<Vec<types::InstallManifest>> {
    let mut installed = local::get_installed_manifests_in_scope(m.scope)?;
    installed.retain(|new| {
        new.name.eq_ignore_ascii_case(&new_pkg.name)
            && new.repo.eq_ignore_ascii_case(&new_pkg.repo)
            && new.registry_handle.eq_ignore_ascii_case(&m.registry_handle)
            && (new_sub.is_none() || new.sub_package.as_deref() == new_sub)
    });
    Ok(installed)
}

/// Hands the dependents of `m` over to its installed replacement, and its
/// install reason too, unless that was installed `before` and is there for a
/// reason of its own, then removes `m`: in `transaction`, the unfinished one
/// that installed the replacement, or in one of its own.
///
/// Returns `false`, changing nothing, when the replacement is not installed:
/// an install the user declines is not an error, and removing `m` then would
/// leave neither.
///
/// # Errors
///
/// Returns an error if the packages cannot be read or written, or `m` cannot
/// be removed.
pub fn finish_replacement(
    m: &types::InstallManifest,
    new_pkg: &types::Package,
    new_sub: Option<&str>,
    before: &[types::InstallManifest],
    yes: bool,
    transaction: Option<&str>
) -> Result<bool> {
    let replacement = installed_replacement(m, new_pkg, new_sub)?;
    if replacement.is_empty() {
        return Ok(false);
    }

    // 2. Hand over its dependents and install reason.
    let is_direct = |m: &types::InstallManifest| {
        matches!(m.reason, types::InstallReason::Direct)
    };
    let takes_reason = |new_manifest: &types::InstallManifest| {
        let sub = new_manifest.sub_package.as_deref();
        if before.iter().any(|new| new.sub_package.as_deref() == sub) {
            // What the user asked for stays that under its new name.
            is_direct(m)
                && !is_direct(new_manifest)
                && (new_sub.is_some() || split::is_main(new_pkg, sub))
        } else {
            !is_direct(m)
        }
    };
    let to = replacement
        .into_iter()
        .map(|new| {
            let takes_reason = takes_reason(&new);
            (new, takes_reason)
        })
        .collect();
    hand_over(m, to, new_pkg)?;

    // 3. Remove the old package; files the replacement owns are kept. They can
    //    be in any of its sub-packages.
    let successors = installed_replacement(m, new_pkg, None)?;
    remove_moved(m, successors, transaction, yes)?;
    Ok(true)
}

/// What the packages that take the place of another one get from it in the
/// store. Run as root through `zoi helper hand-over` when that needs it.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct HandOver {
    /// The package that is replaced.
    pub from: types::InstallManifest,
    /// The installed ones that take its place, each with whether it is there
    /// for the same reason from now on.
    pub to: Vec<(types::InstallManifest, bool)>
}

/// Gives the dependents of `from` to the installed packages `to` that take its
/// place, builds of `new_pkg`, and its install reason to those that say so.
///
/// # Errors
///
/// Returns an error if the store cannot be read or written, or the root helper
/// fails.
fn hand_over(
    from: &types::InstallManifest,
    to: Vec<(types::InstallManifest, bool)>,
    new_pkg: &types::Package
) -> Result<()> {
    let work = HandOver {
        from: from.clone(),
        to
    };
    if zoi_core::utils::system_scope_needs_escalation(from.scope) {
        crate::pkg::helper::run_helper_as_root("hand-over", &work)?;
    } else {
        hand_over_in_store(&work)?;
    }
    for (new, _) in work.to.iter().filter(|(_, takes_reason)| *takes_reason) {
        if let Ok(conn) = db::open_connection("local") {
            let mut db_pkg = new_pkg.clone();
            db_pkg.scope = from.scope;
            db_pkg.sub_package.clone_from(&new.sub_package);
            let _ = db::update_package(
                &conn,
                &db_pkg,
                &new.registry_handle,
                Some(from.scope),
                new.sub_package.as_deref(),
                Some(&from.reason)
            );
        }
        let _ = crate::pkg::recorder::update_package_reason(new, &from.reason);
    }
    Ok(())
}

/// Refuses packages of another scope than the system's for a root helper. The
/// user can write the store of those, which would tell root what to change.
///
/// # Errors
///
/// Returns an error if one of `manifests` is of another scope.
pub(crate) fn check_system_scope<'a>(
    manifests: impl IntoIterator<Item = &'a types::InstallManifest>
) -> Result<()> {
    for manifest in manifests {
        if manifest.scope != types::Scope::System {
            return Err(anyhow!(
                "'{}' is no system package, and only those are changed as root",
                manifest_label(manifest)
            ));
        }
    }
    Ok(())
}

/// [`hand_over_in_store`] for `zoi helper hand-over`.
///
/// # Errors
///
/// Returns an error as that does, or, changing nothing, if one of the packages
/// is of another scope than the system's.
pub fn hand_over_as_root(work: &HandOver) -> Result<()> {
    check_system_scope(
        std::iter::once(&work.from).chain(work.to.iter().map(|(new, _)| new))
    )?;
    hand_over_in_store(work)
}

/// The part of [`hand_over`] that writes the store. What is written is what
/// the store says of the packages; `work` only names them.
///
/// # Errors
///
/// Returns an error, changing nothing, if one of them is not in the store at
/// that build, or the new ones are of another scope, another package of
/// another registry or not installed; or if the store cannot be read or
/// written.
pub fn hand_over_in_store(work: &HandOver) -> Result<()> {
    let from = stored_build(&work.from)?;
    let mut to = Vec::new();
    for (new, takes_reason) in &work.to {
        let installed = crate::pkg::uninstall::installed_build(new)
            .filter(|build| {
                build.scope == from.scope
                    && (build
                        .registry_handle
                        .eq_ignore_ascii_case(&from.registry_handle)
                        || local::is_from_another_registry(build, &from))
                    && crate::pkg::uninstall::same_build(build, new)
            })
            .ok_or_else(|| {
                anyhow!(
                    "'{}' {} is not installed and cannot take the place of \
                     '{}'",
                    manifest_label(new),
                    new.store_version(),
                    manifest_label(&from)
                )
            })?;
        to.push((installed, *takes_reason));
    }
    let package_dir = |m: &types::InstallManifest| {
        local::get_package_dir(m.scope, &m.registry_handle, &m.repo, &m.name)
    };
    let old_dir = package_dir(&from)?;
    let dependents = local::get_dependents(&old_dir)?;
    for (new, takes_reason) in to {
        let new_dir = package_dir(&new)?;
        if new_dir != old_dir {
            for dependent in &dependents {
                local::add_dependent(&new_dir, dependent)?;
            }
        }
        if takes_reason {
            local::update_manifest_reason(&new, from.reason.clone())?;
        }
    }
    Ok(())
}

/// Removes the builds from other registries of the packages that
/// `transaction` installed, whose files those have now: their dependents and
/// configuration go to the new ones first. Else both would count as installed.
///
/// # Errors
///
/// Returns an error if one cannot be removed or the log cannot be written:
/// the transaction is for the caller to undo.
pub(crate) fn remove_from_other_registries(
    transaction: &Mutex<types::Transaction>,
    yes: bool
) -> Result<()> {
    let lock = || {
        transaction
            .lock()
            .map_err(|e| anyhow!("mutex poisoned: {e}"))
    };
    let changed: Vec<_> = lock()?
        .operations
        .iter()
        .filter_map(|operation| match operation {
            types::TransactionOperation::Install { manifest } => {
                Some((manifest.clone(), None))
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => Some((new_manifest.clone(), Some(old_manifest.clone()))),
            types::TransactionOperation::Uninstall { .. } => None
        })
        .collect();
    for (new, replaced) in changed {
        let builds = local::installed_from_any_registry(
            &new.name,
            &new.repo,
            new.sub_package.as_deref(),
            new.scope,
            &new.registry_handle
        )?;
        for old in builds
            .iter()
            .filter(|old| local::is_from_another_registry(old, &new))
        {
            let pending = transaction::removal_pending(old)?;
            transaction::record_pending(&mut *lock()?, pending.clone())?;
            hand_over(
                old,
                vec![((*new).clone(), false)],
                &types::Package::default()
            )?;
            hand_over_configuration(old, vec![(*new).clone()])?;
            crate::pkg::uninstall::remove_replaced(old, yes, true)?;
            // The removal took what a kernel had of its modules.
            crate::cmd::post_transaction::restore_replaced_kernel(old);
            if replaced.as_ref().is_some_and(|r| same_package(r, old)) {
                // Undoing the upgrade brings it back.
                transaction::clear_pending(&mut *lock()?, &pending)?;
            } else {
                transaction::record_operation(
                    &mut *lock()?,
                    types::TransactionOperation::Uninstall {
                        manifest: Box::new(old.clone())
                    }
                )?;
            }
        }
    }
    Ok(())
}

/// What the store says of the build `manifest` names.
///
/// # Errors
///
/// Returns an error if the store does not have it, or it cannot be read.
fn stored_build(
    manifest: &types::InstallManifest
) -> Result<types::InstallManifest> {
    let (dir, _) = version_dirs(manifest, manifest)?;
    let path =
        local::find_store_manifest(&dir, manifest.sub_package.as_deref())
            .ok_or_else(|| {
                anyhow!(
                    "'{}' {} is not in the store",
                    manifest_label(manifest),
                    manifest.store_version()
                )
            })?;
    local::read_store_manifest(&path)
}

/// Removes `m`, whose place `successors` have taken, after giving them its
/// configuration, and records that in `transaction` (see
/// [`finish_replacement`]). If that fails halfway, the transaction is undone.
///
/// # Errors
///
/// Returns an error if the package cannot be removed, the log cannot be
/// written or a step after it fails.
fn remove_moved(
    m: &types::InstallManifest,
    successors: Vec<types::InstallManifest>,
    transaction: Option<&str>,
    yes: bool
) -> Result<()> {
    let batch = crate::cmd::post_transaction::Batch::open();
    // Ctrl+C from here on waits until it is whole again.
    let _interrupts = crate::interrupt::start_change();
    let mut tx = match transaction {
        Some(id) => transaction::resume(id)?,
        None => transaction::begin()?
    };
    let pending = transaction::removal_pending(m)?;
    transaction::record_pending(&mut tx, pending.clone())?;
    let missing = transaction::undo::missing_files(m);
    let removed = hand_over_configuration(m, successors)
        .and_then(|()| crate::pkg::uninstall::remove_replaced(m, yes, false));
    if let Err(e) = removed {
        if transaction::undo::missing_files(m) != missing {
            // What went comes back, and the new package goes.
            return Err(match crate::cmd::post_transaction::rollback(&tx.id) {
                Ok(_) => e,
                Err(undo) => e.context(format!("it was not undone: {undo:#}"))
            });
        }
        transaction::clear_pending(&mut tx, &pending)?;
        if transaction.is_some() {
            transaction::record_in_place(&tx.id)?;
        } else {
            transaction::delete_log(&tx.id)?;
        }
        return Err(e);
    }
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(m.clone())
        }
    )?;
    transaction::record_in_place(&tx.id)?;
    // The hooks for a removal are for what is really gone.
    let mut files = m.installed_files.clone();
    files.retain(|file| {
        zoi_core::utils::expand_placeholders(
            file,
            std::path::Path::new(""),
            m.scope
        )
        .is_ok_and(|path| std::fs::symlink_metadata(path).is_err())
    });
    let mut problems = batch.add(
        m.scope,
        zoi_hooks::global::HookTargets {
            operation: "remove".to_string(),
            files: files.into_iter().collect(),
            packages: vec![m.name.clone()]
        }
    );
    if transaction.is_none() {
        crate::cmd::post_transaction::commit(&tx.id)?;
    }
    problems.extend(batch.finish());
    if problems.is_empty() {
        return Ok(());
    }
    Err(crate::cmd::post_transaction::failure(
        "The package was replaced",
        &problems
    ))
}

/// Gives the configuration files of `old` to the installed packages that
/// replace it, if there are any and it is still installed itself: its
/// removal was interrupted and is about to be finished.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or a file
/// cannot be read or written.
pub(crate) fn hand_over_to_installed(
    old: &types::InstallManifest
) -> Result<()> {
    let is_there = crate::pkg::uninstall::installed_build(old)
        .is_some_and(|build| crate::pkg::uninstall::same_build(&build, old));
    if !is_there {
        return Ok(());
    }
    let mut successors = local::get_installed_manifests_in_scope(old.scope)?;
    successors.retain(|new| zoi_resolver::moved::is_replaced_by(old, new));
    if successors.is_empty() {
        return Ok(());
    }
    hand_over_configuration(old, successors)
}

/// Gives the configuration files of `old` that `successors` have now to them,
/// as an upgrade does, as root when the store needs it.
///
/// # Errors
///
/// Returns an error if a file cannot be read or written.
fn hand_over_configuration(
    old: &types::InstallManifest,
    successors: Vec<types::InstallManifest>
) -> Result<()> {
    let work = FinishUpgrade {
        upgrades: successors
            .into_iter()
            .map(|new| (old.clone(), new))
            .collect(),
        rollback: None,
        hooks: None,
        quiet: true,
        write_reasons: false,
        moved: true
    };
    if zoi_core::utils::system_scope_needs_escalation(old.scope) {
        crate::pkg::helper::run_helper_as_root("finish-upgrade", &work)
    } else {
        finish_upgrades_in_store(&work)
    }
}

/// The version directories of `old` and `new` in the store.
///
/// # Errors
///
/// Returns an error if the store cannot be determined.
fn version_dirs(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    let dir = |m: &types::InstallManifest| {
        local::get_package_version_dir(
            m.scope,
            &m.registry_handle,
            &m.repo,
            &m.name,
            &m.store_version()
        )
    };
    Ok((dir(old)?, dir(new)?))
}

/// Where the tracked `file` of a package in `version_dir` is.
fn place_in(
    file: &str,
    version_dir: &std::path::Path,
    scope: types::Scope
) -> Result<std::path::PathBuf> {
    let path = zoi_core::utils::expand_placeholders(file, version_dir, scope)?;
    Ok(path.into())
}

/// Whether what is at `path` is not what `manifest` installed as `file`.
fn is_changed(
    manifest: &types::InstallManifest,
    file: &str,
    path: &std::path::Path
) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let installed = manifest
        .file_digests
        .as_ref()
        .and_then(|digests| digests.get(file));
    match installed {
        Some(digest) => {
            !meta.is_file()
                || zoi_core::hash::file_digest(path)
                    .is_ok_and(|now| &now != digest)
        }
        // A link was installed, and is a file now.
        None => meta.is_file()
    }
}

/// Carries the configuration files of the replaced package `old` that `new`
/// has over to it, as an upgrade does with those of the old build.
///
/// # Errors
///
/// Returns an error if a path cannot be expanded or a directory created.
fn move_configuration(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) -> Result<()> {
    use zoi_install::pkg_install::normalize_backup_entry;

    let (old_dir, new_dir) = version_dirs(old, new)?;
    let entries = |m: &types::InstallManifest| -> HashSet<String> {
        let files = m.backup.iter().flatten();
        files.map(|file| normalize_backup_entry(file)).collect()
    };
    let was = entries(old);
    let mut files = Vec::new();
    for file in was.union(&entries(new)) {
        if !new.installed_files.contains(file)
            || !old.installed_files.contains(file)
        {
            continue;
        }
        // There is no pristine copy of one that was no configuration.
        if was.contains(file)
            || is_changed(old, file, &place_in(file, &old_dir, old.scope)?)
        {
            files.push(file.clone());
        }
    }
    files.sort();
    handle_backup_files(&old_dir, &new_dir, &files, old.scope)?;
    for file in files.iter().filter(|f| f.starts_with("${pkgstore}")) {
        let _ = std::fs::remove_file(place_in(file, &old_dir, old.scope)?);
    }
    Ok(())
}

/// Lists the configuration files of `old` that the user changed and that
/// `new` has, but not in its `backup`, in the manifest of `new`: they were
/// kept, and later updates and the removal have to keep them too.
///
/// # Errors
///
/// Returns an error if the manifest cannot be read or written.
fn keep_as_configuration(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) -> Result<()> {
    use zoi_install::pkg_install::normalize_backup_entry;

    let (_, new_dir) = version_dirs(old, new)?;
    let known: HashSet<String> = new
        .backup
        .iter()
        .flatten()
        .map(|file| normalize_backup_entry(file))
        .collect();
    let mut kept = Vec::new();
    for entry in old.backup.iter().flatten() {
        let file = normalize_backup_entry(entry);
        if !known.contains(&file)
            && new.installed_files.contains(&file)
            && is_changed(new, &file, &place_in(&file, &new_dir, new.scope)?)
        {
            kept.push(file);
        }
    }
    if kept.is_empty() {
        return Ok(());
    }
    let path = local::find_store_manifest(&new_dir, new.sub_package.as_deref())
        .ok_or_else(|| anyhow!("{} has no manifest", manifest_label(new)))?;
    let mut manifest = local::read_store_manifest(&path)?;
    manifest.backup.get_or_insert_default().extend(kept);
    local::write_manifest(&manifest)
}

/// The installed build among `targets` (the packages an upgrade replaces)
/// that `node`, one of `nodes`, is the new build of, if any. A package that was
/// split since has one, too: the first of what a request for it installs
/// (`main_subs`) that is not installed yet.
fn target_of<'a>(
    node: &install::resolver::InstallNode,
    nodes: &HashMap<String, install::resolver::InstallNode>,
    targets: &'a [types::InstallManifest]
) -> Option<&'a types::InstallManifest> {
    own_target(node, targets).or_else(|| {
        whole_target(node, targets).filter(|_| {
            split::stands_for_whole(node, nodes.values(), |other| {
                own_target(other, targets).is_some()
            })
        })
    })
}

/// The installed build among `targets` of the very (sub-)package `node`
/// installs, if there is one.
fn own_target<'a>(
    node: &install::resolver::InstallNode,
    targets: &'a [types::InstallManifest]
) -> Option<&'a types::InstallManifest> {
    let matches = |t: &&types::InstallManifest| {
        t.name.eq_ignore_ascii_case(&node.pkg.name)
            && t.repo.eq_ignore_ascii_case(&node.pkg.repo)
            && t.sub_package == node.sub_package
    };
    // Two registries can have a repository and package of the same name.
    targets
        .iter()
        .filter(matches)
        .find(|t| from_registry_of(node, t))
        .or_else(|| targets.iter().find(matches))
}

/// Whether the update of `old` needs `node`: it is its new build or, for a
/// package that was split since, one of what a request for it installs.
fn is_build_of(
    node: &install::resolver::InstallNode,
    old: &types::InstallManifest
) -> bool {
    own_target(node, std::slice::from_ref(old)).is_some()
        || (split::is_piece_of(node, old)
            && split::is_main(&node.pkg, node.sub_package.as_deref()))
}

/// The installed build among `targets` that is the package in one piece, from
/// before `node` was split off, if there is one. All its sub-packages in the
/// update take its place together.
fn whole_target<'a>(
    node: &install::resolver::InstallNode,
    targets: &'a [types::InstallManifest]
) -> Option<&'a types::InstallManifest> {
    targets.iter().find(|t| split::is_piece_of(node, t))
}

/// Whether `node` comes from the registry `manifest` was installed from.
fn from_registry_of(
    node: &install::resolver::InstallNode,
    manifest: &types::InstallManifest
) -> bool {
    manifest
        .registry_handle
        .eq_ignore_ascii_case(&node.registry_handle)
}

/// Whether two installed builds are of the same package, in the same scope:
/// the same one, or two of its sub-packages.
fn same_package(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    a.scope == b.scope
        && a.registry_handle.eq_ignore_ascii_case(&b.registry_handle)
        && a.repo.eq_ignore_ascii_case(&b.repo)
        && a.name.eq_ignore_ascii_case(&b.name)
}

/// `name` or `name:sub`, for messages.
fn manifest_label(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    }
}

/// The installed builds in `scope` that a request to update `new_pkg` from
/// the registry `handle` means: the sub-package it names (`sub`), or, when
/// it names none, the package itself. For a split package that is its
/// default sub-package if installed, else any installed one: an upgrade
/// takes the other installed sub-packages along (see [`upgrade_targets`]).
///
/// # Errors
///
/// Returns an error if the installed packages of the scope cannot be read.
pub fn installed_to_update(
    sub: Option<&str>,
    new_pkg: &types::Package,
    handle: &str,
    scope: types::Scope
) -> Result<Vec<types::InstallManifest>> {
    let mut installed = local::get_installed_manifests_in_scope(scope)?;
    installed.retain(|m| {
        m.name.eq_ignore_ascii_case(&new_pkg.name)
            && m.repo.eq_ignore_ascii_case(&new_pkg.repo)
            && m.registry_handle.eq_ignore_ascii_case(handle)
    });
    let of_sub = |wanted: Option<&str>| -> Vec<types::InstallManifest> {
        installed
            .iter()
            .filter(|m| m.sub_package.as_deref() == wanted)
            .cloned()
            .collect()
    };
    if sub.is_some() {
        return Ok(of_sub(sub));
    }
    for wanted in [None, new_pkg.effective_sub_package(None)] {
        let found = of_sub(wanted);
        if !found.is_empty() {
            return Ok(found);
        }
    }
    installed.sort_by(|a, b| a.sub_package.cmp(&b.sub_package));
    installed.truncate(1);
    Ok(installed)
}

/// The installations an upgrade of the installed package `manifest`
/// replaces: `manifest` itself and, for a sub-package of a split package,
/// every other sub-package of that package installed in the same scope that
/// `new_pkg` (its new version, at `new_version`) still provides and is
/// newer for.
///
/// The sub-packages of a package share its store directory and its single
/// `latest` link, so they are upgraded together: upgrading one alone would
/// point `latest` at a version directory without the others, hiding them.
///
/// # Errors
///
/// Returns an error if the installed packages of the scope cannot be read.
pub fn upgrade_targets(
    manifest: &types::InstallManifest,
    new_pkg: &types::Package,
    new_version: &str
) -> Result<Vec<types::InstallManifest>> {
    let mut targets = vec![manifest.clone()];
    if manifest.sub_package.is_none() {
        return Ok(targets);
    }
    for sibling in local::get_installed_manifests_in_scope(manifest.scope)? {
        let Some(sub) = &sibling.sub_package else {
            continue;
        };
        if sibling.sub_package == manifest.sub_package
            || !sibling.name.eq_ignore_ascii_case(&manifest.name)
            || !sibling.repo.eq_ignore_ascii_case(&manifest.repo)
            || !sibling
                .registry_handle
                .eq_ignore_ascii_case(&manifest.registry_handle)
            || new_pkg
                .sub_packages
                .as_ref()
                .is_some_and(|subs| !subs.contains(sub))
            || !zoi_core::version::is_newer(
                zoi_core::version::FullVersion::new(
                    sibling.epoch,
                    &sibling.version,
                    &sibling.revision
                ),
                zoi_core::version::FullVersion::new(
                    new_pkg.epoch,
                    new_version,
                    &new_pkg.revision
                )
            )
        {
            continue;
        }
        targets.push(sibling);
    }
    Ok(targets)
}

/// The request for the installed package `manifest`, without a version:
/// `#handle@repo/name[:sub]`.
fn unversioned_source(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!(
            "#{}@{}/{}:{sub}",
            manifest.registry_handle, manifest.repo, manifest.name
        ),
        None => format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        )
    }
}

/// Keeps the install reason of the build an upgrade replaced (`old`) on
/// the new build `new`: in its manifest, its lockfile entry and `new`
/// itself. The installer records the resolver's reason, and the resolver
/// makes every package it is asked for a direct install, which would turn
/// each upgraded dependency into an explicitly installed package.
pub fn keep_install_reason(
    old: &types::InstallManifest,
    new: &mut types::InstallManifest
) {
    if new.reason == old.reason {
        return;
    }
    new.reason = old.reason.clone();
    // Without root the system store is written by `zoi helper
    // finish-upgrade` (see `finish_upgrades`).
    if zoi_core::utils::system_scope_needs_escalation(new.scope) {
        return;
    }
    write_install_reason(new, &old.reason);
}

/// Writes `new`'s (kept) install reason to its manifest and lockfile entry.
fn write_install_reason(
    new: &types::InstallManifest,
    reason: &types::InstallReason
) {
    if let Err(e) = local::write_manifest(new) {
        eprintln!(
            "{}: could not keep the install reason of '{}': {e}",
            "Warning".yellow(),
            manifest_label(new)
        );
    }
    let _ = crate::pkg::recorder::update_package_reason(new, reason);
}

/// Removes the dependent links the replaced build `old` recorded on its
/// dependencies (`#handle@repo/name[:sub]@old-version`); the new build
/// linked itself when it was installed. A build of the same version (a new
/// revision) has the same link, which is kept.
pub fn unlink_old_build(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) {
    let old_id = local::installed_manifest_source(old);
    if old_id.eq_ignore_ascii_case(&local::installed_manifest_source(new)) {
        return;
    }
    for dependency in &old.installed_dependencies {
        let Some(source) = dependency.strip_prefix("zoi:") else {
            continue;
        };
        let Ok(mut request) = resolve::parse_source_string(source) else {
            continue;
        };
        request.version_spec = None;
        let Ok(installed) =
            local::find_installed_manifests_matching(&request, old.scope)
        else {
            continue;
        };
        for dep in installed {
            if let Ok(dir) = local::get_package_dir(
                dep.scope,
                &dep.registry_handle,
                &dep.repo,
                &dep.name
            ) {
                let _ = local::remove_dependent(&dir, &old_id);
            }
        }
    }
}

/// An installed build and the one that replaced it.
type Replaced = (types::InstallManifest, types::InstallManifest);

/// Where the pipeline prepares a package that is installed by `action`.
fn lane_of(action: &install::plan::InstallAction) -> pipeline::Lane {
    match action {
        install::plan::InstallAction::DownloadAndInstall(_) => {
            pipeline::Lane::Download
        }
        _ => pipeline::Lane::Jobs
    }
}

/// Installs an upgrade's dependency graph in `transaction`.
///
/// Each node is recorded as pending before it is installed, then as an
/// operation: an upgrade of the installed build among `targets` it
/// replaces, or an install for a package the upgrade adds (a new
/// dependency), so rolling the transaction back removes what it added as
/// well as restoring what it replaced. Upgraded packages keep their install
/// reason (see [`keep_install_reason`]).
///
/// Packages in `prepared` are installed from what is there; the others are
/// downloaded and verified (or built) first. `before` runs right before a
/// build among `targets` is replaced.
///
/// Returns each replaced build with its new one.
///
/// # Errors
///
/// Returns an error if a package fails to install, the transaction log
/// cannot be written, or a target got no new build; what was installed is
/// recorded, for the caller to roll back.
fn install_upgrade_graph(
    graph: &install::resolver::DependencyGraph,
    install_plan: &HashMap<String, install::plan::InstallAction>,
    targets: &[types::InstallManifest],
    prepared: &HashMap<String, install::installer::PreparedNode>,
    transaction: &Mutex<types::Transaction>,
    before: &(dyn Fn(&types::InstallManifest) -> Result<()> + Sync),
    live: &Live,
    yes: bool,
    verbose: bool
) -> Result<Vec<Replaced>> {
    let lock = || {
        transaction
            .lock()
            .map_err(|e| anyhow!("mutex poisoned: {e}"))
    };
    let node = |pkg_id: &str| {
        graph.nodes.get(pkg_id).ok_or_else(|| {
            anyhow!("Package node '{pkg_id}' missing from graph")
        })
    };
    let action = |pkg_id: &str| {
        install_plan
            .get(pkg_id)
            .ok_or_else(|| anyhow!("Install action missing for '{pkg_id}'"))
    };
    // Each package is downloaded, verified and installed as soon as it and
    // its dependencies are ready (see `zoi_install::pipeline`); a system
    // upgrade verifies every archive before changing anything.
    let order = graph.install_order();
    let mut tasks: Vec<pipeline::Task> = graph
        .nodes
        .keys()
        .filter_map(|id| {
            let lane = if prepared.contains_key(id) {
                pipeline::Lane::Jobs
            } else {
                lane_of(install_plan.get(id)?)
            };
            Some(pipeline::Task {
                id: id.clone(),
                deps: order
                    .get(id)
                    .map(|deps| deps.iter().cloned().collect())
                    .unwrap_or_default(),
                lane,
                size: install_plan
                    .get(id)
                    .map_or(0, install::plan::InstallAction::size)
            })
        })
        .collect();
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let gate = if graph
        .nodes
        .values()
        .any(|node| node.pkg.scope == types::Scope::System)
        || targets.iter().any(|t| t.scope == types::Scope::System)
    {
        pipeline::Gate::VerifyFirst
    } else {
        pipeline::Gate::Overlap
    };
    let upgrades = Mutex::new(Vec::new());
    let _journals = install::journal::keep_files();
    // The packages that were split since whose replacement has begun.
    let begun: Mutex<Vec<types::InstallManifest>> = Mutex::new(Vec::new());
    pipeline::run(
        &tasks,
        gate,
        pipeline::Workers::from_config(),
        |pkg_id| {
            if let Some(ready) = prepared.get(pkg_id) {
                return Ok(ready.clone());
            }
            install::installer::prepare_node(
                node(pkg_id)?,
                action(pkg_id)?,
                Some(live),
                None,
                verbose,
                false
            )
        },
        |_| Ok(pipeline::Order::new()),
        |pkg_id, prepared| {
            let node = node(pkg_id)?;
            let target = target_of(node, &graph.nodes, targets);
            // Every sub-package of a package that was split replaces it.
            let whole = whole_target(node, targets);
            let replaced = target.or(whole);
            if let Some(whole) = whole {
                // Its hooks run before the first of them.
                let mut begun =
                    begun.lock().map_err(|e| anyhow!("mutex poisoned: {e}"))?;
                if !begun.iter().any(|old| same_package(old, whole)) {
                    before(whole)?;
                    split::remember(whole, &node.store_version());
                    begun.push(whole.clone());
                }
            } else if let Some(old) = target {
                before(old)?;
            }
            let node = &whole.map_or(Cow::Borrowed(node), |whole| {
                Cow::Owned(split::with_reason_of(node, whole))
            });
            let intent = if replaced.is_some() {
                "upgrade"
            } else {
                "install"
            };
            transaction::record_pending_of(transaction, node.pending(intent)?)?;
            let mut installed = install::installer::install_prepared_node(
                node,
                &prepared,
                Some(live),
                yes,
                true,
                true,
                verbose
            )?;
            crate::cmd::messages::note(node, replaced);
            if let Some(old) = replaced {
                crate::cmd::post_transaction::restore_replaced_kernel(old);
                if target.is_some() {
                    keep_install_reason(old, &mut installed);
                }
                transaction::record_operation(
                    &mut *lock()?,
                    types::TransactionOperation::Upgrade {
                        old_manifest: Box::new(old.clone()),
                        new_manifest: Box::new(installed.clone())
                    }
                )?;
                if target.is_some() {
                    upgrades
                        .lock()
                        .map_err(|e| anyhow!("mutex poisoned: {e}"))?
                        .push((old.clone(), installed));
                }
            } else {
                transaction::record_operation(
                    &mut *lock()?,
                    types::TransactionOperation::Install {
                        manifest: Box::new(installed)
                    }
                )?;
            }
            Ok(())
        }
    )
    .map_err(pipeline::failures_to_error)?;
    let upgrades = upgrades
        .into_inner()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
    if let Some(missing) = targets.iter().find(|t| {
        !upgrades.iter().any(|(old, _)| {
            same_package(old, t) && old.sub_package == t.sub_package
        })
    }) {
        return Err(anyhow!(
            "no new version of '{}' was installed",
            manifest_label(missing)
        ));
    }
    Ok(upgrades)
}

/// What is left to do once an upgrade of one package (its sub-packages
/// included) is committed: the changed configuration is carried over, the
/// replaced builds' dependent links are removed, the database records the
/// new builds with their old install reasons, old versions are cleaned up
/// and the post-upgrade hooks run.
///
/// # Errors
///
/// Returns an error if the configuration cannot be carried over, old
/// versions cannot be cleaned up, or a post-upgrade hook fails.
fn finish_upgrades(
    upgrades: &[Replaced],
    new_pkg: &types::Package,
    quiet: bool
) -> Result<()> {
    let store_work = FinishUpgrade {
        upgrades: upgrades.to_vec(),
        rollback: new_pkg.rollback,
        hooks: new_pkg.hooks.clone(),
        quiet,
        write_reasons: false,
        moved: false
    };
    // Before the old build goes: it says who asked for it.
    for (old, new) in upgrades {
        if split::is_piece_of_installed(new, old) {
            take_over_reason(old, new_pkg)?;
        }
    }
    let escalate = upgrades.iter().any(|(_, new)| {
        zoi_core::utils::system_scope_needs_escalation(new.scope)
    });
    let finished = if escalate {
        crate::pkg::helper::run_helper_as_root(
            "finish-upgrade",
            &FinishUpgrade {
                write_reasons: true,
                ..store_work
            }
        )
    } else {
        finish_upgrades_in_store(&store_work)
    };

    for (old_manifest, new_manifest) in upgrades {
        if let Ok(conn) = db::open_connection("local") {
            let _ = db::update_package(
                &conn,
                new_pkg,
                &new_manifest.registry_handle,
                Some(new_manifest.scope),
                new_manifest.sub_package.as_deref(),
                Some(&old_manifest.reason)
            );
        }
    }
    finished.map_err(|e| match upgrades.first() {
        Some((_, new)) => {
            anyhow!("{e:#}{}", crate::cmd::failed_hooks::advice(new))
        }
        None => e
    })
}

/// Finishes the upgrades of the interrupted `transaction`, whose packages are
/// in place: what [`finish_upgrades`] does, for those still installed.
///
/// # Errors
///
/// Returns an error that names the first package it fails for; the others are
/// finished.
pub fn finish_interrupted(transaction: &types::Transaction) -> Result<()> {
    let mut packages: Vec<Vec<Replaced>> = Vec::new();
    for operation in &transaction.operations {
        let types::TransactionOperation::Upgrade {
            old_manifest,
            new_manifest
        } = operation
        else {
            continue;
        };
        // Of the sub-packages a package was split into, one that stands for
        // it has the changes that are carried over.
        let is_piece = split::is_piece_of_installed(new_manifest, old_manifest);
        if is_piece
            && (!split::is_installed_main(new_manifest)
                || packages.iter().flatten().any(|(old, _)| {
                    same_package(old, old_manifest) && old.sub_package.is_none()
                }))
        {
            continue;
        }
        let stays = crate::pkg::uninstall::installed_build(new_manifest)
            .is_some_and(|build| {
                crate::pkg::uninstall::same_build(&build, new_manifest)
            });
        if !stays {
            continue;
        }
        let upgrade = ((**old_manifest).clone(), (**new_manifest).clone());
        let known = packages.iter_mut().find(|done| {
            done.first()
                .is_some_and(|(_, new)| same_package(new, new_manifest))
        });
        match known {
            Some(done) => done.push(upgrade),
            None => packages.push(vec![upgrade])
        }
    }
    let mut result = Ok(());
    for upgrades in &packages {
        let Some((_, new_manifest)) = upgrades.first() else {
            continue;
        };
        let finished =
            crate::pkg::uninstall::installed_definition(new_manifest)
                .and_then(|package| finish_upgrades(upgrades, &package, true))
                .with_context(|| {
                    format!(
                        "could not finish the upgrade of '{}'",
                        new_manifest.name
                    )
                });
        result = result.and(finished);
    }
    result
}

/// The store side of finishing an upgrade, run as root through `zoi helper
/// finish-upgrade` when the system store needs it.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct FinishUpgrade {
    /// Each replaced build with its new one.
    pub upgrades: Vec<(types::InstallManifest, types::InstallManifest)>,
    /// The recipe's `rollback` flag (keep previous versions; unset means
    /// the global setting).
    pub rollback: Option<bool>,
    /// The new recipe's hooks (post-upgrade runs here).
    pub hooks: Option<types::Hooks>,
    /// Print less.
    pub quiet: bool,
    /// Write the kept install reasons too (they could not be written
    /// without root).
    pub write_reasons: bool,
    /// The new packages are others, which replace the old ones: only the
    /// configuration is carried over.
    #[serde(default)]
    pub moved: bool
}

/// Carries changed configuration over, removes the replaced builds'
/// dependent links, cleans old versions up and runs the post-upgrade hooks:
/// everything that writes the store.
///
/// # Errors
///
/// Returns an error if the configuration cannot be carried over, old
/// versions cannot be cleaned up, or a post-upgrade hook fails.
pub fn finish_upgrades_in_store(work: &FinishUpgrade) -> Result<()> {
    let quiet = work.quiet;
    if work.moved {
        for (old, new) in &work.upgrades {
            move_configuration(old, new)?;
            keep_as_configuration(old, new)?;
        }
        return Ok(());
    }
    // Until the hook, which comes last, has worked.
    if let Some((_, new_manifest)) = work.upgrades.first() {
        crate::cmd::failed_hooks::mark(work.hooks.as_ref(), new_manifest)?;
    }
    for (old_manifest, new_manifest) in &work.upgrades {
        if work.write_reasons {
            write_install_reason(new_manifest, &old_manifest.reason);
        }
        if let Some(backup_files) = &old_manifest.backup {
            if !quiet {
                println!(
                    "Restoring configuration for {}...",
                    manifest_label(old_manifest).cyan()
                );
            }
            let (old_version_dir, new_version_dir) =
                version_dirs(old_manifest, new_manifest)?;
            let carry_over =
                if split::is_piece_of_installed(new_manifest, old_manifest) {
                    carry_to_pieces
                } else {
                    handle_backup_files
                };
            carry_over(
                &old_version_dir,
                &new_version_dir,
                backup_files,
                old_manifest.scope
            )?;
            keep_as_configuration(old_manifest, new_manifest)?;
        }

        unlink_old_build(old_manifest, new_manifest);
    }

    let Some((_, new_manifest)) = work.upgrades.first() else {
        return Ok(());
    };
    cleanup_old_versions(
        &new_manifest.name,
        new_manifest.scope,
        &new_manifest.repo,
        &new_manifest.registry_handle,
        work.rollback
    )?;

    if let Some(hooks) = &work.hooks {
        crate::cmd::failed_hooks::run(hooks, new_manifest)?;
    }
    Ok(())
}

/// Runs a package's pre-upgrade hooks, as root through `zoi helper
/// pre-upgrade-hooks` when a system package is upgraded without root.
///
/// # Errors
///
/// Returns an error if a hook fails.
pub(crate) fn run_pre_upgrade_hooks(
    hooks: &types::Hooks,
    scope: types::Scope
) -> Result<()> {
    if zoi_core::utils::system_scope_needs_escalation(scope) {
        crate::pkg::helper::run_helper_as_root("pre-upgrade-hooks", hooks)
    } else {
        hooks::run_hooks(hooks, hooks::HookType::PreUpgrade, scope)
    }
}

/// Drops every package that is already installed from an upgrade's
/// dependency graph, except the ones being upgraded (`targets`).
///
/// The resolver returns the whole dependency tree; without this, upgrading
/// one package reinstalled every dependency, as `zoi install` would never
/// do. A dependency that is out of date is upgraded as its own candidate
/// (unless it is pinned). Edges from a dropped package are moved to the
/// root, as `zoi install` does, so the remaining packages still install in
/// order.
///
/// Returns the dropped dependencies that are installed at a version the
/// upgraded packages cannot use.
fn drop_installed_dependencies(
    graph: &mut install::resolver::DependencyGraph,
    targets: &[types::InstallManifest],
    scope: types::Scope
) -> Result<Vec<install::resolver::OutdatedDependency>> {
    let mut kept = Vec::new();
    for (pkg_id, node) in &graph.nodes {
        if own_target(node, targets).is_some() {
            continue;
        }
        let request = zoi_resolver::resolve::PackageRequest {
            handle: None,
            repo: (!node.pkg.repo.is_empty())
                .then(|| node.pkg.repo.to_lowercase()),
            name: node.pkg.name.to_lowercase(),
            sub_package: node.sub_package.clone(),
            version_spec: None
        };
        let installed = match whole_target(node, targets) {
            // It is one of what the update puts in the place of its package.
            // An update that was interrupted can have installed it
            // already.
            Some(_) => {
                local::find_installed_manifests_matching(&request, scope)?
            }
            None => local::find_installed_meeting(&request, scope)?
        };
        if let Some(installed) = installed.into_iter().next() {
            kept.push((pkg_id.clone(), installed));
        }
    }
    let outdated = install::resolver::outdated_dependencies(graph, &kept);
    for (pkg_id, _) in kept {
        graph.nodes.remove(&pkg_id);
        if let Some(children) = graph.adj.remove(&pkg_id)
            && let Some(root_children) = graph.adj.get_mut("$root")
        {
            root_children.extend(children);
        }
        if let Some(root_children) = graph.adj.get_mut("$root") {
            root_children.remove(&pkg_id);
        }
    }
    Ok(outdated)
}

/// Refuses an update that would leave a package with a dependency at a
/// version it cannot use.
///
/// # Errors
///
/// Returns an error naming the `outdated` dependencies, if there are any.
pub(crate) fn refuse_outdated(
    outdated: &[&install::resolver::OutdatedDependency]
) -> Result<()> {
    if outdated.is_empty() {
        return Ok(());
    }
    let reasons: Vec<String> =
        outdated.iter().map(ToString::to_string).collect();
    Err(anyhow!(
        "{}.\nUpdate everything with 'zoi update --all', or first what is too \
         old.",
        reasons.join(";\n")
    ))
}

/// The primary high-level orchestration for the `zoi update` command.
///
/// This function handles:
/// - Batch Updates: When `--all` is specified, it scans all installed packages.
/// - Targeted Updates: Updates specific packages provided by name.
/// - Advisory Deltas: Calculates and displays changes in security
///   vulnerabilities.
/// - Cleanup: Automatically removes old versions after a successful upgrade (if
///   rollbacks are not required).
/// - Failed hooks: Runs the post-upgrade hooks again that failed in an earlier
///   update ([`crate::cmd::failed_hooks`]).
///
/// Per-package failures are printed inline as they happen; a single summary
/// with the aggregated counts is printed at the end.
///
/// # Errors
///
/// Returns an error if the package names cannot be expanded, or if any of the
/// requested packages failed to update.
pub fn run(
    all: bool,
    package_names: &[String],
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<()> {
    run_scoped(
        None,
        all,
        package_names,
        yes,
        dry_run,
        explain,
        plan_json,
        verbose,
        interactive
    )
}

/// Same as [`run`], restricted to packages installed in `scope`.
///
/// `None` keeps the historical behaviour: targeted updates look in the user
/// and system scopes, and `--all` considers every installed package.
///
/// # Errors
///
/// Returns an error if the package names cannot be expanded, or if any of the
/// requested packages failed to update.
pub fn run_scoped(
    scope: Option<types::Scope>,
    all: bool,
    package_names: &[String],
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<()> {
    if download_only() && !all {
        return Err(anyhow!("--download-only works with --all"));
    }
    // An update lists what is installed several times.
    let _kept_manifests = local::keep_manifests();
    let hooks_left = if plan_json || download_only() {
        Vec::new()
    } else {
        failed_hooks_of(scope, (!all).then_some(package_names))?
    };
    // Packages that were moved, renamed or retired are dealt with first, so
    // the update below sees their replacements.
    // They are no security updates.
    let mut moves = if plan_json || (all && security_only()) {
        Moves::default()
    } else {
        apply_moves_and_obsoletes(
            scope,
            (!all).then_some(package_names),
            yes,
            dry_run
        )?
    };

    let mut is_agreed = true;
    if all {
        is_agreed = run_update_all_logic(
            scope,
            yes,
            dry_run,
            explain,
            plan_json,
            verbose,
            interactive
        )?;
        // What became a part of a package that was split just now.
        if !moves.waiting.is_empty() {
            let waiting = std::mem::take(&mut moves.waiting);
            let rest =
                apply_moves_and_obsoletes(scope, Some(&waiting), yes, dry_run)?;
            moves.problems.extend(rest.problems);
        }
    } else {
        let names = names_after_moves(package_names, &moves, scope, yes)?;
        // Nothing is left when all of them were dealt with.
        if !names.is_empty() || package_names.is_empty() {
            is_agreed = run_update_targeted(
                scope, &names, yes, dry_run, explain, plan_json, verbose
            )?;
        }
    }
    let ran_again = if dry_run {
        for manifest in &hooks_left {
            println!(
                "Would run the post-upgrade hook of {} again, which failed.",
                manifest.name.cyan()
            );
        }
        Ok(())
    } else if is_agreed {
        crate::cmd::failed_hooks::run_again(&hooks_left)
    } else {
        // Who said no wants nothing to run. They stay for the next update.
        Ok(())
    };
    let moves = moves.problems;
    if moves.is_empty() {
        ran_again
    } else {
        Err(anyhow!(
            "{} moved or obsolete package(s) could not be dealt with:\n  {}",
            moves.len(),
            moves.join("\n  ")
        ))
    }
}

/// The installed packages of `scope` among `names` (all without any) whose
/// post-upgrade hook failed in an earlier update.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn failed_hooks_of(
    scope: Option<types::Scope>,
    names: Option<&[String]>
) -> Result<Vec<types::InstallManifest>> {
    let mut marked = crate::cmd::failed_hooks::marked(scope)?;
    if let Some(names) = names {
        let requests: Vec<_> = names
            .iter()
            .filter_map(|name| resolve::parse_source_string(name).ok())
            .collect();
        marked.retain(|m| requests.iter().any(|r| names_package(r, m)));
    }
    Ok(marked)
}

/// Updates the packages named on the command line, each in a transaction of
/// its own. Returns whether the user agreed to every update.
///
/// # Errors
///
/// Returns an error if the package names cannot be expanded, or if any of the
/// packages failed to update.
fn run_update_targeted(
    scope: Option<types::Scope>,
    package_names: &[String],
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool
) -> Result<bool> {
    if plan_json && !dry_run {
        return Err(anyhow!("--plan-json requires --dry-run"));
    }

    // Each sub-package upgrade takes its installed siblings along (see
    // `upgrade_targets`), so one is enough per package.
    let mut seen_split_packages = HashSet::new();
    let expanded_package_names: Vec<String> =
        cmd_utils::expand_split_packages(package_names, "Updating", None)?
            .into_iter()
            .filter(|name| {
                let Ok(request) = resolve::parse_source_string(name) else {
                    return true;
                };
                request.sub_package.is_none()
                    || seen_split_packages.insert((
                        request.handle,
                        request.repo,
                        request.name.to_lowercase()
                    ))
            })
            .collect();

    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut is_agreed = true;

    // Each package is upgraded in a transaction of its own; the global
    // hooks, alternatives and kernel steps run once for all of them, after
    // the last one (and each pre-transaction hook once).
    let batch = (expanded_package_names.len() > 1 && !dry_run && !plan_json)
        .then(crate::cmd::post_transaction::Batch::open);
    // One snapshot of `/` for all of them, before the first one changes.
    let _snapshot = batch
        .is_some()
        .then(crate::cmd::snapshot::PreSnapshot::session);
    // Once one of them changed, Ctrl+C between two transactions still lets
    // these steps run.
    let _interrupts = batch.is_some().then(crate::interrupt::start);

    let mut plans = Vec::new();
    for (i, package_name) in expanded_package_names.iter().enumerate() {
        if i > 0 && !plan_json {
            println!();
        }
        match run_update_single_logic(
            package_name,
            scope,
            yes,
            dry_run,
            explain,
            plan_json,
            verbose,
            &mut plans
        ) {
            Ok(UpdateOutcome::Updated) => succeeded += 1,
            Ok(UpdateOutcome::Skipped) => skipped += 1,
            Ok(UpdateOutcome::Refused) => {
                skipped += 1;
                is_agreed = false;
            }
            Err(e) => {
                eprintln!(
                    "{}: Failed to update '{}': {}",
                    "Error".red().bold(),
                    package_name,
                    e
                );
                progress::note_failure(&e);
                failed += 1;
                if Code::of(&e) == Some(Code::Cancelled) {
                    let left = expanded_package_names.len() - i - 1;
                    eprintln!("Interrupted: {left} package(s) were not tried.");
                    skipped += left;
                    break;
                }
            }
        }
    }
    if plan_json {
        ux::emit_plan_json_v1("update", combined_plan(plans))?;
    }
    let problems = batch
        .map(crate::cmd::post_transaction::Batch::finish)
        .unwrap_or_default();

    if !package_names.is_empty() && !dry_run && !plan_json {
        ux::print_transaction_summary(&ux::TransactionSummary {
            command: "update".to_string(),
            success: succeeded,
            failed,
            skipped
        });
    }

    if failed > 0 {
        return Err(anyhow!(
            "{failed} of {} package(s) failed to update.",
            expanded_package_names.len()
        ));
    }
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The packages were upgraded",
            &problems
        ));
    }
    Ok(is_agreed)
}

/// Whether `request` names an installed package that came from a local
/// archive or recipe (registry `local`) rather than a registry.
fn installed_from_local_file(request: &str) -> bool {
    let Ok(mut request) = resolve::parse_source_string(request) else {
        return false;
    };
    request.version_spec = None;
    [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ]
    .into_iter()
    .any(|scope| {
        local::find_installed_manifests_matching(&request, scope).is_ok_and(
            |found| found.iter().any(|m| m.registry_handle == "local")
        )
    })
}

/// The `--plan-json` plan of a single-package update that has nothing to
/// do: no package, and why (`pinned`, `up_to_date`, `being_built`).
fn no_update_plan(
    package_name: &str,
    dry_run: bool,
    reason: &str
) -> serde_json::Value {
    json!({
        "dry_run": dry_run,
        "request": package_name,
        "skipped": reason,
        "package": null,
    })
}

/// The one document `--plan-json` prints for the plans of the requested
/// packages: the plan itself for one package, else all of them under
/// `plans`.
fn combined_plan(mut plans: Vec<serde_json::Value>) -> serde_json::Value {
    if plans.len() == 1
        && let Some(plan) = plans.pop()
    {
        return plan;
    }
    json!({ "dry_run": true, "plans": plans })
}

/// The lock (`zoi pin`) that keeps the installed `new_pkg` in `scope` from
/// being updated to `new_version`, if there is one.
///
/// # Errors
///
/// Returns an error if the locks cannot be read.
fn holding_lock(
    new_pkg: &types::Package,
    new_version: &str,
    scope: types::Scope
) -> Result<Option<pin::PinnedPackage>> {
    Ok(pin::lock_for_scope(&new_pkg.name, scope)?.filter(|lock| {
        lock.kind != pin::LockKind::Range
            || !lock.allows(new_version, |v, req| {
                install::pubgrub::build_in_range(v, new_pkg.epoch, Some(req))
            })
    }))
}

/// What the update of one package installs.
pub(crate) struct NamedUpgrade {
    /// The new builds, with the dependencies they newly need.
    pub(crate) graph: install::resolver::DependencyGraph,
    /// The dependencies other package managers provide.
    non_zoi_deps: Vec<String>,
    /// The installed builds that are replaced.
    targets: Vec<types::InstallManifest>,
    /// The installed dependencies that are too old for the new builds.
    pub(crate) outdated: Vec<install::resolver::OutdatedDependency>
}

/// Resolves the update of `installed`, asked for as `source`, to `version`
/// of `new_pkg`, with the package's other installed sub-packages.
///
/// While that build is not published, it can have the last published one
/// instead. What that is no update of is not among the targets.
///
/// # Errors
///
/// Returns an error if it cannot be resolved, or the installed packages
/// cannot be read.
fn resolve_upgrade(
    source: String,
    installed: &types::InstallManifest,
    new_pkg: &types::Package,
    version: &str,
    yes: bool
) -> Result<NamedUpgrade> {
    let mut targets = upgrade_targets(installed, new_pkg, version)?;
    let sources: Vec<String> = std::iter::once(source)
        .chain(targets.iter().skip(1).map(unversioned_source))
        .collect();
    let (mut graph, non_zoi_deps) =
        install::resolver::resolve_dependency_graph(
            &sources,
            Some(installed.scope),
            true,
            yes,
            false,
            None,
            true,
            None
        )?;
    targets.retain(|old| new_build(&graph, old).is_some());
    let outdated =
        drop_installed_dependencies(&mut graph, &targets, installed.scope)?;
    Ok(NamedUpgrade {
        graph,
        non_zoi_deps,
        targets,
        outdated
    })
}

/// The build of `graph` that `old` is updated to, if there is a newer one in
/// it.
pub(crate) fn new_build<'a>(
    graph: &'a install::resolver::DependencyGraph,
    old: &types::InstallManifest
) -> Option<&'a install::resolver::InstallNode> {
    graph
        .nodes
        .values()
        .filter(|node| is_build_of(node, old))
        .max_by_key(|node| from_registry_of(node, old))
        .filter(|node| {
            zoi_core::version::is_newer(
                zoi_core::version::FullVersion::new(
                    old.epoch,
                    &old.version,
                    &old.revision
                ),
                zoi_core::version::FullVersion::new(
                    node.pkg.epoch,
                    &node.version,
                    &node.revision
                )
            )
        })
}

/// What `zoi update` would install for `installed`, to check it together with
/// something else. `None` when a lock keeps the package as it is.
///
/// # Errors
///
/// Returns an error if the update cannot be resolved.
pub(crate) fn upgrade_of(
    installed: &types::InstallManifest,
    yes: bool
) -> Result<Option<NamedUpgrade>> {
    let source = unversioned_source(installed);
    let (new_pkg, version, ..) =
        resolve::resolve_package_and_version(&source, None, true, yes)?;
    if holding_lock(&new_pkg, &version, installed.scope)?.is_some() {
        return Ok(None);
    }
    resolve_upgrade(source, installed, &new_pkg, &version, yes).map(Some)
}

/// Updates `installed`, each with the other installed sub-packages of its
/// package, in one transaction, so that a file can move from one to another
/// and they can need each other. Asks nothing but what a check asks. Returns
/// `false`, with nothing done, when one of them cannot be updated like this,
/// as it was moved or is in no registry.
///
/// # Errors
///
/// Returns an error if an update does not fit the others or fails; nothing is
/// updated then.
pub(crate) fn update_together(
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<bool> {
    let _kept_manifests = local::keep_manifests();
    let mut candidates: Vec<UpdateCandidate> = Vec::new();
    for manifest in installed {
        for part in local::get_installed_manifests_in_scope(manifest.scope)? {
            let is_known = candidates.iter().any(|c| {
                same_package(&c.old_manifest, &part)
                    && c.old_manifest.scope == part.scope
                    && c.old_manifest.sub_package == part.sub_package
            });
            if is_known || !same_package(manifest, &part) {
                continue;
            }
            match scan_for_update(part) {
                Scanned::Update(candidate) => candidates.push(*candidate),
                Scanned::Skipped(_) => return Ok(false),
                Scanned::Pinned(_) | Scanned::UpToDate(_) => {}
            }
        }
    }
    let resolved = resolve_upgrades(candidates, yes)?;
    if let Some(held) = resolved.held_back.first() {
        return Err(anyhow!(
            "{} cannot be updated: {}",
            held.source,
            held.held_for
                .as_deref()
                .unwrap_or("other packages do not work with its new version")
        ));
    }
    apply_upgrades(&resolved.groups, yes, 0, Some("zoi install"), false)?;
    Ok(true)
}

/// Set by `zoi update --keep-deps` (see [`set_keep_deps`]).
static KEEP_DEPS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Sets whether the updates of this process keep the dependencies nothing
/// needs any more, whatever `clean_requirements_on_remove` says
/// (`--keep-deps`).
pub fn set_keep_deps(keep: bool) {
    KEEP_DEPS.store(keep, std::sync::atomic::Ordering::SeqCst);
}

/// Whether an update removes the dependencies nothing needs any more, as `zoi
/// uninstall` does.
fn removes_unneeded_deps() -> bool {
    !KEEP_DEPS.load(std::sync::atomic::Ordering::SeqCst)
        && crate::cmd::uninstall::args::cleans_requirements()
}

/// The installed dependencies of `targets` in `scope`, and theirs, that
/// nothing needs any more once `graph` is installed, in the order they are
/// removed in: what `zoi uninstall` takes along (see
/// [`Installed::unneeded_after`]). None when the configuration keeps them.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn unneeded_after(
    graph: &install::resolver::DependencyGraph,
    targets: &[types::InstallManifest],
    scope: types::Scope
) -> Result<Vec<types::InstallManifest>> {
    let Some(some_target) = targets.first() else {
        return Ok(Vec::new());
    };
    if !removes_unneeded_deps() {
        return Ok(Vec::new());
    }
    // A package whose manifest cannot be read still needs its dependencies,
    // which would look unneeded.
    if let Err(e) = local::check_manifests() {
        eprintln!(
            "{}: dependencies nothing needs any more are kept, as it is not \
             known which these are: {e:#}",
            "Warning".yellow().bold()
        );
        return Ok(Vec::new());
    }
    let mut installed = local::get_installed_packages()?;
    split::take_over_reasons(&mut installed);
    let same = crate::pkg::uninstall::plan::same_package;
    // An updated package as it is installed, but for what its new build needs.
    // Of what comes anew only that matters.
    let new = graph
        .nodes
        .values()
        .map(|node| {
            let new = types::InstallManifest {
                name: node.pkg.name.clone(),
                repo: node.pkg.repo.clone(),
                registry_handle: node.registry_handle.clone(),
                sub_package: node.sub_package.clone(),
                scope,
                ..some_target.clone()
            };
            types::InstallManifest {
                installed_dependencies: node.dependencies.clone(),
                recommended: node.recommended.clone(),
                ..installed
                    .iter()
                    .find(|m| same(m, &new))
                    .cloned()
                    .unwrap_or(new)
            }
        })
        .collect::<Vec<_>>();
    let rest = installed
        .iter()
        .filter(|m| !new.iter().chain(targets).any(|other| same(m, other)))
        .cloned()
        .collect();
    let after = Installed::after_update(rest, new)?;
    let installed = Installed::new(installed)?;
    let unneeded = installed.unneeded_after(targets, &after);
    Ok(installed.removal_order(unneeded))
}

/// `installed` without the packages in `unneeded`.
fn without(
    mut installed: Vec<types::InstallManifest>,
    unneeded: &[types::InstallManifest]
) -> Vec<types::InstallManifest> {
    installed.retain(|manifest| {
        !unneeded
            .iter()
            .any(|m| crate::pkg::uninstall::plan::same_package(m, manifest))
    });
    installed
}

/// Takes the packages in `unneeded` out of the update of `graph`: they are
/// removed, so their new builds are not installed, nor what only these bring.
fn leave_out(
    unneeded: &[types::InstallManifest],
    graph: &mut install::resolver::DependencyGraph,
    plan: &mut HashMap<String, install::plan::InstallAction>,
    targets: &mut Vec<types::InstallManifest>
) {
    let is_unneeded = |manifest: &types::InstallManifest| {
        unneeded
            .iter()
            .any(|m| crate::pkg::uninstall::plan::same_package(m, manifest))
    };
    let (dropped, kept): (Vec<_>, Vec<_>) =
        std::mem::take(targets).into_iter().partition(is_unneeded);
    *targets = kept;
    if dropped.is_empty() {
        return;
    }
    let gone: HashSet<String> = graph
        .nodes
        .iter()
        .filter(|(_, node)| own_target(node, &dropped).is_some())
        .map(|(id, _)| id.clone())
        .collect();
    // What is still brought by the request or by a package that stays.
    let mut stays: HashSet<String> = HashSet::new();
    let mut queue = vec!["$root".to_string()];
    while let Some(id) = queue.pop() {
        for child in graph.adj.get(&id).into_iter().flatten() {
            if !gone.contains(child) && stays.insert(child.clone()) {
                queue.push(child.clone());
            }
        }
    }
    let targets = &*targets;
    graph.nodes.retain(|id, node| {
        stays.contains(id) || own_target(node, targets).is_some()
    });
    graph
        .adj
        .retain(|id, _| id == "$root" || stays.contains(id));
    for children in graph.adj.values_mut() {
        children.retain(|child| !gone.contains(child));
    }
    plan.retain(|id, _| graph.nodes.contains_key(id));
}

/// Runs the hooks that must see `unneeded` before an update in `scope` removes
/// them.
fn before_removal(unneeded: &[types::InstallManifest], scope: types::Scope) {
    if !unneeded.is_empty() {
        crate::cmd::post_transaction::run_pre_transaction_hooks(
            &unneeded.iter().collect::<Vec<_>>(),
            "remove",
            scope
        );
    }
}

/// Removes `unneeded` as the last part of `transaction`, whose updates are
/// installed. One that cannot be removed stays, and so do the rest once the
/// user interrupts: they do no harm.
///
/// # Errors
///
/// Returns an error if one is removed in part: the transaction has to be
/// rolled back.
fn remove_unneeded(
    unneeded: &[types::InstallManifest],
    transaction: &Mutex<types::Transaction>,
    yes: bool
) -> Result<()> {
    if unneeded.is_empty() {
        return Ok(());
    }
    // The update is done: an interrupt does not undo it any more.
    progress::change_for_good();
    let mut transaction = transaction
        .lock()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
    let live = Live::new("Removing", unneeded.len());
    let mut removed: Vec<String> = Vec::new();
    let _outside = crate::pkg::uninstall::keep_outside_files();
    for manifest in unneeded {
        if zoi_core::process::stop_requested() {
            eprintln!(
                "\nInterrupted: the other packages nothing needs any more \
                 stay. 'zoi autoremove' removes them."
            );
            break;
        }
        let source = unversioned_manifest_source(manifest);
        let _step = live.step(&source);
        match crate::cmd::uninstall::remove_in(
            &mut transaction,
            manifest,
            false,
            yes
        ) {
            Ok(()) => {
                removed.push(source);
                live.advance();
            }
            Err(failure) if failure.is_untouched => eprintln!(
                "{}: {source}, which nothing needs any more, stays: {:#}",
                "Warning".yellow().bold(),
                failure.error
            ),
            Err(failure) => {
                return Err(failure
                    .error
                    .context(format!("could not remove {source}")));
            }
        }
    }
    live.summarize("Removed", removed.len());
    // Also for the log of an update that nobody watches.
    if !removed.is_empty() {
        println!(
            "{} Removed, as nothing needs them any more: {}",
            "::".bold().blue(),
            removed.join(", ")
        );
    }
    Ok(())
}

/// What is asked before packages are updated.
const UPDATE_QUESTION: &str = "\n:: Update these packages?";

/// The installed packages outside of `graph` that need the package of `node`,
/// which an update in `scope` brings along.
///
/// # Errors
///
/// Returns an error if its directory in the store cannot be determined.
fn affected_by(
    node: &install::resolver::InstallNode,
    graph: &install::resolver::DependencyGraph,
    scope: types::Scope
) -> Result<Vec<String>> {
    let dir = local::get_package_dir(
        scope,
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name
    )?;
    Ok(local::get_dependents(&dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|id| !graph.nodes.contains_key(id))
        .collect())
}

/// How many bytes each of the installed `packages` takes.
fn sizes_of(packages: &[types::InstallManifest]) -> Vec<u64> {
    packages
        .iter()
        .map(crate::cmd::uninstall::installed_size)
        .collect()
}

/// How many bytes removing `packages` frees.
fn freed(packages: &[types::InstallManifest]) -> i64 {
    sizes_of(packages)
        .iter()
        .sum::<u64>()
        .try_into()
        .unwrap_or(i64::MAX)
}

/// A package an update removes, in a `--plan-json` plan.
fn removed_json(manifest: &types::InstallManifest) -> serde_json::Value {
    json!({
        "source": unversioned_manifest_source(manifest),
        "name": manifest.name,
        "sub_package": manifest.sub_package,
        "version": manifest.version,
        "revision": manifest.revision,
        "scope": manifest.scope.to_string(),
        "net_size_bytes": -freed(std::slice::from_ref(manifest)),
    })
}

/// The list of what an update does, for the user to agree to: `updates`, the
/// `dependencies` that are new, those it removes (`unneeded`), and what it
/// takes. By `net_size` bytes the installed packages grow, not counting
/// `unneeded`.
fn update_listing(
    updates: &[listing::Package],
    dependencies: &[listing::Package],
    unneeded: &[types::InstallManifest],
    download: install::plan::DownloadSize,
    net_size: i64,
    space: &[install::space::FileSystemNeed],
    config: &types::Config
) -> listing::Listing {
    let sizes = sizes_of(unneeded);
    let removed = crate::cmd::uninstall::listed(unneeded, &sizes, config);
    let net_size = net_size - freed(unneeded);
    let mut list = listing::Listing::default();
    list.table("Updates", listing::Kind::Coming, updates);
    list.columns("New dependencies", dependencies, &[]);
    list.table("Removed, no longer needed", listing::Kind::Going, &removed);
    list.total(
        "Download",
        format!("{}{}", listing::size(download.download), download.note())
    );
    let unknown = listing::unknown_note(
        updates.iter().chain(dependencies).chain(&removed)
    );
    list.total(
        "Disk space",
        format!("{}{unknown}", listing::size_change(net_size))
    );
    list.needs(space);
    list
}

/// Logic for updating a single package.
///
/// Returns whether the package was upgraded or skipped (already up to date,
/// pinned, dry run, or aborted by the user). With `plan_json`, its plan is
/// added to `plans` instead.
fn run_update_single_logic(
    package_name: &str,
    scope: Option<types::Scope>,
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    plans: &mut Vec<serde_json::Value>
) -> Result<UpdateOutcome> {
    progress::phase(Phase::Resolve);
    if !plan_json {
        println!(
            "{} Resolving dependencies for '{}'...",
            "::".bold().blue(),
            package_name.cyan()
        );
    }

    let request = resolve::parse_source_string(package_name)?;
    let (mut new_pkg, mut new_version, registry_handle) = if let Some(build) =
        install::older::requested(package_name)?
    {
        (build.pkg, build.version, Some(build.registry))
    } else {
        let (pkg, version, _, _, registry_handle, _, _) =
            resolve::resolve_package_and_version(package_name, None, true, yes)
                .map_err(|e| {
                    if installed_from_local_file(package_name) {
                        anyhow!(
                            "'{package_name}' was installed from a local \
                             archive or recipe, which no registry updates. \
                             Install the new file to upgrade it: zoi install \
                             <file>"
                        )
                    } else {
                        e
                    }
                })?;
        (pkg, version, registry_handle)
    };

    let search_scopes: &[types::Scope] = match scope {
        Some(types::Scope::User) => &[types::Scope::User],
        Some(types::Scope::System) => &[types::Scope::System],
        Some(types::Scope::Project) => &[types::Scope::Project],
        None => &[types::Scope::User, types::Scope::System]
    };
    let mut candidates = Vec::new();
    for search_scope in search_scopes {
        candidates.extend(installed_to_update(
            request.sub_package.as_deref(),
            &new_pkg,
            registry_handle.as_deref().unwrap_or("local"),
            *search_scope
        )?);
    }

    let old_manifest = crate::cmd::installed_select::choose_installed_manifest(
        package_name,
        &candidates,
        yes
    )
    .map_err(|e| {
        if candidates.is_empty() {
            Code::NotInstalled.mark(anyhow!(
                "Package '{package_name}' is not installed. Use 'zoi install' \
                 instead."
            ))
        } else {
            e
        }
    })?;

    // `zoi pin` records the package's name: the request may be `@repo/name`,
    // `name:sub` or another spelling of it. A lock that keeps a version or
    // forbids the package leaves it alone; one that holds it to a range
    // only when the new version is outside it. Root's locks hold the
    // system's packages, so it depends on which one is updated.
    let lock = holding_lock(&new_pkg, &new_version, old_manifest.scope)?;
    if let Some(lock) = lock {
        if plan_json {
            plans.push(no_update_plan(package_name, dry_run, "pinned"));
        } else {
            println!(
                "Package '{}' is {} (zoi pin). Skipping update.",
                package_name.yellow(),
                lock.describe()
            );
        }
        return Ok(UpdateOutcome::Skipped);
    }

    // Only a newer build is an update: a registry that went back to an
    // older version or revision (or a lower epoch) is not one.
    let installed_version = zoi_core::version::FullVersion::new(
        old_manifest.epoch,
        &old_manifest.version,
        &old_manifest.revision
    );
    let wanted_version = zoi_core::version::FullVersion::new(
        new_pkg.epoch,
        &new_version,
        &new_pkg.revision
    );
    if !zoi_core::version::is_newer(installed_version, wanted_version) {
        let goes_back = request.version_spec.is_some()
            && zoi_core::version::is_newer(wanted_version, installed_version);
        if plan_json {
            plans.push(no_update_plan(package_name, dry_run, "up_to_date"));
        } else if goes_back {
            println!(
                "\n{} {} is installed, which is newer. An update does not go \
                 back; this does: zoi install '{package_name}'",
                old_manifest.name,
                zoi_core::version::display_version(
                    old_manifest.epoch,
                    &old_manifest.version,
                    &old_manifest.revision
                )
            );
        } else {
            println!("\nPackage '{package_name}' is already up to date.");
        }
        return Ok(UpdateOutcome::Skipped);
    }

    if !plan_json {
        println!("{} Looking for conflicts...", "::".bold().blue());
    }

    // A split package named without a sub-package: the installed one is
    // asked for, not the ones a new install would bring.
    let first_source = if request.sub_package.is_none()
        && old_manifest.sub_package.is_some()
    {
        let source = unversioned_source(&old_manifest);
        match &request.version_spec {
            Some(version) => format!("{source}@{version}"),
            None => source
        }
    } else {
        package_name.to_string()
    };
    let NamedUpgrade {
        mut graph,
        non_zoi_deps,
        mut targets,
        outdated
    } = resolve_upgrade(
        first_source,
        &old_manifest,
        &new_pkg,
        &new_version,
        yes
    )?;
    // Nothing published is newer than what is installed.
    let keep = |plans: &mut Vec<serde_json::Value>| {
        if plan_json {
            plans.push(no_update_plan(package_name, dry_run, "being_built"));
            return;
        }
        println!(
            "\n{}, keeping {}.",
            install::older::being_built(
                &new_pkg.name,
                old_manifest.sub_package.as_deref(),
                &zoi_core::version::file_version(
                    new_pkg.epoch,
                    &new_version,
                    &new_pkg.revision
                )
            ),
            zoi_core::version::display_version(
                old_manifest.epoch,
                &old_manifest.version,
                &old_manifest.revision
            )
        );
    };
    let Some(node) = new_build(&graph, &old_manifest).cloned() else {
        keep(plans);
        return Ok(UpdateOutcome::Skipped);
    };
    let mut install_plan =
        install::plan::create_install_plan(&graph.nodes, None, false)?;
    let unpublished =
        install::published::unpublished_downloads(&graph.nodes, &install_plan);
    if !unpublished.is_empty() {
        let is_itself = install::published::unpublished_nodes(&install_plan)
            .iter()
            .filter_map(|id| graph.nodes.get(id))
            .any(|node| is_build_of(node, &old_manifest));
        if is_itself
            && request.version_spec.is_none()
            && graph.older_refused.is_none()
        {
            keep(plans);
            return Ok(UpdateOutcome::Skipped);
        }
        return Err(install::published::not_published(
            &unpublished,
            &graph,
            "Try again later."
        ));
    }
    new_pkg = node.pkg;
    new_version = node.version;
    refuse_outdated(&outdated.iter().collect::<Vec<_>>())?;
    let installed = local::get_installed_packages()?;
    let broken =
        install::requirements::broken_requirements(&graph.nodes, &installed);
    if !broken.is_empty() {
        return Err(Code::Dependencies.mark(anyhow!(
            "{}.\nUse 'zoi update --all': it updates packages together, and \
             holds back what the others do not work with.",
            install::requirements::describe(&broken)
        )));
    }

    let unneeded = unneeded_after(&graph, &targets, old_manifest.scope)?;
    leave_out(&unneeded, &mut graph, &mut install_plan, &mut targets);

    // A new build that drops a library installed packages need breaks
    // them; name them before anything changes.
    let breaks = install::abi_check::planned_breaks(
        &graph,
        &without(installed.clone(), &unneeded)
    );
    if dry_run && !breaks.is_empty() {
        eprintln!("{}", broken_warning(&breaks));
    } else {
        accept_broken(&breaks, yes)?;
    }

    if !dry_run {
        install::preflight::check_upgrade_conflicts(
            &[&graph],
            &installed,
            yes
        )?;
        for node in graph.nodes.values() {
            if !install::util::display_updates(&node.pkg, yes)? {
                return Err(anyhow!("Update aborted by user."));
            }
        }
        install::preflight::check_policy_compliance(&graph)?;
        // ZoiOS-only dependencies the host provides are not installed.
        install::preflight::check_zoios_compliance(&graph)?;
        install::preflight::check_scope_compliance(&graph)?;
        install::preflight::check_for_vulnerabilities(&graph, &installed, yes)?;
    }

    let space = install::space::file_system_needs(
        &[install::space::SpacePlan {
            nodes: &graph.nodes,
            actions: &install_plan,
            fresh: false
        }],
        &installed
    )?;
    if !dry_run {
        println!("{} Checking available disk space...", "::".bold().blue());
        install::space::check(&space)?;
    }

    let mut total_download_size: u64 = 0;
    let mut total_installed_size_diff: i64 = 0;
    let mut updates = Vec::new();
    let mut dependencies = Vec::new();
    let config = config::read_config().unwrap_or_default();

    for (id, node) in &graph.nodes {
        let target = target_of(node, &graph.nodes, &targets);
        let is_requested = target.is_some();

        let request_source = local::package_source_string(
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref(),
            &node.version
        );
        let request = resolve::parse_source_string(&request_source)?;
        let installed = local::find_installed_manifests_matching(
            &request,
            old_manifest.scope
        )?;

        let (replaced, needs_update) = match installed.first() {
            None => (target.map(types::InstallManifest::store_version), true),
            Some(m) => (
                Some(m.store_version()),
                zoi_core::version::is_newer(
                    zoi_core::version::FullVersion::new(
                        m.epoch,
                        &m.version,
                        &m.revision
                    ),
                    zoi_core::version::FullVersion::new(
                        node.pkg.epoch,
                        &node.version,
                        &node.revision
                    )
                )
            )
        };

        if needs_update {
            let (down_size, inst_size) =
                planned_sizes(node, install_plan.get(id));
            total_download_size += down_size;

            let old_size = installed
                .first()
                .map_or(0, crate::cmd::uninstall::installed_size);
            total_installed_size_diff += inst_size as i64 - old_size as i64;

            let mut package =
                listing::Package::of_node(node, inst_size, &config);
            let Some(replaced) = replaced else {
                dependencies.push(package);
                continue;
            };
            if !is_requested {
                let affected = affected_by(node, &graph, old_manifest.scope)?;
                if !affected.is_empty() {
                    package = package
                        .noted(format!("May affect {}", affected.join(", ")));
                }
            }
            updates.push(package.replacing(replaced));
        }
    }

    let size = install::plan::DownloadSize::of(install_plan.values(), false);
    let down_str = zoi_core::utils::format_bytes(size.download);
    let net_str = zoi_core::utils::format_size_diff(total_installed_size_diff);

    if !plan_json {
        update_listing(
            &updates,
            &dependencies,
            &unneeded,
            size,
            total_installed_size_diff,
            &space,
            &config
        )
        .print();
    }

    if verbose && !plan_json {
        let preflight = ux::PreflightSummary::new("Update preflight")
            .row(
                "Candidates",
                (updates.len() + dependencies.len()).to_string()
            )
            .row("Scope", format!("{:?}", old_manifest.scope))
            .row("Download size", &down_str)
            .row("Net size", &net_str);
        ux::print_preflight(&preflight);
    }

    if explain && !plan_json {
        let mut report = ux::ExplainReport::new("Update explanation");
        report = report.item(
            new_pkg.name.clone(),
            format!(
                "selected because newer version {} is available over \
                 installed {}",
                new_version, old_manifest.version
            ),
            Vec::new()
        );
        if let Ok(change) = advisory_change(
            &old_manifest,
            zoi_core::version::FullVersion::new(
                new_pkg.epoch,
                &new_version,
                &new_pkg.revision
            )
        ) {
            report = report.item(
                "advisories",
                format!(
                    "old={}, new={}, delta={}",
                    change.before,
                    change.after,
                    change.delta()
                ),
                Vec::new()
            );
        }
        ux::print_explain(&report);
    }

    if plan_json {
        let plan = json!({
            "dry_run": dry_run,
            "package": {
                "name": new_pkg.name,
                "sub_package": old_manifest.sub_package,
                "registry": old_manifest.registry_handle,
                "repo": old_manifest.repo,
                "scope": format!("{:?}", old_manifest.scope),
                "from_version": old_manifest.version,
                "from_revision": old_manifest.revision,
                "to_version": new_version,
                "to_revision": new_pkg.revision,
                "download_bytes": total_download_size,
                "net_size_bytes": total_installed_size_diff - freed(&unneeded),
            },
            "removed": unneeded.iter().map(removed_json).collect::<Vec<_>>(),
            "new_dependencies": new_dependencies(&graph, &install_plan, &targets)
                .iter()
                .map(new_dependency_json)
                .collect::<Vec<_>>(),
        });
        plans.push(plan);
        return Ok(UpdateOutcome::Skipped);
    }

    if dry_run {
        println!(
            "\n{} Dry-run: update plan above would be executed.",
            "::".bold().yellow()
        );
        return Ok(UpdateOutcome::Skipped);
    }

    if !crate::utils::confirm_command(UPDATE_QUESTION, yes)? {
        return Ok(UpdateOutcome::Refused);
    }

    perform_transaction(
        &graph,
        &install_plan,
        &non_zoi_deps,
        old_manifest.scope,
        yes,
        verbose,
        &targets,
        &unneeded,
        &new_pkg,
        plan_json
    )?;
    Ok(UpdateOutcome::Updated)
}

/// Executes the transactional part of the update process.
///
/// This involves creating a transaction, installing the new versions of
/// `targets` (and the dependencies they newly need), removing `unneeded`,
/// recording the operations, and committing the transaction. A failure rolls
/// everything back.
fn perform_transaction(
    graph: &install::resolver::DependencyGraph,
    install_plan: &HashMap<String, install::plan::InstallAction>,
    non_zoi_deps: &[String],
    scope: types::Scope,
    yes: bool,
    verbose: bool,
    targets: &[types::InstallManifest],
    unneeded: &[types::InstallManifest],
    new_pkg_ref: &types::Package,
    plan_json: bool
) -> Result<()> {
    let live = if plan_json {
        Live::hidden()
    } else {
        Live::packages(install_plan.len(), verbose)
    };
    // Everything is there and checked before the first change.
    let work = [(graph, install_plan)];
    let before = BeforeBuilds::note(install_plan.values())?;
    let _scans = install::archive_trust::keep_scans();
    let prepared = prepare_upgrades(&work, unneeded, verbose, &live)
        .map_err(|e| {
            Code::keep(&e, anyhow!("Update failed, nothing was changed: {e:#}"))
        })
        .and_then(|prepared| {
            live.enter(Stage::Check);
            check_files(&work, &prepared, yes).map(|()| prepared)
        });
    if let (Err(_), Some(before)) = (&prepared, before) {
        before.restore();
    }
    let prepared = prepared?;
    let prepared = prepared.into_iter().next().unwrap_or_default();

    // A snapshot of `/` before system packages change, when the `snapshots`
    // setting asks for one (held until the update ends).
    let snapshot = (scope == types::Scope::System).then(|| {
        let mut names: Vec<&str> =
            targets.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        crate::cmd::snapshot::PreSnapshot::take(
            zoi_system::snapshot::Trigger::Update,
            &format!("zoi update {}", names.join(" "))
        )
    });
    let _snapshot = snapshot.transpose()?;
    // Ctrl+C from here on undoes what was upgraded.
    let _interrupts = crate::interrupt::start();
    let wholes = split::lost(unneeded);
    let transaction = Mutex::new(transaction::begin()?);
    let transaction_id = transaction
        .lock()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))?
        .id
        .clone();

    // Preserve the current kernel before any file is removed. Must precede the
    // install loop: upgrading the kernel package deletes the previous version,
    // and with it the last copy of the kernel this machine booted from.
    if targets
        .iter()
        .any(crate::cmd::post_transaction::updates_running_kernel)
    {
        crate::cmd::post_transaction::retain_kernels_before_upgrade()?;
    }
    // Hooks that must see the old version before it is replaced.
    crate::cmd::post_transaction::run_pre_transaction_hooks(
        &targets.iter().collect::<Vec<_>>(),
        "upgrade",
        scope
    );
    before_removal(unneeded, scope);
    if let Some(hooks) = &new_pkg_ref.hooks {
        run_pre_upgrade_hooks(hooks, scope)?;
    }

    install_external_dependencies(
        non_zoi_deps.iter().map(|dep| (dep.as_str(), scope)),
        yes,
        &live
    )?;

    // Written once, before the transaction is committed or rolled back.
    let records = crate::pkg::recorder::Batch::open();
    let result = install_upgrade_graph(
        graph,
        install_plan,
        targets,
        &prepared,
        &transaction,
        // The hooks of the package ran above.
        &|_| Ok(()),
        &live,
        yes,
        verbose
    )
    .and_then(|upgrades| {
        remove_from_other_registries(&transaction, yes)?;
        remove_unneeded(unneeded, &transaction, yes).map(|()| upgrades)
    });
    drop(records);
    let upgrades = match result {
        Ok(upgrades) => {
            live.summarize("Updated", install_plan.len());
            upgrades
        }
        Err(e) => {
            drop(live);
            eprintln!("\nError: Update failed. Rolling back...");
            crate::cmd::post_transaction::rollback(&transaction_id)?;
            return Err(Code::keep(&e, anyhow!("Update failed: {e:#}")));
        }
    };

    // Global hooks, alternatives and, for a kernel, its initramfs and boot
    // entries. Steps after the upgrade that failed: the command fails with
    // them.
    let mut problems =
        crate::cmd::post_transaction::run(&transaction_id, scope);
    crate::cmd::post_transaction::commit(&transaction_id)?;
    problems.extend(crate::cmd::uninstall::remove_rests(&wholes, yes));
    finish_upgraded(&upgrades, new_pkg_ref, plan_json, problems)
}

/// Finishes the committed `upgrades` of one package to `new_pkg`, after the
/// steps that follow a transaction, which had `problems`.
///
/// # Errors
///
/// Returns an error that names all of `problems` and why the upgrade could
/// not be finished, if there is any of it.
pub fn finish_upgraded(
    upgrades: &[Replaced],
    new_pkg: &types::Package,
    quiet: bool,
    mut problems: Vec<String>
) -> Result<()> {
    if let Err(e) = finish_upgrades(upgrades, new_pkg, quiet) {
        problems.push(format!(
            "could not finish the upgrade of '{}': {e:#}",
            new_pkg.name
        ));
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(crate::cmd::post_transaction::failure(
        "The package was upgraded",
        &problems
    ))
}

/// Installs the dependencies an update has outside Zoi (`native:`, `pip:`,
/// ...), each with the scope of the package that needs it, through their own
/// package managers. Those already there are left alone.
///
/// Without a connection one that is missing is only reported: it must not
/// keep the prepared updates from being installed.
///
/// # Errors
///
/// Returns an error if a dependency cannot be read or installed.
fn install_external_dependencies<'a>(
    dependencies: impl Iterator<Item = (&'a str, types::Scope)>,
    yes: bool,
    live: &Live
) -> Result<()> {
    let processed = Mutex::new(HashSet::new());
    let mut installed = Vec::new();
    for (dep_str, scope) in dependencies {
        let dep = crate::pkg::dependencies::parse_dependency_string(dep_str)?;
        if let Err(e) = crate::pkg::install::dep_install::install_dependency(
            &dep,
            "update",
            scope,
            yes,
            false,
            &processed,
            &mut installed,
            Some(live)
        ) {
            if !zoi_core::offline::is_offline() {
                return Err(e);
            }
            eprintln!("{}: {e:#}", "Warning".yellow().bold());
        }
    }
    Ok(())
}

/// What `zoi update --all` found for an installed package. The sources are
/// the package's (`#handle@repo/name[:sub]`).
enum Scanned {
    /// It is locked to what is installed.
    Pinned(String),
    /// It could not be checked: its source and why.
    Skipped(String),
    /// There is nothing newer.
    UpToDate(String),
    /// There is an update.
    Update(Box<UpdateCandidate>)
}

/// Compares the installed package `manifest` with the registry's. Asks
/// nothing and changes nothing, so many can be checked at once.
fn scan_for_update(manifest: types::InstallManifest) -> Scanned {
    let source = if let Some(sub) = &manifest.sub_package {
        format!(
            "#{}@{}/{}:{}",
            manifest.registry_handle, manifest.repo, manifest.name, sub
        )
    } else {
        format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        )
    };

    // `zoi pin` records the package's name; a pin covers every
    // sub-package. A range lock is checked against the new version.
    let lock =
        pin::lock_for_scope(&manifest.name, manifest.scope).unwrap_or(None);
    if lock
        .as_ref()
        .is_some_and(|l| l.kind != pin::LockKind::Range)
    {
        return Scanned::Pinned(source);
    }

    let (new_pkg, new_version, _, _, _registry_handle, _, _) =
        match resolve::resolve_package_and_version(
            &source,
            Some(manifest.scope),
            true,
            false
        ) {
            Ok(result) => result,
            Err(e) => return Scanned::Skipped(format!("{source} ({e})"))
        };

    // The ID of a package that was moved resolves to its replacement.
    // It is still here because it was not replaced (see
    // `apply_moves_and_obsoletes`), which is no update of it.
    if !(new_pkg.name.eq_ignore_ascii_case(&manifest.name)
        && new_pkg.repo.eq_ignore_ascii_case(&manifest.repo))
    {
        return Scanned::Skipped(format!(
            "{source} (it was moved to @{}/{})",
            new_pkg.repo, new_pkg.name
        ));
    }
    if let Some(sub) = zoi_resolver::moved::renamed_sub(
        &new_pkg,
        &manifest.registry_handle,
        manifest.sub_package.as_deref()
    ) {
        return Scanned::Skipped(format!(
            "{source} (it was moved to @{}/{}:{sub})",
            new_pkg.repo, new_pkg.name
        ));
    }

    if lock.as_ref().is_some_and(|l| {
        !l.allows(&new_version, |v, req| {
            install::pubgrub::build_in_range(v, new_pkg.epoch, Some(req))
        })
    }) {
        return Scanned::Pinned(source);
    }

    if !zoi_core::version::is_newer(
        zoi_core::version::FullVersion::new(
            manifest.epoch,
            &manifest.version,
            &manifest.revision
        ),
        zoi_core::version::FullVersion::new(
            new_pkg.epoch,
            &new_version,
            &new_pkg.revision
        )
    ) {
        return Scanned::UpToDate(source);
    }

    let advisories = advisory_change(
        &manifest,
        zoi_core::version::FullVersion::new(
            new_pkg.epoch,
            &new_version,
            &new_pkg.revision
        )
    )
    .unwrap_or_default();

    let (download_size, new_installed_size) = install::util::get_package_sizes(
        &new_pkg,
        &manifest.registry_handle,
        &new_version
    );

    Scanned::Update(Box::new(UpdateCandidate {
        source,
        new_pkg,
        new_version,
        old_manifest: manifest,
        advisories,
        download_size,
        new_installed_size,
        held_for: None,
        held_by: None
    }))
}

/// An installed package `zoi update --all` found an update for.
#[derive(Clone)]
struct UpdateCandidate {
    /// The installed package, as a source (`#handle@repo/name[:sub]`).
    source: String,
    /// The registry's newer package.
    new_pkg: types::Package,
    /// Its version.
    new_version: String,
    /// What is installed.
    old_manifest: types::InstallManifest,
    /// What it does about known security problems.
    advisories: AdvisoryChange,
    /// Bytes to download.
    download_size: u64,
    /// Installed size of the update.
    new_installed_size: u64,
    /// Why it is held back, if it is and that is known.
    held_for: Option<String>,
    /// The installed package (`@repo/name[:sub]`) that does not work with
    /// it, or that it needs in a newer version, if that is why.
    held_by: Option<String>
}

impl UpdateCandidate {
    /// How it is listed for the user.
    fn listed(&self, config: &types::Config) -> listing::Package {
        listing::Package::of_manifest(
            &types::InstallManifest {
                epoch: self.new_pkg.epoch,
                version: self.new_version.clone(),
                revision: self.new_pkg.revision.clone(),
                ..self.old_manifest.clone()
            },
            self.new_installed_size,
            config
        )
        .replacing(self.old_manifest.store_version())
        .with_advisories(self.advisories.delta())
    }

    /// By how many bytes the update grows the installed package.
    fn net_size(&self) -> i64 {
        self.new_installed_size as i64
            - crate::cmd::uninstall::installed_size(&self.old_manifest) as i64
    }
}

/// Set by `zoi update --allow-broken` (see [`set_allow_broken`]).
static ALLOW_BROKEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Lets `zoi update` go on when it breaks installed packages, without asking.
pub fn set_allow_broken(allow: bool) {
    ALLOW_BROKEN.store(allow, std::sync::atomic::Ordering::Relaxed);
}

/// The warning about the installed packages an update breaks, in `breaks`.
fn broken_warning(breaks: &[install::abi_check::PlannedBreak]) -> String {
    format!(
        "{} The update breaks installed packages:\n{}",
        "Warning:".yellow().bold(),
        install::abi_check::describe(breaks).trim_end()
    )
}

/// Asks whether to update although that breaks the installed packages in
/// `breaks`, if there are any. `yes` does not answer that, only
/// `--allow-broken` does (see [`set_allow_broken`]).
///
/// # Errors
///
/// Returns an error if the user declines or cannot be asked.
fn accept_broken(
    breaks: &[install::abi_check::PlannedBreak],
    yes: bool
) -> Result<()> {
    if breaks.is_empty() {
        return Ok(());
    }
    let allowed = ALLOW_BROKEN.load(std::sync::atomic::Ordering::Relaxed);
    if !allowed && (yes || !std::io::stdin().is_terminal()) {
        return Err(Code::Dependencies.mark(anyhow!(
            "The update would break installed packages, which --yes does not \
             accept:\n{}\nRun this in a terminal without --yes to be asked, \
             or allow it with --allow-broken.",
            install::abi_check::describe(breaks).trim_end()
        )));
    }
    eprintln!("{}", broken_warning(breaks));
    if allowed || crate::utils::ask_for_confirmation("Update anyway?", false) {
        return Ok(());
    }
    Err(Code::Dependencies.mark(anyhow!(
        "Update aborted: it would break installed packages."
    )))
}

/// Set by `zoi update --download-only` (see [`set_download_only`]).
static DOWNLOAD_ONLY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Makes `zoi update` (with `--all`) only download and verify the archives
/// of the updates into the archive cache, changing nothing: what zoid's
/// offline updates prepare, for `zoi --offline update` to install at the
/// next boot.
pub fn set_download_only(download_only: bool) {
    DOWNLOAD_ONLY.store(download_only, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `zoi update` only downloads (see [`set_download_only`]).
fn download_only() -> bool {
    DOWNLOAD_ONLY.load(std::sync::atomic::Ordering::Relaxed)
}

/// The environment variable a `zoi update --all` that updated Zoi itself
/// first sets for the new Zoi it re-executes: the sources of the updates
/// the user approved, one per line, to update without asking again. Its
/// presence also keeps the new Zoi from updating itself first again.
pub const SELF_UPDATE_ENV: &str = "ZOI_UPDATE_AFTER_SELF_UPDATE";

/// The updates a parent `zoi update --all` approved before updating Zoi
/// itself and re-executing (see [`SELF_UPDATE_ENV`]); `None` when this run
/// was not started that way.
fn approved_by_parent() -> Option<Vec<String>> {
    std::env::var(SELF_UPDATE_ENV).ok().map(|list| {
        list.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    })
}

/// The running Zoi, when it is an installed package `zoi update --all`
/// should update first (see [`self_update_first`]).
struct SelfPackage {
    /// The running binary, as started: the path the new build replaces.
    exe: std::path::PathBuf,
    /// Its repository, scope and registry.
    owner: types::InstallManifest
}

impl SelfPackage {
    /// Whether `candidate` updates Zoi itself: a sub-package of the package
    /// owning the running binary (`zoi:main`, `zoi:zoid`, ...), or the
    /// daemon packaged on its own (`zoid`).
    fn owns(&self, candidate: &types::InstallManifest) -> bool {
        is_own_package(&self.owner, candidate)
    }
}

/// Whether `candidate` is part of Zoi itself as `owner` (the installed
/// package owning the running binary) is: the same package (any of its
/// sub-packages), or `zoid` from the same repository and scope.
fn is_own_package(
    owner: &types::InstallManifest,
    candidate: &types::InstallManifest
) -> bool {
    candidate.scope == owner.scope
        && candidate
            .registry_handle
            .eq_ignore_ascii_case(&owner.registry_handle)
        && candidate.repo.eq_ignore_ascii_case(&owner.repo)
        && (candidate.name == owner.name || candidate.name == "zoid")
}

/// The running binary's path, without the ` (deleted)` Linux appends once
/// the file was replaced.
fn running_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let text = exe.to_string_lossy();
    Some(
        text.strip_suffix(" (deleted)")
            .map_or(exe.clone(), std::path::PathBuf::from)
    )
}

/// Whether `zoi update --all` updates Zoi itself first, and which package
/// that is: the running binary belongs to an installed package with an
/// update among `candidates`, and this run may re-execute the new Zoi. Not
/// when re-executed already ([`SELF_UPDATE_ENV`]), for a project's
/// packages (Zoi is not one), when installing into another root (`--root`:
/// the binary updated there is not the one running), or when only
/// downloading.
fn self_update_first(
    scope: Option<types::Scope>,
    candidates: &[UpdateCandidate]
) -> Option<SelfPackage> {
    if !cfg!(unix)
        || approved_by_parent().is_some()
        || download_only()
        || scope == Some(types::Scope::Project)
        || zoi_core::sysroot::get_sysroot().is_some()
    {
        return None;
    }
    let exe = running_exe()?;
    let installed = local::get_installed_packages().ok()?;
    let managed = crate::cmd::upgrade::find_managing_package(&exe, &installed)?;
    let owner = installed.into_iter().find(|m| {
        m.scope == managed.scope
            && format!("@{}/{}", m.repo, m.name) == managed.source
    })?;
    candidates
        .iter()
        .any(|c| is_own_package(&owner, &c.old_manifest))
        .then_some(SelfPackage { exe, owner })
}

/// Replaces this process with the Zoi at `exe`, run with the same
/// arguments and [`SELF_UPDATE_ENV`] set to `approved`. Returns only when
/// that failed, with the reason.
#[cfg(unix)]
fn reexec(exe: &std::path::Path, approved: &[String]) -> std::io::Error {
    use std::os::unix::process::CommandExt;

    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new(exe);
    if let Some(arg0) = args.next() {
        cmd.arg0(arg0);
    }
    cmd.args(args).env(SELF_UPDATE_ENV, approved.join("\n"));
    // The thread that passes on the output does not outlive this program.
    crate::unattended::release();
    progress::keep_for_next();
    cmd.exec()
}

/// Not on this platform: Zoi is not updated first there (see
/// [`self_update_first`]).
#[cfg(not(unix))]
fn reexec(_exe: &std::path::Path, _approved: &[String]) -> std::io::Error {
    std::io::Error::other("re-executing is not supported here")
}

/// Looks for newer versions of the packages installed in `scope` (in all of
/// them when `None`): the updates there are, and what has none. `quiet` says
/// nothing.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn scan_updates(
    scope: Option<types::Scope>,
    quiet: bool
) -> Result<(Vec<UpdateCandidate>, LeftOut)> {
    let installed_packages: Vec<types::InstallManifest> =
        local::get_installed_packages()?
            .into_iter()
            .filter(|m| scope.is_none_or(|s| m.scope == s))
            .collect();
    let mut pinned_sources = Vec::new();
    let mut skipped_sources = Vec::new();
    let mut up_to_date_sources = Vec::new();
    let mut candidates: Vec<UpdateCandidate> = Vec::new();

    // --- Phase 1: Upgrade Scanning ---
    // We scan all installed packages and compare them against the latest
    // registry metadata.
    if !quiet {
        println!("{} Checking for upgrades...", "::".bold().blue());
    }
    let live =
        (!quiet).then(|| Live::new("Checking", installed_packages.len()));

    // Those that were lost when they were split are not installed, but are
    // updated to what they should have become. Where all of that is
    // installed already, only some of the old build is left.
    let mut replaced = Vec::new();
    for whole in split::lost(&installed_packages) {
        let Scanned::Update(candidate) = scan_for_update(whole) else {
            continue;
        };
        if split::is_replaced(&candidate.old_manifest, &candidate.new_pkg) {
            replaced.push((candidate.old_manifest, candidate.new_pkg));
        } else {
            candidates.push(*candidate);
        }
    }

    let scanned: Vec<Scanned> = installed_packages
        .into_par_iter()
        .map(|manifest| {
            let result = scan_for_update(manifest);
            if let Some(live) = &live {
                live.advance();
            }
            result
        })
        .collect();
    for result in scanned {
        match result {
            Scanned::Pinned(source) => pinned_sources.push(source),
            Scanned::Skipped(source) => skipped_sources.push(source),
            Scanned::UpToDate(source) => up_to_date_sources.push(source),
            Scanned::Update(candidate) => candidates.push(*candidate)
        }
    }
    drop(live);

    // A package that cannot be resolved was not checked at all; saying
    // everything is up to date would hide that (for example when the
    // registry index is missing or in another location).
    if !quiet && !skipped_sources.is_empty() {
        eprintln!(
            "{} Could not check {} package(s) for upgrades:",
            "Warning:".yellow().bold(),
            skipped_sources.len()
        );
        for skipped in &skipped_sources {
            eprintln!("  - {skipped}");
        }
    }
    // An updated Zoi goes on with what this one was told to update.
    let mut others = 0;
    if security_only() && approved_by_parent().is_none() {
        let (chosen, rest) = security::select(candidates, quiet)?;
        candidates = chosen;
        others = rest.len();
        replaced.clear();
    }
    let left_out = LeftOut {
        pinned: pinned_sources,
        skipped: skipped_sources,
        up_to_date: up_to_date_sources.len(),
        others,
        replaced
    };
    Ok((candidates, left_out))
}

/// The plan of `zoi update --all` for `scope` (`--plan-json`).
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read. That the
/// updates cannot be resolved is part of the plan.
pub fn plan_all(
    scope: Option<types::Scope>,
    dry_run: bool,
    interactive: bool
) -> Result<serde_json::Value> {
    let (mut candidates, left_out) = scan_updates(scope, true)?;
    let mut resolved = Resolved::default();
    let mut unresolved = None;
    match resolve_upgrades(candidates.clone(), true) {
        Ok(mut found) => {
            found.find_unneeded()?;
            candidates = found.updates();
            resolved = found;
        }
        Err(e) => unresolved = Some(e)
    }
    Ok(update_all_plan(
        dry_run,
        interactive,
        &left_out,
        &candidates,
        &resolved,
        unresolved.as_ref()
    ))
}

/// Logic for updating all installed packages.
///
/// When the running Zoi is an installed package with an update
/// ([`self_update_first`]), it is updated first, in a transaction of its
/// own (with its sub-packages, the daemon among them), and the new Zoi is
/// re-executed with the same arguments to update the rest: the rest of the
/// update then runs with the new Zoi's code, keys built into it, and boot
/// setup. The user is asked once, for everything. Returns whether they agreed.
fn run_update_all_logic(
    scope: Option<types::Scope>,
    yes: bool,
    dry_run: bool,
    explain: bool,
    plan_json: bool,
    verbose: bool,
    interactive: bool
) -> Result<bool> {
    if plan_json {
        let plan = plan_all(scope, dry_run, interactive)?;
        ux::emit_plan_json_v1("update", plan)?;
        return Ok(true);
    }
    // A Zoi that something else upgraded finds the old one's shims.
    if !dry_run && let Ok(program) = zoi_core::utils::shim_target() {
        zoi_core::utils::refresh_shims(&program);
    }
    let (mut candidates, left_out) = scan_updates(scope, false)?;

    // Re-executed after updating Zoi itself (see `self_update_first`): the
    // updates the first run showed and the user approved, nothing else, and
    // without asking again.
    let approved = approved_by_parent();
    if let Some(approved) = &approved {
        candidates.retain(|c| approved.contains(&c.source));
    }
    // Only which packages to update was approved: what a check asks about
    // was not known then.
    let unasked = yes;
    let yes = yes || approved.is_some();
    let interactive = interactive && approved.is_none();

    if candidates.is_empty() {
        let state = if left_out.skipped.is_empty() {
            "All packages are up to date"
        } else {
            "All packages that could be checked are up to date"
        };
        if security_only() && approved.is_none() {
            security::print_none(left_out.others);
        } else {
            println!("\n{state}.");
        }
        if !dry_run {
            left_out.finish_replaced();
        }
        nothing_to_update(scope, dry_run, state)?;
        return Ok(true);
    }

    if interactive && !dry_run {
        let items: Vec<String> = candidates
            .iter()
            .map(|c| {
                format!(
                    "{}  {} -> {}",
                    c.source, c.old_manifest.version, c.new_version
                )
            })
            .collect();
        let selected = MultiSelect::with_theme(&ColorfulTheme::default())
            .with_prompt("Select packages to update")
            .items(&items)
            .interact()
            .map_err(|e| anyhow!("Interactive selection failed: {e}"))?;

        if selected.is_empty() {
            println!("No packages selected.");
            return Ok(false);
        }

        let selected_set: HashSet<usize> = selected.into_iter().collect();
        candidates = candidates
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| selected_set.contains(idx))
            .map(|(_, c)| c)
            .collect();
    }

    // Resolved before the question, so it is about everything that changes.
    // Not when Zoi itself is updated first: the new Zoi resolves the rest,
    // whose recipes can need it.
    let mut own = self_update_first(scope, &candidates);
    // What the update of Zoi itself leaves that nothing needs any more.
    let mut unneeded = Vec::new();
    if let Some(itself) = &own
        && !dry_run
    {
        // It is not when its new build is held back, and it can get another
        // one than the newest. An error is told once it is updated.
        let of_zoi = candidates
            .iter()
            .filter(|c| itself.owns(&c.old_manifest))
            .cloned()
            .collect();
        if let Ok(mut found) = resolve_upgrades(of_zoi, true) {
            if found.groups.is_empty() {
                own = None;
            } else {
                found.find_unneeded()?;
                unneeded = found.unneeded();
                candidates.retain(|c| !itself.owns(&c.old_manifest));
                candidates.splice(0..0, found.updates());
            }
        }
    }
    let mut resolved = Resolved::default();
    let mut unresolved = None;
    if own.is_none() || dry_run {
        println!("{} Resolving dependencies...", "::".bold().blue());
        // A dry run asks nothing.
        match resolve_upgrades(candidates.clone(), yes || dry_run) {
            Ok(mut found) => {
                found.find_unneeded()?;
                candidates = found.updates();
                unneeded = found.unneeded();
                resolved = found;
            }
            Err(e) => unresolved = Some(e)
        }
    }

    if !left_out.pinned.is_empty() {
        println!("\n{} Pinned (skipped)", "::".bold().blue());
        for s in &left_out.pinned {
            println!("  - {}", s.yellow());
        }
    }
    resolved.print_held_back();
    if candidates.is_empty() {
        let state = "No update can be installed";
        println!("\n{state}.");
        if !dry_run {
            left_out.finish_replaced();
        }
        nothing_to_update(scope, dry_run, state)?;
        return Ok(true);
    }

    let dependencies = resolved.new_dependencies();
    let config = config::read_config().unwrap_or_default();
    let updates: Vec<listing::Package> = candidates
        .iter()
        .map(|candidate| candidate.listed(&config))
        .collect();
    let listed_dependencies: Vec<listing::Package> = dependencies
        .iter()
        .map(|node| {
            listing::Package::of_node(node.node, node.installed, &config)
        })
        .collect();

    let (download_size, net_size) = total_sizes(&candidates, &dependencies);
    let size = if resolved.groups.is_empty() {
        // Not resolved (yet), so there is only what the index says.
        install::plan::DownloadSize {
            download: download_size,
            here: 0
        }
    } else {
        install::plan::DownloadSize::of(
            resolved.groups.iter().flat_map(|g| g.update.plan.values()),
            false
        )
    };
    let down_str = zoi_core::utils::format_bytes(size.download);
    let net_str = zoi_core::utils::format_size_diff(net_size);
    update_listing(
        &updates,
        &listed_dependencies,
        &unneeded,
        size,
        net_size,
        &space_needs(resolved.groups.iter().map(|group| &group.update))?,
        &config
    )
    .print();
    security::print_summary(&candidates, left_out.others);
    if own.is_some() && !dry_run && removes_unneeded_deps() {
        println!(
            "\nZoi itself is updated first. The new Zoi then lists the \
             dependencies nothing needs any more, and asks before it removes \
             them."
        );
    }

    if verbose {
        let preflight = ux::PreflightSummary::new("Update preflight")
            .row("Candidates", candidates.len().to_string())
            .row("Download size", &down_str)
            .row("Net size", &net_str);
        ux::print_preflight(&preflight);
    }

    if explain {
        let mut report = ux::ExplainReport::new("Update explanation");
        for candidate in &candidates {
            report = report.item(
                candidate.source.clone(),
                format!(
                    "selected because {} -> {}",
                    candidate.old_manifest.version, candidate.new_version
                ),
                Vec::new()
            );
        }
        ux::print_explain(&report);
    }

    if let Some(error) = unresolved {
        if own.is_none() {
            return Err(error);
        }
        eprintln!(
            "{}: {error:#}\nThe updated Zoi may be able to resolve them.",
            "Warning".yellow().bold()
        );
    }

    if dry_run {
        println!(
            "\n{} Dry-run: upgrade plan above would be executed.",
            "::".bold().yellow()
        );
        return Ok(true);
    }

    if download_only() {
        download_upgrades(&resolved.groups, yes)?;
        return Ok(true);
    }

    if !crate::utils::confirm_command(UPDATE_QUESTION, yes)? {
        return Ok(false);
    }

    let skipped = left_out.count() + resolved.held_back.len();

    // Zoi itself first, in a transaction of its own; then the new Zoi
    // updates the rest (even nothing, to bring the boot setup up to date).
    if let Some(own) = own {
        let (itself, rest): (Vec<UpdateCandidate>, Vec<UpdateCandidate>) =
            candidates
                .into_iter()
                .partition(|c| own.owns(&c.old_manifest));
        println!(
            "\n{} Updating Zoi itself first, then the rest with the new Zoi.",
            "::".bold().blue()
        );
        let interrupts = crate::interrupt::start();
        let mut itself = resolve_upgrades(itself, yes)?;
        itself.find_unneeded()?;
        itself.print_held_back();
        apply_upgrades(
            &itself.groups,
            yes,
            skipped,
            Some(UPDATE_ALL),
            verbose
        )?;
        if zoi_core::process::stop_requested() {
            return Err(Code::Cancelled.mark(anyhow!(
                "Interrupted: Zoi itself is updated, the rest is not. Run the \
                 command again to update it."
            )));
        }
        drop(interrupts);
        let sources: Vec<String> =
            rest.iter().map(|c| c.source.clone()).collect();
        println!(
            "\n{} Continuing with the updated Zoi ({})...",
            "::".bold().blue(),
            own.exe.display()
        );
        crate::cmd::messages::tell();
        let error = reexec(&own.exe, &sources);
        eprintln!(
            "{}: could not start the updated Zoi ({error}); this one updates \
             the rest.",
            "Warning".yellow().bold()
        );
        let mut rest = resolve_upgrades(rest, yes)?;
        rest.find_unneeded()?;
        rest.keep_unless_agreed(unasked)?;
        rest.print_held_back();
        apply_upgrades(&rest.groups, yes, skipped, None, verbose)?;
        forget_notice();
        return Ok(true);
    }
    // The run before the update of Zoi itself took the snapshot of `/`.
    let snapshot = approved.is_none().then_some(UPDATE_ALL);
    if approved.is_some() {
        resolved.keep_unless_agreed(unasked)?;
    }
    apply_upgrades(&resolved.groups, unasked, skipped, snapshot, verbose)?;
    forget_notice();
    left_out.finish_replaced();
    Ok(true)
}

/// Takes back the notice that there are updates, unless some are left.
fn forget_notice() {
    if !security_only() {
        crate::cmd::update_notice::clear();
    }
}

/// The installed packages `zoi update --all` does not update.
struct LeftOut {
    /// The locked ones (`zoi pin`), as sources.
    pinned: Vec<String>,
    /// Those that could not be checked: their source and why.
    skipped: Vec<String>,
    /// How many have no newer version.
    up_to_date: usize,
    /// How many updates there are that `--security` leaves out.
    others: usize,
    /// Packages in one piece that were replaced with the sub-packages they
    /// were split into, with some of them left behind, each with its new
    /// build.
    replaced: Vec<(types::InstallManifest, types::Package)>
}

impl LeftOut {
    /// Clears away what is left of the packages in `replaced`. What fails is a
    /// warning: the next update tries it again.
    fn finish_replaced(&self) {
        if download_only() {
            return;
        }
        for (whole, new) in &self.replaced {
            if let Err(e) = finish_lost(whole, new) {
                eprintln!(
                    "{} could not clear away what is left of the earlier '{}' \
                     {}: {e:#}",
                    "Warning:".yellow().bold(),
                    whole.name,
                    whole.store_version()
                );
            }
        }
    }

    /// How many there are.
    fn count(&self) -> usize {
        self.pinned.len() + self.skipped.len() + self.up_to_date + self.others
    }
}

/// The package in one piece that is finished as root, through `zoi helper
/// finish-split`.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct FinishSplit {
    /// The package, as it was installed.
    pub whole: types::InstallManifest,
    /// The new build of it.
    pub new: types::Package
}

/// Finishes what is left of `whole`, whose new build `new` is installed in
/// pieces (see [`split::finish_lost`]), as root when that is needed. They are
/// there for the reason it was.
///
/// # Errors
///
/// Returns an error if the store cannot be written or the root helper fails.
fn finish_lost(
    whole: &types::InstallManifest,
    new: &types::Package
) -> Result<()> {
    take_over_reason(whole, new)?;
    if !zoi_core::utils::system_scope_needs_escalation(whole.scope) {
        split::finish_lost(whole, new);
        return Ok(());
    }
    println!(
        "{} Clearing away what is left of the earlier '{}' {}...",
        "::".bold().blue(),
        whole.name.cyan(),
        whole.store_version()
    );
    crate::pkg::helper::run_helper_as_root(
        "finish-split",
        &FinishSplit {
            whole: whole.clone(),
            new: new.clone()
        }
    )?;
    split::forget_lost(whole);
    Ok(())
}

/// The part of [`finish_lost`] that root does. Which sub-packages stand for all
/// of the package is what the recipe in the store says, if it is there, not
/// what is asked for: the files of a missing one would go.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or, changing
/// nothing, if `whole` is no system package, not one that was left behind or
/// not completely replaced, or `new` is another package.
pub fn finish_split_as_root(work: &FinishSplit) -> Result<()> {
    let FinishSplit { whole, new } = work;
    check_system_scope([whole])?;
    let installed = local::get_installed_manifests_in_scope(whole.scope)?;
    let lost = split::lost(&installed).into_iter().find(|lost| {
        same_package(lost, whole)
            && lost.store_version() == whole.store_version()
            && lost.name.eq_ignore_ascii_case(&new.name)
            && lost.repo.eq_ignore_ascii_case(&new.repo)
    });
    let Some(lost) = lost else {
        return Err(anyhow!(
            "nothing is left of '{}' {}",
            whole.name,
            whole.store_version()
        ));
    };
    let kept = split::kept_recipe(&lost);
    let new = kept.as_ref().unwrap_or(new);
    if !split::is_replaced(&lost, new) {
        return Err(anyhow!(
            "a sub-package that stands for '{}' is not installed",
            whole.name
        ));
    }
    split::finish_lost(&lost, new);
    Ok(())
}

/// Makes the sub-packages of `new` that stand for `whole` packages the user
/// asked for when that was one. They can be recorded as something others need.
///
/// # Errors
///
/// Returns an error as [`hand_over`] does.
fn take_over_reason(
    whole: &types::InstallManifest,
    new: &types::Package
) -> Result<()> {
    let is_direct = |m: &types::InstallManifest| {
        matches!(m.reason, types::InstallReason::Direct)
    };
    if !is_direct(whole) {
        return Ok(());
    }
    let to: Vec<_> = split::mains_of(whole, new)
        .into_iter()
        .flatten()
        .filter(|main| !is_direct(main))
        .map(|main| (main, true))
        .collect();
    if to.is_empty() {
        return Ok(());
    }
    hand_over(whole, to, new)
}

/// Ends a `zoi update --all` with nothing to install, which is because of
/// `state`. A Zoi with a newer boot setup than the one the boot files were
/// written with brings them up to date, update or not.
///
/// # Errors
///
/// Returns an error if the boot files could not be brought up to date.
fn nothing_to_update(
    scope: Option<types::Scope>,
    dry_run: bool,
    state: &str
) -> Result<()> {
    if dry_run
        || download_only()
        || scope.is_some_and(|s| s != types::Scope::System)
    {
        return Ok(());
    }
    let problems = crate::cmd::post_transaction::refresh_boot_setup();
    if problems.is_empty() {
        return Ok(());
    }
    Err(crate::cmd::post_transaction::failure(state, &problems))
}

/// The bytes that updating `candidates` and installing `dependencies`
/// downloads, and by how many the installed packages grow.
fn total_sizes(
    candidates: &[UpdateCandidate],
    dependencies: &[NewDependency<'_>]
) -> (u64, i64) {
    let sizes = candidates
        .iter()
        .map(|c| (c.download_size, c.net_size()))
        .chain(
            dependencies
                .iter()
                .map(|node| (node.download, node.installed as i64))
        );
    sizes.fold((0, 0), |(download, net), (d, n)| (download + d, net + n))
}

/// The download and installed size of `node`.
fn node_sizes(node: &install::resolver::InstallNode) -> (u64, u64) {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    install::util::get_package_sizes(&pkg, &node.registry_handle, &node.version)
}

/// The download and installed size of `node`, installed with `action`.
fn planned_sizes(
    node: &install::resolver::InstallNode,
    action: Option<&install::plan::InstallAction>
) -> (u64, u64) {
    let (whole, installed) = node_sizes(node);
    let download = match action {
        Some(install::plan::InstallAction::DownloadAndInstall(details)) => {
            details.to_download(false)
        }
        _ => whole
    };
    (download, installed)
}

/// A package that is installed anew for an update.
struct NewDependency<'a> {
    /// It.
    node: &'a install::resolver::InstallNode,
    /// How many bytes are downloaded for it.
    download: u64,
    /// How many it has installed.
    installed: u64
}

/// The packages `graph` installs with `plan` that replace none of `targets`,
/// by node ID.
fn new_dependencies<'a>(
    graph: &'a install::resolver::DependencyGraph,
    plan: &HashMap<String, install::plan::InstallAction>,
    targets: &[types::InstallManifest]
) -> Vec<NewDependency<'a>> {
    let mut nodes: Vec<_> = graph
        .nodes
        .iter()
        .filter(|(_, node)| target_of(node, &graph.nodes, targets).is_none())
        .collect();
    nodes.sort_by_key(|(id, _)| *id);
    nodes
        .into_iter()
        .map(|(id, node)| {
            let (download, installed) = planned_sizes(node, plan.get(id));
            NewDependency {
                node,
                download,
                installed
            }
        })
        .collect()
}

/// A new dependency in a `--plan-json` plan.
fn new_dependency_json(dependency: &NewDependency<'_>) -> serde_json::Value {
    let node = dependency.node;
    json!({
        "source": node.progress_name(),
        "name": node.pkg.name,
        "sub_package": node.sub_package,
        "version": node.version,
        "revision": node.revision,
        "download_bytes": dependency.download,
        "net_size_bytes": dependency.installed,
    })
}

/// The `--plan-json` plan of `zoi update --all`: `candidates` are updated,
/// `resolved` says what comes with them. When they could not be resolved,
/// `unresolved` says why.
fn update_all_plan(
    dry_run: bool,
    interactive: bool,
    left_out: &LeftOut,
    candidates: &[UpdateCandidate],
    resolved: &Resolved,
    unresolved: Option<&anyhow::Error>
) -> serde_json::Value {
    let packages: Vec<_> = candidates
        .iter()
        .map(|c| {
            json!({
                "source": c.source,
                "name": c.new_pkg.name,
                "sub_package": c.old_manifest.sub_package,
                "from_version": c.old_manifest.version,
                "from_revision": c.old_manifest.revision,
                "to_version": c.new_version,
                "to_revision": c.new_pkg.revision,
                "download_bytes": c.download_size,
                "net_size_bytes": c.net_size(),
                "advisories_old": c.advisories.before,
                "advisories_new": c.advisories.after,
                "advisories_fixed": security::fixed_json(c),
            })
        })
        .collect();
    let held_back: Vec<_> = resolved
        .held_back
        .iter()
        .map(|c| {
            json!({
                "source": c.source,
                "name": c.new_pkg.name,
                "sub_package": c.old_manifest.sub_package,
                "installed_version": c.old_manifest.version,
                "installed_revision": c.old_manifest.revision,
                "available_version": c.new_version,
                "available_revision": c.new_pkg.revision,
                "reason": c.held_for,
            })
        })
        .collect();
    let dependencies = resolved.new_dependencies();
    let (download_size, net_size) = total_sizes(candidates, &dependencies);
    let unneeded = resolved.unneeded();
    json!({
        "dry_run": dry_run,
        "interactive": interactive,
        "totals": {
            "candidates": candidates.len(),
            "new_dependencies": dependencies.len(),
            "removed": unneeded.len(),
            "held_back": held_back.len(),
            "pinned_skipped": left_out.pinned.len(),
            "other_skipped": left_out.skipped.len(),
            "not_security": left_out.others,
            "up_to_date": left_out.up_to_date,
            "download_bytes": download_size,
            "net_size_bytes": net_size - freed(&unneeded),
        },
        "pinned": left_out.pinned,
        "skipped": left_out.skipped,
        "held_back": held_back,
        "packages": packages,
        "new_dependencies": dependencies
            .iter()
            .map(new_dependency_json)
            .collect::<Vec<_>>(),
        "removed": unneeded.iter().map(removed_json).collect::<Vec<_>>(),
        "error": unresolved.map(|e| format!("{e:#}")),
    })
}

/// The updates of one scope, resolved: what is installed and how.
#[derive(Default)]
struct ResolvedUpdate {
    /// The new builds and the dependencies they newly need.
    graph: install::resolver::DependencyGraph,
    /// How each of them is installed.
    plan: HashMap<String, install::plan::InstallAction>,
    /// Dependencies outside Zoi (`native:`, `pip:`, ...).
    external: Vec<String>,
    /// Installed dependencies that are too old for the new builds.
    outdated: Vec<install::resolver::OutdatedDependency>
}

/// Resolves the package `source` to install anew in `scope`, leaving out
/// dependencies that are installed already.
///
/// # Errors
///
/// Returns an error if it cannot be resolved, or the installed packages
/// cannot be read.
fn resolve_new(
    source: &str,
    scope: types::Scope,
    yes: bool
) -> Result<ResolvedUpdate> {
    let (mut graph, external) = install::resolver::resolve_dependency_graph(
        &[source.to_string()],
        Some(scope),
        true,
        yes,
        false,
        None,
        true,
        None
    )?;
    let outdated = drop_installed_dependencies(&mut graph, &[], scope)?;
    let plan = install::plan::create_install_plan(&graph.nodes, None, false)?;
    let unpublished =
        install::published::unpublished_downloads(&graph.nodes, &plan);
    if !unpublished.is_empty() {
        return Err(install::published::not_published(
            &unpublished,
            &graph,
            "Try again later."
        ));
    }
    Ok(ResolvedUpdate {
        graph,
        plan,
        external,
        outdated
    })
}

/// What each file system has to hold for everything `updates` download and
/// install.
///
/// # Errors
///
/// Returns an error if the installed packages or Zoi's directories cannot be
/// read.
fn space_needs<'a>(
    updates: impl Iterator<Item = &'a ResolvedUpdate>
) -> Result<Vec<install::space::FileSystemNeed>> {
    let plans: Vec<install::space::SpacePlan<'_>> = updates
        .map(|update| install::space::SpacePlan {
            nodes: &update.graph.nodes,
            actions: &update.plan,
            fresh: false
        })
        .collect();
    install::space::file_system_needs(&plans, &local::get_installed_packages()?)
}

/// Checks that everything `updates` download and install fits on the disk.
///
/// # Errors
///
/// Returns an error naming each place without enough space, or if the
/// installed packages cannot be read.
fn check_space<'a>(
    updates: impl Iterator<Item = &'a ResolvedUpdate>
) -> Result<()> {
    install::space::check(&space_needs(updates)?)
}

/// Downloads and verifies the archives `update` installs into the archive
/// cache. Returns how many, and the packages without a pre-built archive.
///
/// # Errors
///
/// Returns an error if an archive cannot be downloaded or verified.
fn download_archives(update: &ResolvedUpdate) -> Result<(usize, Vec<String>)> {
    let mut downloaded = 0usize;
    let mut from_source = Vec::new();
    let mut ids: Vec<&String> = update.plan.keys().collect();
    ids.sort();
    for id in ids {
        let (Some(action), Some(node)) =
            (update.plan.get(id), update.graph.nodes.get(id))
        else {
            continue;
        };
        match action {
            install::plan::InstallAction::DownloadAndInstall(details) => {
                install::installer::download_and_cache_archive(
                    node, details, None, false, false
                )?;
                progress::package(
                    &node.progress_name(),
                    &node.store_version(),
                    State::Ready
                );
                downloaded += 1;
            }
            _ => from_source.push(node.pkg.name.clone())
        }
    }
    Ok((downloaded, from_source))
}

/// Downloads and verifies the archives `zoi update --all` would install
/// for `groups` (the new dependencies too) into the archive cache, changing
/// nothing else (`--download-only`). Packages without a pre-built archive
/// are reported: they would be built from source.
///
/// # Errors
///
/// Returns an error if there is not enough disk space, or an archive cannot
/// be downloaded or verified.
fn download_upgrades(groups: &[UpgradeGroup], yes: bool) -> Result<()> {
    // Nobody is there to ask when they are installed (an offline update), so
    // what that would refuse is refused while somebody is.
    if yes {
        let all = all_nodes(groups);
        let installed = local::get_installed_packages()?;
        install::preflight::check_for_vulnerabilities(&all, &installed, yes)?;
        let breaks = install::abi_check::planned_breaks(
            &all,
            &without(installed, &unneeded_of(groups))
        );
        accept_broken(&breaks, yes)?;
    }
    let updates: Vec<&ResolvedUpdate> =
        groups.iter().map(|group| &group.update).collect();
    check_space(updates.iter().copied())?;

    progress::plan(install::plan::progress_sizes(
        updates.iter().flat_map(|update| {
            update.plan.iter().filter_map(|(id, action)| {
                Some((update.graph.nodes.get(id)?, action))
            })
        }),
        false
    ));
    progress::phase(Phase::Download);
    let mut downloaded = 0usize;
    let mut from_source = Vec::new();
    for update in &updates {
        let (count, without_archive) = download_archives(update)?;
        downloaded += count;
        from_source.extend(without_archive);
    }
    println!(
        "{} {downloaded} archive(s) downloaded and verified; nothing was \
         installed.",
        "::".bold().blue()
    );
    if !from_source.is_empty() {
        from_source.sort();
        from_source.dedup();
        eprintln!(
            "{} No pre-built archive (built from source when installed): {}",
            "Note:".yellow(),
            from_source.join(", ")
        );
    }
    Ok(())
}

/// The updates of one scope, installed together in dependency order.
struct UpgradeGroup {
    /// The updates.
    candidates: Vec<UpdateCandidate>,
    /// The installed builds they replace.
    targets: Vec<types::InstallManifest>,
    /// The scope they are installed in.
    scope: types::Scope,
    /// What is installed for them.
    update: ResolvedUpdate,
    /// The dependencies that are removed after that (see
    /// [`Resolved::find_unneeded`]).
    unneeded: Vec<types::InstallManifest>
}

impl UpgradeGroup {
    /// Resolves the updates `candidates`, all installed in `scope`,
    /// together. Dependencies that are installed already are left out.
    ///
    /// An update that does not fit the others or an installed package that
    /// stays (one of them needs an older version) is held back: it is not
    /// part of the group, and returned with it. So is one that needs an
    /// update held back, and one whose build is not published yet, unless its
    /// last published build is an update too. There is no group when that is
    /// all of them.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be resolved, or the installed
    /// packages cannot be read.
    fn resolve(
        mut candidates: Vec<UpdateCandidate>,
        scope: types::Scope,
        yes: bool
    ) -> Result<(Option<Self>, Vec<UpdateCandidate>)> {
        let mut held_back: Vec<UpdateCandidate> = Vec::new();
        let installed = local::get_installed_packages()?;
        while !candidates.is_empty() {
            let sources: Vec<String> =
                candidates.iter().map(|c| c.source.clone()).collect();
            let (mut graph, external) = install::resolver::resolve_with(
                &install::resolver::Inputs {
                    sources: &sources,
                    scope: Some(scope),
                    yes,
                    all_optional: false,
                    build_type: None,
                    quiet: true,
                    project_config: None
                },
                &install::older::Policy {
                    reinstall: install::older::Reinstall::Requested,
                    newest_only: None,
                    silent: true
                }
            )?;
            let (fitting, held) = fit_candidates(candidates, &graph);
            candidates = fitting;
            if !held.is_empty() {
                // Again without them, for what the others need.
                held_back.extend(held);
                continue;
            }
            let targets: Vec<types::InstallManifest> =
                candidates.iter().map(|c| c.old_manifest.clone()).collect();
            let outdated =
                drop_installed_dependencies(&mut graph, &targets, scope)?;
            let plan =
                install::plan::create_install_plan(&graph.nodes, None, false)?;
            let mut misfits =
                misfits(&graph, &installed, &outdated, &held_back);
            for id in install::published::unpublished_nodes(&plan) {
                if let Some(node) = graph.nodes.get(&id) {
                    let reason = install::older::being_built(
                        &node.pkg.name,
                        node.sub_package.as_deref(),
                        &node.store_version()
                    );
                    misfits.entry(id).or_insert((reason, None));
                }
            }
            let mut held = Vec::new();
            let mut fitting = Vec::new();
            for mut candidate in candidates {
                if let Some((reason, by)) =
                    held_for(&graph, &candidate.old_manifest, &misfits)
                {
                    candidate.held_for = Some(reason);
                    candidate.held_by = by;
                    held.push(candidate);
                } else {
                    fitting.push(candidate);
                }
            }
            candidates = fitting;
            if !held.is_empty() {
                held_back.extend(held);
                continue;
            }
            graph.announce_older();
            let group = Self {
                candidates,
                targets,
                scope,
                update: ResolvedUpdate {
                    graph,
                    plan,
                    external,
                    outdated
                },
                unneeded: Vec::new()
            };
            return Ok((Some(group), held_back));
        }
        Ok((None, held_back))
    }

    /// The update that replaces the installed build `old`.
    fn candidate_for(
        &self,
        old: &types::InstallManifest
    ) -> Option<&UpdateCandidate> {
        self.candidates.iter().find(|c| {
            same_package(&c.old_manifest, old)
                && c.old_manifest.sub_package == old.sub_package
        })
    }

    /// Splits `upgrades` of this group by package, each with its new
    /// recipe.
    fn by_package(
        &self,
        upgrades: Vec<Replaced>
    ) -> Vec<(Vec<Replaced>, types::Package)> {
        let mut packages: Vec<(Vec<Replaced>, types::Package)> = Vec::new();
        for upgrade in upgrades {
            let known = packages.iter_mut().find(|(done, _)| {
                done.first()
                    .is_some_and(|(old, _)| same_package(old, &upgrade.0))
            });
            if let Some((done, _)) = known {
                done.push(upgrade);
            } else if let Some(candidate) = self.candidate_for(&upgrade.0) {
                let new_pkg = candidate.new_pkg.clone();
                packages.push((vec![upgrade], new_pkg));
            }
        }
        packages
    }
}

/// The packages of `graph` (node IDs) that cannot be installed as they are:
/// new builds an installed package that stays does not accept, those that
/// need a newer build of a package whose update is `held_back`, and those
/// that would replace a locked package. Each with the reason, and the
/// installed package that has to be updated first, if that is it.
fn misfits(
    graph: &install::resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    outdated: &[install::resolver::OutdatedDependency],
    held_back: &[UpdateCandidate]
) -> BTreeMap<String, (String, Option<String>)> {
    let broken =
        install::requirements::broken_requirements(&graph.nodes, installed);
    // `--security` updates only some, so what is not updated stays. It is the
    // reason then (see `security::select`).
    let is_held = |dep: &install::resolver::OutdatedDependency| {
        security_only()
            || held_back.iter().any(|candidate| {
                same_package(&candidate.old_manifest, &dep.installed)
                    && candidate.old_manifest.sub_package
                        == dep.installed.sub_package
            })
    };
    broken
        .into_iter()
        .map(|requirement| {
            let reason = format!(
                "{} needs {}",
                requirement.needed_by, requirement.needs
            );
            (requirement.node, (reason, Some(requirement.needed_by)))
        })
        .chain(outdated.iter().filter(|dep| is_held(dep)).map(|dep| {
            let reason = format!(
                "{} needs the update of {}, which is held back",
                dep.needed_by,
                dep.name()
            );
            (dep.parent.clone(), (reason, Some(dep.name())))
        }))
        .chain(graph.nodes.iter().filter_map(|(id, node)| {
            install::preflight::replaces_locked(node, installed)
                .map(|reason| (id.clone(), (reason, None)))
        }))
        .collect()
}

/// Why the build of `old` that `graph` installs cannot be: it is one of
/// `misfits`, or needs one. See there for what is returned.
fn held_for(
    graph: &install::resolver::DependencyGraph,
    old: &types::InstallManifest,
    misfits: &BTreeMap<String, (String, Option<String>)>
) -> Option<(String, Option<String>)> {
    let mut nodes = graph
        .nodes
        .iter()
        .filter(|(_, node)| is_build_of(node, old))
        .map(|(id, _)| id);
    nodes.find_map(|id| {
        misfits.get(id).cloned().or_else(|| {
            misfits
                .iter()
                .find(|(misfit, _)| graph.reaches(id, misfit))
                .map(|(_, reason)| reason.clone())
        })
    })
}

/// Compares `candidates` with the builds `graph` has for them. Returns
/// those it updates, with the version it has, and those it does not.
fn fit_candidates(
    candidates: Vec<UpdateCandidate>,
    graph: &install::resolver::DependencyGraph
) -> (Vec<UpdateCandidate>, Vec<UpdateCandidate>) {
    let mut fitting = Vec::new();
    let mut held_back = Vec::new();
    for mut candidate in candidates {
        let old = &candidate.old_manifest;
        let node = graph
            .nodes
            .values()
            .filter(|node| is_build_of(node, old))
            .max_by_key(|node| from_registry_of(node, old));
        let installed = zoi_core::version::FullVersion::new(
            old.epoch,
            &old.version,
            &old.revision
        );
        let found = node.map(|node| {
            let new = zoi_core::version::FullVersion::new(
                node.pkg.epoch,
                &node.version,
                &node.revision
            );
            (node, new)
        });
        let Some((node, new)) = found
            .filter(|(_, new)| zoi_core::version::is_newer(installed, *new))
        else {
            candidate.held_for = install::requirements::refused_by(
                &graph.nodes,
                old,
                candidate.new_pkg.epoch,
                &candidate.new_version
            )
            .map(|(package, needs)| format!("{package} needs {needs}"))
            .or_else(|| {
                let (node, _) = found?;
                graph
                    .older_build(node)
                    .map(install::older::OlderBuild::being_built)
            });
            held_back.push(candidate);
            continue;
        };
        if node.version != candidate.new_version
            || node.pkg.epoch != candidate.new_pkg.epoch
            || node.revision != candidate.new_pkg.revision
        {
            candidate.advisories =
                advisory_change(old, new).unwrap_or_default();
            (candidate.download_size, candidate.new_installed_size) =
                node_sizes(node);
            candidate.new_version.clone_from(&node.version);
            candidate.new_pkg = node.pkg.clone();
        }
        fitting.push(candidate);
    }
    (fitting, held_back)
}

/// What `zoi update --all` installs, resolved.
#[derive(Default)]
struct Resolved {
    /// The updates, by scope, in the order they are installed.
    groups: Vec<UpgradeGroup>,
    /// Updates that do not fit the others.
    held_back: Vec<UpdateCandidate>
}

impl Resolved {
    /// The updates that are installed.
    fn updates(&self) -> Vec<UpdateCandidate> {
        self.groups
            .iter()
            .flat_map(|group| group.candidates.iter().cloned())
            .collect()
    }

    /// Works out which dependencies the updates leave that nothing needs any
    /// more, and takes them out of the updates: they are removed. How much is
    /// downloaded for the others is settled then.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed packages cannot be read.
    fn find_unneeded(&mut self) -> Result<()> {
        for group in &mut self.groups {
            group.unneeded = unneeded_after(
                &group.update.graph,
                &group.targets,
                group.scope
            )?;
            leave_out(
                &group.unneeded,
                &mut group.update.graph,
                &mut group.update.plan,
                &mut group.targets
            );
            let unneeded = &group.unneeded;
            group.candidates.retain(|candidate| {
                !unneeded.iter().any(|m| {
                    crate::pkg::uninstall::plan::same_package(
                        m,
                        &candidate.old_manifest
                    )
                })
            });
            for candidate in &mut group.candidates {
                let node = group.update.graph.nodes.iter().find(|(_, node)| {
                    is_build_of(node, &candidate.old_manifest)
                });
                if let Some((id, node)) = node {
                    (candidate.download_size, _) =
                        planned_sizes(node, group.update.plan.get(id));
                }
            }
        }
        Ok(())
    }

    /// Asks about the packages that are removed, for updates that were agreed
    /// to before these were known. They stay if the user wants that.
    ///
    /// # Errors
    ///
    /// Returns an error if there is nobody to ask and `yes` is not set.
    fn keep_unless_agreed(&mut self, yes: bool) -> Result<()> {
        let unneeded = self.unneeded();
        if unneeded.is_empty() {
            return Ok(());
        }
        let config = config::read_config().unwrap_or_default();
        let sizes = sizes_of(&unneeded);
        crate::cmd::uninstall::removal_listing(
            &crate::cmd::uninstall::listed(&unneeded, &sizes, &config),
            sizes.iter().sum()
        )
        .print();
        if !crate::utils::confirm_command(
            "\n:: Remove these packages, which nothing needs any more?",
            yes
        )? {
            for group in &mut self.groups {
                group.unneeded.clear();
            }
        }
        Ok(())
    }

    /// The packages that are removed after the updates.
    fn unneeded(&self) -> Vec<types::InstallManifest> {
        unneeded_of(&self.groups)
    }

    /// The packages that are installed anew for the updates.
    fn new_dependencies(&self) -> Vec<NewDependency<'_>> {
        self.groups
            .iter()
            .flat_map(|group| {
                new_dependencies(
                    &group.update.graph,
                    &group.update.plan,
                    &group.targets
                )
            })
            .collect()
    }

    /// Lists the updates that are held back, if there are any.
    fn print_held_back(&self) {
        if self.held_back.is_empty() {
            return;
        }
        println!(
            "\n{} Held back (the new version cannot be installed now)",
            "::".bold().blue()
        );
        for candidate in &self.held_back {
            println!(
                "  - {} {} ({} is available)",
                candidate.source.yellow(),
                candidate.old_manifest.version,
                candidate.new_version
            );
            if let Some(reason) = &candidate.held_for {
                println!("    {}", reason.dimmed());
            }
        }
    }
}

/// Resolves `candidates`: those of a scope together, the system's first.
///
/// # Errors
///
/// Returns an error if the updates of a scope cannot be resolved.
fn resolve_upgrades(
    mut candidates: Vec<UpdateCandidate>,
    yes: bool
) -> Result<Resolved> {
    let mut resolved = Resolved::default();
    for scope in [
        types::Scope::System,
        types::Scope::User,
        types::Scope::Project
    ] {
        let (in_scope, others) = candidates
            .into_iter()
            .partition(|c| c.old_manifest.scope == scope);
        candidates = others;
        let (group, held_back) = UpgradeGroup::resolve(in_scope, scope, yes)
            .map_err(|e| {
                let reason = anyhow!(
                    "The updates could not be resolved: {e:#}\nNothing was \
                     changed."
                );
                Code::keep(&e, reason)
            })?;
        resolved.groups.extend(group);
        resolved.held_back.extend(held_back);
    }
    Ok(resolved)
}

/// The packages that are removed after the updates of `groups`.
fn unneeded_of(groups: &[UpgradeGroup]) -> Vec<types::InstallManifest> {
    groups
        .iter()
        .flat_map(|group| group.unneeded.iter().cloned())
        .collect()
}

/// Everything `groups` install, only to look at and never to install from: a
/// package two updates need is in it twice, once for each.
fn all_nodes(groups: &[UpgradeGroup]) -> install::resolver::DependencyGraph {
    let mut all = install::resolver::DependencyGraph::new();
    for (index, group) in groups.iter().enumerate() {
        for (id, node) in &group.update.graph.nodes {
            all.nodes.insert(format!("{index}/{id}"), node.clone());
        }
    }
    all
}

/// Makes the checks of an install over everything `groups` install:
/// conflicts (among the updates too), the policy, scopes, advisories,
/// libraries installed packages still need, and the disk space. The files of
/// other packages are checked once the archives are here (see
/// [`check_files`]).
///
/// # Errors
///
/// Returns an error naming what refuses the update, or when the user
/// declines a question.
fn check_upgrades(groups: &[UpgradeGroup], yes: bool) -> Result<()> {
    println!("{} Looking for conflicts...", "::".bold().blue());
    let graphs: Vec<&install::resolver::DependencyGraph> =
        groups.iter().map(|group| &group.update.graph).collect();
    // What is too old for one update can be updated by another one.
    let outdated: Vec<&install::resolver::OutdatedDependency> = groups
        .iter()
        .flat_map(|group| &group.update.outdated)
        .filter(|dep| {
            !graphs
                .iter()
                .flat_map(|graph| graph.nodes.values())
                .any(|node| {
                    node.version == dep.resolved
                        && node.pkg.name == dep.installed.name
                        && node.pkg.repo == dep.installed.repo
                        && node.sub_package == dep.installed.sub_package
                })
        })
        .collect();
    refuse_outdated(&outdated)?;
    let installed = local::get_installed_packages()?;
    install::preflight::check_upgrade_conflicts(&graphs, &installed, yes)
        .map_err(|e| Code::Conflict.mark(e))?;

    let all = all_nodes(groups);
    install::preflight::check_refusals(&all, &installed)?;
    install::preflight::check_for_vulnerabilities(&all, &installed, yes)?;
    let breaks = install::abi_check::planned_breaks(
        &all,
        &without(installed, &unneeded_of(groups))
    );
    accept_broken(&breaks, yes)?;
    println!("{} Checking available disk space...", "::".bold().blue());
    check_space(groups.iter().map(|group| &group.update))
}

/// Whether `action` builds a package here, which can install others first:
/// those it needs only to be built.
pub(crate) fn is_build(action: &install::plan::InstallAction) -> bool {
    match action {
        install::plan::InstallAction::DownloadAndInstall(_) => false,
        install::plan::InstallAction::InstallFromArchive(path) => {
            path.extension().is_some_and(|ext| ext == "zsa")
        }
        install::plan::InstallAction::BuildAndInstall => true
    }
}

/// The packages that were installed before others are built, whose build
/// dependencies are removed again when nothing comes of the update.
struct BeforeBuilds(Vec<types::InstallManifest>);

impl BeforeBuilds {
    /// What is installed now, if one of `actions` builds a package.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed packages cannot be read.
    fn note<'a>(
        actions: impl IntoIterator<Item = &'a install::plan::InstallAction>
    ) -> Result<Option<Self>> {
        actions
            .into_iter()
            .any(is_build)
            .then(|| local::get_installed_packages().map(Self))
            .transpose()
    }

    /// Removes the packages that were installed since. One that replaced
    /// another version stays, and is named, like one that cannot be removed.
    fn restore(self) {
        let installed = match local::get_installed_packages() {
            Ok(installed) => installed,
            Err(e) => {
                eprintln!(
                    "{} The packages installed for a build stay installed: \
                     {e:#}",
                    "Warning:".yellow().bold()
                );
                return;
            }
        };
        for manifest in installed {
            let before = self.0.iter().find(|old| {
                same_package(old, &manifest)
                    && old.sub_package == manifest.sub_package
            });
            if let Some(before) = before {
                if !crate::pkg::uninstall::same_build(before, &manifest) {
                    eprintln!(
                        "{} {} was changed from {} to {} for a build, and \
                         stays so.",
                        "Warning:".yellow().bold(),
                        manifest_label(&manifest),
                        before.store_version(),
                        manifest.store_version()
                    );
                }
                continue;
            }
            if let Err(e) =
                crate::pkg::uninstall::rollback_install(&manifest, true)
            {
                eprintln!(
                    "{} {} was installed for a build and stays installed: \
                     {e:#}",
                    "Warning:".yellow().bold(),
                    manifest_label(&manifest)
                );
            }
        }
    }
}

/// Downloads and verifies (or builds) every package of `groups` (a graph and
/// its plan each), before any of them is installed. Returns them for each
/// group, by graph node ID. `unneeded` are removed later, which counts for the
/// progress.
///
/// Nothing is built before everything else is there: a build installs what
/// it needs (see [`BeforeBuilds`]).
///
/// # Errors
///
/// Returns an error naming the packages that could not be prepared.
pub(crate) fn prepare_upgrades(
    groups: &[(
        &install::resolver::DependencyGraph,
        &HashMap<String, install::plan::InstallAction>
    )],
    unneeded: &[types::InstallManifest],
    verbose: bool,
    live: &Live
) -> Result<Vec<HashMap<String, install::installer::PreparedNode>>> {
    /// A package to prepare: its group, node ID, node and action.
    type Item<'a> = (
        usize,
        &'a String,
        &'a install::resolver::InstallNode,
        &'a install::plan::InstallAction
    );
    // Two groups can install the same new dependency, so the IDs carry the
    // group. Nothing waits for anything: nothing is installed yet.
    let mut items: HashMap<String, Item<'_>> = HashMap::new();
    let mut tasks = Vec::new();
    for (index, (graph, plan)) in groups.iter().enumerate() {
        for (id, action) in *plan {
            let Some(node) = graph.nodes.get(id) else {
                continue;
            };
            let task = format!("{index}/{id}");
            tasks.push(pipeline::Task {
                id: task.clone(),
                deps: Vec::new(),
                lane: lane_of(action),
                size: action.size()
            });
            items.insert(task, (index, id, node, action));
        }
    }
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let removed = unneeded
        .iter()
        .map(|manifest| (crate::cmd::uninstall::progress_name(manifest), 0));
    progress::plan(
        install::plan::progress_sizes(
            items.values().map(|(_, _, node, action)| (*node, *action)),
            false
        )
        .into_iter()
        .chain(removed)
    );
    let item = |task: &str| {
        items
            .get(task)
            .ok_or_else(|| anyhow!("Package '{task}' missing from the update"))
    };

    let prepared = Mutex::new(vec![HashMap::new(); groups.len()]);
    let prepare = |tasks: &[pipeline::Task]| {
        pipeline::run(
            tasks,
            pipeline::Gate::PrepareOnly,
            pipeline::Workers::from_config(),
            |task| {
                let (_, _, node, action) = item(task)?;
                install::installer::prepare_node(
                    node,
                    action,
                    Some(live),
                    None,
                    verbose,
                    false
                )
            },
            |_| Ok(pipeline::Order::new()),
            |task, node| {
                let (index, id, ..) = item(task)?;
                if let Some(group) = prepared
                    .lock()
                    .map_err(|e| anyhow!("mutex poisoned: {e}"))?
                    .get_mut(*index)
                {
                    group.insert((*id).clone(), node);
                }
                Ok(())
            }
        )
        .map(|_| ())
    };
    let (builds, others): (Vec<_>, Vec<_>) =
        tasks.into_iter().partition(|task| {
            items
                .get(&task.id)
                .is_some_and(|(_, _, _, action)| is_build(action))
        });
    let done = prepare(&others).and_then(|()| {
        if builds.is_empty() {
            Ok(())
        } else {
            prepare(&builds)
        }
    });
    done.map_err(|mut failures| {
        for failure in &mut failures {
            failure.id = failure.id.take().map(|id| {
                id.split_once('/').map_or(id.clone(), |(_, id)| id.into())
            });
        }
        pipeline::failures_to_error(failures)
    })?;
    prepared
        .into_inner()
        .map_err(|e| anyhow!("mutex poisoned: {e}"))
}

/// Checks the files of the packages `prepared` for `groups` together (see
/// [`install::file_conflicts::check_prepared`]).
///
/// # Errors
///
/// Returns an error if they would overwrite files that are not theirs.
fn check_files(
    groups: &[(
        &install::resolver::DependencyGraph,
        &HashMap<String, install::plan::InstallAction>
    )],
    prepared: &[HashMap<String, install::installer::PreparedNode>],
    yes: bool
) -> Result<()> {
    progress::phase(Phase::Verify);
    install::file_conflicts::check_prepared(
        groups
            .iter()
            .zip(prepared)
            .flat_map(|(&(graph, _), prepared)| {
                prepared.iter().filter_map(move |(id, prepared)| {
                    Some((graph.nodes.get(id)?, prepared))
                })
            }),
        yes
    )
    .map(|_| ())
}

/// The command whose snapshots [`apply_upgrades`] takes for all updates.
const UPDATE_ALL: &str = "zoi update --all";

/// Upgrades `groups` in one transaction, one group after the other: Phase 2
/// of `zoi update --all`. Everything is checked, downloaded and verified
/// before the first package changes. `skipped` counts the packages left out
/// (pinned, not checked, held back, up to date) for the summary; with
/// `snapshot`, the command that updates, a snapshot of `/` is taken first when
/// the `snapshots` setting asks for one.
///
/// # Errors
///
/// Returns an error if a package failed to upgrade (everything is rolled
/// back), or a step after the upgrade failed.
fn apply_upgrades(
    groups: &[UpgradeGroup],
    yes: bool,
    skipped: usize,
    snapshot: Option<&str>,
    verbose: bool
) -> Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    // --- Phase 2: Transactional Upgrade ---
    check_upgrades(groups, yes)?;
    let count = groups.iter().map(|group| group.update.plan.len()).sum();
    let live = Live::packages(count, verbose);
    let condensed = live.is_condensed();
    let work: Vec<_> = groups
        .iter()
        .map(|group| (&group.update.graph, &group.update.plan))
        .collect();
    let before =
        BeforeBuilds::note(work.iter().flat_map(|(_, plan)| plan.values()))?;
    let unneeded = unneeded_of(groups);
    let _scans = install::archive_trust::keep_scans();
    let prepared = prepare_upgrades(&work, &unneeded, verbose, &live)
        .map_err(|e| {
            e.context(
                "Not every package could be prepared; nothing was changed"
            )
        })
        .and_then(|prepared| {
            live.enter(Stage::Check);
            check_files(&work, &prepared, yes).map(|()| prepared)
        });
    if let (Err(_), Some(before)) = (&prepared, before) {
        before.restore();
    }
    let prepared = prepared?;

    // A snapshot of `/` before system packages change, when the `snapshots`
    // setting asks for one (held until the upgrade ends).
    let _snapshot = snapshot
        .filter(|_| groups.iter().any(|g| g.scope == types::Scope::System))
        .map(|command| {
            crate::cmd::snapshot::PreSnapshot::take(
                zoi_system::snapshot::Trigger::Update,
                command
            )
        })
        .transpose()?;

    // Preserve the current kernel before anything removes it: upgrading the
    // kernel package deletes the previous version's files, and with them the
    // only copy of the kernel this machine is currently running.
    if groups
        .iter()
        .flat_map(|g| &g.targets)
        .any(crate::cmd::post_transaction::updates_running_kernel)
    {
        crate::cmd::post_transaction::retain_kernels_before_upgrade()?;
    }

    // Hooks that must see the old versions before they are replaced, once
    // for the whole upgrade (the same scope the PostTransaction run uses).
    crate::cmd::post_transaction::run_pre_transaction_hooks(
        &groups.iter().flat_map(|g| &g.targets).collect::<Vec<_>>(),
        "upgrade",
        groups.first().map_or(types::Scope::User, |g| g.scope)
    );
    for group in groups {
        before_removal(&group.unneeded, group.scope);
    }
    install_external_dependencies(
        groups.iter().flat_map(|g| {
            g.update
                .external
                .iter()
                .map(move |dep| (dep.as_str(), g.scope))
        }),
        yes,
        &live
    )?;
    // Ctrl+C from here on undoes what was upgraded.
    let _interrupts = crate::interrupt::start();
    // Looked up while their sub-packages are there, which they are found by.
    let wholes = split::lost(&unneeded);
    let transaction = Mutex::new(transaction::begin()?);
    let transaction_id = transaction.lock().expect("mutex poisoned").id.clone();

    // Written once, before the transaction is committed or rolled back.
    let records = crate::pkg::recorder::Batch::open();
    let upgraded = groups
        .iter()
        .zip(&prepared)
        .map(|(group, ready)| {
            let upgrades =
                install_group(group, ready, &transaction, &live, yes)?;
            Ok(group.by_package(upgrades))
        })
        .collect::<Result<Vec<_>>>()
        .and_then(|upgraded| {
            remove_from_other_registries(&transaction, yes)?;
            remove_unneeded(&unneeded, &transaction, yes).map(|()| upgraded)
        });
    drop(records);
    let upgraded: Vec<(Vec<Replaced>, types::Package)> = match upgraded {
        Ok(upgraded) => {
            live.summarize("Updated", count);
            upgraded.into_iter().flatten().collect()
        }
        Err(e) => {
            drop(live);
            eprintln!(
                "\n{}: The upgrade failed. Rolling back all changes...",
                "Error".red().bold()
            );
            crate::cmd::post_transaction::rollback(&transaction_id)?;
            ux::print_transaction_summary(&ux::TransactionSummary {
                command: "update".to_string(),
                success: 0,
                failed: groups.iter().map(|g| g.candidates.len()).sum(),
                skipped
            });
            return Err(Code::keep(&e, anyhow!("Update failed: {e:#}")));
        }
    };

    let first_scope = groups.first().map_or(types::Scope::User, |g| g.scope);
    // Global hooks, alternatives and, on a ZoiOS system upgrading its kernel,
    // the initramfs and boot entries: `zoi update --all` is its rolling
    // upgrade path.
    let mut problems =
        crate::cmd::post_transaction::run(&transaction_id, first_scope);
    crate::cmd::post_transaction::commit(&transaction_id)?;
    problems.extend(crate::cmd::uninstall::remove_rests(&wholes, yes));

    println!("\n{} The upgrade was committed.", "Success:".green());
    let live = Live::new("Finishing", upgraded.len());
    for (upgrades, new_pkg) in &upgraded {
        let _step = live.step(&new_pkg.name);
        if let Err(e) = finish_upgrades(upgrades, new_pkg, condensed) {
            let problem = format!(
                "could not finish the upgrade of '{}': {e:#}",
                new_pkg.name
            );
            eprintln!("{}: {problem}", "Error".red().bold());
            problems.push(problem);
        }
        live.advance();
    }
    drop(live);

    ux::print_transaction_summary(&ux::TransactionSummary {
        command: "update".to_string(),
        success: upgraded.iter().map(|(upgrades, _)| upgrades.len()).sum(),
        failed: 0,
        skipped
    });
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The packages were upgraded",
            &problems
        ));
    }
    Ok(())
}

/// Installs `group` in `transaction`, from what is `ready`. The pre-upgrade
/// hooks of a package run before the first of its builds is replaced.
///
/// # Errors
///
/// Returns an error if a hook or a package fails; what was installed is
/// recorded in `transaction`, for the caller to roll back.
fn install_group(
    group: &UpgradeGroup,
    ready: &HashMap<String, install::installer::PreparedNode>,
    transaction: &Mutex<types::Transaction>,
    live: &Live,
    yes: bool
) -> Result<Vec<Replaced>> {
    let hooks_ran: Mutex<Vec<types::InstallManifest>> = Mutex::new(Vec::new());
    let before = |old: &types::InstallManifest| -> Result<()> {
        let Some(candidate) = group.candidate_for(old) else {
            return Ok(());
        };
        if !live.is_condensed() {
            println!(
                "\n{} Upgrading {} to {}...",
                "::".bold().blue(),
                candidate.source.cyan(),
                candidate.new_version.green()
            );
        }
        let Some(hooks) = &candidate.new_pkg.hooks else {
            return Ok(());
        };
        // Held while they run: another sub-package waits for them.
        let mut ran = hooks_ran
            .lock()
            .map_err(|e| anyhow!("mutex poisoned: {e}"))?;
        if ran.iter().any(|other| same_package(other, old)) {
            return Ok(());
        }
        run_pre_upgrade_hooks(hooks, group.scope)?;
        ran.push(old.clone());
        Ok(())
    };
    install_upgrade_graph(
        &group.update.graph,
        &group.update.plan,
        &group.targets,
        ready,
        transaction,
        &before,
        live,
        yes,
        false
    )
}

/// Removes store directories for versions of a package that are no longer
/// needed after an upgrade.
///
/// Every build directory holding an install manifest counts, whatever its
/// version looks like (`nightly-1` as much as `1.2.0-1`). Kept are:
/// - the builds still in use: for each sub-package with a manifest in the
///   store, its newest build (a sub-package that was not upgraded is still
///   installed in an older directory);
/// - the newest builds, as many as rollbacks need: three when
///   `rollback_enabled` is set and the recipe does not say `rollback = false`
///   (`package_rollback`), otherwise only the newest.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read or the package
/// directory cannot be determined.
pub fn cleanup_old_versions(
    package_name: &str,
    scope: types::Scope,
    repo: &str,
    registry_handle: &str,
    package_rollback: Option<bool>
) -> Result<()> {
    let config = config::read_config()?;
    let keep_previous =
        config.rollback_enabled && package_rollback != Some(false);
    let package_dir =
        local::get_package_dir(scope, registry_handle, repo, package_name)?;

    // (directory, its manifests)
    let mut builds: Vec<(String, Vec<types::InstallManifest>)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&package_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(dir_name) = path.file_name().and_then(|s| s.to_str())
            else {
                continue;
            };
            if dir_name == "latest"
                || dir_name == "dependents"
                || dir_name.starts_with('.')
                || path.is_symlink()
                || !path.is_dir()
            {
                continue;
            }
            let manifests = store_manifests(&path);
            if manifests.is_empty() {
                continue;
            }
            builds.push((dir_name.to_string(), manifests));
        }
    }
    if builds.is_empty() {
        return Ok(());
    }

    // Newest first. Store directories are full versions
    // (`[epoch_]version-revision`): ordered like updates order them, not as
    // semver (`1.10-1`, `2026f-1`).
    let full = |dir: &str| {
        let (epoch, rest) = zoi_core::version::split_epoch(dir);
        let (version, revision) = zoi_core::version::split_revision(rest);
        (
            epoch,
            version.to_string(),
            revision.unwrap_or("1").to_string()
        )
    };
    builds.sort_by(|(a, _), (b, _)| {
        let (a, b) = (full(a), full(b));
        zoi_core::version::FullVersion::new(b.0, &b.1, &b.2)
            .cmp(&zoi_core::version::FullVersion::new(a.0, &a.1, &a.2))
    });

    let mut keep: HashSet<&str> = builds
        .iter()
        .take(if keep_previous { 3 } else { 1 })
        .map(|(dir, _)| dir.as_str())
        .collect();
    // So is the active one, which a downgrade can have left older than others.
    let active = fs::canonicalize(package_dir.join("latest")).ok();
    keep.extend(builds.iter().map(|(dir, _)| dir.as_str()).filter(|dir| {
        active.is_some()
            && fs::canonicalize(package_dir.join(dir)).ok() == active
    }));
    // The newest build of each sub-package is in use, but not the package in
    // one piece once there are builds of all it was split into.
    let mut seen_subs = HashSet::new();
    let mut is_split = false;
    for (dir, manifests) in &builds {
        for manifest in manifests {
            if is_split
                && manifest.sub_package.is_none()
                && !split::is_unfinished(manifest)
            {
                continue;
            }
            if seen_subs.insert(manifest.sub_package.clone()) {
                keep.insert(dir.as_str());
            }
        }
        is_split |= manifests.iter().any(|manifest| {
            manifest
                .sub_package
                .as_deref()
                .is_some_and(|sub| sub != types::DEBUG_SUB_PACKAGE)
        });
    }

    let to_delete: Vec<&str> = builds
        .iter()
        .map(|(dir, _)| dir.as_str())
        .filter(|dir| !keep.contains(dir))
        .collect();
    if !to_delete.is_empty() {
        println!("Cleaning up old versions...");
    }
    for version in to_delete {
        let version_dir_to_delete = package_dir.join(version);
        println!(" - Removing {}", version_dir_to_delete.display());
        let _ = fs::remove_dir_all(version_dir_to_delete);
    }
    Ok(())
}

/// The install manifests in the build directory `dir` (one per installed
/// sub-package of a split package).
fn store_manifests(dir: &std::path::Path) -> Vec<types::InstallManifest> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| local::is_store_manifest(path))
        .filter_map(|path| local::read_store_manifest(&path).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installed `name` from `repo` in `scope`.
    fn manifest(name: &str, repo: &str, scope: &str) -> types::InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "repo": repo,
            "registry_handle": "zoidberg",
            "scope": scope,
            "reason": "Direct",
            "package_type": "package",
            "description": "",
            "platform": "linux-amd64",
            "installed_files": []
        }))
        .expect("test manifest should deserialize")
    }

    #[test]
    fn zoi_and_its_daemon_are_updated_first_and_nothing_else() {
        let owner = manifest("zoi", "core", "system");
        assert!(is_own_package(&owner, &manifest("zoi", "core", "system")));
        assert!(is_own_package(&owner, &manifest("zoid", "core", "system")));
        assert!(!is_own_package(&owner, &manifest("bash", "core", "system")));
        assert!(!is_own_package(&owner, &manifest("zoi", "extra", "system")));
        assert!(!is_own_package(&owner, &manifest("zoi", "core", "user")));
    }

    /// A plan of `--all` has the same fields when nothing is resolved, and
    /// says why.
    #[test]
    fn a_plan_that_cannot_be_resolved_says_why() {
        let left_out = LeftOut {
            pinned: vec!["#r@core/a".to_string()],
            skipped: Vec::new(),
            up_to_date: 2,
            others: 0,
            replaced: Vec::new()
        };
        let error = anyhow!("no version fits");
        let plan = update_all_plan(
            true,
            false,
            &left_out,
            &[],
            &Resolved::default(),
            Some(&error)
        );
        assert_eq!(plan.get("error"), Some(&json!("no version fits")));
        assert_eq!(plan.get("packages"), Some(&json!([])));
        assert_eq!(plan.get("held_back"), Some(&json!([])));
        assert_eq!(plan.get("new_dependencies"), Some(&json!([])));
        assert_eq!(plan.pointer("/totals/pinned_skipped"), Some(&json!(1)));
        assert_eq!(plan.pointer("/totals/up_to_date"), Some(&json!(2)));
    }

    /// Several packages still give one JSON document, and one package its
    /// own plan.
    #[test]
    fn several_plans_are_one_document() {
        let plan = no_update_plan("a", true, "pinned");
        assert_eq!(combined_plan(vec![plan.clone()]), plan);
        let both = combined_plan(vec![
            plan.clone(),
            no_update_plan("b", true, "up_to_date"),
        ]);
        let plans = both.get("plans").and_then(serde_json::Value::as_array);
        assert_eq!(plans.map(Vec::len), Some(2));
        assert_eq!(plans.and_then(|plans| plans.first()), Some(&plan));
    }
}
