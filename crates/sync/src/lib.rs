//! Registry and repository synchronization logic for Zoi.
//!
//! This crate handles cloning and updating package registries, rebuilding the
//! local `SQLite` metadata cache, and synchronizing external Git repositories.
//!
//! Registry content can arrive either as a Git clone or as a zstd-compressed
//! `.zrepo` snapshot. See the [`zrepo`] module for the snapshot transport and
//! its incremental `.zdelta` updates.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{FetchOptions, Oid, RemoteCallbacks, Repository, StatusOptions};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rayon::prelude::*;
use tempfile::Builder;
use walkdir::WalkDir;
use zoi_core::progress::{self, Code, Phase, State};
use zoi_core::{
    config, offline, pgp, project_trust, types, utils as core_utils
};
use zoi_db as db;
use zoi_install::util as install_util;
use zoi_lua::parser as lua_parser;

pub mod appstream;
mod copy;
mod guard;
pub mod index;
pub mod offline_set;
mod retry;
mod sparing;
pub mod zrepo;

pub use copy::copy_registries;
use guard::{Acceptance, RefusedState, appended};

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
    let mut cmd = zoi_core::git::command();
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
///
/// `source` says where recipes unchanged since an earlier sync come from.
/// Returns until when (in seconds since the Unix epoch) the index stands for
/// this tree without another look: until its archive lookups expire, or not
/// at all when something could not be read or looked up.
fn refresh_registry_db(
    registry_handle: &str,
    registry_path: &Path,
    db_root: &Path,
    source: &IndexSource,
    m: Option<&MultiProgress>,
    verbose: bool,
    pb: Option<&ProgressBar>
) -> Result<i64> {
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

    let client = if matches!(source, IndexSource::Recorded(_)) {
        // An offline package set is opened without a network.
        None
    } else if has_size_tpl || has_files_tpl || has_hash_tpl || has_deps_tpl {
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
    let cache = match source {
        IndexSource::Cache => db::load_index_cache(&conn).unwrap_or_default(),
        IndexSource::Scratch | IndexSource::Recorded(_) => HashMap::new()
    };
    let recorded = match source {
        IndexSource::Recorded(entries) => Some(*entries),
        IndexSource::Cache | IndexSource::Scratch => None
    };
    let now = now_secs();
    let retries = retry::Retries::new(retry::Policy::SYNC);
    let ctx = IndexContext {
        registry_path,
        client,
        retries: &retries,
        repo_config: repo_config.as_ref(),
        platform: &platform,
        published: published.as_ref(),
        recorded
    };

    let outcomes: Vec<Result<(db::IndexCacheEntry, bool)>> = pkg_files
        .par_iter()
        .map(|path| {
            if let Some(p) = pb {
                p.inc(1);
            }
            index_recipe(&ctx, path, &cache, now)
                .map_err(|e| anyhow!("{}: {e:#}", path.display()))
        })
        .collect();
    let mut unread_recipes: Vec<String> = Vec::new();
    let mut indexed: Vec<(db::IndexCacheEntry, bool)> = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(entry) => indexed.push(entry),
            Err(e) => unread_recipes.push(e.to_string())
        }
    }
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

    let advisories: Vec<Result<(types::Advisory, String)>> = sec_files
        .par_iter()
        .map(|path| {
            read_advisory(registry_path, path)
                .map_err(|e| anyhow!("{}: {e:#}", path.display()))
        })
        .collect();
    let mut unread_advisories: Vec<String> = Vec::new();
    let mut parsed_advisories: Vec<(types::Advisory, String)> = Vec::new();
    for advisory in advisories {
        match advisory {
            Ok(advisory) => parsed_advisories.push(advisory),
            Err(e) => unread_advisories.push(e.to_string())
        }
    }
    for (what, errors) in [
        ("package recipe(s)", &unread_recipes),
        ("security advisory file(s)", &unread_advisories)
    ] {
        report_unread(registry_handle, what, errors, verbose, m, pb);
    }
    let valid_until = if unread_recipes.is_empty()
        && unread_advisories.is_empty()
    {
        entries
            .iter()
            .map(|entry| {
                if entry.complete {
                    entry.fetched_at.saturating_add(INDEX_CACHE_MAX_AGE_SECS)
                } else {
                    0
                }
            })
            .min()
            .unwrap_or(i64::MAX)
    } else {
        0
    };

    let tx = conn.transaction()?;

    // Without a cache (first sync, an index written by an older Zoi, or one
    // that is to be made again) the existing rows cannot be trusted to match
    // their recipes: start over.
    if cache.is_empty() {
        db::clear_registry(&tx)?;
    }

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
        let main_info = sub_info(main_sub.as_str());
        let (plain_files, plain_sizes) = if entry.subs.is_empty() {
            (entry.files.as_ref(), entry.sizes)
        } else {
            main_info
                .map_or((None, None), |info| (info.files.as_ref(), info.sizes))
        };
        let (plain_hash, plain_name) = if entry.subs.is_empty() {
            (entry.hash.as_deref(), entry.name.as_deref())
        } else {
            main_info.map_or((None, None), |info| {
                (info.hash.as_deref(), info.name.as_deref())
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
        // With its name, an install knows without asking that it is there.
        let _ =
            db::set_package_archive_name(&tx, pkg_id, plain_name.unwrap_or(""));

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
                    let _ = db::set_package_archive_name(
                        &tx,
                        sub_id,
                        info.and_then(|i| i.name.as_deref()).unwrap_or("")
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

    Ok(valid_until)
}

/// Where [`refresh_registry_db`] takes what it knows about a recipe from,
/// besides the recipe.
enum IndexSource<'a> {
    /// The index as it is: recipes unchanged since it was made are reused.
    Cache,
    /// Nothing: the index is made again from the tree alone.
    Scratch,
    /// The entries another index recorded for the same tree, by recipe
    /// path. Only what they say about the archives is used; the packages
    /// come from the tree.
    Recorded(&'a HashMap<String, db::IndexCacheEntry>)
}

/// Reads the advisory at `path`, with the repository it belongs to.
fn read_advisory(
    registry_path: &Path,
    path: &Path
) -> Result<(types::Advisory, String)> {
    let advisory: types::Advisory =
        serde_yaml::from_str(&fs::read_to_string(path)?)?;
    let parent = path
        .strip_prefix(registry_path)
        .unwrap_or(path)
        .parent()
        .unwrap_or(Path::new(""));
    let repo_path = advisory_repo(
        &zoi_core::utils::with_forward_slashes(&parent.to_string_lossy()),
        &advisory.package
    );
    Ok((advisory, repo_path))
}

/// Tells how many files of a registry were left out of its index because
/// they could not be read, with each error when `verbose`.
fn report_unread(
    registry_handle: &str,
    what: &str,
    errors: &[String],
    verbose: bool,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) {
    if errors.is_empty() {
        return;
    }
    let mut message = format!(
        "{} {} {what} of registry '{registry_handle}' could not be read and \
         were left out",
        "Warning:".yellow(),
        errors.len()
    );
    if verbose {
        message.push(':');
        for error in errors {
            message.push_str("\n  ");
            message.push_str(error);
        }
    } else {
        message.push_str(" (see 'zoi sync --verbose').");
    }
    say(&message, m, pb);
}

/// Prints `message` without disturbing the progress bars.
fn say(message: &str, m: Option<&MultiProgress>, pb: Option<&ProgressBar>) {
    // A bar that is not drawn (no terminal) drops what is printed through it.
    if let Some(p) = pb.filter(|p| !p.is_hidden()) {
        p.println(message);
    } else if m
        .filter(|m_ref| !m_ref.is_hidden())
        .is_none_or(|m_ref| m_ref.println(message).is_err())
    {
        eprintln!("{message}");
    }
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
    /// How often its requests are made again when they fail.
    retries: &'a retry::Retries,
    /// The registry's `repo.yaml`.
    repo_config: Option<&'a types::RepoConfig>,
    /// The platform archives are looked up for.
    platform: &'a str,
    /// The index the registry publishes for the platform, if any.
    published: Option<&'a index::PublishedIndex>,
    /// What another index of the same tree recorded about its archives
    /// ([`IndexSource::Recorded`]).
    recorded: Option<&'a HashMap<String, db::IndexCacheEntry>>
}

/// Indexes one recipe: reuses the cached result when the recipe and
/// platform are unchanged and its remote lookups are complete and recent,
/// else parses it (or reuses the parsed package) and fetches the archive's
/// file list and sizes. The flag is `true` for a reused result.
///
/// # Errors
///
/// Returns an error when the recipe cannot be read or parsed.
fn index_recipe(
    ctx: &IndexContext,
    path: &Path,
    cache: &HashMap<String, db::IndexCacheEntry>,
    now: i64
) -> Result<(db::IndexCacheEntry, bool)> {
    let content = fs::read(path)?;
    let rel = zoi_core::utils::with_forward_slashes(
        &path
            .strip_prefix(ctx.registry_path)
            .unwrap_or(path)
            .to_string_lossy()
    );
    // The registry's index entry for exactly this recipe, if it has one.
    let published = ctx.published.and_then(|index| {
        index
            .entry(&rel, &zoi_core::hash::bytes_digest(&content))
            .map(|entry| (index, entry))
    });
    let mut fingerprint_input = content;
    fingerprint_input.extend_from_slice(ctx.platform.as_bytes());
    // Another Zoi may know recipe fields this one does not, or the reverse.
    fingerprint_input.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
    // Where the archives and what is published about them are: a registry
    // that begins to publish their checksums changes no recipe.
    if let Some(link) = main_link(ctx) {
        fingerprint_input.extend(serde_json::to_vec(link).unwrap_or_default());
    }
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
        return Ok((entry.clone(), true));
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
    let recorded = ctx.recorded.and_then(|entries| {
        let entry = entries.get(&rel)?;
        let same: types::Package =
            serde_json::from_str(&entry.package_json).ok()?;
        (same.name == pkg.name
            && index::full_version(&same) == index::full_version(&pkg))
        .then_some((entry, same))
    });
    let mut complete = true;
    // What came with the tree is as good as the tree; only what was looked
    // up on a server gets old.
    let mut looked_up = false;
    let mut lookup = |sub: Option<&str>| {
        if let Some(info) = published_archives
            .and_then(|archives| archives.get(sub.unwrap_or("")))
        {
            // From the index; the file list comes with its file lists.
            return info.as_ref().map_or_else(
                ArchiveDetails::default,
                |info| ArchiveDetails {
                    files: None,
                    sizes: info.size,
                    hash: info.hash.clone(),
                    name: Some(info.name.clone()),
                    deps: info.deps.clone()
                }
            );
        }
        if let Some((entry, same)) = &recorded {
            return recorded_archive(entry, same, sub);
        }
        if ctx.recorded.is_some() {
            return ArchiveDetails::default();
        }
        looked_up |= publishes_archive_info(ctx);
        let found = lookup_archive(ctx, &pkg, sub);
        complete &= found.complete;
        ArchiveDetails {
            name: found.found().then_some(found.name),
            files: found.files,
            sizes: found.sizes,
            hash: found.hash,
            deps: found.deps
        }
    };
    let plain = if split_subs.is_empty() {
        lookup(None)
    } else {
        ArchiveDetails::default()
    };
    let mut sub_deps = BTreeMap::new();
    let subs = split_subs
        .iter()
        .map(|sub| {
            let found = lookup(Some(sub));
            if let Some(deps) = found.deps {
                sub_deps.insert(sub.clone(), deps);
            }
            db::SubArchiveInfo {
                sub: sub.clone(),
                files: found.files,
                sizes: found.sizes,
                hash: found.hash,
                name: found.name
            }
        })
        .collect();
    // What the published archives detected they provide and need, which
    // the solver resolves (`so:` and `pkgconfig:` requirements).
    pkg.detected_deps = plain.deps;
    pkg.sub_detected_deps = (!sub_deps.is_empty()).then_some(sub_deps);

    let entry = db::IndexCacheEntry {
        path: rel,
        fingerprint,
        package_json: serde_json::to_string(&pkg)?,
        files: plain.files,
        sizes: plain.sizes,
        hash: plain.hash,
        name: plain.name,
        subs,
        complete,
        fetched_at: if looked_up { now } else { i64::MAX }
    };
    Ok((entry, false))
}

/// What an index says about one archive.
#[derive(Default)]
struct ArchiveDetails {
    /// Its files.
    files: Option<Vec<String>>,
    /// Its download and installed size.
    sizes: Option<(u64, u64)>,
    /// Its digest.
    hash: Option<String>,
    /// Its file name.
    name: Option<String>,
    /// What its build detected it provides and needs.
    deps: Option<zoi_core::autodeps::DetectedDeps>
}

/// What the index entry `entry`, of package `pkg`, recorded about its
/// archive (sub-package `sub`'s, when given).
fn recorded_archive(
    entry: &db::IndexCacheEntry,
    pkg: &types::Package,
    sub: Option<&str>
) -> ArchiveDetails {
    let Some(sub) = sub else {
        return ArchiveDetails {
            files: entry.files.clone(),
            sizes: entry.sizes,
            hash: entry.hash.clone(),
            name: entry.name.clone(),
            deps: pkg.detected_deps.clone()
        };
    };
    let deps = pkg
        .sub_detected_deps
        .as_ref()
        .and_then(|deps| deps.get(sub).cloned());
    entry.subs.iter().find(|info| info.sub == sub).map_or_else(
        ArchiveDetails::default,
        |info| ArchiveDetails {
            files: info.files.clone(),
            sizes: info.sizes,
            hash: info.hash.clone(),
            name: info.name.clone(),
            deps
        }
    )
}

/// Whether the registry publishes files about its archives to look up.
fn publishes_archive_info(ctx: &IndexContext) -> bool {
    deps_template(ctx).is_some()
        || archive_template(ctx, |p| p.files.as_ref()).is_some()
        || archive_template(ctx, |p| p.size.as_ref()).is_some()
        || archive_template(ctx, |p| p.hash.as_ref()).is_some()
}

/// Parses a recipe, filling in its repository from its path when the
/// recipe does not name one.
///
/// # Errors
///
/// Returns an error if the recipe cannot be evaluated.
fn parse_recipe(registry_path: &Path, path: &Path) -> Result<types::Package> {
    let mut pkg =
        lua_parser::parse_lua_package_for_index(&path.to_string_lossy())?;
    fill_repo(registry_path, path, &mut pkg);
    Ok(pkg)
}

/// Parses a recipe for `platform`, like [`parse_recipe`], with what it
/// read from the host while it was evaluated. One that cannot be evaluated is
/// named on standard error.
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
    .inspect_err(|e| {
        eprintln!(
            "{} {} is left out of the index: {e:#}",
            "Warning:".yellow(),
            path.display()
        );
    })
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
            zoi_core::utils::with_forward_slashes(&parent.to_string_lossy());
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
    /// registry's URL template does that what is known was found with.
    name: String,
    /// Its file list (`.files`).
    files: Option<Vec<String>>,
    /// Its download and installed size (`.size`).
    sizes: Option<(u64, u64)>,
    /// Its digest (`.hash`).
    hash: Option<String>,
    /// What its build detected it provides and needs (`.deps`).
    deps: Option<zoi_core::autodeps::DetectedDeps>,
    /// Whether every lookup got an answer (found, or HTTP 404) that could
    /// be read.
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
    // A `.deps` that cannot be read says as little as none that came.
    let deps = deps.and_then(|found| {
        found
            .map(|found| serde_json::from_str(&found.text).map_err(|_| ()))
            .transpose()
    });
    let complete =
        files.is_ok() && sizes.is_ok() && hash.is_ok() && deps.is_ok();
    let deps = deps.ok().flatten();
    // An older build is named after the plain version.
    let legacy = [&hash, &sizes, &files]
        .into_iter()
        .find_map(|found| found.as_ref().ok()?.as_ref())
        .is_some_and(|found| found.legacy);
    let [files, sizes, hash] = [files, sizes, hash]
        .map(|found| found.ok().flatten().map(|found| found.text));
    let files = files.map(|text| {
        text.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    });
    let sizes = sizes.and_then(|text| parse_size_file(&text));
    let expected = archive_file_name(ctx, pkg, sub, legacy);
    let hash_text = hash;
    let hash = hash_text
        .as_deref()
        .and_then(|text| parse_hash_file(text, expected.as_deref()));
    // `sha512sum` output names the file it hashed: the archive actually
    // published.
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
    let link = main_link(ctx)?;
    link.deps.clone().or_else(|| {
        link.files
            .as_ref()?
            .strip_suffix(".files")
            .map(|base| format!("{base}.deps"))
    })
}

/// The main archive link of the registry's `repo.yaml`.
fn main_link<'a>(ctx: &'a IndexContext) -> Option<&'a types::PkgLink> {
    ctx.repo_config?.pkg.iter().find(|p| p.link_type == "main")
}

/// The `repo.yaml` URL template `pick` selects from the main archive link.
fn archive_template<'a>(
    ctx: &'a IndexContext,
    pick: impl Fn(&'a types::PkgLink) -> Option<&'a String>
) -> Option<&'a String> {
    main_link(ctx).and_then(pick)
}

/// Fetches a text file published next to the package's archive (`.files`,
/// `.size`), of sub-package `sub`'s archive when given. `Ok(None)` when the
/// registry publishes none or the file does not exist (HTTP 404); `Err` when
/// the lookup failed, also when it was made again (see [`retry`]).
fn fetch_archive_info<'a>(
    ctx: &'a IndexContext,
    pkg: &types::Package,
    sub: Option<&str>,
    pick: impl Fn(&'a types::PkgLink) -> Option<&'a String>
) -> std::result::Result<Option<Sidecar>, ()> {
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
) -> std::result::Result<Option<Sidecar>, ()> {
    let Some(client) = ctx.client else {
        return Ok(None);
    };
    let get = |template: &str| {
        let url = resolve_archive_url(ctx, pkg, sub, template);
        ctx.retries.run(|| fetch_text(client, &url)).map_err(|_| ())
    };
    if let Some(text) = get(template)? {
        return Ok(Some(Sidecar {
            text,
            legacy: false
        }));
    }
    // Builds published before archives carried the revision are named after
    // the plain version until they are rebuilt.
    if !template.contains("{full_version}") {
        return Ok(None);
    }
    let text = get(&legacy_template(template))?;
    Ok(text.map(|text| Sidecar { text, legacy: true }))
}

/// A text file published next to an archive.
struct Sidecar {
    /// What it says.
    text: String,
    /// Whether it has the name of a build from before archives carried the
    /// revision.
    legacy: bool
}

/// The URL `template` for builds named after the plain version.
fn legacy_template(template: &str) -> String {
    template.replace("{full_version}", "{version}")
}

/// Fetches the text file at `url` once; `Ok(None)` when there is none (HTTP
/// 404).
fn fetch_text(
    client: &reqwest::blocking::Client,
    url: &str
) -> std::result::Result<Option<String>, retry::Failure> {
    let unanswered =
        |e: reqwest::Error| retry::Failure::silent(&e, anyhow!("{e}"));
    let response = client.get(url).send().map_err(unanswered)?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let error = anyhow!("{url}: HTTP {status}");
        return Err(retry::Failure::status(&response, error));
    }
    response.text().map(Some).map_err(unanswered)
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
/// given), which a `.hash` file listing several archives is keyed by; with
/// `legacy`, that of a build named after the plain version.
fn archive_file_name(
    ctx: &IndexContext,
    pkg: &types::Package,
    sub: Option<&str>,
    legacy: bool
) -> Option<String> {
    let template = archive_template(ctx, |p| Some(&p.url))?;
    let url = if legacy {
        resolve_archive_url(ctx, pkg, sub, &legacy_template(template))
    } else {
        resolve_archive_url(ctx, pkg, sub, template)
    };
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

    let repo = Repository::open(repo_path)
        .map_err(|e| anyhow!("Failed to open registry repository: {e}"))?;
    let head = repo
        .head()
        .map_err(|e| anyhow!("Failed to get repository HEAD: {e}"))?;
    let target = head
        .target()
        .ok_or_else(|| anyhow!("HEAD is not a direct reference"))?;
    verify_commit(&repo, target, authorities, verbose)
}

/// Verifies that commit `oid` of `repo` is signed by one of `authorities`;
/// anything is accepted when there are none.
///
/// # Errors
///
/// Returns an error if it is not signed, or by nobody trusted.
pub(crate) fn verify_commit(
    repo: &Repository,
    oid: Oid,
    authorities: &[String],
    verbose: bool
) -> Result<()> {
    if authorities.is_empty() {
        return Ok(());
    }

    if verbose {
        println!("Verifying registry signature...");
    }

    let commit = repo
        .find_commit(oid)
        .map_err(|e| anyhow!("Failed to find commit {oid}: {e}"))?;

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
        .map(|url| config::git_repo_name(url).to_string())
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

            let mut cmd = zoi_core::git::command();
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

/// Brings the clone at `db_path` to its remote branch with system git. What
/// was fetched must pass `check` ([`guard::accept_commit`]) before the tree
/// changes. When the registry's history was rewritten, the clone follows it.
fn update_with_git(
    db_path: &Path,
    quiet: bool,
    check: Acceptance
) -> Result<()> {
    let git = |args: &[&str]| -> Result<String> {
        let output = zoi_core::git::command()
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
        git(&["fetch", "--quiet", "origin"])?;
    } else {
        let status = zoi_core::git::command()
            .arg("-C")
            .arg(db_path)
            .args(["fetch", "--progress", "origin"])
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(anyhow!(
                "Failed to fetch changes from the remote repository."
            ));
        }
    }

    let repo = Repository::open(db_path)?;
    let detached = repo.head_detached()?;
    // A checked out revision has no upstream: back to the default branch.
    let upstream = if detached {
        "refs/remotes/origin/HEAD"
    } else {
        "@{upstream}"
    };
    let fetched = git(&["rev-parse", "--verify", "--quiet", upstream])?;
    let current = repo.head()?.peel_to_commit()?.id();
    guard::accept_commit(
        &repo,
        current,
        Oid::from_str(&fetched)?,
        check,
        !quiet
    )?;
    if detached {
        let remote_branch =
            git(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])?;
        let branch = remote_branch
            .strip_prefix("origin/")
            .unwrap_or(&remote_branch);
        git(&[
            "checkout", "--quiet", "--force", "-B", branch, &fetched, "--"
        ])?;
    } else {
        git(&["reset", "--hard", "--quiet", &fetched])?;
    }
    Ok(())
}

/// Syncs a repository at a path using system git with verbose output.
fn run_verbose_at_path(
    db_url: &str,
    db_path: &Path,
    check: Acceptance
) -> Result<()> {
    if db_path.exists() {
        unshallow_with_git(db_path, false)?;
        update_with_git(db_path, false, check)?;
    } else {
        let mut clone = zoi_core::git::command();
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
fn run_quiet_git_at_path(
    db_url: &str,
    db_path: &Path,
    check: Acceptance
) -> Result<()> {
    if db_path.exists() {
        unshallow_with_git(db_path, true)?;
        update_with_git(db_path, true, check)?;
    } else {
        let mut clone = zoi_core::git::command();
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
    check: Acceptance,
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
            progress::bytes(stats.received_bytes() as u64, None, true);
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
        let fetched = repo.reference_to_annotated_commit(&fetch_head)?.id();
        let current = repo.head()?.peel_to_commit()?.id();

        if fetched != current || repo.head_detached()? {
            // Before anything changes on disk, so an interrupted sync leaves
            // the copy that was accepted before.
            guard::accept_commit(&repo, current, fetched, check, false)?;

            let mut checkout_builder = CheckoutBuilder::new();
            let pb_clone = pb_to_use.clone();
            checkout_builder.force().progress(move |_path, cur, total| {
                if total > 0 {
                    pb_clone.set_length(total as u64);
                    pb_clone.set_position(cur as u64);
                }
            });

            pb_to_use.set_message(format!("Checkout {}", db_url.cyan()));
            // The tree before HEAD: files gone since HEAD are removed.
            let commit = repo.find_commit(fetched)?;
            repo.checkout_tree(
                commit.as_object(),
                Some(&mut checkout_builder)
            )?;
            let refname = format!("refs/heads/{short_branch_name}");
            repo.reference(&refname, fetched, true, "zoi sync")?;
            repo.set_head(&refname)?;
        }
    } else {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut cb = RemoteCallbacks::new();
        let pb_clone = pb_to_use.clone();
        cb.transfer_progress(move |stats| {
            progress::bytes(stats.received_bytes() as u64, None, true);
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
/// system git if needed. A clone that is already there is only moved to a
/// state that passes `check`; a new clone is for the caller to check.
fn try_sync_at_path(
    db_url: &str,
    db_path: &Path,
    check: Acceptance,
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
        return Err(Code::Offline.mark(anyhow!(
            "Cannot sync registry '{db_url}': Zoi is offline and registry is \
             not cloned."
        )));
    }
    if db_path.exists()
        && let Ok(repo) = Repository::open(db_path)
        && repo
            .find_remote("origin")
            .is_err_and(|e| e.code() == git2::ErrorCode::NotFound)
    {
        add_origin(&repo, db_url)?;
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

    if db_path.exists() && sparing::update(db_path, check, verbose, pb)? {
        return Ok(());
    }
    if verbose {
        run_verbose_at_path(db_url, db_path, check)
    } else if db_url.starts_with("file://") {
        // libgit2 makes no shallow clone of these, and a fetch into one
        // makes it forget that it is shallow: git then misses the commits
        // before.
        run_quiet_git_at_path(db_url, db_path, check)
    } else {
        match run_non_verbose_at_path(db_url, db_path, check, m, pb) {
            Ok(()) => Ok(()),
            // System git would fetch the same state.
            Err(e) if e.is::<RefusedState>() => Err(e),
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
                run_quiet_git_at_path(db_url, db_path, check)
            }
        }
    }
}

/// Gives `repo` the remote `origin` at `url`, which its branch follows. A
/// clone taken from an offline package set has neither: the set's own Git
/// configuration is not used (see [`offline_set`]).
///
/// # Errors
///
/// Returns an error if the clone's configuration cannot be written.
fn add_origin(repo: &Repository, url: &str) -> Result<()> {
    repo.remote("origin", url)?;
    if repo.head_detached()? {
        return Ok(());
    }
    let head = repo.head()?;
    let (branch, reference) = (head.shorthand()?, head.name()?);
    let mut config = repo.config()?;
    config.set_str(&format!("branch.{branch}.remote"), "origin")?;
    config.set_str(&format!("branch.{branch}.merge"), reference)?;
    Ok(())
}

/// How long a repository's PGP key is trusted as current before a sync
/// downloads it again.
const PGP_KEY_REFRESH_INTERVAL: std::time::Duration =
    std::time::Duration::from_hours(168);

/// Serializes importing registry keys: registries are synced side by side,
/// and two may give their keys the same name.
static KEY_IMPORT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The file recording where the stored key `name` was fetched from.
fn key_source_file(name: &str) -> Result<PathBuf> {
    pgp::validate_key_name(name)?;
    Ok(pgp::get_pgp_dir()?.join(format!(".{name}.source")))
}

/// Where the stored key `name` was fetched from, if a sync recorded it.
fn key_source(name: &str) -> Option<String> {
    fs::read_to_string(key_source_file(name).ok()?).ok()
}

/// The name `key`, listed by the registry `registry`, has in the keyring:
/// its own, or `<registry>-<name>` when another registry's key took that.
fn stored_key_name(registry: &str, key: &types::PgpKey) -> String {
    let own = format!("{registry}-{}", key.name);
    let is_from = |name: &str| key_source(name).map(|from| from == key.key);
    if is_from(&own) == Some(true) || is_from(&key.name) == Some(false) {
        own
    } else {
        key.name.clone()
    }
}

/// Fetches `key` and stores it in the keyring as `name`.
fn import_key(key: &types::PgpKey, name: &str, verbose: bool) -> Result<()> {
    let source = &key.key;
    if source.starts_with("http") {
        pgp::add_key_from_url(source, name, !verbose)?;
    } else if is_fingerprint(source) {
        pgp::add_key_from_fingerprint(source, name, !verbose)?;
    } else {
        return Err(anyhow!(
            "Invalid key source '{source}': must be a URL or a 40-character \
             fingerprint."
        ));
    }
    fs::write(key_source_file(name)?, source)?;
    Ok(())
}

/// Whether `text` is a 40-digit key fingerprint.
fn is_fingerprint(text: &str) -> bool {
    text.len() == 40 && text.chars().all(|c| c.is_ascii_hexdigit())
}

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

    let _importing = KEY_IMPORT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for key_info in &repo_config.pgp {
        let key_name = stored_key_name(repo_config.handle(), key_info);

        if let Some(p) = pb {
            p.set_message(format!("PGP Key: {key_name}"));
        }

        // A key checked recently is not downloaded again. Keys are still
        // refreshed weekly, to pick up new subkeys or extended expiry.
        let source = key_source(&key_name);
        if source.is_some()
            && pgp::key_fetched_within(&key_name, PGP_KEY_REFRESH_INTERVAL)
        {
            if verbose {
                println!("Key '{key_name}' is up to date, not fetching it.");
            }
            if let Some(p) = pb {
                p.inc(1);
            }
            continue;
        }

        let mut result = import_key(key_info, &key_name, verbose);
        // A key whose origin is not known has this name: keep both.
        if result.is_err()
            && source.is_none()
            && key_name == key_info.name
            && pgp::get_pgp_dir()
                .is_ok_and(|dir| dir.join(format!("{key_name}.asc")).exists())
        {
            let own = format!("{}-{key_name}", repo_config.handle());
            result = import_key(key_info, &own, verbose).or(result);
        }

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
    let status = zoi_core::git::command()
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
        hash: String,
        /// The URL it came from.
        url: String
    },
    /// The content came from a Git clone, or is a local directory.
    Git {
        /// The URL it came from.
        url: String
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
        is_fingerprint(&key.key)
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
/// The copy on disk stays until a new one was fetched and verified. A state
/// older than it is refused, unless `force` is set, which also fetches the
/// registry again as a whole.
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
    force: bool,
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
        return Err(Code::Offline.mark(anyhow!(
            "Cannot sync registry '{}': Zoi is offline and the registry has \
             not been downloaded yet.",
            reg.handle
        )));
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
    let check = Acceptance {
        authorities: &authorities,
        allow_older: force
    };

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

            match zrepo::sync_zrepo_checked(
                &zrepo_links,
                db_root,
                &reg.handle,
                target_dir,
                check,
                pb,
                verbose
            ) {
                Ok((hash, url)) => {
                    return Ok(RegistrySource::Zrepo { hash, url });
                }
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
        // The user's own directory: nothing to verify.
        let unchecked = Acceptance {
            authorities: &[],
            allow_older: true
        };
        return sync_git_candidates(
            &candidate_urls,
            target_dir,
            unchecked,
            verbose,
            m,
            pb
        )
        .map(|url| RegistrySource::Git { url });
    }

    // Only Zoi's own clone at a commit that verifies is updated in place.
    // Anything else may be a `.zrepo` snapshot tree or a link to a local
    // registry (the user's own checkout), where Git must never run (`git
    // pull` in a directory that is not a repository walks up to any
    // repository above it), or a state that must not count as accepted. The
    // clone is then made next to it, verified, and only then swapped in.
    let update_in_place = !force
        && !target_dir.is_symlink()
        && target_dir.join(".git").exists()
        && Repository::open(target_dir)
            .is_ok_and(|repo| repo.head().is_ok_and(|h| h.target().is_some()))
        && verify_registry_signature(target_dir, &authorities, false).is_ok();
    if update_in_place {
        return sync_git_candidates(
            &candidate_urls,
            target_dir,
            check,
            verbose,
            m,
            pb
        )
        .map(|url| RegistrySource::Git { url });
    }
    let staging = appended(target_dir, STAGED_CLONE);
    if staging.exists() || staging.is_symlink() {
        remove_path(&staging)?;
    }
    let installed =
        sync_git_candidates(&candidate_urls, &staging, check, verbose, m, pb)
            .and_then(|url| {
                let base = zrepo::base_artifact_path(db_root, &reg.handle);
                guard::accept_clone(&staging, target_dir, &base, check)?;
                zrepo::swap_into_place(&staging, target_dir)?;
                Ok(RegistrySource::Git { url })
            });
    if installed.is_err() {
        let _ = remove_path(&staging);
    }
    installed
}

/// What is appended to a registry's directory for the clone replacing it.
const STAGED_CLONE: &str = ".zoi-git";

/// Removes what syncs that were killed left in `db_root`: staged clones,
/// snapshot work directories, and trees moved aside, which are put back when
/// they were not replaced yet.
fn remove_leftovers(db_root: &Path) {
    let Ok(entries) = fs::read_dir(db_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(handle) = name.strip_suffix(zrepo::RETIRED_TREE) {
            let target = db_root.join(handle);
            if !target.exists() && !target.is_symlink() {
                let _ = fs::rename(&path, &target);
                continue;
            }
        } else if !name.starts_with(zrepo::WORK_DIR_PREFIX)
            && !name.ends_with(STAGED_CLONE)
        {
            continue;
        }
        let _ = remove_path(&path);
    }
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

/// Clones or updates the registry at `dir` from the first of `urls` that
/// works and whose state passes `check`, and returns that URL. A clone made
/// here that does not is removed.
///
/// # Errors
///
/// Returns the last error if every URL fails.
fn sync_git_candidates(
    urls: &[String],
    dir: &Path,
    check: Acceptance,
    verbose: bool,
    m: Option<&MultiProgress>,
    pb: Option<&ProgressBar>
) -> Result<String> {
    let mut last_error = None;
    for url in urls {
        let existed = dir.exists() || dir.is_symlink();
        let synced = try_sync_at_path(url, dir, check, verbose, m, pb)
            .and_then(|()| {
                if existed {
                    return Ok(());
                }
                verify_registry_signature(dir, check.authorities, verbose)
                    .map_err(|e| Code::Verification.mark(e))
            });
        match synced {
            Ok(()) => return Ok(url.clone()),
            Err(e) => {
                if !existed {
                    let _ = remove_path(dir);
                }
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
///   cache, skipped while the tree is the one it was built from.
///
/// `force` accepts a registry state older than the copy on disk and makes
/// the copy and its index again; both stay as they are if that fails.
///
/// # Errors
///
/// Returns an error if the registry cannot be fetched, verified or indexed.
fn sync_registry(
    reg: types::Registry,
    db_root: &Path,
    verbose: bool,
    fallback: bool,
    force: bool,
    m: Option<&MultiProgress>
) -> Result<SyncedRegistry> {
    let name = shown_name(&reg).to_string();
    tell_registry(&name, || {
        fetch_and_index(reg, db_root, verbose, fallback, force, m)
    })
}

/// What a registry is called in messages: its handle, or its URL while that
/// is not known.
fn shown_name(reg: &types::Registry) -> &str {
    if reg.handle.is_empty() {
        &reg.url
    } else {
        &reg.handle
    }
}

/// Runs `work`, which syncs the registry `name`, and tells
/// [`zoi_core::progress`] about it.
///
/// # Errors
///
/// Returns the error of `work`.
fn tell_registry<T>(name: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let _working = progress::Working::on_registry(name);
    progress::registry(name, State::Download, None);
    let result = work().map_err(|e| {
        if e.is::<RefusedState>() {
            Code::Verification.mark(e)
        } else {
            e
        }
    });
    match &result {
        Ok(_) => progress::registry(name, State::Done, None),
        Err(e) => progress::registry(name, State::Failed, Some(e))
    }
    result
}

/// What [`sync_registry`] did.
struct SyncedRegistry {
    /// The registry, with what was learned about it.
    registry: types::Registry,
    /// Whether anything was.
    changed: bool,
    /// What its index has that it did not have before; `None` when nothing
    /// was fetched or indexed.
    news: Option<News>
}

/// How a registry's index changed, for the summary of a sync.
struct News {
    /// How many packages are in it now.
    total: usize,
    /// How many are new; `None` for a registry that had no index.
    added: Option<usize>,
    /// How many have another version.
    updated: usize,
    /// How many are gone.
    removed: usize,
    /// The advisories that are new, with their repositories.
    advisories: Vec<(types::Advisory, String)>,
    /// The URL it came from, when that is not the first one.
    from: Option<String>
}

/// What an index names, to compare it with a later one.
#[derive(Default)]
struct Listed {
    /// The packages, with their versions.
    packages: HashMap<db::PackageKey, BTreeSet<String>>,
    /// The IDs of the advisories.
    advisories: HashSet<String>
}

impl Listed {
    /// What registry `handle`'s index in `db_root` names; nothing when there
    /// is no index.
    fn read(db_root: &Path, handle: &str) -> Self {
        // Opening a database that does not exist would create it.
        if !db_root.join(format!("{handle}.db")).is_file() {
            return Self::default();
        }
        let Ok(conn) = db::open_connection_in(db_root, handle) else {
            return Self::default();
        };
        Self {
            packages: db::list_indexed_versions(&conn).unwrap_or_default(),
            advisories: db::list_advisories(&conn)
                .unwrap_or_default()
                .into_iter()
                .map(|(advisory, _)| advisory.id)
                .collect()
        }
    }

    /// How registry `handle`'s index in `db_root` differs from this one.
    fn news(&self, db_root: &Path, handle: &str, from: Option<String>) -> News {
        let conn = db::open_connection_in(db_root, handle).ok();
        let now = conn
            .as_ref()
            .and_then(|conn| db::list_indexed_versions(conn).ok())
            .unwrap_or_default();
        let known = |package: &db::PackageKey| self.packages.get(package);
        News {
            total: now.len(),
            added: (!self.packages.is_empty())
                .then(|| now.keys().filter(|p| known(p).is_none()).count()),
            updated: now
                .iter()
                .filter(|(p, versions)| {
                    known(p).is_some_and(|k| k != *versions)
                })
                .count(),
            removed: self
                .packages
                .keys()
                .filter(|package| !now.contains_key(*package))
                .count(),
            // All of a new registry's would be.
            advisories: if self.packages.is_empty() {
                Vec::new()
            } else {
                conn.as_ref()
                    .and_then(|conn| db::list_advisories(conn).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|(a, _)| !self.advisories.contains(&a.id))
                    .collect()
            },
            from
        }
    }
}

impl News {
    /// The line about registry `handle`; `None` when there is nothing to
    /// tell.
    fn line(&self, handle: &str) -> Option<String> {
        let mut parts = Vec::new();
        match self.added {
            None => parts.push(format!("{} packages", self.total)),
            Some(added) => {
                for (count, what) in [
                    (added, "new"),
                    (self.updated, "updated"),
                    (self.removed, "removed")
                ] {
                    if count > 0 {
                        parts.push(format!("{count} {what}"));
                    }
                }
            }
        }
        if parts.is_empty() {
            self.from.as_ref()?;
            parts.push("no changes".to_string());
        }
        let from = self
            .from
            .as_ref()
            .map(|url| format!(" (from {url})"))
            .unwrap_or_default();
        Some(format!("  {}: {}{from}", handle.cyan(), parts.join(", ")))
    }
}

/// Prints what the synced registries `news`, by handle, have that is new, and
/// the new advisories that affect installed packages.
fn print_news(news: &[(String, News)]) {
    for (handle, news) in news {
        if let Some(line) = news.line(handle) {
            println!("{line}");
        }
    }
    if news.iter().all(|(_, news)| news.advisories.is_empty()) {
        return;
    }
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let mut lines = BTreeSet::new();
    for (handle, news) in news {
        for (advisory, repo) in &news.advisories {
            for package in &installed {
                if concerns(advisory, repo, handle, package) {
                    lines.insert(format!(
                        "  {} {} {}: {}",
                        advisory.id.yellow(),
                        package.name.cyan(),
                        package.store_version(),
                        advisory.summary
                    ));
                }
            }
        }
    }
    if lines.is_empty() {
        return;
    }
    println!(
        "{} New security advisories for installed packages (see 'zoi audit'):",
        "::".bold().yellow()
    );
    for line in lines {
        println!("{line}");
    }
}

/// Whether `advisory`, for repository `repo` of registry `handle`, affects
/// the installed `package`.
fn concerns(
    advisory: &types::Advisory,
    repo: &str,
    handle: &str,
    package: &types::InstallManifest
) -> bool {
    advisory.package == package.name
        && repo == package.repo
        && handle == package.registry_handle
        && (advisory.sub_package.is_none()
            || advisory.sub_package == package.sub_package)
        && zoi_core::version::version_in_range(
            &advisory.affected_range,
            zoi_core::version::FullVersion::new(
                package.epoch,
                &package.version,
                &package.revision
            )
        ) == Some(true)
}

/// The warning about a registry `handle` whose newest state was made at
/// `made`, when it makes one every `max_age_days` and that is over at `now`:
/// it has stopped, or somebody keeps newer ones back.
fn stale_warning(
    handle: &str,
    max_age_days: Option<u32>,
    made: Option<i64>,
    now: i64
) -> Option<String> {
    let max = i64::from(max_age_days?);
    let days = now.saturating_sub(made?) / (24 * 60 * 60);
    (days > max).then(|| {
        format!(
            "{} The newest state of registry '{handle}' is {days} days old, \
             but it makes one at least every {max} days. Updates and security \
             advisories may be missing.",
            "Warning:".yellow()
        )
    })
}

/// Does the work of [`sync_registry`].
///
/// # Errors
///
/// Returns an error in the cases named there.
fn fetch_and_index(
    mut reg: types::Registry,
    db_root: &Path,
    verbose: bool,
    fallback: bool,
    force: bool,
    m: Option<&MultiProgress>
) -> Result<SyncedRegistry> {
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
        force,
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
                &IndexSource::Cache,
                m,
                verbose,
                pb_ref
            )?;
        }
        if let Some(p) = pb {
            p.finish_with_message(format!("Cached {}", reg.handle.cyan()));
        }
        return Ok(SyncedRegistry {
            registry: reg,
            changed: reg_changed,
            news: None
        });
    }

    if !is_local {
        sync_pgp_keys_at_path(&target_dir, verbose, pb_ref)?;
    }

    // A tree that is the one the local index was built from cannot change any
    // metadata, so the expensive look at every `.pkg.lua` is skipped until
    // its archive lookups are to be repeated.
    let state = if is_local {
        None
    } else {
        tree_state(&source, &target_dir)
    };
    let unchanged = !force
        && state
            .as_deref()
            .is_some_and(|state| index_is_current(db_root, &reg.handle, state));

    let from = other_source(&reg, &source, &target_dir);
    let before = (!unchanged || from.is_some())
        .then(|| Listed::read(db_root, &reg.handle));
    if unchanged {
        if verbose {
            println!(
                "{}",
                "Registry is unchanged; keeping the existing index.".green()
            );
        }
    } else {
        // Until the new index is complete, it stands for no tree: an
        // interrupted sync is then repeated.
        record_indexed_tree(db_root, &reg.handle, None, None, 0);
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
                        // No connection may stay open on the file replaced,
                        // and its journal is not the new one's.
                        db::close_cached_connections();
                        remove_journal(&db_path);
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

        let refresh = |from: &IndexSource| {
            refresh_registry_db(
                &reg.handle,
                &target_dir,
                db_root,
                from,
                m,
                verbose,
                pb_ref
            )
        };
        let valid_until = if db_downloaded {
            i64::MAX
        } else if force {
            // The index is made again in one transaction. Only one that
            // cannot be used at all is deleted for it.
            refresh(&IndexSource::Scratch).or_else(|_| {
                db::close_cached_connections();
                let db_path = db_root.join(format!("{}.db", reg.handle));
                remove_journal(&db_path);
                let _ = fs::remove_file(&db_path);
                refresh(&IndexSource::Scratch)
            })?
        } else {
            refresh(&IndexSource::Cache)?
        };

        // Record which tree the index now reflects, so the next sync can
        // detect that nothing changed. A downloaded database can change
        // without its Git registry.
        let snapshot = match &source {
            RegistrySource::Zrepo { hash, .. } => Some(hash.as_str()),
            RegistrySource::Git { .. } | RegistrySource::Cached => None
        };
        let state = state.filter(|_| !db_downloaded || snapshot.is_some());
        record_indexed_tree(
            db_root,
            &reg.handle,
            snapshot,
            state.as_deref(),
            valid_until
        );
    }

    if let Ok(repo_config) = config::read_repo_config(&target_dir) {
        if !is_local && pin_registry_keys(&mut reg, &repo_config, pb.as_ref()) {
            reg_changed = true;
        }
        if repo_config.advisory_prefix != reg.advisory_prefix {
            reg.advisory_prefix = repo_config.advisory_prefix;
            reg_changed = true;
        }
        let made = guard::state_made_at(
            &target_dir,
            &zrepo::base_artifact_path(db_root, &reg.handle),
            reg.authorities.as_deref().unwrap_or_default()
        );
        if let Some(warning) = stale_warning(
            &reg.handle,
            repo_config.max_age_days,
            made,
            now_secs()
        ) {
            say(&warning, m, pb.as_ref());
        }
    }

    if let Some(p) = pb {
        p.finish_with_message(format!("Synced {}", reg.handle.cyan()));
    }

    let news = before.map(|before| before.news(db_root, &reg.handle, from));
    Ok(SyncedRegistry {
        registry: reg,
        changed: reg_changed,
        news
    })
}

/// The URL `source` came from, when it is not the one registry `reg`, whose
/// tree is at `tree`, is to be synced from first.
fn other_source(
    reg: &types::Registry,
    source: &RegistrySource,
    tree: &Path
) -> Option<String> {
    let (RegistrySource::Zrepo { url, .. } | RegistrySource::Git { url }) =
        source
    else {
        return None;
    };
    let first = if is_repo_yaml_url(&reg.url) {
        let config = config::read_repo_config(tree).ok()?;
        zrepo::candidate_links(&config)
            .first()
            .map(|link| link.url.clone())
            .or_else(|| config.git.first().map(|link| link.url.clone()))?
    } else {
        reg.url.clone()
    };
    (*url != first).then(|| url.clone())
}

/// The `registry_meta` key naming the tree the index was built from
/// ([`tree_state`]).
pub const INDEXED_STATE_META_KEY: &str = "indexed_state";

/// The `registry_meta` key holding until when that index stands
/// ([`refresh_registry_db`]).
const INDEXED_UNTIL_META_KEY: &str = "indexed_until";

/// What identifies the registry tree at `dir` and how this Zoi indexes it:
/// its snapshot's hash or its clone's commit. `None` for a clone with
/// changes of its own.
fn tree_state(source: &RegistrySource, dir: &Path) -> Option<String> {
    let tree = match source {
        RegistrySource::Zrepo { hash, .. } => format!("zrepo:{hash}"),
        RegistrySource::Git { .. } => {
            let repo = Repository::open(dir).ok()?;
            let commit = repo.head().ok()?.target()?;
            let mut options = StatusOptions::new();
            options.include_untracked(true).include_ignored(true);
            if !repo.statuses(Some(&mut options)).ok()?.is_empty() {
                return None;
            }
            format!("git:{commit}")
        }
        RegistrySource::Cached => return None
    };
    let platform = core_utils::get_platform().unwrap_or_default();
    Some(format!("{tree} {platform} {}", env!("CARGO_PKG_VERSION")))
}

/// Whether registry `handle`'s index was built from the tree `state` names
/// and needs no new lookups yet.
fn index_is_current(db_root: &Path, handle: &str, state: &str) -> bool {
    let Ok(conn) = db::open_connection_in(db_root, handle) else {
        return false;
    };
    let meta = |key: &str| db::get_meta(&conn, key).ok().flatten();
    meta(INDEXED_STATE_META_KEY).as_deref() == Some(state)
        && meta(INDEXED_UNTIL_META_KEY)
            .and_then(|until| until.parse::<i64>().ok())
            .is_some_and(|until| now_secs() < until)
}

/// Whether registry `handle`'s index was completed for the tree its last
/// sync fetched, so that what it does not have is not in the registry.
///
/// Not so for a registry in a local directory (its recipes can change
/// without a sync), for a clone with changes of its own, and after an
/// interrupted sync: none of them records a tree.
#[must_use]
pub fn has_complete_index(handle: &str) -> bool {
    // Opening a database that does not exist would create it.
    if !db::get_db_path(handle).is_ok_and(|path| path.is_file()) {
        return false;
    }
    db::open_connection(handle)
        .and_then(|conn| db::get_meta(&conn, INDEXED_STATE_META_KEY))
        .is_ok_and(|state| state.is_some_and(|state| !state.is_empty()))
}

/// Records in registry `handle`'s index which `.zrepo` snapshot (if it is
/// one) and which tree it was built from, and until when it stands. `None`
/// clears what was recorded.
fn record_indexed_tree(
    db_root: &Path,
    handle: &str,
    snapshot: Option<&str>,
    state: Option<&str>,
    valid_until: i64
) {
    let Ok(conn) = db::open_connection_in(db_root, handle) else {
        return;
    };
    let until = valid_until.to_string();
    for (key, value) in [
        (zrepo::ZREPO_HASH_META_KEY, snapshot.unwrap_or_default()),
        (INDEXED_UNTIL_META_KEY, until.as_str()),
        (INDEXED_STATE_META_KEY, state.unwrap_or_default())
    ] {
        let _ = db::set_meta(&conn, key, value);
    }
}

/// Removes the journal files of the index at `db_path`, which is about to be
/// replaced.
fn remove_journal(db_path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(appended(db_path, suffix));
    }
}

/// The current time in seconds since the Unix epoch.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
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
/// `repo.yaml` gives them. A key another registry stored under that name does
/// not.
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
            let stored = stored_key_name(repo_config.handle(), key);
            let cert = pgp::get_certs_by_name_or_fingerprint(&[stored])
                .ok()?
                .into_iter()
                .next()?;
            let fingerprint = cert.fingerprint().to_hex();
            (!is_fingerprint(&key.key)
                || key.key.eq_ignore_ascii_case(&fingerprint))
            .then(|| (key.name.clone(), fingerprint))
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
        let output = zoi_core::git::command()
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

/// Checks out `revision` in the clone at `dir`. With `fetch`, a branch or tag
/// is taken as the remote has it now, and a commit the (shallow) clone does
/// not have is fetched.
///
/// # Errors
///
/// Returns an error if the revision cannot be found or checked out.
fn checkout_revision(
    dir: &Path,
    revision: &str,
    fetch: bool,
    verbose: bool
) -> Result<()> {
    let git = |args: &[&str]| -> Result<()> {
        let mut cmd = zoi_core::git::command();
        cmd.arg("-C").arg(dir).args(args);
        if verbose {
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
        let output = cmd
            .output()
            .map_err(|e| anyhow!("Failed to run git: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        Err(anyhow!(
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    };
    // `<rev> --` makes git treat the argument strictly as a revision, never
    // as an option or a pathspec.
    let checkout = |rev: &str| git(&["checkout", rev, "--"]);

    let (shallow, present) = {
        let repo = Repository::open(dir)?;
        let present = repo.revparse_single(revision).is_ok();
        (repo.is_shallow(), present)
    };
    let is_commit =
        revision.len() >= 7 && revision.chars().all(|c| c.is_ascii_hexdigit());
    // A `:` or `+` would make it a refspec, which writes other references.
    let fetchable = fetch
        && !offline::is_offline()
        && !revision.contains(':')
        && !revision.starts_with('+');
    if !fetchable || (is_commit && present) {
        return checkout(revision);
    }
    let mut args = vec!["fetch", "--quiet"];
    if shallow {
        args.push("--depth=1");
    }
    args.extend(["--", "origin", revision]);
    if git(&args).is_ok() {
        return git(&["checkout", "--detach", "FETCH_HEAD", "--"]);
    }
    // Not every server hands out single commits: get them all.
    let mut args = vec!["fetch", "--quiet", "--tags"];
    if shallow {
        args.push("--unshallow");
    }
    args.extend(["--", "origin", "+refs/heads/*:refs/remotes/origin/*"]);
    git(&args)?;
    checkout(revision)
}

/// Performs a project-local sync of registries.
///
/// In Specification v2, projects can have their own isolated package databases
/// stored in `./.zoi/pkgs/db`. This ensures that a project's dependencies
/// are reproducible and independent of the user's global registry state.
///
/// Package resolution uses the database from then on, since this user asked
/// for it. Whatever came with the project's checkout is deleted first.
///
/// # Errors
///
/// Returns an error if the sync process fails.
pub fn run_local(
    verbose: bool,
    fallback: bool,
    force: bool,
    frozen: bool
) -> Result<()> {
    progress::phase(Phase::Sync);
    let _caches = RunCacheReset::new();
    let project = std::env::current_dir()?;
    let local_db_root = project_trust::project_db_path(&project);
    // A link in a checkout could lead anywhere, and files are deleted there.
    if let Some(link) = local_db_root
        .ancestors()
        .take(3)
        .find(|path| path.is_symlink())
    {
        return Err(anyhow!(
            "{} is a link. Remove it to sync the project's registries.",
            link.display()
        ));
    }
    fs::create_dir_all(&local_db_root)?;
    let _lock = guard::lock_db(&local_db_root)?;
    remove_leftovers(&local_db_root);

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

    check_not_configured(&registries)?;
    if !project_trust::is_own_database(&project)? {
        clear_shipped_database(&local_db_root)?;
    }
    let synced: project_trust::SyncedRegistries = registries
        .iter()
        .map(|(handle, url, _)| (handle.clone(), url.clone()))
        .collect();

    let m = if verbose {
        None
    } else {
        Some(MultiProgress::new())
    };

    let results: Vec<((String, String), String)> = registries
        .into_par_iter()
        .map(|(handle, url, requested_revision)| {
            let name = handle.clone();
            let sync = || -> Result<((String, String), String)> {
                let revision = requested_revision
                    .clone()
                    .unwrap_or_else(|| "main".to_string());
                // Handles and revisions come from zoi.lua / zoi.lock, which may
                // be part of an untrusted checkout.
                core_utils::validate_registry_handle(&handle).map_err(|e| {
                    anyhow!(
                        "Invalid registry handle in project configuration: {e}"
                    )
                })?;
                if revision.starts_with('-') {
                    return Err(anyhow!(
                        "Invalid revision '{revision}' for registry \
                         '{handle}': revisions must not start with '-'."
                    ));
                }

                let target_dir = local_db_root.join(&handle);

                let local_source = Path::new(&url).is_dir();
                // Forced, the registry is cloned next to the copy there is,
                // which stays until that worked.
                let clone_dir =
                    if force && !local_source && !offline::is_offline() {
                        let staging = appended(&target_dir, STAGED_CLONE);
                        if staging.exists() || staging.is_symlink() {
                            remove_path(&staging)?;
                        }
                        staging
                    } else {
                        target_dir.clone()
                    };
                // A pinned revision is what the project asks for, however old;
                // so is leaving one that is checked out.
                let check = Acceptance {
                    authorities: &[],
                    allow_older: frozen
                        || requested_revision.is_some()
                        || Repository::open(&clone_dir).is_ok_and(|repo| {
                            repo.head_detached().unwrap_or(false)
                        })
                };
                if local_source {
                    // A registry in a local directory is copied, never linked:
                    // checking out the project's revision must not move the
                    // user's own checkout.
                    copy_local_registry(Path::new(&url), &target_dir)?;
                } else if let Err(primary_error) = try_sync_at_path(
                    &url,
                    &clone_dir,
                    check,
                    verbose,
                    m.as_ref(),
                    None
                ) {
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
                            &clone_dir,
                            check,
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
                if clone_dir != target_dir {
                    zrepo::swap_into_place(&clone_dir, &target_dir)?;
                }

                let is_git_tree = target_dir.join(".git").exists();
                if local_source
                    && !is_git_tree
                    && requested_revision
                        .as_deref()
                        .is_some_and(|r| !r.is_empty())
                {
                    return Err(anyhow!(
                        "Registry '{handle}' is a local directory that is not \
                         a Git repository, so revision '{revision}' cannot be \
                         checked out."
                    ));
                }
                if !revision.is_empty() && is_git_tree {
                    if verbose {
                        println!(
                            "  Checking out revision '{revision}' for \
                             registry '{handle}'..."
                        );
                    }
                    checkout_revision(
                        &target_dir,
                        &revision,
                        requested_revision.is_some() && !local_source,
                        verbose
                    )
                    .map_err(|e| {
                        anyhow!(
                            "Failed to checkout revision '{revision}' for \
                             registry '{handle}': {e}"
                        )
                    })?;
                }

                refresh_registry_db(
                    &handle,
                    &target_dir,
                    &local_db_root,
                    if force {
                        &IndexSource::Scratch
                    } else {
                        &IndexSource::Cache
                    },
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
            };
            tell_registry(&name, sync)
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
    project_trust::record_local_sync(&project, synced)?;

    println!("{} Local sync complete.", "::".bold().blue());
    if !zoi_project::trust::is_approved(&project).unwrap_or(false) {
        println!(
            "{} To install from registries only this project has, approve it \
             with 'zoi env allow'.",
            "::".bold().yellow()
        );
    }
    Ok(())
}

/// Refuses a project's registry (handle, URL and revision) with the handle
/// of one the user configured from another URL: its packages would take the
/// place of that one's. The same registry is fine, the project then pins its
/// revision.
///
/// # Errors
///
/// Returns an error naming the registry, or if the configuration cannot be
/// read.
fn check_not_configured(
    registries: &[(String, String, Option<String>)]
) -> Result<()> {
    let configured = config::configured_registries()?;
    for (handle, url, _) in registries {
        if let Some(own) = configured.iter().find(|own| {
            own.handle == *handle && !config::same_git_url(&own.url, url)
        }) {
            return Err(anyhow!(
                "The project's registry '{handle}' ({url}) has the name of \
                 one you configured ({}). Rename it in zoi.lua.",
                own.url
            ));
        }
    }
    Ok(())
}

/// Empties the project database at `db_root`, which this user did not sync:
/// what came with a checkout must not pass for synced. The lock stays.
///
/// # Errors
///
/// Returns an error if something cannot be deleted, or if there is something
/// to delete while Zoi is offline and could not fetch it again.
fn clear_shipped_database(db_root: &Path) -> Result<()> {
    let mut shipped = Vec::new();
    for entry in fs::read_dir(db_root)? {
        let entry = entry?;
        if entry.file_name() != guard::LOCK_FILE {
            shipped.push(entry.path());
        }
    }
    if shipped.is_empty() {
        return Ok(());
    }
    if offline::is_offline() {
        return Err(anyhow!(
            "{} was not made by your own sync, and Zoi is offline. Run 'zoi \
             sync --local' again when online.",
            db_root.display()
        ));
    }
    println!(
        "{} Replacing the package database that came with the project...",
        "::".bold().yellow()
    );
    for path in shipped {
        remove_path(&path)
            .with_context(|| format!("Failed to delete {}", path.display()))?;
    }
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

/// Makes the database read-only again when dropped (`protect_db`), however
/// the sync ends.
struct ReadOnlyGuard {
    /// The database directory; `None` when it is not protected.
    db_root: Option<PathBuf>,
    /// Whether to tell about it.
    verbose: bool
}

impl Drop for ReadOnlyGuard {
    fn drop(&mut self) {
        let Some(db_root) = self.db_root.as_ref().filter(|p| p.exists()) else {
            return;
        };
        if self.verbose {
            println!("Making package database read-only...");
        }
        if let Err(e) = core_utils::set_path_read_only(db_root) {
            eprintln!("Warning: could not make db read-only: {e}");
        }
    }
}

/// A registry to sync.
struct RegistryToSync {
    /// The registry, with its handle.
    registry: types::Registry,
    /// Whether it is the default registry.
    is_default: bool,
    /// Whether its handle was only found now, in its `repo.yaml`.
    resolved: bool
}

/// The registries `config` names, each with its handle. A registry whose
/// handle cannot be found, or belongs to another one before it, is left out
/// and returned as an error with the name to show for it: two registries
/// must not be synced into one directory, where the one would be taken for
/// the other.
fn registries_to_sync(
    config: &types::Config,
    verbose: bool
) -> (Vec<RegistryToSync>, Vec<(String, anyhow::Error)>) {
    let mut found: Vec<RegistryToSync> = Vec::new();
    let mut failed = Vec::new();
    let configured = config
        .default_registry
        .iter()
        .map(|reg| (reg, true))
        .chain(config.added_registries.iter().map(|reg| (reg, false)));
    for (reg, is_default) in configured {
        let mut registry = reg.clone();
        let resolved = registry.handle.is_empty();
        if resolved {
            match fetch_handle_for_url(&registry.url, verbose) {
                Ok(handle) => registry.handle = handle,
                Err(e) => {
                    progress::registry(&registry.url, State::Failed, Some(&e));
                    failed.push((registry.url, e));
                    continue;
                }
            }
        }
        // Without regard to case, as some filesystems see names.
        let taken = found.iter().find(|other| {
            other.registry.handle.eq_ignore_ascii_case(&registry.handle)
        });
        if let Some(other) = taken {
            if !config::same_git_url(&other.registry.url, &registry.url) {
                let e = anyhow!(
                    "the registry at {} is already called '{}', so this one \
                     is not used. Remove one of them with 'zoi sync remove'.",
                    other.registry.url,
                    other.registry.handle
                );
                failed.push((registry.url, e));
            }
            continue;
        }
        found.push(RegistryToSync {
            registry,
            is_default,
            resolved
        });
    }
    (found, failed)
}

/// One error for the registries that could not be synced.
fn failed_registries(failed: &[(String, anyhow::Error)]) -> anyhow::Error {
    let list = failed
        .iter()
        .map(|(name, e)| format!("Registry '{name}': {e:#}"))
        .collect::<Vec<_>>()
        .join("\n");
    if failed.len() == 1 {
        anyhow!("{list}")
    } else {
        anyhow!("{} registries could not be synced:\n{list}", failed.len())
    }
}

/// The keys in this machine's keyring that `config`'s registries name as
/// authorities or signing keys, each with its name there.
///
/// # Errors
///
/// Returns an error if the keyring cannot be read.
fn configured_keys(config: &types::Config) -> Result<Vec<(String, Vec<u8>)>> {
    use pgp::sequoia_openpgp::serialize::MarshalInto as _;

    let named: Vec<&String> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .flat_map(|r| r.authorities.iter().chain(&r.signing_keys))
        .flatten()
        .collect();
    pgp::get_all_local_keys_info()?
        .into_iter()
        .filter(|key| {
            let fingerprint = key.cert.fingerprint().to_hex();
            named.iter().any(|name| {
                **name == key.name
                    || name.replace(' ', "").eq_ignore_ascii_case(&fingerprint)
            })
        })
        .map(|key| Ok((key.name, key.cert.armored().to_vec()?)))
        .collect()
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
    progress::phase(Phase::Sync);
    let db_root = dir.join(offline_set::DB_DIR);
    fs::create_dir_all(&db_root)?;
    let _lock = guard::lock_db(&db_root)?;
    remove_leftovers(&db_root);
    let _caches = RunCacheReset::new();
    let merged_config = config::read_config()?;
    let keys = dir.join(offline_set::KEYS_DIR);
    fs::create_dir_all(&keys)?;
    let configured = configured_keys(&merged_config)?;
    let _keyring = KeyringOverride::set(keys);
    // The authorities' keys, which verify the registries, go with the set.
    pgp::ensure_builtin_keys()?;
    for (name, key) in configured {
        pgp::add_key_from_bytes(&key, &name, true)?;
    }

    let mut manifest = if offline_set::is_set(dir) {
        offline_set::read_manifest(dir)?
    } else {
        offline_set::Manifest::new()
    };
    manifest.registries.clear();
    manifest.platform = core_utils::get_platform().unwrap_or_default();
    manifest.zoi_version = env!("CARGO_PKG_VERSION").to_string();

    let (registries, failed) = registries_to_sync(&merged_config, verbose);
    if !failed.is_empty() {
        return Err(failed_registries(&failed));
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
    for RegistryToSync {
        registry,
        is_default,
        ..
    } in registries
    {
        let synced = sync_registry(
            registry,
            &db_root,
            verbose,
            fallback,
            false,
            m.as_ref()
        )?
        .registry;
        let handle = synced.handle.clone();
        let tree = db_root.join(&handle);
        if tree.is_symlink() {
            // A link into this machine would be dangling elsewhere.
            let source = fs::canonicalize(&tree)?;
            core_utils::remove_link(&tree)?;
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
/// configured; nothing else in it is changed. Keys pinned for other
/// registries are kept next to the registry
/// ([`config::write_pinned_keys`]).
///
/// With `force`, a registry state older than the one on disk is accepted, and
/// every registry is fetched and indexed again.
///
/// # Errors
///
/// Returns an error if the sync process fails. When only some registries
/// fail, the others are synced and everything else is done first.
pub fn run(
    verbose: bool,
    fallback: bool,
    no_pm: bool,
    force: bool,
    scope: Option<types::Scope>
) -> Result<()> {
    progress::phase(Phase::Sync);
    let effective_scope = scope.unwrap_or_else(core_utils::default_db_scope);
    let db_root = global_db_root(scope)?;
    let _lock = guard::lock_db(&db_root)?;
    let _caches = RunCacheReset::new();
    let merged_config = config::read_config()?;

    if (merged_config.protect_db || force) && db_root.exists() {
        if verbose {
            println!("Making package database writable...");
        }
        if let Err(e) = core_utils::set_path_writable(&db_root) {
            eprintln!("Warning: could not make db writable: {e}");
        }
    }
    let _read_only = ReadOnlyGuard {
        db_root: merged_config.protect_db.then(|| db_root.clone()),
        verbose
    };
    remove_leftovers(&db_root);

    let (registries_to_sync, mut failed) =
        registries_to_sync(&merged_config, verbose);

    let mut user_config = config::read_user_config()?;
    let mut needs_config_update = false;
    // Every registry configured, by handle, and those synced now: the
    // AppStream catalogs of the first are kept, those of the second
    // installed.
    let configured_handles: Vec<String> = registries_to_sync
        .iter()
        .map(|entry| entry.registry.handle.clone())
        .collect();
    let mut synced_handles: Vec<String> = Vec::new();
    let mut news: Vec<(String, News)> = Vec::new();

    if !registries_to_sync.is_empty() {
        println!("{} Syncing registries...", "::".bold().blue());
        let m = if verbose {
            None
        } else {
            Some(MultiProgress::new())
        };

        let results: Vec<(String, bool, Result<SyncedRegistry>)> =
            registries_to_sync
                .into_par_iter()
                .map(|entry| {
                    let handle = entry.registry.handle.clone();
                    let synced = sync_registry(
                        entry.registry,
                        &db_root,
                        verbose,
                        fallback,
                        force,
                        m.as_ref()
                    )
                    .map(|synced| SyncedRegistry {
                        changed: synced.changed || entry.resolved,
                        ..synced
                    });
                    (handle, entry.is_default, synced)
                })
                .collect();

        for (handle, is_default, result) in results {
            let (reg, changed) = match result {
                Ok(synced) => {
                    if let Some(new) = synced.news {
                        news.push((handle.clone(), new));
                    }
                    (synced.registry, synced.changed)
                }
                Err(e) => {
                    failed.push((handle, e));
                    continue;
                }
            };
            synced_handles.push(handle);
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
            } else if let Err(e) = config::write_pinned_keys(&db_root, &reg) {
                eprintln!(
                    "Warning: could not record the keys of registry '{}': {e}",
                    reg.handle
                );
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

    print_news(&news);

    // Reported at the end: the registries are synced either way.
    let remote_policy = config::sync_remote_policy();
    let git_repos = sync_git_repos(verbose, effective_scope);
    if !failed.is_empty() {
        return Err(failed_registries(&failed));
    }
    git_repos?;
    remote_policy
}

#[cfg(test)]
mod flaky_tests;

#[cfg(test)]
mod tests {
    //! Unit tests for the sync helpers.

    use std::path::Path;

    use super::{
        Acceptance, IndexSource, Listed, advisory_repo, concerns,
        index_is_current, keys_importable_before_verification, parse_hash_file,
        record_indexed_tree, refresh_registry_db, remove_leftovers,
        run_non_verbose_at_path, run_quiet_git_at_path, stale_warning, types
    };

    /// Runs git in `dir`, with a commit date of `date` seconds.
    fn git(dir: &Path, date: u32, args: &[&str]) {
        let status = zoi_core::git::command()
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
        type Sync = fn(&str, &Path, Acceptance) -> anyhow::Result<()>;
        let syncs: [Sync; 2] = [run_quiet_git_at_path, |url, path, check| {
            run_non_verbose_at_path(url, path, check, None, None)
        }];
        let check = Acceptance {
            authorities: &[],
            allow_older: false
        };
        let forced = Acceptance {
            allow_older: true,
            ..check
        };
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
            let path = zoi_core::utils::with_forward_slashes(
                origin.to_str().expect("a path in UTF-8")
            );
            let url = format!("file:///{}", path.trim_start_matches('/'));
            // With git, as libgit2 makes no shallow clone from a local path.
            let copied = copy.to_str().expect("a path in UTF-8");
            git(dir.path(), 1_000_000, &["clone", "-q", &url, copied]);
            assert_eq!(read(), "one");

            write("two");
            git(&origin, 2_000_000, &["commit", "-qam", "two"]);
            sync(&url, &copy, check).expect("fast-forward");
            assert_eq!(read(), "two");

            write("three");
            git(&origin, 3_000_000, &["commit", "-qa", "--amend", "-m", "3"]);
            sync(&url, &copy, check).expect("a rewritten history is followed");
            assert_eq!(read(), "three");

            write("old");
            git(&origin, 2_500_000, &["commit", "-qa", "--amend", "-m", "o"]);
            assert!(sync(&url, &copy, check).is_err(), "an older is refused");
            assert_eq!(read(), "three");

            // A mirror that is behind serves a commit the copy builds on.
            write("four");
            git(&origin, 4_000_000, &["commit", "-qam", "four"]);
            sync(&url, &copy, check).expect("on top of the replaced one");
            git(&origin, 4_000_000, &["reset", "-q", "--hard", "HEAD~1"]);
            assert!(sync(&url, &copy, check).is_err(), "so is an ancestor");
            assert_eq!(read(), "four");
            sync(&url, &copy, forced).expect("unless it is asked for");
            assert_eq!(read(), "old");
        }
    }

    #[test]
    fn an_index_stands_only_for_the_tree_it_was_built_from() {
        let dir = tempfile::tempdir().expect("a directory");
        let db_root = dir.path();
        let current = |state: &str| index_is_current(db_root, "r", state);
        assert!(!current("zrepo:a"), "never indexed");
        record_indexed_tree(db_root, "r", Some("a"), Some("zrepo:a"), i64::MAX);
        assert!(current("zrepo:a"));
        assert!(!current("zrepo:b"));

        // Another transport's tree in between.
        record_indexed_tree(db_root, "r", None, Some("git:c"), i64::MAX);
        assert!(!current("zrepo:a"));
        assert!(current("git:c"));
        record_indexed_tree(db_root, "r", None, Some("git:c"), 1);
        assert!(!current("git:c"), "its lookups are to be repeated");
    }

    #[test]
    fn an_index_that_left_a_file_out_is_made_again() {
        let dir = tempfile::tempdir().expect("a directory");
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("core/a")).expect("tree");
        std::fs::write(
            tree.join("core/a/a.pkg.lua"),
            "metadata({ name = 'a', repo = 'core', version = '1', description \
             = 'A', maintainer = { name = 't', email = 't' } })\n"
        )
        .expect("recipe");
        let refresh = || {
            refresh_registry_db(
                "r",
                &tree,
                &dir.path().join("db"),
                &IndexSource::Cache,
                None,
                false,
                None
            )
            .expect("indexed")
        };
        assert_eq!(refresh(), i64::MAX, "nothing was looked up");
        std::fs::write(tree.join("core/a/ZSA-1.sec.yaml"), "id: [")
            .expect("advisory");
        assert_eq!(refresh(), 0, "an advisory that cannot be read");
        std::fs::remove_file(tree.join("core/a/ZSA-1.sec.yaml"))
            .expect("remove");
        assert_eq!(refresh(), i64::MAX);

        // The recipe is the same, but its archive has a checksum to look up
        // from now on. Nobody answers here, so that is to be tried again.
        let link = "http://127.0.0.1:1/{name}.zpa";
        std::fs::write(
            tree.join("repo.yaml"),
            format!(
                "name: r\ndescription: test\npkg:\n  - type: main\n    url: \
                 \"{link}\"\n    hash: \"{link}.hash\"\n"
            )
        )
        .expect("repo.yaml");
        assert_eq!(refresh(), 0, "the checksum is missing");
    }

    #[test]
    fn a_sync_tells_what_changed() {
        let dir = tempfile::tempdir().expect("a directory");
        let (tree, db_root) = (dir.path().join("tree"), dir.path().join("db"));
        let recipe = |name: &str, version: &str| {
            let package = tree.join("core").join(name);
            std::fs::create_dir_all(&package).expect("a directory");
            std::fs::write(
                package.join(format!("{name}.pkg.lua")),
                format!(
                    "metadata({{ name = '{name}', version = '{version}', repo \
                     = 'core', description = 'A', maintainer = {{ name = 't', \
                     email = 't' }} }})"
                )
            )
            .expect("a recipe");
        };
        let refresh = || {
            refresh_registry_db(
                "r",
                &tree,
                &db_root,
                &IndexSource::Cache,
                None,
                false,
                None
            )
            .expect("indexed");
        };
        let line = |before: &Listed, from: Option<&str>| {
            before
                .news(&db_root, "r", from.map(ToString::to_string))
                .line("r")
        };

        for name in ["kept", "changed", "gone"] {
            recipe(name, "1");
        }
        let before = Listed::read(&db_root, "r");
        assert!(!db_root.exists(), "looking makes no index");
        refresh();
        let first = line(&before, None).expect("a line");
        assert!(first.ends_with(": 3 packages"), "{first}");

        let before = Listed::read(&db_root, "r");
        assert_eq!(line(&before, None), None, "nothing to tell");
        let mirrored = line(&before, Some("u")).expect("a line");
        assert!(mirrored.ends_with(": no changes (from u)"), "{mirrored}");

        recipe("changed", "2");
        recipe("added", "1");
        std::fs::remove_dir_all(tree.join("core/gone")).expect("removed");
        std::fs::write(
            tree.join("core/kept/ZSA-1.sec.yaml"),
            [
                "id: ZSA-1",
                "package: kept",
                "summary: Test",
                "severity: high",
                "affected_range: '<2'",
                "description: Test"
            ]
            .join("\n")
        )
        .expect("an advisory");
        refresh();
        let now = line(&before, None).expect("a line");
        assert!(now.ends_with(": 1 new, 1 updated, 1 removed"), "{now}");
        let news = before.news(&db_root, "r", None);
        let (advisory, repo) = news.advisories.first().expect("an advisory");
        let mut installed: types::InstallManifest =
            serde_json::from_value(serde_json::json!({
                "name": "kept",
                "repo": "core",
                "registry_handle": "r",
                "version": "1",
                "package_type": types::PackageType::default(),
                "reason": types::InstallReason::Direct,
                "scope": types::Scope::User
            }))
            .expect("a manifest");
        assert!(concerns(advisory, repo, "r", &installed));
        assert!(!concerns(advisory, repo, "other", &installed));
        installed.version = "2".to_string();
        assert!(!concerns(advisory, repo, "r", &installed), "it is fixed");
    }

    #[test]
    fn only_a_registry_that_names_an_age_can_be_stale() {
        let day = 24 * 60 * 60;
        let warned = |max: Option<u32>, made: Option<i64>| {
            stale_warning("r", max, made, 100 * day).is_some()
        };
        assert!(warned(Some(7), Some(92 * day)));
        assert!(!warned(Some(7), Some(93 * day)));
        assert!(!warned(Some(7), Some(200 * day)), "a clock that is behind");
        assert!(!warned(Some(7), None), "nothing tells its age");
        assert!(!warned(None, Some(0)));
    }

    #[test]
    fn leftovers_of_a_killed_sync_are_cleaned_up() {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path();
        for name in [
            ".zoi-zrepoX1",
            "a.zoi-git",
            "a",
            "a.zoi-old",
            "b.zoi-old",
            "c.x"
        ] {
            std::fs::create_dir(root.join(name)).expect("directory");
        }
        remove_leftovers(root);
        let mut left: Vec<String> = std::fs::read_dir(root)
            .expect("listing")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["a", "b", "c.x"], "the only copy of b is put back");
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
