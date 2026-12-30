//! Whether a database can be used, and what is done with one that cannot.

use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::ErrorCode;

use crate::{TooOld, close_cached_connections, open_to_read};

/// How a database is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    /// It can be used, as far as a quick look tells.
    Good,
    /// It is not there, or has no packages.
    Empty,
    /// It is no database, or is damaged.
    Damaged
}

/// How the database at `path` is, by a look at its header and its list of
/// packages. That finds a file that is something else or was cut short, in
/// well under a millisecond; what is wrong further in only [`is_whole`]
/// finds. One that cannot be looked at for another reason counts as good.
#[must_use]
pub fn condition(path: &Path) -> Condition {
    if !path.exists() {
        return Condition::Empty;
    }
    let look = || -> Result<Condition> {
        let (conn, version) = open_to_read(path)?;
        if version == 0 {
            return Ok(Condition::Empty);
        }
        let packages: i64 =
            conn.query_row("SELECT count(*) FROM packages", [], |row| {
                row.get(0)
            })?;
        Ok(if packages == 0 {
            Condition::Empty
        } else {
            Condition::Good
        })
    };
    match look() {
        Ok(condition) => condition,
        Err(e) if is_corrupt(&e) => Condition::Damaged,
        Err(_) => Condition::Good
    }
}

/// Whether everything in the database at `path` is as `SQLite` wrote it. This
/// reads all of it. One that cannot be read for another reason counts as
/// whole.
#[must_use]
pub fn is_whole(path: &Path) -> bool {
    let check = || -> Result<bool> {
        let (conn, _) = open_to_read(path)?;
        let found: String =
            conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        Ok(found == "ok")
    };
    check().unwrap_or_else(|e| !is_corrupt(&e))
}

/// Whether `error` says that a database is damaged, or is none.
#[must_use]
pub fn is_corrupt(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        )
    })
}

/// Whether `error` says that a database is damaged, is none, or is too old
/// to be used.
pub(crate) fn is_unusable(error: &anyhow::Error) -> bool {
    error.is::<TooOld>() || is_corrupt(error)
}

/// Renames the database at `path` to `<name>.db.old`, which is returned, so
/// that a new one can take its place. `None` when there is none.
///
/// # Errors
///
/// Returns an error if it cannot be renamed.
pub fn set_aside(path: &Path) -> Result<Option<PathBuf>> {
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
    Ok(zoi_core::atomic::set_aside(path)?)
}
