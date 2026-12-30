//! Which package has a library or pkg-config file that another was built
//! against, although it does not say that it provides it: a library in a
//! directory of its own, one without a soname, or one of a build from before
//! builds recorded what they provide.
//!
//! What a recipe declares then tells whether that is a mistake: a library of
//! an optional package is no gap, nor is one that the program that needs it
//! finds by itself.

use zoi_core::autodeps::{PKGCONFIG_PREFIX, Requirement, SO_PREFIX};
use zoi_core::types::{
    Dependencies, DependencyGroup, InstallManifest, Package
};
use zoi_db as db;
use zoi_resolver::resolve::{self, PackageRequest};

/// The packages of the registry `handle` that have what the capability `key`
/// (`so:libz.so`, `pkgconfig:zlib`) names, going by the `provides` of their
/// recipes and the published file lists, as far as those are loaded.
#[must_use]
pub fn unrecorded(handle: &str, key: &str) -> Vec<db::CapabilityProvider> {
    if let Some(file) = key.strip_prefix(SO_PREFIX) {
        let mut found = db::find_declared_library_providers(handle, file)
            .unwrap_or_default();
        found.extend(
            db::find_library_file_providers(handle, file).unwrap_or_default()
        );
        found
    } else if let Some(name) = key.strip_prefix(PKGCONFIG_PREFIX) {
        db::find_pkgconfig_file_providers(handle, name).unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// A runtime dependency a recipe declares.
struct Declared {
    /// The package.
    request: PackageRequest,
    /// Whether the package works without it.
    is_optional: bool
}

/// The Zoi packages the dependency `entries` name.
fn requests(entries: &[String]) -> impl Iterator<Item = PackageRequest> + '_ {
    entries
        .iter()
        .flat_map(|entry| zoi_deps::dependency_terms(entry))
        .filter_map(|term| {
            let dependency = zoi_deps::parse_dependency_string(&term).ok()?;
            (dependency.manager == "zoi")
                .then(|| resolve::parse_source_string(dependency.package).ok())
                .flatten()
        })
}

/// The runtime dependencies `dependencies` declares for the sub-package
/// `sub`, with the optional ones.
fn declared(dependencies: &Dependencies, sub: Option<&str>) -> Vec<Declared> {
    let Some(runtime) = &dependencies.runtime else {
        return Vec::new();
    };
    let of_sub = match runtime {
        DependencyGroup::Complex(all) => {
            sub.and_then(|sub| all.sub_packages.as_ref()?.get(sub))
        }
        DependencyGroup::Simple(_) => None
    };
    let mut out = Vec::new();
    for group in [Some(runtime), of_sub].into_iter().flatten() {
        let mut add = |entries: &[String], is_optional| {
            out.extend(requests(entries).map(|request| Declared {
                request,
                is_optional
            }));
        };
        add(group.required(), false);
        add(group.optional(), true);
        add(group.recommends(), true);
        for option in group.options() {
            add(&option.depends, true);
        }
    }
    out
}

/// Whether `request` asks for the (sub-)package `name`. Before a package is
/// split it has every part.
fn asks_for(request: &PackageRequest, name: &str, sub: Option<&str>) -> bool {
    request.name.eq_ignore_ascii_case(name)
        && request
            .sub_package
            .as_deref()
            .zip(sub)
            .is_none_or(|(asked, sub)| asked.eq_ignore_ascii_case(sub))
}

/// Why nothing installed says that it provides something a package needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Explained {
    /// It is missing.
    Missing,
    /// Nothing is wrong: it is of an optional package that is not installed,
    /// or a package the other depends on has it.
    Fine,
    /// This installed package, which the other does not depend on, has it in
    /// a directory of its own, where only its own programs look.
    Private(String)
}

/// Explains why nothing among `installed`, which are all there are, says that
/// it provides `need` of `manifest`. `recipe` is the recipe of `manifest`, if
/// it is known, and `owners` who has what is needed among the packages of
/// the registries (see [`owners`]).
#[must_use]
pub fn explain(
    manifest: &InstallManifest,
    need: &Requirement,
    installed: &[InstallManifest],
    recipe: Option<&Package>,
    owners: &[db::CapabilityProvider]
) -> Explained {
    let dependencies = recipe
        .and_then(|pkg| pkg.dependencies.as_ref())
        .map(|all| declared(all, manifest.sub_package.as_deref()))
        .unwrap_or_default();
    for owner in owners {
        let sub = owner.sub_package.as_deref();
        let is_there = installed.iter().any(|other| {
            other.name.eq_ignore_ascii_case(&owner.name)
                && (sub.is_none()
                    || other.sub_package.is_none()
                    || other.sub_package.as_deref() == sub)
        });
        // One that is there and yet does not have it is too old, and one
        // that is required and not there is missing.
        if !is_there
            && dependencies.iter().any(|dependency| {
                dependency.is_optional
                    && asks_for(&dependency.request, &owner.name, sub)
            })
        {
            return Explained::Fine;
        }
    }

    let Some(file) = need.key.strip_prefix(SO_PREFIX) else {
        return Explained::Missing;
    };
    // Whoever says that it has the library has another version of it.
    let is_recorded = installed.iter().any(|other| {
        other
            .detected_deps
            .iter()
            .flat_map(|detected| &detected.provides)
            .any(|provided| *provided == need.key)
    });
    if is_recorded {
        return Explained::Missing;
    }
    let required: Vec<PackageRequest> = manifest
        .dependencies_v2
        .iter()
        .flat_map(|all| requests(&all.runtime))
        .collect();
    let mut other_has_it = None;
    for other in installed {
        let has_it = crate::requirements::reach(other.scope)
            >= crate::requirements::reach(manifest.scope)
            && other
                .installed_files
                .iter()
                .any(|path| path.rsplit('/').next() == Some(file));
        if !has_it {
            continue;
        }
        let sub = other.sub_package.as_deref();
        let is_itself = other.name == manifest.name
            && other.repo == manifest.repo
            && other.registry_handle == manifest.registry_handle;
        if is_itself
            || required
                .iter()
                .any(|request| asks_for(request, &other.name, sub))
        {
            return Explained::Fine;
        }
        other_has_it
            .get_or_insert_with(|| crate::abi_check::manifest_name(other));
    }
    other_has_it.map_or(Explained::Missing, Explained::Private)
}

/// The packages of the registries `handles` that have what `need` asks for,
/// whether their builds recorded it or not.
#[must_use]
pub fn owners(
    handles: &[String],
    need: &Requirement
) -> Vec<db::CapabilityProvider> {
    handles
        .iter()
        .flat_map(|handle| {
            let mut found = db::find_capability_providers(handle, &need.key)
                .unwrap_or_default();
            found.extend(unrecorded(handle, &need.key));
            found
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::json;
    use zoi_core::autodeps::DetectedDeps;

    use super::*;

    /// The installed package `name` with `files`, which requires `deps`.
    fn installed(name: &str, files: &[&str], deps: &[&str]) -> InstallManifest {
        serde_json::from_value(json!({
            "name": name,
            "version": "1",
            "repo": "core",
            "repo_type": "official",
            "registry_handle": "r",
            "scope": "system",
            "reason": "Direct",
            "package_type": "package",
            "platform": "linux-amd64",
            "installed_files": files,
            "dependencies_v2": { "runtime": deps }
        }))
        .expect("manifest")
    }

    /// The need of the library `file`.
    fn need(file: &str) -> Requirement {
        Requirement {
            key: format!("so:{file}"),
            symbol_versions: BTreeSet::new(),
            constraints: Vec::new(),
            needed_by: vec!["bin/app".to_string()]
        }
    }

    /// The package `name` of a registry, which has the library.
    fn owner(name: &str) -> db::CapabilityProvider {
        db::CapabilityProvider {
            repo: "core".to_string(),
            name: name.to_string(),
            sub_package: None,
            version: None,
            capability_version: None,
            recorded: true,
            public: true
        }
    }

    /// As Python, whose module for Tk is built although Tk is optional.
    #[test]
    fn a_library_of_an_optional_package_is_no_gap() {
        let app = installed("app", &[], &[]);
        let dependencies = serde_json::from_value(json!({ "runtime": {
            "required": ["zoi:@core/libc"],
            "optional": ["zoi:@core/tk: the graphical parts"]
        }}))
        .expect("dependencies");
        let recipe = Package {
            dependencies: Some(dependencies),
            ..Package::default()
        };
        let explained = |all: &[InstallManifest], owners: &[_]| {
            explain(&app, &need("libtk.so"), all, Some(&recipe), owners)
        };
        let alone = [app.clone()];
        assert_eq!(explained(&alone, &[owner("tk")]), Explained::Fine);
        // Nobody says that the recipe knows of these.
        assert_eq!(explained(&alone, &[]), Explained::Missing);
        assert_eq!(explained(&alone, &[owner("other")]), Explained::Missing);
        assert_eq!(explained(&alone, &[owner("libc")]), Explained::Missing);
        // It is installed, and does not have the library any more.
        let with_tk = [app.clone(), installed("tk", &[], &[])];
        assert_eq!(explained(&with_tk, &[owner("tk")]), Explained::Missing);
    }

    /// As the modules of texinfo, which Perl loads into itself.
    #[test]
    fn a_library_in_a_directory_of_its_own_is_no_gap() {
        let app = installed("app", &[], &["zoi:@core/perl"]);
        let stranger = installed("stranger", &[], &[]);
        let mut perl = installed(
            "perl",
            &["${usrroot}/usr/lib/perl5/core_perl/CORE/libperl.so"],
            &[]
        );
        let explained =
            |of: &InstallManifest, perl: &InstallManifest, file: &str| {
                let all = [app.clone(), stranger.clone(), perl.clone()];
                explain(of, &need(file), &all, None, &[])
            };
        assert_eq!(explained(&app, &perl, "libperl.so"), Explained::Fine);
        assert_eq!(
            explained(&stranger, &perl, "libperl.so"),
            Explained::Private("@core/perl".to_string())
        );
        assert_eq!(explained(&app, &perl, "libper.so"), Explained::Missing);
        // It says what it provides, so that the need is for more.
        perl.detected_deps = Some(DetectedDeps {
            provides: vec!["so:libperl.so".to_string()],
            requires: BTreeMap::new()
        });
        assert_eq!(explained(&app, &perl, "libperl.so"), Explained::Missing);
    }
}
