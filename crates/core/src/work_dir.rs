//! Directories that belong to one running process each.
//!
//! What a process unpacks for itself (an offline package set) must not be
//! cleared while it is used, and must not stay for ever when the process is
//! killed. So each has a lock file beside it (`<name>.lock`), locked for as
//! long as the process uses it: the kernel frees the lock when the process
//! ends, however it does. Whoever makes a new one, or clears the cache,
//! removes those nobody has locked.
//!
//! One that took long to fill can be kept for the next process
//! ([`WorkDir::keep`]): it gets the name of what it was made from, and all
//! that use it share its lock.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result, anyhow};

/// What the name of a directory's lock file adds to its own.
const LOCK_SUFFIX: &str = ".lock";

/// A directory of this process, removed when dropped or, if the process ends
/// before that, by the next one that calls [`WorkDir::create`] or
/// [`clear_unused`].
#[derive(Debug)]
pub struct WorkDir {
    /// The directory.
    path: PathBuf,
    /// Its lock file.
    lock_path: PathBuf,
    /// The open lock file, which holds the lock.
    lock: fs::File,
    /// Whether it stays when this is dropped, for others to use.
    is_kept: bool
}

/// The directories of this process.
static OWN: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Whether `path` is in a directory of this process, so that no other uses
/// it.
#[must_use]
pub fn is_own(path: &Path) -> bool {
    OWN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|dir| path.starts_with(dir))
}

impl WorkDir {
    /// Makes an empty directory under `parent`, and removes those there that
    /// no process uses any more.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be made.
    pub fn create(parent: &Path) -> Result<Self> {
        clear_unused(parent)?;
        for _ in 0..16 {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
            let (lock, lock_path) = tempfile::Builder::new()
                .suffix(LOCK_SUFFIX)
                .tempfile_in(parent)
                .with_context(|| format!("writing to {}", parent.display()))?
                .keep()
                .context("keeping the lock file")?;
            // Until it is locked, another process may take it for an old one
            // and remove it; then the next name is tried. Where files cannot
            // be locked, nobody removes any.
            let taken =
                matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock));
            if taken || !lock_path.exists() {
                continue;
            }
            let path = lock_path.with_extension("");
            let made = Self {
                path,
                lock_path,
                lock,
                is_kept: false
            };
            fs::create_dir(&made.path)
                .with_context(|| format!("creating {}", made.path.display()))?;
            OWN.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(made.path.clone());
            return Ok(made);
        }
        Err(anyhow!(
            "another process keeps removing the files in {}",
            parent.display()
        ))
    }

    /// The directory under `parent` that was kept as `name`, if there is one.
    #[must_use]
    pub fn open_kept(parent: &Path, name: &str) -> Option<Self> {
        let lock_path = parent.join(format!("{name}{LOCK_SUFFIX}"));
        let lock = fs::File::open(&lock_path).ok()?;
        lock.try_lock_shared().ok()?;
        let path = parent.join(name);
        // Another process may have removed it before it was locked.
        (is_at(&lock, &lock_path) && is_own_directory(&path)).then_some(Self {
            path,
            lock_path,
            lock,
            is_kept: true
        })
    }

    /// Lets other processes use the directory as `name` from now on, for
    /// what is only read. It is removed when a new one is made while nobody
    /// uses it. `name` (letters and digits) has to tell all that the content
    /// depends on, [`boot_id`] too: the content is not waited for until it
    /// is on the disk, so after a power loss it may not be whole.
    ///
    /// Nothing in it may be open. If there is one of that name already, or it
    /// cannot be renamed, it stays this process's own.
    #[must_use]
    pub fn keep(mut self, name: &str) -> Self {
        let Some(parent) = self.path.parent() else {
            return self;
        };
        let path = parent.join(name);
        let lock_path = parent.join(format!("{name}{LOCK_SUFFIX}"));
        let opened = fs::File::options()
            .create(true)
            .append(true)
            .open(&lock_path);
        let Ok(lock) = opened else {
            return self;
        };
        if lock.try_lock_shared().is_err()
            || !is_at(&lock, &lock_path)
            || fs::rename(&self.path, &path).is_err()
        {
            return self;
        }
        OWN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.path);
        let _ = fs::remove_file(&self.lock_path);
        self.path = path;
        self.lock_path = lock_path;
        self.lock = lock;
        self.is_kept = true;
        self
    }

    /// Where the directory is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if self.is_kept {
            let _ = self.lock.unlock();
            return;
        }
        OWN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.path);
        // The lock file last: a directory without one is an old one.
        if fs::remove_dir_all(&self.path).is_ok() || !self.path.exists() {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

/// Whether there is a directory at `path`, not a link to one, that belongs to
/// this user: as root with another user's cache, what that user put there is
/// not to be trusted.
fn is_own_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && crate::utils::is_own_file(&m))
}

/// Whether the open `file` is the one at `path`, not one that was removed.
fn is_at(file: &fs::File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let id = |m: fs::Metadata| (m.dev(), m.ino());
        file.metadata()
            .ok()
            .map(id)
            .is_some_and(|own| fs::metadata(path).ok().map(id) == Some(own))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        path.exists()
    }
}

/// What tells this start of the system from others; `None` where the system
/// does not say (only Linux does).
#[must_use]
pub fn boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

/// Removes the directories under `parent` that no process uses. Returns how
/// many are in use and so were kept.
///
/// # Errors
///
/// Returns an error if `parent` cannot be read.
pub fn clear_unused(parent: &Path) -> Result<usize> {
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading {}", parent.display()));
        }
    };
    let paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    let mut used = 0;
    for path in paths {
        if path.extension().is_some_and(|e| e == "lock") {
            let Ok(lock) = fs::File::open(&path) else {
                continue;
            };
            if lock.try_lock().is_err() {
                used += 1;
                continue;
            }
            // What cannot be removed now is tried again next time.
            let dir = path.with_extension("");
            if fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                let _ = fs::remove_file(&path);
            }
        } else {
            let mut lock = path.clone().into_os_string();
            lock.push(LOCK_SUFFIX);
            // Without a lock, or half removed.
            if !Path::new(&lock).exists() {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_in_use_is_not_cleared() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let parent = tmp.path().join("sets");
        let first = WorkDir::create(&parent).expect("first");
        fs::write(first.path().join("file"), "x").expect("write");
        let second = WorkDir::create(&parent).expect("second");
        assert_ne!(first.path(), second.path());
        assert_eq!(clear_unused(&parent).expect("clear"), 2);
        assert!(first.path().join("file").is_file());
        assert!(is_own(&first.path().join("file")));
        assert!(!is_own(&parent));

        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists());
        assert_eq!(clear_unused(&parent).expect("clear"), 1);
        drop(second);
        assert_eq!(fs::read_dir(&parent).expect("parent").count(), 0);
    }

    /// Not on Windows, where there is no [`boot_id`] to name one with.
    #[cfg(unix)]
    #[test]
    fn a_kept_directory_is_shared_until_nobody_uses_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let parent = tmp.path();
        assert!(WorkDir::open_kept(parent, "abc").is_none());
        let made = WorkDir::create(parent).expect("made");
        fs::write(made.path().join("file"), "x").expect("write");
        let first = made.path().to_path_buf();
        let kept = made.keep("abc");
        assert_eq!(kept.path(), parent.join("abc"));
        assert!(!first.exists());
        assert!(!is_own(kept.path()), "others use it too");
        let shared = WorkDir::open_kept(parent, "abc").expect("shared");
        drop(kept);
        assert_eq!(clear_unused(parent).expect("clear"), 1);
        assert!(shared.path().join("file").is_file());

        // Not what somebody linked there.
        #[cfg(unix)]
        {
            fs::write(parent.join("ef.lock"), "").expect("write");
            std::os::unix::fs::symlink(shared.path(), parent.join("ef"))
                .expect("link");
            assert!(WorkDir::open_kept(parent, "ef").is_none());
            fs::remove_file(parent.join("ef")).expect("remove");
            fs::remove_file(parent.join("ef.lock")).expect("remove");
        }

        // Another process was faster with the same.
        let second = WorkDir::create(parent).expect("second");
        fs::write(second.path().join("file"), "y").expect("write");
        let second = second.keep("abc");
        assert_ne!(second.path(), shared.path());
        assert!(second.path().join("file").is_file());
        drop(second);

        drop(shared);
        assert!(parent.join("abc/file").is_file());
        assert!(WorkDir::open_kept(parent, "abc").is_some());
        drop(WorkDir::create(parent).expect("another"));
        assert!(WorkDir::open_kept(parent, "abc").is_none());
        assert_eq!(fs::read_dir(parent).expect("parent").count(), 0);
    }

    #[test]
    fn what_a_killed_process_left_is_removed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Its lock file is there, but nobody has it locked.
        fs::create_dir_all(tmp.path().join("killed/db")).expect("mkdir");
        fs::write(tmp.path().join("killed.lock"), "").expect("write");
        // From before there were lock files.
        fs::create_dir_all(tmp.path().join("0123456789abcdef/db"))
            .expect("mkdir");
        let made = WorkDir::create(tmp.path()).expect("made");
        assert!(made.path().is_dir());
        drop(made);
        assert_eq!(fs::read_dir(tmp.path()).expect("parent").count(), 0);
    }
}
