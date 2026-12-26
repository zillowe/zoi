//! `zoi man`: a package's manual pages, or a manual page by name.
//!
//! The argument is a package (`7zip`, `@core/acl`) or a page (`ls`,
//! `ls.1`, `getfacl`). Installed pages are read from the package's files
//! (decompressing `.gz` and `.zst` pages) and shown with the system's `man`
//! viewer. Pages of packages that are not installed come from the
//! registry, as on the website's man page viewer: the registry's
//! `man-index.json` (synced with it) says which package ships a page, and
//! each published archive has its pages next to it, rendered by the
//! registry's CI (`<archive>.zpa.man.json.gz`).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::{fs, io};

use anyhow::{Result, anyhow};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::pkg::types::{self};
use crate::pkg::{db, local, resolve};

/// File name of a registry's manual page index.
const MAN_INDEX_FILE: &str = "man-index.json";

/// Suffix of the rendered pages published next to an archive.
const RENDERED_SUFFIX: &str = ".man.json.gz";

/// How a page is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// Opened in a viewer.
    Viewer,
    /// Its source, printed.
    Source,
    /// Laid out as plain text, printed.
    Text
}

/// Shows a manual page.
///
/// `term` is a package or a page name. For a package, `page` picks one of
/// its pages (default: `<name>.1`); for a page name, `page` may name a
/// section (`--page ls.1`). With `upstream`, installed pages are skipped
/// and the registry's are shown.
///
/// # Errors
///
/// Returns an error if neither a package nor a page matches `term`, if the
/// package has no manual pages, or if the viewer fails.
pub fn run(
    term: &str,
    upstream: bool,
    form: Form,
    page: Option<&str>
) -> Result<()> {
    let indexes = load_indexes();

    // A page name with its section (`zoi.1`), else a package.
    if split_page(term).is_some() {
        let (chosen, owners) = find_page(&indexes, term)
            .ok_or_else(|| anyhow!("No manual page named '{term}'."))?;
        if !upstream
            && let Some((name, content)) = installed_page(&owners, &chosen)
        {
            return show_roff(&name, &content, form);
        }
        return show_published(&chosen, &owners, form);
    }

    // The published file lists, which may have to be downloaded, are only
    // searched for a name the synced page indexes do not settle.
    let package = local_package(term).or_else(|| {
        let is_page = !pages_named(&indexes, term).is_empty()
            && !index_has_package(&indexes, term);
        if is_page {
            None
        } else {
            published_package(term)
        }
    });
    let Some((pkg, handle)) = package else {
        // A page's name without its section: its only page, or the
        // sections to choose from.
        let pages = pages_named(&indexes, term);
        return match pages.as_slice() {
            [] => Err(anyhow!("No package or manual page named '{term}'.")),
            [only] => {
                let (chosen, owners) = find_page(&indexes, only)
                    .ok_or_else(|| anyhow!("No manual page named '{only}'."))?;
                if !upstream
                    && let Some((name, content)) =
                        installed_page(&owners, &chosen)
                {
                    return show_roff(&name, &content, form);
                }
                show_published(&chosen, &owners, form)
            }
            several => Err(anyhow!(
                "'{term}' is a page in several sections: {}. Give the section \
                 in the name, as in `zoi man {}`.",
                several.join(", "),
                several.first().map_or(term, String::as_str)
            ))
        };
    };
    {
        if !upstream {
            let pages = gather_manual_pages(&pkg, handle.as_deref(), false)?;
            if !pages.is_empty() {
                let (name, content) = select_page(&pages, &pkg.name, page)?;
                return show_roff(name, content, form);
            }
        }
        let available = package_pages(&indexes, &pkg, handle.as_deref());
        if available.is_empty() {
            return Err(anyhow!(
                "Package '{}' has no manual pages{}.",
                pkg.name,
                if upstream { " in its registry" } else { "" }
            ));
        }
        let names: Vec<String> =
            available.iter().map(|(_, page)| page.clone()).collect();
        let chosen = choose_page(&names, &pkg.name, page)?;
        let owners: Vec<Owner> = available
            .into_iter()
            .filter(|(_, p)| *p == chosen)
            .map(|(owner, _)| owner)
            .collect();
        show_published(&chosen, &owners, form)
    }
}

/// The package named `term`, with its registry (see [`local_package`] and
/// [`published_package`]).
fn resolve_package(term: &str) -> Option<(types::Package, Option<String>)> {
    local_package(term).or_else(|| published_package(term))
}

/// The package named `term`, with its registry: from its recipe, else the
/// installed one.
fn local_package(term: &str) -> Option<(types::Package, Option<String>)> {
    if let Ok((pkg, _, _, _, handle, _, _)) =
        resolve::resolve_package_and_version(term, None, true, false)
    {
        return Some((pkg, handle));
    }
    installed_package(term)
}

/// The package named exactly `term` in a registry's index, with its
/// registry.
fn published_package(term: &str) -> Option<(types::Package, Option<String>)> {
    let config = crate::pkg::config::read_config().ok()?;
    let handles = registry_handles(&config);
    crate::pkg::sync::index::search_file_lists(&handles, false, |handle| {
        db::find_provides(handle, term)
            .unwrap_or_default()
            .into_iter()
            .find(|(pkg, _)| pkg.name == term)
            .map(|(pkg, _)| (pkg, Some(handle.to_string())))
            .into_iter()
            .collect()
    })
    .results
    .into_iter()
    .next()
}

/// Whether a page index has a package named `name`.
fn index_has_package(indexes: &[(String, ManIndex)], name: &str) -> bool {
    indexes.iter().any(|(_, index)| {
        index
            .packages
            .keys()
            .any(|id| split_id(id).is_some_and(|(_, n)| n == name))
    })
}

/// The installed package `term` names, for one installed from a local
/// recipe or archive that no registry knows: from the definition the store
/// keeps, else from its install manifest.
fn installed_package(term: &str) -> Option<(types::Package, Option<String>)> {
    let (manifest, path) = crate::cmd::show::installed_definition(term, None)
        .or_else(|| {
        let request = resolve::parse_source_string(term).ok()?;
        let manifest = local::get_installed_packages()
            .ok()?
            .into_iter()
            .find(|m| m.name == request.name)?;
        Some((manifest, std::path::PathBuf::new()))
    })?;
    let mut pkg = path
        .to_str()
        .filter(|p| !p.is_empty())
        .and_then(|p| {
            crate::pkg::lua::parser::parse_lua_package(p, None, None, true).ok()
        })
        .unwrap_or_else(|| types::Package {
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            version: Some(manifest.version.clone()),
            ..Default::default()
        });
    pkg.repo.clone_from(&manifest.repo);
    Some((pkg, Some(manifest.registry_handle)))
}

/// The pages named `stem` in any section (`iwctl` -> `iwctl.1`), commands
/// first.
fn pages_named(indexes: &[(String, ManIndex)], stem: &str) -> Vec<String> {
    let mut pages: Vec<String> = indexes
        .iter()
        .flat_map(|(_, index)| index.packages.values())
        .flat_map(|entry| entry.subs.values().flatten())
        .filter(|page| split_page(page).is_some_and(|(s, _)| s == stem))
        .cloned()
        .collect();
    pages.sort_by_key(|p| {
        (
            split_page(p).map_or(usize::MAX, |(_, s)| section_rank(s)),
            p.clone()
        )
    });
    pages.dedup();
    pages
}

/// Lists a package's manual pages: the ones its registry publishes and the
/// installed ones, marked. `raw` prints only the page names, one per line.
/// With `upstream`, installed pages are not looked at.
///
/// # Errors
///
/// Returns an error if no package matches `term`, or if it has no pages.
pub fn list(term: &str, upstream: bool, raw: bool) -> Result<()> {
    let indexes = load_indexes();
    let (pkg, handle) = resolve_package(term)
        .ok_or_else(|| anyhow!("No package named '{term}'."))?;
    let installed: BTreeMap<String, String> = if upstream {
        BTreeMap::new()
    } else {
        gather_manual_pages(&pkg, handle.as_deref(), false)?
    };

    // Page -> the sub-packages shipping it.
    let mut pages: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (owner, page) in package_pages(&indexes, &pkg, handle.as_deref()) {
        let subs = pages.entry(page).or_default();
        if !owner.sub.is_empty() && !subs.contains(&owner.sub) {
            subs.push(owner.sub);
        }
    }
    for name in installed.keys() {
        pages
            .entry(strip_page_suffix(name).to_string())
            .or_default();
    }
    if pages.is_empty() {
        return Err(anyhow!("Package '{}' has no manual pages.", pkg.name));
    }

    let mut sorted: Vec<(&String, &Vec<String>)> = pages.iter().collect();
    sorted.sort_by_key(|(page, _)| {
        (
            split_page(page).map_or(usize::MAX, |(_, s)| section_rank(s)),
            (*page).clone()
        )
    });
    let mut out = String::new();
    if raw {
        for (page, _) in &sorted {
            let _ = writeln!(out, "{page}");
        }
        return write_stdout_lossless(&out);
    }

    let width = sorted.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
    let _ = writeln!(
        out,
        "Manual pages of @{}/{} ({}):",
        pkg.repo,
        pkg.name,
        sorted.len()
    );
    for (page, subs) in &sorted {
        let mut notes = Vec::new();
        if !subs.is_empty() {
            notes.push(format!("in {}", subs.join(", ")));
        }
        if installed
            .keys()
            .any(|k| strip_page_suffix(k) == page.as_str())
        {
            notes.push("installed".to_string());
        }
        let line = format!("  {page:<width$}  {}", notes.join(", "));
        let _ = writeln!(out, "{}", line.trim_end());
    }
    let _ = writeln!(out, "\nShow one with: zoi man {term} --page <page>");
    write_stdout_lossless(&out)
}

/// Picks which manual page to display.
///
/// An explicit `--page` value matches a page file name exactly
/// (e.g. `zbsdiff.3`). Without it, the `<package>.1` page is preferred;
/// a lone page is used directly regardless of its name.
///
/// # Errors
///
/// Returns an error if the requested page does not exist, or if no page
/// can be chosen by default. The error lists the available pages.
pub fn select_page<'a>(
    pages: &'a BTreeMap<String, String>,
    pkg_name: &str,
    requested: Option<&str>
) -> Result<(&'a String, &'a String)> {
    let available = || {
        let mut names: Vec<&str> = pages.keys().map(String::as_str).collect();
        names.sort_unstable();
        names.join(", ")
    };

    if let Some(want) = requested {
        if let Some((key, content)) =
            pages.iter().find(|(key, _)| page_key_matches(key, want))
        {
            return Ok((key, content));
        }
        return Err(anyhow!(
            "Package '{pkg_name}' has no manual page '{want}'. Available: {}",
            available()
        ));
    }

    let default = format!("{pkg_name}.1");
    if let Some((key, content)) = pages
        .iter()
        .find(|(key, _)| page_key_matches(key, &default))
    {
        return Ok((key, content));
    }

    if let Some((key, content)) = pages.iter().next() {
        return Ok((key, content));
    }

    Err(anyhow!(
        "Package '{pkg_name}' has no '{default}' page. Pick one with --page. \
         Available: {}",
        available()
    ))
}

/// Checks whether a stored page key refers to the requested page name.
///
/// Older page keys may carry a `[sub:Scope]` suffix, so both the full key
/// and the suffix-stripped form are accepted.
fn page_key_matches(key: &str, want: &str) -> bool {
    key == want || strip_page_suffix(key) == want
}

/// Removes a trailing `[sub:Scope]` display suffix from a page key.
fn strip_page_suffix(key: &str) -> &str {
    if let Some(idx) = key.find('[') {
        key[..idx].trim_end()
    } else {
        key
    }
}

/// Resolves a package and optional registry handle for a given search term.
///
/// # Errors
///
/// Returns an error if:
/// - The package or binary cannot be found.
/// - The project configuration cannot be read.
pub fn resolve_package_for_man(
    term: &str
) -> Result<(types::Package, Option<String>)> {
    if let Ok((pkg, _, _, _, registry_handle, _, _)) =
        resolve::resolve_package_and_version(term, None, true, false)
    {
        return Ok((pkg, registry_handle));
    }

    let config = crate::pkg::config::read_config()?;
    let handles = registry_handles(&config);
    crate::pkg::sync::index::search_file_lists(&handles, false, |handle| {
        db::find_provides(handle, term)
            .unwrap_or_default()
            .into_iter()
            .next()
            .map(|(pkg, _)| (pkg, Some(handle.to_string())))
            .into_iter()
            .collect()
    })
    .results
    .into_iter()
    .next()
    .ok_or_else(|| anyhow!("Could not find package or binary named '{term}'."))
}

/// Gathers a package's installed manual pages: the ones its installation
/// lists (`/usr/share/man/man<n>/...` for system packages,
/// `<store>/man/man<n>/...` for others) and pages kept in its store
/// directory (`man.md`, `man.txt`, `share/man`). Compressed pages are
/// decompressed.
///
/// Pages are returned as `file name -> raw content`, so they stay pipeable
/// into `man`. With `upstream` nothing installed is looked at and the map
/// is empty: the registry's pages are fetched by [`run`].
///
/// # Errors
///
/// Returns an error if a store directory cannot be read.
pub fn gather_manual_pages(
    pkg: &types::Package,
    registry_handle: Option<&str>,
    upstream: bool
) -> Result<BTreeMap<String, String>> {
    let mut pages = BTreeMap::new();
    if upstream {
        return Ok(pages);
    }

    for manifest in local::get_installed_packages().unwrap_or_default() {
        if manifest.name != pkg.name || manifest.repo != pkg.repo {
            continue;
        }
        pages.extend(manifest_pages(&manifest, None));
    }

    let handle = registry_handle.unwrap_or("local");
    for scope in [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ] {
        if let Ok(package_dir) =
            local::get_package_dir(scope, handle, &pkg.repo, &pkg.name)
        {
            let latest_dir = package_dir.join("latest");
            if latest_dir.exists() {
                for (name, content) in find_local_man_pages(&latest_dir)? {
                    pages.entry(name).or_insert(content);
                }
            }
        }
    }
    Ok(pages)
}

/// The manual pages an installed (sub-)package's files include, by page
/// name (`ls.1`); only `only` when given.
fn manifest_pages(
    manifest: &types::InstallManifest,
    only: Option<&str>
) -> BTreeMap<String, String> {
    let mut pages = BTreeMap::new();
    let Ok(version_dir) = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    ) else {
        return pages;
    };
    for file in &manifest.installed_files {
        if !file.contains("/man/man") {
            continue;
        }
        let Some(name) = Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .map(page_name)
        else {
            continue;
        };
        if only.is_some_and(|want| want != name) {
            continue;
        }
        let Ok(path) = crate::pkg::utils::expand_placeholders(
            file,
            &version_dir,
            manifest.scope
        ) else {
            continue;
        };
        if let Some(content) = read_page(Path::new(&path)) {
            pages.insert(name.to_string(), content);
        }
    }
    pages
}

/// A page file's name without its compression suffix
/// (`ls.1.gz` -> `ls.1`).
fn page_name(file_name: &str) -> &str {
    [".gz", ".zst", ".bz2", ".xz"]
        .iter()
        .find_map(|ext| file_name.strip_suffix(ext))
        .unwrap_or(file_name)
}

/// Reads a page file, decompressing gzip and zstd pages. `None` when it
/// cannot be read or is compressed some other way.
fn read_page(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let text = match bytes.as_slice() {
        [0x1f, 0x8b, ..] => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(bytes.as_slice())
                .read_to_end(&mut out)
                .ok()?;
            out
        }
        [0x28, 0xb5, 0x2f, 0xfd, ..] => {
            zstd::stream::decode_all(bytes.as_slice()).ok()?
        }
        // bzip2 and xz.
        [b'B', b'Z', b'h', ..] | [0xfd, b'7', b'z', b'X', b'Z', ..] => {
            return None;
        }
        _ => bytes
    };
    Some(String::from_utf8_lossy(&text).into_owned())
}

/// Finds manual pages kept in a package's store directory.
fn find_local_man_pages(latest_dir: &Path) -> Result<BTreeMap<String, String>> {
    let mut pages = BTreeMap::new();

    for doc in ["man.md", "man.txt"] {
        if let Some(content) = read_page(&latest_dir.join(doc)) {
            pages.insert("main".to_string(), content);
            return Ok(pages);
        }
    }

    let search_dirs =
        [latest_dir.join("share").join("man"), latest_dir.join("man")];
    for dir in search_dirs {
        if !dir.exists() {
            continue;
        }
        for entry in WalkDir::new(&dir) {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy();
            if let Some(content) = read_page(entry.path()) {
                pages.insert(page_name(&file_name).to_string(), content);
            }
        }
    }
    Ok(pages)
}

/// A registry's `man-index.json`: the pages each package's published
/// archives ship.
#[derive(Debug, Default, Deserialize)]
struct ManIndex {
    /// Packages by id (`@core/acl`).
    #[serde(default)]
    packages: BTreeMap<String, IndexEntry>
}

/// One package in a [`ManIndex`].
#[derive(Debug, Default, Deserialize)]
struct IndexEntry {
    /// Pages by sub-package; `""` for a package without sub-packages.
    #[serde(default)]
    subs: BTreeMap<String, Vec<String>>
}

/// A published archive that ships a page.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    /// The registry's handle.
    handle: String,
    /// The package's repo.
    repo: String,
    /// The package's name.
    name: String,
    /// The sub-package, or `""`.
    sub: String
}

/// The handles of the configured registries, the default one first.
fn registry_handles(config: &types::Config) -> Vec<String> {
    config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|r| r.handle.clone())
        .collect()
}

/// The man page indexes of the synced registries, by handle. Registries
/// without one are left out.
fn load_indexes() -> Vec<(String, ManIndex)> {
    let Ok(config) = crate::pkg::config::read_config() else {
        return Vec::new();
    };
    registry_handles(&config)
        .into_iter()
        .filter_map(|handle| {
            let dir = resolve::registry_dir(&handle).ok()?;
            let text = fs::read_to_string(dir.join(MAN_INDEX_FILE)).ok()?;
            let index = serde_json::from_str(&text).ok()?;
            Some((handle, index))
        })
        .collect()
}

/// Splits a package id (`@core/acl`, `@zillowe/tools/x`) into its repo and
/// name.
fn split_id(id: &str) -> Option<(String, String)> {
    let (repo, name) = id.trim_start_matches('@').rsplit_once('/')?;
    Some((repo.to_string(), name.to_string()))
}

/// Every page a package's archives ship, with the archive shipping it:
/// only its sub-package's pages when `pkg` names one.
fn package_pages(
    indexes: &[(String, ManIndex)],
    pkg: &types::Package,
    handle: Option<&str>
) -> Vec<(Owner, String)> {
    let id = format!("@{}/{}", pkg.repo, pkg.name);
    let mut pages = Vec::new();
    for (index_handle, index) in indexes {
        if handle.is_some_and(|h| h != index_handle) {
            continue;
        }
        let Some(entry) = index.packages.get(&id) else {
            continue;
        };
        for (sub, list) in &entry.subs {
            if pkg.sub_package.as_ref().is_some_and(|want| want != sub) {
                continue;
            }
            for page in list {
                pages.push((
                    Owner {
                        handle: index_handle.clone(),
                        repo: pkg.repo.clone(),
                        name: pkg.name.clone(),
                        sub: sub.clone()
                    },
                    page.clone()
                ));
            }
        }
    }
    pages
}

/// A page's stem and section: `ls.1` -> (`ls`, `1`). `None` for a name
/// without a section.
fn split_page(page: &str) -> Option<(&str, &str)> {
    page.rsplit_once('.').filter(|(stem, section)| {
        !stem.is_empty()
            && section.chars().next().is_some_and(|c| c.is_ascii_digit())
    })
}

/// How early a section is preferred when a page name has none: commands
/// first, as `man` does.
fn section_rank(section: &str) -> usize {
    let order = ["1", "8", "6", "5", "7", "4", "3", "2", "9"];
    order
        .iter()
        .position(|s| section.starts_with(s))
        .unwrap_or(order.len())
}

/// Picks a package's page: `requested` (a page, or a page name without its
/// section), else `<name>.1`, a page named after the package, or its only
/// page.
fn choose_page(
    pages: &[String],
    pkg_name: &str,
    requested: Option<&str>
) -> Result<String> {
    let by_stem = |stem: &str| {
        pages
            .iter()
            .filter(|p| split_page(p).is_some_and(|(s, _)| s == stem))
            .min_by_key(|p| {
                split_page(p).map_or(usize::MAX, |(_, s)| section_rank(s))
            })
            .cloned()
    };
    let listed = || {
        let mut names: Vec<&str> = pages.iter().map(String::as_str).collect();
        names.sort_unstable();
        names.dedup();
        names.join(", ")
    };
    if let Some(want) = requested {
        if pages.iter().any(|p| p == want) {
            return Ok(want.to_string());
        }
        return by_stem(want).ok_or_else(|| {
            anyhow!(
                "Package '{pkg_name}' has no manual page '{want}'. Available: \
                 {}",
                listed()
            )
        });
    }
    if let Some(page) = by_stem(pkg_name) {
        return Ok(page);
    }
    let mut unique: Vec<&String> = pages.iter().collect();
    unique.sort_unstable();
    unique.dedup();
    if let [only] = unique.as_slice() {
        return Ok((*only).clone());
    }
    Err(anyhow!(
        "Package '{pkg_name}' has no page named after it. Pick one with \
         --page. Available: {}",
        listed()
    ))
}

/// The page `wanted` names (`ls.1`, or `ls` for the preferred section) and
/// the archives shipping it, main sub-packages first.
fn find_page(
    indexes: &[(String, ManIndex)],
    wanted: &str
) -> Option<(String, Vec<Owner>)> {
    let mut found: Vec<(Owner, String)> = Vec::new();
    for (handle, index) in indexes {
        for (id, entry) in &index.packages {
            let Some((repo, name)) = split_id(id) else {
                continue;
            };
            for (sub, pages) in &entry.subs {
                for page in pages {
                    let matches = page == wanted
                        || (split_page(wanted).is_none()
                            && split_page(page)
                                .is_some_and(|(stem, _)| stem == wanted));
                    if matches {
                        found.push((
                            Owner {
                                handle: handle.clone(),
                                repo: repo.clone(),
                                name: name.clone(),
                                sub: sub.clone()
                            },
                            page.clone()
                        ));
                    }
                }
            }
        }
    }
    let chosen = found
        .iter()
        .map(|(_, page)| page)
        .min_by_key(|page| {
            (
                split_page(page).map_or(usize::MAX, |(_, s)| section_rank(s)),
                (*page).clone()
            )
        })?
        .clone();
    let mut owners: Vec<Owner> = found
        .into_iter()
        .filter(|(_, page)| *page == chosen)
        .map(|(owner, _)| owner)
        .collect();
    owners.sort_by_key(|o| {
        (
            !(o.sub.is_empty() || o.sub == "main"),
            o.repo.clone(),
            o.name.clone()
        )
    });
    owners.dedup();
    Some((chosen, owners))
}

/// `page` from an installed package among `owners`, if one is installed.
fn installed_page(owners: &[Owner], page: &str) -> Option<(String, String)> {
    let installed = local::get_installed_packages().ok()?;
    owners.iter().find_map(|owner| {
        installed
            .iter()
            .filter(|m| m.name == owner.name && m.repo == owner.repo)
            .find_map(|m| manifest_pages(m, Some(page)).into_iter().next())
    })
}

/// The pages published next to an archive (see `render-man.sh` in the
/// registry): HTML for the website, and, from newer builds, the page
/// sources.
#[derive(Debug, Default, Deserialize)]
struct RenderedPages {
    /// HTML fragments by page.
    #[serde(default)]
    pages: HashMap<String, String>,
    /// Pages that are another page (`dir.1` -> `ls.1`).
    #[serde(default)]
    aliases: HashMap<String, String>,
    /// The pages' roff sources, `.so` includes resolved.
    #[serde(default)]
    sources: HashMap<String, String>
}

/// Shows `page` from the first of `owners` whose published pages can be
/// fetched.
///
/// # Errors
///
/// Returns an error when offline, or when no published pages have it.
fn show_published(page: &str, owners: &[Owner], form: Form) -> Result<()> {
    let offline = crate::pkg::offline::is_offline();
    if form == Form::Viewer {
        eprintln!("Not installed; showing {page} from the registry...");
    }
    // `--raw` prints roff, as it does for an installed page: a page the
    // registry only has rendered is taken from the archive first, and
    // printed as text only when that fails. Offline, only pages fetched
    // before (and still current) are shown.
    let mut rendered_pages = Vec::new();
    for owner in owners {
        let Ok(Some(rendered)) = fetch_rendered(owner, offline) else {
            continue;
        };
        let key = rendered.aliases.get(page).map_or(page, String::as_str);
        // The rendered page needs no `man` to be laid out.
        let source = rendered.sources.get(key);
        if let Some(source) = source
            && (form != Form::Text || !rendered.pages.contains_key(key))
        {
            return show_roff(key, source, form);
        }
        if let Some(html) = rendered.pages.get(key) {
            if form == Form::Text {
                return write_stdout_lossless(&html_to_text(
                    html, false, TEXT_WIDTH
                ));
            }
            if form == Form::Viewer {
                return show_text(&html_to_text(
                    html,
                    io::stdout().is_terminal(),
                    terminal_width()
                ));
            }
            rendered_pages.push(html.clone());
        }
    }
    // Archives built before the registry rendered pages: the page is taken
    // out of the archive itself.
    for owner in owners {
        if let Ok(Some(content)) = page_from_archive(owner, page, offline) {
            return show_roff(page, &content, form);
        }
    }
    if let Some(html) = rendered_pages.first() {
        return show_text(&html_to_text(html, false, terminal_width()));
    }
    if offline {
        return Err(anyhow!(
            "'{page}' is not installed, and Zoi is offline: its registry's \
             pages cannot be fetched."
        ));
    }
    Err(anyhow!(
        "'{page}' is listed in the registry, but neither its published pages \
         nor its archive could be fetched. Install its package to read it."
    ))
}

/// The archive of `owner`, as resolved now: its download information.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved.
fn archive_info(owner: &Owner) -> Result<Option<types::PrebuiltInfo>> {
    let source = format!("#{}@{}/{}", owner.handle, owner.repo, owner.name);
    let (mut pkg, version, _, _, _, _, _) =
        resolve::resolve_package_and_version(&source, None, true, false)?;
    pkg.sub_package = (!owner.sub.is_empty()).then(|| owner.sub.clone());
    crate::pkg::install::util::find_prebuilt_info_for_package(
        &pkg,
        &owner.handle,
        &version
    )
}

/// Pages fetched from a registry are kept in Zoi's cache, one directory per
/// package, keyed by the archive's URL: it names the full version, so a new
/// version of the package is fetched again, and the old one's files are
/// dropped then.
fn man_cache_dir(owner: &Owner) -> Option<PathBuf> {
    let id = format!(
        "{}\0{}\0{}\0{}",
        owner.handle, owner.repo, owner.name, owner.sub
    );
    let root = zoi_core::cache::get_cache_root().ok()?;
    Some(
        root.join("man")
            .join(hex::encode(Sha256::digest(id.as_bytes())))
    )
}

/// The prefix of the cache files for what was fetched from `url`.
fn cache_key(url: &str) -> String {
    hex::encode(Sha256::digest(url.as_bytes()))
}

/// The cached `what` (e.g. `rendered`) of the archive at `url`, if any.
fn read_cached(owner: &Owner, url: &str, what: &str) -> Option<Vec<u8>> {
    let dir = man_cache_dir(owner)?;
    fs::read(dir.join(format!("{}-{what}", cache_key(url)))).ok()
}

/// Caches `what` of the archive at `url`, dropping what was cached for other
/// versions of the package. A failure only means it is fetched again.
fn write_cached(owner: &Owner, url: &str, what: &str, data: &[u8]) {
    let Some(dir) = man_cache_dir(owner) else {
        return;
    };
    let key = cache_key(url);
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().starts_with(&key) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{key}-{what}"));
    let tmp = dir.join(format!(".{key}-{what}.tmp"));
    if fs::write(&tmp, data).is_ok() && fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// `page` taken out of `owner`'s published archive, downloaded for it, or
/// from the cache when it was taken out of this archive before. `None` when
/// the archive has no such page (or, `offline`, when it is not cached).
///
/// # Errors
///
/// Returns an error if the archive cannot be downloaded or read.
fn page_from_archive(
    owner: &Owner,
    page: &str,
    offline: bool
) -> Result<Option<String>> {
    let Some(info) = archive_info(owner)? else {
        return Ok(None);
    };
    let what = format!("page-{}", sanitize_filename(page).display());
    if let Some(cached) = read_cached(owner, &info.final_url, &what) {
        return Ok(Some(String::from_utf8_lossy(&cached).into_owned()));
    }
    if offline {
        return Ok(None);
    }
    let client = crate::pkg::utils::get_http_client()?;
    let size = info
        .size_url
        .as_ref()
        .and_then(|url| client.get(url).send().ok())
        .filter(|r| r.status().is_success())
        .and_then(|r| r.text().ok())
        .and_then(|t| t.trim().parse::<u64>().ok());
    eprintln!(
        "Its rendered pages are not published; downloading {}{} for it...",
        owner.name,
        size.map_or_else(String::new, |s| format!(
            " ({:.1} MB)",
            f64::from(u32::try_from(s / 1000).unwrap_or(u32::MAX)) / 1000.0
        ))
    );
    let mut response = client.get(&info.final_url).send()?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let dir = tempfile::Builder::new().prefix("zoi-man-").tempdir()?;
    let archive = dir.path().join("archive.zpa");
    io::copy(&mut response, &mut fs::File::create(&archive)?)?;
    let extracted = dir.path().join("x");
    let decoder = zstd::stream::read::Decoder::new(fs::File::open(&archive)?)?;
    tar::Archive::new(decoder).unpack(&extracted)?;

    let manifest = read_extracted_manifest(&extracted)?;
    let pool = extracted.join("pool");
    for mapping in manifest.mappings.values() {
        for scope in mapping.scopes.values() {
            for file in &scope.files {
                let name = Path::new(&file.dest)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(page_name);
                if !file.dest.contains("/man/man") || name != Some(page) {
                    continue;
                }
                let Ok(path) =
                    crate::pkg::utils::safe_join(&pool, Path::new(&file.hash))
                else {
                    continue;
                };
                if let Some(content) = read_page(&path) {
                    write_cached(
                        owner,
                        &info.final_url,
                        &what,
                        content.as_bytes()
                    );
                    return Ok(Some(content));
                }
            }
        }
    }
    Ok(None)
}

/// The `manifest.json` of an archive unpacked into `extracted`. The archive
/// is downloaded from the registry, so its `manifest.json` may be a symlink:
/// it is only read when it resolves inside `extracted`.
///
/// # Errors
///
/// Returns an error if the manifest is missing, leads outside `extracted`
/// or is not valid.
fn read_extracted_manifest(
    extracted: &Path
) -> Result<types::PooledZpaManifest> {
    let text = crate::pkg::utils::read_file_within(
        extracted,
        &extracted.join("manifest.json")
    )?;
    Ok(serde_json::from_str(&text)?)
}

/// The pages published next to `owner`'s archive, or `None` when there are
/// none (archives built before the registry rendered pages). They are
/// cached for the archive's version (see [`man_cache_dir`]), so showing
/// another of its pages, or the same one again, fetches nothing; `offline`,
/// only the cache is used.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved.
fn fetch_rendered(
    owner: &Owner,
    offline: bool
) -> Result<Option<RenderedPages>> {
    let Some(info) = archive_info(owner)? else {
        return Ok(None);
    };
    let url = format!("{}{RENDERED_SUFFIX}", info.final_url);
    let bytes =
        if let Some(cached) = read_cached(owner, &info.final_url, "rendered") {
            cached
        } else {
            if offline {
                return Ok(None);
            }
            let response =
                crate::pkg::utils::get_http_client()?.get(&url).send()?;
            if !response.status().is_success() {
                return Ok(None);
            }
            let bytes = response.bytes()?.to_vec();
            write_cached(owner, &info.final_url, "rendered", &bytes);
            bytes
        };
    let json = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes.as_slice()).read_to_end(&mut out)?;
        out
    } else {
        bytes
    };
    Ok(serde_json::from_slice(&json).ok())
}

/// How wide a page is that is laid out as plain text.
const TEXT_WIDTH: usize = 80;

/// Shows a roff page as `form` says.
///
/// # Errors
///
/// Returns an error if the viewer fails.
fn show_roff(name: &str, content: &str, form: Form) -> Result<()> {
    match form {
        Form::Viewer => show_with_viewer(name, content),
        Form::Source => write_stdout_lossless(content),
        Form::Text => write_stdout_lossless(&roff_to_text(name, content)?)
    }
}

/// Has `man` lay a page out as plain text. One that is no roff, but text
/// already, is left as it is.
///
/// # Errors
///
/// Returns an error if there is no `man`, or if it fails.
fn roff_to_text(name: &str, content: &str) -> Result<String> {
    if !content.lines().any(|line| line.starts_with(['.', '\''])) {
        return Ok(content.to_string());
    }
    let dir = tempfile::Builder::new().prefix("zoi-man-").tempdir()?;
    let path = dir.path().join(sanitize_filename(name));
    fs::write(&path, content)?;
    let output = std::process::Command::new("man")
        .arg(&path)
        .env("MANPAGER", "cat")
        .env("PAGER", "cat")
        .env("MANWIDTH", TEXT_WIDTH.to_string())
        .env("LESSSECURE", "1")
        .env_remove("MAN_KEEP_FORMATTING")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => {
                anyhow!("'man' is not installed, which lays manual pages out.")
            }
            _ => anyhow!("Failed to spawn 'man': {e}")
        })?;
    if !output.status.success() {
        return Err(anyhow!(
            "'man' could not lay the page out: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(without_styles(&String::from_utf8_lossy(&output.stdout)))
}

/// `text` without the bold and underlined letters of a terminal: overstruck
/// ones (`x`, backspace, `x`) and escape sequences.
fn without_styles(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{8}' => {
                plain.pop();
            }
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            c => plain.push(c)
        }
    }
    plain
}

/// Displays a page with the system's `man` viewer, falling back to `info`
/// and finally to plain stdout when neither viewer is installed.
///
/// The viewer runs in the foreground so it must finish before the
/// temporary file holding the page is cleaned up.
///
/// # Errors
///
/// Returns an error if the temporary file cannot be written or a viewer
/// fails after starting successfully.
fn show_with_viewer(name: &str, content: &str) -> Result<()> {
    let dir = tempfile::Builder::new().prefix("zoi-man-").tempdir()?;
    let path = dir.path().join(sanitize_filename(name));
    fs::write(&path, content)?;

    for program in ["man", "info"] {
        match try_viewer(program, &path)? {
            ViewerOutcome::Shown => return Ok(()),
            ViewerOutcome::Missing => {}
        }
    }

    eprintln!(
        "Neither 'man' nor 'info' is installed; printing the raw page instead."
    );
    write_stdout_lossless(content)
}

/// Shows text in the pager `man` uses (`$MANPAGER`, `$PAGER`, else
/// `less`) on a terminal, else prints it.
///
/// # Errors
///
/// Returns an error if the text cannot be written.
fn show_text(text: &str) -> Result<()> {
    if io::stdout().is_terminal() {
        let pager = ["MANPAGER", "PAGER"].iter().find_map(|var| {
            std::env::var(var).ok().filter(|p| !p.trim().is_empty())
        });
        let mut cmd = if let Some(p) = &pager {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(p);
            c
        } else {
            std::process::Command::new("less")
        };
        if let Ok(mut child) = cmd.stdin(std::process::Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                // The reader quitting early closes the pipe; that is fine.
                let _ = stdin.write_all(text.as_bytes());
            }
            child.wait()?;
            return Ok(());
        }
    }
    write_stdout_lossless(text)
}

/// The terminal's width, for wrapping text; 80 when unknown.
fn terminal_width() -> usize {
    crossterm::terminal::size()
        .ok()
        .map_or(80, |(w, _)| usize::from(w))
        .clamp(40, 120)
}

/// Outcome of attempting to display a page with an external viewer.
enum ViewerOutcome {
    /// The viewer displayed the page.
    Shown,
    /// The viewer program is not installed.
    Missing
}

/// Runs an external viewer (`man`, `info`) on a page file and waits for it.
///
/// # Errors
///
/// Returns an error if the viewer starts but exits unsuccessfully.
fn try_viewer(program: &str, path: &Path) -> Result<ViewerOutcome> {
    let mut child = match std::process::Command::new(program).arg(path).spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(ViewerOutcome::Missing);
        }
        Err(e) => {
            return Err(anyhow!("Failed to spawn '{program}': {e}"));
        }
    };
    let status = child.wait()?;
    if status.success() {
        Ok(ViewerOutcome::Shown)
    } else {
        Err(anyhow!("'{program}' exited with status {status}"))
    }
}

/// Makes a page key safe to use as a temporary file name while keeping its
/// man section extension (e.g. `zbsdiff.1[main:User]` becomes
/// `zbsdiff.1_main_User`).
fn sanitize_filename(name: &str) -> PathBuf {
    let mut sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while sanitized.ends_with(['_', '.']) {
        sanitized.pop();
    }
    if sanitized.is_empty() {
        sanitized.push_str("manpage");
    }
    PathBuf::from(sanitized)
}

/// Writes to stdout without panicking on a closed pipe, so invocations like
/// `zoi man <pkg> --raw | man` or `... | head` exit quietly instead of
/// panicking with a broken pipe error.
///
/// # Errors
///
/// Returns an error for any I/O failure other than a broken pipe.
fn write_stdout_lossless(content: &str) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match out.write_all(content.as_bytes()) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
        Err(e) => return Err(e.into())
    }
    match out.flush() {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        Err(e) => return Err(e.into())
    }
    Ok(())
}

/// The text style of a word.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    /// Bold (`<b>`, headings).
    bold: bool,
    /// Underlined (`<i>`, `<var>`).
    underline: bool
}

/// Lays mandoc's HTML out as text: paragraphs wrapped to `width`, indented
/// definitions and blocks, `<pre>` as it is; with `styled`, bold and
/// underlined text overstruck as `man` writes it.
pub fn html_to_text(html: &str, styled: bool, width: usize) -> String {
    let mut out = Layout {
        styled,
        width,
        ..Layout::default()
    };
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('<') {
            let end = after.find('>').unwrap_or(after.len());
            let tag = after.get(..end).unwrap_or_default();
            out.tag(tag);
            rest = after.get(end + 1..).unwrap_or_default();
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let (text, after) = rest.split_at(end);
            out.text(&decode_entities(text));
            rest = after;
        }
    }
    out.flush();
    let mut text = out.out.trim_end().to_string();
    text.push('\n');
    text
}

/// State of [`html_to_text`].
#[derive(Debug, Default)]
struct Layout {
    /// The text laid out so far.
    out: String,
    /// The current paragraph's words, with their styles.
    words: Vec<(String, Style)>,
    /// Whether the last character of the current paragraph was a space.
    space_before: bool,
    /// The current indent, in columns.
    indent: usize,
    /// Indents opened by elements, closed with them.
    indents: Vec<(String, usize)>,
    /// Nesting of `<b>`-like elements.
    bold: usize,
    /// Nesting of `<i>`-like elements.
    underline: usize,
    /// Inside `<pre>`.
    pre: bool,
    /// Overstrike bold and underlined text.
    styled: bool,
    /// The width to wrap at.
    width: usize
}

impl Layout {
    /// The style of text at this point.
    fn style(&self) -> Style {
        Style {
            bold: self.bold > 0,
            underline: self.underline > 0
        }
    }

    /// Handles a tag (the text between `<` and `>`).
    fn tag(&mut self, tag: &str) {
        let closing = tag.starts_with('/');
        let body = tag.trim_start_matches('/').trim_end_matches('/');
        let name = body
            .split(|c: char| c.is_whitespace())
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let class = body
            .split("class=\"")
            .nth(1)
            .and_then(|c| c.split('"').next())
            .unwrap_or_default();
        match name.as_str() {
            "b" | "strong" | "h1" | "h2" | "h3" | "dt" | "th" => {
                let heading = matches!(name.as_str(), "h1" | "h2" | "h3");
                if heading || matches!(name.as_str(), "dt" | "th") {
                    self.block();
                }
                if closing {
                    self.bold = self.bold.saturating_sub(1);
                } else {
                    self.bold += 1;
                }
                // Section headings sit at the margin, subsections a little
                // in, and the text under both at 7 columns, as `man` lays
                // them out.
                if heading {
                    let columns = if closing {
                        7
                    } else if name == "h1" {
                        0
                    } else {
                        3
                    };
                    self.indent_to(columns);
                }
            }
            "i" | "em" | "var" | "u" => {
                if closing {
                    self.underline = self.underline.saturating_sub(1);
                } else {
                    self.underline += 1;
                }
            }
            "pre" => {
                self.block();
                self.pre = !closing;
            }
            "br" => self.line_break(),
            "dd" | "blockquote" => {
                self.block();
                if closing {
                    self.close_indent(&name);
                } else {
                    self.open_indent(&name, 7);
                }
            }
            "div" if class.contains("indent") || closing => {
                self.block();
                if closing {
                    self.close_indent(&name);
                } else {
                    self.open_indent(&name, 4);
                }
            }
            "li" => {
                self.block();
                if !closing {
                    self.text("• ");
                }
            }
            "td" => self.text(" "),
            "p" | "div" | "section" | "table" | "tr" | "dl" | "ul" | "ol"
            | "h4" => self.block(),
            _ => {}
        }
    }

    /// Sets the indent at a section heading, closing every open block.
    fn indent_to(&mut self, columns: usize) {
        self.indents.clear();
        self.indent = columns;
    }

    /// Opens an indented block.
    fn open_indent(&mut self, name: &str, columns: usize) {
        self.indents.push((name.to_string(), columns));
        self.indent += columns;
    }

    /// Closes the innermost indented block of `name`.
    fn close_indent(&mut self, name: &str) {
        if let Some(pos) = self.indents.iter().rposition(|(n, _)| n == name) {
            let (_, columns) = self.indents.remove(pos);
            self.indent = self.indent.saturating_sub(columns);
        }
    }

    /// Adds text.
    fn text(&mut self, text: &str) {
        let style = self.style();
        if self.pre {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    self.out.push('\n');
                }
                if !line.is_empty() {
                    if self.out.ends_with('\n') || self.out.is_empty() {
                        self.out.push_str(&" ".repeat(self.indent));
                    }
                    self.out.push_str(&self.paint(line, style));
                }
            }
            return;
        }
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_whitespace() {
                self.space_before = true;
                continue;
            }
            let mut word = String::from(c);
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() {
                    break;
                }
                word.push(next);
                chars.next();
            }
            match self.words.last_mut() {
                // Joins text split by tags (`<b>ls</b>(1)`).
                Some((last, last_style))
                    if !self.space_before && *last_style == style =>
                {
                    last.push_str(&word);
                }
                Some(_) if !self.space_before => {
                    // A different style right after: no space between.
                    self.words.push((format!("\u{0}{word}"), style));
                }
                _ => self.words.push((word, style))
            }
            self.space_before = false;
        }
    }

    /// Ends the current line.
    fn line_break(&mut self) {
        self.flush();
        self.out.push('\n');
    }

    /// Ends the current paragraph, with a blank line before the next.
    fn block(&mut self) {
        self.flush();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            if !self.out.ends_with('\n') {
                self.out.push('\n');
            }
            self.out.push('\n');
        }
        self.space_before = false;
    }

    /// Wraps the current paragraph into the output.
    fn flush(&mut self) {
        if self.words.is_empty() {
            return;
        }
        let words = std::mem::take(&mut self.words);
        let room = self.width.saturating_sub(self.indent).max(20);
        let mut line = String::new();
        let mut line_len = 0;
        for (word, style) in words {
            let (glued, word) = match word.strip_prefix('\u{0}') {
                Some(w) => (true, w.to_string()),
                None => (false, word)
            };
            let len = word.chars().count();
            let gap = usize::from(line_len > 0 && !glued);
            if line_len > 0 && line_len + gap + len > room {
                self.emit_line(&line);
                line.clear();
                line_len = 0;
            } else if gap == 1 {
                line.push(' ');
                line_len += 1;
            }
            line.push_str(&self.paint(&word, style));
            line_len += len;
        }
        self.emit_line(&line);
    }

    /// Adds one wrapped line at the current indent.
    fn emit_line(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        let _ = writeln!(self.out, "{}{line}", " ".repeat(self.indent));
    }

    /// `text` in `style`, overstruck as `man` writes it for a pager
    /// (`X\bX` bold, `_\bX` underlined), which pagers show bold and
    /// underlined, or in the colors set for them (`LESS_TERMCAP_*`).
    fn paint(&self, text: &str, style: Style) -> String {
        if !self.styled || style == Style::default() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len() * 3);
        for c in text.chars() {
            if style.underline {
                out.push_str("_\u{8}");
            }
            out.push(c);
            if style.bold {
                out.push('\u{8}');
                out.push(c);
            }
        }
        out
    }
}

/// Decodes HTML entities, and drops control characters a page could use
/// to send escape sequences to the terminal.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(rest.get(..amp).unwrap_or_default());
        let after = rest.get(amp + 1..).unwrap_or_default();
        let Some(semi) = after.find(';').filter(|i| *i <= 10) else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = after.get(..semi).unwrap_or_default();
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity.strip_prefix('#').and_then(|d| d.parse().ok())
                })
                .and_then(char::from_u32)
        };
        if let Some(c) = decoded {
            out.push(c);
            rest = after.get(semi + 1..).unwrap_or_default();
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        choose_page, html_to_text, page_name, read_extracted_manifest,
        roff_to_text, split_page, without_styles
    };

    #[test]
    fn a_page_is_plain_text_without_its_styles() {
        assert_eq!(
            without_styles(
                "N\u{8}NA\u{8}A _\u{8}x \u{1b}[1mbold\u{1b}[0m \u{e9}"
            ),
            "NA x bold \u{e9}"
        );
        let text = "# Not roff\n\nText";
        assert_eq!(roff_to_text("main", text).expect("as it is"), text);
        // Laid out by `man`, where there is one.
        if zoi_core::utils::command_exists("man") {
            let page = ".TH X 1\n.SH NAME\nx \\- does \\fBthings\\fR\n";
            let text = roff_to_text("x.1", page).expect("laid out");
            assert!(text.contains("\nNAME\n"), "{text}");
            assert!(text.contains("does things"), "{text}");
        }
    }

    #[test]
    fn pages_lose_their_compression_suffix() {
        assert_eq!(page_name("acl.5.gz"), "acl.5");
        assert_eq!(page_name("ls.1"), "ls.1");
        assert_eq!(split_page("ls.1"), Some(("ls", "1")));
        assert_eq!(split_page("x.conf"), None);
    }

    #[test]
    fn a_package_page_is_chosen_by_name_then_section() {
        let pages = vec![
            "acl.5".to_string(),
            "getfacl.1".to_string(),
            "setfacl.1".to_string(),
        ];
        assert_eq!(choose_page(&pages, "acl", None).ok(), Some("acl.5".into()));
        assert_eq!(
            choose_page(&pages, "acl", Some("getfacl")).ok(),
            Some("getfacl.1".into())
        );
        assert!(choose_page(&pages, "acl", Some("nope")).is_err());
        assert!(choose_page(&pages, "7zip", None).is_err());
    }

    #[test]
    fn html_becomes_wrapped_text() {
        let html = "<section class=\"Sh\"><h1 class=\"Sh\">NAME</h1><p \
                    class=\"Pp\"><b>ls</b> &#x2014; list &lt;dir&gt; \
                    <i>contents</i>, see <a>dir</a>(1)</p></section>";
        let text = html_to_text(html, false, 80);
        assert!(text.starts_with("NAME\n"), "{text:?}");
        let two = html_to_text(
            "<h1>NAME</h1><p>x</p><h1>SYNOPSIS</h1><p>y</p>",
            false,
            80
        );
        assert!(two.contains("\nSYNOPSIS\n"), "{two:?}");
        assert!(
            text.contains("       ls — list <dir> contents, see dir(1)"),
            "{text:?}"
        );
        assert!(!text.contains('\u{0}'));
        let styled = html_to_text("<p><b>ls</b> <i>x</i></p>", true, 80);
        assert!(styled.contains("l\u{8}ls\u{8}s _\u{8}x"), "{styled:?}");
    }

    /// A minimal valid pooled manifest.
    const MANIFEST: &str = r#"{"version":"2","pool":{},"mappings":{}}"#;

    /// The manifest of an unpacked archive is read when it is a file inside
    /// the extraction directory.
    #[test]
    fn an_extracted_manifest_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("manifest.json"), MANIFEST)
            .expect("write manifest");
        let manifest =
            read_extracted_manifest(dir.path()).expect("manifest is read");
        assert_eq!(manifest.version, "2");
    }

    /// A downloaded archive whose `manifest.json` is a symlink leading out
    /// of the extraction directory is refused, not read.
    #[cfg(unix)]
    #[test]
    fn an_extracted_manifest_linking_outside_is_refused() {
        let outside = tempfile::tempdir().expect("tempdir");
        let target = outside.path().join("secret.json");
        std::fs::write(&target, MANIFEST).expect("write outside file");
        let dir = tempfile::tempdir().expect("tempdir");
        std::os::unix::fs::symlink(&target, dir.path().join("manifest.json"))
            .expect("symlink");
        assert!(read_extracted_manifest(dir.path()).is_err());
    }
}
