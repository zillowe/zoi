//! Writing to a made-up drive: that the right thing is on it, and that each
//! guard holds. Every test here fails when its guard is taken out.

use std::io::Write as _;
use std::path::Path;

use sha2::{Digest as _, Sha512};
use tempfile::NamedTempFile;
use zoi_media::drive::{
    Bus, DriveError, Identity, LARGE, Refusal, choices, refusal
};
use zoi_media::job::{Job, Step};
use zoi_media::testing::{Done, FakeDrives, Fault, stick};
use zoi_media::write::{BLOCK, HEAD, Order, WriteError, flash, restore};

/// One MiB.
const MIB: usize = 1024 * 1024;

/// The path of the drive the tests write to.
const PATH: &str = "/dev/fake-a";

/// An image of `size` bytes, none of them zero, and its checksum.
fn image(size: usize) -> (NamedTempFile, Vec<u8>, String) {
    let bytes: Vec<u8> = (0..size)
        .map(|at| u8::try_from((at / 4096 + at) % 251).unwrap_or(0) + 1)
        .collect();
    let mut file = NamedTempFile::new().expect("a file");
    file.write_all(&bytes).expect("the image");
    let sum = sha512(&bytes);
    (file, bytes, sum)
}

/// The SHA-512 checksum of `bytes`.
fn sha512(bytes: &[u8]) -> String {
    hex::encode(Sha512::digest(bytes))
}

/// A drive of `size` bytes, and which it is.
fn drive(size: usize) -> (FakeDrives, Identity) {
    let drives = FakeDrives::new();
    let stick = stick("a", "SanDisk", "Ultra", size as u64);
    let identity = stick.identity.clone();
    drives.plug(stick);
    (drives, identity)
}

/// Writes `image` to `identity`.
fn write(
    drives: &FakeDrives,
    identity: &Identity,
    image: &Path,
    sha512: &str,
    job: &Job
) -> Result<(), WriteError> {
    let order = Order {
        image,
        sha512,
        drive: identity
    };
    flash(drives, order, job)
}

/// The writes among `done`.
fn writes(done: &[Done]) -> Vec<(u64, usize, bool)> {
    done.iter()
        .filter_map(|d| match d {
            Done::Write(at, len, zero) => Some((*at, *len, *zero)),
            _ => None
        })
        .collect()
}

/// Whether the drive's start is empty, so that no computer starts from it.
fn starts_empty(drives: &FakeDrives) -> bool {
    drives.bytes(PATH, 0, MIB).iter().all(|byte| *byte == 0)
}

#[test]
fn the_whole_image_is_written_and_ejected() {
    // Sizes around the start and the blocks, and one that needs padding as
    // Parlex's do.
    for size in [
        2048,
        MIB,
        MIB + 1,
        MIB + BLOCK,
        MIB + BLOCK + 2048,
        11 * MIB + 2048
    ] {
        let (file, bytes, sum) = image(size);
        // Not a multiple of 4096 either, as real drives sometimes are.
        let (drives, identity) = drive(16 * MIB + 512);
        let job = Job::new();
        write(&drives, &identity, file.path(), &sum, &job)
            .unwrap_or_else(|e| panic!("{size}: {e}"));
        assert_eq!(drives.bytes(PATH, 0, size), bytes, "{size}");
        let rest = size.next_multiple_of(4096) - size;
        assert_eq!(drives.bytes(PATH, size as u64, rest), vec![0; rest]);
        // The old partition table at the end is gone.
        let end = drives.bytes(PATH, (15 * MIB + 512) as u64, MIB);
        assert!(end.iter().all(|byte| *byte == 0), "{size}: the end");
        assert_eq!(drives.done().last(), Some(&Done::Eject));
        assert_eq!(job.progress().step, Step::Finishing);
    }
}

#[test]
fn the_start_is_written_last_and_everything_is_read_back() {
    let (file, _, sum) = image(10 * MIB);
    let (drives, identity) = drive(32 * MIB);
    write(&drives, &identity, file.path(), &sum, &Job::new()).expect("written");
    let done = drives.done();
    let all = writes(&done);
    // Both ends are cleared first.
    assert_eq!(all.first(), Some(&(0, MIB, true)));
    assert_eq!(all.get(1), Some(&((31 * MIB) as u64, MIB, true)));
    // Only the last write touches the start again.
    assert_eq!(all.last(), Some(&(0, MIB, false)));
    assert!(all.iter().skip(2).rev().skip(1).all(|(at, ..)| *at >= HEAD));
    // The rest is kept by the drive before the start is written.
    let start = done
        .iter()
        .rposition(|d| matches!(d, Done::Write(0, _, false)))
        .expect("the start");
    assert_eq!(done.get(start - 1), Some(&Done::Flush));
    assert_eq!(done.get(start + 1), Some(&Done::Flush));
    let read: usize = done
        .iter()
        .skip(start)
        .map(|d| if let Done::Read(_, len) = d { *len } else { 0 })
        .sum();
    assert_eq!(read, 10 * MIB);
}

#[test]
fn a_drive_that_may_not_be_written_is_neither_offered_nor_opened() {
    let (file, _, sum) = image(3 * MIB);
    for (why, change) in [
        (
            Refusal::System,
            (|d| d.system = true) as fn(&mut zoi_media::drive::Drive)
        ),
        (Refusal::Internal, |d| d.identity.bus = Bus::Other),
        (Refusal::HoldsImage, |d| d.holds_image = true),
        (Refusal::ReadOnly, |d| d.read_only = true),
        (Refusal::Sectors, |d| d.sector = 4096),
        (Refusal::Empty, |d| d.identity.size = 0)
    ] {
        let (drives, _) = drive(16 * MIB);
        drives.change(PATH, change);
        let listed =
            zoi_media::drive::Drives::list(&drives, None).expect("the drives");
        let refused = listed.first().expect("the drive").clone();
        assert_eq!(refusal(&refused), Some(why));
        // Not even with the switch for large ones.
        assert!(choices(listed, true).drives.is_empty(), "{why:?}");
        // And if a program asks for it all the same:
        assert_eq!(
            write(&drives, &refused.identity, file.path(), &sum, &Job::new()),
            Err(WriteError::Refused(why))
        );
        assert_eq!(
            restore(&drives, &refused.identity, "USB", &Job::new()),
            Err(WriteError::Refused(why))
        );
        assert_eq!(drives.done(), Vec::new());
    }
}

#[test]
fn another_drive_than_the_confirmed_one_is_not_opened() {
    let (file, _, sum) = image(3 * MIB);
    for change in [
        (|i| i.path = "/dev/fake-b".to_string()) as fn(&mut Identity),
        |i| i.sequence = Some(8),
        |i| i.serial = "other".to_string(),
        |i| i.model = "Extreme".to_string(),
        |i| i.vendor = "Kingston".to_string(),
        |i| i.size += 512,
        |i| i.bus = Bus::Card
    ] {
        let (drives, identity) = drive(16 * MIB);
        drives.change(PATH, |drive| change(&mut drive.identity));
        assert_eq!(
            write(&drives, &identity, file.path(), &sum, &Job::new()),
            Err(WriteError::Changed)
        );
        assert_eq!(
            restore(&drives, &identity, "USB", &Job::new()),
            Err(WriteError::Changed)
        );
        assert_eq!(drives.done(), Vec::new());
    }
}

#[test]
fn what_is_open_must_be_the_confirmed_drive() {
    let (file, _, sum) = image(3 * MIB);
    for change in [
        (|i| i.sequence = Some(8)) as fn(&mut Identity),
        |i| i.serial = "other".to_string(),
        |i| i.size += 512
    ] {
        // It is the right one when it is looked up, and swapped before it
        // is opened.
        let swapped = |restored: bool| {
            let (drives, identity) = drive(16 * MIB);
            let mut other = identity.clone();
            change(&mut other);
            drives.fault(PATH, Fault::BecomesOnOpen(Box::new(other)));
            let result = if restored {
                restore(&drives, &identity, "USB", &Job::new())
            } else {
                write(&drives, &identity, file.path(), &sum, &Job::new())
            };
            assert_eq!(result, Err(WriteError::Changed));
            assert_eq!(drives.done(), [Done::Open(PATH.to_string())]);
        };
        swapped(false);
        swapped(true);
    }
}

#[test]
fn an_image_that_changed_after_the_check_never_starts() {
    let (file, _, _) = image(10 * MIB);
    let (_, _, other) = image(9 * MIB);
    let (drives, identity) = drive(32 * MIB);
    assert_eq!(
        write(&drives, &identity, file.path(), &other, &Job::new()),
        Err(WriteError::ImageChanged)
    );
    assert!(starts_empty(&drives));
    // Its start was never on the drive, not even for a moment.
    assert!(
        writes(&drives.done())
            .iter()
            .all(|(at, _, zero)| *at >= HEAD || *zero)
    );
    assert!(!drives.done().contains(&Done::Eject));
}

#[test]
fn a_drive_that_does_not_keep_the_image_is_found_out() {
    let (file, _, sum) = image(10 * MIB);
    for at in [3, 5 * MIB + 77, 10 * MIB - 1] {
        let (drives, identity) = drive(32 * MIB);
        drives.fault(PATH, Fault::Rot(at as u64));
        assert_eq!(
            write(&drives, &identity, file.path(), &sum, &Job::new()),
            Err(WriteError::ReadBack),
            "at {at}"
        );
        drives.repair(PATH);
        let start = drives.bytes(PATH, 510, 2);
        assert_eq!(start, [0, 0], "it still starts");
    }
}

#[test]
fn stopping_leaves_an_empty_drive() {
    let (file, _, sum) = image(18 * MIB);
    for fault in [
        (|job| Fault::StopAtWrite(0, job)) as fn(Job) -> Fault,
        |job| Fault::StopAtWrite(3, job),
        |job| Fault::StopAtRead(1, job)
    ] {
        let (drives, identity) = drive(32 * MIB);
        let job = Job::new();
        drives.fault(PATH, fault(job.clone()));
        assert_eq!(
            write(&drives, &identity, file.path(), &sum, &job),
            Err(WriteError::Cancelled)
        );
        assert!(starts_empty(&drives));
        assert!(!drives.done().contains(&Done::Eject));
    }
    // Before it began, nothing is touched.
    let (drives, identity) = drive(32 * MIB);
    let job = Job::new();
    job.stop();
    assert_eq!(
        write(&drives, &identity, file.path(), &sum, &job),
        Err(WriteError::Cancelled)
    );
    assert_eq!(writes(&drives.done()), Vec::new());
}

#[test]
fn trouble_with_the_drive_is_told_apart() {
    let (file, _, sum) = image(18 * MIB);
    let result = |fault: Fault| {
        let (drives, identity) = drive(32 * MIB);
        drives.fault(PATH, fault);
        let result = write(&drives, &identity, file.path(), &sum, &Job::new());
        (result, drives)
    };
    for fault in [
        Fault::VanishAtWrite(0),
        Fault::VanishAtWrite(3),
        Fault::VanishAtRead(2)
    ] {
        assert_eq!(result(fault).0, Err(DriveError::Gone.into()));
    }
    let (failed, drives) = result(Fault::FailAtWrite(4));
    assert!(matches!(
        failed,
        Err(WriteError::Drive(DriveError::Failed(_)))
    ));
    assert!(starts_empty(&drives));
    let (refused, drives) = result(Fault::RefuseOpen(DriveError::NotAllowed));
    assert_eq!(refused, Err(DriveError::NotAllowed.into()));
    assert_eq!(writes(&drives.done()), Vec::new());
    // The image is on it all the same.
    result(Fault::NoEject).0.expect("written");
}

#[test]
fn an_image_must_fit() {
    let (file, _, sum) = image(8 * MIB + 1);
    let (drives, identity) = drive(8 * MIB);
    assert!(matches!(
        write(&drives, &identity, file.path(), &sum, &Job::new()),
        Err(WriteError::TooSmall { .. })
    ));
    assert_eq!(drives.done(), Vec::new());
    let (empty, _, sum) = image(0);
    assert!(matches!(
        write(&drives, &identity, empty.path(), &sum, &Job::new()),
        Err(WriteError::Image(_))
    ));
    assert_eq!(drives.done(), Vec::new());
}

#[test]
fn a_restored_drive_is_wiped_and_formatted() {
    let (drives, identity) = drive(16 * MIB);
    restore(&drives, &identity, "USB", &Job::new()).expect("restored");
    assert!(starts_empty(&drives));
    assert_eq!(drives.done().last(), Some(&Done::Format("USB".to_string())));
}

#[test]
fn large_and_external_drives_need_the_switch() {
    let small = stick("a", "SanDisk", "Ultra", 32_000_000_000);
    let large = stick("b", "Samsung", "T7", LARGE + 1);
    let mut disk = stick("c", "WD", "Elements", 100_000_000_000);
    disk.removable = false;
    let mut card = stick("d", "", "SD32G", 32_000_000_000);
    card.identity.bus = Bus::Card;
    let mut locked = stick("e", "Kingston", "DT", 8_000_000_000);
    locked.read_only = true;
    let all = vec![small.clone(), large, disk, card.clone(), locked];
    let few = choices(all.clone(), false);
    assert_eq!(few.drives, [small, card]);
    assert_eq!(few.hidden, 2);
    assert_eq!(few.read_only, ["Kingston DT"]);
    let many = choices(all, true);
    assert_eq!((many.drives.len(), many.hidden), (4, 0));
}
