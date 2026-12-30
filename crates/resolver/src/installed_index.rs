//! An index of installed packages, kept in the local database (`local.db`,
//! next to the registry metadata).
//!
//! The install manifests in the store stay the source of truth. For each
//! package directory the index records the manifests it holds, a few of
//! their fields (name, repository, registry, sub-package, version, scope,
//! reason, type), and a fingerprint of everything those were read from: the
//! package directory, its `latest` link, its version directories and the
//! manifests (inode, size, modification and change times). Each lookup
//! checks the fingerprints of the directories it answers for, and of the
//! store itself for directories added or removed, and reads again any that
//! changed. So the index never answers differently from the store, whoever
//! changed it: an older Zoi, a rollback, an interrupted install or a hand
//! edit.
//!
//! Timestamps have a coarse granularity, so a change made within the same
//! tick as the indexing could leave every timestamp as recorded (git's
//! "racy clean" entries). Anything whose change time is within
//! [`RACY_WINDOW_NS`] of when it was indexed is therefore read again.
//!
//! The index is a cache: when the database cannot be opened, read or
//! written, callers read the store as they did without it.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
#[cfg(unix)]
use rusqlite::OptionalExtension;
use rusqlite::{Connection, params};
#[cfg(unix)]
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use zoi_core::types::InstallManifest;
use zoi_core::types::{InstallReason, PackageType, Scope};

/// How long after an entry's last change (in nanoseconds) it is still
/// read again rather than trusted: longer than any filesystem's timestamp
/// granularity (FAT's two seconds included).
#[cfg(unix)]
const RACY_WINDOW_NS: i64 = 2_000_000_000;

/// One installed (sub-)package as the index records it.
#[derive(Debug, Clone)]
pub struct IndexedPackage {
    /// The install manifest it was read from.
    pub manifest_path: PathBuf,
    /// The package directory in the store holding it.
    pub package_dir: PathBuf,
    /// Package name, as the manifest records it.
    pub name: String,
    /// Repository the package was installed from.
    pub repo: String,
    /// Registry handle the package belongs to.
    pub registry: String,
    /// Sub-package, for a split package.
    pub sub_package: Option<String>,
    /// Installed version.
    pub version: String,
    /// Scope it is installed in.
    pub scope: Scope,
    /// Why it was installed.
    pub reason: InstallReason,
    /// Kind of package.
    pub package_type: PackageType
}

/// The state of one path an index entry was read from.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    /// Device number.
    dev: u64,
    /// Inode number.
    ino: u64,
    /// Size in bytes.
    size: u64,
    /// Modification time, nanoseconds since the epoch.
    mtime: i64,
    /// Status change time, nanoseconds since the epoch.
    ctime: i64,
    /// The target, when the path is a symbolic link.
    link: Option<PathBuf>
}

/// A path with its state, or `None` when it did not exist.
#[cfg(unix)]
type Fingerprint = Vec<(PathBuf, Option<Stamp>)>;

/// The current time in nanoseconds since the epoch.
#[cfg(unix)]
fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

/// The state of `path` (followed through symlinks, as the store is read),
/// plus its link target when it is one.
#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec()),
        ctime: meta
            .ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec()),
        link: std::fs::read_link(path).ok()
    })
}

/// The fingerprint of `paths`.
#[cfg(unix)]
fn fingerprint(paths: Vec<PathBuf>) -> Fingerprint {
    paths
        .into_iter()
        .map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        })
        .collect()
}

/// Whether `recorded`, taken at `indexed_at`, still describes the
/// filesystem, and nothing in it changed too close to `indexed_at` to tell.
#[cfg(unix)]
fn still_valid(recorded: &Fingerprint, indexed_at: i64) -> bool {
    recorded.iter().all(|(path, before)| {
        let now = stamp(path);
        now == *before
            && now.as_ref().is_none_or(|s| {
                s.ctime < indexed_at.saturating_sub(RACY_WINDOW_NS)
            })
    })
}

/// A connection to the local database kept for the thread, with the
/// database's path and file identity (device and inode) when it was opened.
type KeptConnection = (PathBuf, (u64, u64), Connection);

std::thread_local! {
    /// The connection [`with_connection`] reuses: install planning looks
    /// up the installed packages of every package in the graph, and opening
    /// the database each time (with its pragmas and schema checks) cost
    /// more than the lookups.
    static CONNECTION: std::cell::RefCell<Option<KeptConnection>> =
        const { std::cell::RefCell::new(None) };
}

/// The device and inode of `path`, if it exists.
#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// The device and inode of `path`, if it exists.
#[cfg(not(unix))]
fn file_identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// Runs `f` with a connection to the local database: the thread's kept one
/// while it is for the same database file (same path, same file: a
/// replaced or deleted database gets a new connection), else a new one.
///
/// # Errors
///
/// Returns an error if the database cannot be opened, or what `f` returns.
fn with_connection<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let path = crate::resolve::installed_db_root()?.join("local.db");
    let identity = file_identity(&path);
    // How it is opened depends on whether the disk is full, so one from
    // before is not used then, nor is this one kept.
    let is_low = zoi_core::space::is_low(&path);
    let kept = CONNECTION.with(|kept| {
        kept.borrow_mut().take().filter(|(p, id, _)| {
            !is_low && *p == path && identity.is_some_and(|now| now == *id)
        })
    });
    let conn = match kept {
        Some((_, _, conn)) => conn,
        None => open()?
    };
    let result = f(&conn);
    if !is_low && let Some(identity) = file_identity(&path) {
        CONNECTION.with(|kept| {
            *kept.borrow_mut() = Some((path, identity, conn));
        });
    }
    result
}

/// Opens the local database and creates the index tables.
fn open() -> Result<Connection> {
    let db_root = crate::resolve::installed_db_root()?;
    std::fs::create_dir_all(&db_root)?;
    let conn = crate::sqlite::open_to_write(&db_root.join("local.db"))?;
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS installed_index_roots (
            store_root TEXT PRIMARY KEY,
            fingerprint TEXT NOT NULL,
            entries TEXT NOT NULL,
            indexed_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS installed_index_dirs (
            package_dir TEXT PRIMARY KEY,
            store_root TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            indexed_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS installed_index_packages (
            manifest_path TEXT PRIMARY KEY,
            package_dir TEXT NOT NULL,
            store_root TEXT NOT NULL,
            position INTEGER NOT NULL,
            name TEXT NOT NULL,
            repo TEXT NOT NULL,
            registry TEXT NOT NULL,
            sub_package TEXT,
            version TEXT NOT NULL,
            scope TEXT NOT NULL,
            reason TEXT NOT NULL,
            package_type TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS installed_index_packages_dir
            ON installed_index_packages (package_dir);
        "
    )?;
    Ok(conn)
}

/// The package directories directly in `store_root` (names only), read
/// from the store.
#[cfg(unix)]
fn read_store_entries(store_root: &Path) -> Result<Vec<String>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(store_root)? {
        let entry = entry?;
        if entry.path().is_dir() {
            entries.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(entries)
}

/// The package directories in `store_root`, from the index when its record
/// still holds, otherwise read from the store (and recorded).
#[cfg(unix)]
fn store_entries(conn: &Connection, store_root: &Path) -> Result<Vec<String>> {
    let key = store_root.to_string_lossy();
    let recorded: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT fingerprint, entries, indexed_at FROM \
             installed_index_roots WHERE store_root = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        )
        .optional()?;
    if let Some((fp, entries, indexed_at)) = recorded
        && let Ok(fp) = serde_json::from_str::<Fingerprint>(&fp)
        && let Ok(entries) = serde_json::from_str::<Vec<String>>(&entries)
        && still_valid(&fp, indexed_at)
    {
        return Ok(entries);
    }
    // The time and state are taken before reading: a change made while
    // reading shows up as a different (or too recent) state next time.
    let indexed_at = now_ns();
    let fp = fingerprint(vec![store_root.to_path_buf()]);
    let entries = read_store_entries(store_root)?;
    let _ = conn.execute(
        "INSERT OR REPLACE INTO installed_index_roots (store_root, \
         fingerprint, entries, indexed_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            key,
            serde_json::to_string(&fp)?,
            serde_json::to_string(&entries)?,
            indexed_at
        ]
    );
    // Directories no longer in the store are forgotten.
    let _ = forget_missing(conn, store_root, &entries);
    Ok(entries)
}

/// Removes the records of package directories of `store_root` that are not
/// among `entries`.
#[cfg(unix)]
fn forget_missing(
    conn: &Connection,
    store_root: &Path,
    entries: &[String]
) -> Result<()> {
    let key = store_root.to_string_lossy();
    let present: std::collections::HashSet<String> = entries
        .iter()
        .map(|name| store_root.join(name).to_string_lossy().into_owned())
        .collect();
    let mut stmt = conn.prepare(
        "SELECT package_dir FROM installed_index_dirs WHERE store_root = ?1"
    )?;
    let gone: Vec<String> = stmt
        .query_map(params![key], |row| row.get::<_, String>(0))?
        .filter_map(std::result::Result::ok)
        .filter(|dir| !present.contains(dir))
        .collect();
    for dir in gone {
        forget_dir_key(conn, &dir)?;
    }
    Ok(())
}

/// Removes everything recorded about the package directory `dir`.
fn forget_dir_key(conn: &Connection, dir: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM installed_index_packages WHERE package_dir = ?1",
        params![dir]
    )?;
    conn.execute(
        "DELETE FROM installed_index_dirs WHERE package_dir = ?1",
        params![dir]
    )?;
    Ok(())
}

/// The packages recorded for `package_dir`, if its record still holds.
#[cfg(unix)]
fn recorded_dir(
    conn: &Connection,
    package_dir: &Path
) -> Result<Option<Vec<IndexedPackage>>> {
    // What is installed is then for the lockfile to say, which is not in the
    // fingerprint (see `installed_manifest_paths`).
    if !package_dir.join("latest").exists() {
        return Ok(None);
    }
    let key = package_dir.to_string_lossy();
    let recorded: Option<(String, i64)> = conn
        .prepare_cached(
            "SELECT fingerprint, indexed_at FROM installed_index_dirs WHERE \
             package_dir = ?1"
        )?
        .query_row(params![key], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((fp, indexed_at)) = recorded else {
        return Ok(None);
    };
    let Ok(fp) = serde_json::from_str::<Fingerprint>(&fp) else {
        return Ok(None);
    };
    if !still_valid(&fp, indexed_at) {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT manifest_path, name, repo, registry, sub_package, version, \
         scope, reason, package_type FROM installed_index_packages WHERE \
         package_dir = ?1 ORDER BY position"
    )?;
    let rows = stmt.query_map(params![key], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, String>(8)?
        ))
    })?;
    let mut packages = Vec::new();
    for row in rows {
        let (path, name, repo, registry, sub, version, scope, reason, kind) =
            row?;
        // A row that no longer decodes (written by another version) is
        // not trusted: the directory is read again.
        let (Ok(scope), Ok(reason), Ok(package_type)) = (
            serde_json::from_str(&scope),
            serde_json::from_str(&reason),
            serde_json::from_str(&kind)
        ) else {
            return Ok(None);
        };
        packages.push(IndexedPackage {
            manifest_path: PathBuf::from(path),
            package_dir: package_dir.to_path_buf(),
            name,
            repo,
            registry,
            sub_package: sub,
            version,
            scope,
            reason,
            package_type
        });
    }
    Ok(Some(packages))
}

/// Reads the package directory `package_dir` from the store, records it,
/// and returns its packages.
#[cfg(unix)]
fn index_dir(
    conn: &Connection,
    store_root: &Path,
    package_dir: &Path
) -> Vec<IndexedPackage> {
    let indexed_at = now_ns();
    let manifest_paths = crate::local::installed_manifest_paths(package_dir);
    let mut watched =
        vec![package_dir.to_path_buf(), package_dir.join("latest")];
    watched.extend(crate::local::version_dirs_newest_first(package_dir));
    watched.extend(manifest_paths.iter().cloned());
    let fp = fingerprint(watched);

    let mut packages = Vec::new();
    let mut manifests: Vec<(PathBuf, InstallManifest)> = Vec::new();
    for path in manifest_paths {
        // An unreadable manifest is not recorded; lookups skip it as
        // reading the store does.
        if let Ok(manifest) = crate::local::read_store_manifest(&path) {
            manifests.push((path, manifest));
        }
    }
    for (path, manifest) in manifests {
        packages.push(IndexedPackage {
            manifest_path: path,
            package_dir: package_dir.to_path_buf(),
            name: manifest.name,
            repo: manifest.repo,
            registry: manifest.registry_handle,
            sub_package: manifest.sub_package,
            version: manifest.version,
            scope: manifest.scope,
            reason: manifest.reason,
            package_type: manifest.package_type
        });
    }
    // Recording is best effort: a database that cannot be written (another
    // user's, say) only means the directory is read again next time.
    let _ =
        record_dir(conn, store_root, package_dir, &fp, indexed_at, &packages);
    packages
}

/// Replaces what is recorded for `package_dir`.
#[cfg(unix)]
fn record_dir(
    conn: &Connection,
    store_root: &Path,
    package_dir: &Path,
    fp: &Fingerprint,
    indexed_at: i64,
    packages: &[IndexedPackage]
) -> Result<()> {
    let dir_key = package_dir.to_string_lossy();
    let root_key = store_root.to_string_lossy();
    let tx = conn.unchecked_transaction()?;
    forget_dir_key(&tx, &dir_key)?;
    tx.execute(
        "INSERT INTO installed_index_dirs (package_dir, store_root, \
         fingerprint, indexed_at) VALUES (?1, ?2, ?3, ?4)",
        params![dir_key, root_key, serde_json::to_string(fp)?, indexed_at]
    )?;
    for (position, package) in packages.iter().enumerate() {
        tx.execute(
            "INSERT OR REPLACE INTO installed_index_packages (manifest_path, \
             package_dir, store_root, position, name, repo, registry, \
             sub_package, version, scope, reason, package_type) VALUES (?1, \
             ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                package.manifest_path.to_string_lossy(),
                dir_key,
                root_key,
                i64::try_from(position).unwrap_or(i64::MAX),
                package.name,
                package.repo,
                package.registry,
                package.sub_package,
                package.version,
                serde_json::to_string(&package.scope)?,
                serde_json::to_string(&package.reason)?,
                serde_json::to_string(&package.package_type)?
            ]
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The installed packages in the store at `store_root` whose package
/// directory name passes `wanted`, in store order.
///
/// Returns `None` when the index cannot be used (the database cannot be
/// opened or read, or the platform has no inode numbers): the caller then
/// reads the store itself.
pub fn lookup(
    store_root: &Path,
    wanted: &dyn Fn(&str) -> bool
) -> Option<Vec<IndexedPackage>> {
    #[cfg(unix)]
    {
        lookup_inner(store_root, wanted).ok()
    }
    #[cfg(not(unix))]
    {
        let _ = (store_root, wanted);
        None
    }
}

/// [`lookup`], with errors.
#[cfg(unix)]
fn lookup_inner(
    store_root: &Path,
    wanted: &dyn Fn(&str) -> bool
) -> Result<Vec<IndexedPackage>> {
    with_connection(|conn| {
        if !store_root.is_dir() {
            return Ok(Vec::new());
        }
        let mut packages = Vec::new();
        for name in store_entries(conn, store_root)? {
            if !wanted(&name) {
                continue;
            }
            let package_dir = store_root.join(&name);
            match recorded_dir(conn, &package_dir)? {
                Some(recorded) => packages.extend(recorded),
                None => {
                    packages.extend(index_dir(conn, store_root, &package_dir));
                }
            }
        }
        Ok(packages)
    })
}

/// Records the package directory `package_dir` of the store at
/// `store_root` as it is now, right after its manifests changed. Errors
/// are ignored: the next lookup reads the directory again.
pub fn refresh(store_root: &Path, package_dir: &Path) {
    #[cfg(unix)]
    let _ = with_connection(|conn| {
        index_dir(conn, store_root, package_dir);
        Ok(())
    });
    #[cfg(not(unix))]
    let _ = (store_root, package_dir);
}

/// Forgets what is recorded about `package_dir`, so the next lookup reads
/// it again. Errors are ignored: a stale record is caught by its
/// fingerprint anyway.
pub fn forget(package_dir: &Path) {
    let _ = with_connection(|conn| {
        forget_dir_key(conn, &package_dir.to_string_lossy())
    });
}
