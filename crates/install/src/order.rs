//! Which packages of a transaction need not wait for their dependencies.
//!
//! A package that only puts new files in place does not use what it depends
//! on while it is installed: the packages of a transaction are all there when
//! it ends, or none of them is. So it can go first, and a deep dependency
//! tree is installed on all CPUs instead of one package after the other.
//!
//! A package waits for all of its dependencies, also theirs, when it
//!
//! - has hooks or a service, which use them, or
//! - replaces a build or another package: programs that run meanwhile find
//!   libraries that are as new as they are.
//!
//! And any package waits for a dependency that decides what the directories
//! of its files are: with a link in place of one (`/usr/sbin` to `bin`), or
//! with permissions or an owner that only count while it is created.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;

use zoi_core::types::{self, InstallManifest, MappedDir};

use crate::pipeline::Order;
use crate::resolver::InstallNode;

/// Where a package puts files outside the package store, by the paths its
/// archive names.
#[derive(Debug, Default)]
pub struct Layout {
    /// The directories its files and directories are in, up to the root, and
    /// those it brings.
    inside: HashSet<String>,
    /// The links it brings, and the directories that are not ordinary.
    decides: HashSet<String>
}

/// Whether the directory `dir` differs from one that is just created.
fn is_special(dir: &MappedDir) -> bool {
    let named = |name: &Option<String>| {
        name.as_ref().is_some_and(|name| name != "root")
    };
    dir.mode.is_some_and(|mode| mode & 0o7777 != 0o755)
        || named(&dir.owner)
        || named(&dir.group)
}

impl Layout {
    /// Adds what `scope` of a package installs.
    pub(crate) fn add(&mut self, scope: &types::ScopeMapping) {
        let is_outside = |path: &&str| !path.starts_with("${pkgstore}");
        for link in scope.symlinks.iter().map(|link| link.link.as_str()) {
            if is_outside(&link) {
                self.decides.insert(link.to_string());
                self.enter(link);
            }
        }
        for dir in scope.dirs.iter().filter(|dir| is_outside(&&*dir.path)) {
            if is_special(dir) {
                self.decides.insert(dir.path.clone());
            }
            self.inside.insert(dir.path.clone());
            self.enter(&dir.path);
        }
        for file in scope.files.iter().map(|file| file.dest.as_str()) {
            if is_outside(&file) {
                self.enter(file);
            }
        }
    }

    /// Adds the directories the entry at `path` is in.
    fn enter(&mut self, path: &str) {
        let mut path = path;
        while let Some((dir, _)) = path.rsplit_once('/') {
            if !self.inside.insert(dir.to_string()) {
                return;
            }
            path = dir;
        }
    }
}

/// Whether installing `node` uses nothing of what it depends on, with
/// `installed` in place now.
#[must_use]
pub fn only_adds_files<'a>(
    node: &InstallNode,
    installed: impl IntoIterator<Item = &'a InstallManifest>
) -> bool {
    let pkg = &node.pkg;
    pkg.package_type == types::PackageType::Package
        && pkg.hooks.is_none()
        && pkg.service.is_none()
        && !pkg.install_private
        && zoi_resolver::moved::replaces_entries(pkg).is_empty()
        // Its files are root's to place: a helper does it, one by one.
        && !zoi_core::utils::system_scope_needs_escalation(pkg.scope)
        && !installed.into_iter().any(|manifest| {
            manifest.scope == pkg.scope
                && manifest.name.eq_ignore_ascii_case(&pkg.name)
        })
}

/// What the packages in `order` have to be installed after when those in
/// `free` (see [`only_adds_files`]) do not wait for all they depend on.
/// `layouts` are the files of all of them; one that is not there waits.
#[must_use]
pub fn relaxed<S: BuildHasher>(
    order: &Order,
    free: &BTreeSet<String>,
    layouts: &HashMap<String, Layout, S>
) -> Order {
    let is_free = |id: &str| free.contains(id) && layouts.contains_key(id);
    let mut deciding: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, layout) in layouts {
        for path in &layout.decides {
            deciding.entry(path).or_default().push(id);
        }
    }
    let mut relaxed = Order::new();
    for (id, dependencies) in order {
        if !dependencies.iter().any(|dep| is_free(dep)) && !is_free(id) {
            continue;
        }
        // Those that decide about its directories.
        let above: HashSet<&str> = layouts
            .get(id)
            .filter(|_| is_free(id))
            .into_iter()
            .flat_map(|layout| &layout.inside)
            .filter_map(|dir| deciding.get(dir.as_str()))
            .flatten()
            .copied()
            .filter(|other| *other != id)
            .collect();
        if is_free(id) && above.is_empty() {
            relaxed.insert(id.clone(), BTreeSet::new());
            continue;
        }
        // It cannot rely on a free dependency having waited for its own.
        let mut after = BTreeSet::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut open: Vec<&str> =
            dependencies.iter().map(String::as_str).collect();
        while let Some(dep) = open.pop() {
            if !seen.insert(dep) {
                continue;
            }
            if !is_free(id) || above.contains(dep) {
                after.insert(dep.to_string());
            }
            if is_free(id) || is_free(dep) {
                open.extend(
                    order.get(dep).into_iter().flatten().map(String::as_str)
                );
            }
        }
        relaxed.insert(id.clone(), after);
    }
    relaxed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout with `files`, `links` and `dirs` (each with its mode).
    fn layout(files: &[&str], links: &[&str], dirs: &[(&str, u32)]) -> Layout {
        let mut layout = Layout::default();
        layout.add(&types::ScopeMapping {
            files: files
                .iter()
                .map(|dest| types::MappedFile {
                    dest: (*dest).to_string(),
                    hash: String::new(),
                    mode: 0o644,
                    mtime: None,
                    owner: None,
                    group: None,
                    capabilities: None
                })
                .collect(),
            symlinks: links
                .iter()
                .map(|link| types::MappedSymlink {
                    link: (*link).to_string(),
                    target: "bin".to_string()
                })
                .collect(),
            dirs: dirs
                .iter()
                .map(|(path, mode)| MappedDir {
                    path: (*path).to_string(),
                    mode: Some(*mode),
                    owner: Some("root".to_string()),
                    group: None
                })
                .collect()
        });
        layout
    }

    /// `ids` as a set.
    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn packages_that_only_add_files_do_not_wait() {
        let order = Order::from([
            ("app".to_string(), set(&["lib"])),
            ("lib".to_string(), set(&["base"])),
            ("base".to_string(), set(&[])),
            ("server".to_string(), set(&["app"])),
            ("other".to_string(), set(&["server"]))
        ]);
        let layouts: HashMap<String, Layout> = order
            .keys()
            .map(|id| (id.clone(), layout(&["${usrroot}/usr/bin/x"], &[], &[])))
            .collect();
        let free = set(&["app", "lib", "base"]);
        let relaxed = relaxed(&order, &free, &layouts);
        for id in ["app", "lib", "base"] {
            assert_eq!(relaxed.get(id), Some(&set(&[])), "{id}");
        }
        // Its hooks may use what the program needs.
        assert_eq!(relaxed.get("server"), Some(&set(&["app", "lib", "base"])));
        // As before.
        assert_eq!(relaxed.get("other"), None);
    }

    #[test]
    fn directories_are_there_before_what_is_in_them() {
        let order = Order::from([
            ("daemon".to_string(), set(&["lib"])),
            ("tool".to_string(), set(&["lib"])),
            ("spool".to_string(), set(&["lib"])),
            ("lib".to_string(), set(&["filesystem"])),
            ("filesystem".to_string(), set(&[]))
        ]);
        let layouts = HashMap::from([
            (
                "daemon".to_string(),
                layout(&["${usrroot}/usr/sbin/daemon"], &[], &[])
            ),
            (
                "tool".to_string(),
                layout(&["${usrroot}/usr/bin/tool"], &[], &[])
            ),
            (
                "spool".to_string(),
                layout(&[], &[], &[("${usrroot}/var/spool/mail/x", 0o755)])
            ),
            (
                "lib".to_string(),
                layout(
                    &["${usrroot}/usr/lib/libx.so.1"],
                    &["${usrroot}/usr/lib/libx.so"],
                    &[]
                )
            ),
            (
                "filesystem".to_string(),
                layout(
                    &[],
                    &["${usrroot}/usr/sbin"],
                    &[
                        ("${usrroot}/usr/bin", 0o755),
                        ("${usrroot}/var/spool/mail", 0o1777)
                    ]
                )
            )
        ]);
        let free = order.keys().cloned().collect();
        let relaxed = relaxed(&order, &free, &layouts);
        let after = |id: &str| relaxed.get(id).cloned().unwrap_or_default();
        assert_eq!(after("daemon"), set(&["filesystem"]));
        assert_eq!(after("spool"), set(&["filesystem"]));
        assert_eq!(after("tool"), set(&[]));
        assert_eq!(after("lib"), set(&[]));
    }
}
