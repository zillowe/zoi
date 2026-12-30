//! The last published build of each package whose newest one is not published
//! yet, as the registry's index gives it.
//!
//! A sync records them with the registry's metadata ([`set_older_packages`]).
//! To resolve with some of them, [`write_older_index`] makes a copy of the
//! registry's database that has those packages at their older build, for a
//! [`zoi_resolver::older::View`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::Result;
use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};
use serde::{Deserialize, Serialize};
use zoi_core::types;

use crate::{
    DeltaStep, IndexCacheEntry, SubArchiveInfo, delete_indexed_package,
    get_meta, get_package_id, index_package_files, read_connection, set_meta,
    set_package_archive_name, set_package_hash, set_package_sizes,
    setup_schema, update_package
};

/// The `registry_meta` key holding the older builds, as [`OlderPackage`]s in
/// JSON.
pub(crate) const OLDER_META_KEY: &str = "index_older_builds";

/// One published archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveInfo {
    /// The archive's file name.
    pub name: String,
    /// Its digest, as its `.hash` publishes it (hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Download and installed size, from its `.size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(u64, u64)>,
    /// What its build detected it provides and needs, from its `.deps`
    /// (shared libraries, pkg-config packages; see
    /// [`zoi_core::autodeps`]). Absent for archives built without
    /// detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<zoi_core::autodeps::DetectedDeps>,
    /// The deltas that lead to it from the builds before: the one that makes
    /// it, the one that makes the build that is applied to, and so on. Empty
    /// when there is no delta, absent when that is not known.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::versions::lenient_deltas"
    )]
    pub deltas: Option<Vec<DeltaStep>>
}

/// A published build of a package that is not its newest: all that is needed
/// to install it.
///
/// It has the recipe's text, not the package it describes: most recipes read
/// something about the machine they are evaluated on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedBuild {
    /// Its full version (`[epoch_]version-revision`).
    pub version: String,
    /// The text of the recipe it was built from.
    pub recipe: String,
    /// Its published archives, by sub-package (`""` for the package's own).
    pub archives: BTreeMap<String, ArchiveInfo>
}

/// A package of a registry whose newest build is not published, with its last
/// published one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OlderPackage {
    /// The recipe's path, relative to the registry root.
    pub path: String,
    /// The package's name.
    pub name: String,
    /// The package's repository.
    pub repo: String,
    /// The build.
    pub build: PublishedBuild
}

/// Records the older builds the index of a registry has, in place of those
/// of the last sync.
///
/// # Errors
///
/// Returns an error if the database cannot be written.
pub fn set_older_packages(
    conn: &Connection,
    packages: &[OlderPackage]
) -> Result<()> {
    set_meta(conn, OLDER_META_KEY, &serde_json::to_string(packages)?)
}

/// The older builds the last sync of registry `registry_handle` found in its
/// index; none when it has no database.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn older_packages(registry_handle: &str) -> Result<Vec<OlderPackage>> {
    // Opening a database that does not exist would create an empty one.
    if !crate::get_db_path(registry_handle)?.is_file() {
        return Ok(Vec::new());
    }
    let conn = read_connection(registry_handle)?;
    Ok(get_meta(&conn, OLDER_META_KEY)?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default())
}

/// Tells which build of a package an update takes while its newest is not
/// published, by what the synced indexes say. For what only counts or lists
/// updates: resolving also looks at whether the build fits.
#[derive(Debug, Default)]
pub struct LastPublished(HashMap<String, Vec<OlderPackage>>);

impl LastPublished {
    /// The full version of the last published build of a (sub-)package, if
    /// the index of its registry has one and not the archive of the newest.
    pub fn instead_of_newest(
        &mut self,
        registry_handle: &str,
        repo: &str,
        name: &str,
        sub_package: Option<&str>
    ) -> Option<String> {
        let version = self
            .0
            .entry(registry_handle.to_string())
            .or_insert_with(|| {
                older_packages(registry_handle).unwrap_or_default()
            })
            .iter()
            .find(|older| older.name == name && older.repo == repo)
            .map(|older| &older.build)
            .filter(|build| {
                sub_package.is_none_or(|sub| build.archives.contains_key(sub))
            })
            .map(|build| build.version.clone())?;
        crate::get_indexed_archive(registry_handle, name, sub_package, repo)
            .is_ok_and(|archive| archive.is_none())
            .then_some(version)
    }
}

/// Adds to the `bins` of `pkg` the commands that it is registered for in
/// `alternatives`. A split package declares them for all its sub-packages:
/// there, only those of the binaries of `pkg`.
fn add_alternative_commands(pkg: &mut types::Package) {
    let Some(alternatives) = &pkg.alternatives else {
        return;
    };
    let is_split = pkg.sub_packages.as_ref().is_some_and(|s| !s.is_empty());
    let mut bins = pkg.bins.clone().unwrap_or_default();
    let name = |path: &str| path.rsplit('/').next().map(str::to_string);
    for entry in alternatives {
        let has_program = !is_split
            || name(&entry.path).is_some_and(|program| bins.contains(&program));
        if let Some(command) = name(&entry.link)
            && has_program
            && !bins.contains(&command)
        {
            bins.push(command);
        }
    }
    if !bins.is_empty() {
        pkg.bins = Some(bins);
    }
}

/// Writes the rows of `pkg`, indexed as `entry`, for the registry
/// `registry_handle`: one for the package itself and one for each of its
/// sub-packages, with what is known about their archives. The caller removed
/// the rows of an earlier build.
///
/// # Errors
///
/// Returns an error if the package's own row cannot be written, or the disk
/// is full. Another problem with a sub-package is a warning.
pub fn write_indexed_package(
    conn: &Connection,
    pkg: &types::Package,
    registry_handle: &str,
    entry: &IndexCacheEntry
) -> Result<()> {
    // Each row gets the binaries and provides of what it installs: a
    // sub-package can declare its own, and the package itself installs
    // its default sub-package. With a binary come the commands it is an
    // alternative for (`cc` with `gcc`), so that a search finds them.
    let for_sub = |sub: Option<&str>| {
        let mut narrowed = pkg.clone();
        narrowed.apply_sub_package(sub);
        add_alternative_commands(&mut narrowed);
        narrowed
    };
    let pkg_id = update_package(
        conn,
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
    let sub_info = |sub: &str| entry.subs.iter().find(|info| info.sub == sub);
    let main_info = sub_info(main_sub.as_str());
    let (plain_files, plain_sizes) = if entry.subs.is_empty() {
        (entry.files.as_ref(), entry.sizes)
    } else {
        main_info.map_or((None, None), |info| (info.files.as_ref(), info.sizes))
    };
    let (plain_hash, plain_name) = if entry.subs.is_empty() {
        (entry.hash.as_deref(), entry.name.as_deref())
    } else {
        main_info.map_or((None, None), |info| {
            (info.hash.as_deref(), info.name.as_deref())
        })
    };
    if let Some((down_size, install_size)) = plain_sizes {
        unless_full(set_package_sizes(conn, pkg_id, down_size, install_size))?;
    }
    // The archive's `.hash`, as published when this sync ran. Online,
    // the installer fetches the `.hash` of the archive it downloads
    // again; this copy is what an offline install from the cache checks
    // against. An empty value clears a stale one.
    unless_full(set_package_hash(conn, pkg_id, plain_hash.unwrap_or("")))?;
    // With its name, an install knows without asking that it is there.
    unless_full(set_package_archive_name(
        conn,
        pkg_id,
        plain_name.unwrap_or("")
    ))?;

    for sub in pkg.sub_packages.iter().flatten() {
        if let Err(e) = update_package(
            conn,
            &for_sub(Some(sub)),
            registry_handle,
            None,
            Some(sub),
            None
        ) {
            if zoi_core::space::is_full(&e) {
                return Err(e);
            }
            eprintln!(
                "Warning: failed to sync sub-package '{}:{}': {}",
                pkg.name, sub, e
            );
        } else if let Ok(sub_id) = get_package_id(
            conn,
            &pkg.name,
            Some(sub),
            &pkg.repo,
            registry_handle
        ) {
            let info = sub_info(sub.as_str());
            if let Some((down_size, install_size)) = info.and_then(|i| i.sizes)
            {
                let _ =
                    set_package_sizes(conn, sub_id, down_size, install_size);
            }
            if let Some(list) = info.and_then(|i| i.files.as_ref()) {
                unless_full(index_package_files(conn, sub_id, list))?;
            }
            unless_full(set_package_hash(
                conn,
                sub_id,
                info.and_then(|i| i.hash.as_deref()).unwrap_or("")
            ))?;
            unless_full(set_package_archive_name(
                conn,
                sub_id,
                info.and_then(|i| i.name.as_deref()).unwrap_or("")
            ))?;
        }
    }

    if let Some(list) = plain_files {
        unless_full(index_package_files(conn, pkg_id, list))?;
    }
    Ok(())
}

/// Adds the rows of `table` that `filter` (SQL, after the table's name)
/// selects in `from` to the same table of `to`.
///
/// # Errors
///
/// Returns an error if a row cannot be read or written.
fn copy_rows(
    from: &Connection,
    to: &Connection,
    table: &str,
    filter: &str
) -> Result<()> {
    let mut read = from.prepare(&format!("SELECT * FROM {table} {filter}"))?;
    let columns: Vec<String> = read.column_names().map(String::from).collect();
    let marks = vec!["?"; columns.len()].join(", ");
    let mut write = to.prepare(&format!(
        "INSERT INTO {table} ({}) VALUES ({marks})",
        columns.join(", ")
    ))?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        let values = (0..columns.len())
            .map(|column| row.get::<_, Value>(column))
            .collect::<rusqlite::Result<Vec<Value>>>()?;
        write.execute(params_from_iter(values))?;
    }
    Ok(())
}

/// The index entry of the older build `older`, whose recipe describes `pkg`.
fn older_entry(
    older: &OlderPackage,
    pkg: &types::Package
) -> Result<IndexCacheEntry> {
    let own = older.build.archives.get("");
    let subs = pkg
        .sub_packages
        .iter()
        .flatten()
        .map(|sub| {
            let archive = older.build.archives.get(sub);
            SubArchiveInfo {
                sub: sub.clone(),
                files: None,
                sizes: archive.and_then(|a| a.size),
                hash: archive.and_then(|a| a.hash.clone()),
                name: archive.map(|a| a.name.clone())
            }
        })
        .collect();
    Ok(IndexCacheEntry {
        path: older.path.clone(),
        fingerprint: String::new(),
        package_json: serde_json::to_string(pkg)?,
        files: None,
        sizes: own.and_then(|a| a.size),
        hash: own.and_then(|a| a.hash.clone()),
        name: own.map(|a| a.name.clone()),
        subs,
        complete: true,
        fetched_at: 0
    })
}

/// Makes the database `to`, a copy of what a resolution reads of registry
/// `registry_handle`'s, in which each package of `packages` is at its older
/// build, as the package its recipe describes.
///
/// # Errors
///
/// Returns an error if the registry's database cannot be read or the new one
/// cannot be written.
pub fn write_older_index(
    registry_handle: &str,
    packages: &[(OlderPackage, types::Package)],
    to: &Path
) -> Result<()> {
    let from = read_connection(registry_handle)?;
    let mut conn = Connection::open(to)?;
    // It is made for one resolution and thrown away.
    conn.execute_batch(
        "PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF; PRAGMA \
         foreign_keys = ON;"
    )?;
    setup_schema(&conn)?;
    let tx = conn.transaction()?;
    // Nothing here is searched for by its text.
    for trigger in ["ai", "ad", "au"] {
        tx.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS packages_{trigger}; DROP TRIGGER IF \
             EXISTS package_files_{trigger};"
        ))?;
    }
    copy_rows(&from, &tx, "packages", "")?;
    copy_rows(&from, &tx, "package_capabilities", "")?;
    copy_rows(&from, &tx, "index_cache", "")?;
    // Of the files, only what a resolution looks for: the libraries and
    // pkg-config files of builds that did not record what they provide.
    copy_rows(
        &from,
        &tx,
        "package_files",
        "WHERE path LIKE '%.so%' OR path LIKE '%.pc'"
    )?;
    for (older, pkg) in packages {
        delete_indexed_package(&tx, &older.name, &older.repo)?;
        let entry = older_entry(older, pkg)?;
        write_indexed_package(&tx, pkg, registry_handle, &entry)?;
        tx.execute(
            "UPDATE index_cache SET package_json = ?1 WHERE path = ?2",
            params![entry.package_json, entry.path]
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Passes over the error of something the index can do without, but not that
/// the disk is full: what comes after would be missing too.
///
/// # Errors
///
/// Returns the error of `result` if the disk is full.
pub fn unless_full<T>(result: Result<T>) -> Result<()> {
    match result {
        Err(e) if zoi_core::space::is_full(&e) => Err(e),
        _ => Ok(())
    }
}
