//! The drives of this computer, and which of them may be written.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::elevated::Request;
use crate::job::Job;
use crate::write::WriteError;

/// The largest drive that is offered without being asked for: larger ones
/// are rarely USB sticks, and often somebody's backup.
pub const LARGE: u64 = 256_000_000_000;

/// The size of the sectors the images are made for.
pub const SECTOR: u32 = 512;

/// How a drive is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Bus {
    /// USB.
    Usb,
    /// An SD or MMC card in a reader that is no USB device.
    Card,
    /// Anything else: a disk of the computer.
    Other
}

/// What makes a drive that drive. All of it must be the same when it is
/// chosen, confirmed and opened.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Identity {
    /// The system's name for it, such as `/dev/sdb`.
    pub path: String,
    /// The number the system gave it when it was plugged in, which it gives
    /// to no other. Not every system has one.
    pub sequence: Option<u64>,
    /// The maker.
    pub vendor: String,
    /// The model.
    pub model: String,
    /// The serial number.
    pub serial: String,
    /// The size in bytes.
    pub size: u64,
    /// How it is connected.
    pub bus: Bus
}

impl Identity {
    /// What people know the drive by.
    #[must_use]
    pub fn name(&self) -> String {
        let vendor = self.vendor.trim();
        let model = self.model.trim();
        let name = if vendor.is_empty()
            || model.to_lowercase().starts_with(&vendor.to_lowercase())
        {
            model.to_string()
        } else {
            format!("{vendor} {model}").trim().to_string()
        };
        if !name.is_empty() {
            return name;
        }
        match self.bus {
            Bus::Usb => "USB drive".to_string(),
            Bus::Card => "Memory card".to_string(),
            Bus::Other => "Drive".to_string()
        }
    }
}

/// A drive, with everything that decides whether it may be written. The
/// systems only collect the facts; [`refusal`] judges them, for all systems
/// alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// Which drive it is.
    pub identity: Identity,
    /// Whether its medium can be taken out, as that of a USB stick can
    /// (they say so) and that of a USB hard drive cannot.
    pub removable: bool,
    /// Whether it cannot be written.
    pub read_only: bool,
    /// The size of its sectors as the system sees them.
    pub sector: u32,
    /// Whether the running system uses it: its files, boot files, home, swap
    /// or live medium. Also when that cannot be told.
    pub system: bool,
    /// Whether the image to be written is on it.
    pub holds_image: bool,
    /// The labels of what is on it.
    pub contents: Vec<String>
}

/// Why a drive may not be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    /// The running system is on it.
    System,
    /// It is a disk of the computer.
    Internal,
    /// The image is on it.
    HoldsImage,
    /// There is no card in the reader.
    Empty,
    /// It is write protected.
    ReadOnly,
    /// Its sectors are not of the size the images are made for.
    Sectors
}

/// Why `drive` may not be written, whatever the user says; `None` when it
/// may.
///
/// What is offered and what is written both go through here.
#[must_use]
pub fn refusal(drive: &Drive) -> Option<Refusal> {
    if drive.system {
        return Some(Refusal::System);
    }
    if drive.identity.bus == Bus::Other {
        return Some(Refusal::Internal);
    }
    if drive.holds_image {
        return Some(Refusal::HoldsImage);
    }
    if drive.identity.size == 0 {
        return Some(Refusal::Empty);
    }
    if drive.read_only {
        return Some(Refusal::ReadOnly);
    }
    if drive.sector != SECTOR {
        return Some(Refusal::Sectors);
    }
    None
}

/// Whether `drive` is only offered when large and external drives are asked
/// for.
#[must_use]
pub fn is_large_or_external(drive: &Drive) -> bool {
    drive.identity.size > LARGE
        || (drive.identity.bus == Bus::Usb && !drive.removable)
}

/// The drives to choose from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choices {
    /// Those that are offered.
    pub drives: Vec<Drive>,
    /// How many are only shown when large and external ones are asked for.
    pub hidden: usize,
    /// The names of those that are write protected, which people wonder
    /// about.
    pub read_only: Vec<String>
}

/// Which of `drives` to offer; also the large and external ones with `all`.
#[must_use]
pub fn choices(drives: Vec<Drive>, all: bool) -> Choices {
    let mut choices = Choices::default();
    for drive in drives {
        match refusal(&drive) {
            None if !all && is_large_or_external(&drive) => {
                choices.hidden += 1;
            }
            None => choices.drives.push(drive),
            Some(Refusal::ReadOnly) => {
                choices.read_only.push(drive.identity.name());
            }
            Some(_) => {}
        }
    }
    choices
}

/// Storage that the system made of a drive, and that has to be turned off
/// before the drive is free. With its name, which is safe in a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Holder {
    /// The LVM volume group with this name.
    Volumes(String),
    /// The RAID with this device name, such as `md127`.
    Raid(String),
    /// The open encryption with this name.
    Encryption(String)
}

/// What goes wrong with a drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriveError {
    /// The system has nothing that manages drives (udisks2 on Linux).
    NoService(String),
    /// The user did not give the password, or may not write drives.
    NotAllowed,
    /// Another program uses the drive.
    InUse(String),
    /// The system itself uses the drive for other storage (Linux).
    Held(Holder),
    /// The drive is write protected.
    ReadOnly,
    /// The drive is gone.
    Gone,
    /// Anything else.
    Failed(String)
}

impl fmt::Display for DriveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoService(why) => {
                write!(f, "nothing manages the drives here: {why}")
            }
            Self::NotAllowed => f.write_str("it was not allowed"),
            Self::InUse(why) => write!(f, "the drive is in use: {why}"),
            Self::Held(holder) => {
                write!(f, "the drive is in use: {holder:?}")
            }
            Self::ReadOnly => f.write_str("the drive is write protected"),
            Self::Gone => f.write_str("the drive is gone"),
            Self::Failed(why) => f.write_str(why)
        }
    }
}

impl std::error::Error for DriveError {}

impl From<std::io::Error> for DriveError {
    fn from(error: std::io::Error) -> Self {
        use std::io::ErrorKind;
        match error.kind() {
            ErrorKind::ReadOnlyFilesystem => return Self::ReadOnly,
            ErrorKind::PermissionDenied => return Self::NotAllowed,
            ErrorKind::ResourceBusy => {
                return Self::InUse(error.to_string());
            }
            ErrorKind::NotFound => return Self::Gone,
            _ => {}
        }
        // A drive that was unplugged. ENODEV, ENXIO and ENOMEDIUM; a plain
        // EIO can also be a broken drive, which is looked up again.
        #[cfg(target_os = "linux")]
        if matches!(error.raw_os_error(), Some(6 | 19 | 123)) {
            return Self::Gone;
        }
        // ENXIO and ENODEV.
        #[cfg(target_os = "macos")]
        if matches!(error.raw_os_error(), Some(6 | 19)) {
            return Self::Gone;
        }
        // Of Windows: not ready, no such device, not connected, and a volume
        // or file that is no more; then sharing and lock violations.
        #[cfg(windows)]
        match error.raw_os_error() {
            Some(19) => return Self::ReadOnly,
            Some(21 | 55 | 433 | 1006 | 1167) => return Self::Gone,
            Some(32 | 33) => return Self::InUse(error.to_string()),
            _ => {}
        }
        Self::Failed(error.to_string())
    }
}

/// A drive opened for writing. Nothing else can use it until it is dropped.
///
/// Offsets and lengths are multiples of 4096 bytes, and so are the addresses
/// of the buffers; only at the end of a drive that is no such multiple itself
/// a length is one of 512. The system's cache is not used, so that what is
/// read back comes from the drive.
pub trait OpenDrive: Send {
    /// Which drive it is, asked of what is open and not of a name that may
    /// mean another drive by now.
    ///
    /// # Errors
    ///
    /// Returns an error if that cannot be told.
    fn identity(&mut self) -> Result<Identity, DriveError>;

    /// Writes all of `data` at `offset`.
    ///
    /// # Errors
    ///
    /// Returns an error if not all of it was written.
    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()>;

    /// Fills `buffer` with what is at `offset`.
    ///
    /// # Errors
    ///
    /// Returns an error if not all of it could be read.
    fn read_at(
        &mut self,
        offset: u64,
        buffer: &mut [u8]
    ) -> std::io::Result<()>;

    /// Waits until the drive has kept everything that was written.
    ///
    /// # Errors
    ///
    /// Returns an error if it did not.
    fn flush(&mut self) -> std::io::Result<()>;
}

/// The drives of a system.
pub trait Drives: Send + Sync {
    /// All its drives, also those that may not be written. `image` is the
    /// file to be written, for [`Drive::holds_image`].
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be listed.
    fn list(&self, image: Option<&Path>) -> Result<Vec<Drive>, DriveError>;

    /// Unmounts what is on the drive `wanted` and opens it for writing and
    /// for nobody else, which may ask for a password.
    ///
    /// The caller has to compare [`OpenDrive::identity`]:
    /// [`crate::write::flash`] does.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be opened.
    fn open_for_writing(
        &self,
        wanted: &Identity
    ) -> Result<Box<dyn OpenDrive>, DriveError>;

    /// Lets the system see what is on the drive now, and ejects it, so that
    /// it can be unplugged.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be ejected.
    fn eject(&self, wanted: &Identity) -> Result<(), DriveError>;

    /// Makes one empty partition called `label` on the drive `wanted`, which
    /// was wiped already.
    ///
    /// # Errors
    ///
    /// Returns an error if that fails; the drive is empty then.
    fn format(&self, wanted: &Identity, label: &str) -> Result<(), DriveError>;

    /// Keeps the computer from going to sleep until the returned value is
    /// dropped. `None` when the system cannot be asked to: that is no reason
    /// not to write.
    fn stay_awake(&self) -> Option<Box<dyn Send>> {
        None
    }

    /// Does all of `request` in another process that may write drives, on a
    /// system that gives that right only to whole processes. `None` where
    /// this one can do it.
    fn elsewhere(
        &self,
        _request: &Request,
        _job: &Job
    ) -> Option<Result<(), WriteError>> {
        None
    }
}
