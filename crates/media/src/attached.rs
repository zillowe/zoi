//! A virtual disk that the system attaches like a real one, for the tests on
//! macOS and Windows: everything from choosing a drive to using it for files
//! again, with nothing made up but the drive itself.
//!
//! A virtual disk is no USB drive, and never offered. Only here, in the tests
//! of this crate, one of them can count as a stick ([`be_a_stick`]). This
//! file is in no program, whatever features are on.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha512};

use crate::drive::{Drive, DriveError, Drives, Refusal, refusal};
use crate::elevated::{Request, perform};
use crate::job::{Job, Step};
use crate::write::WriteError;

/// The disk that counts as a USB stick.
static STICK: Mutex<Option<String>> = Mutex::new(None);

/// Held by a test that attaches disks: they see each other's.
static ONE: Mutex<()> = Mutex::new(());

/// What the test that runs is doing, and since when.
static NOW: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// How long one step of a test may take. Most take a second.
const LIMIT: Duration = Duration::from_mins(3);

/// Says that `what` begins. When it does not end, because the system waits
/// for an answer that nobody gives, that ends all tests: CI would wait for
/// hours, and not say for what.
pub(crate) fn step(what: &str) {
    println!("step: {what}");
    let mut now = NOW.lock().unwrap_or_else(PoisonError::into_inner);
    let is_watched = now.is_some();
    *now = Some((what.to_string(), Instant::now()));
    drop(now);
    if is_watched {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = NOW.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((what, since)) = &*now
                && since.elapsed() > LIMIT
            {
                eprintln!("this did not end: {what}");
                std::process::exit(70);
            }
        }
    });
}

/// Held by a test that attaches disks. The time between two such tests does
/// not count.
pub(crate) struct Alone(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Alone {
    fn drop(&mut self) {
        let mut now = NOW.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, since)) = &mut *now {
            // Nothing is waited for in the next year.
            *since += Duration::from_hours(24 * 365);
        }
    }
}

/// The size of the disks, in MiB.
pub(crate) const SIZE: usize = 64;

/// Waits for the other tests that attach disks, and makes sure that this is
/// a computer that is thrown away afterwards.
pub(crate) fn alone() -> Alone {
    assert!(
        std::env::var_os("CI").is_some(),
        "these tests write disks: they are for CI's machines"
    );
    let alone = Alone(ONE.lock().unwrap_or_else(PoisonError::into_inner));
    step(std::thread::current().name().unwrap_or("a test"));
    alone
}

/// Lets the disk `path` count as a USB stick; none without one.
pub(crate) fn be_a_stick(path: Option<&str>) {
    *STICK.lock().unwrap_or_else(PoisonError::into_inner) =
        path.map(str::to_string);
}

/// Whether the disk `path` counts as a USB stick.
pub(crate) fn is_stick(path: &str) -> bool {
    STICK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
        == Some(path)
}

/// Keeps what the system answered, in the folder that CI names.
pub(crate) fn keep_answer(name: &str, answer: &[u8]) {
    if let Some(folder) = std::env::var_os("ZOI_MEDIA_ANSWERS") {
        fs::create_dir_all(&folder).expect("a folder");
        fs::write(Path::new(&folder).join(name), answer).expect("a file");
    }
}

/// A file that the system can attach as a disk.
pub(crate) trait VirtualDisk {
    /// The file. It begins with the disk's bytes.
    fn file(&self) -> &Path;

    /// Attaches it.
    fn attach(&self);

    /// Detaches it, if it still is attached.
    fn detach(&self);

    /// Where the filesystem called `label` on it is.
    fn place(&self, label: &str) -> PathBuf;

    /// Keeps what the system says about it and the other disks.
    fn keep_answers(&self);
}

/// The drives there are.
fn all(drives: &dyn Drives) -> Vec<Drive> {
    drives.list(None).expect("the drives")
}

/// The drive `path`.
fn drive(drives: &dyn Drives, path: &str) -> Drive {
    all(drives)
        .into_iter()
        .find(|drive| drive.identity.path == path)
        .expect("it is there")
}

/// Attaches `disk`, and returns its path once it is there.
pub(crate) fn attach(drives: &dyn Drives, disk: &dyn VirtualDisk) -> String {
    step("attaching the disk");
    let before = all(drives);
    disk.attach();
    for _ in 0..40 {
        let new = all(drives).into_iter().find(|drive| {
            before
                .iter()
                .all(|b| b.identity.path != drive.identity.path)
        });
        if let Some(new) = new {
            return new.identity.path;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("no disk appeared: {:#?}", all(drives));
}

/// Waits until the drive `path` has one filesystem, called `label`.
fn wait_for_label(drives: &dyn Drives, path: &str, label: &str) -> Drive {
    for _ in 0..40 {
        let drive = drive(drives, path);
        if drive.contents == [label] {
            return drive;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("no {label}: {:#?}", drive(drives, path));
}

/// An image, and what writing it to a drive asks for. It has no whole number
/// of 4096 bytes, as many do not.
pub(crate) struct Image {
    /// The file.
    file: tempfile::NamedTempFile,
    /// What is in it.
    pub bytes: Vec<u8>
}

impl Image {
    /// One of a little more than 20 MiB.
    pub(crate) fn new() -> Self {
        let bytes: Vec<u8> = (0..(20_u32 << 20) + 2048)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let file = tempfile::NamedTempFile::new().expect("a file");
        fs::write(file.path(), &bytes).expect("the image");
        Self { file, bytes }
    }

    /// The request to write it to `drive`.
    pub(crate) fn to(&self, drive: &Drive) -> Request {
        Request::Write {
            image: self.file.path().to_path_buf(),
            sha512: hex::encode(Sha512::digest(&self.bytes)),
            drive: drive.identity.clone()
        }
    }
}

/// The request to make `drive` a normal one called `label`.
fn normal(drive: &Drive, label: &str) -> Request {
    Request::Restore {
        drive: drive.identity.clone(),
        label: label.to_string()
    }
}

/// The start of `disk`'s file, `len` bytes.
pub(crate) fn start(disk: &dyn VirtualDisk, len: usize) -> Vec<u8> {
    let mut bytes = fs::read(disk.file()).expect("the disk's file");
    bytes.truncate(len);
    bytes
}

/// Checks that neither writing nor formatting `drive` begins, because of
/// `why`.
fn is_refused(drives: &dyn Drives, image: &Image, drive: &Drive, why: Refusal) {
    assert_eq!(refusal(drive), Some(why));
    for request in [image.to(drive), normal(drive, "NEVER")] {
        assert_eq!(
            perform(drives, &request, &Job::new()),
            Err(WriteError::Refused(why)),
            "{request:?}"
        );
    }
    // Nor is it opened, should somebody ask for that directly.
    let opened = drives.open_for_writing(&drive.identity);
    assert_eq!(opened.err(), Some(DriveError::NotAllowed));
    let formatted = drives.format(&drive.identity, "NEVER");
    assert_eq!(formatted, Err(DriveError::NotAllowed));
}

/// Checks that the drives of the running system are refused, also when they
/// are USB drives.
pub(crate) fn the_system_is_refused(drives: &dyn Drives) {
    let image = Image::new();
    let system: Vec<Drive> = all(drives)
        .into_iter()
        .filter(|drive| drive.system)
        .collect();
    assert!(!system.is_empty(), "the system is somewhere");
    for drive in system {
        is_refused(drives, &image, &drive, Refusal::System);
        be_a_stick(Some(&drive.identity.path));
        let stick = self::drive(drives, &drive.identity.path);
        assert_eq!(stick.identity.bus, crate::drive::Bus::Usb);
        is_refused(drives, &image, &stick, Refusal::System);
        be_a_stick(None);
    }
}

/// Does with `disk` all that people do with a stick, and some of what goes
/// wrong.
pub(crate) fn from_first_to_last(drives: &dyn Drives, disk: &dyn VirtualDisk) {
    let image = Image::new();
    let path = attach(drives, disk);
    step("asking about the disks");
    disk.keep_answers();
    println!("{:#?}", all(drives));
    step("refusing it");

    // As it is in the released program. It is not of the system, or that
    // would be the reason: so the system's own drives were found.
    is_refused(drives, &image, &drive(drives, &path), Refusal::Internal);
    assert!(start(disk, 1 << 20) == vec![0; 1 << 20]);

    step("making it a normal drive");
    be_a_stick(Some(&path));
    let stick = drive(drives, &path);
    assert_eq!(refusal(&stick), None);
    assert_eq!(stick.identity.size, (SIZE as u64) << 20);
    assert_eq!(
        perform(drives, &normal(&stick, "BEFORE"), &Job::new()),
        Ok(())
    );
    let named = wait_for_label(drives, &path, "BEFORE");
    assert_eq!(named.identity, stick.identity);

    // An image that is on the drive itself, and a file on it that is open.
    step("using a file on it");
    let own = disk.place("BEFORE").join("own.iso");
    fs::write(&own, b"an image").expect("it can be used for files");
    let listed = drives.list(Some(&own)).expect("the drives");
    for drive in listed {
        assert_eq!(
            drive.holds_image,
            drive.identity == stick.identity,
            "{drive:?}"
        );
    }
    let open = fs::File::open(&own).expect("the file");
    let result = perform(drives, &image.to(&stick), &Job::new());
    assert!(
        matches!(result, Err(WriteError::Drive(DriveError::InUse(_)))),
        "{result:?}"
    );
    drop(open);
    assert_eq!(fs::read(&own).expect("it is still there"), b"an image");

    // The image, compared with the disk's file once the disk is gone.
    step("writing the image");
    let job = Job::new();
    assert_eq!(perform(drives, &image.to(&stick), &job), Ok(()));
    assert_eq!(job.progress().step, Step::Finishing);
    be_a_stick(None);
    disk.detach();
    assert!(start(disk, image.bytes.len()) == image.bytes);

    // Another image than the one that was checked: no computer starts.
    let path = attach(drives, disk);
    step("writing an image that is not the one that was checked");
    be_a_stick(Some(&path));
    let stick = drive(drives, &path);
    let Request::Write {
        image: file,
        drive: wanted,
        ..
    } = image.to(&stick)
    else {
        unreachable!("it is one to write");
    };
    let request = Request::Write {
        image: file,
        sha512: "0".repeat(128),
        drive: wanted
    };
    assert_eq!(
        perform(drives, &request, &Job::new()),
        Err(WriteError::ImageChanged)
    );
    be_a_stick(None);
    disk.detach();
    assert!(start(disk, 1 << 20) == vec![0; 1 << 20]);

    // The image once more, so that a written drive becomes a normal one.
    let path = attach(drives, disk);
    step("writing the image again");
    be_a_stick(Some(&path));
    let stick = drive(drives, &path);
    assert_eq!(perform(drives, &image.to(&stick), &Job::new()), Ok(()));
    be_a_stick(None);
    disk.detach();
    let path = attach(drives, disk);
    step("making the written drive a normal one");
    be_a_stick(Some(&path));
    let stick = drive(drives, &path);
    assert_eq!(perform(drives, &normal(&stick, "USB"), &Job::new()), Ok(()));
    wait_for_label(drives, &path, "USB");
    let note = disk.place("USB").join("note.txt");
    fs::write(&note, b"mine").expect("it can be used for files");
    assert_eq!(fs::read(&note).expect("the file"), b"mine");
    disk.keep_answers();
    be_a_stick(None);
    disk.detach();
}
