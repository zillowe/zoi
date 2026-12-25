//! Temporary directories of builds, reclaimed when a build is killed.
//!
//! A build tree can take gigabytes. Ctrl-C ends Zoi without running any
//! destructor, so an ordinary temporary directory would stay until the next
//! boot (or forever in `/var/tmp`). Each directory here has a lock file
//! beside it, locked for as long as it is used: the system releases the lock
//! however the process ends, and a later build removes the directories
//! whose lock is free.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::Result;

/// What the names of all these directories start with.
const NAME_PREFIX: &str = "zoi-";

/// A temporary directory of a build, removed when dropped, or by a later
/// build when this one is killed.
#[derive(Debug)]
pub struct ScratchDir {
    /// The directory.
    path: PathBuf,
    /// The lock file beside it, held locked. `None` when the file system
    /// has no locks: the directory is then only removed when dropped.
    lock: Option<(PathBuf, File)>
}

impl ScratchDir {
    /// Creates a directory in the system's temporary directory, whose name
    /// starts with `prefix` (which starts with `zoi-`). Directories left
    /// there by killed builds are removed first.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created.
    pub fn create(prefix: &str) -> Result<Self> {
        Self::create_in(&std::env::temp_dir(), prefix)
    }

    /// Like [`Self::create`], but called `name` itself unless something in the
    /// temporary directory already is, such as the directory of another
    /// build. Compilers write the path they are run in into their output, so
    /// builds in the same directory give the same files.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created.
    pub fn create_named(name: &str) -> Result<Self> {
        Self::create_named_in(&std::env::temp_dir(), name)
    }

    /// Creates the directory `name` in `base`, or one whose name starts with
    /// it.
    fn create_named_in(base: &Path, name: &str) -> Result<Self> {
        debug_assert!(name.starts_with(NAME_PREFIX));
        remove_abandoned_once(base);
        let path = base.join(name);
        // The lock comes first, and only if nobody has it: a build that is
        // cleaning up holds it until the directory is gone.
        if let Some((lock, file)) = lock_new(&path) {
            if make_private_dir(&path).is_ok() {
                return Ok(Self {
                    path,
                    lock: Some((lock, file))
                });
            }
            remove_lock(&lock, file);
        }
        Self::create_in(base, &format!("{name}-"))
    }

    /// Like [`Self::create`], but on disk where possible: in `$TMPDIR` when
    /// set, else in `/var/tmp` on Linux, as `/tmp` is often in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created.
    pub fn create_on_disk(prefix: &str) -> Result<Self> {
        let var_tmp = Path::new("/var/tmp");
        if cfg!(target_os = "linux")
            && std::env::var_os("TMPDIR").is_none()
            && tempfile::tempfile_in(var_tmp).is_ok()
        {
            return Self::create_in(var_tmp, prefix);
        }
        Self::create(prefix)
    }

    /// Creates a directory in `base`.
    fn create_in(base: &Path, prefix: &str) -> Result<Self> {
        debug_assert!(prefix.starts_with(NAME_PREFIX));
        remove_abandoned_once(base);
        let path = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(base)?
            .keep();
        let lock = lock_beside(&path);
        Ok(Self { path, lock })
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        remove_tree(&self.path);
        if let Some((path, file)) = self.lock.take() {
            remove_lock(&path, file);
        }
    }
}

/// The lock file of the directory `path`: `.<name>.lock` beside it.
fn lock_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    Some(path.with_file_name(format!(".{name}.lock")))
}

/// Creates and locks the lock file of the directory `path`. It is locked
/// before it takes its name, so nobody finds it unlocked meanwhile.
fn lock_beside(path: &Path) -> Option<(PathBuf, File)> {
    let lock = lock_path(path)?;
    let new = lock.with_extension("new");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&new)
        .ok()?;
    if file.try_lock().is_err() || fs::rename(&new, &lock).is_err() {
        drop(file);
        let _ = fs::remove_file(&new);
        return None;
    }
    Some((lock, file))
}

/// Creates and locks the lock file of the directory `path`, which must not
/// have one yet.
fn lock_new(path: &Path) -> Option<(PathBuf, File)> {
    let lock = lock_path(path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&lock)
        .ok()?;
    if file.try_lock().is_err() {
        remove_lock(&lock, file);
        return None;
    }
    Some((lock, file))
}

/// Creates the directory `path` for this user alone. It must not exist.
fn make_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
}

/// Removes the lock file `path`, open as `file`. It is still locked then, so
/// nobody else can take it for one that was left behind.
fn remove_lock(path: &Path, file: File) {
    if cfg!(windows) {
        // An open file cannot be removed there.
        drop(file);
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::remove_file(path);
        drop(file);
    }
}

/// Whether `file` is still what `path` names, and not a removed file.
fn is_current(path: &Path, file: &File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(named), Ok(open)) =
            (fs::symlink_metadata(path), file.metadata())
        else {
            return false;
        };
        (named.dev(), named.ino()) == (open.dev(), open.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        path.exists()
    }
}

/// Runs [`remove_abandoned`] on `base`, once per process.
fn remove_abandoned_once(base: &Path) {
    /// The directories done.
    static DONE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let mut done = DONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !done.iter().any(|path| path == base) {
        done.push(base.to_path_buf());
        remove_abandoned(base);
    }
}

/// Removes the directories in `base` that killed builds of this user left
/// behind: those whose lock file is not locked. Errors are ignored: this is
/// cleanup.
fn remove_abandoned(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(dir_name) = name
            .to_str()
            .and_then(|name| name.strip_prefix('.'))
            .and_then(|name| name.strip_suffix(".lock"))
            .filter(|name| name.starts_with(NAME_PREFIX))
        else {
            continue;
        };
        let lock = entry.path();
        // The temporary directory is shared: root must not follow links or
        // remove what others made.
        if !is_mine(&lock, false) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock)
        else {
            continue;
        };
        // Its owner may have ended, and another build taken the name, since
        // the file was opened.
        if file.try_lock().is_err() || !is_current(&lock, &file) {
            continue;
        }
        let dir = base.join(dir_name);
        if is_mine(&dir, true) {
            remove_tree(&dir);
        }
        // One that could not be removed is tried again next time.
        if fs::symlink_metadata(&dir).is_err() {
            remove_lock(&lock, file);
        }
    }
}

/// Whether `path` is a directory (`dir`) or regular file of this user, not
/// a symlink.
fn is_mine(path: &Path, dir: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() {
            return false;
        }
    }
    if dir { meta.is_dir() } else { meta.is_file() }
}

/// Removes `path` and everything in it. Builds leave read-only directories
/// behind (Go's module cache), which cannot be emptied before they are made
/// writable.
fn remove_tree(path: &Path) {
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    #[cfg(unix)]
    for entry in walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_dir())
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::symlink_metadata(entry.path()) {
            let mode = meta.permissions().mode();
            let _ = fs::set_permissions(
                entry.path(),
                fs::Permissions::from_mode(mode | 0o700)
            );
        }
    }
    let _ = fs::remove_dir_all(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_directories_of_ended_builds_are_reclaimed() {
        let base = tempfile::tempdir().expect("temp dir");
        let used = ScratchDir::create_in(base.path(), "zoi-build-used-")
            .expect("scratch dir");
        assert!(used.lock.is_some(), "the lock file must be held");

        // What a killed build leaves: the directory and an unlocked file.
        let left = base.path().join("zoi-build-left-1");
        fs::create_dir_all(left.join("tree")).expect("left directory");
        let left_lock = lock_path(&left).expect("lock path");
        fs::write(&left_lock, "").expect("lock file");
        // Not made by this module.
        let other = base.path().join("zoi-other");
        fs::create_dir(&other).expect("other directory");

        remove_abandoned(base.path());
        assert!(!left.exists());
        assert!(!left_lock.exists());
        assert!(used.path().exists());
        assert!(other.exists());

        let path = used.path().to_path_buf();
        drop(used);
        assert!(!path.exists());
        assert_eq!(fs::read_dir(base.path()).expect("list").count(), 1);
    }

    #[test]
    fn a_name_is_used_again_once_it_is_free() {
        let base = tempfile::tempdir().expect("temp dir");
        let create = || {
            ScratchDir::create_named_in(base.path(), "zoi-build-demo")
                .expect("scratch dir")
        };
        let first = create();
        assert_eq!(first.path(), base.path().join("zoi-build-demo"));
        // Taken: a second build gets a directory of its own.
        let second = create();
        assert_ne!(second.path(), first.path());
        remove_abandoned(base.path());
        assert!(first.path().exists() && second.path().exists());

        drop(first);
        let third = create();
        assert_eq!(third.path(), base.path().join("zoi-build-demo"));
        drop(second);
        assert!(third.path().exists());
        drop(third);
        assert_eq!(fs::read_dir(base.path()).expect("list").count(), 0);

        // Something else has the name: it is left alone.
        fs::write(base.path().join("zoi-build-demo"), "x").expect("file");
        let other = create();
        assert_ne!(other.path(), base.path().join("zoi-build-demo"));
        drop(other);
        assert_eq!(fs::read_dir(base.path()).expect("list").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directories_are_removed() {
        use std::os::unix::fs::PermissionsExt;

        let base = tempfile::tempdir().expect("temp dir");
        let scratch = ScratchDir::create_in(base.path(), "zoi-build-ro-")
            .expect("scratch dir");
        let cache = scratch.path().join("mod");
        fs::create_dir(&cache).expect("cache");
        fs::write(cache.join("file"), "x").expect("file");
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o555))
            .expect("chmod");
        let path = scratch.path().to_path_buf();
        drop(scratch);
        assert!(!path.exists());
    }
}
