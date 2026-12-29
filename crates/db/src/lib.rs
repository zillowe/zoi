//! Database management for Zoi registry metadata.
//!
//! This crate provides functionality to manage the SQLite-based registry
//! metadata, including package information, file indexing, and security
//! advisories.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, anyhow};
/// The `SQLite` connection the functions here take, for callers that hold
/// one (a sync's transaction, a loader writing several rows).
pub use rusqlite::Connection;
use rusqlite::{
    OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params
};
use zoi_core::types;
use zoi_resolver::resolve::{get_db_root, get_host_db_roots, global_db_root};

mod older;
mod versions;

pub use older::{
    ArchiveInfo, LastPublished, OlderPackage, PublishedBuild, older_packages,
    set_older_packages, write_indexed_package, write_older_index
};
pub use versions::{
    DeltaStep, Deltas, PackageVersions, VERSION_LIST_FORMAT, VersionList,
    deltas_to, set_deltas, set_version_list, version_list
};

/// Gets the path to the database for a specific registry. While this thread
/// resolves with older builds, that is the one that has them (see
/// [`zoi_resolver::older`]).
///
/// # Errors
///
/// Returns an error if the database root directory cannot be determined.
pub fn get_db_path(registry_handle: &str) -> Result<PathBuf> {
    if let Some(path) = zoi_resolver::older::database(registry_handle) {
        return Ok(path);
    }
    let target_root = get_db_root()?;
    let target_path = target_root.join(format!("{registry_handle}.db"));

    // Inside a project, only the registries its `zoi.lua` declares are
    // indexed in `.zoi/pkgs/db`; the others are the global index.
    if !target_path.exists() {
        let global_path =
            global_db_root()?.join(format!("{registry_handle}.db"));
        if global_path.exists() {
            return Ok(global_path);
        }
    }

    if !target_path.exists() && zoi_core::sysroot::get_sysroot().is_some() {
        // Fallback to host metadata for bootstrapping
        let host_path = get_host_db_roots()?
            .into_iter()
            .map(|root| root.join(format!("{registry_handle}.db")))
            .find(|path| path.exists());

        if let Some(host_path) = host_path {
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Copy host registry DB to target so records are kept in target
            let _ = std::fs::copy(&host_path, &target_path);
        }
    }

    Ok(target_path)
}

/// Opens a connection to the registry database and ensures the schema is set
/// up.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or if the schema setup
/// fails.
pub fn open_connection(registry_handle: &str) -> Result<Connection> {
    let conn = open_connection_no_setup(registry_handle)?;
    setup_schema(&conn)?;
    Ok(conn)
}

/// Opens the database of registry `registry_handle` under `db_root`
/// (`<db_root>/<handle>.db`) and ensures the schema is set up.
///
/// Unlike [`open_connection`], which uses the database root package
/// resolution reads (a project's `.zoi/pkgs/db` when the current directory
/// has one), the caller names the root: a global sync must never write into
/// a project because it ran inside one.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or if the schema setup
/// fails.
pub fn open_connection_in(
    db_root: &std::path::Path,
    registry_handle: &str
) -> Result<Connection> {
    let conn = open_path(&db_root.join(format!("{registry_handle}.db")))?;
    setup_schema(&conn)?;
    Ok(conn)
}

/// Opens a raw `SQLite` connection and configures high-performance pragmas.
///
/// Performance Tuning:
/// - `WAL` (Write-Ahead Logging): Allows concurrent readers and a single
///   writer.
/// - `NORMAL` Synchronous: Balanced safety and speed for registry metadata.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or if PRAGMA configuration
/// fails.
pub fn open_connection_no_setup(registry_handle: &str) -> Result<Connection> {
    open_path(&get_db_path(registry_handle)?)
}

/// Opens the `SQLite` database at `db_path`, creating its directory, with
/// Zoi's pragmas (see [`open_connection_no_setup`]).
///
/// # Errors
///
/// Returns an error if the database cannot be opened or configured.
fn open_path(db_path: &std::path::Path) -> Result<Connection> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;

    conn.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
    "
    )?;

    Ok(conn)
}

/// Opens the database at `path` only to read it, and returns the connection
/// with the version of its schema.
///
/// # Errors
///
/// Returns an error if it cannot be read, or is not a database.
fn open_to_read(path: &Path) -> Result<(Connection, i64)> {
    let flags =
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let ready = |conn: Connection| -> Result<(Connection, i64)> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version = schema_version(&conn)?;
        Ok((conn, version))
    };
    let error = match Connection::open_with_flags(path, flags)
        .map_err(anyhow::Error::from)
        .and_then(ready)
    {
        Ok(opened) => return Ok(opened),
        Err(e) => e
    };
    // A database in WAL mode needs a `-shm` file even to be read, which only
    // its owner (root, for the system's) can create. Without a `-wal` file
    // nobody is writing and everything is in the database itself, so it can
    // be read as a file that does not change.
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    if !is_read_only(&error) || Path::new(&wal).exists() {
        return Err(error);
    }
    let Some(name) = path.to_str() else {
        return Err(error);
    };
    let name = name
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let conn = Connection::open_with_flags(
        format!("file:{name}?immutable=1"),
        flags | OpenFlags::SQLITE_OPEN_URI
    )?;
    ready(conn)
}

/// Whether `error` says that a database cannot be written to.
fn is_read_only(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            == Some(rusqlite::ErrorCode::ReadOnly)
    })
}

/// Copies the database at `from` to `to`, replacing what is there. The copy
/// has the changes that are only in the journal of `from` yet, which a copy
/// of the file alone would lose.
///
/// # Errors
///
/// Returns an error if `from` is not a database or `to` cannot be written.
pub fn copy_database(from: &Path, to: &Path) -> Result<()> {
    for ending in ["", "-wal", "-shm"] {
        let mut old = to.as_os_str().to_owned();
        old.push(ending);
        match std::fs::remove_file(&old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e.into());
            }
            _ => {}
        }
    }
    let (conn, _) = open_to_read(from)?;
    let target = to.to_str().ok_or_else(|| {
        anyhow!("{} is not a name a database can have", to.display())
    })?;
    conn.execute("VACUUM INTO ?1", [target])?;
    Ok(())
}

/// An idle read-only connection kept for reuse.
struct PooledConnection {
    /// The connection.
    conn: Connection,
    /// The file it was opened on.
    file: FileId,
    /// [`POOL_GENERATION`] when it was opened.
    generation: u64
}

/// Identity of a database file: device and inode. A database replaced by
/// another file at the same path (a downloaded index renamed into place, a
/// test's new temporary database) has a different one.
type FileId = (u64, u64);

/// Idle read-only connections, by database path. A connection is taken out
/// while in use, so it is never shared between threads.
static READ_POOL: Mutex<Option<HashMap<PathBuf, Vec<PooledConnection>>>> =
    Mutex::new(None);

/// Bumped by [`close_cached_connections`]; connections opened before are
/// closed instead of returned to the pool.
static POOL_GENERATION: AtomicU64 = AtomicU64::new(0);

/// At most this many idle connections are kept per database.
const POOL_IDLE_LIMIT: usize = 8;

/// Closes the idle read connections the query functions keep open. Call it
/// before replacing or removing a database file, which must not happen
/// under an open connection.
pub fn close_cached_connections() {
    POOL_GENERATION.fetch_add(1, Ordering::SeqCst);
    let mut pool = READ_POOL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *pool = None;
}

/// The identity of the file at `path`, or `None` when there is none.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Not known on this system, so no connection is kept.
#[cfg(not(unix))]
fn file_id(_path: &Path) -> Option<FileId> {
    None
}

/// Opens `path` read-only for queries, migrating it first (read-write) when
/// its schema is out of date. Falls back to a read-write connection when a
/// read-only one cannot be opened.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or migrated.
fn open_read_only(path: &Path) -> Result<Connection> {
    let conn = match open_to_read(path) {
        Ok((conn, version)) if version >= SCHEMA_VERSION => conn,
        Ok((conn, _)) => {
            drop(conn);
            // (Opening it to write already fails when it is not in WAL mode.)
            let migrate = || setup_schema(&open_path(path)?);
            migrate().map_err(|e| explain_read_only(e, path))?;
            open_to_read(path)?.0
        }
        Err(_) => {
            let writer = open_path(path)?;
            setup_schema(&writer)?;
            writer
        }
    };
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

/// Says what to do when `error` means that the database at `path`, made by
/// an older Zoi, is not this user's to migrate: the system's registries are
/// root's.
fn explain_read_only(error: anyhow::Error, path: &Path) -> anyhow::Error {
    if !is_read_only(&error) {
        return error;
    }
    error.context(format!(
        "{} was made by an older version of Zoi, and only its owner can bring \
         it up to date: run 'sudo zoi sync'",
        path.display()
    ))
}

/// A connection for read-only queries, from [`read_connection`]. Dropping
/// it returns a pooled connection to the pool.
struct ReadConnection {
    /// The pooled connection and the path of its database (taken when the
    /// value is dropped). Exactly one of `pooled` and `owned` is set.
    pooled: Option<(PooledConnection, PathBuf)>,
    /// A connection that is not pooled (where file identities are not
    /// available, or the database was just created).
    owned: Option<Connection>
}

impl std::ops::Deref for ReadConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match (&self.pooled, &self.owned) {
            (Some((pooled, _)), _) => &pooled.conn,
            (None, Some(conn)) => conn,
            // Constructed with exactly one of the two.
            (None, None) => unreachable!("ReadConnection without connection")
        }
    }
}

impl Drop for ReadConnection {
    fn drop(&mut self) {
        let Some((pooled, path)) = self.pooled.take() else {
            return;
        };
        if POOL_GENERATION.load(Ordering::SeqCst) != pooled.generation {
            return;
        }
        let mut pool = READ_POOL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let idle = pool
            .get_or_insert_with(HashMap::new)
            .entry(path)
            .or_default();
        if idle.len() < POOL_IDLE_LIMIT {
            idle.push(pooled);
        }
    }
}

/// A connection for read-only queries against the database of registry
/// `registry_handle` (resolved as [`open_connection`] does).
///
/// An idle pooled connection is reused while the file at the path is the
/// one it was opened on; otherwise a read-only one is opened. A database
/// that does not exist yet is created with its schema, as
/// [`open_connection`] does.
///
/// # Errors
///
/// Returns an error if the database cannot be opened.
fn read_connection(registry_handle: &str) -> Result<ReadConnection> {
    let path = get_db_path(registry_handle)?;
    if let Some(file) = file_id(&path) {
        let generation = POOL_GENERATION.load(Ordering::SeqCst);
        let idle = {
            let mut pool = READ_POOL
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pool.as_mut().and_then(|map| {
                let idle = map.get_mut(&path)?;
                // Connections to a replaced file or from before a
                // `close_cached_connections` are closed.
                idle.retain(|p| p.file == file && p.generation == generation);
                idle.pop()
            })
        };
        let pooled = match idle {
            Some(pooled) => pooled,
            None => PooledConnection {
                conn: open_read_only(&path)?,
                file,
                generation
            }
        };
        return Ok(ReadConnection {
            pooled: Some((pooled, path)),
            owned: None
        });
    }
    let conn = open_path(&path)?;
    setup_schema(&conn)?;
    Ok(ReadConnection {
        pooled: None,
        owned: Some(conn)
    })
}

/// Initializes or migrates the Zoi registry metadata schema.
///
/// Schema Highlights:
/// - `packages`: The main metadata store with FTS5 search indexing.
/// - `package_files`: Index of every file path provided by every package (used
///   by `zoi provides`).
/// - `package_advisories`: Security vulnerability database.
///
/// FTS5 Search: Uses `SQLite`'s virtual tables for sub-millisecond full-text
/// search across thousands of package descriptions and tags.
///
/// The migration runs only when the database's `PRAGMA user_version` is
/// older than [`SCHEMA_VERSION`], inside an immediate transaction, so an
/// up-to-date database is only read: a query or a dry run writes nothing.
fn setup_schema(conn: &Connection) -> Result<()> {
    if schema_version(conn)? >= SCHEMA_VERSION {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match migrate_locked(conn) {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// The version of Zoi's schema a database was last migrated to. Bump it
/// whenever [`migrate`] changes, so existing databases run it again.
const SCHEMA_VERSION: i64 = 5;

/// The schema version recorded in the database (`PRAGMA user_version`; 0
/// for a new database or one only older Zoi versions have used).
///
/// # Errors
///
/// Returns an error if the pragma cannot be read.
fn schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

/// Runs [`migrate`] inside the transaction [`setup_schema`] opened, unless
/// another process finished it meanwhile, and records [`SCHEMA_VERSION`].
///
/// # Errors
///
/// Returns an error if a migration step fails.
fn migrate_locked(conn: &Connection) -> Result<()> {
    if schema_version(conn)? >= SCHEMA_VERSION {
        return Ok(());
    }
    migrate(conn)?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

/// Adds the column with the names archives are published under to `table`,
/// if it has none. The next sync that indexes a recipe fills it.
fn add_archive_name(conn: &Connection, table: &str) {
    // It fails when the column is there.
    let _ = conn.execute(
        &format!("ALTER TABLE {table} ADD COLUMN archive_name TEXT"),
        []
    );
}

/// Creates the schema, or brings one an older Zoi left up to date. Every
/// step is idempotent.
///
/// # Errors
///
/// Returns an error if a migration step fails.
fn migrate(conn: &Connection) -> Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS packages (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            sub_package TEXT,
            repo TEXT NOT NULL,
            version TEXT,
            epoch INTEGER DEFAULT 0,
            description TEXT,
            package_type TEXT,
            tags TEXT,
            bins TEXT,
            license TEXT,
            registry TEXT,
            scope TEXT,
            reason TEXT,
            dependencies TEXT,
            revision TEXT,
            archive_size INTEGER,
            installed_size INTEGER,
            UNIQUE(name, sub_package, repo, scope, registry)
        )",
        []
    )?;

    let has_epoch: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='epoch'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_epoch {
        let _ = conn.execute(
            "ALTER TABLE packages ADD COLUMN epoch INTEGER DEFAULT 0",
            []
        );
    }

    let has_revision: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='revision'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_revision {
        let _ =
            conn.execute("ALTER TABLE packages ADD COLUMN revision TEXT", []);
    }

    let has_deps: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='dependencies'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_deps {
        let _ = conn
            .execute("ALTER TABLE packages ADD COLUMN dependencies TEXT", []);
    }

    let column_exists: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='bins'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !column_exists {
        let _ = conn.execute("ALTER TABLE packages ADD COLUMN bins TEXT", []);
    }

    let has_archive_size: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='archive_size'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_archive_size {
        let _ = conn.execute(
            "ALTER TABLE packages ADD COLUMN archive_size INTEGER",
            []
        );
        let _ = conn.execute(
            "ALTER TABLE packages ADD COLUMN installed_size INTEGER",
            []
        );
    }

    let has_archive_hash: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='archive_hash'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_archive_hash {
        let _ = conn
            .execute("ALTER TABLE packages ADD COLUMN archive_hash TEXT", []);
    }
    add_archive_name(conn, "packages");

    // Heal legacy duplicate rows. The previous INSERT ... ON CONFLICT upsert
    // could never match rows with NULL sub_package/scope/registry (SQLite
    // treats NULLs as distinct in UNIQUE constraints), so repeated installs
    // and upgrades piled up identical rows. GROUP BY treats NULLs as equal,
    // which is the intended identity semantics; keep the newest row.
    conn.execute(
        "DELETE FROM packages WHERE id NOT IN (
            SELECT MAX(id) FROM packages
            GROUP BY name, sub_package, repo, scope, registry
        )",
        []
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_packages_name ON packages(name)",
        []
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_packages_repo ON packages(repo)",
        []
    )?;
    // The resolver's lookups (`get_all_versions`, `get_package_dependencies`,
    // `get_package_id`) filter on these columns.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_packages_lookup ON packages(name, \
         repo, sub_package, version)",
        []
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS package_files (
            id INTEGER PRIMARY KEY,
            package_id INTEGER,
            path TEXT NOT NULL,
            FOREIGN KEY(package_id) REFERENCES packages(id) ON DELETE CASCADE
        )",
        []
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS package_advisories (
            id TEXT PRIMARY KEY,
            package TEXT NOT NULL,
            sub_package TEXT,
            summary TEXT NOT NULL,
            severity TEXT NOT NULL,
            cvss TEXT,
            affected_range TEXT NOT NULL,
            fixed_in TEXT,
            description TEXT NOT NULL,
            references_json TEXT,
            repo TEXT,
            registry TEXT
        )",
        []
    )?;

    let has_sub_pkg_adv: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('package_advisories') \
             WHERE name='sub_package'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !has_sub_pkg_adv {
        let _ = conn.execute(
            "ALTER TABLE package_advisories ADD COLUMN sub_package TEXT",
            []
        );
    }

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_advisories_package ON \
         package_advisories(package, sub_package)",
        []
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_files_path ON \
         package_files(path)",
        []
    )?;
    // Replacing or deleting a package's file list goes by its ID. SQLite
    // does not index foreign keys itself, so without this each one (and the
    // cascade from `packages`) reads the whole table.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_files_package ON \
         package_files(package_id)",
        []
    )?;
    // The debug files, by their path from the build-id directory on, for
    // [`BUILD_ID_FILES_QUERY`]. No other file takes room in it.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_files_build_id ON \
         package_files(substr(path, instr(path, '/.build-id/'))) WHERE \
         instr(path, '/.build-id/') > 0",
        []
    )?;

    // Per-recipe results of the last index (parsed package, archive file
    // list and sizes), keyed by recipe path and reused while the recipe's
    // fingerprint is unchanged. `clear_registry` leaves it alone.
    // A cache from an older layout is dropped: it only holds data a sync
    // fetches again.
    let has_current_layout: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('index_cache') WHERE name \
             IN ('sub_info', 'archive_hash')",
            [],
            |row| row.get::<_, i64>(0)
        )
        .is_ok_and(|n| n == 2);
    if !has_current_layout {
        conn.execute("DROP TABLE IF EXISTS index_cache", [])?;
    }
    conn.execute(
        "CREATE TABLE IF NOT EXISTS index_cache (
            path TEXT PRIMARY KEY,
            fingerprint TEXT NOT NULL,
            package_json TEXT NOT NULL,
            files TEXT,
            size_down INTEGER,
            size_install INTEGER,
            sub_info TEXT,
            archive_hash TEXT,
            complete INTEGER NOT NULL,
            fetched_at INTEGER NOT NULL
        )",
        []
    )?;
    add_archive_name(conn, "index_cache");

    // What each package provides as detected from its archive (`so:` and
    // `pkgconfig:` capabilities) and its recipe's `provides`, for the
    // solver's "what provides" lookups and `zoi provides so:...`.
    let has_detected_deps: bool = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('packages') WHERE \
             name='detected_deps'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;
    if !has_detected_deps {
        let _ = conn
            .execute("ALTER TABLE packages ADD COLUMN detected_deps TEXT", []);
        // Rows written before need their capabilities: the next sync
        // indexes every recipe again.
        conn.execute("DELETE FROM index_cache", [])?;
    }
    conn.execute(
        "CREATE TABLE IF NOT EXISTS package_capabilities (
            package_id INTEGER NOT NULL,
            capability TEXT NOT NULL,
            version TEXT,
            FOREIGN KEY(package_id) REFERENCES packages(id) ON DELETE CASCADE
        )",
        []
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_capabilities ON \
         package_capabilities(capability)",
        []
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_package_capabilities_package ON \
         package_capabilities(package_id)",
        []
    )?;

    // Arbitrary key/value state describing how the current index was
    // produced. Sync uses this to record the hash of the `.zrepo` snapshot a
    // registry was indexed from, so an unchanged snapshot does not trigger a
    // full re-parse of every `.pkg.lua` file.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS registry_meta (
            key TEXT PRIMARY KEY,
            value TEXT
        )",
        []
    )?;

    let mut fts_needs_rebuild = false;
    let fts_exists: bool = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND \
             name='packages_fts'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if fts_exists {
        let has_bins_fts: bool = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('packages_fts') WHERE \
                 name='bins'",
                [],
                |row| row.get(0)
            )
            .unwrap_or(0)
            > 0;
        if !has_bins_fts {
            fts_needs_rebuild = true;
        }
    } else {
        fts_needs_rebuild = true;
    }

    if fts_needs_rebuild {
        let _ = conn.execute("DROP TABLE IF EXISTS packages_fts", []);
        let _ = conn.execute("DROP TRIGGER IF EXISTS packages_ai", []);
        let _ = conn.execute("DROP TRIGGER IF EXISTS packages_ad", []);
        let _ = conn.execute("DROP TRIGGER IF EXISTS packages_au", []);

        let _ = conn.execute(
            "CREATE VIRTUAL TABLE packages_fts USING fts5(name, description, \
             tags, bins, content='packages', content_rowid='id')",
            []
        );

        let _ = conn.execute(
            "INSERT INTO packages_fts(rowid, name, description, tags, bins) 
             SELECT id, name, description, tags, bins FROM packages",
            []
        );

        let _ = conn.execute(
            "CREATE TRIGGER packages_ai AFTER INSERT ON packages BEGIN
                INSERT INTO packages_fts(rowid, name, description, tags, bins) \
             VALUES (new.id, new.name, new.description, new.tags, new.bins);
            END",
            []
        );
        let _ = conn.execute(
            "CREATE TRIGGER packages_ad AFTER DELETE ON packages BEGIN
                INSERT INTO packages_fts(packages_fts, rowid, name, \
             description, tags, bins) VALUES('delete', old.id, old.name, \
             old.description, old.tags, old.bins);
            END",
            []
        );
        let _ = conn.execute(
            "CREATE TRIGGER packages_au AFTER UPDATE ON packages BEGIN
                INSERT INTO packages_fts(packages_fts, rowid, name, \
             description, tags, bins) VALUES('delete', old.id, old.name, \
             old.description, old.tags, old.bins);
                INSERT INTO packages_fts(rowid, name, description, tags, bins) \
             VALUES (new.id, new.name, new.description, new.tags, new.bins);
            END",
            []
        );
    }

    let files_fts_exists: bool = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND \
             name='package_files_fts'",
            [],
            |row| row.get(0)
        )
        .unwrap_or(0)
        > 0;

    if !files_fts_exists {
        let _ = conn.execute(
            "CREATE VIRTUAL TABLE package_files_fts USING fts5(path, \
             content='package_files', content_rowid='id')",
            []
        );

        let _ = conn.execute(
            "INSERT INTO package_files_fts(rowid, path) SELECT id, path FROM \
             package_files",
            []
        );

        let _ = conn.execute(
            "CREATE TRIGGER package_files_ai AFTER INSERT ON package_files \
             BEGIN
                INSERT INTO package_files_fts(rowid, path) VALUES (new.id, \
             new.path);
            END",
            []
        );
        let _ = conn.execute(
            "CREATE TRIGGER package_files_ad AFTER DELETE ON package_files \
             BEGIN
                INSERT INTO package_files_fts(package_files_fts, rowid, path) \
             VALUES('delete', old.id, old.path);
            END",
            []
        );
        let _ = conn.execute(
            "CREATE TRIGGER package_files_au AFTER UPDATE ON package_files \
             BEGIN
                INSERT INTO package_files_fts(package_files_fts, rowid, path) \
             VALUES('delete', old.id, old.path);
                INSERT INTO package_files_fts(rowid, path) VALUES (new.id, \
             new.path);
            END",
            []
        );
    }

    Ok(())
}

/// Updates or inserts a package in the database.
///
/// # Errors
///
/// Returns an error if serialization fails or if the database execution fails.
pub fn update_package(
    conn: &Connection,
    pkg: &types::Package,
    registry: &str,
    scope: Option<types::Scope>,
    sub_package: Option<&str>,
    reason: Option<&types::InstallReason>
) -> Result<i64> {
    let tags_json = serde_json::to_string(&pkg.tags)?;
    let bins_json =
        serde_json::to_string(&pkg.bins.as_ref().unwrap_or(&vec![]))
            .unwrap_or_default();
    let pkg_type = format!("{:?}", pkg.package_type).to_lowercase();
    let scope_str = scope.map(|s| format!("{s:?}").to_lowercase());
    let reason_str = reason.map(|r| match r {
        types::InstallReason::Direct => "direct".to_string(),
        types::InstallReason::Dependency { parent } => {
            format!("dependency:{parent}")
        }
    });

    let deps_json = if let Some(deps) = &pkg.dependencies {
        serde_json::to_string(deps).unwrap_or_default()
    } else {
        String::new()
    };
    let detected_json: Option<String> = pkg
        .detected_deps
        .as_ref()
        .and_then(|d| serde_json::to_string(d).ok());

    // NULL-safe upsert in application logic. SQLite UNIQUE constraints treat
    // NULL as distinct, so ON CONFLICT(name, sub_package, repo, scope,
    // registry) can never match the common case of a NULL sub_package -
    // every reinstall would pile up another identical row (the duplicated
    // `zoi list` entries). `IS` comparisons match NULLs as equal instead.
    // An UPDATE (rather than DELETE + INSERT) preserves the row id and its
    // indexed files.
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM packages WHERE name = ?1 AND sub_package IS ?2 \
             AND repo = ?3 AND scope IS ?4 AND registry IS ?5",
            params![pkg.name, sub_package, pkg.repo, scope_str, registry],
            |row| row.get(0)
        )
        .ok();

    if let Some(row_id) = existing {
        conn.execute(
            "UPDATE packages SET version = ?1, epoch = ?2, description = ?3, \
             package_type = ?4, tags = ?5, bins = ?6, license = ?7, reason = \
             COALESCE(?8, reason), dependencies = ?9, revision = ?10, \
             detected_deps = ?11 WHERE id = ?12",
            params![
                pkg.version,
                pkg.epoch,
                pkg.description,
                pkg_type,
                tags_json,
                bins_json,
                pkg.license,
                reason_str,
                deps_json,
                pkg.revision,
                detected_json,
                row_id,
            ]
        )?;
        set_capabilities(conn, row_id, pkg)?;
        return Ok(row_id);
    }

    conn.execute(
        "INSERT INTO packages (name, sub_package, repo, version, epoch, \
         description, package_type, tags, bins, license, registry, scope, \
         reason, dependencies, revision, detected_deps)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
         ?15, ?16)",
        params![
            pkg.name,
            sub_package,
            pkg.repo,
            pkg.version,
            pkg.epoch,
            pkg.description,
            pkg_type,
            tags_json,
            bins_json,
            pkg.license,
            registry,
            scope_str,
            reason_str,
            deps_json,
            pkg.revision,
            detected_json,
        ]
    )?;

    let row_id = conn.last_insert_rowid();
    set_capabilities(conn, row_id, pkg)?;
    Ok(row_id)
}

/// Replaces the capabilities recorded for the package row `row_id`: what
/// its archive was detected to provide, and the `so:` and `pkgconfig:`
/// entries of its recipe's `provides`.
///
/// # Errors
///
/// Returns an error if the database execution fails.
fn set_capabilities(
    conn: &Connection,
    row_id: i64,
    pkg: &types::Package
) -> Result<()> {
    conn.execute(
        "DELETE FROM package_capabilities WHERE package_id = ?1",
        params![row_id]
    )?;
    let detected = pkg.detected_deps.iter().flat_map(|d| d.provides.iter());
    let declared = pkg
        .provides
        .iter()
        .flatten()
        .filter(|p| zoi_core::autodeps::is_capability(p));
    let mut seen = std::collections::HashSet::new();
    let mut stmt = conn.prepare_cached(
        "INSERT INTO package_capabilities (package_id, capability, version) \
         VALUES (?1, ?2, ?3)"
    )?;
    for provide in detected.chain(declared) {
        let Some(cap) = zoi_core::autodeps::Capability::parse(provide) else {
            continue;
        };
        // `so:libfoo.so.1(V1)` is looked up as written; `pkgconfig:foo =
        // 1.2` by its name, with its version beside it.
        let key = match &cap.symbol_version {
            Some(version) => format!("{}({version})", cap.key()),
            None => cap.key()
        };
        let version = cap.constraint.map(|(_, version)| version);
        if seen.insert(key.clone()) {
            stmt.execute(params![row_id, key, version])?;
        }
    }
    Ok(())
}

/// A package row that provides a capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityProvider {
    /// Repository path (`core`, `extra`, ...).
    pub repo: String,
    /// Package name.
    pub name: String,
    /// Sub-package, if the row is one.
    pub sub_package: Option<String>,
    /// The package's version.
    pub version: Option<String>,
    /// The version the capability is provided in (`pkgconfig:`), if any.
    pub capability_version: Option<String>,
    /// Whether the package's build recorded what it provides and needs. One
    /// that did, but is only found by a file or by its recipe's `provides`,
    /// lacks a record of this capability.
    pub recorded: bool,
    /// Whether programs find the file without help: a library directly in a
    /// library directory, not a private one in a directory of its own.
    pub public: bool
}

/// The package rows of registry `registry_handle` that provide
/// `capability` (`so:libssl.so.3`, `so:libc.so.6(GLIBC_2.34)`,
/// `pkgconfig:zlib`), sorted by repository, name and sub-package.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn find_capability_providers(
    registry_handle: &str,
    capability: &str
) -> Result<Vec<CapabilityProvider>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT p.repo, p.name, p.sub_package, p.version, c.version FROM \
         package_capabilities c JOIN packages p ON p.id = c.package_id WHERE \
         c.capability = ?1 ORDER BY p.repo, p.name, p.sub_package"
    )?;
    let rows = stmt.query_map(params![capability], |row| {
        Ok(CapabilityProvider {
            repo: row.get(0)?,
            name: row.get(1)?,
            sub_package: row.get(2)?,
            version: row.get(3)?,
            capability_version: row.get(4)?,
            recorded: true,
            public: true
        })
    })?;
    Ok(rows.filter_map(std::result::Result::ok).collect())
}

/// The packages of registry `registry_handle` with a published archive whose
/// recipe lists the library `file_name` in its `provides` (or
/// `sub_provides`), for a library no build recorded: by that very name
/// (`libfoo.so`, one without a soname), or, when the archive was built
/// before builds recorded what they provide, without its version
/// (`libfoo.so` for `libfoo.so.2`).
///
/// This reads every recipe the last sync indexed, so it is only for
/// requirements that nothing else answers.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn find_declared_library_providers(
    registry_handle: &str,
    file_name: &str
) -> Result<Vec<CapabilityProvider>> {
    let Some((stem, _)) = file_name.split_once(".so") else {
        return Ok(Vec::new());
    };
    let unversioned = format!("{stem}.so");
    let exact = file_name.to_string();
    let conn = read_connection(registry_handle)?;
    let mut recipes = conn.prepare_cached(
        "SELECT package_json FROM index_cache WHERE instr(package_json, ?1) > \
         0 OR instr(package_json, ?2) > 0"
    )?;
    let packages: Vec<types::Package> = recipes
        .query_map(
            params![
                serde_json::to_string(&exact)?,
                serde_json::to_string(&unversioned)?
            ],
            |row| row.get::<_, String>(0)
        )?
        .filter_map(std::result::Result::ok)
        .filter_map(|json| serde_json::from_str(&json).ok())
        .collect();
    let mut archive = conn.prepare_cached(
        "SELECT version, COALESCE(detected_deps, '') NOT IN ('', '{}') FROM \
         packages WHERE name = ?1 AND repo = ?2 AND sub_package IS ?3 AND \
         COALESCE(archive_hash, '') <> '' LIMIT 1"
    )?;
    let mut found = Vec::new();
    for pkg in &packages {
        let subs: Vec<Option<&String>> = match &pkg.sub_packages {
            Some(subs) if !subs.is_empty() => subs.iter().map(Some).collect(),
            _ => vec![None]
        };
        for sub in subs {
            let provides = sub
                .and_then(|sub| pkg.sub_provides.as_ref()?.get(sub))
                .or(pkg.provides.as_ref());
            let lists = |name: &String| {
                provides.is_some_and(|provides| provides.contains(name))
            };
            let by_name = lists(&exact);
            if !by_name && !lists(&unversioned) {
                continue;
            }
            let row: Option<(Option<String>, bool)> = archive
                .query_row(params![pkg.name, pkg.repo, sub], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            // What an archive recorded says which versions it has.
            if let Some((version, recorded)) = row
                && (by_name || !recorded)
            {
                found.push(CapabilityProvider {
                    repo: pkg.repo.clone(),
                    name: pkg.name.clone(),
                    sub_package: sub.cloned(),
                    version,
                    capability_version: None,
                    recorded,
                    public: true
                });
            }
        }
    }
    Ok(found)
}

/// The package rows of registry `registry_handle` whose file lists hold a
/// library file named `file_name` (`libc.so.6`) in a `lib` directory: the
/// providers of `so:<file_name>` among packages built before their
/// capabilities were recorded. Their symbol versions are unknown.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn find_library_file_providers(
    registry_handle: &str,
    file_name: &str
) -> Result<Vec<CapabilityProvider>> {
    find_file_providers(registry_handle, "%/lib%/", file_name, "")
}

/// The package rows of registry `registry_handle` whose file lists hold the
/// pkg-config file of `name` (`pkgconfig/zlib.pc`), like
/// [`find_library_file_providers`]. Their versions are unknown.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn find_pkgconfig_file_providers(
    registry_handle: &str,
    name: &str
) -> Result<Vec<CapabilityProvider>> {
    find_file_providers(registry_handle, "%/pkgconfig/", name, ".pc")
}

/// The package rows whose file lists hold a path matching `prefix` (a
/// `LIKE` pattern) followed by `name` and `suffix`, both matched literally.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
fn find_file_providers(
    registry_handle: &str,
    prefix: &str,
    name: &str,
    suffix: &str
) -> Result<Vec<CapabilityProvider>> {
    if name.is_empty() || name.contains('/') {
        return Ok(Vec::new());
    }
    // `_` and `%` in the name (`libgcc_s.so.1`) are matched literally.
    let escape = |text: &str| {
        text.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    };
    let pattern = format!("{prefix}{}{}", escape(name), escape(suffix));
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT p.repo, p.name, p.sub_package, p.version, \
         COALESCE(p.detected_deps, '') NOT IN ('', '{}'), f.path FROM \
         package_files f JOIN packages p ON p.id = f.package_id WHERE f.path \
         LIKE ?1 ESCAPE '\\' ORDER BY p.repo, p.name, p.sub_package"
    )?;
    let rows = stmt.query_map(params![pattern], |row| {
        let path: String = row.get(5)?;
        Ok(CapabilityProvider {
            repo: row.get(0)?,
            name: row.get(1)?,
            sub_package: row.get(2)?,
            version: row.get(3)?,
            capability_version: None,
            recorded: row.get(4)?,
            public: !suffix.is_empty()
                || zoi_core::autodeps::loader_file_name(&path).is_some()
        })
    })?;
    // A package can have the file in several directories.
    let mut found: Vec<CapabilityProvider> = Vec::new();
    for row in rows.filter_map(std::result::Result::ok) {
        match found.last_mut() {
            Some(last)
                if last.repo == row.repo
                    && last.name == row.name
                    && last.sub_package == row.sub_package =>
            {
                last.public |= row.public;
            }
            _ => found.push(row)
        }
    }
    Ok(found)
}

/// What the archive of `repo/name` (sub-package `sub_package`) in registry
/// `registry_handle` was detected to provide and need, for `version` when
/// given. `None` when the registry knows nothing about it.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_detected_deps(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub_package: Option<&str>,
    version: Option<&str>
) -> Result<Option<zoi_core::autodeps::DetectedDeps>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT detected_deps FROM packages WHERE name = ?1 AND repo = ?2 AND \
         sub_package IS ?3 AND (?4 IS NULL OR version = ?4) LIMIT 1"
    )?;
    let raw: Option<Option<String>> = stmt
        .query_row(params![name, repo, sub_package, version], |row| row.get(0))
        .optional()?;
    Ok(raw
        .flatten()
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| serde_json::from_str(&raw).ok()))
}

/// Retrieves the internal database ID for a package, ignoring its scope.
///
/// Scope is part of the package identity (`UNIQUE(name, sub_package, repo,
/// scope, registry)`), so the same package installed in several scopes has
/// several rows. This function returns the newest matching row and is only
/// suitable for registry databases (which carry no scope) or callers that
/// genuinely do not know the scope. Prefer [`get_package_id_scoped`] for
/// installed packages.
///
/// # Errors
///
/// Returns an error if the query fails or if the package is not found.
pub fn get_package_id(
    conn: &Connection,
    name: &str,
    sub_package: Option<&str>,
    repo: &str,
    registry: &str
) -> Result<i64> {
    let id = conn
        .prepare_cached(
            "SELECT id FROM packages WHERE name = ?1 AND sub_package IS ?2 \
             AND repo = ?3 AND registry IS ?4 ORDER BY id DESC LIMIT 1"
        )?
        .query_row(params![name, sub_package, repo, registry], |row| {
            row.get(0)
        })?;
    Ok(id)
}

/// Retrieves the internal database ID for a package in a specific scope.
///
/// Matches the full identity used by the `packages` UNIQUE key (`name`,
/// `sub_package`, `repo`, `scope`, `registry`). `None` scope matches rows
/// recorded without a scope.
///
/// # Errors
///
/// Returns an error if the query fails or if the package is not found.
pub fn get_package_id_scoped(
    conn: &Connection,
    name: &str,
    sub_package: Option<&str>,
    repo: &str,
    registry: &str,
    scope: Option<types::Scope>
) -> Result<i64> {
    let scope_str = scope.map(|s| format!("{s:?}").to_lowercase());
    let id = conn.query_row(
        "SELECT id FROM packages WHERE name = ?1 AND sub_package IS ?2 AND \
         repo = ?3 AND registry IS ?4 AND scope IS ?5",
        params![name, sub_package, repo, registry, scope_str],
        |row| row.get(0)
    )?;
    Ok(id)
}

/// Updates the archive and installed sizes for a package.
///
/// # Errors
///
/// Returns an error if the database update fails.
pub fn set_package_sizes(
    conn: &Connection,
    package_id: i64,
    archive_size: u64,
    installed_size: u64
) -> Result<()> {
    conn.execute(
        "UPDATE packages SET archive_size = ?1, installed_size = ?2 WHERE id \
         = ?3",
        params![archive_size as i64, installed_size as i64, package_id]
    )?;
    Ok(())
}

/// The full version (`[epoch_]version-revision`) of the package row `id`,
/// or `None` when there is no such row or it has no version.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn get_package_full_version(
    conn: &Connection,
    id: i64
) -> Result<Option<String>> {
    let row: Option<(Option<String>, Option<i64>, Option<String>)> = conn
        .query_row(
            "SELECT version, epoch, revision FROM packages WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        )
        .optional()?;
    Ok(row.and_then(|(version, epoch, revision)| {
        Some(zoi_core::version::file_version(
            u32::try_from(epoch.unwrap_or(0)).unwrap_or(0),
            &version?,
            revision.as_deref().unwrap_or("")
        ))
    }))
}

/// Updates the archive hash for a package.
///
/// # Errors
///
/// Returns an error if the database update fails.
pub fn set_package_hash(
    conn: &Connection,
    package_id: i64,
    hash: &str
) -> Result<()> {
    conn.execute(
        "UPDATE packages SET archive_hash = ?1 WHERE id = ?2",
        params![hash, package_id]
    )?;
    Ok(())
}

/// Records the file name the archive of a package is published under.
///
/// # Errors
///
/// Returns an error if the database update fails.
pub fn set_package_archive_name(
    conn: &Connection,
    package_id: i64,
    name: &str
) -> Result<()> {
    conn.execute(
        "UPDATE packages SET archive_name = ?1 WHERE id = ?2",
        params![name, package_id]
    )?;
    Ok(())
}

/// The full version (`[epoch_]version-revision`) the registry index lists
/// for a package and the file name of its archive, if the archive was
/// published when the index was made. `None` also when the name is not
/// recorded.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn get_indexed_archive(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<(String, String)>> {
    let conn = read_connection(registry_handle)?;
    let Ok(pkg_id) =
        get_package_id(&conn, name, sub_package, repo, registry_handle)
    else {
        return Ok(None);
    };
    let archive: Option<String> = conn
        .prepare_cached(
            "SELECT archive_name FROM packages WHERE id = ?1 AND \
             COALESCE(archive_hash, '') <> '' AND COALESCE(archive_name, '') \
             <> ''"
        )?
        .query_row(params![pkg_id], |row| row.get(0))
        .optional()?;
    Ok(get_package_full_version(&conn, pkg_id)?.zip(archive))
}

/// Returns the `version` and `revision` the registry index lists for a
/// package, if it lists the package at all.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened.
pub fn get_package_version_from_db(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<(Option<String>, Option<String>)>> {
    let conn = read_connection(registry_handle)?;
    let Ok(pkg_id) =
        get_package_id(&conn, name, sub_package, repo, registry_handle)
    else {
        return Ok(None);
    };
    Ok(conn
        .query_row(
            "SELECT version, revision FROM packages WHERE id = ?1",
            params![pkg_id],
            |row| Ok((row.get(0)?, row.get(1)?))
        )
        .ok())
}

/// The full version (`[epoch_]version-revision`) the registry index lists
/// for a package, if it lists the package.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn get_indexed_full_version(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<String>> {
    let conn = read_connection(registry_handle)?;
    let Ok(pkg_id) =
        get_package_id(&conn, name, sub_package, repo, registry_handle)
    else {
        return Ok(None);
    };
    get_package_full_version(&conn, pkg_id)
}

/// Retrieves the archive hash for a package from the database: that of the
/// version the index lists (see [`get_indexed_full_version`]), no other.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened.
pub fn get_package_hash_from_db(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<String>> {
    let conn = read_connection(registry_handle)?;
    let Ok(pkg_id) =
        get_package_id(&conn, name, sub_package, repo, registry_handle)
    else {
        return Ok(None);
    };
    let hash: Option<String> = conn
        .query_row(
            "SELECT archive_hash FROM packages WHERE id = ?1 AND archive_hash \
             IS NOT NULL",
            params![pkg_id],
            |row| row.get(0)
        )
        .ok();
    Ok(hash)
}

/// Retrieves the archive and installed sizes for a package from the database.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_package_sizes_from_db(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<(u64, u64)>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT archive_size, installed_size FROM packages WHERE name = ?1 \
         AND (sub_package IS ?2) AND repo = ?3 AND archive_size IS NOT NULL \
         LIMIT 1"
    )?;
    let mut rows = stmt.query(params![name, sub_package, repo])?;
    if let Some(row) = rows.next()? {
        let archive: Option<i64> = row.get(0)?;
        let installed: Option<i64> = row.get(1)?;
        match (archive, installed) {
            (Some(a), Some(i)) => {
                Ok(Some((a.cast_unsigned(), i.cast_unsigned())))
            }
            _ => Ok(None)
        }
    } else {
        Ok(None)
    }
}

/// Retrieves the list of files associated with a package from the database.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_package_files_from_db(
    registry_handle: &str,
    name: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<Vec<String>>> {
    let conn = read_connection(registry_handle)?;
    let Ok(pkg_id) =
        get_package_id(&conn, name, sub_package, repo, registry_handle)
    else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT path FROM package_files WHERE package_id = ?1"
    )?;
    let rows = stmt.query_map(params![pkg_id], |row| row.get(0))?;
    let mut files = Vec::new();
    for row in rows {
        files.push(row?);
    }
    if files.is_empty() {
        Ok(None)
    } else {
        Ok(Some(files))
    }
}

/// A single entry for shell completion.
#[derive(Debug)]
pub struct CompletionEntry {
    /// The name of the package.
    pub name: String,
    /// The repository where the package is located.
    pub repo: String,
    /// A short description of the package.
    pub description: String,
    /// The name of the sub-package, if applicable.
    pub sub_package: Option<String>
}

/// Retrieves a list of packages suitable for shell completion.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_packages_for_completion(
    registry_handle: &str
) -> Result<Vec<CompletionEntry>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT name, repo, description, sub_package FROM packages ORDER BY \
         name"
    )?;

    let rows = stmt.query_map([], |row| {
        Ok(CompletionEntry {
            name: row.get(0)?,
            repo: row.get(1)?,
            description: row.get(2).unwrap_or_default(),
            sub_package: row.get(3)?
        })
    })?;

    let mut entries = Vec::new();
    for row in rows {
        entries.push(row?);
    }
    Ok(entries)
}

/// A package or sub-package that installs commands, for looking up which one
/// provides a command (see [`get_command_entries`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEntry {
    /// The name of the package.
    pub name: String,
    /// The repository where the package is located.
    pub repo: String,
    /// A short description of the package.
    pub description: String,
    /// The name of the sub-package, if this row is one; `None` is the
    /// package itself, which installs its default sub-package.
    pub sub_package: Option<String>,
    /// The commands it installs.
    pub bins: Vec<String>
}

/// Retrieves every package and sub-package of registry `registry_handle`
/// that installs commands, from the database alone (no file lists, no
/// network), for the shell's command-not-found handler.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_command_entries(registry_handle: &str) -> Result<Vec<CommandEntry>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT name, repo, description, sub_package, bins FROM packages \
         WHERE bins IS NOT NULL"
    )?;

    let rows = stmt.query_map([], |row| {
        let bins_raw: String = row.get(4)?;
        Ok(CommandEntry {
            name: row.get(0)?,
            repo: row.get(1)?,
            description: row.get(2).unwrap_or_default(),
            sub_package: row.get(3)?,
            bins: serde_json::from_str(&bins_raw).unwrap_or_default()
        })
    })?;

    let mut entries = Vec::new();
    for row in rows {
        let entry = row?;
        if !entry.bins.is_empty() {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Updates or inserts a security advisory in the database.
///
/// # Errors
///
/// Returns an error if serialization fails or if the database execution fails.
pub fn update_advisory(
    conn: &Connection,
    advisory: &types::Advisory,
    repo: &str,
    registry: &str
) -> Result<()> {
    let references_json =
        serde_json::to_string(&advisory.references).unwrap_or_default();
    let severity_str = format!("{:?}", advisory.severity).to_lowercase();

    conn.execute(
        "INSERT INTO package_advisories (id, package, sub_package, summary, \
         severity, cvss, affected_range, fixed_in, description, \
         references_json, repo, registry)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
            package = excluded.package,
            sub_package = excluded.sub_package,
            summary = excluded.summary,
            severity = excluded.severity,
            cvss = excluded.cvss,
            affected_range = excluded.affected_range,
            fixed_in = excluded.fixed_in,
            description = excluded.description,
            references_json = excluded.references_json,
            repo = excluded.repo,
            registry = excluded.registry",
        params![
            advisory.id,
            advisory.package,
            advisory.sub_package,
            advisory.summary,
            severity_str,
            advisory.cvss,
            advisory.affected_range,
            advisory.fixed_in,
            advisory.description,
            references_json,
            repo,
            registry,
        ]
    )?;
    Ok(())
}

/// Lists all security advisories in the database.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn list_all_advisories(
    registry_handle: &str
) -> Result<Vec<(types::Advisory, String)>> {
    list_advisories(&*read_connection(registry_handle)?)
}

/// Whether the index of the registry `registry_handle` lists any package.
/// One without was not written by a sync: a database that does not exist is
/// made when it is first opened, or a package of the registry is installed.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn is_indexed(registry_handle: &str) -> Result<bool> {
    Ok(read_connection(registry_handle)?.query_row(
        "SELECT EXISTS (SELECT 1 FROM packages WHERE scope IS NULL)",
        [],
        |row| row.get(0)
    )?)
}

/// Lists all security advisories in the registry index `conn`, with their
/// repositories.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn list_advisories(
    conn: &Connection
) -> Result<Vec<(types::Advisory, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, package, sub_package, summary, severity, cvss, \
         affected_range, fixed_in, description, references_json, repo FROM \
         package_advisories"
    )?;

    let rows = stmt.query_map([], |row| {
        let severity_raw: String = row.get(4)?;
        let severity = match severity_raw.as_str() {
            "medium" => types::Severity::Medium,
            "high" => types::Severity::High,
            "critical" => types::Severity::Critical,
            _ => types::Severity::Low
        };

        let references_raw: String = row.get(9)?;
        let references: Option<Vec<String>> =
            serde_json::from_str(&references_raw).ok();

        Ok((
            types::Advisory {
                id: row.get(0)?,
                package: row.get(1)?,
                sub_package: row.get(2)?,
                summary: row.get(3)?,
                severity,
                cvss: row.get(5)?,
                affected_range: row.get(6)?,
                fixed_in: row.get(7)?,
                description: row.get(8)?,
                references
            },
            row.get::<_, String>(10)?
        ))
    })?;

    let mut advisories = Vec::new();
    for row in rows {
        advisories.push(row?);
    }
    Ok(advisories)
}

/// Retrieves all security advisories for a specific package.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_advisories_for_package(
    registry_handle: &str,
    package_name: &str,
    sub_package: Option<&str>
) -> Result<Vec<types::Advisory>> {
    get_advisories_for_package_in_repo(
        registry_handle,
        None,
        package_name,
        sub_package
    )
}

/// Retrieves the security advisories for package `package_name` of
/// repository `repo` (every repository when `None`): an advisory for a
/// package of the same name in another repository is not about it.
///
/// An index written by an older Zoi recorded an advisory's repository with
/// the package's directory (`core/curl`); that spelling matches too.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_advisories_for_package_in_repo(
    registry_handle: &str,
    repo: Option<&str>,
    package_name: &str,
    sub_package: Option<&str>
) -> Result<Vec<types::Advisory>> {
    let conn = read_connection(registry_handle)?;

    let sub_filter = if sub_package.is_some() {
        "(sub_package IS ?2 OR sub_package IS NULL)"
    } else {
        "(?2 IS NULL AND sub_package IS NULL)"
    };
    let query = format!(
        "SELECT id, package, sub_package, summary, severity, cvss, \
         affected_range, fixed_in, description, references_json FROM \
         package_advisories WHERE package = ?1 AND {sub_filter} AND (?3 IS \
         NULL OR repo = ?3 OR repo = ?3 || '/' || package)"
    );
    let params_vec: Vec<rusqlite::types::Value> = vec![
        package_name.to_string().into(),
        sub_package.map(ToString::to_string).into(),
        repo.map(ToString::to_string).into(),
    ];

    let mut stmt = conn.prepare(&query)?;

    let rows =
        stmt.query_map(rusqlite::params_from_iter(params_vec), |row| {
            let severity_raw: String = row.get(4)?;
            let severity = match severity_raw.as_str() {
                "medium" => types::Severity::Medium,
                "high" => types::Severity::High,
                "critical" => types::Severity::Critical,
                _ => types::Severity::Low
            };

            let references_raw: String = row.get(9)?;
            let references: Option<Vec<String>> =
                serde_json::from_str(&references_raw).ok();

            Ok(types::Advisory {
                id: row.get(0)?,
                package: row.get(1)?,
                sub_package: row.get(2)?,
                summary: row.get(3)?,
                severity,
                cvss: row.get(5)?,
                affected_range: row.get(6)?,
                fixed_in: row.get(7)?,
                description: row.get(8)?,
                references
            })
        })?;

    let mut advisories = Vec::new();
    for row in rows {
        advisories.push(row?);
    }
    Ok(advisories)
}

/// Indexes the files provided by a package.
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn index_package_files(
    conn: &Connection,
    package_id: i64,
    files: &[String]
) -> Result<()> {
    let mut stmt = conn.prepare(
        "INSERT INTO package_files (package_id, path) VALUES (?1, ?2)"
    )?;
    for file in files {
        stmt.execute(params![package_id, file])?;
    }
    Ok(())
}

/// Clears the file index for a specific package.
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn clear_package_files(conn: &Connection, package_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM package_files WHERE package_id = ?1",
        params![package_id]
    )?;
    Ok(())
}

/// Records an installed package with its file list, replacing what was
/// recorded for it, and returns its row ID.
///
/// Everything is one transaction: an interrupted or failed write leaves the
/// previous record as it was, never a package with part of its files, and
/// thousands of files cost one commit.
///
/// # Errors
///
/// Returns an error if `conn` already has a transaction open or the database
/// execution fails.
pub fn record_installed_package(
    conn: &Connection,
    pkg: &types::Package,
    registry: &str,
    scope: types::Scope,
    sub_package: Option<&str>,
    reason: &types::InstallReason,
    files: &[String]
) -> Result<i64> {
    // Immediate, so packages installed in parallel wait for each other here
    // instead of failing when a reader turns into a writer.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let package_id = update_package(
        &tx,
        pkg,
        registry,
        Some(scope),
        sub_package,
        Some(reason)
    )?;
    clear_package_files(&tx, package_id)?;
    index_package_files(&tx, package_id, files)?;
    tx.commit()?;
    Ok(package_id)
}

/// Whether `path` is recorded inside a package's own store directory.
///
/// `${pkgstore}` expands to a different directory for every package, so the
/// same recorded string (`${pkgstore}/LICENSE.txt`) never names a file that
/// two packages share.
fn is_package_store_path(path: &str) -> bool {
    path.starts_with("${pkgstore}")
}

/// Checks if a file path is owned by any package other than the specified one.
///
/// Paths in a package's own store directory (`${pkgstore}`) never are.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn has_other_owners(
    conn: &Connection,
    path: &str,
    current_package_id: i64
) -> Result<bool> {
    has_owner_besides(conn, path, &[current_package_id])
}

/// [`has_other_owners`], for a file that several packages (`package_ids`) do
/// not count as an owner of.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn has_owner_besides(
    conn: &Connection,
    path: &str,
    package_ids: &[i64]
) -> Result<bool> {
    if is_package_store_path(path) {
        return Ok(false);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT package_id FROM package_files WHERE path = ?1"
    )?;
    let owners = stmt.query_map(params![path], |row| row.get::<_, i64>(0))?;
    for owner in owners {
        if !package_ids.contains(&owner?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns the names of the packages that claim `path`, newest claim first.
///
/// `package_files` records what a package installs, so this is the global view
/// of who owns a path. Install uses it to tell a file that another package
/// owns apart from a stray file that happens to sit at the same path, which
/// is the difference between "replace a file Zoi put there" and "clobber
/// another package's file".
///
/// `current_package_id` is excluded so that reinstalling or upgrading a
/// package does not report the package as its own competitor. Pass `None` when
/// the package is not installed yet and therefore has no row to exclude.
/// Paths in a package's own store directory (`${pkgstore}`) have no other
/// owners.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn get_other_owners(
    conn: &Connection,
    path: &str,
    current_package_id: Option<i64>
) -> Result<Vec<String>> {
    if is_package_store_path(path) {
        return Ok(Vec::new());
    }
    // One statement with the exclusion folded into the WHERE clause rather
    // than two round trips, because this runs once per incoming file and a
    // system-scope package can contribute thousands of them.
    let mut stmt = conn.prepare(
        "SELECT p.name FROM package_files pf JOIN packages p ON p.id = \
         pf.package_id WHERE pf.path = ?1 AND (?2 IS NULL OR pf.package_id != \
         ?2)"
    )?;

    // The exclusion is bound once rather than branched on, because two
    // closures in different match arms are distinct types and `MappedRows`
    // is not generic over the closure.
    let exclude_id = current_package_id;
    let rows = stmt.query_map(params![path, exclude_id], |row| row.get(0))?;

    let mut owners = Vec::new();
    for row in rows {
        owners.push(row?);
    }
    owners.sort();
    owners.dedup();
    Ok(owners)
}

/// Deletes a package from the database.
///
/// `registry` is the registry handle the package was installed from. When
/// `Some`, only the row from that registry is removed, so uninstalling
/// `#reg-a@core/foo` does not also drop `#reg-b@core/foo`. `None` removes the
/// package from every registry (legacy behavior, for callers that do not
/// know the handle).
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn delete_package(
    conn: &Connection,
    name: &str,
    sub_package: Option<&str>,
    repo: &str,
    scope: Option<types::Scope>,
    registry: Option<&str>
) -> Result<()> {
    let scope_str = scope.map(|s| format!("{s:?}").to_lowercase());
    // `IS` already matches NULLs as equal; the old `OR scope IS NULL`
    // deleted NULL-scope rows on every scoped uninstall.
    if let Some(registry) = registry {
        conn.execute(
            "DELETE FROM packages WHERE name = ?1 AND sub_package IS ?2 AND \
             repo = ?3 AND scope IS ?4 AND registry IS ?5",
            params![name, sub_package, repo, scope_str, registry]
        )?;
    } else {
        conn.execute(
            "DELETE FROM packages WHERE name = ?1 AND sub_package IS ?2 AND \
             repo = ?3 AND scope IS ?4",
            params![name, sub_package, repo, scope_str]
        )?;
    }
    Ok(())
}

/// Clears all package and advisory data from the database.
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn clear_registry(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM packages", [])?;
    conn.execute("DELETE FROM package_advisories", [])?;
    Ok(())
}

/// Whether `error` says that a database file is damaged, or is none.
fn is_damaged(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode;

    matches!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

/// [`open_connection`], for a caller that writes the content anew: a damaged
/// database is renamed to `<name>.db.old`, whose path is returned too, and a
/// new one takes its place.
///
/// # Errors
///
/// Returns an error if the database cannot be opened for another reason, or
/// the damaged one cannot be renamed.
pub fn open_or_replace(
    registry_handle: &str
) -> Result<(Connection, Option<PathBuf>)> {
    let checked = open_connection(registry_handle).and_then(|conn| {
        let result: String =
            conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        Ok((result == "ok").then_some(conn))
    });
    match checked {
        Ok(Some(conn)) => return Ok((conn, None)),
        Ok(None) => {}
        Err(e) if is_damaged(&e) => {}
        Err(e) => return Err(e)
    }
    let path = get_db_path(registry_handle)?;
    close_cached_connections();
    // Before the database is renamed: a new one would read them as its own.
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        if let Err(e) = std::fs::remove_file(&side)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    let kept = zoi_core::atomic::set_aside(&path)?;
    Ok((open_connection(registry_handle)?, kept))
}

/// Removes the installed packages, with their files, from the database of
/// installed packages, except those of projects: from here it cannot be told
/// which of them are still installed.
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn clear_installed(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM packages WHERE scope IS NOT 'project'", [])?;
    Ok(())
}

/// Lists the `(name, repo)` of every package in a registry's index.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn list_indexed_packages(
    conn: &Connection
) -> Result<std::collections::HashSet<(String, String)>> {
    let mut stmt = conn.prepare("SELECT DISTINCT name, repo FROM packages")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.filter_map(std::result::Result::ok).collect())
}

/// A package's name and repository.
pub type PackageKey = (String, String);

/// The full versions of every package in a registry's index, one for each of
/// its rows that has another.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn list_indexed_versions(
    conn: &Connection
) -> Result<HashMap<PackageKey, std::collections::BTreeSet<String>>> {
    let mut stmt = conn.prepare(
        "SELECT name, repo, IFNULL(epoch, 0) || '_' || IFNULL(version, '') || \
         '-' || IFNULL(revision, '') FROM packages"
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(((row.get(0)?, row.get(1)?), row.get::<_, String>(2)?))
    })?;
    let mut versions: HashMap<PackageKey, std::collections::BTreeSet<String>> =
        HashMap::new();
    for row in rows {
        let (package, version) = row?;
        versions.entry(package).or_default().insert(version);
    }
    Ok(versions)
}

/// Removes a package and its sub-packages (with their file lists) from a
/// registry's index.
///
/// # Errors
///
/// Returns an error if the deletion fails.
pub fn delete_indexed_package(
    conn: &Connection,
    name: &str,
    repo: &str
) -> Result<()> {
    conn.execute(
        "DELETE FROM packages WHERE name = ?1 AND repo = ?2",
        params![name, repo]
    )?;
    Ok(())
}

/// Removes every advisory from a registry's index.
///
/// # Errors
///
/// Returns an error if the deletion fails.
pub fn clear_advisories(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM package_advisories", [])?;
    Ok(())
}

/// What indexing one recipe produced, cached so an unchanged recipe is not
/// parsed and fetched again (see [`load_index_cache`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexCacheEntry {
    /// Recipe path, relative to the registry.
    pub path: String,
    /// Digest of the recipe and the platform it was indexed for.
    pub fingerprint: String,
    /// The parsed package, as JSON.
    pub package_json: String,
    /// The archive's file list, if it was fetched.
    pub files: Option<Vec<String>>,
    /// Download and installed size, if they were fetched.
    pub sizes: Option<(u64, u64)>,
    /// The archive's published digest (its `.hash`), if it was fetched.
    pub hash: Option<String>,
    /// The archive's file name, if it is published.
    pub name: Option<String>,
    /// The same for each sub-package archive of a split package.
    pub subs: Vec<SubArchiveInfo>,
    /// Whether every remote lookup succeeded (otherwise the next sync
    /// fetches again).
    pub complete: bool,
    /// When the remote lookups ran, in seconds since the Unix epoch.
    pub fetched_at: i64
}

/// The file list and sizes of one sub-package's archive.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubArchiveInfo {
    /// Sub-package name.
    pub sub: String,
    /// The archive's file list, if it was fetched.
    pub files: Option<Vec<String>>,
    /// Download and installed size, if they were fetched.
    pub sizes: Option<(u64, u64)>,
    /// The archive's published digest (its `.hash`), if it was fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The archive's file name, if it is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>
}

/// Loads the cached per-recipe index results, keyed by recipe path.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn load_index_cache(
    conn: &Connection
) -> Result<HashMap<String, IndexCacheEntry>> {
    let mut stmt = conn.prepare(
        "SELECT path, fingerprint, package_json, files, size_down, \
         size_install, complete, fetched_at, sub_info, archive_hash, \
         archive_name FROM index_cache"
    )?;
    let rows = stmt.query_map([], |row| {
        let files: Option<String> = row.get(3)?;
        let down: Option<i64> = row.get(4)?;
        let install: Option<i64> = row.get(5)?;
        Ok(IndexCacheEntry {
            path: row.get(0)?,
            fingerprint: row.get(1)?,
            package_json: row.get(2)?,
            files: files.map(|f| f.lines().map(str::to_string).collect()),
            sizes: down.zip(install).map(|(d, i)| {
                (
                    u64::try_from(d).unwrap_or_default(),
                    u64::try_from(i).unwrap_or_default()
                )
            }),
            subs: row
                .get::<_, Option<String>>(8)?
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
            complete: row.get::<_, i64>(6)? != 0,
            fetched_at: row.get(7)?,
            hash: row.get(9)?,
            name: row.get(10)?
        })
    })?;
    Ok(rows
        .filter_map(std::result::Result::ok)
        .map(|entry| (entry.path.clone(), entry))
        .collect())
}

/// Replaces the cached per-recipe index results with `entries`, so recipes
/// that no longer exist are dropped.
///
/// # Errors
///
/// Returns an error if the update fails.
pub fn store_index_cache(
    conn: &Connection,
    entries: &[IndexCacheEntry]
) -> Result<()> {
    conn.execute("DELETE FROM index_cache", [])?;
    let mut stmt = conn.prepare(
        "INSERT INTO index_cache (path, fingerprint, package_json, files, \
         size_down, size_install, complete, fetched_at, sub_info, \
         archive_hash, archive_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, \
         ?9, ?10, ?11)"
    )?;
    for e in entries {
        let (down, install) = e
            .sizes
            .map(|(d, i)| {
                (
                    Some(i64::try_from(d).unwrap_or(i64::MAX)),
                    Some(i64::try_from(i).unwrap_or(i64::MAX))
                )
            })
            .unwrap_or_default();
        stmt.execute(params![
            e.path,
            e.fingerprint,
            e.package_json,
            e.files.as_ref().map(|f| f.join("\n")),
            down,
            install,
            i64::from(e.complete),
            e.fetched_at,
            serde_json::to_string(&e.subs).ok(),
            e.hash,
            e.name
        ])?;
    }
    Ok(())
}

/// Reads a metadata value recorded by a previous sync of this registry.
///
/// Returns `None` when the key is absent, so callers can treat "never
/// synced" and "recorded as absent" the same way.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM registry_meta WHERE key = ?1",
            params![key],
            |row| row.get(0)
        )
        .ok();
    Ok(value)
}

/// Records a metadata value describing how the registry index was built.
///
/// # Errors
///
/// Returns an error if the database execution fails.
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO registry_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value]
    )?;
    Ok(())
}

/// The paths `zoi provides` looks for when asked about `term`: a relative
/// path as given, and an absolute one without its leading `/` plus, on a
/// merged-/usr layout, its spelling under `usr/bin` or `usr/lib` (`/sbin`,
/// `/bin` and `/usr/sbin` are links to `usr/bin`, `/lib` and `/lib64` to
/// `usr/lib`). A bare name (a command) is matched as a file name too.
#[must_use]
pub fn provides_path_candidates(term: &str) -> Vec<String> {
    let Some(rel) = term.strip_prefix('/') else {
        return vec![term.to_string()];
    };
    let rel = rel.trim_start_matches('/');
    let mut candidates = vec![rel.to_string()];
    let aliases = [
        ("usr/sbin/", "usr/bin/"),
        ("sbin/", "usr/bin/"),
        ("bin/", "usr/bin/"),
        ("usr/lib64/", "usr/lib/"),
        ("lib64/", "usr/lib/"),
        ("lib/", "usr/lib/")
    ];
    if let Some(merged) = aliases.iter().find_map(|(from, to)| {
        rel.strip_prefix(from).map(|rest| format!("{to}{rest}"))
    }) && !candidates.contains(&merged)
    {
        candidates.push(merged);
    }
    candidates
}

/// Escapes `%`, `_` and `\` for a `LIKE ... ESCAPE '\'` pattern.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A package file found by [`find_build_id_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatch {
    /// Package name.
    pub name: String,
    /// Package repository.
    pub repo: String,
    /// The sub-package whose archive has the file, if any.
    pub sub_package: Option<String>,
    /// Package version.
    pub version: Option<String>,
    /// Package revision.
    pub revision: String,
    /// Package epoch.
    pub epoch: u32,
    /// The file, as recorded (`${usrroot}/usr/lib/debug/...`).
    pub path: String
}

/// Finds the packages with the file `?1` below a build-id directory. SQLite
/// uses `idx_package_files_build_id` only for the expressions it was made
/// with, so these are the same.
pub const BUILD_ID_FILES_QUERY: &str = concat!(
    "SELECT p.name, p.repo, p.sub_package, p.version, p.revision, p.epoch, ",
    "pf.path FROM packages p JOIN package_files pf ON p.id = pf.package_id ",
    "WHERE instr(pf.path, '/.build-id/') > 0 ",
    "AND substr(pf.path, instr(pf.path, '/.build-id/')) = ?1"
);

/// The packages of registry `registry_handle` whose file lists have `file`,
/// a path from its build-id directory on (such as
/// `/.build-id/ab/cdef.debug`).
///
/// # Errors
///
/// Returns an error if the database connection or query fails.
pub fn find_build_id_files(
    registry_handle: &str,
    file: &str
) -> Result<Vec<FileMatch>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(BUILD_ID_FILES_QUERY)?;
    let rows = stmt.query_map(params![file], |row| {
        Ok(FileMatch {
            name: row.get(0)?,
            repo: row.get(1)?,
            sub_package: row.get(2)?,
            version: row.get(3)?,
            revision: row
                .get::<_, Option<String>>(4)?
                .unwrap_or_else(|| "1".to_string()),
            epoch: row.get::<_, Option<u32>>(5)?.unwrap_or(0),
            path: row.get(6)?
        })
    })?;
    let mut matches = Vec::new();
    for row in rows {
        matches.push(row?);
    }
    Ok(matches)
}

/// A recorded file path as people read it: a system file
/// (`${usrroot}/usr/bin/zic`) by its absolute path (`/usr/bin/zic`); other
/// placeholders (`${pkgstore}`, `${usrhome}`) stay as they are.
#[must_use]
pub fn display_file_path(path: &str) -> String {
    path.strip_prefix("${usrroot}").map_or_else(
        || path.to_string(),
        |rest| {
            if rest.starts_with('/') {
                rest.to_string()
            } else {
                format!("/{rest}")
            }
        }
    )
}

/// Finds packages that provide a specific command or file.
///
/// # Errors
///
/// Returns an error if the database connection or query fails.
pub fn find_provides(
    registry_handle: &str,
    term: &str
) -> Result<Vec<(types::Package, String)>> {
    let conn = read_connection(registry_handle)?;

    let mut stmt = conn.prepare(
        "SELECT name, repo, version, description, package_type, tags, bins, \
         license, sub_package, revision, epoch 
         FROM packages 
         WHERE name = ?1"
    )?;

    let rows = stmt.query_map(params![term], |row| {
        let tags_raw: String = row.get(5)?;
        let tags: Vec<String> =
            serde_json::from_str(&tags_raw).unwrap_or_default();
        let bins_raw: String = row.get::<_, String>(6).unwrap_or_default();
        let bins: Vec<String> =
            serde_json::from_str(&bins_raw).unwrap_or_default();
        let type_raw: String = row.get(4)?;
        let revision: String = row.get(9).unwrap_or_else(|_| "1".to_string());
        let epoch: u32 = row.get(10).unwrap_or(0);

        let package_type = match type_raw.as_str() {
            "collection" => types::PackageType::Collection,
            "app" => types::PackageType::App,
            "extension" => types::PackageType::Extension,
            _ => types::PackageType::Package
        };

        Ok((
            types::Package {
                name: row.get(0)?,
                repo: row.get(1)?,
                version: row.get(2)?,
                epoch,
                revision,
                description: row.get(3)?,
                package_type,
                tags,
                bins: Some(bins.clone()),
                license: row.get(7)?,
                sub_package: row.get(8)?,
                maintainer: types::Maintainer::default(),
                ..Default::default()
            },
            bins
        ))
    })?;

    let mut results = Vec::new();
    for row in rows {
        let (pkg, bins) = row?;
        // The package named `term` provides the command `term`; its other
        // commands are not what was asked for.
        if bins.is_empty() || bins.iter().any(|bin| bin == term) {
            results.push((pkg, format!("bin/{term}")));
        }
    }

    let mut stmt = conn.prepare(
        "SELECT name, repo, version, description, package_type, tags, bins, \
         license, sub_package, revision, epoch 
         FROM packages 
         WHERE bins IS NOT NULL"
    )?;

    let rows = stmt.query_map([], |row| {
        let tags_raw: String = row.get(5)?;
        let tags: Vec<String> =
            serde_json::from_str(&tags_raw).unwrap_or_default();
        let bins_raw: String = row.get(6)?;
        let bins: Vec<String> =
            serde_json::from_str(&bins_raw).unwrap_or_default();
        let type_raw: String = row.get(4)?;
        let revision: String = row.get(9).unwrap_or_else(|_| "1".to_string());
        let epoch: u32 = row.get(10).unwrap_or(0);

        let package_type = match type_raw.as_str() {
            "collection" => types::PackageType::Collection,
            "app" => types::PackageType::App,
            "extension" => types::PackageType::Extension,
            _ => types::PackageType::Package
        };

        Ok(types::Package {
            name: row.get(0)?,
            repo: row.get(1)?,
            version: row.get(2)?,
            epoch,
            revision,
            description: row.get(3)?,
            package_type,
            tags,
            bins: Some(bins),
            license: row.get(7)?,
            sub_package: row.get(8)?,
            maintainer: types::Maintainer::default(),
            ..Default::default()
        })
    })?;

    for row in rows {
        let pkg = row?;
        if let Some(bins) = &pkg.bins {
            for bin in bins {
                if bin == term || bin.contains(term) {
                    results.push((pkg.clone(), format!("bin/{bin}")));
                }
            }
        }
    }

    // Paths are recorded under a root placeholder (`${usrroot}/usr/bin/zic`),
    // so a path matches by its tail; an absolute one also by its merged-/usr
    // spelling (`/usr/sbin/zic` is `/usr/bin/zic` on ZoiOS).
    let patterns: Vec<String> = provides_path_candidates(term)
        .iter()
        .map(|candidate| format!("%/{}", escape_like(candidate)))
        .collect();
    let where_clause = (1..=patterns.len())
        .map(|i| format!("pf.path LIKE ?{i} ESCAPE '\\'"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut stmt = conn.prepare(&format!(
        "SELECT p.name, p.repo, p.version, p.description, p.package_type, \
         p.tags, p.bins, p.license, p.sub_package, pf.path, p.revision, \
         p.epoch FROM packages p JOIN package_files pf ON p.id = \
         pf.package_id WHERE {where_clause}"
    ))?;

    let rows =
        stmt.query_map(rusqlite::params_from_iter(patterns.iter()), |row| {
            let tags_raw: String = row.get(5)?;
            let tags: Vec<String> =
                serde_json::from_str(&tags_raw).unwrap_or_default();
            // Packages without commands have no `bins`.
            let bins_raw: Option<String> = row.get(6)?;
            let bins: Vec<String> = bins_raw
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            let type_raw: String = row.get(4)?;
            let revision: String =
                row.get(10).unwrap_or_else(|_| "1".to_string());
            let epoch: u32 = row.get(11).unwrap_or(0);

            let package_type = match type_raw.as_str() {
                "collection" => types::PackageType::Collection,
                "app" => types::PackageType::App,
                "extension" => types::PackageType::Extension,
                _ => types::PackageType::Package
            };

            let pkg = types::Package {
                name: row.get(0)?,
                repo: row.get(1)?,
                version: row.get(2)?,
                epoch,
                revision,
                description: row.get(3)?,
                package_type,
                tags,
                bins: Some(bins),
                license: row.get(7)?,
                sub_package: row.get(8)?,
                maintainer: types::Maintainer::default(),
                ..Default::default()
            };
            let path: String = row.get(9)?;
            Ok((pkg, path))
        })?;

    for row in rows {
        let (pkg, mut path): (types::Package, String) = row?;
        if let Some(stripped) = path.strip_prefix("data/pkgstore/") {
            path = format!("/{stripped}");
        } else if let Some(stripped) = path.strip_prefix("data/home/") {
            path = format!("~/{stripped}");
        } else {
            path = display_file_path(&path);
        }

        results.push((pkg, path));
    }

    results.sort_by(|a, b| {
        a.0.name
            .cmp(&b.0.name)
            .then(a.0.repo.cmp(&b.0.repo))
            .then(a.1.cmp(&b.1))
    });
    results.dedup_by(|a, b| {
        a.0.name == b.0.name && a.0.repo == b.0.repo && a.1 == b.1
    });

    Ok(results)
}

/// Identity of an installed package row that provides a binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinProvider {
    /// Package name.
    pub name: String,
    /// Sub-package name, if any.
    pub sub_package: Option<String>,
    /// Repository the package was installed from.
    pub repo: String,
    /// Registry handle the package was installed from.
    pub registry: Option<String>
}

/// Finds installed packages in `scope` that provide exactly the binary `bin`.
///
/// Unlike [`find_provides`], which is a fuzzy search for `zoi provides`
/// (substring matches on binary names, path suffix matches on files, no
/// scope filter), this only reports packages whose recorded binary list
/// contains `bin` verbatim, or whose implicit binary (a non-split package
/// with no explicit `bins`) is named `bin`. It is meant for ref-counting
/// shims during uninstall.
///
/// # Errors
///
/// Returns an error if the query fails.
pub fn find_exact_bin_providers(
    conn: &Connection,
    bin: &str,
    scope: Option<types::Scope>
) -> Result<Vec<BinProvider>> {
    let scope_str = scope.map(|s| format!("{s:?}").to_lowercase());
    let mut stmt = conn.prepare(
        "SELECT name, sub_package, repo, registry, bins FROM packages WHERE \
         scope IS ?1"
    )?;
    let rows = stmt.query_map(params![scope_str], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?
        ))
    })?;

    let mut providers = Vec::new();
    for row in rows {
        let (name, sub_package, repo, registry, bins_raw) = row?;
        let bins: Vec<String> = bins_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let ships_bin = if bins.is_empty() {
            sub_package.is_none() && name == bin
        } else {
            bins.iter().any(|b| b == bin)
        };
        if ships_bin {
            providers.push(BinProvider {
                name,
                sub_package,
                repo,
                registry
            });
        }
    }
    Ok(providers)
}

/// The FTS5 query for the words of a search term: each word is quoted (so
/// `-`, `+`, `"` and other query syntax is text) and matches as a prefix. A
/// word without letters or digits has nothing FTS5 indexes and is left out.
fn fts_query(words: &[&str]) -> String {
    let query = words
        .iter()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    if query.is_empty() {
        // An empty string matches nothing.
        "\"\"".to_string()
    } else {
        query
    }
}

/// Searches for packages matching a search term: those with every word of
/// it (as the start of a word) in their name, description, tags or commands,
/// and those whose name contains the whole term.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn search_packages(
    registry_handle: &str,
    term: &str
) -> Result<Vec<types::Package>> {
    let conn = read_connection(registry_handle)?;
    let words: Vec<&str> = term.split_whitespace().collect();
    let mut values =
        vec![fts_query(&words), format!("%{}%", escape_like(term))];
    // FTS5 only indexes letters and digits, so to it `c++` is any word
    // starting with `c`: a word with other characters must also be there as
    // written.
    let mut as_written = String::new();
    for word in words
        .iter()
        .filter(|word| !word.chars().all(char::is_alphanumeric))
    {
        values.push(format!("%{}%", escape_like(word)));
        let _ = write!(
            as_written,
            " AND name || ' ' || COALESCE(description, '') || ' ' || \
             COALESCE(tags, '') || ' ' || COALESCE(bins, '') LIKE ?{} ESCAPE \
             '\\'",
            values.len()
        );
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT name, repo, version, description, package_type, tags, \
         license, sub_package, revision, epoch FROM packages WHERE (id IN \
         (SELECT rowid FROM packages_fts WHERE packages_fts MATCH \
         ?1){as_written}) OR name LIKE ?2 ESCAPE '\\'"
    ))?;

    let rows = stmt.query_map(rusqlite::params_from_iter(&values), |row| {
        let tags_raw: String = row.get(5)?;
        let tags: Vec<String> =
            serde_json::from_str(&tags_raw).unwrap_or_default();
        let type_raw: String = row.get(4)?;
        let revision: String = row.get(8).unwrap_or_else(|_| "1".to_string());
        let epoch: u32 = row.get(9).unwrap_or(0);

        let package_type = match type_raw.as_str() {
            "collection" => types::PackageType::Collection,
            "app" => types::PackageType::App,
            "extension" => types::PackageType::Extension,
            _ => types::PackageType::Package
        };

        Ok(types::Package {
            name: row.get(0)?,
            repo: row.get(1)?,
            version: row.get(2)?,
            epoch,
            revision,
            description: row.get(3)?,
            package_type,
            tags,
            license: row.get(6)?,
            sub_package: row.get(7)?,
            maintainer: types::Maintainer {
                name: String::new(),
                email: String::new(),
                website: None
            },
            ..Default::default()
        })
    })?;

    let mut pkgs = Vec::new();
    for row in rows {
        pkgs.push(row?);
    }
    Ok(pkgs)
}

/// Searches for files matching a search term.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn search_files(
    registry_handle: &str,
    term: &str
) -> Result<Vec<(types::Package, String)>> {
    let conn = read_connection(registry_handle)?;
    let like_query = format!("%{}%", escape_like(term));

    let has_fts = conn
        .prepare("SELECT 1 FROM package_files_fts LIMIT 0")
        .is_ok();

    macro_rules! map_file_row {
        ($row:expr) => {{
            let tags_raw: String = $row.get(5)?;
            let tags: Vec<String> =
                serde_json::from_str(&tags_raw).unwrap_or_default();
            let type_raw: String = $row.get(4)?;
            let revision: String =
                $row.get(9).unwrap_or_else(|_| "1".to_string());
            let epoch: u32 = $row.get(10).unwrap_or(0);
            let package_type = match type_raw.as_str() {
                "collection" => types::PackageType::Collection,
                "app" => types::PackageType::App,
                "extension" => types::PackageType::Extension,
                _ => types::PackageType::Package
            };
            let pkg = types::Package {
                name: $row.get(0)?,
                repo: $row.get(1)?,
                version: $row.get(2)?,
                epoch,
                revision,
                description: $row.get(3)?,
                package_type,
                tags,
                license: $row.get(6)?,
                sub_package: $row.get(7)?,
                maintainer: types::Maintainer {
                    name: String::new(),
                    email: String::new(),
                    website: None
                },
                ..Default::default()
            };
            let path: String = $row.get(8)?;
            Ok::<_, rusqlite::Error>((pkg, path))
        }};
    }

    // Each word quoted as an FTS5 string (a prefix of it), so `-`, `:` and
    // other query syntax in a file name (`foo-bar`) are matched as text.
    let search_query = term
        .replace('/', " ")
        .split_whitespace()
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    if has_fts && !search_query.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT p.name, p.repo, p.version, p.description, p.package_type, \
             p.tags, p.license, p.sub_package, pf.path, p.revision, p.epoch
             FROM packages p
             JOIN package_files pf ON p.id = pf.package_id
             WHERE pf.id IN (SELECT rowid FROM package_files_fts WHERE \
             package_files_fts MATCH ?1)
             OR pf.path LIKE ?2 ESCAPE '\\'"
        )?;
        let rows = stmt
            .query_map(params![search_query, like_query], |row| {
                map_file_row!(row)
            })?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    } else {
        let mut stmt = conn.prepare(
            "SELECT p.name, p.repo, p.version, p.description, p.package_type, \
             p.tags, p.license, p.sub_package, pf.path, p.revision, p.epoch
             FROM packages p
             JOIN package_files pf ON p.id = pf.package_id
             WHERE pf.path LIKE ?1 ESCAPE '\\'"
        )?;
        let rows =
            stmt.query_map(params![like_query], |row| map_file_row!(row))?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }
}

/// Lists all packages in the database.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn list_all_packages(registry_handle: &str) -> Result<Vec<types::Package>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT name, repo, version, description, package_type, tags, \
         license, sub_package, scope, registry, reason, revision, epoch FROM \
         packages ORDER BY name"
    )?;

    let rows = stmt.query_map([], |row| {
        let tags_raw: String = row.get(5)?;
        let tags: Vec<String> =
            serde_json::from_str(&tags_raw).unwrap_or_default();
        let type_raw: String = row.get(4)?;

        let package_type = match type_raw.as_str() {
            "collection" => types::PackageType::Collection,
            "app" => types::PackageType::App,
            "extension" => types::PackageType::Extension,
            _ => types::PackageType::Package
        };

        let sub_package: Option<String> = row.get(7)?;
        let scope_raw: Option<String> = row.get(8)?;
        let registry: Option<String> = row.get(9)?;
        let reason_raw: Option<String> = row.get(10)?;
        let revision: String = row.get(11).unwrap_or_else(|_| "1".to_string());
        let epoch: u32 = row.get(12).unwrap_or(0);

        let scope = match scope_raw.as_deref() {
            Some("system") => types::Scope::System,
            Some("project") => types::Scope::Project,
            _ => types::Scope::User
        };

        let reason = reason_raw.map(|r| {
            if r == "direct" {
                types::InstallReason::Direct
            } else if let Some(parent) = r.strip_prefix("dependency:") {
                types::InstallReason::Dependency {
                    parent: parent.to_string()
                }
            } else {
                types::InstallReason::Direct
            }
        });

        let pkg = types::Package {
            name: row.get(0)?,
            repo: row.get(1)?,
            version: row.get(2)?,
            epoch,
            revision,
            description: row.get(3)?,
            package_type,
            tags,
            license: row.get(6)?,
            scope,
            registry_handle: registry,
            sub_package,
            reason,
            maintainer: types::Maintainer {
                name: String::new(),
                email: String::new(),
                website: None
            },
            ..Default::default()
        };

        Ok(pkg)
    })?;

    let mut pkgs = Vec::new();
    for row in rows {
        pkgs.push(row?);
    }
    Ok(pkgs)
}

/// The package `repo/name` as the last sync indexed it (its recipe's
/// `index_cache` entry, with every field the recipe sets, such as its
/// release channels), if there is one.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_indexed_package(
    registry_handle: &str,
    repo: &str,
    name: &str
) -> Result<Option<types::Package>> {
    let conn = read_connection(registry_handle)?;
    let path = format!("{repo}/{name}/{name}.pkg.lua");
    let json: Option<String> = conn
        .query_row(
            "SELECT package_json FROM index_cache WHERE path = ?1 OR path \
             LIKE ?2 LIMIT 1",
            params![path, format!("%/{path}")],
            |row| row.get(0)
        )
        .optional()?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

/// A package as the last sync indexed it, with the sizes of its archive.
#[derive(Debug, Clone)]
pub struct IndexedPackage {
    /// The package, with every field its recipe sets.
    pub package: types::Package,
    /// Download and installed size in bytes, if known. Those of the main
    /// archive, for a split package.
    pub sizes: Option<(u64, u64)>
}

/// Every package of a registry as the last sync indexed it. Unlike
/// [`list_all_packages`], each has every field its recipe sets, and split
/// packages are listed once.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn list_index_entries(
    registry_handle: &str
) -> Result<Vec<IndexedPackage>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT package_json, size_down, size_install FROM index_cache ORDER \
         BY path"
    )?;
    let rows = stmt.query_map([], |row| {
        let json: String = row.get(0)?;
        let down: Option<i64> = row.get(1)?;
        let installed: Option<i64> = row.get(2)?;
        Ok((json, down.zip(installed)))
    })?;
    let mut packages = Vec::new();
    for row in rows {
        let (json, sizes) = row?;
        // An entry another version of Zoi wrote may not parse; the next
        // sync replaces it.
        let Ok(package) = serde_json::from_str(&json) else {
            continue;
        };
        packages.push(IndexedPackage {
            package,
            sizes: sizes.map(|(down, installed)| {
                (
                    u64::try_from(down).unwrap_or_default(),
                    u64::try_from(installed).unwrap_or_default()
                )
            })
        });
    }
    Ok(packages)
}

/// Retrieves all versions of a specific package from the database.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_all_versions(
    registry_handle: &str,
    name: &str,
    repo: &str
) -> Result<Vec<String>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT version FROM packages WHERE name = ?1 AND repo = ?2"
    )?;
    let rows = stmt.query_map(params![name, repo], |row| row.get(0))?;
    let mut versions = Vec::new();
    for v in rows.flatten() {
        versions.push(v);
    }
    Ok(versions)
}

/// Retrieves the dependencies of a specific package version.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_package_dependencies(
    registry_handle: &str,
    name: &str,
    version: &str,
    sub_package: Option<&str>,
    repo: &str
) -> Result<Option<String>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT dependencies FROM packages 
         WHERE name = ?1 AND version = ?2 AND (sub_package IS ?3) AND repo = ?4",
    )?;
    let mut rows = stmt.query(params![name, version, sub_package, repo])?;
    if let Some(row) = rows.next()? {
        let deps: Option<String> = row.get(0)?;
        Ok(deps)
    } else {
        Ok(None)
    }
}

/// A registry index entry with its runtime dependencies.
#[derive(Debug, Clone)]
pub struct RuntimeDependencyEntry {
    /// Repository path (`core`, `extra`, ...).
    pub repo: String,
    /// Package name.
    pub name: String,
    /// Sub-package, if the entry is one.
    pub sub_package: Option<String>,
    /// Indexed version.
    pub version: Option<String>,
    /// Required runtime dependency strings (`zoi:@core/glibc`, ...).
    pub runtime: Vec<String>
}

/// Lists every package in a registry's index with its runtime
/// dependencies, for walking the dependency graph backwards.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn list_runtime_dependencies(
    registry_handle: &str
) -> Result<Vec<RuntimeDependencyEntry>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT repo, name, sub_package, version, dependencies FROM packages"
    )?;
    let rows = stmt.query_map([], |row| {
        let sub_package: Option<String> = row.get(2)?;
        let deps_raw: Option<String> = row.get(4)?;
        let runtime = deps_raw
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| {
                serde_json::from_str::<types::Dependencies>(&raw).ok()
            })
            .map(|deps| {
                deps.resolve(&[], &[], sub_package.as_deref(), false, None)
                    .runtime
            })
            .unwrap_or_default();
        Ok(RuntimeDependencyEntry {
            repo: row.get(0)?,
            name: row.get(1)?,
            sub_package,
            version: row.get(3)?,
            runtime
        })
    })?;
    Ok(rows.filter_map(std::result::Result::ok).collect())
}

/// A registry index entry that supplements other packages (see
/// `ComplexDependencyGroup::supplements`).
#[derive(Debug, Clone)]
pub struct SupplementEntry {
    /// Repository path (`core`, `extra`, ...).
    pub repo: String,
    /// Package name.
    pub name: String,
    /// Sub-package, if the entry is one.
    pub sub_package: Option<String>,
    /// The entries naming what it supplements.
    pub supplements: Vec<String>
}

/// Lists the packages in a registry's index that supplement others. Only
/// rows whose dependencies mention `supplements` are read, so a registry
/// without any costs one scan of the dependency column.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn list_supplements(registry_handle: &str) -> Result<Vec<SupplementEntry>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare_cached(
        "SELECT repo, name, sub_package, dependencies FROM packages WHERE \
         dependencies LIKE '%\"supplements\"%'"
    )?;
    let rows = stmt.query_map([], |row| {
        let sub_package: Option<String> = row.get(2)?;
        let deps_raw: Option<String> = row.get(3)?;
        let supplements = deps_raw
            .and_then(|raw| {
                serde_json::from_str::<types::Dependencies>(&raw).ok()
            })
            .and_then(|deps| deps.runtime)
            .map(|runtime| runtime.resolve_supplements(sub_package.as_deref()))
            .unwrap_or_default();
        Ok(SupplementEntry {
            repo: row.get(0)?,
            name: row.get(1)?,
            sub_package,
            supplements
        })
    })?;
    Ok(rows
        .filter_map(std::result::Result::ok)
        .filter(|entry| !entry.supplements.is_empty())
        .collect())
}

/// Finds all installed packages that depend on a specific package.
///
/// # Errors
///
/// Returns an error if the database connection cannot be opened or the query
/// fails.
pub fn get_dependents(
    registry_handle: &str,
    target_package_name: &str,
    target_sub_package: Option<&str>
) -> Result<Vec<types::Package>> {
    let conn = read_connection(registry_handle)?;
    let mut stmt = conn.prepare(
        "SELECT name, repo, version, description, package_type, tags, \
         license, sub_package, scope, registry, reason, revision, epoch, \
         dependencies FROM packages"
    )?;

    let rows = stmt.query_map([], |row| {
        let dependencies_raw: Option<String> = row.get(13)?;
        let name: String = row.get(0)?;

        let mut depends_on_target = false;
        if let Some(deps_json) = dependencies_raw
            && deps_json.contains(target_package_name)
        {
            // Heuristic check first for performance
            if let Ok(deps) =
                serde_json::from_str::<types::Dependencies>(&deps_json)
            {
                let resolved = deps.resolve(
                    &[],
                    &[],
                    row.get::<_, Option<String>>(7)?.as_deref(),
                    true,
                    None
                );
                let all_deps = [
                    resolved.runtime,
                    resolved.test,
                    resolved
                        .build
                        .into_iter()
                        .flat_map(|b| b.packages)
                        .collect()
                ]
                .concat();

                for dep_str in
                    all_deps.iter().flat_map(|d| zoi_deps::dependency_terms(d))
                {
                    if let Ok(dep) = zoi_deps::parse_dependency_string(&dep_str)
                        && dep.manager == "zoi"
                        && let Ok(req) =
                            zoi_resolver::resolve::parse_source_string(
                                dep.package
                            )
                        && req.name == target_package_name
                        && req.sub_package.as_deref() == target_sub_package
                    {
                        depends_on_target = true;
                        break;
                    }
                }
            }
        }

        if !depends_on_target {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }

        // Nullable columns are read as `Option` so a legacy row with missing
        // metadata does not turn into a hard error now that row errors are
        // propagated.
        let tags_raw: Option<String> = row.get(5)?;
        let tags: Vec<String> = tags_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let type_raw: Option<String> = row.get(4)?;
        let package_type = match type_raw.as_deref().unwrap_or_default() {
            "collection" => types::PackageType::Collection,
            "app" => types::PackageType::App,
            "extension" => types::PackageType::Extension,
            _ => types::PackageType::Package
        };

        let scope_raw: Option<String> = row.get(8)?;
        let scope = match scope_raw.as_deref() {
            Some("system") => types::Scope::System,
            Some("project") => types::Scope::Project,
            _ => types::Scope::User
        };

        Ok(types::Package {
            name,
            repo: row.get(1)?,
            version: row.get(2)?,
            description: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            package_type,
            tags,
            license: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
            sub_package: row.get(7)?,
            scope,
            registry_handle: row.get(9)?,
            revision: row.get(11).unwrap_or_else(|_| "1".to_string()),
            epoch: row.get(12).unwrap_or(0),
            ..Default::default()
        })
    })?;

    let mut pkgs = Vec::new();
    for row in rows {
        match row {
            Ok(pkg) => pkgs.push(pkg),
            // The row mapper uses `QueryReturnedNoRows` as its "does not
            // depend on the target" marker; every other error is real.
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(e) => return Err(e.into())
        }
    }
    Ok(pkgs)
}
