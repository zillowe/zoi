//! Image files: what they say of themselves, and their checksums.

use std::fs::File;
use std::io::{Read, Seek as _, SeekFrom};
use std::path::Path;

use sha2::{Digest as _, Sha256, Sha512};

use crate::Error;
use crate::job::{Job, Step};

/// How much of a file is read at once.
const PIECE: usize = 1024 * 1024;

/// What the first bytes of a file tell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Looks {
    /// The volume label of an ISO, `None` when it is no ISO.
    pub label: Option<String>,
    /// Whether it starts like a disk, which a computer needs to start from a
    /// USB drive. Most Linux ISOs do.
    pub disk: bool
}

/// Looks at the start of `file`.
///
/// # Errors
///
/// Returns an error if the file cannot be read.
pub fn look(path: &Path) -> Result<Looks, Error> {
    /// Where an ISO describes itself: sector 16 of 2048 bytes.
    const DESCRIPTOR: u64 = 16 * 2048;
    let read = || -> std::io::Result<Looks> {
        let mut file = File::open(path)?;
        let mut sector = Vec::new();
        (&mut file).take(512).read_to_end(&mut sector)?;
        let disk = sector.get(510..512) == Some(&[0x55, 0xaa]);
        file.seek(SeekFrom::Start(DESCRIPTOR))?;
        let mut descriptor = Vec::new();
        file.take(2048).read_to_end(&mut descriptor)?;
        let label = (descriptor.get(..6) == Some(b"\x01CD001"))
            .then(|| descriptor.get(40..72))
            .flatten()
            .map(|label| {
                String::from_utf8_lossy(label)
                    .trim_matches(['\0', ' '])
                    .to_string()
            });
        Ok(Looks { label, disk })
    };
    read().map_err(|e| Error::file(path, &e))
}

/// The checksums of a file, in lower-case hexadecimal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    /// SHA-512.
    pub sha512: String,
    /// SHA-256.
    pub sha256: String,
    /// The file's size in bytes.
    pub size: u64
}

/// The checksums of the file at `path`, as a [`Step::Checking`] of `job`.
///
/// # Errors
///
/// Returns an error if the file cannot be read, and [`Error::Cancelled`] if
/// the job was stopped.
pub fn digests(path: &Path, job: &Job) -> Result<Digests, Error> {
    let mut long = Sha512::new();
    let mut short = Sha256::new();
    let size = read_all(path, job, |piece| {
        long.update(piece);
        short.update(piece);
    })?;
    Ok(Digests {
        sha512: hex::encode(long.finalize()),
        sha256: hex::encode(short.finalize()),
        size
    })
}

/// Whether the file at `path` has the SHA-512 checksum `sha512`, as a
/// [`Step::Checking`] of `job`.
///
/// # Errors
///
/// As [`digests`].
pub(crate) fn has_sha512(
    path: &Path,
    sha512: &str,
    job: &Job
) -> Result<bool, Error> {
    let mut hash = Sha512::new();
    read_all(path, job, |piece| hash.update(piece))?;
    Ok(hex::encode(hash.finalize()).eq_ignore_ascii_case(sha512))
}

/// Gives the file at `path` to `each` piece by piece, and returns its size.
fn read_all(
    path: &Path,
    job: &Job,
    mut each: impl FnMut(&[u8])
) -> Result<u64, Error> {
    let wrong = |e: std::io::Error| Error::file(path, &e);
    let mut file = File::open(path).map_err(wrong)?;
    job.begin(Step::Checking, file.metadata().map_err(wrong)?.len());
    let mut buffer = vec![0; PIECE];
    let mut done = 0;
    loop {
        if job.is_stopped() {
            return Err(Error::Cancelled);
        }
        let read = match file.read(&mut buffer) {
            Ok(0) => return Ok(done),
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(wrong(e))
        };
        each(buffer.get(..read).unwrap_or_default());
        done += read as u64;
        job.done(done);
    }
}
