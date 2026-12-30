use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::IsTerminal as _;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::progress::{Code, Details, KnownProblem};
use zoi_core::{types, utils};
use zoi_db as db;

use crate::resolver::InstallNode;
use crate::split::is_earlier_build;

/// Whether the `conflicts` entry `entry` names the package `name` of
/// repository `repo` with sub-package `sub`.
///
/// A plain `name` matches a package of that name in any repository;
/// `@repo/name` (e.g. `@core/rust`, `@core/perl/yaml-tiny`) only the one in
/// `repo`. Either matches every sub-package of that package, unless followed
/// by `:sub`: that matches only that sub-package, and also a package
/// installed whole (`sub` is `None`, e.g. before it was split), which
/// contains it.
#[must_use]
pub fn conflict_entry_matches(
    entry: &str,
    repo: &str,
    name: &str,
    sub: Option<&str>
) -> bool {
    let (target, entry_sub) = match entry.split_once(':') {
        Some((target, entry_sub)) => (target, Some(entry_sub)),
        None => (entry, None)
    };
    let names_package = match target.strip_prefix('@') {
        Some(qualified) => qualified.rsplit_once('/').is_some_and(
            |(entry_repo, entry_name)| entry_repo == repo && entry_name == name
        ),
        None => target == name
    };
    names_package
        && entry_sub
            .is_none_or(|entry_sub| sub.is_none_or(|sub| sub == entry_sub))
}

/// Whether `entry` is a plain package name (no repository, no
/// sub-package), which may also name a command found on the host.
fn is_plain_name(entry: &str) -> bool {
    !entry.contains(':') && !entry.starts_with('@')
}

/// `name` or `name:sub`, for messages.
fn display_name(name: &str, sub: Option<&str>) -> String {
    sub.map_or_else(|| name.to_string(), |sub| format!("{name}:{sub}"))
}

/// Checks for logical conflicts between a package (sub-package `sub`) and
/// the current system state.
///
/// Conflicts are checked both ways: the package's own `conflicts`, and the
/// `conflicts` recorded by installed packages that name it. Neither matches
/// the installed copy of the same package and sub-package, or of the package
/// before it was split, which this install replaces.
///
/// # Errors
///
/// Returns an error if installed packages cannot be retrieved.
pub fn get_conflicts(
    pkg: &types::Package,
    sub: Option<&str>,
    installed_packages: &[types::InstallManifest]
) -> Result<Vec<String>> {
    let mut conflict_messages = Vec::new();
    let this = display_name(&pkg.name, sub);
    let is_self = |p: &types::InstallManifest| {
        (p.name == pkg.name && p.sub_package.as_deref() == sub)
            || is_earlier_build(pkg, sub, p)
    };

    if let Some(conflicts_with) = &pkg.conflicts {
        for entry in conflicts_with {
            let installed = installed_packages.iter().find(|p| {
                !is_self(p)
                    && conflict_entry_matches(
                        entry,
                        &p.repo,
                        &p.name,
                        p.sub_package.as_deref()
                    )
            });

            if let Some(p) = installed {
                conflict_messages.push(format!(
                    "Package '{this}' conflicts with installed package '{}'.",
                    display_name(&p.name, p.sub_package.as_deref())
                ));
            } else if is_plain_name(entry)
                // The commands of this system say nothing about a target
                // in another root.
                && zoi_core::sysroot::get_sysroot().is_none()
                && utils::command_exists(entry)
            {
                conflict_messages.push(format!(
                    "Package '{this}' conflicts with existing command \
                     '{entry}' on your system."
                ));
            }
        }
    }

    for p in installed_packages {
        if is_self(p) {
            continue;
        }
        let names_this = p.conflicts.as_ref().is_some_and(|entries| {
            entries.iter().any(|entry| {
                conflict_entry_matches(entry, &pkg.repo, &pkg.name, sub)
            })
        });
        if names_this {
            conflict_messages.push(format!(
                "Installed package '{}' conflicts with package '{this}'.",
                display_name(&p.name, p.sub_package.as_deref())
            ));
        }
    }

    if let Some(bins_provided) = &pkg.bins {
        for bin in bins_provided {
            for installed_pkg in installed_packages {
                // `bins` and `provides` describe the whole package, so its
                // other sub-packages declare the same ones; files they really
                // share are caught by the file conflict check.
                if installed_pkg.name == pkg.name
                    && installed_pkg.repo == pkg.repo
                {
                    continue;
                }
                if let Some(installed_bins) = &installed_pkg.bins
                    && installed_bins.contains(bin)
                {
                    conflict_messages.push(format!(
                        "Binary '{}' provided by '{}' is already provided by \
                         installed package '{}'.",
                        bin, pkg.name, installed_pkg.name
                    ));
                }
            }
        }
    }

    // Two packages providing the same virtual name is not a conflict: they
    // are alternatives, and either satisfies a dependency on it.

    Ok(conflict_messages)
}

/// The name of the package the `conflicts` entry `entry` is about, to find
/// what [`conflict_entry_matches`] may match without trying every package.
fn entry_name(entry: &str) -> Option<&str> {
    let target = entry.split_once(':').map_or(entry, |(target, _)| target);
    match target.strip_prefix('@') {
        Some(qualified) => qualified.rsplit_once('/').map(|(_, name)| name),
        None => Some(target)
    }
}

/// Things by a name: that of a package, or of a program.
type ByName<'a, T> = HashMap<&'a str, Vec<T>>;

/// `items` by their names.
fn by_name<'a, T>(
    items: impl IntoIterator<Item = (&'a str, T)>
) -> ByName<'a, T> {
    let mut named = ByName::new();
    for (name, item) in items {
        named.entry(name).or_default().push(item);
    }
    named
}

/// What `named` has under `name`.
fn named<'n, T>(
    named: &'n ByName<'_, T>,
    name: &str
) -> impl Iterator<Item = &'n T> {
    named.get(name).into_iter().flatten()
}

/// The installed build (sub-)package `sub` of `pkg` takes the place of.
fn earlier_build<'a>(
    pkg: &types::Package,
    sub: Option<&str>,
    installed: &ByName<'_, &'a types::InstallManifest>
) -> Option<&'a types::InstallManifest> {
    named(installed, &pkg.name)
        .copied()
        .find(|p| is_earlier_build(pkg, sub, p))
}

/// The pairs of `packages` (the first one first) of which one has a
/// `conflicts` entry with the other's name: the only ones that can declare a
/// conflict.
fn declaring_pairs(
    packages: &[(&types::Package, Option<&str>)]
) -> BTreeSet<(usize, usize)> {
    let names = by_name(
        packages
            .iter()
            .enumerate()
            .map(|(index, (pkg, _))| (pkg.name.as_str(), index))
    );
    let mut pairs = BTreeSet::new();
    for (index, (pkg, _)) in packages.iter().enumerate() {
        let entries = pkg.conflicts.iter().flatten();
        for name in entries.filter_map(|entry| entry_name(entry)) {
            for &other in named(&names, name).filter(|other| **other != index) {
                pairs.insert((index.min(other), index.max(other)));
            }
        }
    }
    pairs
}

/// Whether one of the `conflicts` entries `entries` names `pkg` with
/// sub-package `sub`.
fn declares_conflict(
    entries: Option<&[String]>,
    pkg: &types::Package,
    sub: Option<&str>
) -> bool {
    entries
        .unwrap_or_default()
        .iter()
        .any(|entry| conflict_entry_matches(entry, &pkg.repo, &pkg.name, sub))
}

/// Whether one of the `conflicts` entries `entries` names the installed
/// `manifest`.
fn names_installed(
    entries: Option<&[String]>,
    manifest: &types::InstallManifest
) -> bool {
    entries.unwrap_or_default().iter().any(|entry| {
        conflict_entry_matches(
            entry,
            &manifest.repo,
            &manifest.name,
            manifest.sub_package.as_deref()
        )
    })
}

/// The conflicts `packages` declare (`conflicts`, either way) that `--yes`
/// does not accept, a line each: with an installed package, and with each
/// other.
///
/// Left out are an installed build that one of `packages` takes the place of,
/// a package that the new one `replaces`, and two packages that
/// are both installed already although they conflict: the user agreed to that
/// before, and installing another build of one changes nothing about it.
fn declared_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> BTreeSet<String> {
    let in_conflict = |a: &types::InstallManifest,
                       b: &types::InstallManifest| {
        names_installed(a.conflicts.as_deref(), b)
            || names_installed(b.conflicts.as_deref(), a)
    };
    let new = replaced_packages(packages);
    let builds = by_name(installed.iter().map(|p| (p.name.as_str(), p)));
    // The installed packages that get no new build, by their name and by the
    // names their `conflicts` have.
    let staying = by_name(
        installed
            .iter()
            .filter(|p| !is_replaced(p, &new))
            .map(|p| (p.name.as_str(), p))
    );
    let naming = by_name(staying.values().flatten().copied().flat_map(|p| {
        let entries = p.conflicts.iter().flatten();
        entries.filter_map(move |entry| Some((entry_name(entry)?, p)))
    }));
    let mut lines = BTreeSet::new();
    for (pkg, sub) in packages {
        let entries = pkg.conflicts.iter().flatten();
        let others = entries
            .filter_map(|entry| entry_name(entry))
            .flat_map(|name| named(&staying, name))
            .chain(named(&naming, &pkg.name));
        for &other in others {
            let other_sub = other.sub_package.as_deref();
            if !(names_installed(pkg.conflicts.as_deref(), other)
                || declares_conflict(other.conflicts.as_deref(), pkg, *sub))
                || (other.name == pkg.name && other_sub == *sub)
                || earlier_build(pkg, *sub, &builds)
                    .is_some_and(|old| in_conflict(old, other))
                || (other.scope == pkg.scope
                    && !crate::pkg_install::replaced_among(
                        pkg,
                        *sub,
                        &std::iter::once(other)
                    )
                    .is_empty())
            {
                continue;
            }
            let other = display_name(&other.name, other_sub);
            lines.insert(format!(
                "'{}' conflicts with the installed package '{other}' (remove \
                 it first: zoi uninstall {other})",
                display_name(&pkg.name, *sub)
            ));
        }
    }
    for (first, second) in declaring_pairs(packages) {
        let (Some((a, a_sub)), Some((b, b_sub))) =
            (packages.get(first), packages.get(second))
        else {
            continue;
        };
        if (a.name == b.name && a.repo == b.repo)
            || !(declares_conflict(a.conflicts.as_deref(), b, *b_sub)
                || declares_conflict(b.conflicts.as_deref(), a, *a_sub))
            || earlier_build(a, *a_sub, &builds)
                .zip(earlier_build(b, *b_sub, &builds))
                .is_some_and(|(a, b)| in_conflict(a, b))
        {
            continue;
        }
        lines.insert(format!(
            "'{}' conflicts with '{}', which is being installed too",
            display_name(&a.name, *a_sub),
            display_name(&b.name, *b_sub)
        ));
    }
    lines
}

/// Fails if `packages` declare conflicts `--yes` does not accept (see
/// [`declared_conflicts`]).
///
/// # Errors
///
/// Returns an error naming the packages, and what to do.
fn refuse_declared_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> Result<()> {
    let declared = declared_conflicts(packages, installed);
    if declared.is_empty() {
        return Ok(());
    }
    Err(anyhow!(
        "Package conflict, which --yes does not accept:\n- {}\nKeep only one \
         of them, or run this without --yes to be asked.",
        declared.into_iter().collect::<Vec<_>>().join("\n- ")
    ))
}

/// Checks the packages of one transaction against each other: a package
/// whose `conflicts` names another one being installed, or two packages
/// shipping the same program (`bins`). Sub-packages of the same package are
/// never in conflict with each other here (their `bins` describe the whole
/// package; files they really share are caught by the file conflict check),
/// and neither are two packages providing the same virtual name.
#[must_use]
pub fn get_transaction_conflicts(
    packages: &[(&types::Package, Option<&str>)]
) -> Vec<String> {
    let programs =
        by_name(packages.iter().enumerate().flat_map(|(index, (pkg, _))| {
            let bins = pkg.bins.iter().flatten();
            bins.map(move |bin| (bin.as_str(), index))
        }));
    // In the order of the packages, whatever they conflict about.
    let mut pairs = declaring_pairs(packages);
    for owners in programs.values() {
        for (i, &first) in owners.iter().enumerate() {
            let others = owners.iter().skip(i + 1);
            pairs.extend(others.map(|&second| (first, second)));
        }
    }
    let mut messages = Vec::new();
    for (first, second) in pairs {
        let (Some((a, a_sub)), Some((b, b_sub))) =
            (packages.get(first), packages.get(second))
        else {
            continue;
        };
        if a.name == b.name && a.repo == b.repo {
            continue;
        }
        let a_name = display_name(&a.name, *a_sub);
        let b_name = display_name(&b.name, *b_sub);
        if declares_conflict(a.conflicts.as_deref(), b, *b_sub)
            || declares_conflict(b.conflicts.as_deref(), a, *a_sub)
        {
            messages.push(format!(
                "Packages '{a_name}' and '{b_name}' conflict and are both \
                 being installed."
            ));
        }
        let shared =
            a.bins.iter().flatten().filter(|bin| {
                b.bins.iter().flatten().any(|other| other == *bin)
            });
        for bin in shared {
            messages.push(format!(
                "Binary '{bin}' is provided by both '{a_name}' and \
                 '{b_name}', which are both being installed."
            ));
        }
    }
    messages
}

/// Enforces that a package is being installed into an authorized scope.
///
/// # Errors
///
/// Returns an error if any package is being installed in a forbidden scope.
pub fn check_scope_compliance(
    graph: &crate::resolver::DependencyGraph
) -> Result<()> {
    for node in graph.nodes.values() {
        // A private install only puts libraries in the private library
        // directory, which every scope has.
        if node.pkg.install_private {
            continue;
        }
        if let Some(allowed_scopes) = &node.pkg.scopes
            && !allowed_scopes.contains(&node.pkg.scope)
        {
            let allowed = allowed_scopes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            if !matches!(node.reason, types::InstallReason::Direct)
                && let Some(scope) = allowed_scopes.first()
            {
                return Err(anyhow!(
                    "Dependency '{}' cannot be installed in {} scope \
                     (allowed: {allowed}). Install it first: zoi install \
                     --scope {scope} {}",
                    node.pkg.name,
                    node.pkg.scope,
                    node.pkg.name
                ));
            }
            return Err(anyhow!(
                "Package '{}' cannot be installed in {} scope (allowed: \
                 {allowed}).",
                node.pkg.name,
                node.pkg.scope
            ));
        }
    }
    Ok(())
}

/// Enforces `ZoiOS`-only or non-`ZoiOS`-only package constraints.
///
/// # Errors
///
/// Returns an error if any package's `zoios` constraint is violated.
pub fn check_zoios_compliance(
    graph: &crate::resolver::DependencyGraph
) -> Result<()> {
    let system = zoi_core::utils::get_linux_distribution_info()
        .and_then(|info| {
            info.get("PRETTY_NAME")
                .or_else(|| info.get("NAME"))
                .cloned()
        })
        .unwrap_or_else(|| std::env::consts::OS.to_string());
    check_zoios_compliance_for(graph, zoi_core::utils::is_zoios(), &system)
}

/// [`check_zoios_compliance`] for a system that is (`is_zoios`) or is not
/// `ZoiOS`, named `system` in the error.
///
/// Every package that does not fit is listed, with what pulled it in, so the
/// error points at the request to change rather than at a dependency deep in
/// the graph.
///
/// # Errors
///
/// Returns an error listing every package whose `zoios` constraint is
/// violated.
pub fn check_zoios_compliance_for(
    graph: &crate::resolver::DependencyGraph,
    is_zoios: bool,
    system: &str
) -> Result<()> {
    let mut only_zoios = Vec::new();
    let mut not_on_zoios = Vec::new();
    for node in graph.nodes.values() {
        let Some(required) = node.pkg.zoios else {
            continue;
        };
        // Its libraries are installed privately, not as a system package.
        if node.pkg.install_private {
            continue;
        }
        if required == is_zoios {
            continue;
        }
        let name = node.sub_package.as_ref().map_or_else(
            || format!("@{}/{}", node.pkg.repo, node.pkg.name),
            |sub| format!("@{}/{}:{sub}", node.pkg.repo, node.pkg.name)
        );
        let mut line = match &node.reason {
            types::InstallReason::Dependency { parent } => format!(
                "  {name} (needed by {})",
                crate::compat::parent_name(parent)
            ),
            types::InstallReason::Direct => format!("  {name}")
        };
        if required {
            let direct = matches!(node.reason, types::InstallReason::Direct);
            // A dependency: what the host lacks to provide it itself, and
            // how to get it. A package asked for directly is never left to
            // the host, so its compat table only points to the system's own
            // package as an alternative.
            for advice in crate::compat::advice_for_node(node) {
                let advice = if !direct {
                    advice
                } else if advice.starts_with("missing: ") {
                    continue;
                } else if let Some(command) =
                    advice.strip_prefix("install it with: ")
                {
                    format!(
                        "this system's own package can be used instead: \
                         {command}"
                    )
                } else {
                    advice
                };
                line.push_str("\n    ");
                line.push_str(&advice);
            }
            only_zoios.push(line);
        } else {
            not_on_zoios.push(line);
        }
    }
    only_zoios.sort();
    not_on_zoios.sort();

    let mut message = String::new();
    if !only_zoios.is_empty() {
        let _ = write!(
            message,
            "These packages are built for ZoiOS and cannot be installed \
             on\n{system}:\n\n{}\n\nThey are ZoiOS distribution packages, \
             built against ZoiOS's own libraries.\nWhere a package says how \
             this system can provide it, install that and\ntry again; \
             otherwise use packages that support other systems.",
            only_zoios.join("\n")
        );
    }
    if !not_on_zoios.is_empty() {
        if !message.is_empty() {
            message.push_str("\n\n");
        }
        let _ = write!(
            message,
            "These packages are not meant for ZoiOS:\n\n{}\n\nInstall their \
             ZoiOS counterparts instead.",
            not_on_zoios.join("\n")
        );
    }
    if message.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(message))
    }
}

/// The conflicts of `packages` with each other and with `installed`.
///
/// # Errors
///
/// Returns an error if a conflict check fails.
fn collect_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> Result<BTreeSet<String>> {
    let mut conflicts = BTreeSet::new();
    for (pkg, sub) in packages {
        conflicts.extend(get_conflicts(pkg, *sub, installed)?);
    }
    conflicts.extend(get_transaction_conflicts(packages));
    Ok(conflicts)
}

/// Reports the conflicts of `packages` with each other and with `installed`,
/// and asks whether to go on. `yes` accepts: what it must not accept is
/// refused before (see [`refuse_declared_conflicts`]).
///
/// # Errors
///
/// Returns an error if the user declines.
fn confirm_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let all_conflict_messages = collect_conflicts(packages, installed)?;
    if !all_conflict_messages.is_empty() {
        println!("\n{}", "Conflict Detected:".red().bold());
        for msg in &all_conflict_messages {
            println!("- {msg}");
        }
        if !utils::ask_for_confirmation(
            "\nDo you want to continue with the installation anyway?",
            yes
        ) {
            return Err(anyhow!("Operation aborted by user due to conflicts."));
        }
    }

    Ok(())
}

/// Packages an install brings, by name.
type ReplacedPackages<'a> = ByName<'a, (&'a types::Package, Option<&'a str>)>;

/// `packages` by their names, for [`is_replaced`].
fn replaced_packages<'a>(
    packages: &[(&'a types::Package, Option<&'a str>)]
) -> ReplacedPackages<'a> {
    by_name(packages.iter().map(|new| (new.0.name.as_str(), *new)))
}

/// Whether one of `replaced` takes the place of the installed `manifest`.
fn is_replaced(
    manifest: &types::InstallManifest,
    replaced: &ReplacedPackages<'_>
) -> bool {
    named(replaced, &manifest.name)
        .any(|(pkg, sub)| is_earlier_build(pkg, *sub, manifest))
}

/// The installed packages that none of `packages` replaces with a new build:
/// the ones still there, as they are, once all of `packages` are installed.
fn untouched_packages(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> Vec<types::InstallManifest> {
    let replaced = replaced_packages(packages);
    installed
        .iter()
        .filter(|p| !is_replaced(p, &replaced))
        .cloned()
        .collect()
}

/// Every package of `graphs` with its sub-package, for the conflict checks.
fn packages_of<'a>(
    graphs: &[&'a crate::resolver::DependencyGraph]
) -> Vec<(&'a types::Package, Option<&'a str>)> {
    graphs
        .iter()
        .flat_map(|graph| graph.nodes.values())
        .map(|n| (&n.pkg, n.sub_package.as_deref()))
        .collect()
}

/// The conflicts between two of `packages`, which one update installs, that
/// their builds in `installed` do not have already.
fn new_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> BTreeSet<String> {
    let builds = by_name(installed.iter().map(|p| (p.name.as_str(), p)));
    let before: Vec<(types::Package, Option<&str>)> = packages
        .iter()
        .filter_map(|(pkg, sub)| {
            let old = earlier_build(pkg, *sub, &builds)?;
            Some((
                types::Package {
                    name: old.name.clone(),
                    repo: old.repo.clone(),
                    conflicts: old.conflicts.clone(),
                    bins: old.bins.clone(),
                    ..Default::default()
                },
                *sub
            ))
        })
        .collect();
    let before: Vec<(&types::Package, Option<&str>)> =
        before.iter().map(|(pkg, sub)| (pkg, *sub)).collect();
    let known: HashSet<String> =
        get_transaction_conflicts(&before).into_iter().collect();
    get_transaction_conflicts(packages)
        .into_iter()
        .filter(|message| !known.contains(message))
        .collect()
}

/// The conflict check of [`check_graph`] for an update that installs several
/// graphs, together: the conflicts of the new builds with each other and
/// with the packages in `installed` that the update leaves alone, asked about
/// once. What the old build of an updated package had does not count: a
/// program may move from one package to another.
///
/// `yes` does not accept a conflict that is new with the update, between
/// two packages of it or a declared one with another installed package: that
/// is an error.
///
/// # Errors
///
/// Returns an error if the user declines.
pub fn check_upgrade_conflicts(
    graphs: &[&crate::resolver::DependencyGraph],
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let packages = packages_of(graphs);
    if yes {
        let new = new_conflicts(&packages, installed);
        if !new.is_empty() {
            return Err(anyhow!(
                "Packages of this update conflict with each other, which \
                 --yes does not accept:\n- {}\nRemove one of them, or run \
                 this without --yes to be asked.",
                new.into_iter().collect::<Vec<_>>().join("\n- ")
            ));
        }
        refuse_declared_conflicts(&packages, installed)?;
    }
    confirm_conflicts(&packages, &untouched_packages(&packages, installed), yes)
}

/// Every check an installation makes before downloading: conflicts with
/// the packages in `installed` and within the graph, the policy,
/// `ZoiOS`-only packages on another system, allowed scopes and security
/// advisories. Every way of installing (`zoi install`, `exec`, `shell -p`,
/// `dev`) runs these, so none installs what another refuses.
///
/// None of them uses the network. Files that are in the way are found once
/// the archives are here, before the first package is installed (see
/// [`crate::file_conflicts`]).
///
/// # Errors
///
/// Returns an error naming the first check that refused the graph, or when
/// the user declines a conflict or advisory prompt.
pub fn check_graph(
    graph: &crate::resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    check_packages(graph, installed, installed, yes)
}

/// [`check_graph`] for an install that updates installed packages first:
/// `graph` has the packages of both. They are checked against each other and
/// against the installed packages that stay as they are, so neither what a
/// replaced build declared counts, nor is anything of its new build missed.
///
/// # Errors
///
/// Returns an error naming the first check that refused the graph, or when
/// the user declines a conflict or advisory prompt.
pub fn check_graph_with_updates(
    graph: &crate::resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let untouched = untouched_packages(&packages_of(&[graph]), installed);
    check_packages(graph, installed, &untouched, yes)
}

/// The checks of [`check_graph`], of which the one for conflicts looks at the
/// `others` among the packages in `installed`.
///
/// # Errors
///
/// Returns an error in the cases named there.
fn check_packages(
    graph: &crate::resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    others: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let packages = packages_of(&[graph]);
    if yes {
        refuse_declared_conflicts(&packages, installed)
            .map_err(|e| Code::Conflict.mark(e))?;
    }
    confirm_conflicts(&packages, others, yes)
        .map_err(|e| Code::Conflict.mark(e))?;
    check_refusals(graph, installed)?;
    check_for_vulnerabilities(graph, installed, yes)
}

/// The checks of [`check_graph`] that refuse a graph outright, without a
/// prompt: the policy, `ZoiOS`-only packages on another system, allowed scopes
/// and locks on what it replaces of the packages in `installed`. A dry run
/// makes these, so it never reports a plan the real install would refuse.
///
/// # Errors
///
/// Returns an error naming the first check that refused the graph.
pub fn check_refusals(
    graph: &crate::resolver::DependencyGraph,
    installed: &[types::InstallManifest]
) -> Result<()> {
    check_policy_compliance(graph)?;
    // Before the scope check: a ZoiOS package on another system is the
    // reason a system-only package (filesystem) is in the graph.
    check_zoios_compliance(graph)?;
    check_scope_compliance(graph)?;
    match graph
        .nodes
        .values()
        .find_map(|node| replaces_locked(node, installed))
    {
        Some(reason) => Err(Code::Conflict.mark(anyhow!(reason))),
        None => Ok(())
    }
}

/// Why `node` cannot be installed next to the packages `installed`: it would
/// take the place of one that a lock (`zoi pin`) keeps, under another name.
/// The lock is on the old name, so the solver does not see it.
#[must_use]
pub fn replaces_locked(
    node: &InstallNode,
    installed: &[types::InstallManifest]
) -> Option<String> {
    let is_node = |m: &types::InstallManifest| {
        m.name.eq_ignore_ascii_case(&node.pkg.name)
            && m.repo.eq_ignore_ascii_case(&node.pkg.repo)
    };
    // A sub-package that has another name now is replaced, too.
    let is_renamed = |m: &types::InstallManifest| {
        is_node(m)
            && zoi_resolver::moved::renamed_sub(
                &node.pkg,
                &m.registry_handle,
                m.sub_package.as_deref()
            )
            .is_some()
    };
    let entries = zoi_resolver::moved::replaces_entries(&node.pkg);
    let mut own = installed.iter().filter(|m| m.scope == node.pkg.scope);
    if entries.is_empty()
        || (own.clone().any(is_node) && !own.clone().any(is_renamed))
    {
        return None;
    }
    own.find_map(|m| {
        let is_replaced = entries.iter().any(|entry| {
            entry.matcher.names(
                &m.registry_handle,
                Some(&m.repo),
                &m.name,
                m.sub_package.as_deref()
            ) && crate::pubgrub::version_in_range(
                &m.version,
                entry.matcher.version_req.as_deref()
            )
        });
        let lock = is_replaced
            .then(|| zoi_core::pin::lock_for_scope(&m.name, m.scope))?
            .ok()??;
        Some(format!(
            "@{}/{} would replace @{}/{}, which is {} ({} allows it)",
            node.pkg.repo,
            node.pkg.name,
            m.repo,
            m.name,
            lock.describe(),
            lock.unpin_command()
        ))
    })
}

/// Checks if the dependency graph complies with the system-wide policy.
///
/// # Errors
///
/// Returns an error if the graph violates the system-wide policy.
pub fn check_policy_compliance(
    graph: &crate::resolver::DependencyGraph
) -> Result<()> {
    let config = zoi_core::config::read_config()?;
    check_policy_compliance_with_policy(graph, &config.policy)
}

/// Checks if the dependency graph complies with a specific policy.
///
/// # Errors
///
/// Returns an error if any package in the graph violates the specified policy.
pub fn check_policy_compliance_with_policy(
    graph: &crate::resolver::DependencyGraph,
    policy: &types::Policy
) -> Result<()> {
    let allowed_packages = policy.allowed_packages.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
    });
    let denied_packages = policy.denied_packages.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
    });
    let allowed_repos = policy.allowed_repos.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
    });
    let denied_repos = policy.denied_repos.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
    });
    let allowed_licenses = policy.allowed_licenses.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<HashSet<_>>()
    });
    let denied_licenses = policy.denied_licenses.as_ref().map(|rules| {
        rules
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect::<HashSet<_>>()
    });

    let mut violations = Vec::new();

    for node in graph.nodes.values() {
        let pkg_display = if let Some(sub) = &node.sub_package {
            format!("{}:{}", node.pkg.name, sub)
        } else {
            node.pkg.name.clone()
        };

        if let Some(rules) = &denied_packages
            && rules.iter().any(|rule| rule_matches_package(rule, node))
        {
            violations.push(format!(
                "{pkg_display} blocked by denied package policy."
            ));
        }

        if let Some(rules) = &allowed_packages
            && !rules.is_empty()
            && !rules.iter().any(|rule| rule_matches_package(rule, node))
        {
            violations.push(format!(
                "{pkg_display} is not in allowed package policy."
            ));
        }

        if let Some(rules) = &denied_repos
            && rules
                .iter()
                .any(|rule| rule_matches_repo(rule, &node.pkg.repo))
        {
            violations.push(format!(
                "{} blocked by denied repository policy ('{}').",
                pkg_display, node.pkg.repo
            ));
        }

        if let Some(rules) = &allowed_repos
            && !rules.is_empty()
            && !rules
                .iter()
                .any(|rule| rule_matches_repo(rule, &node.pkg.repo))
        {
            violations.push(format!(
                "{} repository '{}' is not allowed by policy.",
                pkg_display, node.pkg.repo
            ));
        }

        if let Some(rules) = &denied_licenses
            && license_contains_denied(&node.pkg.license, rules)
        {
            violations.push(format!(
                "{} blocked by denied license policy ('{}').",
                pkg_display, node.pkg.license
            ));
        }

        if let Some(rules) = &allowed_licenses
            && !license_matches_allowed(&node.pkg.license, rules)
        {
            violations.push(format!(
                "{} license '{}' is not allowed by policy.",
                pkg_display, node.pkg.license
            ));
        }
    }

    if !violations.is_empty() {
        println!("\n{}", "POLICY VIOLATION".red().bold());
        for message in &violations {
            println!("- {message}");
        }
        return Err(anyhow!(
            "Installation blocked by security/compliance policy."
        ));
    }

    Ok(())
}

/// Checks if a policy rule matches a specific package.
fn rule_matches_package(rule: &str, node: &InstallNode) -> bool {
    let normalized_rule = rule.trim().to_ascii_lowercase();
    if normalized_rule.is_empty() {
        return false;
    }
    package_match_candidates(node)
        .iter()
        .any(|candidate| candidate == &normalized_rule)
}

/// Generates candidate strings for matching a package against policy rules.
fn package_match_candidates(node: &InstallNode) -> Vec<String> {
    let mut values = Vec::new();
    let name = node.pkg.name.to_ascii_lowercase();
    values.push(name.clone());

    if let Some(sub) = &node.sub_package {
        let sub = sub.to_ascii_lowercase();
        values.push(format!("{name}:{sub}"));
    }

    if !node.pkg.repo.is_empty() {
        let repo = node.pkg.repo.to_ascii_lowercase();
        values.push(format!("@{repo}/{name}"));
        if let Some(sub) = &node.sub_package {
            values.push(format!(
                "@{}/{}:{}",
                repo,
                name,
                sub.to_ascii_lowercase()
            ));
        }
        values.push(format!("#{}@{}/{}", node.registry_handle, repo, name));
        if let Some(sub) = &node.sub_package {
            values.push(format!(
                "#{}@{}/{}:{}",
                node.registry_handle,
                repo,
                name,
                sub.to_ascii_lowercase()
            ));
        }
    }

    values
}

/// Checks if a policy rule matches a repository.
fn rule_matches_repo(rule: &str, repo: &str) -> bool {
    let normalized_rule = rule.trim().to_ascii_lowercase();
    if normalized_rule.is_empty() {
        return false;
    }
    let normalized_repo = repo.to_ascii_lowercase();

    if normalized_rule.contains('/') {
        normalized_repo == normalized_rule
    } else {
        normalized_repo
            .split('/')
            .any(|segment| segment == normalized_rule)
    }
}

/// Checks if a license string contains any denied license identifiers.
fn license_contains_denied(license: &str, denied: &HashSet<String>) -> bool {
    if denied.is_empty() || license.trim().is_empty() {
        return false;
    }

    if let Ok(expr) = spdx::Expression::parse(license) {
        // An expression counts as "denied" only when it cannot be satisfied
        // without relying on a denied license. For `A OR B` where only B is
        // denied, `evaluate` succeeds (the A branch is acceptable) so the
        // package must NOT be blocked - the user can legitimately choose A.
        // For `A AND B`, `evaluate` fails because B is required, so the
        // package IS blocked.
        return !expr.evaluate(|req| match &req.license {
            spdx::LicenseItem::Spdx { id, .. } => {
                !denied.contains(&id.name.to_ascii_lowercase())
            }
            spdx::LicenseItem::Other(lic_ref) => {
                !denied.contains(&lic_ref.to_string().to_ascii_lowercase())
            }
        });
    }

    let tokens = license_tokens(license);
    tokens.iter().any(|token| denied.contains(token))
}

/// Checks if a license string matches the allowed license policy.
fn license_matches_allowed(license: &str, allowed: &HashSet<String>) -> bool {
    if allowed.is_empty() {
        return true;
    }
    if license.trim().is_empty() {
        return false;
    }

    if let Ok(expr) = spdx::Expression::parse(license) {
        return expr.evaluate(|req| match req.license {
            spdx::LicenseItem::Spdx { id, .. } => {
                allowed.contains(&id.name.to_ascii_lowercase())
            }
            spdx::LicenseItem::Other { .. } => {
                allowed.contains(&license.to_ascii_lowercase())
            }
        });
    }

    let tokens = license_tokens(license);
    !tokens.is_empty() && tokens.iter().any(|token| allowed.contains(token))
}

/// Tokenizes a license string into individual license identifiers.
fn license_tokens(license: &str) -> HashSet<String> {
    license
        .split(|c: char| {
            !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+')
        })
        .filter_map(|raw| {
            let token = raw.trim().to_ascii_lowercase();
            if token.is_empty() {
                return None;
            }
            if matches!(token.as_str(), "and" | "or" | "with") {
                return None;
            }
            Some(token)
        })
        .collect()
}

/// A build that is about to be put in place, as an advisory names it.
#[derive(Debug, Clone, Copy)]
pub struct NewBuild<'a> {
    /// The registry it is from.
    pub registry: &'a str,
    /// Its repository there.
    pub repo: &'a str,
    /// Its name.
    pub name: &'a str,
    /// Its sub-package, when it is only one.
    pub sub_package: Option<&'a str>,
    /// Its full version.
    pub version: zoi_core::version::FullVersion<'a>,
    /// Where it goes.
    pub scope: types::Scope
}

impl<'a> From<&'a InstallNode> for NewBuild<'a> {
    fn from(node: &'a InstallNode) -> Self {
        Self {
            registry: &node.registry_handle,
            repo: &node.pkg.repo,
            name: &node.pkg.name,
            sub_package: node.sub_package.as_deref(),
            version: zoi_core::version::FullVersion::new(
                node.pkg.epoch,
                &node.version,
                &node.revision
            ),
            scope: node.pkg.scope
        }
    }
}

impl<'a> From<&'a types::InstallManifest> for NewBuild<'a> {
    fn from(manifest: &'a types::InstallManifest) -> Self {
        Self {
            registry: &manifest.registry_handle,
            repo: &manifest.repo,
            name: &manifest.name,
            sub_package: manifest.sub_package.as_deref(),
            version: zoi_core::version::FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            ),
            scope: manifest.scope
        }
    }
}

impl NewBuild<'_> {
    /// Whether `other` is a build of the same package in the same scope.
    fn is_same_package(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.registry.eq_ignore_ascii_case(other.registry)
            && self.repo == other.repo
            && self.name == other.name
            && self.sub_package == other.sub_package
    }
}

/// What is known about the security of some builds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownProblems {
    /// The problems they have.
    pub affected: Vec<KnownProblem>,
    /// Those whose versions cannot be compared with the build's.
    pub unchecked: Vec<KnownProblem>,
    /// The registries whose advisories cannot be read, and why.
    pub failed: Vec<(String, String)>
}

/// What the advisories of the registries say about `builds`.
#[must_use]
pub fn known_problems(builds: &[NewBuild<'_>]) -> KnownProblems {
    let mut known = KnownProblems::default();
    for build in builds {
        // Opening a database that does not exist would create an empty one.
        let advisories = db::get_db_path(build.registry).and_then(|path| {
            if !path.is_file() {
                return Err(anyhow!("it is not synced (run `zoi sync`)"));
            }
            db::get_advisories_for_package_in_repo(
                build.registry,
                Some(build.repo),
                build.name,
                build.sub_package
            )
        });
        let advisories = match advisories {
            Ok(advisories) => advisories,
            Err(e) => {
                if !known.failed.iter().any(|(r, _)| r == build.registry) {
                    known
                        .failed
                        .push((build.registry.to_string(), format!("{e:#}")));
                }
                continue;
            }
        };
        for advisory in advisories {
            let list = match zoi_core::version::version_in_range(
                &advisory.affected_range,
                build.version
            ) {
                Some(true) => &mut known.affected,
                Some(false) => continue,
                None => &mut known.unchecked
            };
            let problem = KnownProblem {
                id: advisory.id,
                package: zoi_core::progress::package_name(
                    build.registry,
                    build.repo,
                    build.name,
                    build.sub_package
                ),
                version: zoi_core::version::file_version(
                    build.version.epoch,
                    build.version.version,
                    build.version.revision
                ),
                severity: advisory.severity.to_string().to_lowercase(),
                summary: advisory.summary,
                fixed_in: advisory.fixed_in
            };
            // Two updates can bring the same package.
            if !list.contains(&problem) {
                list.push(problem);
            }
        }
    }
    known
}

/// Checks the dependency graph for known security vulnerabilities, with the
/// packages in `installed` installed (see
/// [`check_builds_for_vulnerabilities`]).
///
/// # Errors
///
/// Returns an error in the cases named there.
pub fn check_for_vulnerabilities(
    graph: &crate::resolver::DependencyGraph,
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let builds: Vec<NewBuild<'_>> =
        graph.nodes.values().map(NewBuild::from).collect();
    check_builds_for_vulnerabilities(&builds, installed, yes)
}

/// The known security problems that `builds` bring: those the builds in
/// `installed` they take the place of do not have.
#[must_use]
pub fn problems_brought(
    builds: &[NewBuild<'_>],
    installed: &[types::InstallManifest]
) -> Vec<KnownProblem> {
    let mut brought = Vec::new();
    for build in builds {
        let mut problems = known_problems(std::slice::from_ref(build)).affected;
        if problems.is_empty() {
            continue;
        }
        let replaced: Vec<NewBuild<'_>> = installed
            .iter()
            .map(NewBuild::from)
            .filter(|old| old.is_same_package(build))
            .collect();
        let before = known_problems(&replaced).affected;
        problems.retain(|problem| {
            !before.iter().any(|old| old.id == problem.id)
                && !brought.contains(problem)
        });
        brought.extend(problems);
    }
    brought
}

/// Prints the security warning about `problems`.
pub fn print_problems(problems: &[KnownProblem]) {
    println!("\n{}", "SECURITY WARNING".red().bold());
    for problem in problems {
        println!(
            "Package {} v{} is known to be vulnerable:",
            problem.package.cyan().bold(),
            problem.version.red()
        );
        println!(
            "[{}] {} (Severity: {})",
            problem.id.dimmed(),
            problem.summary,
            match problem.severity.as_str() {
                "low" => "Low".blue(),
                "medium" => "Medium".yellow(),
                "high" => "High".red(),
                _ => "Critical".magenta().bold()
            }
        );
        if let Some(fixed) = &problem.fixed_in {
            println!("Fixed in version: {}", fixed.green());
        }
        println!();
    }
}

/// Warns of the known security problems of `builds`, and asks whether to go
/// on.
///
/// Not about those that the build in `installed` it takes the place of has
/// too: refusing an update would leave them there. Nor about those accepted
/// with `--accept-advisory` (see [`zoi_core::advisories`]). `yes` does not
/// answer the question.
///
/// # Errors
///
/// Returns an error with [`Code::Vulnerable`] and the advisories if the user
/// declines or cannot be asked, or if the policy blocks vulnerable packages.
pub fn check_builds_for_vulnerabilities(
    builds: &[NewBuild<'_>],
    installed: &[types::InstallManifest],
    yes: bool
) -> Result<()> {
    let mut found: Vec<KnownProblem> = Vec::new();
    let mut asked: Vec<KnownProblem> = Vec::new();
    for build in builds {
        let problems = known_problems(std::slice::from_ref(build)).affected;
        if problems.is_empty() {
            continue;
        }
        let replaced: Vec<NewBuild<'_>> = installed
            .iter()
            .map(NewBuild::from)
            .filter(|old| old.is_same_package(build))
            .collect();
        let before = known_problems(&replaced).affected;
        for problem in problems {
            if found.contains(&problem) {
                continue;
            }
            let stays = before.iter().any(|old| old.id == problem.id);
            if !stays && !zoi_core::advisories::accepts(&problem.id) {
                asked.push(problem.clone());
            }
            found.push(problem);
        }
    }
    if found.is_empty() {
        return Ok(());
    }

    print_problems(&found);

    let refused = |error: anyhow::Error, advisories: Vec<KnownProblem>| {
        Code::Vulnerable.mark_with(
            error,
            Details {
                advisories,
                ..Details::default()
            }
        )
    };
    let config = zoi_core::config::read_config()?;
    if config.policy.advisory_enforcement_unoverridable {
        return Err(refused(
            anyhow!(
                "Installation blocked by system policy due to security \
                 vulnerabilities."
            ),
            found
        ));
    }
    if asked.is_empty() {
        println!(
            "{} These were accepted, or the installed version has them too.",
            "::".bold().blue()
        );
        return Ok(());
    }
    if yes || !std::io::stdin().is_terminal() {
        return Err(refused(vulnerable(&asked), asked));
    }
    if !utils::ask_for_confirmation(
        "Do you want to continue with the installation anyway?",
        false
    ) {
        return Err(refused(
            anyhow!(
                "Operation aborted by user due to security vulnerabilities."
            ),
            asked
        ));
    }
    Ok(())
}

/// The error for `problems` nobody accepted.
fn vulnerable(problems: &[KnownProblem]) -> anyhow::Error {
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| {
            let fixed = problem
                .fixed_in
                .as_ref()
                .map(|version| format!(", fixed in {version}"))
                .unwrap_or_default();
            format!(
                "- {} {}: {} ({}, {}{fixed})",
                problem.package,
                problem.version,
                problem.summary,
                problem.id,
                problem.severity
            )
        })
        .collect();
    let mut ids: Vec<String> = problems
        .iter()
        .map(|problem| format!("--accept-advisory {}", problem.id))
        .collect();
    ids.sort();
    ids.dedup();
    anyhow!(
        "These packages have known security problems, which --yes does not \
         accept:\n{}\nRun this in a terminal without --yes to be asked, or \
         accept them with {}.",
        lines.join("\n"),
        ids.join(" ")
    )
}

#[cfg(test)]
mod tests;
