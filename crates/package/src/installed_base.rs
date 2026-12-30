//! What a delta is applied to: the archive of an earlier build, or that
//! build as it is installed.
//!
//! Installing a build keeps its *record*: its archive without the objects
//! (the manifest, its signature and the package definition), as the same kind
//! of file. The objects are the installed files themselves. They can be
//! changed since, so nothing is taken from one that does not have the digest
//! the manifest names it by.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use rayon::prelude::*;
use zoi_core::types::PooledZpaManifest;

use crate::delta::{ZpaContents, is_pool_entry, read_parts};

/// An installed build with a record, in the place of its archive.
#[derive(Debug)]
pub struct Installed {
    /// Its record.
    record: PathBuf,
    /// For each object, by digest, the files that may have its contents.
    objects: BTreeMap<String, Vec<PathBuf>>
}

impl Installed {
    /// The build with the `record`, whose object with a digest may be in the
    /// files that `files` has for it. They are not read yet: only whether
    /// there is one for each object that can be read and has the right size.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be read, or naming a file that
    /// is gone or was changed.
    pub fn open(
        record: PathBuf,
        mut files: BTreeMap<String, Vec<PathBuf>>
    ) -> Result<Self> {
        let manifest: PooledZpaManifest = read_parts(&record, false)?.manifest;
        let mut objects = BTreeMap::new();
        for (digest, object) in &manifest.pool {
            let places = files.remove(digest).unwrap_or_default();
            let first = places.first().cloned();
            let fitting: Vec<PathBuf> = places
                .into_iter()
                .filter(|path| {
                    open_file(path).is_ok_and(|(_, size)| size == object.size)
                })
                .collect();
            if fitting.is_empty() {
                return Err(first.map_or_else(
                    || anyhow!("not all of the package is installed"),
                    |path| changed(&path)
                ));
            }
            objects.insert(digest.clone(), fitting);
        }
        Ok(Self { record, objects })
    }

    /// Reads all of its files, and keeps for each object one that has its
    /// digest.
    ///
    /// # Errors
    ///
    /// Returns an error naming a file that was changed.
    pub fn verify(&mut self) -> Result<()> {
        self.objects
            .par_iter_mut()
            .try_for_each(|(digest, places)| {
                let right = places
                    .iter()
                    .find(|path| has_digest(path, digest))
                    .cloned();
                let Some(right) = right else {
                    return Err(places.first().map_or_else(
                        || anyhow!("a file is gone"),
                        |p| changed(p)
                    ));
                };
                *places = vec![right];
                Ok(())
            })
    }

    /// The file with the contents of the object `digest`.
    fn place(&self, digest: &str) -> Option<&Path> {
        self.objects.get(digest)?.first().map(PathBuf::as_path)
    }
}

/// The error for an installed file that is not as the package has it.
fn changed(path: &Path) -> anyhow::Error {
    anyhow!("{} was changed", path.display())
}

/// Opens `path` if it is a file and no link, and tells its size. Nothing else
/// is waited for, such as a pipe in its place.
///
/// # Errors
///
/// Returns an error if it is not a file or cannot be read.
fn open_file(path: &Path) -> std::io::Result<(File, u64)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    Ok((file, metadata.len()))
}

/// Whether the file at `path` has the digest `digest`.
fn has_digest(path: &Path, digest: &str) -> bool {
    let Some((algorithm, expected)) = zoi_core::hash::parse_digest(digest)
    else {
        return false;
    };
    open_file(path)
        .ok()
        .and_then(|(mut file, _)| {
            zoi_core::hash::calculate_reader_hash(&mut file, algorithm).ok()
        })
        .is_some_and(|(_, found)| found.eq_ignore_ascii_case(expected))
}

/// What a delta is applied to.
#[derive(Debug, Clone, Copy)]
pub enum Base<'a> {
    /// An archive.
    Archive(&'a Path),
    /// An installed build.
    Installed(&'a Installed)
}

impl Base<'_> {
    /// Everything but the objects.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read.
    pub(crate) fn contents(self) -> Result<ZpaContents> {
        match self {
            Self::Archive(path) => read_parts(path, false),
            Self::Installed(build) => read_parts(&build.record, false)
        }
    }

    /// Where the object `digest` is, once those needed of an archive were
    /// unpacked to `unpacked`.
    pub(crate) fn object(self, digest: &str, unpacked: &Path) -> PathBuf {
        match self {
            Self::Archive(_) => None,
            Self::Installed(build) => build.place(digest)
        }
        .map_or_else(|| unpacked.join(digest), Path::to_path_buf)
    }

    /// Reads the object `digest`, which was unpacked to `unpacked` if this is
    /// an archive.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read, or an installed file was
    /// changed.
    pub(crate) fn read(self, digest: &str, unpacked: &Path) -> Result<Vec<u8>> {
        let path = self.object(digest, unpacked);
        let Self::Installed(_) = self else {
            return std::fs::read(path).with_context(|| {
                format!("Base archive lacks required object {digest}")
            });
        };
        let (mut file, size) = open_file(&path).map_err(|_| changed(&path))?;
        let mut content =
            Vec::with_capacity(usize::try_from(size).unwrap_or_default());
        file.read_to_end(&mut content)?;
        if !zoi_core::hash::bytes_match_digest(&content, digest) {
            return Err(changed(&path));
        }
        Ok(content)
    }
}

/// Writes the record of a build while its archive is read.
pub struct RecordWriter<W: Write> {
    /// The record.
    archive: tar::Builder<zstd::Encoder<'static, W>>
}

impl<W: Write> RecordWriter<W> {
    /// Begins one that is written to `output`.
    ///
    /// # Errors
    ///
    /// Returns an error if the compression cannot be set up.
    pub fn new(output: W) -> Result<Self> {
        let encoder = zstd::Encoder::new(output, 0)?;
        Ok(Self {
            archive: tar::Builder::new(encoder)
        })
    }

    /// Adds `entry` of the archive, unless it is an object.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read or written.
    pub fn add<R: std::io::Read>(
        &mut self,
        entry: &mut tar::Entry<'_, R>
    ) -> Result<()> {
        let path = entry.path()?.into_owned();
        if is_pool_entry(&path) {
            return Ok(());
        }
        let mut header = entry.header().clone();
        self.archive.append_data(&mut header, path, entry)?;
        Ok(())
    }

    /// Finishes it.
    ///
    /// # Errors
    ///
    /// Returns an error if the rest cannot be written.
    pub fn finish(self) -> Result<()> {
        self.archive.into_inner()?.finish()?.flush()?;
        Ok(())
    }
}
