use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::progress::Code;

thread_local! {
    /// A per-thread counter to track the number of active lock guards in the
    /// current thread, allowing for re-entrant locking within the same thread.
    static LOCK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns the path to the system-wide lock file.
fn get_lock_path() -> Result<PathBuf> {
    Ok(crate::utils::get_user_state_dir()?
        .join("pkgs")
        .join("lock"))
}

/// Whether the Zoi that started this one holds the lock for it
/// (`ZOI_SKIP_LOCK=1`). Its transaction is not finished then, but not
/// interrupted either.
#[must_use]
pub fn is_skipped() -> bool {
    std::env::var("ZOI_SKIP_LOCK").is_ok_and(|v| v == "1")
}

/// Acquires a system-wide lock to prevent concurrent modifications to the Zoi
/// store.
///
/// Locking Mechanism:
/// - Attempts to open/create the user state lock file.
/// - Uses `flock` to acquire an exclusive advisory lock on the file.
/// - If busy, reads the file to display the PID of the process currently
///   holding the lock.
/// - Once acquired, writes the current process PID to the lock file.
///
/// This ensures that operations like `install`, `uninstall`, and `update` never
/// run simultaneously, preventing database and filesystem corruption.
///
/// # Errors
///
/// Returns an error if the lock cannot be acquired or if file operations fail.
pub fn acquire_lock() -> Result<LockGuard> {
    if is_skipped() {
        return Ok(LockGuard::noop());
    }

    let lock_path = get_lock_path()?;

    // Check if the current thread already holds a lock.
    let count = LOCK_COUNT.with(|c| {
        let val = c.get();
        c.set(val + 1);
        val
    });

    if count > 0 {
        return Ok(LockGuard::recursive());
    }

    if let Some(parent) = lock_path.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        eprintln!(
            "Warning: could not create lock directory {}: {}",
            parent.display(),
            e
        );
    }

    let file_res = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path);

    let file = match file_res {
        Ok(f) => f,
        Err(e) => {
            LOCK_COUNT.with(|c| c.set(c.get() - 1));
            return Err(e.into());
        }
    };

    if file.try_lock().is_err()
        && let Err(e) = wait_for_lock(&file, &lock_path)
    {
        LOCK_COUNT.with(|c| c.set(c.get() - 1));
        return Err(e);
    }

    let mut file = file;
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = write!(file, "{}", std::process::id());
    let _ = file.flush();

    Ok(LockGuard {
        file: Some(file),
        is_recursive: false
    })
}

/// Whether another process holds the lock now, for a command that only looks
/// and must not wait.
#[must_use]
pub fn is_held() -> bool {
    get_lock_path().is_ok_and(|path| {
        fs::File::open(path).is_ok_and(|file| {
            matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
        })
    })
}

/// How long to wait for another Zoi process to release the lock: the
/// `ZOI_LOCK_TIMEOUT` environment variable in seconds (`0` fails at once),
/// else two minutes.
fn lock_timeout() -> std::time::Duration {
    let secs = std::env::var("ZOI_LOCK_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(120);
    std::time::Duration::from_secs(secs)
}

/// The PID another Zoi process wrote into the lock file, if any.
fn lock_holder(lock_path: &std::path::Path) -> Option<String> {
    let mut content = String::new();
    fs::File::open(lock_path)
        .ok()?
        .read_to_string(&mut content)
        .ok()?;
    let pid = content.trim();
    (!pid.is_empty()).then(|| pid.to_string())
}

/// Waits for the process holding the lock on `file` to release it.
///
/// The lock is an `flock`, which the kernel releases when its holder exits,
/// so a held lock always belongs to a live process: it is never stale, and
/// deleting the file would only let two processes write at once.
///
/// # Errors
///
/// Returns an error naming the holder if the lock is still held after
/// [`lock_timeout`].
fn wait_for_lock(file: &fs::File, lock_path: &std::path::Path) -> Result<()> {
    let timeout = lock_timeout();
    let holder = lock_holder(lock_path)
        .map_or_else(String::new, |pid| format!(" (PID {pid})"));
    if !timeout.is_zero() {
        eprintln!(
            "{} Waiting for another Zoi process{holder} to finish...",
            "::".bold().yellow()
        );
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if file.try_lock().is_ok() {
                return Ok(());
            }
        }
    }
    Err(Code::Busy.mark(anyhow!(
        "Another Zoi process{holder} is running and holds the store lock. \
         Wait for it to finish, then try again."
    )))
}

/// Returns an error because only dropping the owning [`LockGuard`] can release
/// the advisory lock. The lock file itself is intentionally never removed
/// because unlinking it can let a waiting process and a newly-created inode be
/// locked concurrently.
///
/// # Errors
///
/// Returns an error if the lock path cannot be determined.
pub fn release_lock() -> Result<()> {
    Err(anyhow!("drop the LockGuard to release the system lock"))
}

/// A guard that releases the system-wide lock when dropped.
pub struct LockGuard {
    /// The file handle holding the lock.
    file: Option<fs::File>,
    /// Whether this guard is a recursive acquisition.
    is_recursive: bool
}

impl LockGuard {
    /// Creates a no-op lock guard that does not hold any lock.
    pub fn noop() -> Self {
        Self {
            file: None,
            is_recursive: false
        }
    }

    /// Whether this guard took the lock: this thread did not hold it already,
    /// nor does the Zoi that started this one (see [`is_skipped`]).
    #[must_use]
    pub fn is_first(&self) -> bool {
        self.file.is_some()
    }

    /// Creates a recursive lock guard.
    pub fn recursive() -> Self {
        Self {
            file: None,
            is_recursive: true
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if self.is_recursive {
            LOCK_COUNT.with(|c| c.set(c.get() - 1));
            return;
        }

        if self.file.take().is_some() {
            LOCK_COUNT.with(|c| c.set(0));
        }
    }
}
