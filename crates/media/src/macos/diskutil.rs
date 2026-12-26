//! The drives of a Mac, with the programs that come with it.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{IoSliceMut, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{FileExt as _, FileTypeExt as _, MetadataExt as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use nix::libc;
use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};

use super::registry::{Disk, Image, Mount, Places, judge, read};
use crate::drive::{Drive, DriveError, Drives, Identity, OpenDrive, refusal};

/// Lists what is connected.
const IOREG: &str = "/usr/sbin/ioreg";

/// Unmounts, formats and ejects.
const DISKUTIL: &str = "/usr/sbin/diskutil";

/// Asks for the password and opens a file.
const AUTHOPEN: &str = "/usr/libexec/authopen";

/// Keeps the Mac awake.
const CAFFEINATE: &str = "/usr/bin/caffeinate";

/// Over this size, only a GPT can describe a whole drive.
const MBR_LIMIT: u64 = 2_000_000_000_000;

/// The kernel's questions for disks.
#[allow(missing_docs, clippy::missing_docs_in_private_items)]
mod ask {
    nix::ioctl_none!(synchronize_cache, b'd', 22);
    nix::ioctl_read!(block_size, b'd', 24, u32);
    nix::ioctl_read!(block_count, b'd', 25, u64);
}

/// The drives of this Mac.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiskUtil;

/// Runs `program`, and returns what it says.
fn run(program: &str, arguments: &[&str]) -> Result<Vec<u8>, DriveError> {
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| DriveError::NoService(format!("{program}: {e}")))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    // diskutil says some of what goes wrong in its normal output.
    let mut text = output.stderr;
    text.push(b' ');
    text.extend(output.stdout);
    let text = String::from_utf8_lossy(&text).trim().to_string();
    Err(DriveError::Failed(text))
}

/// The text in `text`, up to its zero.
fn plain(text: &[libc::c_char]) -> &OsStr {
    // SAFETY: the kernel ends these fields with a zero, and they are in a
    // structure that lives as long as `text`.
    OsStr::from_bytes(unsafe { CStr::from_ptr(text.as_ptr()) }.to_bytes())
}

/// A mount from what the kernel says about it.
fn mount(about: &libc::statfs) -> Mount {
    Mount {
        source: plain(&about.f_mntfromname).to_string_lossy().into_owned(),
        place: plain(&about.f_mntonname).into()
    }
}

/// What is mounted now.
fn mounts() -> std::io::Result<Vec<Mount>> {
    // SAFETY: without a buffer it only counts.
    let count =
        unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let count =
        usize::try_from(count).map_err(|_| std::io::Error::last_os_error())?;
    // Room for some that appear meanwhile.
    let room = count + 16;
    // SAFETY: the structure is numbers and text, which may all be zero.
    let mut all = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; room];
    let size = libc::c_int::try_from(room * size_of::<libc::statfs>())
        .map_err(std::io::Error::other)?;
    // SAFETY: the buffer has `size` bytes.
    let filled =
        unsafe { libc::getfsstat(all.as_mut_ptr(), size, libc::MNT_NOWAIT) };
    let filled =
        usize::try_from(filled).map_err(|_| std::io::Error::last_os_error())?;
    if filled >= room {
        return Err(std::io::Error::other("too many mounts"));
    }
    Ok(all.iter().take(filled).map(mount).collect())
}

/// What is mounted where `path` is.
fn source_of(path: &Path) -> Option<String> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: the structure is numbers and text, which may all be zero.
    let mut about = unsafe { std::mem::zeroed::<libc::statfs>() };
    // SAFETY: the path ends with a zero, and there is room for the answer.
    let result = unsafe { libc::statfs(path.as_ptr(), &raw mut about) };
    (result == 0).then(|| mount(&about).source)
}

/// The disks that are connected.
fn disks() -> Result<Vec<Disk>, DriveError> {
    let text = run(IOREG, &["-a", "-l", "-r", "-c", "IOBlockStorageDevice"])?;
    let disks =
        read(&String::from_utf8_lossy(&text)).map_err(DriveError::Failed)?;
    #[cfg(test)]
    let disks = with_stick(disks);
    Ok(disks)
}

/// `disks`, where the one that tests attached counts as a USB stick.
#[cfg(test)]
fn with_stick(mut disks: Vec<Disk>) -> Vec<Disk> {
    for disk in &mut disks {
        if crate::attached::is_stick(&disk.identity.path) {
            disk.identity.bus = crate::drive::Bus::Usb;
        }
    }
    disks
}

/// `disks` with everything that decides whether they may be written.
fn judged(
    disks: &[Disk],
    image: Option<&Path>
) -> Result<Vec<Drive>, DriveError> {
    let mounts = mounts()?;
    let home = std::env::home_dir().and_then(|home| source_of(&home));
    let image = image.map(source_of);
    let places = Places {
        mounts: &mounts,
        home: home.as_deref(),
        image: match &image {
            None => Image::None,
            Some(Some(source)) => Image::On(source),
            Some(None) => Image::Unknown
        }
    };
    Ok(judge(disks, &places))
}

/// The disk `wanted` as it is now, if it may be written.
fn find(wanted: &Identity) -> Result<Disk, DriveError> {
    let disks = disks()?;
    let drives = judged(&disks, None)?;
    let (disk, drive) = disks
        .into_iter()
        .zip(drives)
        .find(|(disk, _)| disk.identity == *wanted)
        .ok_or(DriveError::Gone)?;
    if refusal(&drive).is_some() {
        return Err(DriveError::NotAllowed);
    }
    Ok(disk)
}

/// Unmounts everything on `disk`.
fn unmount(disk: &Disk) -> Result<(), DriveError> {
    run(DISKUTIL, &["unmountDisk", &disk.name])
        .map(drop)
        .map_err(|error| match error {
            DriveError::Failed(why) => DriveError::InUse(why),
            other => other
        })
}

/// Opens the device `path` for reading and writing, after the user gave
/// the password.
fn ask_and_open(path: &str) -> Result<File, DriveError> {
    let (ours, theirs) = UnixStream::pair()?;
    let mut child = Command::new(AUTHOPEN)
        .args(["-stdoutpipe", "-o", &libc::O_RDWR.to_string(), path])
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(theirs))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| DriveError::NoService(format!("{AUTHOPEN}: {e}")))?;
    let file = receive(&ours);
    let mut why = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        stderr.read_to_string(&mut why).ok();
    }
    let status = child.wait()?;
    match file? {
        Some(file) if status.success() => Ok(file),
        // The user said no, or macOS does: it can keep programs from
        // removable drives, whoever asks.
        _ if why.trim().is_empty()
            || why.contains("not permitted")
            || why.contains("ermission")
            || why.contains("cancel") =>
        {
            Err(DriveError::NotAllowed)
        }
        _ => Err(DriveError::Failed(why.trim().to_string()))
    }
}

/// The open file that comes through `socket`; `None` when it is closed
/// without one.
fn receive(socket: &UnixStream) -> Result<Option<File>, DriveError> {
    let mut byte = [0; 64];
    let mut room = nix::cmsg_space!([std::os::fd::RawFd; 1]);
    let message = loop {
        let mut parts = [IoSliceMut::new(&mut byte)];
        match recvmsg::<()>(
            socket.as_raw_fd(),
            &mut parts,
            Some(&mut room),
            MsgFlags::empty()
        ) {
            Ok(message) => {
                break message
                    .cmsgs()
                    .map_err(|e| DriveError::from(std::io::Error::from(e)))?
                    .find_map(|part| match part {
                        ControlMessageOwned::ScmRights(files) => {
                            files.first().copied()
                        }
                        _ => None
                    });
            }
            Err(nix::errno::Errno::EINTR) => {}
            Err(e) => return Err(std::io::Error::from(e).into())
        }
    };
    // SAFETY: the kernel made this descriptor for us just now, and nothing
    // else has it.
    Ok(message.map(|fd| unsafe { File::from_raw_fd(fd) }))
}

/// A disk that is open.
struct Open {
    /// Its raw device, which has no cache.
    file: File
}

impl Open {
    /// Unmounts `disk` and opens it.
    fn new(disk: &Disk) -> Result<Self, DriveError> {
        unmount(disk)?;
        let path = format!("/dev/r{}", disk.name);
        // An image that the user attached needs no password.
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                ask_and_open(&path)?
            }
            Err(e) => return Err(e.into())
        };
        let open = Self { file };
        // The password can take a while: something may be mounted again.
        let disk = open.disk()?;
        if mounts()?.iter().any(|mount| disk.has(&mount.source)) {
            return Err(DriveError::InUse("it was mounted again".to_string()));
        }
        Ok(open)
    }

    /// Which disk is open, from what is open: its number leads to the
    /// registry, and its size must be the one there.
    fn disk(&self) -> Result<Disk, DriveError> {
        let about = self.file.metadata()?;
        let kind = about.file_type();
        if !(kind.is_char_device() || kind.is_block_device()) {
            return Err(DriveError::Failed("it is no drive".to_string()));
        }
        // As macOS puts them together.
        let number = ((about.rdev() >> 24) & 0xff, about.rdev() & 0xff_ffff);
        let mut disk = disks()?
            .into_iter()
            .find(|disk| disk.number == number)
            .ok_or(DriveError::Gone)?;
        let (mut sector, mut count) = (0_u32, 0_u64);
        let fd = self.file.as_raw_fd();
        // SAFETY: the descriptor is open, and there is room for the answer.
        unsafe { ask::block_size(fd, &raw mut sector) }
            .map_err(std::io::Error::from)?;
        // SAFETY: as above.
        unsafe { ask::block_count(fd, &raw mut count) }
            .map_err(std::io::Error::from)?;
        disk.sector = sector;
        disk.identity.size = u64::from(sector).saturating_mul(count);
        Ok(disk)
    }
}

impl OpenDrive for Open {
    fn identity(&mut self) -> Result<Identity, DriveError> {
        self.disk().map(|disk| disk.identity)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all_at(data, offset)
    }

    fn read_at(
        &mut self,
        offset: u64,
        buffer: &mut [u8]
    ) -> std::io::Result<()> {
        self.file.read_exact_at(buffer, offset)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // fsync does nothing on a raw device.
        // SAFETY: the descriptor is open, and nothing is passed.
        unsafe { ask::synchronize_cache(self.file.as_raw_fd()) }
            .map(drop)
            .map_err(std::io::Error::from)
    }
}

/// Keeps the Mac awake until it is dropped.
struct Awake(Child);

impl Drop for Awake {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

impl Drives for DiskUtil {
    fn list(&self, image: Option<&Path>) -> Result<Vec<Drive>, DriveError> {
        judged(&disks()?, image)
    }

    fn open_for_writing(
        &self,
        wanted: &Identity
    ) -> Result<Box<dyn OpenDrive>, DriveError> {
        Ok(Box::new(Open::new(&find(wanted)?)?))
    }

    fn eject(&self, wanted: &Identity) -> Result<(), DriveError> {
        run(DISKUTIL, &["eject", &find(wanted)?.name]).map(drop)
    }

    fn format(&self, wanted: &Identity, label: &str) -> Result<(), DriveError> {
        let disk = find(wanted)?;
        let table = if wanted.size > MBR_LIMIT {
            "GPT"
        } else {
            "MBR"
        };
        run(DISKUTIL, &["eraseDisk", "ExFAT", label, table, &disk.name])
            .map(drop)
    }

    fn stay_awake(&self) -> Option<Box<dyn Send>> {
        // It also ends with this process, should that not end it.
        let child = Command::new(CAFFEINATE)
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .spawn()
            .ok()?;
        Some(Box::new(Awake(child)))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::attached::{
        SIZE, VirtualDisk, alone, attach, be_a_stick, from_first_to_last,
        keep_answer, the_system_is_refused
    };

    /// Shows and detaches images.
    const HDIUTIL: &str = "/usr/bin/hdiutil";

    /// An image that `hdiutil` attaches as a disk: only its bytes.
    struct Image {
        /// The folder with it.
        _dir: tempfile::TempDir,
        /// Its file.
        file: PathBuf
    }

    impl Image {
        /// An empty one.
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("a folder");
            let file = dir.path().join("disk.img");
            std::fs::write(&file, vec![0; SIZE << 20]).expect("a file");
            Self { _dir: dir, file }
        }
    }

    impl VirtualDisk for Image {
        fn file(&self) -> &Path {
            &self.file
        }

        fn attach(&self) {
            let file = self.file.to_str().expect("text");
            run(
                HDIUTIL,
                &[
                    "attach",
                    "-nomount",
                    "-imagekey",
                    "diskimage-class=CRawDiskImage",
                    file
                ]
            )
            .expect("it is attached");
        }

        fn detach(&self) {
            // Ejecting has detached it already, unless a test failed. Its
            // name is found by its file.
            let said = run(HDIUTIL, &["info"]).unwrap_or_default();
            let said = String::from_utf8_lossy(&said).into_owned();
            let file = self.file.to_string_lossy().into_owned();
            let mut ours = false;
            for line in said.lines() {
                if line.starts_with("image-path") {
                    ours = line.contains(&file);
                } else if let Some(device) = line.split_whitespace().next()
                    && ours
                    && device.starts_with("/dev/disk")
                {
                    run(HDIUTIL, &["detach", "-force", device]).ok();
                    ours = false;
                }
            }
        }

        fn place(&self, label: &str) -> PathBuf {
            Path::new("/Volumes").join(label)
        }

        fn keep_answers(&self) {
            let ask = |program: &str, arguments: &[&str]| {
                run(program, arguments)
                    .unwrap_or_else(|e| e.to_string().into_bytes())
            };
            let ioreg =
                ask(IOREG, &["-a", "-l", "-r", "-c", "IOBlockStorageDevice"]);
            keep_answer("ioreg.plist", &ioreg);
            let list = ask(DISKUTIL, &["list", "-plist"]);
            keep_answer("diskutil-list.plist", &list);
            let text = String::from_utf8_lossy(&list).into_owned();
            println!("{text}");
            let mounted = format!("{:#?}", mounts());
            keep_answer("mounts.txt", mounted.as_bytes());
            println!("{mounted}");
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            be_a_stick(None);
            self.detach();
        }
    }

    #[test]
    #[ignore = "writes a disk: for CI's machines"]
    fn a_stick_from_first_to_last() {
        let _alone = alone();
        from_first_to_last(&DiskUtil, &Image::new());
    }

    #[test]
    #[ignore = "asks to write the system's disk: for CI's machines"]
    fn the_systems_own_drive_is_refused() {
        let _alone = alone();
        the_system_is_refused(&DiskUtil);
    }

    #[test]
    #[ignore = "writes a disk: for CI's machines"]
    fn an_open_disk_says_which_one_it_is() {
        let _alone = alone();
        let image = Image::new();
        let path = attach(&DiskUtil, &image);
        be_a_stick(Some(&path));
        let disk = disks()
            .expect("the disks")
            .into_iter()
            .find(|disk| disk.identity.path == path)
            .expect("the image");
        let mut open = Open::new(&disk).expect("it opens");
        assert_eq!(open.identity().as_ref(), Ok(&disk.identity));
        // Behind the end there is nothing.
        let block = vec![0xA5; 4096];
        assert!(open.write_at(disk.identity.size, &block).is_err());
        open.write_at(disk.identity.size - 4096, &block)
            .expect("the last bytes");
        open.flush().expect("they are kept");
        // Another file is no disk.
        let file = std::fs::File::open(&image.file).expect("a file");
        assert!(Open { file }.identity().is_err());
    }

    #[test]
    fn authopen_hands_over_a_file() {
        // What it does without its question.
        use std::io::IoSlice;

        use nix::sys::socket::{ControlMessage, sendmsg};
        let mut file = tempfile::tempfile().expect("a file");
        std::io::Write::write_all(&mut file, b"it").expect("text");
        let (ours, theirs) = UnixStream::pair().expect("a pair");
        sendmsg::<()>(
            theirs.as_raw_fd(),
            &[IoSlice::new(b"x")],
            &[ControlMessage::ScmRights(&[file.as_raw_fd()])],
            MsgFlags::empty(),
            None
        )
        .expect("it is sent");
        let got = receive(&ours).expect("it works").expect("a file");
        let mut text = [0; 2];
        got.read_exact_at(&mut text, 0).expect("text");
        assert_eq!(&text, b"it");
        drop(theirs);
        assert!(receive(&ours).expect("it works").is_none());
    }
}
