//! Opening Zoi's `SQLite` databases.
//!
//! They use a write-ahead log, so that others can read one while it is
//! written. `SQLite` then shares an index of that log between the processes
//! through a file mapped into memory (`-shm`). When the disk is full, the
//! first write to a page of such a file cannot fail as a normal write does:
//! the kernel ends the process with `SIGBUS`. Btrfs needs new space even for
//! pages that were written before.
//!
//! So that file is not used where it is not needed (a database of this
//! process alone) or is dangerous (the disk is nearly full): `SQLite` then
//! keeps the index in this process's own memory, and a full disk is an error
//! like any other. Other processes cannot use the database meanwhile.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use zoi_core::{space, work_dir};

/// How long to wait for another process that writes.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// `SQLite`'s way to files for databases only one process uses, which has no
/// `-shm` file. All connections of the process can use the database.
#[cfg(unix)]
const ONE_PROCESS: Option<&str> = Some("unix-excl");
/// There is none here, nor `SIGBUS`.
#[cfg(not(unix))]
const ONE_PROCESS: Option<&str> = None;

/// Whether the database at `path` is opened for this process alone.
fn is_for_one_process(path: &Path) -> bool {
    work_dir::is_own(path) || space::is_low(path)
}

/// Opens the database at `path` with `flags`, for this process alone if
/// `alone`.
fn open(path: &Path, flags: OpenFlags, alone: bool) -> Result<Connection> {
    let conn = match ONE_PROCESS.filter(|_| alone) {
        Some(vfs) => Connection::open_with_flags_and_vfs(path, flags, vfs)?,
        None => Connection::open_with_flags(path, flags)?
    };
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

/// Opens the database at `path` to write to it, and makes it if it is not
/// there.
///
/// # Errors
///
/// Returns an error if it cannot be opened or configured.
pub fn open_to_write(path: &Path) -> Result<Connection> {
    open_to_write_as(path, is_for_one_process(path))
        .map_err(|e| space::explain(e, path))
}

/// See [`open_to_write`]; for this process alone if `alone`.
fn open_to_write_as(path: &Path, alone: bool) -> Result<Connection> {
    let conn = open(path, OpenFlags::default(), alone)?;
    conn.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
    "
    )?;
    Ok(conn)
}

/// Opens the database at `path` only to read it.
///
/// # Errors
///
/// Returns an error if it cannot be read.
pub fn open_to_read(path: &Path) -> Result<Connection> {
    if work_dir::is_own(path) {
        return open_to_read_alone(path);
    }
    if !space::is_low(path) {
        return open(path, read_only(), false);
    }
    // Nobody else is writing, and nobody can start to with so little space.
    if !has_log(path) {
        return open_unchanging(path);
    }
    open_to_read_alone(path).map_err(|e| {
        space::explain(
            e.context("No space left on device, and another Zoi is writing"),
            path
        )
    })
}

/// Opens the database at `path` to read it, for this process alone. A
/// read-only connection would use the `-shm` file all the same, so this one
/// is told not to write.
fn open_to_read_alone(path: &Path) -> Result<Connection> {
    let flags =
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = open(path, flags, true)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

/// The flags of a connection that only reads.
fn read_only() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
}

/// Whether the database at `path` has changes that are only in its log.
#[must_use]
pub fn has_log(path: &Path) -> bool {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    Path::new(&log).exists()
}

/// Opens the database at `path` as a file that nobody changes: without
/// locks, and without the `-shm` file, which only its owner can make.
///
/// # Errors
///
/// Returns an error if it cannot be read.
pub fn open_unchanging(path: &Path) -> Result<Connection> {
    let name = path
        .to_str()
        .ok_or_else(|| {
            anyhow::anyhow!("{} is not a database's name", path.display())
        })?
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let conn = Connection::open_with_flags(
        format!("file:{name}?immutable=1"),
        read_only() | OpenFlags::SQLITE_OPEN_URI
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many rows the table of the test has.
    #[cfg(unix)]
    fn rows(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .expect("rows")
    }

    /// Several connections of one process can use a database at once, also
    /// while one writes, without a file that is mapped into memory.
    #[cfg(unix)]
    #[test]
    fn a_database_of_one_process_maps_no_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("x.db");
        let mut writer = open_to_write_as(&path, true).expect("open");
        writer
            .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);")
            .expect("write");
        let tx = writer.transaction().expect("begin");
        tx.execute("INSERT INTO t VALUES (2)", []).expect("write");
        let reader = open_to_read_alone(&path).expect("open");
        assert_eq!(rows(&reader), 1, "not committed yet");
        tx.commit().expect("commit");
        assert_eq!(rows(&reader), 2);
        reader
            .execute("INSERT INTO t VALUES (3)", [])
            .expect_err("it only reads");
        assert!(has_log(&path));
        assert!(!dir.path().join("x.db-shm").exists());
        drop((reader, writer));

        // Afterwards it is a database like any other.
        assert!(!has_log(&path));
        let shared = open_to_write_as(&path, false).expect("open");
        assert_eq!(rows(&shared), 2);
        drop(shared);
        assert_eq!(rows(&open_unchanging(&path).expect("open")), 2);
    }

    #[test]
    fn a_full_database_is_a_full_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = open_to_write(&dir.path().join("x.db")).expect("open");
        conn.execute_batch("CREATE TABLE t (a);").expect("table");
        conn.query_row("PRAGMA max_page_count = 3", [], |_| Ok(()))
            .expect("limit");
        let error = conn
            .execute("INSERT INTO t VALUES (zeroblob(100000))", [])
            .expect_err("it does not fit");
        assert!(space::is_full(&error.into()));
    }
}
