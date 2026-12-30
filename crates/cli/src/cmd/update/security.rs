//! `zoi update --security`: only the updates that fix a known security
//! problem, and those they need.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use colored::Colorize;
use serde_json::json;
use zoi_core::version::{FullVersion, version_in_range};

use super::{Resolved, UpdateCandidate, all_nodes, resolve_upgrades, without};
use crate::pkg::{db, install, local, types};

/// Set by `zoi update --security` (see [`set_security_only`]).
static SECURITY_ONLY: AtomicBool = AtomicBool::new(false);

/// How many fixed advisories an update that is not only about them names.
const NAMED: usize = 15;

/// Sets whether the updates of everything in this process are only those that
/// fix a known security problem, with what they need.
pub fn set_security_only(security_only: bool) {
    SECURITY_ONLY.store(security_only, Ordering::SeqCst);
}

/// Whether only security updates are wanted (see [`set_security_only`]).
#[must_use]
pub(crate) fn security_only() -> bool {
    SECURITY_ONLY.load(Ordering::SeqCst)
}

/// What an update does about the known security problems of a package.
#[derive(Clone, Default)]
pub(crate) struct AdvisoryChange {
    /// How many affect the installed build.
    pub before: usize,
    /// How many affect the new build.
    pub after: usize,
    /// Those that affect the installed build and not the new one.
    pub fixed: Vec<types::Advisory>
}

impl AdvisoryChange {
    /// By how many problems the package has more.
    pub(crate) fn delta(&self) -> i64 {
        self.after as i64 - self.before as i64
    }
}

/// What updating the installed build `old` to `new` does about its known
/// security problems.
///
/// # Errors
///
/// Returns an error if the registry's index cannot be read.
pub(crate) fn advisory_change(
    old: &types::InstallManifest,
    new: FullVersion<'_>
) -> Result<AdvisoryChange> {
    let installed = FullVersion::new(old.epoch, &old.version, &old.revision);
    let known = db::get_advisories_for_package_in_repo(
        &old.registry_handle,
        Some(&old.repo),
        &old.name,
        old.sub_package.as_deref()
    )?;
    let mut change = AdvisoryChange::default();
    for advisory in known {
        let affects = |build| version_in_range(&advisory.affected_range, build);
        let (before, after) = (affects(installed), affects(new));
        change.before += usize::from(before == Some(true));
        change.after += usize::from(after == Some(true));
        if before == Some(true) && after == Some(false) {
            change.fixed.push(advisory);
        }
    }
    Ok(change)
}

/// Whether two candidates are for sub-packages of the same package, which are
/// updated together.
fn is_same_package(a: &UpdateCandidate, b: &UpdateCandidate) -> bool {
    a.old_manifest.scope == b.old_manifest.scope
        && super::same_package(&a.old_manifest, &b.old_manifest)
}

/// Whether `a` and `b` are for the same installed build.
fn is_same(a: &UpdateCandidate, b: &UpdateCandidate) -> bool {
    a.source == b.source && a.old_manifest.scope == b.old_manifest.scope
}

/// Whether `candidate` updates the installed package `name`
/// (`@repo/name[:sub]`).
fn is_called(candidate: &UpdateCandidate, name: &str) -> bool {
    let old = &candidate.old_manifest;
    let package = format!("@{}/{}", old.repo, old.name);
    match &old.sub_package {
        Some(sub) => name.strip_prefix(&package).is_some_and(|rest| {
            rest.strip_prefix(':').is_some_and(|named| named == sub)
        }),
        None => name == package
    }
}

/// The installed packages (`@repo/name[:sub]`) that have to be updated too
/// for `resolved` to work: those a new build needs in a newer version, and
/// those that do not work with a new build.
fn also_needed(resolved: &Resolved) -> Result<BTreeSet<String>> {
    let mut names: BTreeSet<String> = resolved
        .held_back
        .iter()
        .filter_map(|candidate| candidate.held_by.clone())
        .collect();
    let staying = without(
        local::get_installed_packages()?,
        &super::unneeded_of(&resolved.groups)
    );
    let breaks = install::abi_check::planned_breaks(
        &all_nodes(&resolved.groups),
        &staying
    );
    names.extend(breaks.into_iter().flat_map(|b| b.dependents).map(
        |(dependent, _)| {
            // It comes with its version.
            dependent
                .split_once(' ')
                .map_or(dependent.clone(), |(name, _)| name.to_string())
        }
    ));
    Ok(names)
}

/// Adds the updates of `others` that `fixing` need to it. Returns the updates
/// resolved, those added, and the ones left. Not resolved if they cannot be.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn with_needed(
    fixing: &[UpdateCandidate],
    others: &[UpdateCandidate]
) -> Result<(Option<Resolved>, Vec<UpdateCandidate>, Vec<UpdateCandidate>)> {
    let mut needed: Vec<UpdateCandidate> = Vec::new();
    let mut left = others.to_vec();
    loop {
        let (parts, rest): (Vec<_>, Vec<_>) =
            left.into_iter().partition(|candidate| {
                fixing
                    .iter()
                    .chain(&needed)
                    .any(|chosen| is_same_package(chosen, candidate))
            });
        left = rest;
        needed.extend(parts);

        let chosen = fixing.iter().chain(&needed).cloned().collect();
        let Ok(resolved) = resolve_upgrades(chosen, true) else {
            return Ok((None, needed, left));
        };
        let names = also_needed(&resolved)?;
        let (wanted, rest): (Vec<_>, Vec<_>) = left
            .into_iter()
            .partition(|c| names.iter().any(|name| is_called(c, name)));
        left = rest;
        if wanted.is_empty() {
            return Ok((Some(resolved), needed, left));
        }
        needed.extend(wanted);
    }
}

/// The candidates of `all` that fix a known security problem, and those they
/// need. The second list has the others. Tells about fixes that cannot be
/// installed yet, unless `quiet`.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read. That the
/// updates cannot be resolved is not one: the caller resolves them again.
pub(super) fn select(
    all: Vec<UpdateCandidate>,
    quiet: bool
) -> Result<(Vec<UpdateCandidate>, Vec<UpdateCandidate>)> {
    let (mut fixing, mut others): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|candidate| !candidate.advisories.fixed.is_empty());
    // They stay among the updates, which then says why they are held back.
    let mut held = Vec::new();
    loop {
        let (resolved, needed, left) = with_needed(&fixing, &others)?;
        let updates = resolved.as_ref().map(Resolved::updates);
        let is_fixed = |candidate: &UpdateCandidate| {
            updates.as_ref().is_none_or(|updates| {
                updates.iter().any(|update| {
                    is_same(update, candidate)
                        && !update.advisories.fixed.is_empty()
                })
            })
        };
        let (works, waits): (Vec<_>, Vec<_>) =
            fixing.into_iter().partition(is_fixed);
        fixing = works;
        if waits.is_empty() {
            fixing.extend(needed);
            fixing.extend(held);
            return Ok((fixing, left));
        }
        // What was only needed for these is not any more.
        for candidate in waits {
            let is_held = resolved.as_ref().is_some_and(|resolved| {
                resolved.held_back.iter().any(|h| is_same(h, &candidate))
            });
            if is_held {
                held.push(candidate);
                continue;
            }
            if !quiet {
                eprintln!(
                    "{} The build of {} that fixes a known security problem \
                     cannot be installed yet.",
                    "Warning:".yellow().bold(),
                    candidate.source
                );
            }
            others.push(candidate);
        }
    }
}

/// `count` other updates, for people.
fn others_there_are(count: usize) -> String {
    match count {
        0 => "There is no other update.".to_string(),
        1 => "There is one other update (zoi update --all).".to_string(),
        _ => format!("There are {count} other updates (zoi update --all).")
    }
}

/// Says that no update fixes a known security problem, and that there are
/// `others`.
pub(super) fn print_none(others: usize) {
    println!(
        "\nNo update fixes a known security problem of an installed package. \
         {}",
        others_there_are(others)
    );
    println!("Problems without a fix are listed by 'zoi audit'.");
}

/// Lists the security problems that `updates` fix, if there are any, and
/// for `--security` what is updated for them and how many `others` there are.
pub(super) fn print_summary(updates: &[UpdateCandidate], others: usize) {
    let mut fixed: Vec<_> = updates
        .iter()
        .flat_map(|c| c.advisories.fixed.iter().map(move |a| (a, c)))
        .collect();
    fixed.sort_by(|(a, _), (b, _)| {
        b.severity.cmp(&a.severity).then_with(|| a.id.cmp(&b.id))
    });
    // Sub-packages have the problems of their package.
    fixed.dedup_by(|(a, _), (b, _)| a.id == b.id);
    if !fixed.is_empty() {
        println!("\n{} Security problems this fixes", "::".bold().blue());
    }
    let shown = if security_only() { fixed.len() } else { NAMED };
    for (advisory, candidate) in fixed.iter().take(shown) {
        println!(
            "  {} ({}) {}: {}",
            advisory.id,
            format!("{:?}", advisory.severity).to_lowercase(),
            candidate.old_manifest.name.cyan(),
            advisory.summary
        );
    }
    if let Some(more @ 1..) = fixed.len().checked_sub(shown) {
        println!("  and {more} more");
    }
    if !security_only() {
        return;
    }
    let needed: Vec<&str> = updates
        .iter()
        .filter(|c| c.advisories.fixed.is_empty())
        .map(|c| c.old_manifest.name.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !needed.is_empty() {
        println!(
            "Updated too, because they belong to it: {}",
            needed.join(", ")
        );
    }
    println!("{}", others_there_are(others));
}

/// The security problems `candidate` fixes, for `--plan-json`.
pub(super) fn fixed_json(candidate: &UpdateCandidate) -> serde_json::Value {
    candidate
        .advisories
        .fixed
        .iter()
        .map(|advisory| {
            json!({
                "id": advisory.id,
                "severity": advisory.severity,
                "summary": advisory.summary,
            })
        })
        .collect()
}
