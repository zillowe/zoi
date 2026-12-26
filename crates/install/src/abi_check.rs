//! Installed packages a plan would break.
//!
//! When the new build of a library package stops providing a shared
//! library (or a symbol version of one) that installed programs were linked
//! against, those programs would no longer start once it is installed. The
//! builds' detected provides (see [`zoi_core::autodeps`]) and the installed
//! packages' detected requirements tell which, before anything changes, so
//! the plan can name them and how to avoid it.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use zoi_core::types::InstallManifest;
use zoi_package::abi::{self, AbiBreak};

use crate::resolver::{DependencyGraph, InstallNode};

/// One package of a plan whose new build breaks installed packages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBreak {
    /// The package being installed (`@repo/name[:sub]`).
    pub package: String,
    /// The installed build it replaces.
    pub from: String,
    /// The build being installed.
    pub to: String,
    /// What the new build no longer provides.
    pub breaks: Vec<AbiBreak>,
    /// The installed packages that need it (`@repo/name[:sub] version`),
    /// each with the capability it needs.
    pub dependents: Vec<(String, String)>
}

/// `@repo/name[:sub]` of an installed package.
pub(crate) fn manifest_name(manifest: &InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("@{}/{}:{sub}", manifest.repo, manifest.name),
        None => format!("@{}/{}", manifest.repo, manifest.name)
    }
}

/// The detected requirements in `detected`, as capability strings with
/// pkg-config constraints left off.
fn required_capabilities(
    detected: Option<&zoi_core::autodeps::DetectedDeps>
) -> BTreeSet<String> {
    detected
        .into_iter()
        .flat_map(|d| d.requires.keys())
        .filter_map(|r| zoi_core::autodeps::Capability::parse(r))
        .map(|cap| match &cap.symbol_version {
            Some(version) => format!("{}({version})", cap.key()),
            None => cap.key()
        })
        .collect()
}

/// Whether `node` installs a new build of the package `manifest` records.
/// A sub-package replaces the package it was split off, too.
pub(crate) fn replaces(node: &InstallNode, manifest: &InstallManifest) -> bool {
    crate::split::is_piece_of(node, manifest)
        || (node.pkg.name == manifest.name
            && node.pkg.repo == manifest.repo
            && node.sub_package == manifest.sub_package
            && node.pkg.scope == manifest.scope)
}

/// The plan's breaks, given what is installed (`installed`) and whether
/// the host itself has a library (`host_has`, for systems other than
/// `ZoiOS`, whose programs may find the host's copy).
#[must_use]
pub fn planned_breaks_with<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    installed: &[InstallManifest],
    host_has: impl Fn(&str) -> bool
) -> Vec<PlannedBreak> {
    // What the whole plan provides once it is installed.
    let planned_provides: BTreeSet<String> = nodes
        .values()
        .flat_map(|n| n.pkg.detected_deps.iter())
        .flat_map(|d| d.provides.iter())
        .filter_map(|p| zoi_core::autodeps::Capability::parse(p))
        .map(|cap| match &cap.symbol_version {
            Some(version) => format!("{}({version})", cap.key()),
            None => cap.key()
        })
        .collect();
    let mut out = Vec::new();
    let mut ids: Vec<&String> = nodes.keys().collect();
    ids.sort();
    for id in ids {
        let Some(node) = nodes.get(id) else {
            continue;
        };
        let Some(new) = &node.pkg.detected_deps else {
            continue;
        };
        let Some(old_manifest) = installed.iter().find(|m| replaces(node, m))
        else {
            continue;
        };
        let Some(old) = &old_manifest.detected_deps else {
            continue;
        };
        let breaks = abi::compare(
            &abi::libraries_from_provides(&old.provides),
            &abi::libraries_from_provides(&new.provides)
        );
        let lost: BTreeSet<String> = breaks
            .iter()
            .flat_map(abi::removed_capabilities)
            .filter(|cap| !planned_provides.contains(cap))
            .filter(|cap| {
                zoi_core::autodeps::Capability::parse(cap)
                    .is_none_or(|c| !host_has(&c.name))
            })
            .collect();
        if lost.is_empty() {
            continue;
        }
        let mut dependents = Vec::new();
        for manifest in installed {
            if manifest.name == old_manifest.name
                && manifest.repo == old_manifest.repo
            {
                continue;
            }
            // A dependent the plan replaces too is judged by its new build.
            let needs = match nodes.values().find(|n| replaces(n, manifest)) {
                Some(n) => required_capabilities(n.pkg.detected_deps.as_ref()),
                None => required_capabilities(manifest.detected_deps.as_ref())
            };
            for cap in needs.intersection(&lost) {
                dependents.push((
                    format!(
                        "{} {}",
                        manifest_name(manifest),
                        manifest.store_version()
                    ),
                    cap.clone()
                ));
            }
        }
        if dependents.is_empty() {
            continue;
        }
        out.push(PlannedBreak {
            package: crate::compat::display_name(node),
            from: old_manifest.store_version(),
            to: node.store_version(),
            breaks: breaks
                .into_iter()
                .filter(|b| {
                    abi::removed_capabilities(b)
                        .iter()
                        .any(|cap| lost.contains(cap))
                })
                .collect(),
            dependents
        });
    }
    out
}

/// The installed packages `graph` would break (see
/// [`planned_breaks_with`]).
#[must_use]
pub fn planned_breaks(graph: &DependencyGraph) -> Vec<PlannedBreak> {
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let foreign = !zoi_core::utils::is_zoios()
        && zoi_core::sysroot::get_sysroot().is_none();
    planned_breaks_with(&graph.nodes, &installed, |name| {
        foreign && crate::compat::host_has_library(name)
    })
}

/// `breaks` for people: each package, what it drops, who needs it, and
/// what to do about it. Empty when there are none.
#[must_use]
pub fn describe(breaks: &[PlannedBreak]) -> String {
    let mut out = String::new();
    for planned in breaks {
        let _ = writeln!(
            out,
            "  {} {} -> {}:",
            planned.package, planned.from, planned.to
        );
        for brk in &planned.breaks {
            let _ = writeln!(out, "    {brk}");
        }
        for (dependent, capability) in &planned.dependents {
            let _ = writeln!(out, "    needed by {dependent} ({capability})");
        }
        let _ = writeln!(
            out,
            "    Rebuild those packages against it, or hold it back: zoi pin \
             {} {}",
            planned.package, planned.from
        );
    }
    out
}
