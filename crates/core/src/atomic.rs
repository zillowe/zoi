//! Replacing files in one step.
//!
//! A file written in place is empty or half-written for a moment, and stays
//! so when the power goes at that moment. These functions write a private
//! temporary file next to it and rename that over it: a reader, or the
//! system after a crash, sees the old content or the new one.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Writes `data` to `path`, whole or not at all. A symlink stays one: what
/// it leads to is written. See [`replace`] for the rest.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write(path: &Path, data: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    replace(&target, data, mode)
}

/// Writes `data` to `path`, whole or not at all, replacing a symlink there
/// instead of following it. Missing directories are created.
///
/// The permissions and owner of a file that is there are kept; a new one
/// gets `mode`. It has the label of `SELinux`'s policy from the start.
///
/// A file that cannot be replaced is written in place: one mounted on its
/// own (a container's `/etc/resolv.conf`), or one this user may change in a
/// directory they may not, or whose owner they may not set.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn replace(path: &Path, data: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    let data = data.as_ref();
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from(".")
    };
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    let existing = fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_file);
    swap(path, &dir, data, mode, existing.as_ref())
        .or_else(|error| {
            if existing.is_some()
                && matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied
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
/// with the permissions and owner of `existing`, else `mode`.
fn swap(
    path: &Path,
    dir: &Path,
    data: &[u8],
    mode: u32,
    existing: Option<&fs::Metadata>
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
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    // The rename itself is safe once the directory is on the disk. Not
    // every filesystem can do that, and the file is complete either way.
    #[cfg(unix)]
    let _ = fs::File::open(dir).and_then(|dir| dir.sync_all());
    Ok(())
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
