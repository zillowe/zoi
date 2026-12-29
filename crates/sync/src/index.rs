//! The published registry index: what a sync needs about every package,
//! evaluated and looked up once by the registry instead of by every client.
//!
//! Without it, a sync evaluates every recipe in Lua and fetches the
//! `.files`, `.size` and `.hash` of every archive (three requests per
//! package and sub-package). A registry that publishes an index for the
//! client's platform spares both: `index/<platform>.jsonl` sits in the
//! registry's tree, so it arrives with the Git clone or `.zrepo` snapshot
//! and is covered by the same signature check as the recipes themselves.
//!
//! The file lists, which most syncs never need, are a separate file the
//! index names with its SHA-512: in the tree, or at a URL next to the
//! archives. They are fetched only when a command's search of the local
//! database finds nothing ([`search_file_lists`]: `zoi provides`, `zoi
//! search --files`, `zoi man`, `zoi debuginfo`, `zoi package lint`), and
//! kept in Zoi's cache by their digest.
//!
//! A recipe reaches the registry before its build does. Until that is there,
//! the entry of such a package also has its last published build
//! ([`IndexEntry::previous`]), which `zoi install` installs meanwhile.
//!
//! Every part is optional. An entry is used only for the recipe it was made
//! from (its digest must match), a package only when the recipe reads
//! nothing about the host and the index was made by a Zoi at least as new
//! as this one, and an archive only when it was looked up. Everything else
//! is evaluated and fetched as without an index. See `docs/specs.mdx` for
//! the format.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zoi_core::{config, offline, types, utils as core_utils};
use zoi_db as db;
pub use zoi_db::{ArchiveInfo, PublishedBuild};

use crate::IndexContext;
use crate::retry::{Failure, Policy, Retries};

/// The index format this Zoi reads and writes.
pub const INDEX_FORMAT: u32 = 1;

/// The directory of the registry tree the index lives in.
pub const INDEX_DIR: &str = "index";

/// The `registry_meta` key holding where the file lists named by the
/// synced index are, as a [`FileListsLocation`] in JSON.
pub const FILELISTS_META_KEY: &str = "index_filelists";

/// The `registry_meta` key holding the SHA-512 of the file lists last
/// loaded into the database.
pub const FILELISTS_LOADED_META_KEY: &str = "index_filelists_loaded";

/// The largest file-lists file downloaded, compressed.
const MAX_FILELISTS_BYTES: u64 = 512 * 1024 * 1024;

/// The largest file-lists file read, decompressed.
const MAX_FILELISTS_JSON_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The zstd level the file lists are compressed with: fixed, so unchanged
/// lists give the same file (and digest) again.
const FILELISTS_ZSTD_LEVEL: i32 = 15;

/// How many commits of the registry's history are searched at most for the
/// recipe of an earlier build.
const MAX_COMMITS: usize = 5000;

/// How many archive lookups `generate` runs at a time.
const LOOKUP_JOBS: usize = 16;

/// The index file for `platform`, relative to the registry root.
#[must_use]
pub fn index_rel_path(platform: &str) -> String {
    format!("{INDEX_DIR}/{platform}.jsonl")
}

/// The first line of an index file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexHeader {
    /// Format version, [`INDEX_FORMAT`].
    pub format: u32,
    /// The platform the packages were evaluated and looked up for.
    pub platform: String,
    /// The Zoi that made the index (`zoi <version>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
    /// The file lists of the archives, when published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filelists: Option<FileListsRef>
}

/// Where the file lists are and what they hash to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListsRef {
    /// Their URL, when they are published outside the registry tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Their path in the registry tree, when they are published in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// SHA-512 of the file (hex).
    pub sha512: String,
    /// Size of the file in bytes.
    pub size: u64
}

/// One package in an index file (every line after the header).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    /// The recipe's path, relative to the registry root.
    pub path: String,
    /// The recipe's digest (`sha512-<hex>`): the entry is for this recipe
    /// only.
    pub recipe: String,
    /// What the recipe reads about the host while its metadata is
    /// evaluated: empty when nothing, absent when unknown. Only a package
    /// whose list is empty is taken from the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_keys: Option<Vec<String>>,
    /// The evaluated package.
    pub package: types::Package,
    /// The published archives, by sub-package (`""` for the package's own
    /// archive): `null` when none is published, absent when unknown.
    #[serde(default)]
    pub archives: BTreeMap<String, Option<ArchiveInfo>>,
    /// The last published build, while the newest one is not (completely)
    /// published. A Zoi before 1.44.0 does not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PublishedBuild>
}

/// The file lists of the archives one recipe publishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListEntry {
    /// The recipe's path, relative to the registry root.
    pub path: String,
    /// Package name.
    pub name: String,
    /// Package repository.
    pub repo: String,
    /// The full version the lists are for (`[epoch_]version-revision`).
    pub version: String,
    /// The sub-package the package itself installs, whose list it shares
    /// (split packages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_sub: Option<String>,
    /// File lists by sub-package (`""` for the package's own archive).
    pub files: BTreeMap<String, Vec<String>>
}

/// The file-lists file, zstd-compressed JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLists {
    /// Format version, [`INDEX_FORMAT`].
    pub format: u32,
    /// The platform of the archives.
    pub platform: String,
    /// The lists, by recipe.
    pub packages: Vec<FileListEntry>
}

/// A parsed index file.
#[derive(Debug, Clone)]
pub struct PublishedIndex {
    /// The header.
    pub header: IndexHeader,
    /// The entries, by recipe path.
    pub entries: HashMap<String, IndexEntry>,
    /// Whether the packages in it can stand in for local evaluation: the
    /// index was made by a Zoi at least as new as this one, which knows
    /// every recipe field this one does.
    pub packages_usable: bool
}

impl PublishedIndex {
    /// The entry for the recipe at `rel` whose content has `digest`.
    #[must_use]
    pub fn entry(&self, rel: &str, digest: &str) -> Option<&IndexEntry> {
        self.entries.get(rel).filter(|e| e.recipe == digest)
    }

    /// The packages it has an older build of, by recipe path.
    #[must_use]
    pub fn older_packages(&self) -> Vec<db::OlderPackage> {
        let mut packages: Vec<db::OlderPackage> = self
            .entries
            .values()
            .filter_map(|entry| {
                Some(db::OlderPackage {
                    path: entry.path.clone(),
                    name: entry.package.name.clone(),
                    repo: entry.package.repo.clone(),
                    build: entry.previous.clone()?
                })
            })
            .collect();
        packages.sort_by(|a, b| a.path.cmp(&b.path));
        packages
    }
}

/// The version of this Zoi.
fn own_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Whether an index made by `generator` (`zoi <version>`) has packages this
/// Zoi can use as they are.
fn generator_is_current(generator: Option<&str>) -> bool {
    generator
        .and_then(|g| g.strip_prefix("zoi "))
        .is_some_and(|v| {
            zoi_core::version::vercmp(v.trim(), own_version()).is_ge()
        })
}

/// Parses an index file. Lines that do not parse are left out (their
/// recipes are evaluated locally).
///
/// # Errors
///
/// Returns an error if the header is missing or not for `platform` and this
/// format.
pub fn parse_index(text: &str, platform: &str) -> Result<PublishedIndex> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header: IndexHeader = serde_json::from_str(
        lines.next().ok_or_else(|| anyhow!("the index is empty"))?
    )?;
    if header.format != INDEX_FORMAT {
        return Err(anyhow!(
            "index format {} is not supported (this Zoi reads {INDEX_FORMAT})",
            header.format
        ));
    }
    if header.platform != platform {
        return Err(anyhow!(
            "the index is for {}, not {platform}",
            header.platform
        ));
    }
    let entries = lines
        .filter_map(|line| serde_json::from_str::<IndexEntry>(line).ok())
        .map(|e| (e.path.clone(), e))
        .collect();
    let packages_usable = generator_is_current(header.generator.as_deref());
    Ok(PublishedIndex {
        header,
        entries,
        packages_usable
    })
}

/// Reads the index the registry at `registry_root` publishes for
/// `platform`; `None` when it publishes none or it cannot be used.
#[must_use]
pub fn read_index(
    registry_root: &Path,
    platform: &str,
    verbose: bool
) -> Option<PublishedIndex> {
    let path = registry_root.join(index_rel_path(platform));
    let text = fs::read_to_string(&path).ok()?;
    match parse_index(&text, platform) {
        Ok(index) => Some(index),
        Err(e) => {
            if verbose {
                println!(
                    "{} Not using the registry index {}: {e}",
                    "Warning:".yellow(),
                    path.display()
                );
            }
            None
        }
    }
}

/// Writes an index file: the header, then one entry per line, by path.
fn render_index(
    header: &IndexHeader,
    entries: &[IndexEntry]
) -> Result<String> {
    let mut out = serde_json::to_string(header)?;
    out.push('\n');
    for entry in entries {
        out.push_str(&serde_json::to_string(entry)?);
        out.push('\n');
    }
    Ok(out)
}

/// Where file lists are, as recorded for [`ensure_file_lists`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListsLocation {
    /// A URL or an absolute local path.
    pub location: String,
    /// SHA-512 of the file (hex).
    pub sha512: String,
    /// Size of the file in bytes.
    pub size: u64
}

/// Where the file lists `filelists` names are, for the registry tree at
/// `registry_root`. `None` for a path that leaves the tree.
#[must_use]
pub fn locate_file_lists(
    registry_root: &Path,
    filelists: &FileListsRef
) -> Option<FileListsLocation> {
    let location = if let Some(url) = &filelists.url {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        url.clone()
    } else {
        let rel = Path::new(filelists.path.as_deref()?);
        let inside = rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !inside {
            return None;
        }
        // The tree may be a link to a local registry: the lists are read
        // where it points, as the recipes are.
        let root =
            fs::canonicalize(registry_root).unwrap_or(registry_root.into());
        root.join(rel).to_string_lossy().into_owned()
    };
    Some(FileListsLocation {
        location,
        sha512: filelists.sha512.to_ascii_lowercase(),
        size: filelists.size
    })
}

/// The file lists the index `previous` of `platform` names, by recipe path;
/// empty when it names none.
///
/// # Errors
///
/// Returns an error if they cannot be fetched or read, or do not match.
/// Without them every archive would have to be looked up again, thousands of
/// requests to a server that may just have failed at one.
fn previous_file_lists(
    registry_root: &Path,
    platform: &str,
    previous: &PublishedIndex,
    retries: &Retries
) -> Result<HashMap<String, FileListEntry>> {
    let Some(location) = previous
        .header
        .filelists
        .as_ref()
        .and_then(|f| locate_file_lists(registry_root, f))
    else {
        return Ok(HashMap::new());
    };
    let lists = fetch_verified_with(&location, MAX_FILELISTS_BYTES, retries)
        .and_then(|bytes| decode_file_lists(&bytes))
        .with_context(|| {
            format!(
                "could not load the file lists of the {platform} index; try \
                 again later, or look every archive up again with \
                 --refresh-all"
            )
        })?;
    Ok(lists
        .packages
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect())
}

/// Reads the file at `location` (a URL or a local path, see
/// [`locate_file_lists`]), at most `max` bytes, checking its size and
/// SHA-512 against what the registry tree gives. Used for every file a
/// registry publishes outside its tree and names from it: file lists, the
/// `AppStream` catalog and its icons.
///
/// # Errors
///
/// Returns an error if it cannot be fetched or read, or does not match.
pub(crate) fn fetch_verified(
    location: &FileListsLocation,
    max: u64
) -> Result<Vec<u8>> {
    fetch_verified_with(location, max, &Retries::new(Policy::ONCE))
}

/// [`fetch_verified`], asking the server again as `retries` allows.
///
/// # Errors
///
/// Returns an error if it cannot be fetched or read, or does not match.
fn fetch_verified_with(
    location: &FileListsLocation,
    max: u64,
    retries: &Retries
) -> Result<Vec<u8>> {
    if location.size > max {
        return Err(anyhow!(
            "{} is {} bytes, more than the {max} accepted",
            location.location,
            location.size
        ));
    }
    let limit = location.size;
    let bytes = if is_remote(location) {
        if offline::is_offline() {
            return Err(anyhow!("Zoi is offline"));
        }
        // Errors name the server, not the whole URL: the URL is long and
        // says nothing the user can act on.
        let host = reqwest::Url::parse(&location.location)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| location.location.clone());
        let client = core_utils::get_http_client()?;
        retries.run(|| {
            let response =
                client.get(&location.location).send().map_err(|e| {
                    let error =
                        anyhow!("could not reach {host}: {}", root_cause(&e));
                    Failure::silent(&e, error)
                })?;
            if !response.status().is_success() {
                let error = anyhow!("{host} answered {}", response.status());
                return Err(Failure::status(&response, error));
            }
            let mut bytes = Vec::new();
            response
                .take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| Failure::Silent {
                    timed_out: e.kind() == std::io::ErrorKind::TimedOut,
                    error: e.into()
                })?;
            Ok(bytes)
        })?
    } else {
        let mut bytes = Vec::new();
        fs::File::open(&location.location)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        bytes
    };
    let digest = format!("sha512-{}", location.sha512);
    if u64::try_from(bytes.len()).ok() != Some(location.size)
        || !zoi_core::hash::bytes_match_digest(&bytes, &digest)
    {
        return Err(anyhow!(
            "{} does not match the digest the registry gives",
            location.location
        ));
    }
    Ok(bytes)
}

/// Whether `location` is fetched over HTTP(S) rather than read from disk.
fn is_remote(location: &FileListsLocation) -> bool {
    location.location.starts_with("http://")
        || location.location.starts_with("https://")
}

/// The innermost cause of `error`: for a failed request, what actually went
/// wrong (`Connection refused`, a DNS failure), without the URL the
/// outermost error repeats.
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// Zoi's cache directory for the file lists of registry `handle`:
/// `<cache>/filelists/<handle>`, or a digest of the handle when it is not a
/// plain name.
fn file_lists_cache_dir(handle: &str) -> Option<PathBuf> {
    let plain = !handle.is_empty()
        && !handle.starts_with('.')
        && handle
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let name = if plain {
        handle.to_string()
    } else {
        let digest = zoi_core::hash::bytes_digest(handle.as_bytes());
        let hex = digest.trim_start_matches("sha512-");
        hex.get(..32).unwrap_or(hex).to_string()
    };
    let root = zoi_core::cache::get_cache_root().ok()?;
    Some(root.join("filelists").join(name))
}

/// The cached file of the file lists at `location`, named by their SHA-512.
fn cached_file_lists_path(
    handle: &str,
    location: &FileListsLocation
) -> Option<PathBuf> {
    // The digest names the file: it must be one, not a path.
    if location.sha512.is_empty()
        || !location.sha512.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    Some(
        file_lists_cache_dir(handle)?
            .join(format!("{}.files.json.zst", location.sha512))
    )
}

/// The file lists at `location` from Zoi's cache, when they were fetched
/// before and still match their size and digest. A cached file that does
/// not match is removed.
fn read_cached_file_lists(
    handle: &str,
    location: &FileListsLocation
) -> Option<Vec<u8>> {
    let path = cached_file_lists_path(handle, location)?;
    let bytes = fs::read(&path).ok()?;
    let digest = format!("sha512-{}", location.sha512);
    if u64::try_from(bytes.len()).ok() == Some(location.size)
        && zoi_core::hash::bytes_match_digest(&bytes, &digest)
    {
        return Some(bytes);
    }
    let _ = fs::remove_file(&path);
    None
}

/// Keeps the file lists fetched from `location` in Zoi's cache, removing
/// the ones cached for registry `handle` before (other syncs' lists). A
/// failure only means they are fetched again next time.
fn write_cached_file_lists(
    handle: &str,
    location: &FileListsLocation,
    bytes: &[u8]
) {
    let Some(path) = cached_file_lists_path(handle, location) else {
        return;
    };
    let Some(dir) = path.parent() else {
        return;
    };
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path() != path {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = zoi_core::atomic::write(&path, bytes, 0o644);
}

/// The file lists at `location` for registry `handle`: from Zoi's cache
/// when they were fetched before, else read (fetched and cached when they
/// are published at a URL). Offline, only the cache is used.
///
/// # Errors
///
/// Returns an error if they are neither cached nor can be fetched, or do
/// not match their digest.
fn file_lists_bytes(
    handle: &str,
    location: &FileListsLocation
) -> Result<Vec<u8>> {
    if !is_remote(location) {
        return fetch_verified(location, MAX_FILELISTS_BYTES);
    }
    if let Some(bytes) = read_cached_file_lists(handle, location) {
        return Ok(bytes);
    }
    if offline::is_offline() {
        return Err(anyhow!("Zoi is offline and they are not cached"));
    }
    eprintln!(
        "{} Fetching the file lists of registry '{handle}'...",
        "::".bold().blue()
    );
    let bytes = fetch_verified(location, MAX_FILELISTS_BYTES)?;
    write_cached_file_lists(handle, location, &bytes);
    Ok(bytes)
}

/// Decompresses and parses a file-lists file.
///
/// # Errors
///
/// Returns an error if it is not valid.
fn decode_file_lists(bytes: &[u8]) -> Result<FileLists> {
    let mut json = Vec::new();
    zstd::stream::read::Decoder::new(bytes)?
        .take(MAX_FILELISTS_JSON_BYTES)
        .read_to_end(&mut json)?;
    let lists: FileLists = serde_json::from_slice(&json)?;
    if lists.format != INDEX_FORMAT {
        return Err(anyhow!(
            "file lists format {} is not supported",
            lists.format
        ));
    }
    Ok(lists)
}

/// Records, after a sync of `registry_root` into `conn`, where the file
/// lists of its index are (or that there are none). `rewritten` tells
/// whether the sync replaced any package, whose files the lists must then
/// fill in again.
///
/// # Errors
///
/// Returns an error if the database cannot be written.
pub fn record_file_lists(
    conn: &db::Connection,
    registry_root: &Path,
    index: Option<&PublishedIndex>,
    rewritten: bool
) -> Result<()> {
    let location = index
        .and_then(|i| i.header.filelists.as_ref())
        .and_then(|f| locate_file_lists(registry_root, f));
    let value = match &location {
        Some(l) => serde_json::to_string(l)?,
        None => String::new()
    };
    db::set_meta(conn, FILELISTS_META_KEY, &value)?;
    if rewritten {
        db::set_meta(conn, FILELISTS_LOADED_META_KEY, "")?;
    }
    Ok(())
}

/// The published file lists the last sync of registry `handle` recorded
/// that are not loaded into its database yet; `None` when there are none
/// (its lists came with the sync, or they are loaded).
///
/// # Errors
///
/// Returns an error if the database cannot be read.
fn pending_file_lists(
    conn: &db::Connection
) -> Result<Option<FileListsLocation>> {
    let Some(location) = db::get_meta(conn, FILELISTS_META_KEY)?
        .filter(|v| !v.is_empty())
        .and_then(|v| serde_json::from_str::<FileListsLocation>(&v).ok())
    else {
        return Ok(None);
    };
    let loaded = db::get_meta(conn, FILELISTS_LOADED_META_KEY)?;
    if loaded.as_deref() == Some(location.sha512.as_str()) {
        return Ok(None);
    }
    Ok(Some(location))
}

/// Whether registry `handle` publishes file lists its database does not
/// have yet: a search of its database alone may miss files.
#[must_use]
pub fn file_lists_pending(handle: &str) -> bool {
    db::open_connection(handle)
        .and_then(|conn| pending_file_lists(&conn))
        .is_ok_and(|pending| pending.is_some())
}

/// Loads the file lists the last sync of registry `handle` found in its
/// index into its database, when they are not loaded yet. Returns whether
/// it loaded them. A registry without published file lists is left alone:
/// its lists came with the sync.
///
/// Lists published at a URL are kept in Zoi's cache by their SHA-512, so
/// loading them again (after a sync rewrote the database, into another
/// scope's database, offline) does not download them again. Offline, only
/// the cache is used.
///
/// Commands search what the database has first and call this only when it
/// does not answer them ([`search_file_lists`]).
///
/// # Errors
///
/// Returns an error if the lists are not cached and cannot be fetched, do
/// not match their digest, or cannot be written.
pub fn ensure_file_lists(handle: &str) -> Result<bool> {
    let conn = db::open_connection(handle)?;
    let Some(location) = pending_file_lists(&conn)? else {
        return Ok(false);
    };
    let lists = decode_file_lists(&file_lists_bytes(handle, &location)?)?;
    load_file_lists(conn, handle, &lists)?;
    let conn = db::open_connection(handle)?;
    db::set_meta(&conn, FILELISTS_LOADED_META_KEY, &location.sha512)?;
    db::close_cached_connections();
    Ok(true)
}

/// [`ensure_file_lists`] for a command about to search the file lists of
/// registry `handle`: a failure is reported in one line, and the search
/// goes on with what the database has. Returns whether lists were loaded,
/// so a search that found nothing is worth running again.
pub fn prepare_file_search(handle: &str) -> bool {
    match ensure_file_lists(handle) {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!(
                "{} Could not load the file lists of registry '{handle}': {e}",
                "Warning:".yellow()
            );
            false
        }
    }
}

/// What [`search_file_lists`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSearch<T> {
    /// The results, in the order of the registries searched.
    pub results: Vec<T>,
    /// Whether they come from the local databases alone while a registry
    /// publishes file lists they do not have: more may match there (the
    /// command can say how to search them, e.g. `--refresh`).
    pub partial: bool
}

/// Searches the registries `handles` with `query` (one registry's handle
/// to its results), local first: what their databases already have (the
/// synced packages and commands, capabilities, and any file lists loaded
/// before or synced with them) answers when it finds anything, and nothing
/// is fetched. Only when it finds nothing, or with `refresh`, are the
/// published file lists loaded ([`prepare_file_search`]: from the cache,
/// else fetched) and the search run again.
pub fn search_file_lists<T>(
    handles: &[String],
    refresh: bool,
    mut query: impl FnMut(&str) -> Vec<T>
) -> FileSearch<T> {
    if !refresh {
        let local = query_all(handles, &mut query);
        if !local.is_empty() {
            let partial = handles.iter().any(|h| file_lists_pending(h));
            return FileSearch {
                results: local,
                partial
            };
        }
    }
    let mut loaded = false;
    for handle in handles {
        loaded |= prepare_file_search(handle);
    }
    let results = if loaded || refresh {
        query_all(handles, &mut query)
    } else {
        Vec::new()
    };
    FileSearch {
        results,
        partial: false
    }
}

/// The results of `query` for each of `handles`, in order.
fn query_all<T>(
    handles: &[String],
    query: &mut impl FnMut(&str) -> Vec<T>
) -> Vec<T> {
    let mut out = Vec::new();
    for handle in handles {
        out.extend(query(handle));
    }
    out
}

/// Loads the file lists of each registry at most once, the first time a
/// search of its database comes up empty: for commands that run many
/// searches (`zoi package lint`), so lists are fetched only when one needs
/// them.
#[derive(Debug, Default)]
pub struct LazyFileLists {
    /// The registries whose lists were tried already.
    tried: std::sync::Mutex<HashSet<String>>
}

impl LazyFileLists {
    /// Loads the file lists of registry `handle` the first time it is
    /// asked ([`prepare_file_search`]). Returns whether they were loaded
    /// now, so the search that came up empty is worth running again.
    pub fn load(&self, handle: &str) -> bool {
        let first = self
            .tried
            .lock()
            .is_ok_and(|mut tried| tried.insert(handle.to_string()));
        first && prepare_file_search(handle)
    }
}

/// Writes `lists` into the database of registry `handle`: each list
/// replaces the files of the package row it is for, when that row is for
/// the same version.
///
/// # Errors
///
/// Returns an error if the database cannot be written.
fn load_file_lists(
    mut conn: db::Connection,
    handle: &str,
    lists: &FileLists
) -> Result<()> {
    let tx = conn.transaction()?;
    for entry in &lists.packages {
        let mut targets: Vec<(Option<&str>, &Vec<String>)> = entry
            .files
            .iter()
            .map(|(sub, files)| {
                (Some(sub.as_str()).filter(|s| !s.is_empty()), files)
            })
            .collect();
        if let Some(main) = &entry.main_sub
            && let Some(files) = entry.files.get(main)
        {
            targets.push((None, files));
        }
        for (sub, files) in targets {
            let Ok(id) =
                db::get_package_id(&tx, &entry.name, sub, &entry.repo, handle)
            else {
                continue;
            };
            if db::get_package_full_version(&tx, id)?.as_deref()
                != Some(entry.version.as_str())
            {
                continue;
            }
            db::clear_package_files(&tx, id)?;
            db::index_package_files(&tx, id, files)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// What [`generate`] does.
#[derive(Debug, Clone, Default)]
pub struct IndexOptions {
    /// The platforms to make an index for.
    pub platforms: Vec<String>,
    /// Where the file lists will be published, with `{file}` for their file
    /// name (and optionally `{platform}`, `{digest}`: the first 16 hex
    /// digits of their SHA-512). Without it they go in the tree, next to
    /// the index.
    pub filelists_url: Option<String>,
    /// Where to write the file lists when they are published at
    /// `filelists_url`.
    pub filelists_out: Option<PathBuf>,
    /// Recipes (paths relative to the registry root) whose archives are
    /// looked up again even when the index has them, as after a rebuild.
    pub refresh: Vec<String>,
    /// Look every archive up again.
    pub refresh_all: bool
}

/// What [`generate`] did for one platform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlatformReport {
    /// The platform.
    pub platform: String,
    /// Recipes in the index.
    pub packages: usize,
    /// Recipes carried over from the previous index unchanged.
    pub reused: usize,
    /// Recipes evaluated and looked up again.
    pub looked_up: usize,
    /// Archives left out because they could not be looked up.
    pub left_out: usize,
    /// Recipes whose metadata depends on the host.
    pub host_dependent: usize,
    /// The file-lists file written, when there is one.
    pub filelists: Option<PathBuf>
}

/// Makes (or brings up to date) the index of the registry at
/// `registry_root` for each platform of `opts`: `index/<platform>.jsonl`
/// and its file lists.
///
/// Like the client cache it replaces, it is incremental: a recipe whose
/// digest is unchanged, and whose archives were all found last time with
/// their hash, sizes and file list, is carried over without being evaluated
/// or looked up again. Archives not published yet, or without one of these,
/// are looked up on every run until they have them. Until then the entry of
/// such a package has its last published build ([`IndexEntry::previous`]),
/// which takes the recipe of that build from the registry's Git history.
///
/// A lookup that fails is made again a few times. An archive one of whose
/// lookups keeps failing is left out: clients look it up themselves, and so
/// does the next run.
///
/// Offline nothing can be looked up: unchanged recipes are carried over as
/// they are, with the file lists of the previous index, and the archives of
/// all others are left out.
///
/// # Errors
///
/// Returns an error if the registry cannot be read, the file lists of the
/// previous index cannot be loaded (they are not needed with
/// [`IndexOptions::refresh_all`]) or the index cannot be written.
pub fn generate(
    registry_root: &Path,
    opts: &IndexOptions
) -> Result<Vec<PlatformReport>> {
    generate_with(registry_root, opts, core_utils::get_http_client().ok())
}

/// [`generate`], looking archives up with `client`; without one (offline)
/// nothing is looked up.
///
/// # Errors
///
/// As [`generate`].
pub(crate) fn generate_with(
    registry_root: &Path,
    opts: &IndexOptions,
    client: Option<&reqwest::blocking::Client>
) -> Result<Vec<PlatformReport>> {
    let repo_config = config::read_repo_config(registry_root)?;
    let mut recipes: Vec<PathBuf> = WalkDir::new(registry_root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
        .filter_map(std::result::Result::ok)
        .filter(|e| {
            e.file_type().is_file()
                && e.file_name().to_string_lossy().ends_with(".pkg.lua")
        })
        .map(walkdir::DirEntry::into_path)
        .collect();
    recipes.sort();
    let refresh: HashSet<&str> =
        opts.refresh.iter().map(String::as_str).collect();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(LOOKUP_JOBS)
        .build()?;
    let retries = Retries::new(Policy::GENERATE);

    let mut reports = Vec::new();
    for platform in &opts.platforms {
        let ctx = IndexContext {
            registry_path: registry_root,
            client,
            retries: &retries,
            repo_config: Some(&repo_config),
            platform,
            published: None,
            recorded: None
        };
        let previous = read_index(registry_root, platform, true);
        let offline = cannot_look_up(&ctx);
        let previous_lists = match &previous {
            Some(p) if !opts.refresh_all && !offline => {
                previous_file_lists(registry_root, platform, p, &retries)?
            }
            _ => HashMap::new()
        };

        let results: Vec<(IndexEntry, Option<FileListEntry>, bool)> = pool
            .install(|| {
                recipes
                    .par_iter()
                    .filter_map(|path| {
                        let rel = zoi_core::utils::with_forward_slashes(
                            &path
                                .strip_prefix(registry_root)
                                .unwrap_or(path)
                                .to_string_lossy()
                        );
                        let force =
                            opts.refresh_all || refresh.contains(rel.as_str());
                        let before = previous
                            .as_ref()
                            .and_then(|p| p.entries.get(&rel))
                            .map(|e| (e, previous_lists.get(&rel)));
                        index_entry(&ctx, path, rel, before, force)
                    })
                    .collect()
            });

        let mut report = PlatformReport {
            platform: platform.clone(),
            packages: results.len(),
            ..PlatformReport::default()
        };
        let mut entries = Vec::new();
        let mut lists = Vec::new();
        for (entry, list, reused) in results {
            if reused {
                report.reused += 1;
            } else {
                report.looked_up += 1;
            }
            if entry.host_keys.as_ref().is_none_or(|k| !k.is_empty()) {
                report.host_dependent += 1;
            }
            report.left_out += archive_keys(&entry.package)
                .iter()
                .filter(|key| !entry.archives.contains_key(*key))
                .count();
            entries.push(entry);
            lists.extend(list);
        }

        let index_dir = registry_root.join(INDEX_DIR);
        fs::create_dir_all(&index_dir)?;
        let filelists = if offline {
            // No list is new, and each names the version it is for.
            previous.and_then(|p| p.header.filelists)
        } else if lists.is_empty() {
            None
        } else {
            let (reference, written) =
                write_file_lists(registry_root, platform, lists, opts)?;
            report.filelists = Some(written);
            Some(reference)
        };
        let header = IndexHeader {
            format: INDEX_FORMAT,
            platform: platform.clone(),
            generator: Some(format!("zoi {}", own_version())),
            filelists
        };
        zoi_core::atomic::write(
            &registry_root.join(index_rel_path(platform)),
            render_index(&header, &entries)?,
            0o644
        )?;
        reports.push(report);
    }
    let left_out: usize = reports.iter().map(|r| r.left_out).sum();
    if left_out > 0 {
        let reason = if client.is_none() { " offline" } else { "" };
        eprintln!(
            "{} {left_out} archive(s) could not be looked up{reason} and are \
             left out of the index; run the command again to add them.",
            "Warning:".yellow()
        );
    }
    Ok(reports)
}

/// Writes the file lists of `platform`: in the tree, or to
/// `opts.filelists_out` named after their digest when they are published at
/// `opts.filelists_url`. Returns their reference and the file written.
fn write_file_lists(
    registry_root: &Path,
    platform: &str,
    packages: Vec<FileListEntry>,
    opts: &IndexOptions
) -> Result<(FileListsRef, PathBuf)> {
    let lists = FileLists {
        format: INDEX_FORMAT,
        platform: platform.to_string(),
        packages
    };
    let json = serde_json::to_vec(&lists)?;
    let bytes =
        zstd::stream::encode_all(json.as_slice(), FILELISTS_ZSTD_LEVEL)?;
    let digest = zoi_core::hash::bytes_digest(&bytes);
    let sha512 = digest.trim_start_matches("sha512-").to_string();
    let size = u64::try_from(bytes.len())?;
    if let Some(template) = &opts.filelists_url {
        let short = sha512.get(..16).unwrap_or(&sha512);
        let name = format!("{platform}-{short}.files.json.zst");
        let out_dir = opts
            .filelists_out
            .clone()
            .unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&out_dir)?;
        let written = out_dir.join(&name);
        zoi_core::atomic::write(&written, &bytes, 0o644)?;
        let url = template
            .replace("{file}", &name)
            .replace("{platform}", platform)
            .replace("{digest}", short);
        // Lists published elsewhere do not stay in the tree.
        let _ =
            fs::remove_file(registry_root.join(in_tree_file_lists(platform)));
        return Ok((
            FileListsRef {
                url: Some(url),
                path: None,
                sha512,
                size
            },
            written
        ));
    }
    let rel = in_tree_file_lists(platform);
    let written = registry_root.join(&rel);
    zoi_core::atomic::write(&written, &bytes, 0o644)?;
    Ok((
        FileListsRef {
            url: None,
            path: Some(rel),
            sha512,
            size
        },
        written
    ))
}

/// The file lists of `platform` in the tree, relative to its root.
fn in_tree_file_lists(platform: &str) -> String {
    format!("{INDEX_DIR}/{platform}.files.json.zst")
}

/// The full version of `pkg` (`[epoch_]version-revision`).
pub(crate) fn full_version(pkg: &types::Package) -> String {
    zoi_core::version::file_version(
        pkg.epoch,
        pkg.version.as_deref().unwrap_or("latest"),
        &pkg.revision
    )
}

/// The archives `pkg` publishes, by [`IndexEntry::archives`] key: one per
/// sub-package for a split package, else its own.
pub(crate) fn archive_keys(pkg: &types::Package) -> Vec<String> {
    match &pkg.sub_packages {
        Some(subs) if !subs.is_empty() => subs.clone(),
        _ => vec![String::new()]
    }
}

/// Whether `pkg` is built for `platform` at all.
fn builds_for(pkg: &types::Package, platform: &str) -> bool {
    pkg.platforms.as_ref().is_none_or(|platforms| {
        platforms.is_empty()
            || core_utils::is_platform_compatible(platform, platforms)
    })
}

/// Whether the registry publishes files about its archives, but there is no
/// client to look them up with (Zoi is offline).
fn cannot_look_up(ctx: &IndexContext) -> bool {
    ctx.client.is_none() && crate::publishes_archive_info(ctx)
}

/// Whether everything the registry publishes about each archive of `entry`
/// is in it and in its file lists. The `.deps` is not asked for: archives
/// built without detection have none.
fn is_whole(
    ctx: &IndexContext,
    entry: &IndexEntry,
    lists: Option<&FileListEntry>
) -> bool {
    let hashes = crate::archive_template(ctx, |p| p.hash.as_ref()).is_some();
    let sizes = crate::archive_template(ctx, |p| p.size.as_ref()).is_some();
    let files = crate::archive_template(ctx, |p| p.files.as_ref()).is_some();
    let lists = lists.filter(|l| l.version == full_version(&entry.package));
    archive_keys(&entry.package).iter().all(|key| {
        let Some(Some(info)) = entry.archives.get(key) else {
            return false;
        };
        (!hashes || info.hash.is_some())
            && (!sizes || info.size.is_some())
            && (!files || lists.is_some_and(|l| l.files.contains_key(key)))
    })
}

/// The index entry (and file lists) of the recipe at `path`, carried over
/// from `before` when the recipe is unchanged and nothing about its archives
/// is missing ([`is_whole`]), else evaluated and looked up. The flag is `true`
/// when carried over. `None` when the recipe cannot be read or evaluated.
fn index_entry(
    ctx: &IndexContext,
    path: &Path,
    rel: String,
    before: Option<(&IndexEntry, Option<&FileListEntry>)>,
    force: bool
) -> Option<(IndexEntry, Option<FileListEntry>, bool)> {
    let content = fs::read(path).ok()?;
    let recipe = zoi_core::hash::bytes_digest(&content);

    if !force
        && let Some((entry, lists)) = before
        && entry.recipe == recipe
    {
        let built = builds_for(&entry.package, ctx.platform);
        // Offline, what an earlier run looked up is the best there is.
        if !built || cannot_look_up(ctx) || is_whole(ctx, entry, lists) {
            return Some((entry.clone(), lists.cloned(), true));
        }
    }

    // Evaluated with its reads of the host traced: a recipe that read
    // nothing but its platform is the same everywhere.
    let (pkg, trace) =
        crate::parse_recipe_traced(ctx.registry_path, path, ctx.platform)?;
    let host_keys = Some(trace.host_keys());
    let mut archives = BTreeMap::new();
    let mut files = BTreeMap::new();
    let built = builds_for(&pkg, ctx.platform);
    for key in archive_keys(&pkg) {
        if !built {
            archives.insert(key, None);
            continue;
        }
        if cannot_look_up(ctx) {
            continue;
        }
        let sub = Some(key.as_str()).filter(|k| !k.is_empty());
        let info = crate::lookup_archive(ctx, &pkg, sub);
        // A lookup failed: what the others found is left out too. Clients
        // look up an archive that is not in the index themselves, but take
        // one that is for all there is to know.
        if !info.complete {
            continue;
        }
        if !info.found() {
            archives.insert(key, None);
            continue;
        }
        if let Some(list) = info.files {
            files.insert(key.clone(), list);
        }
        archives.insert(
            key,
            Some(ArchiveInfo {
                name: info.name,
                hash: info.hash,
                size: info.sizes,
                deps: info.deps
            })
        );
    }
    let lists = (!files.is_empty()).then(|| FileListEntry {
        path: rel.clone(),
        name: pkg.name.clone(),
        repo: pkg.repo.clone(),
        version: full_version(&pkg),
        main_sub: pkg.sub_packages.as_ref().filter(|s| !s.is_empty()).map(
            |_| {
                pkg.main_subs
                    .as_ref()
                    .and_then(|subs| subs.first().cloned())
                    .unwrap_or_else(|| "main".to_string())
            }
        ),
        files
    });
    let mut entry = IndexEntry {
        path: rel,
        recipe,
        host_keys,
        package: pkg,
        archives,
        previous: None
    };
    if built && let Some((before, _)) = before {
        entry.previous = previous_build(ctx, &entry, before);
    }
    Some((entry, lists, false))
}

/// Whether every archive of `entry` is published.
fn is_published(entry: &IndexEntry) -> bool {
    archive_keys(&entry.package)
        .iter()
        .all(|key| matches!(entry.archives.get(key), Some(Some(_))))
}

/// The last published build of the package of `entry`, whose entry in the
/// index before was `before`. `None` when the newest build is published, when
/// there is no older one, and when its recipe is not known any more.
fn previous_build(
    ctx: &IndexContext,
    entry: &IndexEntry,
    before: &IndexEntry
) -> Option<PublishedBuild> {
    if is_published(entry) {
        return None;
    }
    let newest = full_version(&entry.package);
    let is_older = |version: &str| {
        zoi_core::version::is_newer(
            zoi_core::version::FullVersion::parse(version),
            zoi_core::version::FullVersion::parse(&newest)
        )
    };
    let kept = before.previous.clone().filter(|b| is_older(&b.version));
    // A complete build is better than the parts of a later one.
    if before.recipe == entry.recipe
        || (kept.is_some() && !is_published(before))
    {
        return kept;
    }
    let version = full_version(&before.package);
    let archives: BTreeMap<String, ArchiveInfo> = before
        .archives
        .iter()
        .filter_map(|(key, info)| Some((key.clone(), info.clone()?)))
        .collect();
    if archives.is_empty() || !is_older(&version) {
        return kept;
    }
    let recipe = recipe_in_history(ctx, before, &version).or_else(|| {
        eprintln!(
            "{} The recipe of {} {version} cannot be read from the registry's \
             Git history: that build is not offered until {newest} is \
             published.",
            "Warning:".yellow(),
            before.path
        );
        None
    });
    recipe
        .map(|recipe| PublishedBuild {
            version,
            recipe,
            archives
        })
        .or(kept)
}

/// The text of the recipe `before` was made from, of the build `version`,
/// from the registry's Git history. `None` when it is not there, or does not
/// describe that build by itself: it may read files next to it that have
/// changed since.
fn recipe_in_history(
    ctx: &IndexContext,
    before: &IndexEntry,
    version: &str
) -> Option<String> {
    let root = ctx.registry_path.canonicalize().ok()?;
    let repo = git2::Repository::discover(&root).ok()?;
    let workdir = repo.workdir()?.canonicalize().ok()?;
    let path = root.strip_prefix(&workdir).ok()?.join(&before.path);
    let mut walk = repo.revwalk().ok()?;
    walk.push_head().ok()?;
    walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
        .ok()?;
    let mut last = None;
    let text = walk.flatten().take(MAX_COMMITS).find_map(|commit| {
        let blob = repo
            .find_commit(commit)
            .and_then(|commit| commit.tree())
            .and_then(|tree| tree.get_path(&path))
            .ok()?
            .id();
        // Most commits leave the recipe alone.
        if last.replace(blob) == Some(blob) {
            return None;
        }
        let blob = repo.find_blob(blob).ok()?;
        zoi_core::hash::bytes_match_digest(blob.content(), &before.recipe)
            .then(|| String::from_utf8(blob.content().to_vec()).ok())
            .flatten()
    })?;

    let scratch = tempfile::Builder::new()
        .prefix("zoi-index-")
        .tempdir()
        .ok()?;
    let alone = scratch.path().join(Path::new(&before.path).file_name()?);
    fs::write(&alone, &text).ok()?;
    let (pkg, _) = zoi_lua::parser::parse_lua_package_traced(
        alone.to_str()?,
        ctx.platform,
        None,
        None,
        true
    )
    .ok()?;
    (pkg.name == before.package.name
        && full_version(&pkg) == version
        && archive_keys(&pkg) == archive_keys(&before.package))
    .then_some(text)
}

#[cfg(test)]
mod tests {
    //! Tests for the index format.

    use super::*;

    /// An index entry for a package `name` 1.0-1 with the given archives.
    fn entry(
        name: &str,
        archives: BTreeMap<String, Option<ArchiveInfo>>
    ) -> IndexEntry {
        IndexEntry {
            path: format!("main/{name}/{name}.pkg.lua"),
            recipe: "sha512-00".into(),
            host_keys: Some(Vec::new()),
            package: types::Package {
                name: name.into(),
                repo: "main".into(),
                version: Some("1.0".into()),
                revision: "1".into(),
                ..Default::default()
            },
            archives,
            previous: None
        }
    }

    #[test]
    fn an_index_round_trips_one_entry_per_line() {
        let header = IndexHeader {
            format: INDEX_FORMAT,
            platform: "linux-amd64".into(),
            generator: Some(format!("zoi {}", own_version())),
            filelists: None
        };
        let mut archives = BTreeMap::new();
        archives.insert(
            String::new(),
            Some(ArchiveInfo {
                name: "a-1.0-1-linux-amd64.zpa".into(),
                hash: Some("ab".repeat(64)),
                size: Some((10, 20)),
                deps: None
            })
        );
        let text = render_index(
            &header,
            &[entry("a", archives), entry("b", BTreeMap::new())]
        )
        .expect("render");
        assert_eq!(text.lines().count(), 3);

        let index = parse_index(&text, "linux-amd64").expect("parse");
        assert!(index.packages_usable);
        assert_eq!(index.entries.len(), 2);
        assert!(index.entry("main/a/a.pkg.lua", "sha512-00").is_some());
        assert!(index.entry("main/a/a.pkg.lua", "sha512-01").is_none());
        assert!(parse_index(&text, "linux-arm64").is_err());
    }

    #[test]
    fn an_older_generator_only_lends_its_archives() {
        assert!(!generator_is_current(Some("zoi 0.1.0")));
        assert!(!generator_is_current(None));
        assert!(generator_is_current(Some(&format!(
            "zoi {}",
            own_version()
        ))));
        assert!(generator_is_current(Some("zoi 999.0.0")));
    }

    #[test]
    fn file_lists_outside_the_tree_are_refused() {
        let root = Path::new("/srv/registry");
        let reference = |path: &str| FileListsRef {
            url: None,
            path: Some(path.into()),
            sha512: "00".into(),
            size: 1
        };
        assert!(locate_file_lists(root, &reference("../x")).is_none());
        assert!(locate_file_lists(root, &reference("/etc/x")).is_none());
        assert!(
            locate_file_lists(root, &reference("index/a.files.json.zst"))
                .is_some()
        );
        let file_url = FileListsRef {
            url: Some("file:///etc/passwd".into()),
            path: None,
            sha512: "00".into(),
            size: 1
        };
        assert!(locate_file_lists(root, &file_url).is_none());
    }

    #[test]
    fn file_lists_round_trip_through_zstd() {
        let lists = FileLists {
            format: INDEX_FORMAT,
            platform: "linux-amd64".into(),
            packages: vec![FileListEntry {
                path: "main/a/a.pkg.lua".into(),
                name: "a".into(),
                repo: "main".into(),
                version: "1.0-1".into(),
                main_sub: None,
                files: BTreeMap::from([(
                    String::new(),
                    vec!["usr/bin/a".to_string()]
                )])
            }]
        };
        let json = serde_json::to_vec(&lists).expect("json");
        let bytes = zstd::stream::encode_all(json.as_slice(), 3).expect("zstd");
        assert_eq!(decode_file_lists(&bytes).expect("decode"), lists);
    }
}
