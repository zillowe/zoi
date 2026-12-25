//! Writing zstd-compressed tar archives (`.zpa`, `.zsa`) without leaving a
//! broken one behind.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use tar::{Builder, EntryType, Header};
use tempfile::NamedTempFile;
use walkdir::WalkDir;
use zstd::stream::write::Encoder;

/// An archive while it is written: under a hidden name beside its final one,
/// which it only takes when complete ([`PartialArchive::commit`]). An archive
/// already there stays until then. Dropped before, the partial file is
/// removed.
pub(crate) struct PartialArchive {
    /// The archive's final path.
    output: PathBuf,
    /// The file being written.
    partial: NamedTempFile
}

impl PartialArchive {
    /// Prepares writing the archive `output`.
    ///
    /// # Errors
    ///
    /// Returns an error if `output` has no file name or its directory cannot
    /// be written to.
    pub(crate) fn create(output: &Path) -> Result<Self> {
        let name = output
            .file_name()
            .ok_or_else(|| {
                anyhow!("{} does not name a file", output.display())
            })?
            .to_string_lossy();
        // Hidden, so that the next source bundle leaves out one that a
        // killed build left in the package's directory.
        // The name cannot be guessed: someone else who can write to this
        // directory could have put a link there.
        let partial = temporary_file(parent_dir(output), &name)
            .with_context(|| format!("Could not write {}", output.display()))?;
        Ok(Self {
            output: output.to_path_buf(),
            partial
        })
    }

    /// Starts an archive in the file. End it with [`finish`].
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be opened.
    pub(crate) fn builder(&self) -> Result<Builder<Encoder<'static, File>>> {
        let file = self.partial.reopen().with_context(|| {
            format!("Could not write {}", self.partial.path().display())
        })?;
        Ok(Builder::new(Encoder::new(file, 0)?))
    }

    /// The file being written.
    pub(crate) fn path(&self) -> &Path {
        self.partial.path()
    }

    /// Gives the finished archive its final name. A detached signature of an
    /// archive it replaces is removed: it would not match this one.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be renamed.
    pub(crate) fn commit(self) -> Result<()> {
        let mut signature = self.output.clone().into_os_string();
        signature.push(".sig");
        remove_stale(Path::new(&signature))?;
        move_into_place(self.partial, &self.output)
    }
}

/// Creates a hidden file with a random name in `dir`, for what becomes the
/// file `name`. It is removed when dropped.
///
/// # Errors
///
/// Returns an error if the file cannot be created.
pub(crate) fn temporary_file(
    dir: &Path,
    name: &str
) -> std::io::Result<NamedTempFile> {
    let prefix = format!(".{name}.");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".part");
    // Like any other new file, where `tempfile` lets only the user read it.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    builder.tempfile_in(dir)
}

/// Gives the finished file `partial` the name `target`, replacing what is
/// there.
///
/// # Errors
///
/// Returns an error if the file cannot be renamed; it is removed then.
pub(crate) fn move_into_place(
    partial: NamedTempFile,
    target: &Path
) -> Result<()> {
    // Not `persist`, which cannot rename to long paths on Windows.
    let (file, path) = partial.keep()?;
    drop(file);
    if let Err(e) = fs::rename(&path, target) {
        let _ = fs::remove_file(&path);
        return Err(anyhow!("Could not write {}: {e}", target.display()));
    }
    Ok(())
}

/// Ends an archive: writes the end of the tar and of the zstd stream, and
/// returns the writer.
///
/// The last blocks are only written here, so an error (a full disk) must
/// not be lost, as it is when the encoder finishes in its destructor.
///
/// # Errors
///
/// Returns an error if the end cannot be written.
pub(crate) fn finish<W: Write>(
    builder: Builder<Encoder<'static, W>>
) -> Result<W> {
    let mut writer = builder.into_inner()?.finish()?;
    writer.flush()?;
    Ok(writer)
}

/// Adds everything in the directory `root` to an archive, the same way each
/// time: in order of name, owned by root, with fixed modes and the time
/// `mtime`. (What the package's files are installed with is in its manifest.)
///
/// # Errors
///
/// Returns an error if a file cannot be read or written, or is neither a
/// directory nor a regular file.
pub(crate) fn append_tree<W: Write>(
    builder: &mut Builder<W>,
    root: &Path,
    mtime: u64
) -> Result<()> {
    for entry in WalkDir::new(root).min_depth(1).sort_by_file_name() {
        let entry = entry?;
        let path = entry.path();
        let name = path.strip_prefix(root)?;
        let meta = fs::symlink_metadata(path)?;

        let mut header = Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("root")?;
        header.set_groupname("root")?;
        header.set_mtime(mtime);
        if meta.is_dir() {
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            builder.append_data(&mut header, name, std::io::empty())?;
        } else if meta.is_file() {
            header.set_entry_type(EntryType::Regular);
            header.set_mode(0o644);
            header.set_size(meta.len());
            builder.append_data(&mut header, name, File::open(path)?)?;
        } else {
            return Err(anyhow!(
                "{} is neither a file nor a directory",
                path.display()
            ));
        }
    }
    Ok(())
}

/// The directory of `path`: `.` for a bare file name.
pub(crate) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Removes the file (or symlink) at `path`, which belongs to an archive that
/// is being replaced. A missing one is not an error.
///
/// # Errors
///
/// Returns an error if it cannot be removed.
pub(crate) fn remove_stale(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow!(
            "Could not remove the outdated {}: {e}",
            path.display()
        )),
        _ => Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use super::*;

    /// A disk with room for `room` bytes.
    struct SmallDisk {
        /// The bytes that still fit.
        room: usize
    }

    impl Write for SmallDisk {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > self.room {
                return Err(io::Error::other("no space left"));
            }
            self.room -= data.len();
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Writes a small archive to `writer`. It fits the encoder's buffer, so
    /// all of it is written at the end.
    fn write_archive(writer: SmallDisk) -> Result<SmallDisk> {
        let mut builder = Builder::new(Encoder::new(writer, 0)?);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, "file", &b"hello"[..])?;
        finish(builder)
    }

    #[test]
    fn a_disk_full_at_the_end_is_an_error() {
        write_archive(SmallDisk { room: 1 << 20 }).expect("enough room");
        assert!(write_archive(SmallDisk { room: 4 }).is_err());
    }

    #[test]
    fn an_abandoned_archive_leaves_the_old_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let output = dir.path().join("demo.zpa");
        let signature = dir.path().join("demo.zpa.sig");
        fs::write(&output, "old").expect("old archive");
        fs::write(&signature, "old").expect("old signature");

        let partial = PartialArchive::create(&output).expect("create");
        drop(partial.builder().expect("builder"));
        drop(partial);
        assert_eq!(fs::read(&output).expect("archive"), b"old");
        assert!(signature.exists());
        assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 2);

        let partial = PartialArchive::create(&output).expect("create");
        let builder = partial.builder().expect("builder");
        finish(builder).expect("finish");
        partial.commit().expect("commit");
        assert_ne!(fs::read(&output).expect("archive"), b"old");
        assert!(!signature.exists());
        assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 1);
    }
}
