//! The drives of a computer with Windows.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::windows::fs::{FileExt as _, OpenOptionsExt as _};
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ,
    FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_IS_WRITABLE, IOCTL_DISK_UPDATE_PROPERTIES,
    IOCTL_STORAGE_EJECT_MEDIA, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    IOCTL_STORAGE_QUERY_PROPERTY
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::facts::{
    About, Disk, Place, Used, Volume, device_number, disk_numbers, diskpart,
    extents, geometry, is_formatted, judge, number_of, page_file, path, place
};
use super::{helper, system};
use crate::drive::{Drive, DriveError, Drives, Identity, OpenDrive, refusal};
use crate::elevated::Request;
use crate::job::Job;
use crate::write::WriteError;

/// How often a volume that is in use is tried again.
const TRIES: u32 = 20;

/// How long to wait before that.
const PAUSE: Duration = Duration::from_millis(250);

/// The drives of this computer.
#[derive(Debug, Clone, Copy)]
pub struct Disks {
    /// Whether this process may write them.
    may_write: bool
}

impl Default for Disks {
    fn default() -> Self {
        Self::new()
    }
}

/// Opens a disk or volume only to ask it something, which everybody may.
fn look(path: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}

/// Opens a disk or volume for reading and writing, with `flags`.
fn open(path: &str, flags: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(GENERIC_READ | GENERIC_WRITE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(flags)
        .open(path)
}

/// What the open disk `file` says it is.
fn describe(file: &File) -> Result<Disk, DriveError> {
    let strange = || DriveError::Failed("the drive answers strangely".into());
    let number = system::ask(file, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], 12)?;
    let number = device_number(&number).ok_or_else(strange)?;
    // A STORAGE_PROPERTY_QUERY for the StorageDeviceProperty is all zeros.
    let about =
        system::ask(file, IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12], 4096)?;
    let about = About::read(&about).ok_or_else(strange)?;
    #[cfg(test)]
    let about = with_stick(number, about);
    let geometry_of =
        system::ask(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256);
    let (sector, size) = match geometry_of {
        Ok(bytes) => geometry(&bytes).ok_or_else(strange)?,
        Err(error) => match DriveError::from(error) {
            // There is no card in the reader.
            DriveError::Gone => (0, 0),
            other => return Err(other)
        }
    };
    Ok(Disk {
        number,
        about,
        sector,
        size,
        writable: system::ask(file, IOCTL_DISK_IS_WRITABLE, &[], 0).is_ok()
    })
}

/// `about`, where the disk that tests attached counts as a USB stick.
#[cfg(test)]
fn with_stick(number: u32, mut about: About) -> About {
    if crate::attached::is_stick(&path(number)) {
        about.bus = crate::drive::Bus::Usb;
    }
    about
}

/// The disks that are connected. One that cannot be asked is left out.
fn disks() -> Result<Vec<Disk>, DriveError> {
    Ok(disk_numbers(&system::dos_devices(None)?)
        .into_iter()
        .filter_map(|number| {
            let disk = describe(&look(&path(number)).ok()?).ok()?;
            (disk.number == number).then_some(disk)
        })
        .collect())
}

/// The volumes there are.
fn volumes() -> Result<Vec<Volume>, DriveError> {
    let names = system::volume_names()?;
    Ok(names
        .into_iter()
        .map(|full| {
            // Without the backslash it is the volume, with it its topmost
            // folder.
            let name = full.trim_end_matches('\\').to_string();
            let device = name
                .strip_prefix(r"\\?\")
                .and_then(|name| system::dos_devices(Some(name)).ok())
                .and_then(|devices| devices.into_iter().next())
                .unwrap_or_default();
            let disks = look(&name)
                .and_then(|file| {
                    let code = IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS;
                    system::ask(&file, code, &[], 4096)
                })
                .ok()
                .and_then(|bytes| extents(&bytes))
                .unwrap_or_default();
            // One without a medium is not asked for its label.
            let (label, filesystem) = if disks.is_empty() {
                Default::default()
            } else {
                system::volume_label(&full).unwrap_or_default()
            };
            Volume {
                name,
                device,
                disks,
                label,
                filesystem
            }
        })
        .collect())
}

/// What the file or folder `path` is on.
fn used_by(path: &Path) -> Used {
    let Ok(mounted) = system::mount_point(path) else {
        return Used::Unknown;
    };
    let mounted = match place(&mounted.to_string_lossy()) {
        Place::Volume(name) => return Used::Volume(name),
        Place::Path(path) => path
    };
    if system::is_remote(mounted.as_ref()) {
        return Used::Elsewhere;
    }
    system::volume_at(mounted.as_ref()).map_or(Used::Unknown, Used::Volume)
}

/// All that the running system uses.
fn used() -> Vec<Used> {
    let mut used = vec![
        system::windows_folder().map_or(Used::Unknown, |path| used_by(&path)),
        // In the writing process this can be the home of another account:
        // see `helper::write`, which looked before.
        std::env::home_dir().map_or(Used::Unknown, |path| used_by(&path)),
        system::system_partition().map_or(Used::Unknown, Used::Device),
    ];
    match system::page_files() {
        Ok(files) => {
            used.extend(files.iter().map(|name| page_file(name, used_by)));
        }
        Err(_) => used.push(Used::Unknown)
    }
    used
}

/// The disk `wanted` as it is now, if it may be written.
fn find(wanted: &Identity) -> Result<u32, DriveError> {
    let disks = disks()?;
    let drives = judge(&disks, &volumes()?, &used(), None);
    let drive = drives
        .iter()
        .find(|drive| drive.identity == *wanted)
        .ok_or(DriveError::Gone)?;
    if refusal(drive).is_some() {
        return Err(DriveError::NotAllowed);
    }
    number_of(&wanted.path).ok_or(DriveError::Gone)
}

/// Takes the volume `name` away from all other programs, as long as what is
/// returned is open.
fn lock(name: &str) -> Result<File, DriveError> {
    let volume = open(name, 0)?;
    let mut tries = 0;
    while let Err(error) = system::ask(&volume, FSCTL_LOCK_VOLUME, &[], 0) {
        tries += 1;
        if tries == TRIES {
            // Windows says "access denied" here, which would mean something
            // else to the user.
            return Err(DriveError::InUse(error.to_string()));
        }
        std::thread::sleep(PAUSE);
    }
    system::ask(&volume, FSCTL_DISMOUNT_VOLUME, &[], 0)?;
    Ok(volume)
}

/// A disk that is open. The fields are closed in this order.
struct Open {
    /// The disk.
    file: File,
    /// The volumes on it, which are locked until they are closed.
    _volumes: Vec<File>
}

impl Open {
    /// Opens the disk `number`, if it is `wanted`, and locks what is on it.
    fn new(number: u32, wanted: &Identity) -> Result<Self, DriveError> {
        let flags = FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH;
        let file = open(&path(number), flags)?;
        // Before anything on it is touched. From here on its number is its
        // own, also when it is unplugged.
        if describe(&file)?.identity() != *wanted {
            return Err(DriveError::Gone);
        }
        let on_it = || -> Result<Vec<String>, DriveError> {
            Ok(volumes()?
                .into_iter()
                .filter(|volume| volume.disks.contains(&number))
                .map(|volume| volume.name)
                .collect())
        };
        let names = on_it()?;
        let locked = names
            .iter()
            .map(|name| lock(name))
            .collect::<Result<Vec<_>, _>>()?;
        // One that appeared meanwhile is not locked.
        if on_it()?.iter().any(|name| !names.contains(name)) {
            return Err(DriveError::InUse("a volume appeared".to_string()));
        }
        Ok(Self {
            file,
            _volumes: locked
        })
    }
}

impl OpenDrive for Open {
    fn identity(&mut self) -> Result<Identity, DriveError> {
        describe(&self.file).map(|disk| disk.identity())
    }

    fn write_at(
        &mut self,
        mut offset: u64,
        mut data: &[u8]
    ) -> std::io::Result<()> {
        while !data.is_empty() {
            let written = self.file.seek_write(data, offset)?;
            if written == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            data = data.get(written..).unwrap_or_default();
            offset += written as u64;
        }
        Ok(())
    }

    fn read_at(
        &mut self,
        mut offset: u64,
        mut buffer: &mut [u8]
    ) -> std::io::Result<()> {
        while !buffer.is_empty() {
            let read = self.file.seek_read(buffer, offset)?;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            buffer = buffer.get_mut(read..).unwrap_or_default();
            offset += read as u64;
        }
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.sync_all()
    }
}

/// Has `diskpart` do what `script` says. It gets that directly: a file could
/// be changed by programs that may not write drives themselves.
fn run_diskpart(script: &str) -> Result<(), DriveError> {
    let program = system::system_folder()?.join("diskpart.exe");
    let mut child = Command::new(program)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        // The tests show what it says.
        .stdout(if cfg!(test) {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .spawn()?;
    // Closed right after, which ends it if it still listens.
    let told = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(script.as_bytes()));
    child.wait()?;
    Ok(told?)
}

impl Disks {
    /// The drives of this computer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            may_write: system::is_administrator()
        }
    }

    /// Whether this process may write them, so that [`helper`] is not needed.
    #[must_use]
    pub fn may_write(&self) -> bool {
        self.may_write
    }
}

impl Drives for Disks {
    fn list(&self, image: Option<&Path>) -> Result<Vec<Drive>, DriveError> {
        // The disks last: one that was swapped meanwhile has no volumes
        // here, and is not taken for one the system does not use.
        let used = used();
        let image = image.map(used_by);
        let volumes = volumes()?;
        Ok(judge(&disks()?, &volumes, &used, image.as_ref()))
    }

    fn open_for_writing(
        &self,
        wanted: &Identity
    ) -> Result<Box<dyn OpenDrive>, DriveError> {
        Ok(Box::new(Open::new(find(wanted)?, wanted)?))
    }

    fn eject(&self, wanted: &Identity) -> Result<(), DriveError> {
        let file = open(&path(find(wanted)?), 0)?;
        if describe(&file)?.identity() != *wanted {
            return Err(DriveError::Gone);
        }
        system::ask(&file, IOCTL_DISK_UPDATE_PROPERTIES, &[], 0)?;
        system::ask(&file, IOCTL_STORAGE_EJECT_MEDIA, &[], 0)?;
        Ok(())
    }

    fn format(&self, wanted: &Identity, label: &str) -> Result<(), DriveError> {
        let number = find(wanted)?;
        let script = diskpart(number, wanted.size, label)
            .ok_or_else(|| DriveError::Failed("a strange label".into()))?;
        // As long as this is open, no other disk gets the number that
        // diskpart is told.
        let file = look(&path(number))?;
        if describe(&file)?.identity() != *wanted {
            return Err(DriveError::Gone);
        }
        system::ask(&file, IOCTL_DISK_UPDATE_PROPERTIES, &[], 0).ok();
        run_diskpart(&script)?;
        // It does not say whether it worked in a way programs can read.
        for _ in 0..TRIES {
            if is_formatted(&volumes()?, number, label) {
                return Ok(());
            }
            std::thread::sleep(PAUSE);
        }
        Err(DriveError::Failed("diskpart did not format it".to_string()))
    }

    fn stay_awake(&self) -> Option<Box<dyn Send>> {
        Some(Box::new(system::Awake::new()?))
    }

    fn elsewhere(
        &self,
        request: &Request,
        job: &Job
    ) -> Option<Result<(), WriteError>> {
        (!self.may_write)
            .then(|| helper::write(*self, request, job, helper::start))
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;

    use super::*;
    use crate::attached::{
        Image, SIZE, VirtualDisk, alone, attach, be_a_stick,
        from_first_to_last, keep_answer, start, step, the_system_is_refused
    };
    use crate::windows::system::Process;

    /// An image that `diskpart` attaches as a disk. With a fixed size its
    /// file begins with the disk's bytes.
    struct Vhd {
        /// The folder with it.
        _dir: tempfile::TempDir,
        /// Its file.
        file: PathBuf
    }

    impl Vhd {
        /// An empty one.
        fn new() -> Self {
            step("making the image");
            let dir = tempfile::tempdir().expect("a folder");
            // With its long name: Windows knows what is attached by that, and
            // the folder for temporary files can be `GITLAB~1`.
            let folder = dir.path().canonicalize().expect("it is there");
            let Place::Path(folder) = place(&folder.to_string_lossy()) else {
                panic!("a strange folder: {}", folder.display());
            };
            let file = Path::new(&folder).join("disk.vhd");
            let made = Self { _dir: dir, file };
            made.tell(&format!(
                "create vdisk file=FILE maximum={SIZE} type=fixed"
            ));
            assert!(made.file.exists(), "diskpart made no disk");
            made
        }

        /// Has `diskpart` do `command`, where `FILE` is the image.
        fn tell(&self, command: &str) {
            let file = format!("\"{}\"", self.file.display());
            let script = format!("{command}\r\nexit\r\n");
            run_diskpart(&script.replace("FILE", &file)).expect("it runs");
        }

        /// Whether it is detached: until then, nobody else may write it.
        fn is_free(&self) -> bool {
            (0..12).any(|_| {
                std::thread::sleep(Duration::from_millis(250));
                OpenOptions::new().write(true).open(&self.file).is_ok()
            })
        }
    }

    impl VirtualDisk for Vhd {
        fn file(&self) -> &Path {
            &self.file
        }

        fn attach(&self) {
            self.tell("select vdisk file=FILE\r\nattach vdisk");
        }

        fn detach(&self) {
            self.tell("select vdisk file=FILE\r\ndetach vdisk");
            if self.is_free() {
                return;
            }
            // Another part of Windows, should that not know of it.
            let said = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg("Dismount-DiskImage -ImagePath $env:ZOI_IMAGE")
                .env("ZOI_IMAGE", &self.file)
                .output();
            println!("Dismount-DiskImage: {said:?}");
            if !self.is_free() {
                println!("{} is still attached", self.file.display());
            }
        }

        fn place(&self, label: &str) -> PathBuf {
            let volumes = volumes().expect("the volumes");
            let volume = volumes
                .iter()
                .find(|volume| volume.label.eq_ignore_ascii_case(label))
                .expect("it is there");
            format!(r"{}\", volume.name).into()
        }

        fn keep_answers(&self) {
            let mut text = format!("{:#?}\n{:#?}\n", used(), volumes());
            let names = system::dos_devices(None).expect("the devices");
            for number in disk_numbers(&names) {
                let path = path(number);
                writeln!(text, "{path}").expect("text");
                let Ok(file) = look(&path) else {
                    continue;
                };
                for (code, question, room) in [
                    (IOCTL_STORAGE_GET_DEVICE_NUMBER, &[][..], 12),
                    (IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12][..], 4096),
                    (IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[][..], 256),
                    (IOCTL_DISK_IS_WRITABLE, &[][..], 0)
                ] {
                    let answer = system::ask(&file, code, question, room)
                        .map(hex::encode);
                    writeln!(text, "  {code:#x}: {answer:?}").expect("text");
                }
                writeln!(text, "  {:?}", describe(&file)).expect("text");
            }
            println!("{text}");
            keep_answer("windows.txt", text.as_bytes());
        }
    }

    impl Drop for Vhd {
        fn drop(&mut self) {
            be_a_stick(None);
            self.detach();
        }
    }

    #[test]
    #[ignore = "writes a disk: for CI's machines"]
    fn a_stick_from_first_to_last() {
        let _alone = alone();
        let drives = Disks::new();
        assert!(drives.may_write());
        from_first_to_last(&drives, &Vhd::new());
    }

    /// The window has no special rights, unlike CI's user. What it is told
    /// must be enough to offer a stick, and to refuse the system's drive.
    #[test]
    #[ignore = "attaches a disk: for CI's machines"]
    fn a_normal_user_is_offered_the_stick() {
        let _alone = alone();
        // The account may look into the folder of CI's user, as everybody may
        // look into their own.
        step("making an account");
        let home = std::env::home_dir().expect("a home");
        let user = system::User::new();
        let result = Command::new("icacls")
            .arg(home)
            .args(["/grant", &format!("{}:(RX)", system::User::NAME)])
            .output();
        assert!(result.expect("it runs").status.success());

        // What it sees, and each answer that this is made of. All of it is
        // shown before anything is checked, and before there is an image.
        let drives = Disks::new();
        let ask = |name: &str| {
            let (seen, text) = user.does(|| {
                let numbers =
                    system::dos_devices(None).map(|names| disk_numbers(&names));
                let disks: Vec<_> = (0..4)
                    .map(|number| {
                        let file = look(&path(number));
                        (number, file.map(|file| describe(&file)))
                    })
                    .collect();
                let seen = drives.list(None);
                let text = format!(
                    "used: {:#?}\nvolumes: {:#?}\ndisks: \
                     {numbers:?}\n{disks:#?}\ndrives: {seen:#?}\n",
                    used(),
                    volumes()
                );
                (seen, text)
            });
            println!("{text}");
            keep_answer(name, text.as_bytes());
            seen
        };
        step("asking without special rights");
        let before = ask("windows-user.txt");
        let system = drives.list(None).expect("the drives");

        let vhd = Vhd::new();
        let path = attach(&drives, &vhd);
        be_a_stick(Some(&path));
        let all = drives.list(None).expect("the drives");
        step("asking for the stick without special rights");
        let seen = ask("windows-user-stick.txt");
        let opened = user.does(|| open(&path, 0).is_ok());

        assert!(!opened, "it still has special rights");
        assert_eq!(before, Ok(system));
        assert_eq!(seen.as_ref(), Ok(&all));
        for drive in all {
            assert_eq!(refusal(&drive).is_none(), drive.identity.path == path);
        }
    }

    #[test]
    #[ignore = "asks to write the system's disk: for CI's machines"]
    fn the_systems_own_drive_is_refused() {
        let _alone = alone();
        let drives = Disks::new();
        the_system_is_refused(&drives);
        step("refusing it before Windows asks");
        // The window refuses it itself, and Windows asks nobody. What the
        // user's own files are on is known only there.
        let system = drives.list(None).expect("the drives");
        let system = system.iter().find(|drive| drive.system);
        let drive = system.expect("the system's drive");
        let restore = Request::Restore {
            drive: drive.identity.clone(),
            label: "NEVER".to_string()
        };
        for request in [Image::new().to(drive), restore] {
            let result = helper::write(drives, &request, &Job::new(), |_| {
                panic!("the writing process was started")
            });
            let refused = WriteError::Refused(crate::drive::Refusal::System);
            assert_eq!(result, Err(refused));
        }
    }

    #[test]
    #[ignore = "writes a disk: for CI's machines"]
    fn an_open_disk_says_which_one_it_is() {
        let _alone = alone();
        let vhd = Vhd::new();
        let path = attach(&Disks::new(), &vhd);
        let number = number_of(&path).expect("a disk");
        let disk = describe(&look(&path).expect("it is there"));
        let wanted = disk.expect("it says so").identity();
        let mut other = wanted.clone();
        other.serial.push('x');
        assert_eq!(Open::new(number, &other).err(), Some(DriveError::Gone));
        let mut open = Open::new(number, &wanted).expect("it opens");
        assert_eq!(open.identity().as_ref(), Ok(&wanted));
        // Behind the end there is nothing.
        let mut memory = vec![0xA5_u8; 8192];
        let at = memory.as_ptr().align_offset(4096);
        let block = memory.get_mut(at..at + 4096).expect("there is room");
        assert!(open.write_at(wanted.size, block).is_err());
        open.write_at(wanted.size - 4096, block)
            .expect("the last bytes");
        open.flush().expect("they are kept");
    }

    /// Where a test leaves what [`as_the_helper`] has to know.
    fn note() -> PathBuf {
        std::env::temp_dir().join("zoi-media-helper-test")
    }

    /// Writes through a second process, as the window does. Windows asks
    /// nobody here: CI's user is an administrator already.
    #[test]
    #[ignore = "writes a disk: for CI's machines"]
    fn a_second_process_writes_the_stick() {
        let _alone = alone();
        let vhd = Vhd::new();
        let drives = Disks::new();
        let path = attach(&drives, &vhd);
        be_a_stick(Some(&path));
        let image = Image::new();
        let drive = drives
            .list(None)
            .expect("the drives")
            .into_iter()
            .find(|drive| drive.identity.path == path)
            .expect("the stick");
        let request = image.to(&drive);

        // The program itself, which knows of no such sticks.
        step("starting the program as the writing process");
        let program = std::env::var_os("ZOI_MEDIA_WRITER")
            .expect("ZOI_MEDIA_WRITER names the program");
        let result = helper::write(drives, &request, &Job::new(), |end| {
            Process::start_elevated(
                Path::new(&program),
                &helper::arguments(end)
            )
        });
        // How a drive is connected is a part of which one it is.
        assert_eq!(result, Err(WriteError::Changed));
        assert!(start(&vhd, 1 << 20) == vec![0; 1 << 20]);

        // This test program, which does.
        step("starting this test as the writing process");
        let job = Job::new();
        let result = helper::write(drives, &request, &job, |end| {
            let id = std::process::id();
            std::fs::write(note(), format!("{end} {id} {path}"))?;
            Process::start_elevated(
                &std::env::current_exe()?,
                "windows::disks::tests::as_the_helper --exact --ignored"
            )
        });
        std::fs::remove_file(note()).ok();
        assert_eq!(result, Ok(()));
        assert_eq!(job.progress().total, image.bytes.len() as u64);
        be_a_stick(None);
        vhd.detach();
        assert!(start(&vhd, image.bytes.len()) == image.bytes);
    }

    /// No test, but the second process of the one above. Does nothing when it
    /// is started with all others.
    #[test]
    #[ignore = "started by another test"]
    fn as_the_helper() {
        let Ok(text) = std::fs::read_to_string(note()) else {
            return;
        };
        let mut words = text.split(' ');
        let mut next = || words.next().expect("a word").to_string();
        let (end, window, path) = (next(), next(), next());
        let window = window.parse().expect("a number");
        if window == std::process::id() {
            return;
        }
        step("writing for the other process");
        be_a_stick(Some(&path));
        assert!(helper::run(&end, window).expect("it can talk"));
    }
}
