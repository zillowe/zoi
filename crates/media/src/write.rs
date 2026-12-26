//! Writing an image to a drive, and making a written drive normal again.
//!
//! The order is what makes it safe:
//!
//! 1. The drive is looked up again: it must be the one that was confirmed, and
//!    one that may be written.
//! 2. It is opened for nobody else, and what is open is compared with what was
//!    confirmed once more, before the first byte is written.
//! 3. Its first and last MiB are cleared, then the image is written without its
//!    first MiB.
//! 4. The checksum of the bytes that were written must be the signed one. Only
//!    then the first MiB follows.
//! 5. Everything is read back and compared.
//!
//! So a drive starts a computer only once the whole image is on it, and it is
//! the right one.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha512};

use crate::drive::{
    self, Drive, DriveError, Drives, Identity, OpenDrive, Refusal
};
use crate::job::{Job, Step};

/// What is cleared at both ends of a drive, and written last.
pub const HEAD: u64 = 1024 * 1024;

/// How much is written at once.
pub const BLOCK: usize = 4 * 1024 * 1024;

/// What offsets, lengths and buffers are multiples of.
pub const ALIGN: usize = 4096;

/// How many blocks wait between reading and writing.
const WAITING: usize = 3;

/// Why a drive was not written, or not well.
#[derive(
    Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize,
)]
pub enum WriteError {
    /// The user stopped it. The drive is empty if it had begun.
    #[error("it was stopped")]
    Cancelled,
    /// The drive is not the one that was confirmed. Nothing was written.
    #[error("the drive changed")]
    Changed,
    /// The drive may not be written. Nothing was written.
    #[error("the drive may not be written: {0:?}")]
    Refused(Refusal),
    /// The image is larger than the drive. Nothing was written.
    #[error("the drive has {drive} bytes, and the image needs {image}")]
    TooSmall {
        /// The drive's size.
        drive: u64,
        /// The image's size.
        image: u64
    },
    /// The image cannot be read.
    #[error("the image cannot be read: {0}")]
    Image(String),
    /// The image is not the one that was checked. The drive is empty.
    #[error("the image changed after it was checked")]
    ImageChanged,
    /// The drive has something else on it than what was written.
    #[error("the drive did not keep what was written")]
    ReadBack,
    /// Something is wrong with the drive.
    #[error("{0}")]
    Drive(DriveError)
}

impl From<DriveError> for WriteError {
    fn from(error: DriveError) -> Self {
        Self::Drive(error)
    }
}

/// What to write.
#[derive(Debug, Clone, Copy)]
pub struct Order<'a> {
    /// The image.
    pub image: &'a Path,
    /// Its SHA-512 checksum: the signed one, or for the user's own file the
    /// one it had when it was looked at.
    pub sha512: &'a str,
    /// The drive that was confirmed.
    pub drive: &'a Identity
}

/// Memory whose address is a multiple of [`ALIGN`].
struct Buffer {
    /// The memory, with some to spare.
    memory: Vec<u8>,
    /// Where the aligned part starts.
    start: usize,
    /// How long it is.
    len: usize
}

impl Buffer {
    /// `len` zeros.
    fn new(len: usize) -> Self {
        let memory = vec![0; len + ALIGN];
        // Never more than ALIGN: a byte can be at any address.
        let start = memory.as_ptr().align_offset(ALIGN).min(ALIGN);
        Self { memory, start, len }
    }

    /// The bytes.
    fn bytes(&self) -> &[u8] {
        self.memory
            .get(self.start..self.start + self.len)
            .unwrap_or_default()
    }

    /// The bytes, to be changed.
    fn bytes_mut(&mut self) -> &mut [u8] {
        self.memory
            .get_mut(self.start..self.start + self.len)
            .unwrap_or_default()
    }
}

/// `size` rounded up to whole [`ALIGN`]s, which is what is written.
#[must_use]
pub fn padded(size: u64) -> u64 {
    size.next_multiple_of(ALIGN as u64)
}

/// How large a drive must be for an image of `size` bytes.
#[must_use]
pub fn needed(size: u64) -> u64 {
    padded(size).max(2 * HEAD)
}

/// The drive `wanted` as it is now, if it is still the same and may be
/// written.
pub(crate) fn confirmed(
    drives: &dyn Drives,
    wanted: &Identity,
    image: Option<&Path>
) -> Result<Drive, WriteError> {
    let drive = drives
        .list(image)?
        .into_iter()
        .find(|drive| drive.identity == *wanted)
        .ok_or(WriteError::Changed)?;
    match drive::refusal(&drive) {
        Some(refusal) => Err(WriteError::Refused(refusal)),
        None => Ok(drive)
    }
}

/// Opens the drive `wanted`, and makes sure that what is open is that drive.
fn open(
    drives: &dyn Drives,
    wanted: &Identity
) -> Result<Box<dyn OpenDrive>, WriteError> {
    let mut open = drives.open_for_writing(wanted)?;
    if open.identity()? != *wanted {
        return Err(WriteError::Changed);
    }
    Ok(open)
}

/// The error of the drive `wanted`: that it is gone, if it is.
fn failed(
    drives: &dyn Drives,
    wanted: &Identity,
    error: std::io::Error
) -> WriteError {
    let error = DriveError::from(error);
    if matches!(error, DriveError::Failed(_))
        && drives
            .list(None)
            .is_ok_and(|all| all.iter().all(|drive| drive.identity != *wanted))
    {
        return WriteError::Drive(DriveError::Gone);
    }
    WriteError::Drive(error)
}

/// Clears the first and the last MiB of `drive`: its partition tables, of
/// which GPT has a second one at the end.
fn wipe(drive: &mut dyn OpenDrive, size: u64) -> std::io::Result<()> {
    let zeros = Buffer::new(usize::try_from(HEAD).unwrap_or(ALIGN));
    drive.write_at(0, zeros.bytes())?;
    // The whole blocks before the end, then what is left after them.
    let end = size - size % ALIGN as u64;
    drive.write_at(end.saturating_sub(HEAD), zeros.bytes())?;
    let rest = usize::try_from(size - end).unwrap_or(0);
    if rest > 0 {
        drive.write_at(end, zeros.bytes().get(..rest).unwrap_or_default())?;
    }
    drive.flush()
}

/// Fills `buffer` from `file`; less only at its end.
fn fill(file: &mut File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buffer.get_mut(filled..)
        && !rest.is_empty()
    {
        match file.read(rest) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e)
        }
    }
    Ok(filled)
}

/// A block of the image on its way to the drive: the buffer, and how much of
/// it is the image's. The rest is zeros.
type Piece = (Buffer, usize);

/// What the reading side found: the image's first part, and the checksum of
/// all it read.
struct Source {
    /// The first [`HEAD`] bytes, padded.
    head: Buffer,
    /// The SHA-512 checksum.
    sha512: String
}

/// Reads `file`, whose size is `size`, and hands on everything after its
/// first part. Stops when nobody takes it any more.
fn read_image(
    mut file: File,
    size: u64,
    out: &SyncSender<Piece>,
    empty: &Receiver<Buffer>
) -> Result<Source, WriteError> {
    let broken = |e: std::io::Error| WriteError::Image(e.to_string());
    let mut hash = Sha512::new();
    let head_len = usize::try_from(padded(size).min(HEAD)).unwrap_or(ALIGN);
    let mut head = Buffer::new(head_len);
    let mut total = 0;
    let read = fill(&mut file, head.bytes_mut()).map_err(broken)?;
    hash.update(head.bytes().get(..read).unwrap_or_default());
    total += read as u64;
    while total < size {
        let Ok(mut buffer) = empty.recv() else {
            break;
        };
        let bytes = buffer.bytes_mut();
        let read = fill(&mut file, bytes).map_err(broken)?;
        if read == 0 {
            // It became shorter.
            return Err(WriteError::ImageChanged);
        }
        if let Some(rest) = bytes.get_mut(read..) {
            rest.fill(0);
        }
        hash.update(bytes.get(..read).unwrap_or_default());
        total += read as u64;
        if out.send((buffer, read)).is_err() {
            break;
        }
    }
    Ok(Source {
        head,
        sha512: hex::encode(hash.finalize())
    })
}

/// Writes the image of `order` to its drive, checks it and ejects the drive.
///
/// `Ok` means that the drive has the whole image, read back from it.
///
/// # Errors
///
/// Says why not. Whatever happened after the drive was opened, it does not
/// start a computer then.
pub fn flash(
    drives: &dyn Drives,
    order: Order<'_>,
    job: &Job
) -> Result<(), WriteError> {
    job.begin(Step::Preparing, 0);
    let broken = |e: std::io::Error| WriteError::Image(e.to_string());
    let file = File::open(order.image).map_err(broken)?;
    let size = file.metadata().map_err(broken)?.len();
    if size == 0 {
        return Err(WriteError::Image("it is empty".to_string()));
    }

    let drive = confirmed(drives, order.drive, Some(order.image))?;
    if drive.identity.size < needed(size) {
        return Err(WriteError::TooSmall {
            drive: drive.identity.size,
            image: size
        });
    }
    let _awake = drives.stay_awake();
    let mut open = open(drives, order.drive)?;
    // In this order: whoever stops the job before this step does not wait for
    // it, and relies on that nothing is written then.
    job.begin(Step::Writing, size);
    if job.is_stopped() {
        return Err(WriteError::Cancelled);
    }

    let result = write_and_check(drives, order, open.as_mut(), file, size, job);
    if result.is_err() {
        // Whatever went wrong, the drive must not look finished. That fails
        // on one that is gone, which then has no start either, unless
        // everything was on it already.
        let zeros = Buffer::new(usize::try_from(HEAD).unwrap_or(ALIGN));
        open.write_at(0, zeros.bytes()).ok();
        open.flush().ok();
    }
    drop(open);
    result?;
    job.begin(Step::Finishing, 0);
    // The image is on it and was read back: one that cannot be ejected is
    // still good.
    drives.eject(order.drive).ok();
    Ok(())
}

/// Writes the image in `file` to `open`, and reads it back.
fn write_and_check(
    drives: &dyn Drives,
    order: Order<'_>,
    open: &mut dyn OpenDrive,
    file: File,
    size: u64,
    job: &Job
) -> Result<(), WriteError> {
    let lost = |e: std::io::Error| failed(drives, order.drive, e);
    wipe(open, order.drive.size).map_err(lost)?;

    let (full_out, full_in) = sync_channel::<Piece>(WAITING);
    let (empty_out, empty_in) = sync_channel::<Buffer>(WAITING + 2);
    for _ in 0..WAITING {
        // There is room for all of them.
        empty_out.send(Buffer::new(BLOCK)).ok();
    }
    let source = std::thread::scope(|scope| {
        let reading =
            scope.spawn(move || read_image(file, size, &full_out, &empty_in));
        let mut at = HEAD;
        let mut writing = || {
            for (buffer, len) in &full_in {
                if job.is_stopped() {
                    return Err(WriteError::Cancelled);
                }
                let whole = len.next_multiple_of(ALIGN);
                open.write_at(
                    at,
                    buffer.bytes().get(..whole).unwrap_or_default()
                )
                .map_err(lost)?;
                at += whole as u64;
                job.done(at.min(size));
                empty_out.send(buffer).ok();
            }
            Ok(())
        };
        let written = writing();
        // Ends the reading side, should it still wait.
        drop(full_in);
        drop(empty_out);
        let source = reading
            .join()
            .map_err(|_| WriteError::Image("reading it failed".to_string()));
        written?;
        source?
    })?;
    if job.is_stopped() {
        return Err(WriteError::Cancelled);
    }

    // Everything but the start is on the drive. The start follows only when
    // that was the right image.
    if !source.sha512.eq_ignore_ascii_case(order.sha512) {
        return Err(WriteError::ImageChanged);
    }
    open.flush().map_err(lost)?;
    open.write_at(0, source.head.bytes()).map_err(lost)?;
    open.flush().map_err(lost)?;
    job.done(size);

    job.begin(Step::ReadingBack, size);
    let mut hash = Sha512::new();
    let mut buffer = Buffer::new(BLOCK);
    let mut at = 0;
    while at < size {
        if job.is_stopped() {
            return Err(WriteError::Cancelled);
        }
        let len = usize::try_from(size - at).unwrap_or(BLOCK).min(BLOCK);
        let whole = len.next_multiple_of(ALIGN);
        if let Some(bytes) = buffer.bytes_mut().get_mut(..whole) {
            open.read_at(at, bytes).map_err(lost)?;
        }
        hash.update(buffer.bytes().get(..len).unwrap_or_default());
        at += len as u64;
        job.done(at);
    }
    if !hex::encode(hash.finalize()).eq_ignore_ascii_case(order.sha512) {
        return Err(WriteError::ReadBack);
    }
    Ok(())
}

/// Erases the drive `wanted` and makes one empty partition called `label` on
/// it, for normal use.
///
/// # Errors
///
/// Says why not. Nothing was erased if it is [`WriteError::Changed`] or
/// [`WriteError::Refused`].
pub fn restore(
    drives: &dyn Drives,
    wanted: &Identity,
    label: &str,
    job: &Job
) -> Result<(), WriteError> {
    job.begin(Step::Preparing, 0);
    let drive = confirmed(drives, wanted, None)?;
    let _awake = drives.stay_awake();
    let mut open = open(drives, wanted)?;
    // In this order, as in `flash`.
    job.begin(Step::Writing, 0);
    if job.is_stopped() {
        return Err(WriteError::Cancelled);
    }
    wipe(open.as_mut(), drive.identity.size)
        .map_err(|e| failed(drives, wanted, e))?;
    drop(open);
    // Formatting goes by the drive's name again, so it is looked up again.
    confirmed(drives, wanted, None)?;
    drives.format(wanted, label)?;
    Ok(())
}
