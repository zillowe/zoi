//! What Windows' answers mean, and which drives the running system uses.
//! Only reads what it is given, so that every system can test it.

// Other systems compile this for its tests alone.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::path::Path;

use crate::drive::{Bus, Drive, Identity};

/// Over this size, only a GPT can describe a whole drive.
const MBR_LIMIT: u64 = 2_000_000_000_000;

/// The beginning of a disk's name.
const DISK: &str = r"\\.\PhysicalDrive";

/// The four bytes at `at` as a number.
fn number(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The eight bytes at `at` as a number.
fn long(bytes: &[u8], at: usize) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// What a drive says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct About {
    /// The maker.
    pub vendor: String,
    /// The model.
    pub model: String,
    /// The serial number.
    pub serial: String,
    /// How it is connected.
    pub bus: Bus,
    /// Whether its medium can be taken out.
    pub removable: bool
}

impl About {
    /// Reads a `STORAGE_DEVICE_DESCRIPTOR`.
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        // Where a text begins, or 0 when there is none.
        let text = |at: usize| -> Option<String> {
            let start = usize::try_from(number(bytes, at)?).ok()?;
            if start == 0 {
                return Some(String::new());
            }
            let text = bytes.get(start..).unwrap_or_default();
            let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
            let text = text.get(..end).unwrap_or_default();
            Some(String::from_utf8_lossy(text).trim().to_string())
        };
        Some(Self {
            vendor: text(12)?,
            model: text(16)?,
            serial: text(24)?,
            // BusTypeUsb, BusTypeSd and BusTypeMmc. The last one is also
            // what is soldered in.
            bus: match number(bytes, 28)? {
                7 => Bus::Usb,
                12 => Bus::Card,
                _ => Bus::Other
            },
            removable: *bytes.get(10)? != 0
        })
    }
}

/// The size of a disk's sectors and its own, from a `DISK_GEOMETRY_EX`.
pub(super) fn geometry(bytes: &[u8]) -> Option<(u32, u64)> {
    Some((number(bytes, 20)?, long(bytes, 24)?))
}

/// The number of a disk, from a `STORAGE_DEVICE_NUMBER`.
pub(super) fn device_number(bytes: &[u8]) -> Option<u32> {
    // FILE_DEVICE_DISK: others have numbers of their own.
    (number(bytes, 0)? == 7).then(|| number(bytes, 4)).flatten()
}

/// The numbers of the disks a volume is on, from `VOLUME_DISK_EXTENTS`.
pub(super) fn extents(bytes: &[u8]) -> Option<BTreeSet<u32>> {
    let count = usize::try_from(number(bytes, 0)?).ok()?;
    (0..count)
        .map(|index| number(bytes, index.checked_mul(24)?.checked_add(8)?))
        .collect()
}

/// The path of the disk `number`.
pub(super) fn path(number: u32) -> String {
    format!("{DISK}{number}")
}

/// The number of the disk at `path`.
pub(super) fn number_of(path: &str) -> Option<u32> {
    let digits = path.strip_prefix(DISK)?;
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

/// The numbers of the disks among the names of all devices.
pub(super) fn disk_numbers(names: &[String]) -> BTreeSet<u32> {
    names
        .iter()
        .filter_map(|name| number_of(&format!(r"\\.\{name}")))
        .collect()
}

/// A volume: what Windows can give a letter to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Volume {
    /// Its name, `\\?\Volume{...}` without a backslash at the end.
    pub name: String,
    /// The name of its device, `\Device\HarddiskVolume3`.
    pub device: String,
    /// The disks it is on. None when that cannot be told, as without a
    /// medium.
    pub disks: BTreeSet<u32>,
    /// What it is called.
    pub label: String,
    /// Its filesystem.
    pub filesystem: String
}

/// Something the running system uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Used {
    /// The volume with this name.
    Volume(String),
    /// The device, or a file on it, by the name of the device.
    Device(String),
    /// Nothing of this computer, as on the network.
    Elsewhere,
    /// That cannot be told.
    Unknown
}

/// Where something is mounted, as `GetVolumePathNameW` says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Place {
    /// It is a volume by its own name.
    Volume(String),
    /// A folder, a letter or a server, in the form every function takes.
    Path(String)
}

/// What `place` is. Rust's `canonicalize` puts `\\\\?\\` before every path,
/// which not every function takes.
pub(super) fn place(place: &str) -> Place {
    let Some(rest) = place.strip_prefix(r"\\?\") else {
        return Place::Path(place.to_string());
    };
    if rest.starts_with("Volume{") {
        return Place::Volume(place.to_string());
    }
    Place::Path(match rest.strip_prefix(r"UNC\") {
        Some(server) => format!(r"\\{server}"),
        None => rest.to_string()
    })
}

/// What the page file `name` is on, which `used_by` says of a path.
///
/// Windows calls it `C:\pagefile.sys`, although its documentation promises
/// the name of the device.
pub(super) fn page_file(
    name: &str,
    used_by: impl FnOnce(&Path) -> Used
) -> Used {
    if is_on(name, r"\Device") {
        return Used::Device(name.to_string());
    }
    let path = name.strip_prefix(r"\??\").unwrap_or(name);
    match path.as_bytes() {
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic() => {
            match used_by(Path::new(path)) {
                // No page file is on the network: the letter means something
                // else to this user than to Windows.
                Used::Elsewhere => Used::Unknown,
                used => used
            }
        }
        _ => Used::Unknown
    }
}

/// Whether the file or device `path` is on the device `device`.
fn is_on(path: &str, device: &str) -> bool {
    !device.is_empty()
        && path.get(..device.len()).is_some_and(|start| {
            start.eq_ignore_ascii_case(device)
                && matches!(
                    path.as_bytes().get(device.len()),
                    None | Some(b'\\')
                )
        })
}

/// The disks that `used` is on; `None` when that cannot be told.
fn disks_of(used: &Used, volumes: &[Volume]) -> Option<BTreeSet<u32>> {
    let volume = match used {
        Used::Elsewhere => return Some(BTreeSet::new()),
        Used::Unknown => return None,
        Used::Volume(name) => volumes.iter().find(|volume| {
            volume
                .name
                .eq_ignore_ascii_case(name.trim_end_matches('\\'))
        }),
        Used::Device(path) => {
            volumes.iter().find(|volume| is_on(path, &volume.device))
        }
    };
    volume
        .map(|volume| volume.disks.clone())
        .filter(|disks| !disks.is_empty())
}

/// A disk, as Windows describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Disk {
    /// Its number.
    pub number: u32,
    /// What it says about itself.
    pub about: About,
    /// The size of its sectors; 0 without a medium.
    pub sector: u32,
    /// Its size; 0 without a medium.
    pub size: u64,
    /// Whether it can be written.
    pub writable: bool
}

impl Disk {
    /// Which drive it is. Windows has no number that it gives only once.
    pub(super) fn identity(&self) -> Identity {
        Identity {
            path: path(self.number),
            sequence: None,
            vendor: self.about.vendor.clone(),
            model: self.about.model.clone(),
            serial: self.about.serial.clone(),
            size: self.size,
            bus: self.about.bus
        }
    }
}

/// `disks` with everything that decides whether they may be written.
/// `system` is all that the running system uses, `image` what the image is
/// on.
pub(super) fn judge(
    disks: &[Disk],
    volumes: &[Volume],
    system: &[Used],
    image: Option<&Used>
) -> Vec<Drive> {
    // When it cannot be told what the system uses, it uses everything.
    let system = system
        .iter()
        .map(|used| disks_of(used, volumes))
        .collect::<Option<Vec<_>>>()
        .map(|all| all.into_iter().flatten().collect::<BTreeSet<_>>())
        .filter(|all| !all.is_empty());
    let image = image.map(|image| disks_of(image, volumes));
    disks
        .iter()
        .map(|disk| Drive {
            identity: disk.identity(),
            removable: disk.about.removable || disk.about.bus == Bus::Card,
            read_only: !disk.writable,
            sector: disk.sector,
            system: system
                .as_ref()
                .is_none_or(|numbers| numbers.contains(&disk.number)),
            holds_image: image.as_ref().is_some_and(|numbers| {
                numbers
                    .as_ref()
                    .is_none_or(|numbers| numbers.contains(&disk.number))
            }),
            contents: volumes
                .iter()
                .filter(|v| v.disks.contains(&disk.number))
                .filter(|v| !v.label.is_empty())
                .map(|v| v.label.clone())
                .collect()
        })
        .collect()
}

/// What `diskpart` is told, to make one empty partition called `label` on
/// the disk `number` of `size` bytes. `None` for a label that could be more
/// than one.
///
/// Its commands are the same in every language of Windows.
pub(super) fn diskpart(number: u32, size: u64, label: &str) -> Option<String> {
    // As long as exFAT allows.
    let good = (1..=11).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    let table = if size > MBR_LIMIT { "gpt" } else { "mbr" };
    good.then(|| {
        format!(
            "select disk {number}\r\nclean\r\nconvert {table}\r\ncreate \
             partition primary\r\nformat fs=exfat label={label} \
             quick\r\nassign\r\nexit\r\n"
        )
    })
}

/// Whether the disk `number` has one volume, as [`diskpart`] makes it.
pub(super) fn is_formatted(
    volumes: &[Volume],
    number: u32,
    label: &str
) -> bool {
    let mut on_it = volumes.iter().filter(|v| v.disks.contains(&number));
    on_it.next().is_some_and(|volume| {
        volume.label.eq_ignore_ascii_case(label)
            && volume.filesystem.eq_ignore_ascii_case("exfat")
    }) && on_it.next().is_none()
}

/// Whether `name` can be the end of a pipe's name, as the window makes them:
/// 32 hexadecimal digits.
pub(super) fn is_pipe_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::{Refusal, refusal};

    /// A `STORAGE_DEVICE_DESCRIPTOR` of a drive connected by `bus`.
    fn descriptor(bus: u32, removable: u8) -> Vec<u8> {
        let mut bytes = vec![0; 40];
        let mut put = |at: usize, number: u32| {
            bytes
                .get_mut(at..at + 4)
                .expect("there is room")
                .copy_from_slice(&number.to_le_bytes());
        };
        put(12, 40);
        put(16, 46);
        put(28, bus);
        *bytes.get_mut(10).expect("there is room") = removable;
        bytes.extend(b"Some \0Stick   \0");
        bytes
    }

    #[test]
    fn a_drive_describes_itself() {
        let stick = About::read(&descriptor(7, 1)).expect("whole");
        assert_eq!(stick.vendor, "Some");
        assert_eq!(stick.model, "Stick");
        assert_eq!(stick.serial, "");
        assert_eq!(stick.bus, Bus::Usb);
        assert!(stick.removable);
        for (number, bus) in [
            (12, Bus::Card),
            (13, Bus::Other),
            (17, Bus::Other),
            (11, Bus::Other),
            (0, Bus::Other)
        ] {
            let other = About::read(&descriptor(number, 0)).expect("whole");
            assert_eq!(other.bus, bus, "{number}");
            assert!(!other.removable);
        }
        // Cut off, and with a text beyond the end.
        assert_eq!(About::read(&[0; 20]), None);
        let short = descriptor(7, 1);
        let short = About::read(short.get(..40).expect("the head"));
        assert_eq!(short.expect("whole").model, "");
    }

    /// What Windows Server 2022 said about the disk of a virtual computer,
    /// and about an attached image: the start of a
    /// `STORAGE_DEVICE_DESCRIPTOR`, after which there are only zeros.
    const REAL: [&str; 2] = [
        "280000008c010000000000012800000031000000420000004700000\
         00a0000000000000000000000476f6f676c6520200050657273697374656e74446973\
         6b2020003120202000",
        "280000008c010000000000012800000031000000420000000000000\
         00f00000000000000000000004d73667420202020005669727475616c204469736b20\
         20202000312e3020"
    ];

    #[test]
    fn real_disks_describe_themselves() {
        let read = |text: &str| {
            let mut bytes = hex::decode(text).expect("bytes");
            bytes.resize(396, 0);
            About::read(&bytes).expect("whole")
        };
        let about = |vendor: &str, model: &str| About {
            vendor: vendor.to_string(),
            model: model.to_string(),
            serial: String::new(),
            bus: Bus::Other,
            removable: false
        };
        assert_eq!(
            REAL.map(read),
            [
                about("Google", "PersistentDisk"),
                about("Msft", "Virtual Disk")
            ]
        );
        // The start of the first one's DISK_GEOMETRY_EX, and its
        // STORAGE_DEVICE_NUMBER.
        let bytes = hex::decode(
            "3e260000000000000c000000ff0000003f00000000020000000000c012000000"
        );
        assert_eq!(
            geometry(&bytes.expect("bytes")),
            Some((512, 80_530_636_800))
        );
        let bytes = hex::decode("070000000100000000000000").expect("bytes");
        assert_eq!(device_number(&bytes), Some(1));
    }

    #[test]
    fn page_files_are_found() {
        let used_by = |path: &Path| {
            assert_eq!(path, Path::new(r"C:\pagefile.sys"));
            Used::Volume("it".to_string())
        };
        // As Windows says it, and as it may.
        for name in [r"C:\pagefile.sys", r"\??\C:\pagefile.sys"] {
            let found = page_file(name, used_by);
            assert_eq!(found, Used::Volume("it".to_string()), "{name}");
        }
        let device = r"\Device\HarddiskVolume3\pagefile.sys";
        let found = page_file(device, used_by);
        assert_eq!(found, Used::Device(device.to_string()));
        for name in ["", "pagefile.sys", r"\pagefile.sys", r"\\nas\x", "C:"] {
            assert_eq!(page_file(name, used_by), Used::Unknown, "{name}");
        }
    }

    #[test]
    fn numbers_are_read_where_they_are() {
        let mut bytes = vec![0; 32];
        bytes.splice(20..24, 512_u32.to_le_bytes());
        bytes.splice(24..32, 16_000_000_000_u64.to_le_bytes());
        assert_eq!(geometry(&bytes), Some((512, 16_000_000_000)));
        assert_eq!(bytes.get(..31).and_then(geometry), None);

        let disk = [7_u32, 4, 0].map(u32::to_le_bytes).concat();
        assert_eq!(device_number(&disk), Some(4));
        let cd = [2_u32, 4, 0].map(u32::to_le_bytes).concat();
        assert_eq!(device_number(&cd), None);

        let mut two = vec![0; 56];
        two.splice(0..4, 2_u32.to_le_bytes());
        two.splice(8..12, 1_u32.to_le_bytes());
        two.splice(32..36, 3_u32.to_le_bytes());
        assert_eq!(extents(&two), Some(BTreeSet::from([1, 3])));
        // One that says more than there is.
        assert_eq!(two.get(..32).and_then(extents), None);
    }

    #[test]
    fn only_disks_have_a_number() {
        assert_eq!(number_of(&path(12)), Some(12));
        for name in [
            r"\\.\PhysicalDrive",
            r"\\.\PhysicalDrive+1",
            r"\\.\PhysicalDrive1\x",
            r"\\.\C:"
        ] {
            assert_eq!(number_of(name), None, "{name}");
        }
        let names = ["C:", "PhysicalDrive3", "PhysicalDrive0", "CdRom0"];
        assert_eq!(
            disk_numbers(&names.map(String::from)),
            BTreeSet::from([0, 3])
        );
    }

    /// The volume `number` on `disks`.
    fn volume(number: u32, disks: &[u32], label: &str) -> Volume {
        Volume {
            name: format!(r"\\?\Volume{{{number}}}"),
            device: format!(r"\Device\HarddiskVolume{number}"),
            disks: disks.iter().copied().collect(),
            label: label.to_string(),
            filesystem: "exFAT".to_string()
        }
    }

    /// The disk `number`, connected by `bus`.
    fn disk(number: u32, bus: Bus) -> Disk {
        Disk {
            number,
            about: About {
                vendor: "Some".to_string(),
                model: "Stick".to_string(),
                serial: String::new(),
                bus,
                removable: bus == Bus::Usb
            },
            sector: 512,
            size: 16_000_000_000,
            writable: true
        }
    }

    /// The volumes of a computer: boot files (1) and Windows (12) on its
    /// disk 0, a stick (3), and a reader without a card (4).
    fn volumes() -> Vec<Volume> {
        vec![
            volume(1, &[0], ""),
            volume(12, &[0], "Windows"),
            volume(3, &[1], "PHOTOS"),
            volume(4, &[], ""),
        ]
    }

    /// What its system uses.
    fn system() -> Vec<Used> {
        vec![
            Used::Volume(r"\\?\Volume{12}\".to_string()),
            Used::Device(r"\Device\HarddiskVolume12\pagefile.sys".to_string()),
            Used::Device(r"\Device\HarddiskVolume1".to_string()),
        ]
    }

    /// The numbers of its disks that may be written: 0 is in the computer,
    /// 1 and 2 are sticks.
    fn free(system: &[Used]) -> Vec<Option<u32>> {
        let disks = [disk(0, Bus::Other), disk(1, Bus::Usb), disk(2, Bus::Usb)];
        judge(&disks, &volumes(), system, None)
            .iter()
            .filter(|drive| refusal(drive).is_none())
            .map(|drive| number_of(&drive.identity.path))
            .collect()
    }

    #[test]
    fn a_stick_the_system_uses_is_not_free() {
        assert_eq!(free(&system()), [Some(1), Some(2)]);
        for used in [
            Used::Volume(r"\\?\Volume{3}".to_string()),
            Used::Device(r"\Device\HarddiskVolume3".to_string()),
            Used::Device(r"\device\harddiskvolume3\pagefile.sys".to_string())
        ] {
            let mut system = system();
            system.push(used.clone());
            assert_eq!(free(&system), [Some(2)], "{used:?}");
        }
        // The user's files are on the network.
        let mut fine = system();
        fine.push(Used::Elsewhere);
        assert_eq!(free(&fine), [Some(1), Some(2)]);
    }

    #[test]
    fn when_in_doubt_nothing_is_free() {
        assert_eq!(free(&[]), []);
        assert_eq!(free(&[Used::Elsewhere]), []);
        for used in [
            Used::Unknown,
            // Volumes nobody knows, and one that is on no disk.
            Used::Volume(r"\\?\Volume{9}\".to_string()),
            Used::Device(r"\Device\HarddiskVolume33".to_string()),
            Used::Volume(r"\\?\Volume{4}\".to_string())
        ] {
            let mut system = system();
            system.push(used.clone());
            assert_eq!(free(&system), [], "{used:?}");
        }
    }

    #[test]
    fn a_page_file_that_is_not_found_leaves_nothing_free() {
        let free_with = |letter: Used| {
            let mut system = system();
            system.push(page_file(r"C:\pagefile.sys", |_| letter));
            free(&system)
        };
        let volume = |number| Used::Volume(format!(r"\\?\Volume{{{number}}}\"));
        assert_eq!(free_with(volume(12)), [Some(1), Some(2)]);
        assert_eq!(free_with(volume(3)), [Some(2)]);
        for letter in [Used::Unknown, Used::Elsewhere, volume(9)] {
            assert_eq!(free_with(letter.clone()), [], "{letter:?}");
        }
    }

    #[test]
    fn a_drive_has_all_its_facts() {
        let mut stick = disk(1, Bus::Usb);
        stick.writable = false;
        let mut reader = disk(2, Bus::Usb);
        reader.size = 0;
        let image = Used::Volume(r"\\?\Volume{3}\".to_string());
        let judged = |disk: &Disk, image| {
            judge(std::slice::from_ref(disk), &volumes(), &system(), image)
                .pop()
                .expect("one")
        };
        let drive = judged(&stick, None);
        assert_eq!(refusal(&drive), Some(Refusal::ReadOnly));
        assert_eq!(drive.contents, ["PHOTOS"]);
        assert_eq!(refusal(&judged(&reader, None)), Some(Refusal::Empty));
        let drive = judged(&stick, Some(&image));
        assert_eq!(refusal(&drive), Some(Refusal::HoldsImage));
        assert!(!judged(&reader, Some(&image)).holds_image);
        assert!(judged(&reader, Some(&Used::Unknown)).holds_image);
        assert!(!judged(&reader, Some(&Used::Elsewhere)).holds_image);
    }

    #[test]
    fn diskpart_gets_one_disk_and_one_label() {
        let small = diskpart(3, 16_000_000_000, "USB").expect("a script");
        assert!(small.starts_with("select disk 3\r\nclean\r\nconvert mbr\r\n"));
        assert!(small.contains("format fs=exfat label=USB quick\r\n"));
        let large = diskpart(3, 4_000_000_000_000, "USB").expect("a script");
        assert!(large.contains("convert gpt\r\n"));
        for label in ["", "A B", "A\r\nselect disk 0", "A\"", "TWELVE-CHARS"] {
            assert_eq!(diskpart(3, 1, label), None, "{label}");
        }
        assert!(is_formatted(&volumes(), 1, "photos"));
        assert!(!is_formatted(&volumes(), 1, "USB"));
        assert!(!is_formatted(&volumes(), 2, "USB"));
        // Two volumes: the old ones are still there.
        assert!(!is_formatted(&volumes(), 0, ""));
    }

    #[test]
    fn long_paths_become_plain_ones() {
        let path = |text: &str| Place::Path(text.to_string());
        assert_eq!(place(r"C:\"), path(r"C:\"));
        assert_eq!(place(r"\\?\C:\"), path(r"C:\"));
        assert_eq!(place(r"\\?\UNC\nas\share\"), path(r"\\nas\share\"));
        assert_eq!(
            place(r"\\?\Volume{3}\"),
            Place::Volume(r"\\?\Volume{3}\".to_string())
        );
    }

    #[test]
    fn a_pipe_has_no_other_name() {
        assert!(is_pipe_name(&"0a".repeat(16)));
        for name in ["", "0a", r"..\..\0a0a0a0a0a0a0a0a0a0a0a0a0a"] {
            assert!(!is_pipe_name(name), "{name}");
        }
        assert!(!is_pipe_name(&"g".repeat(32)));
    }
}
