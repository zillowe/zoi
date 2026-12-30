//! Packages that were moved, renamed, merged or retired.
//!
//! - A recipe that supersedes another package declares it in `replaces`,
//!   optionally limited to the old package's versions: `replaces = {
//!   "@core/perl-error<=0.17031" }`. Versions in that range, under the old ID,
//!   are moved to the replacing package; the old ID can be reused for later
//!   versions. `sub_replaces` does the same for one sub-package: what it lists
//!   is moved to that sub-package instead of to the whole package. That can be
//!   a former sub-package of the package itself, which was renamed.
//! - A package retired without a successor is listed in `obsolete.yaml` at the
//!   root of its registry:
//!
//! ```yaml
//! obsolete:
//!   - package: "@core/foo<=1.2"
//!     reason: "Unmaintained upstream"
//!     date: "2026-12-01"
//! ```
//!
//! Version ranges use the dependency syntax (`<=1.2`, `@1.2`, `>=1, <2`);
//! comparing them with installed versions is left to the caller, which has
//! the version ordering Zoi resolves with.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Deserialize;
use walkdir::WalkDir;
use zoi_core::types;

use crate::resolve::{PackageRequest, parse_source_string};

/// A package (and optionally its versions) named by a `replaces` entry or an
/// `obsolete.yaml` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMatcher {
    /// Registry handle, when the entry names one (`#zoidberg@core/foo`).
    pub handle: Option<String>,
    /// Repository, such as `core` or the nested `core/perl`; `None` (a bare
    /// name) is any repository.
    pub repo: Option<String>,
    /// Package name.
    pub name: String,
    /// Sub-package; `None` covers the whole package.
    pub sub_package: Option<String>,
    /// Version requirement (`<=0.17031`); `None` covers every version.
    pub version_req: Option<String>
}

impl PackageMatcher {
    /// Parses `[#handle][@repo/]name[:sub][<op>version|@version]`.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry is not a package name.
    pub fn parse(entry: &str) -> Result<Self> {
        let dep = zoi_core::dependency::parse_dependency_string(
            entry.trim(),
            |manager| manager == "zoi"
        )?;
        let request = parse_source_string(dep.package)?;
        Ok(Self {
            handle: request.handle,
            repo: request.repo,
            name: request.name,
            sub_package: request.sub_package,
            version_req: dep.version_str
        })
    }

    /// Whether this names the package `repo`/`name` (and sub-package `sub`)
    /// from registry `handle`, whatever its version. A bare name matches
    /// any repository, and so does a request without one (`repo` `None`).
    #[must_use]
    pub fn names(
        &self,
        handle: &str,
        repo: Option<&str>,
        name: &str,
        sub: Option<&str>
    ) -> bool {
        self.name.eq_ignore_ascii_case(name)
            && self.repo.as_deref().is_none_or(|own| {
                repo.is_none_or(|r| own.eq_ignore_ascii_case(r))
            })
            && self
                .handle
                .as_deref()
                .is_none_or(|h| h.eq_ignore_ascii_case(handle))
            && self.sub_package.as_deref().is_none_or(|s| sub == Some(s))
    }

    /// The ID it names, as `@repo/name[:sub]` (or `name[:sub]`).
    #[must_use]
    pub fn id(&self) -> String {
        match &self.repo {
            Some(repo) => {
                package_id(repo, &self.name, self.sub_package.as_deref())
            }
            None => match &self.sub_package {
                Some(sub) => format!("{}:{sub}", self.name),
                None => self.name.clone()
            }
        }
    }
}

/// Whether two installed builds are of the same package, whichever of its
/// sub-packages they are.
fn same_package(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    a.name == b.name
        && a.repo == b.repo
        && a.registry_handle == b.registry_handle
}

/// Whether the installed package `new` replaces `old`: its `replaces` names it,
/// for whatever version. A sub-package replaces another one of its package only
/// where it names exactly that.
#[must_use]
pub fn is_replaced_by(
    old: &types::InstallManifest,
    new: &types::InstallManifest
) -> bool {
    let is_own = same_package(old, new);
    if is_own && old.sub_package == new.sub_package {
        return false;
    }
    new.replaces
        .iter()
        .flatten()
        .filter_map(|entry| PackageMatcher::parse(entry).ok())
        .filter(|matcher| !is_own || matcher.sub_package.is_some())
        .any(|matcher| {
            matcher.names(
                &old.registry_handle,
                Some(&old.repo),
                &old.name,
                old.sub_package.as_deref()
            )
        })
}

/// Gives sub-package `new` of `pkg` the name `old` again, which it had in an
/// earlier build.
pub(crate) fn restore_sub_name(pkg: &mut types::Package, new: &str, old: &str) {
    /// Moves what each map has for `new` to `old`.
    macro_rules! rename {
        ($($map:expr),+) => {
            $(if let Some(map) = &mut $map
                && let Some(value) = map.remove(new)
            {
                map.insert(old.to_string(), value);
            })+
        };
    }
    if let Some(replaces) = &mut pkg.sub_replaces {
        replaces.remove(new);
    }
    for subs in [&mut pkg.sub_packages, &mut pkg.main_subs] {
        for sub in subs.iter_mut().flatten().filter(|sub| *sub == new) {
            *sub = old.to_string();
        }
    }
    rename!(
        pkg.sub_scopes,
        pkg.sub_bins,
        pkg.sub_provides,
        pkg.sub_conflicts,
        pkg.sub_backup,
        pkg.sub_zoios,
        pkg.sub_protected,
        pkg.sub_compat
    );
    // What the newer build was found to need says nothing about this one.
    if let Some(detected) = &mut pkg.sub_detected_deps {
        detected.remove(new);
    }
    if let Some(types::DependencyGroup::Complex(runtime)) = pkg
        .dependencies
        .as_mut()
        .and_then(|dependencies| dependencies.runtime.as_mut())
    {
        rename!(runtime.sub_packages);
    }
}

/// Whether the sub-package `request` names is one that `manifest`, of the same
/// package, was called before.
#[must_use]
pub fn was_named(
    manifest: &types::InstallManifest,
    request: &PackageRequest
) -> bool {
    let sub = request.sub_package.as_deref();
    sub.is_some()
        && manifest.sub_package.as_deref() != sub
        && manifest
            .replaces
            .iter()
            .flatten()
            .filter_map(|entry| PackageMatcher::parse(entry).ok())
            .any(|matcher| {
                matcher.sub_package.as_deref() == sub
                    && matcher.names(
                        &manifest.registry_handle,
                        Some(&manifest.repo),
                        &manifest.name,
                        sub
                    )
            })
}

/// The packages among `installed` that replace `manifest`, or that it
/// replaces, as when an undo brought one back: with all of their
/// sub-packages, any of which can have what it had.
#[must_use]
pub fn counterparts(
    manifest: &types::InstallManifest,
    installed: &[types::InstallManifest]
) -> Vec<types::InstallManifest> {
    installed
        .iter()
        .filter(|other| {
            !(same_package(other, manifest)
                && other.sub_package == manifest.sub_package)
                && installed.iter().any(|it| {
                    same_package(it, other)
                        && (is_replaced_by(manifest, it)
                            || is_replaced_by(it, manifest))
                })
        })
        .cloned()
        .collect()
}

/// `@repo/name[:sub]`.
#[must_use]
pub fn package_id(repo: &str, name: &str, sub: Option<&str>) -> String {
    match sub {
        Some(sub) => format!("@{repo}/{name}:{sub}"),
        None => format!("@{repo}/{name}")
    }
}

/// One `replaces` or `sub_replaces` entry of a recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacesEntry {
    /// The old package (and versions) it names.
    pub matcher: PackageMatcher,
    /// The sub-package that takes its place, from `sub_replaces`; `None` for
    /// an entry of `replaces`.
    pub target_sub: Option<String>
}

impl ReplacesEntry {
    /// The sub-package that replaces sub-package `old_sub` of the old
    /// package: the one `sub_replaces` names, or else the one of the same
    /// name.
    #[must_use]
    pub fn new_sub<'a>(&'a self, old_sub: Option<&'a str>) -> Option<&'a str> {
        self.target_sub.as_deref().or(old_sub)
    }

    /// Whether this entry of `pkg` can move sub-package `sub` of `name` in
    /// `repo` to `pkg`. A package does not replace itself: a recipe may keep
    /// its old name's versions in `replaces` while reusing the name. Only a
    /// sub-package it does not have any more can be another one of it now.
    #[must_use]
    pub fn can_move(
        &self,
        pkg: &types::Package,
        repo: Option<&str>,
        name: &str,
        sub: Option<&str>
    ) -> bool {
        let is_own = pkg.name.eq_ignore_ascii_case(name)
            && repo.is_none_or(|r| pkg.repo.eq_ignore_ascii_case(r));
        let has =
            |sub: &str| pkg.sub_packages.iter().flatten().any(|own| own == sub);
        !is_own
            || (self.matcher.sub_package.is_some()
                && self.target_sub.as_deref().is_some_and(has)
                && sub.is_some_and(|sub| !has(sub)))
    }
}

/// The name that sub-package `sub` of `pkg`, from registry `handle`, has now
/// when it was renamed: `sub_replaces` names the old one, and the package has
/// no such sub-package any more.
#[must_use]
pub fn renamed_sub(
    pkg: &types::Package,
    handle: &str,
    sub: Option<&str>
) -> Option<String> {
    let sub = sub?;
    if pkg.sub_packages.iter().flatten().any(|own| own == sub) {
        return None;
    }
    let (repo, name) = (Some(pkg.repo.as_str()), pkg.name.as_str());
    replaces_entries(pkg)
        .into_iter()
        .find(|entry| {
            entry.can_move(pkg, repo, name, Some(sub))
                && entry.matcher.names(handle, repo, name, Some(sub))
        })
        .and_then(|entry| entry.target_sub)
}

/// The `sub_replaces` entries of `pkg`, then its `replaces` entries: the
/// first that names a package decides where it is moved. Entries that cannot
/// be parsed are skipped.
#[must_use]
pub fn replaces_entries(pkg: &types::Package) -> Vec<ReplacesEntry> {
    let mut subs: Vec<(&String, &Vec<String>)> =
        pkg.sub_replaces.iter().flatten().collect();
    subs.sort();
    subs.into_iter()
        .flat_map(|(sub, entries)| {
            entries.iter().map(move |e| (e, Some(sub.clone())))
        })
        .chain(pkg.replaces.iter().flatten().map(|e| (e, None)))
        .filter_map(|(entry, target_sub)| {
            Some(ReplacesEntry {
                matcher: PackageMatcher::parse(entry).ok()?,
                target_sub
            })
        })
        .collect()
}

/// A package that replaces another, found in a synced registry.
#[derive(Debug, Clone)]
pub struct Replacement {
    /// The replacing package.
    pub pkg: types::Package,
    /// Its recipe in the synced registry.
    pub recipe: PathBuf,
    /// The `replaces` or `sub_replaces` entry that names the old package.
    pub entry: ReplacesEntry
}

impl Replacement {
    /// The ID that replaces sub-package `old_sub` of the old package, as
    /// `@repo/name[:sub]`.
    #[must_use]
    pub fn new_id(&self, old_sub: Option<&str>) -> String {
        package_id(&self.pkg.repo, &self.pkg.name, self.entry.new_sub(old_sub))
    }
}

/// The recipes of the synced registry at `registry_dir` that declare
/// `replaces` or `sub_replaces`, from the packages its last sync indexed
/// (`<handle>.db` next to the registry). `None` when there is no such index,
/// or it holds no packages.
fn indexed_replacing_recipes(registry_dir: &Path) -> Option<Vec<PathBuf>> {
    let handle = registry_dir.file_name()?.to_str()?;
    let db_path = registry_dir.with_file_name(format!("{handle}.db"));
    let conn = crate::sqlite::open_to_read(&db_path).ok()?;
    let indexed: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM index_cache)", [], |row| {
            row.get(0)
        })
        .ok()?;
    if !indexed {
        return None;
    }
    // Covers `sub_replaces` too; both are left out of the JSON when unset.
    let mut stmt = conn
        .prepare(
            "SELECT path FROM index_cache WHERE package_json LIKE \
             '%replaces\":%' ORDER BY path"
        )
        .ok()?;
    let paths = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    Some(
        paths
            .into_iter()
            .filter_map(|path| {
                // The index may have been downloaded: it names files of its
                // registry only.
                zoi_core::utils::safe_join(registry_dir, Path::new(&path)).ok()
            })
            .collect()
    )
}

/// The recipes below `registry_dir` whose text mentions `replaces` (or
/// `sub_replaces`), found by reading each one.
fn mentioning_recipes(registry_dir: &Path) -> Vec<PathBuf> {
    WalkDir::new(registry_dir)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
        .filter_map(std::result::Result::ok)
        .filter(|e| {
            e.file_type().is_file()
                && e.file_name().to_string_lossy().ends_with(".pkg.lua")
        })
        .map(walkdir::DirEntry::into_path)
        .filter(|path| {
            std::fs::read_to_string(path)
                .is_ok_and(|text| text.contains("replaces"))
        })
        .collect()
}

/// Every recipe in the synced registry at `registry_dir` that declares
/// `replaces` or `sub_replaces`, with its entries (see
/// [`replaces_entries`]).
///
/// The index of the last sync tells which recipes do; without one, every
/// recipe is read.
#[must_use]
pub fn replacing_packages(
    registry_dir: &Path
) -> Vec<(types::Package, PathBuf, Vec<ReplacesEntry>)> {
    let recipes = indexed_replacing_recipes(registry_dir)
        .unwrap_or_else(|| mentioning_recipes(registry_dir));
    let mut found = Vec::new();
    for recipe in recipes {
        let Some(path) = recipe.to_str() else {
            continue;
        };
        let Ok(pkg) = zoi_lua::parser::parse_lua_package_for_index(path) else {
            continue;
        };
        let entries = replaces_entries(&pkg);
        if !entries.is_empty() {
            found.push((pkg, recipe, entries));
        }
    }
    found
}

/// The packages in the synced registry at `registry_dir` (handle `handle`)
/// that replace `repo`/`name` (sub-package `sub`), at any version.
#[must_use]
pub fn find_replacements(
    registry_dir: &Path,
    handle: &str,
    repo: Option<&str>,
    name: &str,
    sub: Option<&str>
) -> Vec<Replacement> {
    let mut out = Vec::new();
    for (pkg, recipe, entries) in replacing_packages(registry_dir) {
        if let Some(entry) = entries.into_iter().find(|e| {
            e.can_move(&pkg, repo, name, sub)
                && e.matcher.names(handle, repo, name, sub)
        }) {
            out.push(Replacement {
                pkg: pkg.clone(),
                recipe: recipe.clone(),
                entry
            });
        }
    }
    out
}

/// A package retired without a successor, from `obsolete.yaml`.
#[derive(Debug, Clone)]
pub struct Obsolete {
    /// The retired package (and versions).
    pub matcher: PackageMatcher,
    /// Why it was retired, shown to users.
    pub reason: String,
    /// When it was retired, if recorded.
    pub date: Option<String>
}

/// The `obsolete.yaml` document.
#[derive(Debug, Deserialize)]
struct ObsoleteFile {
    /// The retired packages.
    #[serde(default)]
    obsolete: Vec<ObsoleteEntry>
}

/// One entry of `obsolete.yaml`, as written.
#[derive(Debug, Deserialize)]
struct ObsoleteEntry {
    /// The package ID, with an optional version range.
    package: String,
    /// Why it was retired.
    reason: String,
    /// When it was retired.
    #[serde(default)]
    date: Option<String>
}

/// Parses an `obsolete.yaml` document.
///
/// # Errors
///
/// Returns an error if the YAML is invalid or an entry does not name a
/// package with its repository.
pub fn parse_obsolete(text: &str) -> Result<Vec<Obsolete>> {
    let file: ObsoleteFile = serde_yaml::from_str(text)?;
    file.obsolete
        .into_iter()
        .map(|e| {
            Ok(Obsolete {
                matcher: PackageMatcher::parse(&e.package)?,
                reason: e.reason,
                date: e.date
            })
        })
        .collect()
}

/// The entries of `obsolete.yaml` in the synced registry at `registry_dir`;
/// none when the registry has no such file.
///
/// # Errors
///
/// Returns an error if the file exists but cannot be read or parsed.
pub fn load_obsolete(registry_dir: &Path) -> Result<Vec<Obsolete>> {
    let path = registry_dir.join("obsolete.yaml");
    if !path.exists() {
        return Ok(Vec::new());
    }
    parse_obsolete(&std::fs::read_to_string(&path)?)
        .map_err(|e| anyhow!("Invalid {}: {e}", path.display()))
}

/// The `obsolete.yaml` entries in the synced registry at `registry_dir`
/// (handle `handle`) that name `repo`/`name` (sub-package `sub`), at any
/// version.
///
/// # Errors
///
/// Returns an error if `obsolete.yaml` cannot be read or parsed.
pub fn find_obsolete(
    registry_dir: &Path,
    handle: &str,
    repo: Option<&str>,
    name: &str,
    sub: Option<&str>
) -> Result<Vec<Obsolete>> {
    Ok(load_obsolete(registry_dir)?
        .into_iter()
        .filter(|o| o.matcher.names(handle, repo, name, sub))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_name_a_package_and_an_optional_version_range() {
        let m =
            PackageMatcher::parse("@core/perl-error<=0.17031").expect("parses");
        assert_eq!(m.repo.as_deref(), Some("core"));
        assert_eq!(m.name, "perl-error");
        assert_eq!(m.sub_package, None);
        assert_eq!(m.version_req.as_deref(), Some("<=0.17031"));
        assert!(m.names("zoidberg", Some("core"), "perl-error", None));
        assert!(m.names("zoidberg", None, "perl-error", Some("docs")));
        assert!(!m.names("zoidberg", Some("main"), "perl-error", None));

        let m = PackageMatcher::parse("#zoidberg@core/perl/error:docs")
            .expect("parses");
        assert_eq!(m.repo.as_deref(), Some("core/perl"));
        assert_eq!(m.name, "error");
        assert_eq!(m.handle.as_deref(), Some("zoidberg"));
        assert_eq!(m.version_req, None);
        assert!(m.names("zoidberg", Some("core/perl"), "error", Some("docs")));
        assert!(!m.names("zoidberg", Some("core/perl"), "error", None));
        assert!(!m.names("other", Some("core/perl"), "error", Some("docs")));
    }

    #[test]
    fn bare_names_match_any_repository() {
        let m = PackageMatcher::parse("legacy-tool").expect("parses");
        assert_eq!(m.repo, None);
        assert_eq!(m.id(), "legacy-tool");
        assert!(m.names("zoidberg", Some("main"), "legacy-tool", None));
        assert!(m.names("zoidberg", Some("core/x"), "legacy-tool", None));
        assert!(!m.names("zoidberg", Some("main"), "modern-tool", None));
    }

    #[test]
    fn obsolete_yaml_is_parsed() {
        let entries = parse_obsolete(
            "obsolete:\n  - package: \"@core/foo<=1.2\"\n    reason: \
             Unmaintained upstream\n    date: \"2026-12-01\"\n"
        )
        .expect("parses");
        assert_eq!(entries.len(), 1);
        let e = entries.first().expect("one entry");
        assert_eq!(e.matcher.id(), "@core/foo");
        assert_eq!(e.matcher.version_req.as_deref(), Some("<=1.2"));
        assert_eq!(e.reason, "Unmaintained upstream");
        assert_eq!(e.date.as_deref(), Some("2026-12-01"));
        assert!(parse_obsolete("obsolete: []\n").expect("parses").is_empty());
    }
}
