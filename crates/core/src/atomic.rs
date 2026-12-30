//! Replacing files in one step.
//!
//! A file written in place is empty or half-written for a moment, and stays
//! so when the power goes at that moment. These functions write a private
//! temporary file next to it and rename that over it: a reader, or the
//! system after a crash, sees the old content or the new one.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// The most links followed to a file, as the kernel limits it.
const MAX_LINKS: usize = 40;

/// Renames the file `path`, in a format Zoi no longer reads, to
/// `<name>.old` (`<name>.old.2` and so on when there is one), and returns the
/// new path. `None` when it is not there (any more).
///
/// # Errors
///
/// Returns an error if it cannot be renamed.
pub fn set_aside(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    let mut target = PathBuf::from(&name);
    let mut number = 1_u32;
    while target.symlink_metadata().is_ok() {
        number += 1;
        let mut numbered = name.clone();
        numbered.push(format!(".{number}"));
        target = PathBuf::from(numbered);
    }
    match fs::rename(path, &target) {
        Ok(()) => Ok(Some(target)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e)
    }
}

/// How many files wait at most for [`start_writing`]: each is kept open.
#[cfg(target_os = "linux")]
const MOST_TO_WRITE: usize = 64;

/// Has the kernel begin to write what `file` has so far to the disk, without
/// waiting for it. Else it keeps that in memory for up to half a minute, and
/// [`sync_filesystems`] at the end of an install has to wait for all of it.
///
/// Another thread asks for it: while the disk has enough to do, the kernel
/// makes whoever asks wait. When many files are to be written already,
/// nothing is done. Nor where the kernel cannot.
pub fn start_writing(file: &fs::File) {
    #[cfg(target_os = "linux")]
    {
        use std::sync::LazyLock;
        use std::sync::mpsc::{SyncSender, sync_channel};

        use nix::fcntl::{PosixFadviseAdvice, posix_fadvise};

        static WRITER: LazyLock<Option<SyncSender<fs::File>>> =
            LazyLock::new(|| {
                let (sender, files) = sync_channel::<fs::File>(MOST_TO_WRITE);
                std::thread::Builder::new()
                    .name("write-out".to_string())
                    .spawn(move || {
                        for file in files {
                            // What is not on the disk yet cannot be dropped
                            // from memory, so all this does is to start
                            // writing it.
                            let _ = posix_fadvise(
                                &file,
                                0,
                                0,
                                PosixFadviseAdvice::POSIX_FADV_DONTNEED
                            );
                        }
                    })
                    .ok()?;
                Some(sender)
            });
        if let Some(writer) = &*WRITER
            && let Ok(file) = file.try_clone()
        {
            let _ = writer.try_send(file);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

/// Waits until everything written to the filesystems `paths` are on is on the
/// disk. Paths that are not there are left out. Does nothing on Windows.
pub fn sync_filesystems(paths: &[PathBuf]) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;
        let mut synced = std::collections::HashSet::new();
        for path in paths {
            let Ok(dir) = fs::File::open(path) else {
                continue;
            };
            if dir.metadata().is_ok_and(|meta| synced.insert(meta.dev())) {
                let _ = nix::unistd::syncfs(&dir);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    if !paths.is_empty() {
        nix::unistd::sync();
    }
    #[cfg(not(unix))]
    let _ = paths;
}

/// Waits until the rename that put the file or directory at `path` there is on
/// the disk. Its content has to be there already.
///
/// The directory alone is not enough everywhere: on FAT, as `/boot` often is,
/// the file itself has to be synced again. Until then a power loss can bring
/// its old name back, or leave it empty. Not every filesystem can sync a
/// directory, and the content is complete either way, so failures are not
/// reported.
pub fn sync_renamed(path: &Path) {
    let Some(dir) = path.parent() else {
        return;
    };
    if !keeps_names_in_directories(dir) {
        sync_directory(path);
    }
    sync_directory(dir);
}

/// Waits until the names in the directory `dir` are on the disk (see
/// [`sync_renamed`]).
pub fn sync_directory(dir: &Path) {
    #[cfg(unix)]
    let _ = fs::File::open(dir).and_then(|dir| dir.sync_all());
    #[cfg(not(unix))]
    let _ = dir;
}

/// Whether a file that was renamed into `dir` is there after a power loss once
/// `dir` is synced: so on ext4, Btrfs, XFS and F2FS. Of others it is not
/// known.
fn keeps_names_in_directories(dir: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use nix::sys::statfs::{
            BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, F2FS_SUPER_MAGIC, FsType,
            statfs
        };
        // `nix` does not name it for musl.
        const XFS_SUPER_MAGIC: FsType = FsType(0x5846_5342);
        statfs(dir).is_ok_and(|stat| {
            [
                BTRFS_SUPER_MAGIC,
                EXT4_SUPER_MAGIC,
                F2FS_SUPER_MAGIC,
                XFS_SUPER_MAGIC
            ]
            .contains(&stat.filesystem_type())
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        false
    }
}

/// Where writing to `path` ends up: links are followed, also to a file that
/// is not there yet.
///
/// Inside the sysroot, links are read as the system installed there reads
/// them: `/etc/x` in it is not the `/etc/x` of the running system.
pub(crate) fn follow(path: &Path) -> PathBuf {
    if let Some(root) = crate::sysroot::get_sysroot()
        && let Ok(inside) = path.strip_prefix(&root)
    {
        return follow_in(&root, inside).unwrap_or_else(|| path.to_path_buf());
    }
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    let mut target = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(next) = fs::read_link(&target) else {
            return target;
        };
        target = target.parent().unwrap_or(Path::new("")).join(next);
    }
    path.to_path_buf()
}

/// Where `path`, relative to `root`, leads when `root` is the root
/// directory. `None` when links lead in a circle.
fn follow_in(root: &Path, path: &Path) -> Option<PathBuf> {
    let parts = |path: &Path| {
        path.components()
            .rev()
            .filter_map(|part| match part {
                Component::Normal(_) | Component::ParentDir => {
                    Some(part.as_os_str().to_owned())
                }
                _ => None
            })
            .collect::<Vec<_>>()
    };
    let mut current = root.to_path_buf();
    // The next one is at the end.
    let mut left = parts(path);
    let mut links = 0;
    while let Some(part) = left.pop() {
        if part == ".." {
            if current != root {
                current.pop();
            }
            continue;
        }
        let next = current.join(&part);
        let Ok(target) = fs::read_link(&next) else {
            current = next;
            continue;
        };
        links += 1;
        if links > MAX_LINKS {
            return None;
        }
        if target.has_root() {
            current = root.to_path_buf();
        }
        left.extend(parts(&target));
    }
    Some(current)
}

/// Writes `data` to `path`, whole or not at all. A symlink stays one: what
/// it leads to is written, inside the sysroot when `path` is in it. See
/// [`replace`] for the rest.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write(path: &Path, data: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    replace(&follow(path), data, mode)
}

/// Writes `data` to `path`, whole or not at all, replacing a symlink there
/// instead of following it. Missing directories are created.
///
/// The permissions and owner of a file that is there are kept; a new one
/// gets `mode`. It has the label of `SELinux`'s policy from the start.
///
/// A file that cannot be replaced is written in place: one mounted on its
/// own (a container's `/etc/resolv.conf`, also in a read-only `/etc`), or one
/// this user may change in a directory they may not, or whose owner they may
/// not set.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn replace(path: &Path, data: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    replace_as(path, data.as_ref(), mode, true)
}

/// [`replace`] for what is of no use after a restart. It is not waited for
/// until it is on the disk: a power loss can leave the file empty.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn replace_until_restart(
    path: &Path,
    data: impl AsRef<[u8]>,
    mode: u32
) -> Result<()> {
    replace_as(path, data.as_ref(), mode, false)
}

/// [`replace`], waiting for the disk if `is_lasting`.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
fn replace_as(
    path: &Path,
    data: &[u8],
    mode: u32,
    is_lasting: bool
) -> Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from(".")
    };
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    let existing = fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_file);
    swap(path, &dir, data, mode, existing.as_ref(), is_lasting)
        .or_else(|error| {
            if existing.is_some()
                && matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied
                        | io::ErrorKind::ReadOnlyFilesystem
                        | io::ErrorKind::ResourceBusy
                )
            {
                fs::write(path, data)
            } else {
                Err(error)
            }
        })
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Writes `data` to a temporary file in `dir` and renames it to `path`,
/// with the permissions and owner of `existing`, else `mode`. Waits for the
/// disk if `is_lasting`.
fn swap(
    path: &Path,
    dir: &Path,
    data: &[u8],
    mode: u32,
    existing: Option<&fs::Metadata>,
    is_lasting: bool
) -> io::Result<()> {
    // Created readable by its owner only: it may hold passwords.
    let mut temp = tempfile::Builder::new()
        .prefix(".zoi-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    temp.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let mut permissions = fs::Permissions::from_mode(mode);
        if let Some(existing) = existing {
            let new = temp.as_file().metadata()?;
            if (new.uid(), new.gid()) != (existing.uid(), existing.gid()) {
                std::os::unix::fs::fchown(
                    temp.as_file(),
                    Some(existing.uid()),
                    Some(existing.gid())
                )?;
            }
            permissions = existing.permissions();
        }
        temp.as_file().set_permissions(permissions)?;
    }
    #[cfg(not(unix))]
    let _ = (mode, existing);
    crate::selinux::label_as(temp.path(), path);
    if is_lasting {
        temp.as_file().sync_all()?;
    }
    persist(temp.into_temp_path(), path)?;
    if is_lasting {
        sync_renamed(path);
    }
    Ok(())
}

/// Renames the temporary file `temp` to `path`, replacing a file there.
///
/// # Errors
///
/// Returns an error if it cannot be renamed; it is removed then.
pub fn persist(temp: tempfile::TempPath, path: &Path) -> io::Result<()> {
    match temp.persist(path) {
        Ok(()) => Ok(()),
        // Windows takes a path of more than 260 characters only in a form
        // `tempfile` does not use, and `fs::rename` does.
        Err(failed) if cfg!(windows) => fs::rename(&failed.path, path),
        Err(failed) => Err(failed.error)
    }
}

/// Replacing files on a Unix filesystem.
#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

    use super::*;

    /// The permission bits of the file at `path`.
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("stat").permissions().mode() & 0o777
    }

    #[test]
    fn a_new_file_gets_the_mode_and_its_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a/b/shadow");
        replace(&path, "x", 0o640).expect("write");
        assert_eq!(fs::read_to_string(&path).expect("read"), "x");
        assert_eq!(mode(&path), 0o640);
    }

    #[test]
    fn a_file_of_use_until_a_restart_is_replaced_whole_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a/holder");
        for text in ["longer", "new"] {
            replace_until_restart(&path, text, 0o644).expect("write");
            assert_eq!(fs::read_to_string(&path).expect("read"), text);
        }
        assert_eq!(mode(&path), 0o644);
        let entries = fs::read_dir(dir.path().join("a")).expect("dir");
        assert_eq!(entries.count(), 1, "nothing else is left");
    }

    #[test]
    fn a_file_keeps_its_mode_and_is_replaced_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("passwd");
        fs::write(&path, "old").expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o604))
            .expect("chmod");
        let before = fs::metadata(&path).expect("stat");
        let mut reader = fs::File::open(&path).expect("open");
        write(&path, "new", 0o600).expect("write");
        assert_eq!(mode(&path), 0o604);
        let after = fs::metadata(&path).expect("stat");
        assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
        // Who had it open still reads the old file, not a mix.
        let mut seen = String::new();
        io::Read::read_to_string(&mut reader, &mut seen).expect("read");
        assert_eq!(seen, "old");
        assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 1);
    }

    #[test]
    fn a_link_to_a_file_that_is_not_there_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let link = dir.path().join("link");
        symlink("sub/file", &link).expect("link");
        write(&link, "new", 0o644).expect("write");
        assert!(link.is_symlink());
        let file = dir.path().join("sub/file");
        assert_eq!(fs::read_to_string(file).expect("read"), "new");
    }

    #[test]
    fn links_in_a_root_stay_in_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("etc")).expect("mkdir");
        fs::create_dir_all(root.join("usr/lib")).expect("mkdir");
        for (target, link) in [
            ("/usr/lib/real", "etc/absolute"),
            ("../../../../usr/lib/real", "etc/relative"),
            ("/etc/missing", "etc/dangling"),
            ("/usr/lib", "lib"),
            ("circle", "etc/circle")
        ] {
            symlink(target, root.join(link)).expect("link");
        }
        let follow = |path: &str| follow_in(root, Path::new(path));
        let real = Some(root.join("usr/lib/real"));
        assert_eq!(follow("etc/absolute"), real);
        assert_eq!(follow("etc/relative"), real);
        assert_eq!(follow("lib/real"), real);
        assert_eq!(follow("etc/dangling"), Some(root.join("etc/missing")));
        assert_eq!(follow("etc/plain"), Some(root.join("etc/plain")));
        assert_eq!(follow("etc/circle"), None);
    }

    #[test]
    fn a_link_is_followed_or_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        fs::write(&real, "old").expect("write");
        symlink(&real, &link).expect("link");
        write(&link, "followed", 0o644).expect("write");
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&real).expect("read"), "followed");
        replace(&link, "replaced", 0o644).expect("write");
        assert!(!link.is_symlink());
        assert_eq!(fs::read_to_string(&link).expect("read"), "replaced");
        assert_eq!(fs::read_to_string(&real).expect("read"), "followed");
    }
}
