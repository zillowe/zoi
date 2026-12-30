//! Decides what a removal takes along and in which order.
//!
//! Everything here looks only at what is installed: the dependencies each
//! install manifest records, and the dependent links in a package's store
//! directory. What a registry says a package needs does not matter.
//!
//! Dependent links are kept per package directory, which all sub-packages of
//! a split package share, so a link alone does not say which sub-package is
//! needed. The manifest of the dependent does, and is asked first.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use zoi_core::types::{InstallManifest, InstallReason};
use zoi_resolver::{local, moved, resolve};

use crate::protected::Protection;

/// Whether `a` and `b` are the same installed (sub-)package, whatever their
/// versions.
#[must_use]
pub fn same_package(a: &InstallManifest, b: &InstallManifest) -> bool {
    a.scope == b.scope
        && a.sub_package == b.sub_package
        && a.name.eq_ignore_ascii_case(&b.name)
        && a.repo.eq_ignore_ascii_case(&b.repo)
        && a.registry_handle.eq_ignore_ascii_case(&b.registry_handle)
}

/// Whether `request` names the package of `manifest`, whatever the version
/// and sub-package.
fn names_package(
    request: &resolve::PackageRequest,
    manifest: &InstallManifest
) -> bool {
    manifest.name.eq_ignore_ascii_case(&request.name)
        && request
            .repo
            .as_ref()
            .is_none_or(|repo| manifest.repo.eq_ignore_ascii_case(repo))
        && request.handle.as_ref().is_none_or(|handle| {
            manifest.registry_handle.eq_ignore_ascii_case(handle)
        })
}

/// Whether `request`, as `zoi install` or a `packages` list names a package,
/// asks for the installed (sub-)package `manifest`, whatever its version. A
/// split package named without a sub-package stands for its `main_subs`
/// (`main` when it lists none).
#[must_use]
pub fn asks_for(
    request: &resolve::PackageRequest,
    manifest: &InstallManifest
) -> bool {
    if !names_package(request, manifest) {
        return false;
    }
    match (&request.sub_package, &manifest.sub_package) {
        (None, Some(sub)) => {
            sub == "main" || crate::main_subs(manifest).contains(sub)
        }
        (asked, sub) => asked == sub
    }
}

/// The packages among `installed` that `request` asks for (see [`asks_for`]).
///
/// When there are none, it can be the name a package had before it was moved,
/// which lists keep until somebody changes them: then those that replaced it,
/// with all of their sub-packages, as the manifests do not say which one took
/// its place.
#[must_use]
pub fn asked_for<'a>(
    request: &resolve::PackageRequest,
    installed: impl Iterator<Item = &'a InstallManifest> + Clone
) -> Vec<&'a InstallManifest> {
    let own: Vec<_> =
        installed.clone().filter(|m| asks_for(request, m)).collect();
    if !own.is_empty() {
        return own;
    }
    installed
        .filter(|m| {
            let handle = request.handle.as_ref().unwrap_or(&m.registry_handle);
            m.replaces
                .iter()
                .flatten()
                .filter_map(|e| moved::PackageMatcher::parse(e).ok())
                .any(|old| {
                    old.names(
                        handle,
                        request.repo.as_deref(),
                        &request.name,
                        request.sub_package.as_deref()
                    )
                })
                && handle.eq_ignore_ascii_case(&m.registry_handle)
        })
        .collect()
}

/// Which installed packages need which others.
///
/// A package needs another of its scope when its manifest records it as a
/// dependency, or when a link in the other's store directory names it and
/// its manifest does not explain that link with a sibling sub-package. A
/// link to a package that is not installed names nothing and does not count.
/// One it only recommends does not keep the other from being removed, but is
/// not left over either.
#[derive(Debug)]
pub struct Installed {
    /// Every installed package.
    manifests: Vec<InstallManifest>,
    /// Their positions, by lower-case name.
    by_name: HashMap<String, Vec<usize>>,
    /// For each package, the packages that need or recommend it.
    dependents: Vec<BTreeSet<usize>>,
    /// Of these, those that only recommend it, as `(dependent, package)`.
    weak: BTreeSet<(usize, usize)>,
    /// Which packages the system cannot do without.
    protection: Protection
}

impl Installed {
    /// Reads who needs whom among `manifests`, all installed packages.
    ///
    /// # Errors
    ///
    /// Returns an error if a package's store directory cannot be read.
    pub fn new(manifests: Vec<InstallManifest>) -> anyhow::Result<Self> {
        Self::with_new_builds(manifests, 0)
    }

    /// As [`Installed::new`] for the state after an update: `rest` stays as
    /// it is installed, and `new` are the packages the update puts in place,
    /// with the dependencies their new builds have. An updated one keeps the
    /// version of its old build, whose recipe is in the store.
    ///
    /// # Errors
    ///
    /// Returns an error if a package's store directory cannot be read.
    pub fn after_update(
        rest: Vec<InstallManifest>,
        new: Vec<InstallManifest>
    ) -> anyhow::Result<Self> {
        let count = new.len();
        Self::with_new_builds(new.into_iter().chain(rest).collect(), count)
    }

    /// Reads who needs whom among `manifests`. The links in the store of the
    /// first `new` of them are from their old builds and do not count.
    ///
    /// # Errors
    ///
    /// Returns an error if a package's store directory cannot be read.
    fn with_new_builds(
        manifests: Vec<InstallManifest>,
        new: usize
    ) -> anyhow::Result<Self> {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, manifest) in manifests.iter().enumerate() {
            by_name
                .entry(manifest.name.to_lowercase())
                .or_default()
                .push(index);
        }
        // The installed packages of `scope` a request names, sub-packages
        // aside.
        let named = |request: &resolve::PackageRequest,
                     like: &InstallManifest| {
            by_name
                .get(&request.name.to_lowercase())
                .into_iter()
                .flatten()
                .copied()
                .filter(|&i| {
                    manifests.get(i).is_some_and(|m| {
                        m.scope == like.scope && names_package(request, m)
                    })
                })
                .collect::<Vec<usize>>()
        };
        let sub_of =
            |i: usize| manifests.get(i).and_then(|m| m.sub_package.as_ref());

        let mut dependents = vec![BTreeSet::new(); manifests.len()];
        // Every sub-package of what a manifest records, as `(dependent,
        // package)`: these links are explained.
        let mut explained = BTreeSet::new();
        let mut weak = BTreeSet::new();
        let mut strong = BTreeSet::new();
        for (index, manifest) in manifests.iter().enumerate() {
            for (request, is_weak) in
                manifest.installed_dependencies.iter().filter_map(|dep| {
                    let source = crate::zoi_dependency_source(dep)?;
                    let request = resolve::parse_source_string(source).ok()?;
                    Some((request, manifest.recommended.contains(dep)))
                })
            {
                let packages = named(&request, manifest);
                let exact = packages
                    .iter()
                    .any(|&p| sub_of(p) == request.sub_package.as_ref());
                for package in packages {
                    explained.insert((index, package));
                    // A package can have been split since the manifest was
                    // written, or not be updated to its split build yet.
                    let is_needed = if exact {
                        sub_of(package) == request.sub_package.as_ref()
                    } else if request.sub_package.is_some() {
                        // Or the sub-package has another name now.
                        sub_of(package).is_none()
                            || manifests
                                .get(package)
                                .is_some_and(|m| moved::was_named(m, &request))
                    } else {
                        manifests
                            .get(package)
                            .is_some_and(|m| asks_for(&request, m))
                    };
                    if package != index
                        && is_needed
                        && let Some(set) = dependents.get_mut(package)
                    {
                        set.insert(index);
                        if is_weak {
                            weak.insert((index, package));
                        } else {
                            strong.insert((index, package));
                        }
                    }
                }
            }
        }
        for (package, manifest) in manifests.iter().enumerate() {
            let package_dir = local::get_package_dir(
                manifest.scope,
                &manifest.registry_handle,
                &manifest.repo,
                &manifest.name
            )?;
            for id in local::get_dependents(&package_dir)? {
                let Ok(request) = resolve::parse_source_string(&id) else {
                    continue;
                };
                for dependent in named(&request, manifest) {
                    if dependent != package
                        && dependent >= new
                        && (request.sub_package.is_none()
                            || sub_of(dependent)
                                == request.sub_package.as_ref())
                        && !explained.contains(&(dependent, package))
                        && let Some(set) = dependents.get_mut(package)
                    {
                        set.insert(dependent);
                    }
                }
            }
        }
        Ok(Self {
            manifests,
            by_name,
            dependents,
            weak: weak.difference(&strong).copied().collect(),
            protection: Protection::load()
        })
    }

    /// Which packages the system cannot do without.
    #[must_use]
    pub fn protection(&self) -> &Protection {
        &self.protection
    }

    /// The position of the installed (sub-)package `manifest` is.
    fn position(&self, manifest: &InstallManifest) -> Option<usize> {
        self.by_name
            .get(&manifest.name.to_lowercase())?
            .iter()
            .copied()
            .find(|&index| {
                self.manifests
                    .get(index)
                    .is_some_and(|m| same_package(m, manifest))
            })
    }

    /// The positions of the installed packages among `manifests`.
    fn positions(&self, manifests: &[InstallManifest]) -> BTreeSet<usize> {
        manifests.iter().filter_map(|m| self.position(m)).collect()
    }

    /// The packages that need or recommend the one at `index` and are not in
    /// `removing`.
    fn remaining(
        &self,
        index: usize,
        removing: &BTreeSet<usize>
    ) -> impl Iterator<Item = usize> {
        self.dependents
            .get(index)
            .into_iter()
            .flatten()
            .copied()
            .filter(|dependent| !removing.contains(dependent))
    }

    /// Clones the packages at `positions`.
    fn at(&self, positions: &BTreeSet<usize>) -> Vec<InstallManifest> {
        positions
            .iter()
            .filter_map(|&i| self.manifests.get(i).cloned())
            .collect()
    }

    /// The installed packages, apart from those in `removing`, that need
    /// `package` and cannot stay without it.
    #[must_use]
    pub fn needed_by(
        &self,
        package: &InstallManifest,
        removing: &[InstallManifest]
    ) -> Vec<InstallManifest> {
        let Some(index) = self.position(package) else {
            return Vec::new();
        };
        let removing = self.positions(removing);
        self.at(&self
            .remaining(index, &removing)
            .filter(|&dependent| !self.weak.contains(&(dependent, index)))
            .collect())
    }

    /// The installed packages that recommend `package` but work without it.
    #[must_use]
    pub fn recommended_by(
        &self,
        package: &InstallManifest
    ) -> Vec<InstallManifest> {
        let Some(index) = self.position(package) else {
            return Vec::new();
        };
        self.at(&self
            .remaining(index, &BTreeSet::new())
            .filter(|&dependent| self.weak.contains(&(dependent, index)))
            .collect())
    }

    /// How many installed packages stay because `package` does: what it
    /// needs, what those need, and so on.
    #[must_use]
    pub fn count_held(&self, package: &InstallManifest) -> usize {
        let Some(index) = self.position(package) else {
            return 0;
        };
        let mut needs: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (needed, dependents) in self.dependents.iter().enumerate() {
            for &dependent in dependents {
                if !self.weak.contains(&(dependent, needed)) {
                    needs.entry(dependent).or_default().push(needed);
                }
            }
        }
        let mut held = BTreeSet::from([index]);
        let mut open = vec![index];
        while let Some(next) = open.pop() {
            for &needed in needs.get(&next).into_iter().flatten() {
                if held.insert(needed) {
                    open.push(needed);
                }
            }
        }
        held.len() - 1
    }

    /// Of `candidates`, those nothing outside `candidates` and `removing`
    /// needs. Packages that only need each other all go.
    fn unneeded_among(
        &self,
        mut candidates: BTreeSet<usize>,
        removing: &BTreeSet<usize>
    ) -> Vec<InstallManifest> {
        loop {
            let going: BTreeSet<usize> =
                candidates.union(removing).copied().collect();
            let before = candidates.len();
            candidates.retain(|&i| self.remaining(i, &going).next().is_none());
            if candidates.len() == before {
                return self.at(&candidates);
            }
        }
    }

    /// Whether the package at `index` was installed as a dependency and may
    /// go once nothing needs it. A protected one stays, and what it needs.
    fn is_dependency(&self, index: usize) -> bool {
        self.manifests.get(index).is_some_and(|m| {
            matches!(m.reason, InstallReason::Dependency { .. })
                && self.protection.why(m).is_none()
        })
    }

    /// The packages that were installed as dependencies and that nothing
    /// needs any more once `removing` is gone: the dependencies of
    /// `removing`, theirs, and so on. Packages the user installed are never
    /// among them.
    #[must_use]
    pub fn unneeded_without(
        &self,
        removing: &[InstallManifest]
    ) -> Vec<InstallManifest> {
        let removing = self.positions(removing);
        let reached = self.brought_by(&removing);
        self.unneeded_among(reached, &removing)
    }

    /// The packages that were installed as dependencies and that nothing
    /// needs any more once `updated` are replaced by their new builds, which
    /// makes `after` of these packages (see [`Installed::after_update`]):
    /// what [`Installed::unneeded_without`] is for a removal. An updated
    /// package that nothing needs any more can be among them.
    #[must_use]
    pub fn unneeded_after(
        &self,
        updated: &[InstallManifest],
        after: &Self
    ) -> Vec<InstallManifest> {
        let updated = self.positions(updated);
        let mut reached = self.brought_by(&updated);
        // Those of the updated packages that another one of them brought.
        let brought: Vec<usize> = updated
            .iter()
            .copied()
            .filter(|&package| {
                let needed_by = self.dependents.get(package);
                self.is_dependency(package)
                    && needed_by.is_some_and(|needed_by| {
                        needed_by.iter().any(|dependent| {
                            updated.contains(dependent)
                                || reached.contains(dependent)
                        })
                    })
            })
            .collect();
        reached.extend(brought);
        let reached = after.positions(&self.at(&reached));
        let unneeded = after.unneeded_among(reached, &BTreeSet::new());
        self.at(&self.positions(&unneeded))
    }

    /// The packages that were installed as dependencies of `removing`, as
    /// their dependencies, and so on.
    fn brought_by(&self, removing: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut reached = BTreeSet::new();
        let mut queue: Vec<usize> = removing.iter().copied().collect();
        while let Some(dependent) = queue.pop() {
            for (package, needed_by) in self.dependents.iter().enumerate() {
                if needed_by.contains(&dependent)
                    && self.is_dependency(package)
                    && !removing.contains(&package)
                    && reached.insert(package)
                {
                    queue.push(package);
                }
            }
        }
        reached
    }

    /// Every package that was installed as a dependency and that no package
    /// the user installed needs, directly or through others.
    #[must_use]
    pub fn unused(&self) -> Vec<InstallManifest> {
        let candidates = (0..self.manifests.len())
            .filter(|&i| self.is_dependency(i))
            .collect();
        self.unneeded_among(candidates, &BTreeSet::new())
    }

    /// Orders `packages` so that each is removed before what it needs: its
    /// hooks and scripts still find their dependencies. Otherwise the given
    /// order is kept, also between packages that need each other.
    #[must_use]
    pub fn removal_order(
        &self,
        packages: Vec<InstallManifest>
    ) -> Vec<InstallManifest> {
        let mut left: Vec<(Option<usize>, InstallManifest)> = packages
            .into_iter()
            .map(|m| (self.position(&m), m))
            .collect();
        let mut ordered = Vec::with_capacity(left.len());
        while !left.is_empty() {
            let next = left
                .iter()
                .position(|(index, _)| {
                    let needed_by =
                        index.and_then(|index| self.dependents.get(index));
                    !left.iter().any(|(other, _)| {
                        other.is_some_and(|other| {
                            needed_by.is_some_and(|set| set.contains(&other))
                        })
                    })
                })
                .unwrap_or(0);
            ordered.push(left.remove(next).1);
        }
        ordered
    }
}
