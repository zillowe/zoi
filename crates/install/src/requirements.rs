//! What the installed packages need from the ones a transaction replaces.
//!
//! The solver knows what the packages it installs need. The installed
//! packages that stay as they are have requirements too: a library may not
//! be replaced with a version one of them does not accept. Their manifests
//! record what they declared, so this needs no registry.

use std::collections::HashMap;
use std::fmt;

use zoi_core::types::{InstallManifest, Scope};
use zoi_deps::DepExpr;
use zoi_resolver::resolve::{self, PackageRequest};

use crate::abi_check::PlannedBreak;
use crate::pubgrub::{build_in_range, condition_holds, entry_expr};
use crate::resolver::InstallNode;

/// A requirement of an installed package that a new build does not meet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenRequirement {
    /// The graph node ID of the new build.
    pub node: String,
    /// The package it is a build of, as `@repo/name[:sub]`.
    pub package: String,
    /// Its full version.
    pub version: String,
    /// The installed package that stays, as `@repo/name[:sub]`.
    pub needed_by: String,
    /// The dependency as that package declares it (`@core/lib@<2`).
    pub needs: String
}

impl fmt::Display for BrokenRequirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} needs {}, which {} {} is not",
            self.needed_by, self.needs, self.package, self.version
        )
    }
}

/// `broken` for people, one per line.
#[must_use]
pub fn describe(broken: &[BrokenRequirement]) -> String {
    let lines: Vec<String> = broken.iter().map(ToString::to_string).collect();
    lines.join(";\n")
}

/// The packages of `installed` that `broken` and `breaks` are about, each with
/// the first thing it needs that would be gone, in the order of their names.
#[must_use]
pub fn in_the_way<'a>(
    broken: &[BrokenRequirement],
    breaks: &[PlannedBreak],
    installed: &'a [InstallManifest]
) -> Vec<(&'a InstallManifest, String)> {
    let mut found: Vec<(&InstallManifest, String)> = installed
        .iter()
        .filter_map(|manifest| {
            let name = crate::abi_check::manifest_name(manifest);
            if let Some(broken) = broken.iter().find(|b| b.needed_by == name) {
                return Some((manifest, broken.needs.clone()));
            }
            let build = format!("{name} {}", manifest.store_version());
            breaks
                .iter()
                .flat_map(|planned| &planned.dependents)
                .find(|(dependent, _)| *dependent == build)
                .map(|(_, capability)| (manifest, capability.clone()))
        })
        .collect();
    found.sort_by(|(a, _), (b, _)| {
        (&a.repo, &a.name, &a.sub_package).cmp(&(
            &b.repo,
            &b.name,
            &b.sub_package
        ))
    });
    found
}

/// A package on the system, before or after the transaction.
#[derive(Clone, Copy)]
struct Build<'a> {
    /// The scope it is in.
    scope: Scope,
    /// Its repository.
    repo: &'a str,
    /// Its name.
    name: &'a str,
    /// Its sub-package.
    sub: Option<&'a str>,
    /// Its epoch.
    epoch: u32,
    /// Its version, without epoch and revision.
    version: &'a str
}

impl<'a> Build<'a> {
    /// The installed build `manifest` records.
    fn of(manifest: &'a InstallManifest) -> Self {
        Self {
            scope: manifest.scope,
            repo: &manifest.repo,
            name: &manifest.name,
            sub: manifest.sub_package.as_deref(),
            epoch: manifest.epoch,
            version: &manifest.version
        }
    }

    /// Whether `request` asks for this package, in whatever version.
    fn is_asked_for(&self, request: &PackageRequest) -> bool {
        request.name.eq_ignore_ascii_case(self.name)
            && request.repo.as_deref().is_none_or(|repo| {
                repo.trim_start_matches('@')
                    .eq_ignore_ascii_case(self.repo.trim_start_matches('@'))
            })
            && request
                .sub_package
                .as_deref()
                .filter(|sub| !sub.is_empty())
                .is_none_or(|sub| {
                    self.sub.is_some_and(|own| own.eq_ignore_ascii_case(sub))
                })
    }
}

/// The package a dependency term asks for, with its version. `None` when it
/// is another manager's or does not ask for a version.
fn versioned_request(term: &str) -> Option<(PackageRequest, String)> {
    let dependency = zoi_deps::parse_dependency_string(term).ok()?;
    if dependency.manager != "zoi" {
        return None;
    }
    let mut request = resolve::parse_source_string(dependency.package).ok()?;
    let version = dependency.version_str.or(request.version_spec.take())?;
    Some((request, version))
}

/// How far a scope reaches: a package only finds those in its own scope and
/// in ones that reach further.
pub(crate) fn reach(scope: Scope) -> u8 {
    match scope {
        Scope::Project => 0,
        Scope::User => 1,
        Scope::System => 2
    }
}

/// Those of `builds` that a package in `scope` gets when it asks for
/// `request`: of the scopes it finds packages in, the closest one that has
/// any counts.
fn builds_for<'b, 'a>(
    builds: &'b [Build<'a>],
    request: &PackageRequest,
    scope: Scope
) -> Vec<&'b Build<'a>> {
    let mut found: Vec<_> = builds
        .iter()
        .filter(|build| {
            reach(build.scope) >= reach(scope) && build.is_asked_for(request)
        })
        .collect();
    let closest = found.iter().map(|build| reach(build.scope)).min();
    found.retain(|build| Some(reach(build.scope)) == closest);
    found
}

/// Whether `builds` meet the dependency `expr` of a package in `scope`. A
/// term about a package that is not among them is met: something else
/// provides it. `present` are the keys of the installed packages, for
/// conditions.
fn is_met<S: std::hash::BuildHasher>(
    expr: &DepExpr,
    scope: Scope,
    builds: &[Build<'_>],
    present: &std::collections::HashSet<String, S>
) -> bool {
    let met = |expr: &DepExpr| is_met(expr, scope, builds, present);
    let branch = |chosen: Option<&DepExpr>| chosen.is_none_or(met);
    match expr {
        DepExpr::Term(term) => {
            let Some((request, version)) = versioned_request(term) else {
                return true;
            };
            let asked = builds_for(builds, &request, scope);
            asked.is_empty()
                || asked.iter().any(|build| {
                    build_in_range(build.version, build.epoch, Some(&version))
                })
        }
        DepExpr::Or(items) => items.iter().any(met),
        DepExpr::And(items) | DepExpr::With(items) => items.iter().all(met),
        DepExpr::If {
            then,
            condition,
            otherwise
        } => branch(if condition_holds(condition, present) {
            Some(then.as_ref())
        } else {
            otherwise.as_deref()
        }),
        DepExpr::Unless {
            then,
            condition,
            otherwise
        } => branch(if condition_holds(condition, present) {
            otherwise.as_deref()
        } else {
            Some(then.as_ref())
        })
    }
}

/// What keeps the installed `old` from its new version, `epoch` and
/// `version`: the first of the packages in `nodes` whose dependencies do not
/// allow it, and the dependency.
#[must_use]
pub fn refused_by<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    old: &InstallManifest,
    epoch: u32,
    version: &str
) -> Option<(String, String)> {
    let build = Build::of(old);
    let mut nodes: Vec<_> = nodes.iter().collect();
    nodes.sort_by_key(|(id, _)| *id);
    nodes.into_iter().find_map(|(_, node)| {
        let runtime = node
            .declared_dependencies()?
            .resolve(
                &node.chosen_options,
                &node.chosen_optionals,
                node.sub_package.as_deref(),
                false,
                None
            )
            .runtime;
        let needs = runtime.iter().find(|term| {
            versioned_request(term).is_some_and(|(request, range)| {
                build.is_asked_for(&request)
                    && !build_in_range(version, epoch, Some(&range))
            })
        })?;
        let needs = needs.strip_prefix("zoi:").unwrap_or(needs);
        Some((crate::compat::display_name(node), needs.to_string()))
    })
}

/// The requirements of packages in `installed` that are met now and would
/// not be once `nodes` are installed over them.
///
/// A requirement is about the package in the scope closest to the one that
/// has it: a system package does not use a user's copy.
///
/// Packages that `nodes` replace are left out: the solver looked after what
/// their new builds need. So is a requirement that is not met now either.
#[must_use]
pub fn broken_requirements<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    installed: &[InstallManifest]
) -> Vec<BrokenRequirement> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    // Each new build that replaces an installed one, as it is afterwards.
    let mut replaced: Vec<(&String, &InstallNode, Build<'_>)> = Vec::new();
    let mut staying = Vec::new();
    for manifest in installed {
        let build = Build::of(manifest);
        before.push(build);
        if let Some((id, node)) = nodes
            .iter()
            .find(|(_, node)| crate::abi_check::replaces(node, manifest))
        {
            let new = Build {
                epoch: node.pkg.epoch,
                version: &node.version,
                ..build
            };
            after.push(new);
            replaced.push((id, node, new));
        } else {
            after.push(build);
            staying.push(manifest);
        }
    }
    if replaced.is_empty() {
        return Vec::new();
    }

    let present = crate::pubgrub::installed_keys();
    let mut broken = Vec::new();
    for manifest in staying {
        let declared = manifest
            .dependencies_v2
            .iter()
            .flat_map(|dependencies| &dependencies.runtime);
        for entry in declared {
            let Ok(expr) = entry_expr(entry) else {
                continue;
            };
            let scope = manifest.scope;
            if is_met(&expr, scope, &after, &present)
                || !is_met(&expr, scope, &before, &present)
            {
                continue;
            }
            let needed_by = crate::abi_check::manifest_name(manifest);
            broken.extend(refused_builds(
                entry, &expr, scope, &needed_by, &replaced, &after
            ));
        }
    }
    sort(&mut broken);
    broken
}

/// The requirements of the packages in `nodes` that are not met once all of
/// them are installed over `installed`. For packages of several solutions
/// that are installed one after the other: each solution only looked after
/// its own.
#[must_use]
pub fn unmet_together<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    installed: &[InstallManifest]
) -> Vec<BrokenRequirement> {
    let new: Vec<(&String, &InstallNode, Build<'_>)> = nodes
        .iter()
        .map(|(id, node)| {
            let build = Build {
                scope: node.pkg.scope,
                repo: &node.pkg.repo,
                name: &node.pkg.name,
                sub: node.sub_package.as_deref(),
                epoch: node.pkg.epoch,
                version: &node.version
            };
            (id, node, build)
        })
        .collect();
    let mut after: Vec<Build<'_>> =
        new.iter().map(|(_, _, build)| *build).collect();
    after.extend(
        installed
            .iter()
            .filter(|manifest| {
                !nodes
                    .values()
                    .any(|node| crate::abi_check::replaces(node, manifest))
            })
            .map(Build::of)
    );
    let mut present = crate::pubgrub::installed_keys();
    for node in nodes.values() {
        let name = node.pkg.name.to_ascii_lowercase();
        if let Some(sub) = &node.sub_package {
            present.insert(format!("{name}:{}", sub.to_ascii_lowercase()));
        }
        present.insert(name);
    }

    let mut broken = Vec::new();
    for node in nodes.values() {
        let Some(dependencies) = &node.pkg.dependencies else {
            continue;
        };
        // As its manifest will record them.
        let declared = dependencies.resolve(
            &node.chosen_options,
            &node.chosen_optionals,
            node.sub_package.as_deref(),
            false,
            None
        );
        let scope = node.pkg.scope;
        let needed_by = crate::compat::display_name(node);
        for entry in &declared.runtime {
            let Ok(expr) = entry_expr(entry) else {
                continue;
            };
            if !is_met(&expr, scope, &after, &present) {
                broken.extend(refused_builds(
                    entry, &expr, scope, &needed_by, &new, &after
                ));
            }
        }
    }
    sort(&mut broken);
    broken
}

/// Those of the builds `new` that the dependency `entry`, read as `expr`, of
/// the package `needed_by` in `scope` does not accept. `after` is everything
/// that will be there.
fn refused_builds(
    entry: &str,
    expr: &DepExpr,
    scope: Scope,
    needed_by: &str,
    new: &[(&String, &InstallNode, Build<'_>)],
    after: &[Build<'_>]
) -> Vec<BrokenRequirement> {
    let is_refused = |build: &Build<'_>| {
        expr.terms().into_iter().filter_map(versioned_request).any(
            |(request, version)| {
                build.is_asked_for(&request)
                    && builds_for(after, &request, scope)
                        .iter()
                        .any(|used| used.scope == build.scope)
                    && !build_in_range(
                        build.version,
                        build.epoch,
                        Some(&version)
                    )
            }
        )
    };
    new.iter()
        .filter(|(_, _, build)| is_refused(build))
        .map(|(id, node, _)| BrokenRequirement {
            node: (*id).clone(),
            package: crate::compat::display_name(node),
            version: zoi_core::version::display_version(
                node.pkg.epoch,
                &node.version,
                &node.revision
            ),
            needed_by: needed_by.to_string(),
            needs: entry.strip_prefix("zoi:").unwrap_or(entry).to_string()
        })
        .collect()
}

/// Sorts `broken` by the new build, then by who needs what.
fn sort(broken: &mut [BrokenRequirement]) {
    broken.sort_by(|a, b| {
        (&a.package, &a.needed_by, &a.needs).cmp(&(
            &b.package,
            &b.needed_by,
            &b.needs
        ))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A system package needs the system's copy of a library. That a user
    /// has another one changes nothing for it, but does for the user's own.
    #[test]
    fn each_package_uses_the_closest_copy() {
        let expr =
            entry_expr("zoi:@core/lib@<2").expect("a dependency expression");
        let present = std::collections::HashSet::<String>::new();
        let lib = |scope: Scope, version: &'static str| Build {
            scope,
            repo: "core",
            name: "lib",
            sub: None,
            epoch: 0,
            version
        };
        let met = |scope: Scope, user: &'static str, system: &'static str| {
            let builds = [lib(Scope::User, user), lib(Scope::System, system)];
            is_met(&expr, scope, &builds, &present)
        };
        assert!(met(Scope::System, "2.0", "1.0"));
        assert!(!met(Scope::System, "1.0", "2.0"));
        assert!(met(Scope::User, "1.0", "2.0"));
        assert!(!met(Scope::User, "2.0", "1.0"));
        assert!(met(Scope::Project, "1.0", "2.0"));

        let only_system = [lib(Scope::System, "2.0")];
        assert!(!is_met(&expr, Scope::User, &only_system, &present));
        let only_user = [lib(Scope::User, "2.0")];
        assert!(is_met(&expr, Scope::System, &only_user, &present));
    }
}
