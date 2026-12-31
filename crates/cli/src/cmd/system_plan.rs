//! What `zoi system apply --dry-run` and `zoi system diff` show, and what
//! `zoi home apply --dry-run` says about packages. Both only
//! read, so they run here and not in `zoid`.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use zoi_core::types::{InstallManifest, Scope};
use zoi_core::version::display_version;
use zoi_install::resolver::{DependencyGraph, InstallNode};
use zoi_project::config::ProjectConfig;
use zoi_resolver::local;
use zoi_system::apply::{apply_configuration, load_applied_state};
use zoi_system::check::Severity;
use zoi_system::config::{SystemConfig, load_system_lua};
use zoi_system::generation::GenerationManager;
use zoi_system::plan::{Change, PACKAGES, Plan, Section};
use zoi_uninstall::plan::Installed;
use zoi_uninstall::unversioned_manifest_source;

use crate::cmd::system::{
    compare_build, installed_for, keep_needed, keep_protected, system_project,
    undeclared_system_packages
};

/// The configuration of the running system.
const SYSTEM_LUA: &str = "/etc/zoi/system.lua";

/// Where the running system's generations are.
const GENERATIONS: &str = "/var/lib/zoi/generations";

/// Refuses to compare without the right to read what is compared: accounts
/// and the records of earlier applies are for root only.
fn require_root(command: &str) -> Result<()> {
    if zoi_core::utils::is_effective_root() {
        return Ok(());
    }
    Err(anyhow!(
        "Only root can read the accounts and what was applied before: run \
         `sudo zoi system {command}`"
    ))
}

/// Shows what `zoi system apply` would do with `config`, changing nothing.
///
/// # Errors
///
/// Returns an error without root, if something could not be applied, or if it
/// would break the system.
pub fn dry_run(config: &SystemConfig) -> Result<()> {
    require_root("apply --dry-run")?;
    let findings = crate::cmd::system_check::findings(config);
    // What breaks the system is said by the check, and once.
    let whole = SystemConfig {
        anyway: true,
        ..config.clone()
    };
    let mut plan = apply_configuration(Path::new("/"), &whole, true).plan();
    add_packages(config, &mut plan);
    let failing = plan.problems.len();
    let mut breaking = 0;
    for finding in findings {
        if finding.severity == Severity::Breaks && !config.anyway {
            breaking += 1;
            plan.problems.push(finding.text());
        } else {
            plan.warnings.push(finding.text());
        }
    }
    plan.print();
    if failing > 0 {
        return Err(anyhow!(
            "{failing} part(s) of the configuration cannot be applied. \
             Nothing was changed."
        ));
    }
    if breaking > 0 {
        return Err(anyhow!(
            "This configuration would break the system: correct what is \
             listed above, or apply it even so with --anyway. Nothing was \
             changed."
        ));
    }
    println!(
        "\n{} {}",
        "::".bold().blue(),
        if plan.is_empty() {
            "The system is as the configuration declares it."
        } else {
            "Dry run: nothing was changed."
        }
    );
    Ok(())
}

/// Shows what `/etc/zoi/system.lua` declares differently from generation
/// `id`, or from the configuration applied last.
///
/// # Errors
///
/// Returns an error without root, or if one of the two configurations
/// cannot be read.
pub fn diff(id: Option<u32>) -> Result<()> {
    require_root("diff")?;
    let (old, what) = if let Some(id) = id {
        let generations = GenerationManager {
            root: GENERATIONS.into()
        };
        (generations.read_config(id)?, format!("generation {id}"))
    } else {
        let applied = load_applied_state(Path::new("/"))
            .context("The record of the last apply cannot be read")?
            .and_then(|state| state.config)
            .ok_or_else(|| {
                anyhow!(
                    "No configuration was applied yet. `sudo zoi system apply \
                     --dry-run` shows what the first apply would change."
                )
            })?;
        (applied, "the configuration applied last".to_string())
    };
    let new = load_system_lua(SYSTEM_LUA)
        .with_context(|| format!("{SYSTEM_LUA} cannot be read"))?;
    let plan = Plan::between(&old, &new);
    if plan.is_empty() {
        println!("{SYSTEM_LUA} declares the same as {what}.");
    } else {
        println!("From {what} to {SYSTEM_LUA}:");
        plan.print();
    }
    Ok(())
}

/// Whether the entry `spec` of `packages({...})` is a recipe from the
/// network, which reading would download into Zoi's cache.
fn is_remote(spec: &str) -> bool {
    ["https://", "http://", "#git:"]
        .iter()
        .any(|start| spec.starts_with(start))
}

/// Whether `node` is the installed package `manifest`, whatever the version,
/// or one of the sub-packages it was split into since.
fn is_node(
    node: &InstallNode,
    manifest: &InstallManifest,
    scope: Scope
) -> bool {
    manifest.scope == scope
        && (manifest.sub_package == node.sub_package
            || zoi_install::split::is_piece_of(node, manifest))
        && manifest.name.eq_ignore_ascii_case(&node.pkg.name)
        && manifest.repo.eq_ignore_ascii_case(&node.pkg.repo)
        && manifest
            .registry_handle
            .eq_ignore_ascii_case(&node.registry_handle)
}

/// Puts what `config` changes about the installed packages before the other
/// sections of `plan`.
pub fn add_packages(config: &SystemConfig, plan: &mut Plan) {
    add_listed(
        &Listed {
            scope: Scope::System,
            packages: &config.packages,
            project: &system_project(config)
        },
        undeclared_system_packages(config),
        plan
    );
}

/// The packages a configuration lists.
pub(crate) struct Listed<'a> {
    /// Where they are installed.
    pub(crate) scope: Scope,
    /// Their entries.
    pub(crate) packages: &'a [String],
    /// The configuration as a project, with their options.
    pub(crate) project: &'a ProjectConfig
}

/// Puts what `listed` changes about the installed packages, and that those
/// in `gone` go, before the other sections of `plan`.
pub(crate) fn add_listed(
    listed: &Listed,
    gone: Vec<InstallManifest>,
    plan: &mut Plan
) {
    let scope = listed.scope;
    let mut changes = Vec::new();
    let installed = match local::get_installed_packages() {
        Ok(mut installed) => {
            zoi_install::split::take_over_reasons(&mut installed);
            installed
        }
        Err(e) => {
            plan.problems
                .push(format!("Cannot read the installed packages: {e:#}"));
            return;
        }
    };

    let mut missing = Vec::new();
    for spec in listed.packages {
        let current = installed_for(spec, &installed, scope);
        match current {
            _ if is_remote(spec) => changes.push(if current.is_some() {
                Change::note(&format!(
                    "{spec} is installed; whether there is another version is \
                     only known when it is applied"
                ))
            } else {
                Change::add(&format!(
                    "{spec} (its version and dependencies are only known when \
                     it is applied)"
                ))
            }),
            None => missing.push(spec.clone()),
            Some(current) => match compare_build(spec, current, true) {
                Ok(None) => {}
                // An apply updates the system, but not what a user has. A
                // recipe in a file is the only way to update its package.
                Ok(Some((_, wanted)))
                    if scope == Scope::User
                        && current.registry_handle != "local" =>
                {
                    plan.warnings.push(format!(
                        "{spec}: {} is installed, and there is {wanted}: `zoi \
                         update` updates it",
                        shown_version(current)
                    ));
                }
                Ok(Some((true, wanted))) => {
                    changes.push(Change::update(&format!(
                        "{spec}: {} -> {wanted}",
                        shown_version(current)
                    )));
                }
                Ok(Some((false, wanted))) => plan.warnings.push(format!(
                    "{spec}: {} is installed, newer than the {wanted} \
                     system.lua resolves to; Zoi does not downgrade it",
                    shown_version(current)
                )),
                Err(e) => plan.warnings.push(format!(
                    "could not check {spec} for a newer version: {e:#}"
                ))
            }
        }
    }

    let graph = if missing.is_empty() {
        None
    } else {
        match missing_packages(listed, &missing) {
            Ok((graph, external)) => {
                changes.extend(added(&graph, &external, &installed, scope));
                Some(graph)
            }
            Err(e) => {
                plan.problems.push(if scope == Scope::System {
                    format!(
                        "Failed to install system packages: {e:#}. Nothing \
                         else would be changed"
                    )
                } else {
                    format!("The packages cannot be installed: {e:#}")
                });
                None
            }
        }
    };
    if !changes.is_empty() && scope == Scope::System {
        changes.push(Change::note(
            "The other sections are compared with what is installed now: \
             these packages can bring users, groups and services of their own."
        ));
    }

    if !gone.is_empty() {
        match Installed::new(installed) {
            Ok(installed) => {
                changes.extend(removed(
                    &installed,
                    gone,
                    graph.as_ref(),
                    scope
                ));
            }
            Err(e) => plan.problems.push(format!(
                "Cannot tell which packages can be removed: {e:#}"
            ))
        }
    }
    plan.sections.insert(
        0,
        Section {
            title: PACKAGES,
            changes
        }
    );
}

/// The version of the installed package `manifest`.
fn shown_version(manifest: &InstallManifest) -> String {
    display_version(manifest.epoch, &manifest.version, &manifest.revision)
}

/// Resolves the entries `missing` of `listed` with their dependencies, as
/// installing them does. The second value is what other package managers
/// would install.
fn missing_packages(
    listed: &Listed,
    missing: &[String]
) -> Result<(DependencyGraph, Vec<String>)> {
    zoi_install::resolver::resolve_dependency_graph(
        missing,
        Some(listed.scope),
        false,
        true,
        false,
        None,
        true,
        Some(listed.project.clone())
    )
}

/// The packages of `graph` that are not `installed`, and the `external`
/// ones.
fn added(
    graph: &DependencyGraph,
    external: &[String],
    installed: &[InstallManifest],
    scope: Scope
) -> Vec<Change> {
    let mut lines: Vec<String> = graph
        .nodes
        .values()
        .filter(|node| !installed.iter().any(|m| is_node(node, m, scope)))
        .map(|node| {
            let sub = node
                .sub_package
                .as_ref()
                .map(|sub| format!(":{sub}"))
                .unwrap_or_default();
            format!(
                "@{}/{}{sub} {}",
                node.pkg.repo,
                node.pkg.name,
                display_version(node.pkg.epoch, &node.version, &node.revision)
            )
        })
        .collect();
    lines.extend(external.iter().cloned());
    lines.sort();
    lines.dedup();
    lines.iter().map(|line| Change::add(line)).collect()
}

/// What happens to the packages `gone` from the configuration, and to the
/// dependencies only they need. What the packages of `graph` need stays.
fn removed(
    installed: &Installed,
    gone: Vec<InstallManifest>,
    graph: Option<&DependencyGraph>,
    scope: Scope
) -> Vec<Change> {
    let needed_anew = |manifest: &InstallManifest| {
        graph.is_some_and(|graph| {
            graph
                .nodes
                .values()
                .any(|node| is_node(node, manifest, scope))
        })
    };
    let (needed, mut going): (Vec<_>, Vec<_>) =
        gone.into_iter().partition(needed_anew);
    let protected = keep_protected(installed, &mut going);
    let kept = keep_needed(installed, &mut going);

    let mut changes: Vec<Change> = going
        .iter()
        .map(|manifest| {
            Change::remove(&format!(
                "{} {}",
                unversioned_manifest_source(manifest),
                shown_version(manifest)
            ))
        })
        .collect();
    if crate::cmd::uninstall::args::cleans_requirements() {
        changes.extend(
            installed
                .unneeded_without(&going)
                .iter()
                .filter(|manifest| !needed_anew(manifest))
                .map(|manifest| {
                    Change::remove(&format!(
                        "{} {} (nothing needs it any more)",
                        unversioned_manifest_source(manifest),
                        shown_version(manifest)
                    ))
                })
        );
    }
    changes.extend(needed.iter().map(|manifest| {
        Change::update(&format!(
            "{} stays as a dependency of a new package",
            unversioned_manifest_source(manifest)
        ))
    }));
    changes.extend(protected.iter().map(|(manifest, why)| {
        Change::update(&format!(
            "{} stays: {why}",
            unversioned_manifest_source(manifest)
        ))
    }));
    changes.extend(kept.iter().map(|(manifest, needed_by)| {
        Change::update(&format!(
            "{} stays as a dependency of {}",
            unversioned_manifest_source(manifest),
            unversioned_manifest_source(needed_by)
        ))
    }));
    changes
}

/// Which entries are not read.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recipes_from_the_network_are_remote() {
        for spec in ["https://x.org/a.pkg.lua", "#git:gitlab.com/a/b@c"] {
            assert!(is_remote(spec), "{spec}");
        }
        for spec in ["@core/bash", "#zoidberg@core/bash@5.2", "./a.pkg.lua"] {
            assert!(!is_remote(spec), "{spec}");
        }
    }
}
