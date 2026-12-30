//! What installed packages need and do not have: a dependency that is not
//! installed or in a version they do not accept, and a library or
//! pkg-config file nothing provides. An update that was cut off, files
//! removed by hand or a forced removal leave this behind.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use zoi_core::autodeps::{Capability, Requirement, provided_version};
use zoi_core::types::{InstallManifest, Scope};
use zoi_deps::DepExpr;
use zoi_resolver::resolve::{self, PackageRequest};

use crate::library_owner::{self, Explained};
use crate::pubgrub::{build_in_range, condition_holds, entry_expr};
use crate::requirements::reach;

/// Something an installed package needs and does not have.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unmet {
    /// The package, as `@repo/name[:sub]`.
    pub package: String,
    /// The handle of the registry it is from.
    pub registry: String,
    /// The scope it is installed in.
    pub scope: Scope,
    /// What it needs: the dependency as it declares it, or the library.
    pub needs: String,
    /// Why it does not have it.
    pub problem: Problem
}

/// Why a package does not have what it needs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    /// The package it needs is not installed.
    Missing,
    /// It is, but only this version, which it does not accept.
    Version(String),
    /// Nothing has the library or the pkg-config file, which these files of
    /// it use.
    Library(Vec<String>),
    /// The library, which these files of it use, is only in the own directory
    /// of this other package. It works if the program looks there.
    Private(Vec<String>, String)
}

/// What is installed, as other packages can use it.
struct Present<'a> {
    /// The packages.
    installed: &'a [InstallManifest],
    /// The names packages provide or replace, each with how far it reaches
    /// at most.
    names: BTreeMap<String, u8>,
    /// The capabilities they provide, likewise.
    capabilities: BTreeMap<String, u8>,
    /// The versions of the pkg-config packages they provide.
    versions: BTreeMap<String, Vec<String>>,
    /// The keys of the packages, for conditions.
    keys: HashSet<String>
}

impl<'a> Present<'a> {
    /// Gathers it from `installed`.
    fn of(installed: &'a [InstallManifest]) -> Self {
        let mut present = Self {
            installed,
            names: BTreeMap::new(),
            capabilities: BTreeMap::new(),
            versions: BTreeMap::new(),
            keys: HashSet::new()
        };
        for manifest in installed {
            let far = reach(manifest.scope);
            let name = manifest.name.to_ascii_lowercase();
            if let Some(sub) = &manifest.sub_package {
                present
                    .keys
                    .insert(format!("{name}:{}", sub.to_ascii_lowercase()));
            }
            present.keys.insert(name);
            let add = |all: &mut BTreeMap<String, u8>, key: String| {
                let known = all.entry(key).or_insert(far);
                *known = far.max(*known);
            };
            for name in manifest
                .provides
                .iter()
                .chain(&manifest.replaces)
                .flatten()
                .filter_map(|entry| bare_name(entry))
            {
                add(&mut present.names, name);
            }
            let detected =
                manifest.detected_deps.iter().flat_map(|d| &d.provides);
            for provide in detected.chain(manifest.provides.iter().flatten()) {
                let Some(cap) = Capability::parse(provide) else {
                    continue;
                };
                if let Some(version) = provided_version(provide) {
                    present
                        .versions
                        .entry(cap.key())
                        .or_default()
                        .push(version);
                }
                let key = match &cap.symbol_version {
                    Some(version) => format!("{}({version})", cap.key()),
                    None => cap.key()
                };
                add(&mut present.capabilities, key);
            }
        }
        present
    }

    /// The installed packages `request` asks for that a package in `scope`
    /// can use. One that moved to another repository is still the same.
    fn packages(
        &self,
        request: &PackageRequest,
        scope: Scope
    ) -> Vec<&'a InstallManifest> {
        self.installed
            .iter()
            .filter(|manifest| {
                let sub = request.sub_package.as_deref();
                reach(manifest.scope) >= reach(scope)
                    && manifest.name.eq_ignore_ascii_case(&request.name)
                    && sub.filter(|sub| !sub.is_empty()).is_none_or(|sub| {
                        manifest
                            .sub_package
                            .as_ref()
                            // Before a package is split it has every part.
                            .is_none_or(|own| own.eq_ignore_ascii_case(sub))
                    })
            })
            .collect()
    }

    /// Why a package in `scope` does not have the dependency `term`, if it
    /// does not. `elsewhere` says whether something other than Zoi has a
    /// package.
    fn check_term(
        &self,
        term: &str,
        scope: Scope,
        elsewhere: &dyn Fn(&str) -> bool
    ) -> Option<Problem> {
        let dependency = zoi_deps::parse_dependency_string(term).ok()?;
        if dependency.manager != "zoi" {
            return None;
        }
        let mut request =
            resolve::parse_source_string(dependency.package).ok()?;
        let version = dependency.version_str.or(request.version_spec.take());
        let found = self.packages(&request, scope);
        let accepted = found.iter().any(|manifest| {
            version.as_deref().is_none_or(|version| {
                build_in_range(&manifest.version, manifest.epoch, Some(version))
            })
        });
        if accepted {
            return None;
        }
        let name = request.name.to_ascii_lowercase();
        let is_provided = self
            .names
            .get(&name)
            .is_some_and(|far| *far >= reach(scope))
            || elsewhere(&name);
        match found.first() {
            _ if is_provided => None,
            Some(manifest) => {
                Some(Problem::Version(zoi_core::version::display_version(
                    manifest.epoch,
                    &manifest.version,
                    &manifest.revision
                )))
            }
            None => Some(Problem::Missing)
        }
    }

    /// Why a package in `scope` does not have what `expr` says, if it does
    /// not (see [`Self::check_term`]).
    fn check(
        &self,
        expr: &DepExpr,
        scope: Scope,
        elsewhere: &dyn Fn(&str) -> bool
    ) -> Option<Problem> {
        let check = |expr: &DepExpr| self.check(expr, scope, elsewhere);
        match expr {
            DepExpr::Term(term) => self.check_term(term, scope, elsewhere),
            DepExpr::Or(items) => {
                let mut first = None;
                for item in items {
                    let problem = check(item)?;
                    first.get_or_insert(problem);
                }
                first
            }
            DepExpr::And(items) | DepExpr::With(items) => {
                items.iter().find_map(check)
            }
            DepExpr::If {
                then,
                condition,
                otherwise
            } => {
                if condition_holds(condition, &self.keys) {
                    check(then)
                } else {
                    otherwise.as_deref().and_then(check)
                }
            }
            DepExpr::Unless {
                then,
                condition,
                otherwise
            } => {
                if condition_holds(condition, &self.keys) {
                    otherwise.as_deref().and_then(check)
                } else {
                    check(then)
                }
            }
        }
    }

    /// Whether a package that a package in `scope` can use provides all that
    /// `need` asks for.
    fn provides(&self, need: &Requirement, scope: Scope) -> bool {
        let has_all = need.capabilities().iter().all(|cap| {
            self.capabilities
                .get(cap)
                .is_some_and(|far| *far >= reach(scope))
        });
        has_all
            && (need.constraints.is_empty()
                || self.versions.get(&need.key).is_none_or(|versions| {
                    versions
                        .iter()
                        .any(|version| need.version_satisfied(Some(version)))
                }))
    }
}

/// The name of the package that the `provides` or `replaces` entry `entry` is
/// about, in lower case. `None` for a capability.
fn bare_name(entry: &str) -> Option<String> {
    if zoi_core::autodeps::is_capability(entry) {
        return None;
    }
    let name = entry.split(['=', '<', '>', ' ']).next()?;
    let request = resolve::parse_source_string(name).ok()?;
    Some(request.name.to_ascii_lowercase())
}

/// What each of the packages `installed`, which are all there are, needs and
/// does not have. `elsewhere` says whether something other than Zoi provides
/// the package of that name (in lower case), and `has_file` whether a library
/// or pkg-config file is there although no package says it provides it.
/// `explain` says why one that is not is missing (see
/// [`library_owner::explain`]).
#[must_use]
pub fn unmet_with(
    installed: &[InstallManifest],
    elsewhere: &dyn Fn(&str) -> bool,
    has_file: &dyn Fn(&Requirement) -> bool,
    explain: &dyn Fn(&InstallManifest, &Requirement) -> Explained
) -> Vec<Unmet> {
    let present = Present::of(installed);
    // Many packages need the same libraries.
    let mut files: BTreeMap<String, bool> = BTreeMap::new();
    let mut unmet = BTreeSet::new();
    for manifest in installed {
        let mut add = |needs: &str, problem: Problem| {
            unmet.insert(Unmet {
                package: crate::abi_check::manifest_name(manifest),
                registry: manifest.registry_handle.clone(),
                scope: manifest.scope,
                needs: needs.to_string(),
                problem
            });
        };
        let declared = manifest
            .dependencies_v2
            .iter()
            .flat_map(|dependencies| &dependencies.runtime);
        for entry in declared {
            let Ok(expr) = entry_expr(entry) else {
                continue;
            };
            if let Some(problem) =
                present.check(&expr, manifest.scope, elsewhere)
            {
                add(entry.strip_prefix("zoi:").unwrap_or(entry), problem);
            }
        }
        for need in manifest
            .detected_deps
            .iter()
            .flat_map(zoi_core::autodeps::DetectedDeps::requirements)
        {
            if present.provides(&need, manifest.scope) {
                continue;
            }
            let key = need.capabilities().join(" ");
            if *files.entry(key).or_insert_with(|| has_file(&need)) {
                continue;
            }
            let by = need.needed_by.clone();
            let problem = match explain(manifest, &need) {
                Explained::Fine => continue,
                Explained::Missing => Problem::Library(by),
                Explained::Private(owner) => Problem::Private(by, owner)
            };
            add(&need.describe(), problem);
        }
    }
    unmet.into_iter().collect()
}

/// What each of the packages `installed`, which are all there are, needs and
/// does not have on this system (see [`unmet_with`]). `elsewhere` are the
/// names of packages that this system provides, in lower case.
#[must_use]
pub fn unmet(
    installed: &[InstallManifest],
    elsewhere: &BTreeSet<String>
) -> Vec<Unmet> {
    // Those of packages that do not say what they provide.
    let shipped = std::cell::OnceCell::new();
    let has_file = |need: &Requirement| {
        let Some(cap) = Capability::parse(&need.key) else {
            return true;
        };
        // The system's own files are not those of another root.
        if zoi_core::sysroot::get_sysroot().is_none() {
            return crate::compat::has_capability(&cap, &need.symbol_versions);
        }
        let shipped: &HashSet<&str> = shipped.get_or_init(|| {
            installed
                .iter()
                .flat_map(|manifest| &manifest.installed_files)
                .filter_map(|file| file.rsplit('/').next())
                .collect()
        });
        shipped.contains(cap.name.as_str())
            || shipped.contains(format!("{}.pc", cap.name).as_str())
    };
    let handles = crate::pubgrub::registry_handles();
    let explain = |manifest: &InstallManifest, need: &Requirement| {
        let recipe = zoi_db::get_indexed_package(
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name
        );
        library_owner::explain(
            manifest,
            need,
            installed,
            recipe.ok().flatten().as_ref(),
            &library_owner::owners(&handles, need)
        )
    };
    unmet_with(
        installed,
        &|name| elsewhere.contains(name),
        &has_file,
        &explain
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installed package `name` at `version` in `scope`, which needs
    /// `deps`.
    fn package(
        name: &str,
        version: &str,
        scope: Scope,
        deps: &[&str]
    ) -> InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": version,
            "repo": "core",
            "repo_type": "official",
            "registry_handle": "r",
            "scope": scope,
            "reason": "Direct",
            "package_type": "package",
            "platform": "linux-amd64",
            "installed_files": [],
            "dependencies_v2": { "runtime": deps }
        }))
        .expect("manifest")
    }

    /// What `installed` lack, as `package: needs`, with the problems.
    fn found(installed: &[InstallManifest]) -> Vec<(String, Problem)> {
        let missing = |_: &InstallManifest, _: &Requirement| Explained::Missing;
        unmet_with(installed, &|name| name == "libc", &|_| false, &missing)
            .into_iter()
            .map(|u| (format!("{}: {}", u.package, u.needs), u.problem))
            .collect()
    }

    #[test]
    fn missing_and_unfit_dependencies_are_found() {
        let app = package(
            "app",
            "1",
            Scope::User,
            &[
                "zoi:@core/lib@>=2",
                "zoi:@core/gone",
                "zoi:@core/libc",
                "zoi:@core/tool:cli",
                "zoi:@core/editor",
                "(zoi:@core/gone or zoi:@core/lib)",
                "(zoi:@core/gone if zoi:@core/absent)",
                "native:gone"
            ]
        );
        let mut vim = package("vim", "9", Scope::User, &[]);
        vim.provides = Some(vec!["editor=9".to_string()]);
        let mut tool = package("tool", "1", Scope::System, &[]);
        tool.sub_package = Some("cli".to_string());
        // It moved to another repository since.
        tool.repo = "extra".to_string();
        let lib = package("lib", "1.0", Scope::System, &[]);
        assert_eq!(
            found(&[app, vim, tool, lib]),
            [
                ("@core/app: @core/gone".to_string(), Problem::Missing),
                (
                    "@core/app: @core/lib@>=2".to_string(),
                    Problem::Version("1.0".to_string())
                )
            ]
        );
    }

    /// The system's packages do not see what a user has.
    #[test]
    fn only_what_reaches_a_package_counts() {
        let lib = package("lib", "1", Scope::User, &[]);
        let system = package("app", "1", Scope::System, &["zoi:@core/lib"]);
        let user = package("mine", "1", Scope::User, &["zoi:@core/lib"]);
        assert_eq!(
            found(&[lib, system, user]),
            [("@core/app: @core/lib".to_string(), Problem::Missing)]
        );
    }

    #[test]
    fn a_library_nothing_provides_is_found() {
        let mut app = package("app", "1", Scope::System, &[]);
        app.detected_deps = Some(zoi_core::autodeps::DetectedDeps {
            provides: Vec::new(),
            requires: BTreeMap::from([
                ("so:libx.so.1(X_2)".to_string(), vec!["bin/app".to_string()]),
                ("so:liby.so.1".to_string(), vec!["bin/app".to_string()])
            ])
        });
        let mut lib = package("lib", "1", Scope::System, &[]);
        let provides = |of: &[&str]| {
            Some(zoi_core::autodeps::DetectedDeps {
                provides: of.iter().map(ToString::to_string).collect(),
                requires: BTreeMap::new()
            })
        };
        // The library is there, but too old.
        lib.detected_deps =
            provides(&["so:libx.so.1", "so:libx.so.1(X_1)", "so:liby.so.1"]);
        let installed = [app.clone(), lib.clone()];
        assert_eq!(
            found(&installed),
            [(
                "@core/app: libx.so.1".to_string(),
                Problem::Library(vec!["bin/app".to_string()])
            )]
        );
        // It is on the system, though no package says so.
        let missing = |_: &InstallManifest, _: &Requirement| Explained::Missing;
        let known = unmet_with(&installed, &|_| false, &|_| true, &missing);
        assert_eq!(known, []);
        // Nothing has it, and that is as it should be.
        let fine = |_: &InstallManifest, _: &Requirement| Explained::Fine;
        let known = unmet_with(&installed, &|_| false, &|_| false, &fine);
        assert_eq!(known, []);
        lib.detected_deps =
            provides(&["so:libx.so.1", "so:libx.so.1(X_2)", "so:liby.so.1"]);
        assert_eq!(found(&[app, lib]), []);
    }
}
