//! Registry and repository synchronization logic for Zoi.
//!
//! This crate handles cloning and updating package registries, rebuilding the
//! local `SQLite` metadata cache, and synchronizing external Git repositories.
//!
//! Registry content can arrive either as a Git clone or as a zstd-compressed
//! `.zrepo` snapshot. See the [`zrepo`] module for the snapshot transport and
//! its incremental `.zdelta` updates.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow};
use colored::Colorize;
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{FetchOptions, RemoteCallbacks, Repository, ResetType};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
use tempfile::Builder;
use walkdir::WalkDir;
use zoi_core::{config, offline, pgp, types, utils as core_utils};
use zoi_db as db;
use zoi_install::util as install_util;
use zoi_lua::parser as lua_parser;

pub mod appstream;
pub mod index;
pub mod offline_set;
pub mod zrepo;

/// Whether registries are cloned with their full Git history; see
/// [`set_full_history`].
static FULL_HISTORY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// libgit2's fetch depth that turns a shallow clone into a full one
/// (`GIT_FETCH_DEPTH_UNSHALLOW`).
const DEPTH_UNSHALLOW: i32 = i32::MAX;

/// Makes the registry syncs that follow clone registries with their full Git
/// history, and deepen an existing shallow clone, instead of fetching only
/// the latest commit. A registry's history is what `--pure` builds use to find
/// a package's last published version; other uses need only the latest
/// commit.
pub fn set_full_history(full: bool) {
    FULL_HISTORY.store(full, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the registry syncs clone full history ([`set_full_history`]).
fn full_history() -> bool {
    FULL_HISTORY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Deepens the shallow clone at `db_path` to its full history with system
/// git, when full history was asked for.
fn unshallow_with_git(db_path: &Path, quiet: bool) -> Result<()> {
    if !full_history()
        || !Repository::open(db_path).is_ok_and(|repo| repo.is_shallow())
    {
        return Ok(());
    }
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(db_path).arg("fetch").arg("--unshallow");
    if quiet {
        cmd.arg("--quiet");
    }
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "Failed to fetch the full history of the registry. {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Rebuilds the `SQLite` metadata database from the raw registry files.
///
/// This is the "Indexing Phase" of a sync. It:
/// - Scans the local Git clone for all `.pkg.lua` and `.sec.yaml` files.
/// - Parses each file (using the Lua VM where needed) to extract version info,
///   descriptions, dependencies, and security advisories.
/// - Fetches remote metadata (sizes and file lists) if configured in
///   `repo.yaml`.
/// - Atomic Commit: Updates the `SQLite` tables within a single transaction.
///
/// The index is written to `<db_root>/<registry_handle>.db`: the caller names
/// the database root, so a global sync never writes into a project's
/// `.zoi/pkgs/db` because it ran inside one.
fn refresh_registry_db(
    registry_handle: &str,
    registry_path: &Path,
    db_root: &Path,
    m: Option<&MultiProgress>,
    verbose: bool,
    pb: Option<&ProgressBar>
) -> Result<()> {
    if verbose {
        let msg = format!(
            "Refreshing metadata database for {}...",
            registry_handle.cyan()
        );
        if let Some(m_ref) = m {
            let _ = m_ref.println(&msg);
        } else {
            println!("{msg}");
        }
    }

    let mut conn = db::open_connection_in(db_root, registry_handle)?;

    let mut pkg_files = Vec::new();
    let mut sec_files = Vec::new();
    for entry in WalkDir::new(registry_path)
        .into_iter()
        .filter_map(std::result::Result::ok)
    {
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".pkg.lua") {
                pkg_files.push(entry.path().to_path_buf());
            } else if name.ends_with(".sec.yaml") {
                sec_files.push(entry.path().to_path_buf());
            }
        }
    }

    let repo_config = config::read_repo_config(registry_path).ok();
    let _advisory_prefix = repo_config
        .as_ref()
        .and_then(|rc| rc.advisory_prefix.clone());
    let platform = core_utils::get_platform().unwrap_or_default();
    // The index the registry publishes for this platform, if any: it came
    // with the (verified) tree, so it is trusted like the recipes.
    let published = index::read_index(registry_path, &platform, verbose);
    if verbose && let Some(published) = &published {
        println!(
            "Using the registry's index for {platform} ({} packages).",
            published.entries.len()
        );
    }

    let has_size_tpl = repo_config
        .as_ref()
        .and_then(|rc| rc.pkg.iter().find(|p| p.link_type == "main"))
        .and_then(|p| p.size.as_ref())
        .is_some();

    let has_files_tpl = repo_config
        .as_ref()
        .and_then(|rc| rc.pkg.iter().find(|p| p.link_type == "main"))
        .and_then(|p| p.files.as_ref())
        .is_some();

    let has_hash_tpl = repo_config
        .as_ref()
        .and_then(|rc| rc.pkg.iter().find(|p| p.link_type == "main"))
        .and_then(|p| p.hash.as_ref())
        .is_some();

    let has_deps_tpl = repo_config
        .as_ref()
        .and_then(|rc| rc.pkg.iter().find(|p| p.link_type == "main"))
        .and_then(|p| p.deps.as_ref())
        .is_some();

    let client =
        if has_size_tpl || has_files_tpl || has_hash_tpl || has_deps_tpl {
            core_utils::get_http_client().ok()
        } else {
            None
        };

    if let Some(p) = pb {
        p.set_length(pkg_files.len() as u64);
        p.set_position(0);
        p.set_message(format!("Indexing {}", registry_handle.cyan()));
    }

    // Recipes indexed by an earlier sync are reused while their content
    // (and the platform) is unchanged: a version or revision bump, or any
    // other edit, changes the fingerprint. Remote lookups that failed (an
    // archive not published yet) are retried, and all of them are redone
    // after a day, so an archive rebuilt in place is picked up.
    let cache = db::load_index_cache(&conn).unwrap_or_default();
    // Without a cache (first sync, or an index written by an older Zoi) the
    // existing rows cannot be trusted to match their recipes: start over.
    if cache.is_empty() {
        db::clear_registry(&conn)?;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let ctx = IndexContext {
        registry_path,
        client,
        repo_config: repo_config.as_ref(),
        platform: &platform,
        published: published.as_ref()
    };

    let indexed: Vec<(db::IndexCacheEntry, bool)> = pkg_files
        .par_iter()
        .filter_map(|path| {
            if let Some(p) = pb {
                p.inc(1);
            }
            index_recipe(&ctx, path, &cache, now)
        })
        .collect();
    let entries: Vec<db::IndexCacheEntry> =
        indexed.iter().map(|(entry, _)| entry.clone()).collect();

    let parsed_results: Vec<(types::Package, &db::IndexCacheEntry, bool)> =
        indexed
            .iter()
            .filter_map(|(entry, reused)| {
                serde_json::from_str::<types::Package>(&entry.package_json)
                    .ok()
                    .map(|pkg| (pkg, entry, *reused))
            })
            .collect();

    let parsed_advisories: Vec<(types::Advisory, String)> = sec_files
        .par_iter()
        .filter_map(|path| {
            if let Ok(content) = fs::read_to_string(path)
                && let Ok(advisory) =
                    serde_yaml::from_str::<types::Advisory>(&content)
                && let Ok(rel_path) = path.strip_prefix(registry_path)
                && let Some(parent) = rel_path.parent()
            {
                let repo_path = advisory_repo(
                    &parent.to_string_lossy().replace('\\', "/"),
                    &advisory.package
                );
                return Some((advisory, repo_path));
            }
            None
        })
        .collect();

    let tx = conn.transaction()?;

    // Only packages whose recipe changed (or that are new) are rewritten,
    // and packages whose recipe is gone are removed. Unchanged packages keep
    // their rows, file lists and search entries as they are.
    let mut stale = db::list_indexed_packages(&tx).unwrap_or_default();
    let mut rewritten = false;
    for (pkg, entry, reused) in &parsed_results {
        let key = (pkg.name.clone(), pkg.repo.clone());
        let present = stale.remove(&key);
        if *reused && present {
            continue;
        }
        rewritten = true;
        if present {
            db::delete_indexed_package(&tx, &pkg.name, &pkg.repo)?;
        }
        // Each row gets the binaries and provides of what it installs: a
        // sub-package can declare its own, and the package itself installs
        // its default sub-package.
        let for_sub = |sub: Option<&str>| {
            let mut narrowed = pkg.clone();
            narrowed.apply_sub_package(sub);
            narrowed
        };
        let pkg_id = db::update_package(
            &tx,
            &for_sub(None),
            registry_handle,
            None,
            None,
            None
        )?;

        // The package itself installs its first main sub-package's archive
        // when it is split, so it gets that archive's file list and sizes.
        let main_sub = pkg
            .main_subs
            .as_ref()
            .and_then(|subs| subs.first().cloned())
            .unwrap_or_else(|| "main".to_string());
        let sub_info =
            |sub: &str| entry.subs.iter().find(|info| info.sub == sub);
        let (plain_files, plain_sizes, plain_hash) = if entry.subs.is_empty() {
            (entry.files.as_ref(), entry.sizes, entry.hash.as_deref())
        } else {
            sub_info(main_sub.as_str()).map_or((None, None, None), |info| {
                (info.files.as_ref(), info.sizes, info.hash.as_deref())
            })
        };
        if let Some((down_size, install_size)) = plain_sizes {
            let _ = db::set_package_sizes(&tx, pkg_id, down_size, install_size);
        }
        // The archive's `.hash`, as published when this sync ran. Online,
        // the installer fetches the `.hash` of the archive it downloads
        // again; this copy is what an offline install from the cache checks
        // against. An empty value clears a stale one.
        let _ = db::set_package_hash(&tx, pkg_id, plain_hash.unwrap_or(""));

        if let Some(subs) = &pkg.sub_packages {
            for sub in subs {
                if let Err(e) = db::update_package(
                    &tx,
                    &for_sub(Some(sub)),
                    registry_handle,
                    None,
                    Some(sub),
                    None
                ) {
                    eprintln!(
                        "Warning: failed to sync sub-package '{}:{}': {}",
                        pkg.name, sub, e
                    );
                } else if let Ok(sub_id) = db::get_package_id(
                    &tx,
                    &pkg.name,
                    Some(sub),
                    &pkg.repo,
                    registry_handle
                ) {
                    let info = sub_info(sub.as_str());
                    if let Some((down_size, install_size)) =
                        info.and_then(|i| i.sizes)
                    {
                        let _ = db::set_package_sizes(
                            &tx,
                            sub_id,
                            down_size,
                            install_size
                        );
                    }
                    if let Some(list) = info.and_then(|i| i.files.as_ref()) {
                        let _ = db::index_package_files(&tx, sub_id, list);
                    }
                    let _ = db::set_package_hash(
                        &tx,
                        sub_id,
                        info.and_then(|i| i.hash.as_deref()).unwrap_or("")
                    );
                }
            }
        }

        if let Some(list) = plain_files {
            let _ = db::index_package_files(&tx, pkg_id, list);
        }
    }

    let _ = db::store_index_cache(&tx, &entries);

    for (name, repo) in &stale {
        db::delete_indexed_package(&tx, name, repo)?;
    }

    // The file lists of packages the index described are loaded when a
    // command needs them (`index::ensure_file_lists`).
    let _ = index::record_file_lists(
        &tx,
        registry_path,
        published.as_ref(),
        rewritten
    );

    db::clear_advisories(&tx)?;
    for (advisory, repo) in parsed_advisories {
        let _ = db::update_advisory(&tx, &advisory, &repo, registry_handle);
    }

    tx.commit()?;

    if let Some(p) = pb {
        p.finish_and_clear();
    }

    Ok(())
}

/// Cached index results older than this are fetched again.
const INDEX_CACHE_MAX_AGE_SECS: i64 = 24 * 60 * 60;

/// What [`index_recipe`] needs besides the recipe.
struct IndexContext<'a> {
    /// Root of the registry checkout.
    registry_path: &'a Path,
    /// HTTP client for the archive's `.files` and `.size`, when the registry
    /// publishes them.
    client: Option<&'a reqwest::blocking::Client>,
    /// The registry's `repo.yaml`.
    repo_config: Option<&'a types::RepoConfig>,
    /// The platform archives are looked up for.
    platform: &'a str,
    /// The index the registry publishes for the platform, if any.
    published: Option<&'a index::PublishedIndex>
}

/// Indexes one recipe: reuses the cached result when the recipe and
/// platform are unchanged and its remote lookups are complete and recent,
/// else parses it (or reuses the parsed package) and fetches the archive's
/// file list and sizes. The flag is `true` for a reused result. `None` when
/// the recipe cannot be read or parsed.
fn index_recipe(
    ctx: &IndexContext,
    path: &Path,
    cache: &HashMap<String, db::IndexCacheEntry>,
    now: i64
) -> Option<(db::IndexCacheEntry, bool)> {
    let content = fs::read(path).ok()?;
    let rel = path
        .strip_prefix(ctx.registry_path)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    // The registry's index entry for exactly this recipe, if it has one.
    let published = ctx.published.and_then(|index| {
        index
            .entry(&rel, &zoi_core::hash::bytes_digest(&content))
            .map(|entry| (index, entry))
    });
    let mut fingerprint_input = content;
    fingerprint_input.extend_from_slice(ctx.platform.as_bytes());
    // A changed index entry (an archive published since) is used at once.
    if let Some((index, entry)) = published {
        fingerprint_input.push(u8::from(index.packages_usable));
        fingerprint_input
            .extend(serde_json::to_vec(&entry.host_keys).unwrap_or_default());
        fingerprint_input
            .extend(serde_json::to_vec(&entry.archives).unwrap_or_default());
    }
    let fingerprint = zoi_core::hash::bytes_digest(&fingerprint_input);

    let cached = cache.get(&rel).filter(|e| e.fingerprint == fingerprint);
    if let Some(entry) = cached
        && entry.complete
        && now - entry.fetched_at < INDEX_CACHE_MAX_AGE_SECS
    {
        return Some((entry.clone(), true));
    }

    // The index's package stands in for evaluating the recipe when the
    // recipe reads nothing about the host and the index's Zoi knows every
    // field this one does.
    let from_index = published
        .filter(|(index, entry)| {
            index.packages_usable
                && entry.host_keys.as_ref().is_some_and(Vec::is_empty)
        })
        .map(|(_, entry)| entry.package.clone());
    let mut pkg = match from_index.or_else(|| {
        cached.and_then(|e| {
            serde_json::from_str::<types::Package>(&e.package_json).ok()
        })
    }) {
        Some(pkg) => pkg,
        None => parse_recipe(ctx.registry_path, path)?
    };
    // Its archives stand in for looking them up when they are for the
    // same build.
    let published_archives = published
        .map(|(_, entry)| entry)
        .filter(|entry| {
            entry.package.name == pkg.name
                && index::full_version(&entry.package)
                    == index::full_version(&pkg)
                && index::archive_keys(&entry.package)
                    == index::archive_keys(&pkg)
        })
        .map(|entry| &entry.archives);

    // A split package publishes one archive per sub-package (and no plain
    // one), so their file lists and sizes are looked up instead.
    let split_subs = pkg.sub_packages.clone().unwrap_or_default();
    let mut complete = true;
    let mut lookup = |sub: Option<&str>| {
        if let Some(info) = published_archives
            .and_then(|archives| archives.get(sub.unwrap_or("")))
        {
            // From the index; the file list comes with its file lists.
            return info.as_ref().map_or((None, None, None, None), |info| {
                (None, info.size, info.hash.clone(), info.deps.clone())
            });
        }
        let found = lookup_archive(ctx, &pkg, sub);
        complete &= found.complete;
        (found.files, found.sizes, found.hash, found.deps)
    };
    let (files, sizes, hash, plain_deps) = if split_subs.is_empty() {
        lookup(None)
    } else {
        (None, None, None, None)
    };
    let mut sub_deps = BTreeMap::new();
    let subs = split_subs
        .iter()
        .map(|sub| {
            let (files, sizes, hash, deps) = lookup(Some(sub));
            if let Some(deps) = deps {
                sub_deps.insert(sub.clone(), deps);
            }
            db::SubArchiveInfo {
                sub: sub.clone(),
                files,
                sizes,
                hash
            }
        })
        .collect();
    // What the published archives detected they provide and need, which
    // the solver resolves (`so:` and `pkgconfig:` requirements).
    pkg.detected_deps = plain_deps;
    pkg.sub_detected_deps = (!sub_deps.is_empty()).then_some(sub_deps);

    let entry = db::IndexCacheEntry {
        path: rel,
        fingerprint,
        package_json: serde_json::to_string(&pkg).ok()?,
        files,
        sizes,
        hash,
        subs,
        complete,
        fetched_at: now
    };
    Some((entry, false))
}

/// Parses a recipe, filling in its repository from its path when the
/// recipe does not name one.
fn parse_recipe(registry_path: &Path, path: &Path) -> Option<types::Package> {
    let mut pkg = lua_parser::parse_lua_package(
        &path.to_string_lossy(),
        None,
        None,
        true
    )
    .ok()?;
    fill_repo(registry_path, path, &mut pkg);
    Some(pkg)
}

/// Parses a recipe for `platform`, like [`parse_recipe`], with what it
/// read from the host while it was evaluated.
fn parse_recipe_traced(
    registry_path: &Path,
    path: &Path,
    platform: &str
) -> Option<(types::Package, zoi_lua::trace::EvalTrace)> {
    let (mut pkg, trace) = lua_parser::parse_lua_package_traced(
        &path.to_string_lossy(),
        platform,
        None,
        None,
        true
    )
    .ok()?;
    fill_repo(registry_path, path, &mut pkg);
    Some((pkg, trace))
}

/// Fills in `pkg`'s repository from the recipe's path under the registry
/// when the recipe does not name one.
fn fill_repo(registry_path: &Path, path: &Path, pkg: &mut types::Package) {
    if pkg.repo.is_empty()
        && let Ok(rel_path) = path.strip_prefix(registry_path)
        && let Some(parent) = rel_path.parent()
    {
        let mut repo_path =
            parent.to_string_lossy().to_string().replace('\\', "/");
        let pkg_name_suffix = format!("/{}", pkg.name);
        if let Some(stripped) = repo_path.strip_suffix(&pkg_name_suffix) {
            repo_path = stripped.to_string();
        } else if repo_path == pkg.name {
            repo_path = String::new();
        }
        pkg.repo = repo_path;
    }
}

/// What looking up one published archive found.
struct ArchiveLookup {
    /// The archive's file name: as its `.hash` names it, else as the
    /// registry's URL template does.
    name: String,
    /// Its file list (`.files`).
    files: Option<Vec<String>>,
    /// Its download and installed size (`.size`).
    sizes: Option<(u64, u64)>,
    /// Its digest (`.hash`).
    hash: Option<String>,
    /// What its build detected it provides and needs (`.deps`).
    deps: Option<zoi_core::autodeps::DetectedDeps>,
    /// Whether every lookup got an answer (found, or HTTP 404).
    complete: bool
}

impl ArchiveLookup {
    /// Whether anything about the archive was found: it is published.
    fn found(&self) -> bool {
        self.files.is_some() || self.sizes.is_some() || self.hash.is_some()
    }
}

/// Fetches the `.files`, `.size` and `.hash` published next to the
/// package's archive (sub-package `sub`'s, when given).
fn lookup_archive(
    ctx: &IndexContext,
    pkg: &types::Package,
    sub: Option<&str>
) -> ArchiveLookup {
    let files = fetch_archive_info(ctx, pkg, sub, |p| p.files.as_ref());
    let sizes = fetch_archive_info(ctx, pkg, sub, |p| p.size.as_ref());
    let hash = fetch_archive_info(ctx, pkg, sub, |p| p.hash.as_ref());
    let deps = match deps_template(ctx) {
        Some(template) => fetch_from_template(ctx, pkg, sub, &template),
        None => Ok(None)
    };
    let complete =
        files.is_ok() && sizes.is_ok() && hash.is_ok() && deps.is_ok();
    let deps = deps
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok());
    let files = files.ok().flatten().map(|text| {
        text.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    });
    let sizes = sizes.ok().flatten().and_then(|text| parse_size_file(&text));
    let expected = archive_file_name(ctx, pkg, sub);
    let hash_text = hash.ok().flatten();
    let hash = hash_text
        .as_deref()
        .and_then(|text| parse_hash_file(text, expected.as_deref()));
    // `sha512sum` output names the file it hashed: the archive actually
    // published (an older build is named after the plain version).
    let named = hash_text.as_deref().and_then(|text| {
        text.split_whitespace()
            .nth(1)
            .map(|n| n.trim_start_matches('*').to_string())
            .filter(|n| {
                Path::new(n)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
            })
    });
    ArchiveLookup {
        name: named.or(expected).unwrap_or_default(),
        files,
        sizes,
        hash,
        deps,
        complete
    }
}

/// The URL template of the archives' `.deps`: the registry's `deps`, else
/// its `files` with `.files` replaced by `.deps`.
fn deps_template(ctx: &IndexContext) -> Option<String> {
    let link = ctx
        .repo_config?
        .pkg
        .iter()
        .find(|p| p.link_type == "main")?;
    link.deps.clone().or_else(|| {
        link.files
            .as_ref()?
            .strip_suffix(".files")
            .map(|base| format!("{base}.deps"))
    })
}

/// The `repo.yaml` URL template `pick` selects from the main archive link.
fn archive_template<'a>(
    ctx: &'a IndexContext,
    pick: impl Fn(&'a types::PkgLink) -> Option<&'a String>
) -> Option<&'a String> {
    ctx.repo_config?
        .pkg
        .iter()
        .find(|p| p.link_type == "main")
        .and_then(pick)
}

/// Fetches a text file published next to the package's archive (`.files`,
/// `.size`), of sub-package `sub`'s archive when given. `Ok(None)` when the
/// registry publishes none or the file does not exist (HTTP 404); `Err` when
/// the lookup failed and should be retried.
fn fetch_archive_info<'a>(
    ctx: &'a IndexContext,
    pkg: &types::Package,
    sub: Option<&str>,
    pick: impl Fn(&'a types::PkgLink) -> Option<&'a String>
) -> std::result::Result<Option<String>, ()> {
    let Some(template) = archive_template(ctx, pick) else {
        return Ok(None);
    };
    fetch_from_template(ctx, pkg, sub, template)
}

/// Fetches the text file at the `repo.yaml` URL `template` for the
/// package's archive (see [`fetch_archive_info`]).
fn fetch_from_template(
    ctx: &IndexContext,
    pkg: &types::Package,
    sub: Option<&str>,
    template: &str
) -> std::result::Result<Option<String>, ()> {
    let Some(client) = ctx.client else {
        return Ok(None);
    };
    let resolve = |template: &str| resolve_archive_url(ctx, pkg, sub, template);
    let mut response = client.get(resolve(template)).send().map_err(|_| ())?;
    // Builds published before archives carried the revision are named after
    // the plain version until they are rebuilt.
    if response.status() == reqwest::StatusCode::NOT_FOUND
        && template.contains("{full_version}")
    {
        let legacy = template.replace("{full_version}", "{version}");
        response = client.get(resolve(&legacy)).send().map_err(|_| ())?;
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(());
    }
    response.text().map(Some).map_err(|_| ())
}

/// Resolves a `repo.yaml` URL template for the package's archive, of
/// sub-package `sub`'s archive when given.
fn resolve_archive_url(
    ctx: &IndexContext,
    pkg: &types::Package,
    sub: Option<&str>,
    template: &str
) -> String {
    let version = pkg.version.as_deref().unwrap_or("latest");
    let full =
        zoi_core::version::FullVersion::new(pkg.epoch, version, &pkg.revision);
    let url = install_util::resolve_url_placeholders(
        template,
        &pkg.name,
        &pkg.repo,
        full,
        ctx.platform
    );
    // Sub-package archives are named `<name>-<version>-<platform>.<sub>.zpa`,
    // as the installer downloads them.
    match sub {
        Some(sub) => url.replace(".zpa", &format!(".{sub}.zpa")),
        None => url
    }
}

/// The file name of the package's archive (of sub-package `sub`'s, when
/// given), which a `.hash` file listing several archives is keyed by.
fn archive_file_name(
    ctx: &IndexContext,
    pkg: &types::Package,
    sub: Option<&str>
) -> Option<String> {
    let template = archive_template(ctx, |p| Some(&p.url))?;
    let url = resolve_archive_url(ctx, pkg, sub, template);
    url.rsplit('/').next().map(ToString::to_string)
}

/// Reads the digest from a `.hash` file: the one on the line naming
/// `file_name` (`sha512sum` output), else the first one. A digest is 128
/// (SHA-512) or 64 (SHA-256) hex digits.
fn parse_hash_file(content: &str, file_name: Option<&str>) -> Option<String> {
    let is_digest = |s: &str| {
        (s.len() == 128 || s.len() == 64)
            && s.chars().all(|c| c.is_ascii_hexdigit())
    };
    file_name
        .and_then(|name| {
            content
                .lines()
                .filter(|line| line.contains(name))
                .find_map(|line| first_digest(line, is_digest))
        })
        .or_else(|| first_digest(content, is_digest))
        .map(str::to_lowercase)
}

/// The first whitespace-separated word of `text` that `is_digest` accepts.
fn first_digest(text: &str, is_digest: impl Fn(&str) -> bool) -> Option<&str> {
    text.split_whitespace().find(|w| is_digest(w))
}

/// The repository an advisory belongs to, from the directory its
/// `.sec.yaml` sits in: advisories live next to the package's recipe
/// (`core/curl/ZSA-....sec.yaml` is for `curl` in `core`), so the package's
/// own directory is not part of the repository.
fn advisory_repo(parent_dir: &str, package: &str) -> String {
    if parent_dir == package {
        return String::new();
    }
    parent_dir
        .strip_suffix(&format!("/{package}"))
        .unwrap_or(parent_dir)
        .to_string()
}

/// Parses a `.size` file (`down: N` / `install: N` lines, or a bare
/// number of bytes to download).
fn parse_size_file(content: &str) -> Option<(u64, u64)> {
    let mut down = 0u64;
    let mut install = 0u64;
    for line in content.lines() {
        if let Some((key, val)) = line.split_once(':')
            && let Ok(num) = val.trim().parse::<u64>()
        {
            match key.trim() {
                "down" => down = num,
                "install" => install = num,
                _ => {}
            }
        }
    }
    if down == 0
        && install == 0
        && let Ok(num) = content.trim().parse::<u64>()
    {
        down = num;
    }
    (down > 0 || install > 0).then_some((down, install))
}

/// Checks a downloaded pre-indexed database against the `db_hash` digest from
/// `repo.yaml` (`sha512-<hex>`, `sha256-<hex>`, or bare SHA-512 hex).
fn verify_db_digest(path: &Path, expected: &str) -> Result<()> {
    let expected = expected.trim();
    let (algo_name, hex) = match expected.split_once('-') {
        Some((algo, hex)) => (algo, hex),
        None => ("sha512", expected)
    };
    let algo = zoi_core::hash::HashAlgorithm::from_name(algo_name).ok_or_else(
        || anyhow!("unsupported db_hash algorithm '{algo_name}'")
    )?;
    let actual = zoi_core::hash::calculate_file_hash(path, algo)?;
    if hex.is_empty() || !actual.eq_ignore_ascii_case(hex) {
        return Err(anyhow!(
            "expected {algo_name}-{hex}, got {algo_name}-{actual}"
        ));
    }
    Ok(())
}

/// Verifies the PGP signature of the latest commit in a registry repository.
///
/// This ensures that the registry state hasn't been tampered with on the
/// server. If verification fails, the sync is aborted for security reasons.
pub(crate) fn verify_registry_signature(
    repo_path: &Path,
    authorities: &[String],
    verbose: bool
) -> Result<()> {
    if authorities.is_empty() {
        return Ok(());
    }

    if verbose {
        println!("Verifying registry signature...");
    }

    let repo = Repository::open(repo_path)
        .map_err(|e| anyhow!("Failed to open registry repository: {e}"))?;
    let head = repo
        .head()
        .map_err(|e| anyhow!("Failed to get repository HEAD: {e}"))?;
    let target = head
        .target()
        .ok_or_else(|| anyhow!("HEAD is not a direct reference"))?;
    let commit = repo
        .find_commit(target)
        .map_err(|e| anyhow!("Failed to find HEAD commit: {e}"))?;

    let (sig, data) =
        repo.extract_signature(&commit.id(), None).map_err(|_| {
            anyhow!("Registry commit is not signed. Sync aborted for security.")
        })?;

    let sig_bytes = &*sig;
    let data_bytes = &*data;

    let trusted_certs = pgp::get_certs_by_name_or_fingerprint(authorities)?;

    // One check against all authorities, so a post-quantum requirement
    // applies across them (see `pgp::verify_trusted_signature_bytes`).
    let verified = pgp::verify_trusted_signature_bytes(
        data_bytes,
        sig_bytes,
        trusted_certs
    )
    .is_ok();

    if verified {
        if verbose {
            println!("{}", "Registry signature verified successfully.".green());
        }
        Ok(())
    } else {
        Err(anyhow!(
            "Registry commit was signed but not by any authorized authority. \
             Sync aborted."
        ))
    }
}

/// Synchronizes raw Git repositories that contain Zoi packages.
///
/// These are cloned into Zoi's git root and are typically used for
/// personal or third-party package collections that are not full registries.
fn sync_git_repos(verbose: bool, scope: types::Scope) -> Result<()> {
    if offline::is_offline() {
        println!(
            "\n{}",
            "Zoi is offline. Skipping sync of external git repositories."
                .yellow()
        );
        return Ok(());
    }
    let git_root = core_utils::get_git_base_dir(scope)?;
    if !git_root.exists() {
        return Ok(());
    }

    if verbose {
        println!("\n{}", "Syncing external git repositories...".green());
    }

    let config = config::read_config()?;
    let configured_git_repos_names: HashSet<String> = config
        .git_repos
        .iter()
        .map(|url| {
            url.trim_end_matches('/')
                .split('/')
                .next_back()
                .unwrap_or_default()
                .trim_end_matches(".git")
                .to_string()
        })
        .collect();

    for entry in fs::read_dir(git_root)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() && path.join(".git").exists() {
            let Some(repo_name_os) = path.file_name() else {
                continue;
            };
            let repo_name = repo_name_os.to_string_lossy();

            if !configured_git_repos_names.contains(repo_name.as_ref()) {
                println!(
                    "Removing untracked git repository '{}'...",
                    repo_name.yellow()
                );
                fs::remove_dir_all(&path)?;
                continue;
            }

            println!("Pulling changes for '{}'...", repo_name.cyan());

            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(&path).arg("pull");

            if verbose {
                let status = cmd
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .status()?;
                if !status.success() {
                    eprintln!(
                        "{}: Failed to pull changes for '{}'.",
                        "Warning".yellow(),
                        repo_name
                    );
                }
            } else {
                let output = cmd.output()?;
                if !output.status.success() {
                    eprintln!(
                        "{}: Failed to pull changes for '{}'.",
                        "Warning".yellow(),
                        repo_name
                    );
                    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
                }
            }
        }
    }
    Ok(())
}

/// Refuses a registry whose rewritten history ends before the copy on disk:
/// a mirror replaying an old, still correctly signed state would otherwise
/// take packages and advisories back in time. Times are the committer's, in
/// seconds since the epoch.
fn check_rewritten_history(current: i64, fetched: i64) -> Result<()> {
    if fetched < current {
        return Err(anyhow!(
            "The registry's history was replaced by an older one. Keeping the \
             copy on disk."
        ));
    }
    Ok(())
}

/// Brings the clone at `db_path` to its remote branch with system git. When
/// the registry's history was rewritten, the clone follows it
/// ([`check_rewritten_history`]); its signature is checked after the sync
/// like any other update's.
fn update_with_git(db_path: &Path, quiet: bool) -> Result<()> {
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(db_path)
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(anyhow!(
                "Failed to update from the remote repository. {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    };

    if quiet {
        git(&["fetch", "--quiet"])?;
    } else {
        let status = Command::new("git")
            .arg("-C")
            .arg(db_path)
            .args(["fetch", "--progress"])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(anyhow!(
                "Failed to fetch changes from the remote repository."
            ));
        }
    }

    // Nothing new, or commits on top of the ones here.
    if git(&["merge", "--ff-only", "--quiet", "@{upstream}"]).is_ok() {
        return Ok(());
    }
    let committed = |rev: &str| -> Result<i64> {
        Ok(git(&["log", "-1", "--format=%ct", rev])?.parse()?)
    };
    check_rewritten_history(committed("HEAD")?, committed("@{upstream}")?)?;
    git(&["reset", "--hard", "--quiet", "@{upstream}"])?;
    Ok(())
}

/// Syncs a repository at a path using system git with verbose output.
fn run_verbose_at_path(db_url: &str, db_path: &Path) -> Result<()> {
    if db_path.exists() {
        unshallow_with_git(db_path, false)?;
        update_with_git(db_path, false)?;
    } else {
        let mut clone = Command::new("git");
        clone.arg("clone");
        if !full_history() {
            clone.arg("--depth=1");
        }
        let status = clone
            .arg("--progress")
            .arg("--")
            .arg(db_url)
            .arg(db_path)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(anyhow!("Failed to clone the package repository."));
        }
    }
    Ok(())
}

/// Syncs a repository at a path using system git with minimal output.
fn run_quiet_git_at_path(db_url: &str, db_path: &Path) -> Result<()> {
    if db_path.exists() {
        unshallow_with_git(db_path, true)?;
        update_with_git(db_path, true)?;
    } else {
        let mut clone = Command::new("git");
        clone.arg("clone");
        if !full_history() {
            clone.arg("--depth=1");
        }
        let output = clone
            .arg("--quiet")
            .arg("--")
            .arg(db_url)
            .arg(db_path)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!(
                "Failed to clone the package repository. {}",
                stderr.trim()
            ));
        }
    }
    Ok(())
}

/// Syncs a repository at a path using libgit2 with progress reporting.
fn run_non_verbose_at_path(
    db_url: &str,
    db_path: &Path,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) -> Result<()> {
    let internal_m;
    let m_ref = if let Some(m_ptr) = m {
        m_ptr
    } else {
        internal_m = MultiProgress::new();
        &internal_m
    };

    let fetch_style = ProgressStyle::default_bar()
        .template(
            "{spinner:.green} [{elapsed_precise}] {msg:30.cyan} \
             [{bar:40.cyan/blue}] {pos}/{len} ({percent}%)"
        )?
        .progress_chars("#>-");

    let pb_internal;
    let pb_to_use = if let Some(p) = pb {
        p
    } else {
        pb_internal = m_ref.add(ProgressBar::new(0));
        pb_internal.set_style(fetch_style);
        &pb_internal
    };

    if db_path.exists() {
        let repo = Repository::open(db_path)?;
        let mut remote = repo.find_remote("origin")?;

        let mut cb = RemoteCallbacks::new();
        let pb_clone = pb_to_use.clone();
        cb.transfer_progress(move |stats| {
            if stats.total_deltas() > 0 {
                pb_clone.set_length(stats.total_deltas() as u64);
                pb_clone.set_position(stats.indexed_deltas() as u64);
            }
            true
        });

        let head_symref = repo.find_reference("refs/remotes/origin/HEAD")?;
        let remote_default_ref = head_symref
            .symbolic_target()?
            .ok_or_else(|| anyhow!("Remote HEAD is not a symbolic ref"))?;
        let short_branch_name = remote_default_ref
            .strip_prefix("refs/remotes/origin/")
            .ok_or_else(|| {
                anyhow!(
                    "Could not determine default branch name from remote HEAD"
                )
            })?;

        let mut fo = FetchOptions::new();
        fo.remote_callbacks(cb);
        if full_history() && repo.is_shallow() {
            fo.depth(DEPTH_UNSHALLOW);
        }
        pb_to_use.set_message(format!("Fetching {}", db_url.cyan()));
        remote.fetch(&[short_branch_name], Some(&mut fo), None)?;

        let fetch_head = repo.find_reference("FETCH_HEAD")?;
        let fetch_commit = repo.reference_to_annotated_commit(&fetch_head)?;
        let analysis = repo.merge_analysis(&[&fetch_commit])?;

        if !analysis.0.is_up_to_date() {
            if !analysis.0.is_fast_forward() {
                // The registry's history was rewritten: follow it. The
                // signature check after the sync covers the new head.
                let current = repo.head()?.peel_to_commit()?;
                let fetched = repo.find_commit(fetch_commit.id())?;
                check_rewritten_history(
                    current.committer().when().seconds(),
                    fetched.committer().when().seconds()
                )?;
            }
            let refname = format!("refs/heads/{short_branch_name}");
            let mut reference = repo.find_reference(&refname)?;
            reference.set_target(fetch_commit.id(), "zoi sync")?;
            repo.set_head(&refname)?;

            let mut checkout_builder = CheckoutBuilder::new();
            let pb_clone = pb_to_use.clone();
            checkout_builder.force().progress(move |_path, cur, total| {
                if total > 0 {
                    pb_clone.set_length(total as u64);
                    pb_clone.set_position(cur as u64);
                }
            });

            pb_to_use.set_message(format!("Checkout {}", db_url.cyan()));
            repo.checkout_head(Some(&mut checkout_builder))?;
        }
    } else {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut cb = RemoteCallbacks::new();
        let pb_clone = pb_to_use.clone();
        cb.transfer_progress(move |stats| {
            if stats.total_deltas() > 0 {
                pb_clone.set_length(stats.total_deltas() as u64);
            }
            pb_clone.set_position(stats.indexed_deltas() as u64);
            true
        });

        let mut fo = FetchOptions::new();
        fo.remote_callbacks(cb);
        // Only the latest commit, unless the full history was asked for.
        if !full_history() {
            fo.depth(1);
        }

        let mut checkout_builder = CheckoutBuilder::new();
        let pb_clone = pb_to_use.clone();
        checkout_builder.progress(move |_path, cur, total| {
            if total > 0 {
                pb_clone.set_length(total as u64);
            }
            pb_clone.set_position(cur as u64);
        });

        pb_to_use.set_message(format!("Cloning {}", db_url.cyan()));
        RepoBuilder::new()
            .fetch_options(fo)
            .with_checkout(checkout_builder)
            .clone(db_url, db_path)?;
    }

    Ok(())
}

/// Attempts to sync a repository, handling local paths and falling back to
/// system git if needed.
fn try_sync_at_path(
    db_url: &str,
    db_path: &Path,
    verbose: bool,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) -> Result<()> {
    // Check if it's a local directory
    let local_path = Path::new(db_url);
    if local_path.is_dir() {
        if verbose {
            let msg = format!("Syncing local registry: {}", db_url.cyan());
            if let Some(m_ref) = m {
                let _ = m_ref.println(&msg);
            } else {
                println!("{msg}");
            }
        }

        // For local registries, we ensure db_path is a symlink to the
        // local_path
        if db_path.exists() {
            if db_path.is_symlink() {
                // It's already a symlink, check if it points to the right place
                if let Ok(target) = fs::read_link(db_path)
                    && target == local_path
                {
                    return Ok(());
                }
                fs::remove_file(db_path)?;
            } else {
                // If it's a directory (from a previous git sync), remove it
                fs::remove_dir_all(db_path)?;
            }
        }

        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }

        return core_utils::symlink_dir(local_path, db_path)
            .map_err(|e| anyhow!("Failed to symlink local registry: {e}"));
    }

    if offline::is_offline() {
        if db_path.exists() {
            let msg = format!(
                "Zoi is offline. Skipping update for existing registry at {}",
                db_path.display()
            );
            if let Some(m_ref) = m {
                let _ = m_ref.println(&msg);
            } else {
                println!("{msg}");
            }
            return Ok(());
        }
        return Err(anyhow!(
            "Cannot sync registry '{db_url}': Zoi is offline and registry is \
             not cloned."
        ));
    }
    if db_path.exists()
        && let Ok(repo) = Repository::open(db_path)
        && let Ok(remote) = repo.find_remote("origin")
        && let Ok(remote_url) = remote.url()
        && remote_url != db_url
    {
        let msg = format!(
            "Registry URL has changed from {}. Updating origin to {}.",
            remote_url.yellow(),
            db_url.cyan()
        );
        if let Some(m_ref) = m {
            m_ref.println(&msg)?;
        } else {
            println!("{msg}");
        }
        repo.remote_set_url("origin", db_url)?;
    }

    if verbose {
        run_verbose_at_path(db_url, db_path)
    } else {
        match run_non_verbose_at_path(db_url, db_path, m, pb) {
            Ok(()) => Ok(()),
            Err(libgit_error) => {
                let msg = format!(
                    "Git progress sync failed for {}: {}. Retrying with \
                     system git...",
                    db_url.yellow(),
                    libgit_error
                );
                if let Some(p) = pb {
                    p.println(msg);
                } else if let Some(m_ref) = m {
                    m_ref.println(msg)?;
                } else {
                    eprintln!("{msg}");
                }
                run_quiet_git_at_path(db_url, db_path)
            }
        }
    }
}

/// How long a repository's PGP key is trusted as current before a sync
/// downloads it again.
const PGP_KEY_REFRESH_INTERVAL: std::time::Duration =
    std::time::Duration::from_hours(168);

/// Imports PGP keys from a parsed repository configuration.
///
/// A key that cannot be imported is reported but does not fail the sync: the
/// key may simply already be present, and refusing to sync over that would
/// make a registry unusable for reasons outside the user's control.
fn sync_pgp_keys(
    repo_config: &types::RepoConfig,
    verbose: bool,
    pb: Option<&ProgressBar>
) {
    if verbose {
        println!("\n{}", "Syncing PGP keys from repository...".green());
    }

    if repo_config.pgp.is_empty() {
        if verbose {
            println!("No PGP keys defined in repo.yaml.");
        }
        return;
    }

    if let Some(p) = pb {
        p.set_length(repo_config.pgp.len() as u64);
        p.set_position(0);
        p.set_message(format!("PGP Keys {}", repo_config.name.cyan()));
    }

    for key_info in &repo_config.pgp {
        let key_source = &key_info.key;
        let key_name = &key_info.name;

        if let Some(p) = pb {
            p.set_message(format!("PGP Key: {key_name}"));
        }

        // A key checked recently is not downloaded again. Keys are still
        // refreshed weekly, to pick up new subkeys or extended expiry.
        if pgp::key_fetched_within(key_name, PGP_KEY_REFRESH_INTERVAL) {
            if verbose {
                println!("Key '{key_name}' is up to date, not fetching it.");
            }
            if let Some(p) = pb {
                p.inc(1);
            }
            continue;
        }

        let result = if key_source.starts_with("http") {
            pgp::add_key_from_url(key_source, key_name, !verbose)
        } else if key_source.len() == 40
            && key_source.chars().all(|c| c.is_ascii_hexdigit())
        {
            pgp::add_key_from_fingerprint(key_source, key_name, !verbose)
        } else {
            Err(anyhow!(
                "Invalid key source '{key_source}': must be a URL or a \
                 40-character fingerprint."
            ))
        };

        if let Err(e) = result {
            let err_msg = format!(
                "{} Failed to import key '{}': {}",
                "Warning:".yellow(),
                key_name,
                e
            );
            if let Some(p) = pb {
                p.println(err_msg);
            } else {
                eprintln!("{err_msg}");
            }
        }
        if let Some(p) = pb {
            p.inc(1);
        }
    }
}

/// Imports PGP keys from the repo.yaml file in a repository.
fn sync_pgp_keys_at_path(
    db_path: &Path,
    verbose: bool,
    pb: Option<&ProgressBar>
) -> Result<()> {
    if !db_path.join("repo.yaml").exists() {
        if verbose {
            println!(
                "{}",
                "repo.yaml not found, skipping PGP key sync.".yellow()
            );
        }
        return Ok(());
    }

    let repo_config = config::read_repo_config(db_path)?;
    sync_pgp_keys(&repo_config, verbose, pb);
    Ok(())
}

/// Clones a repository to a temporary directory to read its repo.yaml and get
/// its handle.
fn fetch_handle_by_cloning(url: &str, verbose: bool) -> Result<String> {
    let temp_dir = Builder::new().prefix("zoi-handle-fetch").tempdir()?;
    if verbose {
        println!("Cloning '{}' to fetch handle...", url.cyan());
    }
    let status = std::process::Command::new("git")
        .arg("clone")
        .arg("--depth=1")
        .arg("--")
        .arg(url)
        .arg(temp_dir.path())
        .stdout(if verbose {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .stderr(if verbose {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .status()?;

    if !status.success() {
        return Err(anyhow!("git clone failed to fetch handle"));
    }

    let repo_config = config::read_repo_config(temp_dir.path())?;
    Ok(repo_config.handle().to_string())
}

/// Parses a Git URL to identify the provider and repository path.
fn parse_full_repo_url(url: &str) -> Option<(String, String)> {
    let url = url.trim_end_matches(".git").trim_end_matches('/');
    if let Some(path) = url.strip_prefix("https://github.com/") {
        Some(("github".to_string(), path.to_string()))
    } else if let Some(path) = url.strip_prefix("https://gitlab.com/") {
        Some(("gitlab".to_string(), path.to_string()))
    } else {
        url.strip_prefix("https://codeberg.org/")
            .map(|path| ("codeberg".to_string(), path.to_string()))
    }
}

/// Attempts to fetch the repo.yaml file directly from common Git providers
/// without cloning.
fn fetch_repo_yaml_content(url: &str) -> Result<String> {
    // A URL that already points at a YAML document is fetched verbatim, which
    // is how non-Git registries publish their manifest.
    if is_repo_yaml_url(url) {
        let client = core_utils::get_http_client().ok();
        if let Some(c) = client
            && let Ok(response) = c.get(url).send()
            && response.status().is_success()
        {
            return Ok(response.text()?);
        }
    }

    let (provider, repo_path) = parse_full_repo_url(url).ok_or_else(|| {
        anyhow!("Unsupported git provider or URL format for direct fetch.")
    })?;

    let branches = ["main", "master"];
    for branch in &branches {
        let repo_yaml_url = match provider.as_str() {
            "github" => format!(
                "https://raw.githubusercontent.com/{repo_path}/{branch}/repo.yaml"
            ),
            "gitlab" => format!(
                "https://gitlab.com/{repo_path}/-/raw/{branch}/repo.yaml"
            ),
            "codeberg" => format!(
                "https://codeberg.org/{repo_path}/raw/branch/{branch}/repo.yaml"
            ),
            _ => continue,
        };

        let client = core_utils::get_http_client().ok();
        if let Some(c) = client
            && let Ok(response) = c.get(&repo_yaml_url).send()
            && response.status().is_success()
        {
            println!("Found repo.yaml at: {}", repo_yaml_url.cyan());
            return Ok(response.text()?);
        }
    }

    Err(anyhow!(
        "Could not find 'repo.yaml' in repo '{repo_path}' on branches main or \
         master."
    ))
}

/// Returns true when `url` looks like it points directly at a `repo.yaml`
/// document rather than at a Git repository.
///
/// Only URLs whose path ends in a YAML extension qualify. Without that guard a
/// plain repository URL such as `https://github.com/org/repo` would be
/// requested verbatim and return an HTML page instead of YAML.
pub fn is_repo_yaml_url(url: &str) -> bool {
    let url = url.split(['?', '#']).next().unwrap_or(url);
    let path = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.find('/').map(|i| &rest[i..]));
    path.is_some_and(|p| {
        Path::new(p)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"))
            || Path::new(p)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("yml"))
    })
}

/// Fetches and parses `repo.yaml` from an HTTP(S) URL.
///
/// This is the entry point for registries that are published as documents
/// rather than cloned as Git repositories. The document names the handle and
/// describes where the content lives, either as a `.zrepo` snapshot or as a
/// set of `git:` links.
///
/// # Errors
///
/// Returns an error if the URL cannot be fetched or the YAML is invalid.
pub fn fetch_repo_config_over_http(url: &str) -> Result<types::RepoConfig> {
    if offline::is_offline() {
        return Err(anyhow!("Cannot fetch '{url}': Zoi is offline."));
    }

    let client = core_utils::get_http_client()?;
    let response = client.get(url).send()?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to fetch '{url}': server responded {}",
            response.status()
        ));
    }

    let content = response.text()?;
    let repo_config: types::RepoConfig = serde_yaml::from_str(&content)
        .map_err(|e| anyhow!("Invalid repo.yaml at '{url}': {e}"))?;

    if repo_config.name.is_empty() {
        return Err(anyhow!("repo.yaml at '{url}' has no 'name' field."));
    }

    Ok(repo_config)
}

/// Resolves the registry handle for a given URL, using direct fetch or cloning
/// as needed.
///
/// The handle comes from the registry's (untrusted) `repo.yaml` and is used as
/// a path component, so it is validated with
/// [`core_utils::validate_registry_handle`].
fn fetch_handle_for_url(url: &str, verbose: bool) -> Result<String> {
    let handle = fetch_unvalidated_handle_for_url(url, verbose)?;
    core_utils::validate_registry_handle(&handle).map_err(|e| {
        anyhow!("Registry at '{url}' declares an unusable handle: {e}")
    })?;
    Ok(handle)
}

/// Reads the handle in the `repo.yaml` behind `url` without validating it. Use
/// [`fetch_handle_for_url`] instead.
fn fetch_unvalidated_handle_for_url(
    url: &str,
    verbose: bool
) -> Result<String> {
    if verbose {
        println!(
            "Attempting to fetch handle for '{}' directly...",
            url.cyan()
        );
    }

    // Check if it's a local directory
    let local_path = Path::new(url);
    if local_path.is_dir() {
        if verbose {
            println!("Detected local directory registry.");
        }
        let repo_config = config::read_repo_config(local_path)?;
        return Ok(repo_config.handle().to_string());
    }

    match fetch_repo_yaml_content(url) {
        Ok(content) => {
            let repo_config: types::RepoConfig =
                serde_yaml::from_str(&content)?;
            if verbose {
                println!("Successfully fetched and parsed repo.yaml.");
            }
            Ok(repo_config.handle().to_string())
        }
        Err(e) => {
            if verbose {
                println!(
                    "Direct fetch failed: {}. Falling back to cloning \
                     repository...",
                    e.to_string().yellow()
                );
            }
            fetch_handle_by_cloning(url, verbose)
        }
    }
}

/// Resolves a registry's full identity from a URL that points at a `repo.yaml`
/// document.
///
/// Used by `zoi registry add <url>` so the registry is recorded with its real
/// handle and metadata instead of a URL that only gets resolved at sync time.
///
/// # Errors
///
/// Returns an error if the document cannot be fetched or parsed.
pub fn resolve_registry_from_url(url: &str) -> Result<types::Registry> {
    let repo_config = fetch_repo_config_over_http(url)?;
    let handle = repo_config.handle().to_string();
    core_utils::validate_registry_handle(&handle).map_err(|e| {
        anyhow!("Registry at '{url}' declares an unusable handle: {e}")
    })?;

    Ok(types::Registry {
        handle,
        url: url.to_string(),
        name: Some(repo_config.name),
        description: if repo_config.description.is_empty() {
            None
        } else {
            Some(repo_config.description)
        },
        advisory_prefix: repo_config.advisory_prefix,
        authorities: None,
        signing_keys: None
    })
}

/// How a registry's content tree was obtained during a sync.
enum RegistrySource {
    /// The content came from a zstd-compressed `.zrepo` snapshot whose SHA-256
    /// is recorded so an unchanged snapshot can skip re-indexing.
    Zrepo {
        /// SHA-256 of the `.zrepo` file that is now installed.
        hash: String
    },
    /// The content came from a Git clone. `pre_sync_head` is the commit that
    /// was checked out before the sync, used to roll back if signature
    /// verification fails.
    Git {
        /// The HEAD commit oid before this sync ran.
        pre_sync_head: Option<git2::Oid>,
        /// Whether this sync created the clone at the target (there was
        /// nothing there before), so a clone that fails verification can be
        /// removed. Nothing this sync did not create is ever removed.
        fresh: bool
    },
    /// Nothing was fetched because Zoi is offline and a usable copy is already
    /// on disk. The existing tree is left exactly as it is.
    Cached
}

/// The keys from an unverified `repo.yaml` that may be imported before the
/// registry's content is verified.
///
/// Without authorities nothing is verified, so every key is. With
/// authorities, only keys fetched by a fingerprint that is itself one of the
/// authorities: a key downloaded from a URL, or named like an authority,
/// could otherwise be planted by whoever serves `repo.yaml` and then vouch
/// for their own snapshot. The keys are imported from the verified tree
/// after the check instead.
fn keys_importable_before_verification(
    repo_config: &types::RepoConfig,
    authorities: &[String]
) -> types::RepoConfig {
    let mut filtered = repo_config.clone();
    if authorities.is_empty() {
        return filtered;
    }
    filtered.pgp.retain(|key| {
        key.key.len() == 40
            && key.key.chars().all(|c| c.is_ascii_hexdigit())
            && authorities.iter().any(|authority| {
                authority.replace(' ', "").eq_ignore_ascii_case(&key.key)
            })
    });
    filtered
}

/// Obtains the registry's content tree at `target_dir`, choosing between the
/// `.zrepo` snapshot transport and the Git clone transport.
///
/// A registry configured by the URL of its `repo.yaml` document is resolved
/// from that document first, because the document names both the handle and the
/// transport. If it advertises `zrepo:` links the snapshot is used; otherwise
/// its `git:` links are used, which keeps every existing registry working
/// through exactly the same code path as before.
///
/// The registry's configured URL is never changed: a mirror or a Git
/// fallback that served this sync is used for this sync only.
///
/// # Errors
///
/// Returns an error if the content cannot be obtained by any transport.
fn fetch_registry_content(
    reg: &types::Registry,
    target_dir: &Path,
    db_root: &Path,
    verbose: bool,
    fallback: bool,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) -> Result<RegistrySource> {
    let is_local = Path::new(&reg.url).is_dir();

    // Offline, nothing can be fetched: the copy on disk is the answer,
    // whatever transport produced it. Going on would run the Git path on a
    // snapshot tree, fail its signature check, and remove the tree.
    if offline::is_offline() && !is_local {
        if target_dir.exists() {
            if verbose {
                println!(
                    "{}",
                    format!(
                        "Zoi is offline. Using the copy of registry '{}' on \
                         disk.",
                        reg.handle
                    )
                    .yellow()
                );
            }
            return Ok(RegistrySource::Cached);
        }
        return Err(anyhow!(
            "Cannot sync registry '{}': Zoi is offline and the registry has \
             not been downloaded yet.",
            reg.handle
        ));
    }

    // A `repo.yaml` URL is the canonical identity of a non-Git registry and
    // the only place its `zrepo:` links can come from, so fetch it up front.
    let published_config: Option<types::RepoConfig> =
        if is_repo_yaml_url(&reg.url) {
            match fetch_repo_config_over_http(&reg.url) {
                Ok(rc) => Some(rc),
                Err(e) => {
                    if verbose {
                        println!(
                            "{} Could not refresh repo.yaml from {}: {}",
                            "Warning:".yellow(),
                            reg.url.yellow(),
                            e
                        );
                    }
                    // Fall back to the previously synced copy so an
                    // unreachable manifest does not block the sync.
                    config::read_repo_config(target_dir).ok()
                }
            }
        } else {
            None
        };

    let authorities = reg.authorities.clone().unwrap_or_default();

    if let Some(repo_config) = &published_config {
        let zrepo_links = zrepo::candidate_links(repo_config);
        if !zrepo_links.is_empty() {
            // Import the registry's PGP keys before the snapshot is fetched:
            // verifying its signature requires them in the keyring. Only keys
            // that cannot vouch for a forged snapshot are taken from the
            // unverified document (see the function).
            sync_pgp_keys(
                &keys_importable_before_verification(repo_config, &authorities),
                verbose,
                pb
            );

            if let Some(p) = pb {
                p.set_message(format!(
                    "Fetching snapshot for {}",
                    reg.handle.cyan()
                ));
            }

            match zrepo::sync_zrepo(
                &zrepo_links,
                db_root,
                &reg.handle,
                target_dir,
                &authorities,
                pb,
                verbose
            ) {
                Ok(hash) => return Ok(RegistrySource::Zrepo { hash }),
                Err(e) => {
                    // A registry that publishes a broken or unreachable
                    // snapshot is still usable through its Git repository, so
                    // try that before giving up. The failure is always
                    // reported: a silently downgraded sync would hide a broken
                    // publishing pipeline.
                    if !fallback || repo_config.git.is_empty() {
                        return Err(e);
                    }

                    let msg = format!(
                        "{} Could not fetch the registry snapshot: {}. \
                         Falling back to the Git repository.",
                        "Warning:".yellow(),
                        e
                    );
                    if let Some(p) = pb {
                        p.println(&msg);
                    } else {
                        eprintln!("{msg}");
                    }
                }
            }
        }
    }

    // Git transport. A published `repo.yaml` supplies the clone URLs; a plain
    // Git URL registry clones itself.
    let mut candidate_urls = vec![reg.url.clone()];

    if let Some(repo_config) = &published_config {
        candidate_urls.clear();
        for git_link in &repo_config.git {
            if !candidate_urls.contains(&git_link.url) {
                candidate_urls.push(git_link.url.clone());
            }
        }
        if candidate_urls.is_empty() {
            return Err(anyhow!(
                "Registry '{}' publishes neither 'zrepo' nor 'git' links in \
                 its repo.yaml, so there is nothing to sync.",
                reg.handle
            ));
        }
    } else if fallback
        && target_dir.exists()
        && let Ok(repo_config) = config::read_repo_config(target_dir)
    {
        for git_link in
            repo_config.git.iter().filter(|g| g.link_type == "mirror")
        {
            if git_link.url != reg.url
                && !candidate_urls.contains(&git_link.url)
            {
                candidate_urls.push(git_link.url.clone());
            }
        }
    }

    if is_local {
        return sync_git_candidates(
            &candidate_urls,
            target_dir,
            verbose,
            m,
            pb
        )
        .map(|()| RegistrySource::Git {
            pre_sync_head: None,
            fresh: false
        });
    }

    // What is at the target may not be a Git clone of this registry: a
    // `.zrepo` snapshot tree, or a link to a local registry (the user's own
    // checkout). Git must never run there (`git pull` in a directory that is
    // not a repository walks up to any repository above it), so the clone is
    // made next to it, verified, and only then swapped in.
    let occupied = target_dir.exists() || target_dir.is_symlink();
    let is_own_clone = !target_dir.is_symlink()
        && target_dir.join(".git").exists()
        && Repository::open(target_dir).is_ok();
    if occupied && !is_own_clone {
        let staging = target_dir.with_extension("zoi-git");
        if staging.exists() || staging.is_symlink() {
            remove_path(&staging)?;
        }
        if let Err(e) =
            sync_git_candidates(&candidate_urls, &staging, verbose, m, pb)
        {
            let _ = remove_path(&staging);
            return Err(e);
        }
        if !authorities.is_empty()
            && let Err(e) =
                verify_registry_signature(&staging, &authorities, verbose)
        {
            let _ = remove_path(&staging);
            return Err(e);
        }
        if let Err(e) = zrepo::swap_into_place(&staging, target_dir) {
            let _ = remove_path(&staging);
            return Err(e);
        }
        return Ok(RegistrySource::Git {
            pre_sync_head: None,
            fresh: false
        });
    }

    // Captured before the pull so a failed signature check can roll back to
    // the last known-good commit.
    let pre_sync_head = match Repository::open(target_dir) {
        Ok(repo) => repo.head().ok().and_then(|head| head.target()),
        Err(_) => None
    };
    let fresh = !occupied;

    sync_git_candidates(&candidate_urls, target_dir, verbose, m, pb)?;
    Ok(RegistrySource::Git {
        pre_sync_head,
        fresh
    })
}

/// Removes `path`: a link itself (never what it points to), else the
/// directory tree.
fn remove_path(path: &Path) -> std::io::Result<()> {
    if path.is_symlink() || path.is_file() {
        fs::remove_file(path)
    } else {
        fs::remove_dir_all(path)
    }
}

/// Clones or pulls the registry at `dir` from the first of `urls` that
/// works.
///
/// # Errors
///
/// Returns the last error if every URL fails.
fn sync_git_candidates(
    urls: &[String],
    dir: &Path,
    verbose: bool,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) -> Result<()> {
    let mut last_error = None;
    for url in urls {
        match try_sync_at_path(url, dir, verbose, m, pb) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let msg = format!("Sync with {} failed: {}", url.yellow(), e);
                if let Some(p) = pb {
                    p.println(&msg);
                } else if let Some(m_ref) = m {
                    let _ = m_ref.println(&msg);
                } else {
                    eprintln!("{msg}");
                }
                last_error = Some(e);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("All sync candidates failed.")))
}

/// Synchronizes a single registry (default or added) with its remote source.
///
/// Logic Flow:
/// - Handle Resolution: If the handle is missing, it resolves it from the
///   remote `repo.yaml`.
/// - Transport Selection: A registry publishing `zrepo:` links is synced from
///   its `.zrepo` snapshot (using a `.zdelta` patch when one is available);
///   otherwise its Git repository is cloned or pulled, trying mirrors defined
///   in the `repo.yaml` if the primary fails.
/// - Signature Verification: Git registries verify the signature of the latest
///   commit; `.zrepo` registries verify the signature of the snapshot.
/// - Key Sync: Automatically imports PGP keys defined in the registry's
///   `repo.yaml`.
/// - Indexing: Triggers `refresh_registry_db` to update the local `SQLite`
///   cache, skipped when the snapshot is byte-identical to the indexed one.
fn sync_registry(
    mut reg: types::Registry,
    db_root: &Path,
    verbose: bool,
    fallback: bool,
    m: Option<&MultiProgress>
) -> Result<(types::Registry, bool)> {
    let mut reg_changed = false;

    let pb = if !verbose && let Some(m_ref) = m {
        let p = m_ref.add(ProgressBar::new(0));
        p.set_style(
            ProgressStyle::default_bar()
                .template(
                    "{spinner:.green} [{elapsed_precise}] {msg:30.cyan} \
                     [{bar:40.cyan/blue}] {percent}%"
                )?
                .progress_chars("#>-")
        );
        p.enable_steady_tick(std::time::Duration::from_millis(120));
        Some(p)
    } else {
        None
    };

    if reg.handle.is_empty() {
        if let Some(p) = &pb {
            p.set_message(format!("Fetching handle for {}", reg.url.cyan()));
        }
        let handle = fetch_handle_for_url(&reg.url, verbose)?;
        reg.handle = handle;
        reg_changed = true;
    }

    // Handles stored in the config may predate validation (or have been
    // edited by hand); never join an unvalidated handle onto the db root.
    if let Err(e) = core_utils::validate_registry_handle(&reg.handle) {
        if let Some(p) = &pb {
            p.abandon_with_message("Sync failed.".red().to_string());
        }
        return Err(anyhow!("Cannot sync registry '{}': {e}", reg.url));
    }

    let target_dir = db_root.join(&reg.handle);
    let pb_ref = pb.as_ref();

    let source = match fetch_registry_content(
        &reg,
        &target_dir,
        db_root,
        verbose,
        fallback,
        m,
        pb_ref
    ) {
        Ok(source) => source,
        Err(e) => {
            if let Some(p) = &pb {
                p.abandon_with_message("Sync failed.".red().to_string());
            }
            return Err(e);
        }
    };

    let is_local = Path::new(&reg.url).is_dir();

    // Offline with a usable copy already on disk: nothing was fetched, so
    // there is nothing to verify, re-import, or re-index. Leave the registry
    // exactly as it is, only building its index if it has none (removed, or
    // never written).
    if matches!(source, RegistrySource::Cached) {
        if !db_root.join(format!("{}.db", reg.handle)).exists() {
            refresh_registry_db(
                &reg.handle,
                &target_dir,
                db_root,
                m,
                verbose,
                pb_ref
            )?;
        }
        if let Some(p) = pb {
            p.finish_with_message(format!("Cached {}", reg.handle.cyan()));
        }
        return Ok((reg, reg_changed));
    }

    if let RegistrySource::Git {
        pre_sync_head,
        fresh
    } = &source
        && !is_local
        && let Some(authorities) = &reg.authorities
        && let Err(e) =
            verify_registry_signature(&target_dir, authorities, verbose)
    {
        let rollback_msg = if let Some(oid) = pre_sync_head {
            if let Ok(repo) = Repository::open(&target_dir) {
                if let Ok(object) = repo.find_object(*oid, None) {
                    let mut checkout = CheckoutBuilder::new();
                    checkout.force();
                    if repo
                        .reset(&object, ResetType::Hard, Some(&mut checkout))
                        .is_ok()
                    {
                        "Rolled back to previous signed commit.".to_string()
                    } else {
                        "Failed to rollback. Repository may be in an \
                         inconsistent state."
                            .to_string()
                    }
                } else {
                    "Could not find previous HEAD object.".to_string()
                }
            } else {
                "Could not open repository for rollback.".to_string()
            }
        } else if *fresh && Repository::open(&target_dir).is_ok() {
            // Only a clone this sync created is removed; anything else at
            // the target was there before and is not Zoi's to delete.
            let _ = fs::remove_dir_all(&target_dir);
            "Removed unsigned clone.".to_string()
        } else {
            "Left the registry as it was.".to_string()
        };

        let msg = format!(
            "Security: Registry signature check failed for {}: {}. {}",
            reg.url.red(),
            e,
            rollback_msg.yellow(),
        );
        if let Some(m_ref) = m {
            m_ref.println(&msg)?;
        } else {
            eprintln!("{msg}");
        }
        return Err(e);
    }

    if !is_local {
        sync_pgp_keys_at_path(&target_dir, verbose, pb_ref)?;
    }

    // A `.zrepo` snapshot that is byte-identical to the one the local index
    // was built from cannot change any metadata, so the expensive re-parse of
    // every `.pkg.lua` is skipped.
    let snapshot_unchanged = match &source {
        RegistrySource::Zrepo { hash } => {
            match db::open_connection_in(db_root, &reg.handle) {
                Ok(conn) => {
                    let indexed =
                        db::get_meta(&conn, zrepo::ZREPO_HASH_META_KEY)
                            .ok()
                            .flatten();
                    indexed.as_deref() == Some(hash.as_str())
                }
                Err(_) => false
            }
        }
        RegistrySource::Git { .. } | RegistrySource::Cached => false
    };

    if snapshot_unchanged {
        if verbose {
            println!(
                "{}",
                "Registry snapshot is unchanged; keeping the existing index."
                    .green()
            );
        }
    } else {
        let mut db_downloaded = false;
        // A pre-indexed database is a binary blob that the registry's
        // signature only covers through the `db_hash` digest in repo.yaml.
        // For a registry with configured authorities, a database without that
        // digest would bypass the signature check entirely, so the index is
        // rebuilt locally from the verified content instead.
        let registry_is_signed =
            reg.authorities.as_ref().is_some_and(|a| !a.is_empty());
        let repo_config = config::read_repo_config(&target_dir).ok();
        let db_hash = repo_config.as_ref().and_then(|c| c.db_hash.clone());
        if registry_is_signed
            && db_hash.is_none()
            && repo_config.as_ref().is_some_and(|c| c.db.is_some())
            && verbose
        {
            println!(
                "Registry '{}' is signed but publishes no db_hash; building \
                 the index locally instead of downloading an unverifiable \
                 pre-indexed database.",
                reg.handle
            );
        }
        if !is_local
            && (!registry_is_signed || db_hash.is_some())
            && let Some(repo_config) = &repo_config
            && let Some(db_url_template) = &repo_config.db
        {
            let platform = core_utils::get_platform().unwrap_or_default();
            let db_url = install_util::resolve_url_placeholders(
                db_url_template,
                "",
                "",
                zoi_core::version::FullVersion::new(0, "", ""),
                &platform
            );

            let db_path = db_root.join(format!("{}.db", reg.handle));
            {
                if let Some(p) = pb_ref {
                    p.set_message("Downloading pre-indexed DB...");
                } else if verbose {
                    println!("Downloading pre-indexed DB from {db_url}...");
                }
                if let Some(parent) = db_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }

                let temp_db_path = db_path.with_extension("db.tmp");
                if install_util::download_file_with_progress(
                    &db_url,
                    &temp_db_path,
                    pb_ref,
                    None
                )
                .is_ok()
                {
                    if let Some(expected) = &db_hash
                        && let Err(e) =
                            verify_db_digest(&temp_db_path, expected)
                    {
                        eprintln!(
                            "{}: Pre-indexed database for '{}' failed \
                             verification ({e}); building the index locally.",
                            "Warning".yellow(),
                            reg.handle
                        );
                        let _ = fs::remove_file(&temp_db_path);
                    } else {
                        // No connection may stay open on the file replaced.
                        db::close_cached_connections();
                        if fs::rename(&temp_db_path, &db_path).is_ok() {
                            db_downloaded = true;
                            if verbose {
                                println!(
                                    "Successfully downloaded pre-indexed DB."
                                );
                            }
                        }
                    }
                } else {
                    let _ = fs::remove_file(&temp_db_path);
                }
            }
        }

        if !db_downloaded {
            refresh_registry_db(
                &reg.handle,
                &target_dir,
                db_root,
                m,
                verbose,
                pb_ref
            )?;
        }

        // Record which snapshot the index now reflects, so the next sync can
        // detect a no-op update.
        if let RegistrySource::Zrepo { hash } = &source
            && let Ok(conn) = db::open_connection_in(db_root, &reg.handle)
        {
            let _ = db::set_meta(&conn, zrepo::ZREPO_HASH_META_KEY, hash);
        }
    }

    if let Ok(repo_config) = config::read_repo_config(&target_dir) {
        if !is_local && pin_registry_keys(&mut reg, &repo_config, pb.as_ref()) {
            reg_changed = true;
        }
        if repo_config.advisory_prefix != reg.advisory_prefix {
            reg.advisory_prefix = repo_config.advisory_prefix;
            reg_changed = true;
        }
    }

    if let Some(p) = pb {
        p.finish_with_message(format!("Synced {}", reg.handle.cyan()));
    }

    Ok((reg, reg_changed))
}

/// Pins the keys a registry's `repo.yaml` lists as its package signing keys
/// (`signing_keys`), by fingerprint, the first time it is synced with keys:
/// from then on its archives must carry a signature by one of them (see the
/// installer), and a later change to `repo.yaml` does not change whom Zoi
/// trusts. They are not `authorities`, which would also require its Git
/// commits to be signed. Returns whether `reg` changed.
///
/// A registry that already has trusted keys (signing keys or authorities)
/// keeps them; a listed key that is not among them is reported, since
/// archives signed only by it will be refused. Re-adding the registry (`zoi
/// sync remove`, `zoi sync add`) pins its current keys. Only keys in the
/// keyring count (`sync_pgp_keys` imported them before), looked up by the name
/// `repo.yaml` gives them.
pub fn pin_registry_keys(
    reg: &mut types::Registry,
    repo_config: &types::RepoConfig,
    pb: Option<&ProgressBar>
) -> bool {
    let say = |message: String| {
        if let Some(p) = pb {
            p.println(message);
        } else {
            println!("{message}");
        }
    };
    let listed: Vec<(String, String)> = repo_config
        .pgp
        .iter()
        .filter_map(|key| {
            let cert = pgp::get_certs_by_name_or_fingerprint(
                std::slice::from_ref(&key.name)
            )
            .ok()?
            .into_iter()
            .next()?;
            Some((key.name.clone(), cert.fingerprint().to_hex()))
        })
        .collect();
    if listed.is_empty() {
        return false;
    }
    let trusted: Vec<&String> = reg
        .authorities
        .iter()
        .chain(reg.signing_keys.iter())
        .flatten()
        .collect();
    if !trusted.is_empty() {
        for (name, fingerprint) in &listed {
            let is_trusted = trusted.iter().any(|t| {
                *t == name
                    || t.replace(' ', "").eq_ignore_ascii_case(fingerprint)
            });
            if !is_trusted {
                say(format!(
                    "{} Registry '{}' lists key '{name}' ({fingerprint}), \
                     which is not one of its trusted keys: archives signed \
                     only by it will be refused. If the registry changed its \
                     key, re-add it to trust its current keys.",
                    "Warning:".yellow(),
                    reg.handle
                ));
            }
        }
        return false;
    }
    say(format!(
        "{} Registry '{}' signs its packages; trusting its keys from now on:",
        "::".bold().blue(),
        reg.handle
    ));
    for (name, fingerprint) in &listed {
        say(format!("   {name} {fingerprint}"));
    }
    reg.signing_keys = Some(
        listed
            .into_iter()
            .map(|(_, fingerprint)| fingerprint)
            .collect()
    );
    true
}

/// Collects the `mirror` Git URLs advertised by a registry's `repo.yaml`.
///
/// The previously synced copy at `target_dir` is preferred; otherwise the
/// document is fetched from `url` (unless Zoi is offline). The primary `url`
/// itself is never returned.
fn registry_mirror_urls(url: &str, target_dir: &Path) -> Vec<String> {
    let repo_config = config::read_repo_config(target_dir).ok().or_else(|| {
        if offline::is_offline() {
            return None;
        }
        fetch_repo_yaml_content(url)
            .ok()
            .and_then(|c| serde_yaml::from_str::<types::RepoConfig>(&c).ok())
    });
    let mut mirrors: Vec<String> = Vec::new();
    if let Some(repo_config) = repo_config {
        for link in repo_config.git {
            if link.link_type == "mirror"
                && link.url != url
                && !mirrors.contains(&link.url)
            {
                mirrors.push(link.url);
            }
        }
    }
    mirrors
}

/// Makes `target` a private copy of the local registry at `source`: a Git
/// clone when `source` is a repository (so a revision can be checked out
/// without touching `source`), else a copy of the directory. Whatever was
/// at `target` before is replaced; a link there is removed, never followed.
///
/// # Errors
///
/// Returns an error if the copy or clone fails.
fn copy_local_registry(source: &Path, target: &Path) -> Result<()> {
    if target.exists() || target.is_symlink() {
        remove_path(target)?;
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if source.join(".git").exists() {
        let output = Command::new("git")
            .arg("clone")
            .arg("--quiet")
            .arg("--")
            .arg(source)
            .arg(target)
            .output()
            .map_err(|e| anyhow!("Failed to run git clone: {e}"))?;
        if !output.status.success() {
            return Err(anyhow!(
                "Failed to clone local registry {}: {}",
                source.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        return Ok(());
    }
    core_utils::copy_dir_all(source, target).map_err(|e| {
        anyhow!("Failed to copy local registry {}: {e}", source.display())
    })
}

/// Performs a project-local sync of registries.
///
/// In Specification v2, projects can have their own isolated package databases
/// stored in `./.zoi/pkgs/db`. This ensures that a project's dependencies
/// are reproducible and independent of the user's global registry state.
/// # Errors
///
/// Returns an error if the sync process fails.
pub fn run_local(
    verbose: bool,
    fallback: bool,
    force: bool,
    frozen: bool
) -> Result<()> {
    let _caches = RunCacheReset::new();
    let local_db_root = zoi_core::sysroot::apply_sysroot(
        std::env::current_dir()?
            .join(".zoi")
            .join("pkgs")
            .join("db")
    );
    fs::create_dir_all(&local_db_root)?;

    // The revision is `None` when the project names none: a Git registry
    // then checks out `main`, a plain local directory is used as it is.
    let registries: Vec<(String, String, Option<String>)> = if frozen {
        let lockfile = zoi_project::lockfile::read_zoi_lock()?;
        lockfile
            .registries
            .into_iter()
            .map(|(handle, lr)| (handle, lr.url, Some(lr.revision)))
            .collect()
    } else {
        let project = zoi_project::config::load()?;

        project
            .registries
            .into_iter()
            .map(|(handle, spec)| (handle, spec.url, spec.revision))
            .collect()
    };

    if registries.is_empty() {
        println!("{} No registries found in zoi.lua.", "::".bold().yellow());
        return Ok(());
    }

    let m = if verbose {
        None
    } else {
        Some(MultiProgress::new())
    };

    let results: Vec<((String, String), String)> = registries
        .into_par_iter()
        .map(|(handle, url, requested_revision)| {
            let revision = requested_revision
                .clone()
                .unwrap_or_else(|| "main".to_string());
            // Handles and revisions come from zoi.lua / zoi.lock, which may be
            // part of an untrusted checkout.
            core_utils::validate_registry_handle(&handle).map_err(|e| {
                anyhow!("Invalid registry handle in project configuration: {e}")
            })?;
            if revision.starts_with('-') {
                return Err(anyhow!(
                    "Invalid revision '{revision}' for registry '{handle}': \
                     revisions must not start with '-'."
                ));
            }

            let target_dir = local_db_root.join(&handle);

            if force && (target_dir.exists() || target_dir.is_symlink()) {
                remove_path(&target_dir)?;
            }

            let local_source = Path::new(&url).is_dir();
            if local_source {
                // A registry in a local directory is copied, never linked:
                // checking out the project's revision must not move the
                // user's own checkout.
                copy_local_registry(Path::new(&url), &target_dir)?;
            } else if let Err(primary_error) =
                try_sync_at_path(&url, &target_dir, verbose, m.as_ref(), None)
            {
                if !fallback {
                    return Err(primary_error);
                }
                let mirrors = registry_mirror_urls(&url, &target_dir);
                if mirrors.is_empty() {
                    return Err(primary_error);
                }
                eprintln!(
                    "{} Sync of registry '{handle}' from {} failed: \
                     {primary_error}. Trying mirrors...",
                    "Warning:".yellow(),
                    url.yellow()
                );
                let mut synced = false;
                let mut last_error = primary_error;
                for mirror in mirrors {
                    match try_sync_at_path(
                        &mirror,
                        &target_dir,
                        verbose,
                        m.as_ref(),
                        None
                    ) {
                        Ok(()) => {
                            synced = true;
                            break;
                        }
                        Err(e) => {
                            eprintln!(
                                "{} Mirror {} failed: {e}",
                                "Warning:".yellow(),
                                mirror.yellow()
                            );
                            last_error = e;
                        }
                    }
                }
                if !synced {
                    return Err(last_error);
                }
            }

            let is_git_tree = target_dir.join(".git").exists();
            if local_source
                && !is_git_tree
                && requested_revision.as_deref().is_some_and(|r| !r.is_empty())
            {
                return Err(anyhow!(
                    "Registry '{handle}' is a local directory that is not a \
                     Git repository, so revision '{revision}' cannot be \
                     checked out."
                ));
            }
            if !revision.is_empty() && is_git_tree {
                if verbose {
                    println!(
                        "  Checking out revision '{revision}' for registry \
                         '{handle}'..."
                    );
                }
                // `<rev> --` makes git treat the argument strictly as a
                // revision, never as an option or a pathspec.
                let status = Command::new("git")
                    .arg("-C")
                    .arg(&target_dir)
                    .arg("checkout")
                    .arg(&revision)
                    .arg("--")
                    .stdout(if verbose {
                        Stdio::inherit()
                    } else {
                        Stdio::null()
                    })
                    .stderr(if verbose {
                        Stdio::inherit()
                    } else {
                        Stdio::null()
                    })
                    .status()
                    .map_err(|e| anyhow!("Failed to run git checkout: {e}"))?;
                if !status.success() {
                    return Err(anyhow!(
                        "Failed to checkout revision '{revision}' for \
                         registry '{handle}'"
                    ));
                }
            }

            refresh_registry_db(
                &handle,
                &target_dir,
                &local_db_root,
                m.as_ref(),
                verbose,
                None
            )?;

            let resolved_hash = if frozen {
                revision.clone()
            } else if let Ok(repo) = git2::Repository::open(&target_dir) {
                repo.head()
                    .ok()
                    .and_then(|h| h.target().map(|oid| oid.to_string()))
                    .unwrap_or(revision.clone())
            } else {
                // A plain directory has no revision to pin.
                requested_revision.clone().unwrap_or_default()
            };

            Ok(((handle, url), resolved_hash))
        })
        .collect::<Result<Vec<_>>>()?;

    if !frozen {
        let mut lockfile = zoi_project::lockfile::read_zoi_lock()?;
        for ((handle, url), revision) in results {
            lockfile
                .registries
                .insert(handle, types::LockRegistryV2 { revision, url });
        }
        lockfile.version = "2".to_string();
        zoi_project::lockfile::write_zoi_lock(&mut lockfile)?;
    }

    println!("{} Local sync complete.", "::".bold().blue());
    Ok(())
}

/// Drops the run-scoped caches (pooled database connections, parsed
/// configuration and recipes, resolved sources) when created and when
/// dropped, so a sync neither replaces a database under an open connection
/// nor leaves lookups later in the run reading what it replaced.
struct RunCacheReset;

impl RunCacheReset {
    /// Drops the caches and returns the guard that drops them again.
    fn new() -> Self {
        db::close_cached_connections();
        core_utils::invalidate_run_caches();
        Self
    }
}

impl Drop for RunCacheReset {
    fn drop(&mut self) {
        db::close_cached_connections();
        core_utils::invalidate_run_caches();
    }
}

/// The database root a global sync writes to: `ZOI_DB_DIR` when it is set
/// and no scope was asked for (as package resolution reads it), else the
/// scope's database directory. Never a project's `.zoi/pkgs/db`: that one
/// belongs to `zoi sync --local`.
///
/// # Errors
///
/// Returns an error if the database directory cannot be determined.
pub fn global_db_root(scope: Option<types::Scope>) -> Result<PathBuf> {
    if scope.is_none()
        && let Some(dir) = core_utils::db_dir_override()
    {
        return Ok(dir);
    }
    core_utils::get_db_base_dir(
        scope.unwrap_or_else(core_utils::default_db_scope)
    )
}

/// Clears the keyring set for `zoi sync --output` when dropped, however the
/// sync ends.
struct KeyringOverride;

impl KeyringOverride {
    /// Makes `dir` the keyring until the guard is dropped.
    fn set(dir: PathBuf) -> Self {
        pgp::set_pgp_dir_override(Some(dir));
        Self
    }
}

impl Drop for KeyringOverride {
    fn drop(&mut self) {
        pgp::set_pgp_dir_override(None);
    }
}

/// Syncs every configured registry into the package set at `dir` instead
/// of this machine's database: the registries into `<dir>/db`, their keys
/// into `<dir>/keys`, and the manifest (see [`offline_set`]). Nothing of
/// the machine's own is changed: its databases, keyring and configuration
/// (keys a registry would get pinned are recorded in the manifest). A
/// registry that is a local directory is copied, not linked. The archives
/// and packages a set already lists are kept.
///
/// # Errors
///
/// Returns an error if a registry cannot be synced or the set written.
pub fn sync_to_dir(
    dir: &Path,
    verbose: bool,
    fallback: bool
) -> Result<offline_set::Manifest> {
    let _caches = RunCacheReset::new();
    let merged_config = config::read_config()?;
    let db_root = dir.join(offline_set::DB_DIR);
    fs::create_dir_all(&db_root)?;
    let keys = dir.join(offline_set::KEYS_DIR);
    fs::create_dir_all(&keys)?;
    let _keyring = KeyringOverride::set(keys);
    // The authorities' keys, which verify the registries, go with the set.
    pgp::ensure_builtin_keys()?;

    let mut manifest = if offline_set::is_set(dir) {
        offline_set::read_manifest(dir)?
    } else {
        offline_set::Manifest::new()
    };
    manifest.registries.clear();
    manifest.platform = core_utils::get_platform().unwrap_or_default();
    manifest.zoi_version = env!("CARGO_PKG_VERSION").to_string();

    let mut registries = Vec::new();
    if let Some(default_reg) = &merged_config.default_registry {
        registries.push((default_reg.clone(), true));
    }
    for reg in &merged_config.added_registries {
        registries.push((reg.clone(), false));
    }
    println!(
        "{} Syncing registries into {}...",
        "::".bold().blue(),
        db_root.display()
    );
    let m = if verbose {
        None
    } else {
        Some(MultiProgress::new())
    };
    for (reg, is_default) in registries {
        let (synced, _) =
            sync_registry(reg, &db_root, verbose, fallback, m.as_ref())?;
        let handle = synced.handle.clone();
        let tree = db_root.join(&handle);
        if tree.is_symlink() {
            // A link into this machine would be dangling elsewhere.
            let source = fs::canonicalize(&tree)?;
            fs::remove_file(&tree)?;
            core_utils::copy_dir_all(&source, &tree)?;
        }
        let transport = offline_set::transport_of(&db_root, &handle);
        let snapshot_sha512 = (transport == offline_set::Transport::Zrepo)
            .then(|| fs::read(zrepo::base_artifact_path(&db_root, &handle)))
            .transpose()?
            .map(|bytes| zrepo::hash_bytes(&bytes));
        manifest.registries.push(offline_set::SetRegistry {
            handle,
            url: synced.url.clone(),
            default: is_default,
            transport,
            authorities: synced.authorities.clone(),
            signing_keys: synced.signing_keys.clone(),
            snapshot_sha512
        });
    }
    // Their journals are folded into the indexes, so the set is whole.
    db::close_cached_connections();
    offline_set::write_manifest(dir, &manifest)?;
    Ok(manifest)
}

/// Copies what a sync learned about `synced` (its handle, its pinned
/// signing keys, its advisory prefix) into `entry`, the user's own entry
/// for the same registry. Nothing else is written back: the URL, the
/// authorities and everything a system, project or built-in configuration
/// contributed stay where they came from.
fn record_sync_result(entry: &mut types::Registry, synced: &types::Registry) {
    if entry.handle.is_empty() {
        entry.handle.clone_from(&synced.handle);
    }
    if synced.signing_keys.is_some() {
        entry.signing_keys.clone_from(&synced.signing_keys);
    }
    entry.advisory_prefix.clone_from(&synced.advisory_prefix);
}

/// The primary entry point for synchronizing Zoi registries and system state.
///
/// This function:
/// - Synchronizes every registry the merged configuration (system, user and
///   project, with the built-in default) names, honouring system policy.
/// - Updates local `SQLite` indexes.
/// - Detects the available package managers and records them apart from the
///   configuration.
/// - Synchronizes the remote security policy if configured.
///
/// What a sync learns about a registry (its handle, its pinned keys) is
/// written back to the user's configuration only for registries the user
/// configured; nothing else in it is changed.
/// # Errors
///
/// Returns an error if the sync process fails.
pub fn run(
    verbose: bool,
    fallback: bool,
    no_pm: bool,
    force: bool,
    scope: Option<types::Scope>
) -> Result<()> {
    let _caches = RunCacheReset::new();
    let merged_config = config::read_config()?;
    if force {
        println!(
            "{} Force sync: removing existing databases and re-syncing from \
             scratch...",
            "::".bold().yellow()
        );
    }

    let effective_scope = scope.unwrap_or_else(core_utils::default_db_scope);
    let db_root = global_db_root(scope)?;

    if (merged_config.protect_db || force) && db_root.exists() {
        if verbose || force {
            println!("Making package database writable...");
        }
        if let Err(e) = core_utils::set_path_writable(&db_root) {
            eprintln!("Warning: could not make db writable: {e}");
        }
    }

    let mut registries_to_sync = Vec::new();

    if let Some(default_reg) = &merged_config.default_registry {
        registries_to_sync.push((default_reg.clone(), true));
    }

    for reg in &merged_config.added_registries {
        registries_to_sync.push((reg.clone(), false));
    }

    if force {
        for (reg, _) in &registries_to_sync {
            // An empty handle is resolved during the sync itself; joining it
            // here would point at the db root.
            if reg.handle.is_empty() {
                continue;
            }
            core_utils::validate_registry_handle(&reg.handle).map_err(|e| {
                anyhow!("Cannot force-sync registry '{}': {e}", reg.url)
            })?;
            let db_file = db_root.join(format!("{}.db", reg.handle));
            if db_file.exists() {
                if verbose {
                    println!("Removing database: {}", db_file.display());
                }
                db::close_cached_connections();
                std::fs::remove_file(&db_file)?;
            }
            let clone_dir = db_root.join(&reg.handle);
            if clone_dir.is_symlink() {
                // A local registry: drop the link, never the user's tree.
                std::fs::remove_file(&clone_dir)?;
            } else if clone_dir.exists() {
                if verbose {
                    println!(
                        "Removing clone directory: {}",
                        clone_dir.display()
                    );
                }
                std::fs::remove_dir_all(&clone_dir)?;
            }
        }
    }

    let mut user_config = config::read_user_config()?;
    let mut needs_config_update = false;
    // Every registry configured, by handle, and those synced now: the
    // AppStream catalogs of the first are kept, those of the second
    // installed.
    let configured_handles: Vec<String> = registries_to_sync
        .iter()
        .map(|(reg, _)| reg.handle.clone())
        .filter(|h| !h.is_empty())
        .collect();
    let mut synced_handles: Vec<String> = Vec::new();

    if !registries_to_sync.is_empty() {
        println!("{} Syncing registries...", "::".bold().blue());
        let m = if verbose {
            None
        } else {
            Some(MultiProgress::new())
        };

        let results: Vec<Result<(types::Registry, bool, bool)>> =
            registries_to_sync
                .into_par_iter()
                .map(|(reg, is_default)| {
                    let (synced_reg, changed) = sync_registry(
                        reg,
                        &db_root,
                        verbose,
                        fallback,
                        m.as_ref()
                    )?;
                    Ok((synced_reg, changed, is_default))
                })
                .collect();

        for res in results {
            let (reg, changed, is_default) = res?;
            synced_handles.push(reg.handle.clone());
            if !changed {
                continue;
            }
            let entry = if is_default {
                user_config
                    .default_registry
                    .as_mut()
                    .filter(|entry| entry.url == reg.url)
            } else {
                user_config
                    .added_registries
                    .iter_mut()
                    .find(|entry| entry.url == reg.url)
            };
            if let Some(entry) = entry {
                record_sync_result(entry, &reg);
                needs_config_update = true;
            } else if is_default
                && user_config.default_registry.is_none()
                && user_config.registry.as_deref() == Some(reg.url.as_str())
            {
                // The legacy `registry: <url>` key: record the registry it
                // names in its place, as earlier versions did.
                let mut entry = reg.clone();
                if config::is_official_registry_url(&entry.url) {
                    // Added back from this Zoi's own keys on every read.
                    entry.authorities = None;
                }
                user_config.default_registry = Some(entry);
                user_config.registry = None;
                needs_config_update = true;
            }
        }
    }

    if !no_pm {
        if verbose {
            println!("\n{}", "Detecting package managers...".green());
        }
        let detected = config::DetectedPackageManagers {
            native: core_utils::get_native_package_manager(),
            available: core_utils::get_all_available_package_managers()
        };
        if let Err(e) = config::write_detected_package_managers(&detected) {
            eprintln!("Warning: could not record package managers: {e}");
        }
        // Older versions wrote the detected values into the user's own
        // configuration, where they now read as settings. Values that are
        // exactly what is detected now were almost certainly written that
        // way, so they are removed; anything else is the user's.
        if user_config.package_managers.as_ref() == Some(&detected.available) {
            user_config.package_managers = None;
            needs_config_update = true;
        }
        if user_config.native_package_manager.is_some()
            && user_config.native_package_manager == detected.native
        {
            user_config.native_package_manager = None;
            needs_config_update = true;
        }
    }

    if needs_config_update {
        config::write_user_config(&user_config)?;
    }

    // What software centers show about the registries' applications.
    appstream::sync_catalogs(
        &db_root,
        &synced_handles,
        &configured_handles,
        effective_scope,
        verbose
    );

    let _ = config::sync_remote_policy();

    sync_git_repos(verbose, effective_scope)?;

    if merged_config.protect_db && db_root.exists() {
        if verbose {
            println!("Making package database read-only...");
        }
        if let Err(e) = core_utils::set_path_read_only(&db_root) {
            eprintln!("Warning: could not make db read-only: {e}");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    //! Unit tests for the sync helpers.

    use std::path::Path;
    use std::process::Command;

    use super::{
        advisory_repo, keys_importable_before_verification, parse_hash_file,
        run_non_verbose_at_path, run_quiet_git_at_path
    };

    /// Runs git in `dir`, with a commit date of `date` seconds.
    fn git(dir: &Path, date: u32, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_COMMITTER_DATE", format!("@{date} +0000"))
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn a_rewritten_registry_is_followed_but_never_back_in_time() {
        type Sync = fn(&str, &Path) -> anyhow::Result<()>;
        let syncs: [Sync; 2] = [run_quiet_git_at_path, |url, path| {
            run_non_verbose_at_path(url, path, None, None)
        }];
        for sync in syncs {
            let dir = tempfile::tempdir().expect("a directory");
            let origin = dir.path().join("origin");
            let copy = dir.path().join("copy");
            std::fs::create_dir(&origin).expect("origin");
            let write = |text: &str| {
                std::fs::write(origin.join("a"), text).expect("write");
            };
            let read =
                || std::fs::read_to_string(copy.join("a")).expect("read");

            git(&origin, 1_000_000, &["init", "-q", "-b", "main"]);
            write("one");
            git(&origin, 1_000_000, &["add", "a"]);
            git(&origin, 1_000_000, &["commit", "-qm", "one"]);
            let url = format!("file://{}", origin.display());
            // With git, as libgit2 makes no shallow clone from a local path.
            let copied = copy.to_str().expect("a path in UTF-8");
            git(dir.path(), 1_000_000, &["clone", "-q", &url, copied]);
            assert_eq!(read(), "one");

            write("two");
            git(&origin, 2_000_000, &["commit", "-qam", "two"]);
            sync(&url, &copy).expect("fast-forward");
            assert_eq!(read(), "two");

            write("three");
            git(&origin, 3_000_000, &["commit", "-qa", "--amend", "-m", "3"]);
            sync(&url, &copy).expect("a rewritten history is followed");
            assert_eq!(read(), "three");

            write("old");
            git(&origin, 2_500_000, &["commit", "-qa", "--amend", "-m", "o"]);
            assert!(sync(&url, &copy).is_err(), "an older one is refused");
            assert_eq!(read(), "three");
        }
    }

    #[test]
    fn advisory_repo_drops_the_package_directory() {
        assert_eq!(advisory_repo("core/curl", "curl"), "core");
        assert_eq!(advisory_repo("core/python/six", "six"), "core/python");
        assert_eq!(advisory_repo("curl", "curl"), "");
        assert_eq!(advisory_repo("core", "curl"), "core");
    }

    #[test]
    fn hash_files_are_read_by_archive_name() {
        let a = "a".repeat(128);
        let b = "B".repeat(128);
        let listing = format!("{a}  one-1.0-1-linux-amd64.zpa\n{b}  two.zpa\n");
        assert_eq!(
            parse_hash_file(&listing, Some("two.zpa")),
            Some("b".repeat(128))
        );
        assert_eq!(parse_hash_file(&format!("{a}\n"), None), Some(a));
        assert_eq!(parse_hash_file("not a hash", None), None);
    }

    #[test]
    fn only_authority_fingerprints_are_imported_before_verification() {
        let fingerprint = "0123456789ABCDEF0123456789ABCDEF01234567";
        let repo_config: zoi_core::types::RepoConfig =
            serde_yaml::from_str(&format!(
                "name: r\ndescription: d\npgp:\n  - name: Signer\n    key: \
                 https://example.invalid/key.asc\n  - name: Pinned\n    key: \
                 {fingerprint}\n"
            ))
            .expect("repo.yaml");

        let all = keys_importable_before_verification(&repo_config, &[]);
        assert_eq!(all.pgp.len(), 2, "nothing is verified without authorities");

        let by_name = keys_importable_before_verification(
            &repo_config,
            &["Signer".to_string()]
        );
        assert!(
            by_name.pgp.is_empty(),
            "a key named like an authority could be planted"
        );

        let by_fingerprint = keys_importable_before_verification(
            &repo_config,
            &[fingerprint.to_lowercase()]
        );
        let names: Vec<&str> =
            by_fingerprint.pgp.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, vec!["Pinned"]);
    }
}
