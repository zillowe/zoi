//! Making room for the new system by shrinking a partition of another one
//! (Windows' NTFS, ext4 or btrfs), when it goes beside them.
//!
//! The filesystem is made smaller first, then its partition, whose start,
//! type, name and PARTUUID stay; the new system's partitions go into the
//! room behind it (see [`crate::beside`]). What each filesystem needs is
//! asked of its own tool, before and again when installing, and nothing is
//! changed when the tool finds something wrong: a Windows that is
//! hibernated (which Fast Startup does at each shutdown) or has errors, or a
//! Linux that is hibernated.
//!
//! An installation that stopped after this can be started again with the same
//! setting: a partition that has the size already is left as it is, and so is
//! a filesystem that is small enough for it.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::beside::{DiskDetails, PartitionTable, TablePartition};
use crate::config::Shrink;
use crate::run::Runner;

/// Bytes in a GiB.
const GIB: u64 = 1 << 30;

/// Partitions smaller than this are not offered, in bytes.
const MIN_SIZE: u64 = 10 * GIB;

/// What the filesystem stays smaller than its partition, in bytes: tools
/// round, and it must never be larger.
const MARGIN: u64 = 1 << 20;

/// Where a btrfs is mounted to look at it or shrink it.
const MOUNT: &str = "/run/zoios-installer/shrink";

/// A partition that may be shrunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Its device.
    pub node: String,
    /// How the setting names it.
    pub reference: String,
    /// Its filesystem and label, for people.
    pub what: String,
    /// Its size in GiB, rounded down.
    pub size_gib: u64,
    /// The smallest size it can get in GiB, or why it cannot be shrunk.
    pub min_gib: Result<u64, String>
}

impl Candidate {
    /// The candidate for people.
    #[must_use]
    pub fn describe(&self) -> String {
        let limit = match &self.min_gib {
            Ok(min) => format!("can be as small as {min} GiB"),
            Err(why) => why.clone()
        };
        format!(
            "{} ({}, {} GiB): {limit}",
            self.node, self.what, self.size_gib
        )
    }

    /// Shrinking it to `size_gib` GiB.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be that small.
    pub fn to(&self, size_gib: u64) -> Result<Shrink, String> {
        let min = self.min_gib.clone()?;
        if size_gib < min || size_gib >= self.size_gib {
            return Err(format!(
                "{} is {} GiB, and its new size has to be at least {min} GiB",
                self.node, self.size_gib
            ));
        }
        Ok(Shrink {
            partition: self.reference.clone(),
            size_gib
        })
    }

    /// A new size to suggest: half of the partition for each system, when
    /// its files fit in that.
    #[must_use]
    pub fn suggested_gib(&self) -> u64 {
        let min = self.min_gib.clone().unwrap_or(self.size_gib);
        min.max(self.size_gib / 2)
    }
}

/// The smallest size offered for a filesystem that needs `bytes`, in GiB:
/// with room to go on working.
fn with_room(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 10).div_ceil(GIB) + 2
}

/// The number after `before` in `text`.
fn number_after(text: &str, before: &str) -> Option<u64> {
    let (_, rest) = text.split_once(before)?;
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The bytes the NTFS whose boot sector is `sector` takes, with the copy of
/// that sector behind it.
fn ntfs_size(sector: &[u8]) -> Option<u64> {
    if sector.get(3..11)? != b"NTFS    " {
        return None;
    }
    let bytes = u16::from_le_bytes(sector.get(11..13)?.try_into().ok()?);
    let sectors = u64::from_le_bytes(sector.get(40..48)?.try_into().ok()?);
    sectors.checked_add(1)?.checked_mul(u64::from(bytes))
}

/// Whether an earlier run made the NTFS on `node` fit into `bytes` and
/// stopped before its partition. `ntfsresize` writes the size last, and
/// refuses to run again until Windows has checked the filesystem.
fn ntfs_fits(node: &str, bytes: u64) -> bool {
    use std::io::Read;
    let mut sector = [0; 512];
    std::fs::File::open(node)
        .and_then(|mut file| file.read_exact(&mut sector))
        .is_ok_and(|()| ntfs_size(&sector).is_some_and(|size| size <= bytes))
}

/// Checks that the Windows on `node` was shut down.
fn check_windows(node: &str) -> Result<()> {
    let probe = std::process::Command::new("ntfs-3g.probe")
        .args(["--readwrite", node])
        .output()
        .context("starting ntfs-3g.probe")?;
    match probe.status.code() {
        Some(0) => Ok(()),
        // NTFS_VOLUME_HIBERNATED and NTFS_VOLUME_UNCLEAN_UNMOUNT.
        Some(14 | 15) => bail!(
            "Windows is hibernated or was not shut down properly. Start it, \
             turn Fast Startup off (powercfg /h off as administrator) and \
             shut it down"
        ),
        _ => bail!("Windows' filesystem cannot be written to")
    }
}

/// The bytes an NTFS on `node` needs, or why it cannot be shrunk.
fn ntfs_minimum(node: &str) -> Result<u64> {
    check_windows(node)?;
    let info =
        Runner::query("ntfsresize", &["--info", "--no-progress-bar", node])
            .map_err(|_| {
                anyhow!(
                    "ntfsresize finds errors on it. Run chkdsk /f in Windows, \
                     and shut it down"
                )
            })?;
    number_after(&info, "You might resize at")
        .ok_or_else(|| anyhow!("Windows' filesystem is full"))
}

/// The bytes an ext2, ext3 or ext4 on `node` needs.
fn ext_minimum(node: &str) -> Result<u64> {
    let blocks = Runner::query("resize2fs", &["-P", node])?;
    let blocks = number_after(&blocks, "minimum size of the filesystem:")
        .context("resize2fs gives no minimum size")?;
    let header = Runner::query("dumpe2fs", &["-h", node])?;
    let block = number_after(&header, "Block size:")
        .context("dumpe2fs gives no block size")?;
    Ok(blocks.saturating_mul(block))
}

/// Where Linux systems keep a swap file, from the top of their filesystem
/// (the subvolumes of btrfs are directories there).
const SWAP_FILES: &[&str] = &[
    "swapfile",
    "swap.img",
    "swap/swapfile",
    "@swap/swapfile",
    "@swapfile/swapfile",
    "@/swapfile",
    "@/swap.img",
    "@/swap/swapfile",
    "root/swapfile",
    "root/swap/swapfile"
];

/// Whether the swap area starting with `page` (its first 4 KiB) holds a
/// hibernated system: the kernel changes its signature then.
fn is_hibernation(page: &[u8]) -> bool {
    page.get(4086..4096).is_some_and(|signature| {
        [&b"S1SUSPEND"[..], b"S2SUSPEND", b"ULSUSPEND", b"LINHIB0001"]
            .iter()
            .any(|s| signature.starts_with(s))
    })
}

/// Whether a Linux whose filesystem is mounted at `top` is hibernated in a
/// swap file.
fn hibernated_in(top: &Path) -> bool {
    use std::io::Read;
    SWAP_FILES.iter().any(|name| {
        let path = top.join(name);
        // Not a link, which could lead out of it.
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return false;
        }
        let mut page = [0; 4096];
        std::fs::File::open(&path)
            .and_then(|mut file| file.read_exact(&mut page))
            .is_ok_and(|()| is_hibernation(&page))
    })
}

/// Runs `with` on the filesystem of `node`, mounted without changing
/// anything on it: not even its journal is replayed, which would damage a
/// hibernated system's.
fn mounted<T>(
    node: &str,
    fstype: &str,
    with: impl FnOnce() -> Result<T>
) -> Result<T> {
    let options = if fstype == "btrfs" {
        "ro,rescue=nologreplay,subvolid=5"
    } else {
        "ro,noload"
    };
    std::fs::create_dir_all(MOUNT)?;
    Runner::query("mount", &["-t", fstype, "-o", options, node, MOUNT])?;
    let result = with();
    let unmounted = Runner::query("umount", &[MOUNT]);
    let result = result?;
    unmounted?;
    Ok(result)
}

/// Checks that no Linux on `node` is hibernated in a swap file.
fn check_awake(node: &str, fstype: &str) -> Result<()> {
    // The driver of ext4 is the one for the older ones too.
    let driver = if fstype == "btrfs" { fstype } else { "ext4" };
    if mounted(node, driver, || Ok(hibernated_in(Path::new(MOUNT))))? {
        bail!("the Linux on it is hibernated: start it and shut it down");
    }
    Ok(())
}

/// The bytes a btrfs on `node` needs.
fn btrfs_minimum(node: &str) -> Result<u64> {
    let show = Runner::query("btrfs", &["filesystem", "show", "--raw", node])?;
    if number_after(&show, "Total devices") != Some(1) {
        bail!("its btrfs is on several disks");
    }
    let id = btrfs_device(&show)?;
    let min = mounted(node, "btrfs", || {
        Runner::query(
            "btrfs",
            &["inspect-internal", "min-dev-size", "--id", &id, MOUNT]
        )
    })?;
    number_after(&min, "").context("btrfs gives no minimum size")
}

/// The device id in `btrfs filesystem show`'s output `show`.
fn btrfs_device(show: &str) -> Result<String> {
    number_after(show, "devid")
        .map(|id| id.to_string())
        .context("btrfs names no device")
}

/// The filesystem type and label of `node`.
fn filesystem<'a>(
    details: &'a DiskDetails,
    node: &str
) -> Option<(&'a str, &'a str)> {
    details
        .filesystems
        .iter()
        .find(|(path, _, _)| path == node)
        .map(|(_, fstype, label)| (fstype.as_str(), label.as_str()))
}

/// Whether a filesystem of type `fstype` can be shrunk at all, as far as
/// its type says; `None` when it is not worth naming.
fn by_type(fstype: &str) -> Option<Result<(), String>> {
    match fstype {
        "ntfs" | "ext4" | "ext3" | "ext2" | "btrfs" => Some(Ok(())),
        "BitLocker" => Some(Err("encrypted with BitLocker: shrink it in \
                                 Windows' Disk Management"
            .to_string())),
        "crypto_LUKS" => Some(Err("encrypted: shrink it from its own \
                                   system, or a live one"
            .to_string())),
        "xfs" | "f2fs" => Some(Err(format!("{fstype} cannot be made smaller"))),
        _ => None
    }
}

/// The bytes the filesystem on `node` needs. Reads all of its metadata, so
/// it can take a while on a large one.
fn minimum(details: &DiskDetails, node: &str) -> Result<u64> {
    let fstype = filesystem(details, node).map_or("", |(f, _)| f);
    match by_type(fstype) {
        Some(Ok(())) => {}
        Some(Err(why)) => bail!("{node} is {why}"),
        None => bail!("{node} has no filesystem that can be shrunk")
    }
    if fstype != "ntfs" {
        if crate::beside::hibernated(details).is_some() {
            bail!(
                "a Linux on this disk is hibernated: start it and shut it down"
            );
        }
        check_awake(node, fstype)?;
    }
    match fstype {
        "ntfs" => ntfs_minimum(node),
        "btrfs" => btrfs_minimum(node),
        _ => ext_minimum(node)
    }
}

/// The partitions of `details` that may be shrunk, and those one could
/// expect here, with why not. Reads their filesystems.
#[must_use]
pub fn candidates(details: &DiskDetails) -> Vec<Candidate> {
    let table = &details.table;
    table
        .partitions
        .iter()
        .filter(|p| table.bytes(p.size) >= MIN_SIZE)
        .filter_map(|part| {
            let (fstype, label) = filesystem(details, &part.node)?;
            let min_gib = by_type(fstype)?.and_then(|()| {
                minimum(details, &part.node)
                    .map(with_room)
                    .map_err(|e| format!("{e:#}"))
            });
            let size_gib = table.bytes(part.size) / GIB;
            Some(Candidate {
                node: part.node.clone(),
                reference: crate::manual::reference(part),
                what: if label.is_empty() {
                    fstype.to_string()
                } else {
                    format!("{fstype} \"{label}\"")
                },
                size_gib,
                min_gib: min_gib.and_then(|min| {
                    if min < size_gib {
                        Ok(min)
                    } else {
                        Err("too full to be made smaller".to_string())
                    }
                })
            })
        })
        .collect()
}

/// The partition `shrink` names in `table`, and its new length in sectors:
/// the one it has when it was shrunk before.
///
/// # Errors
///
/// Returns an error if there is none, or it is smaller than that.
pub fn target<'a>(
    table: &'a PartitionTable,
    shrink: &Shrink
) -> Result<(&'a TablePartition, u64)> {
    let part =
        crate::manual::find_in(table, &shrink.partition).ok_or_else(|| {
            anyhow!(
                "{} has no partition {} to shrink",
                table.device,
                shrink.partition
            )
        })?;
    let sectors = shrink.size_gib.saturating_mul(GIB) / table.sectorsize.max(1);
    if sectors == 0 || sectors > part.size {
        bail!(
            "{} is {}, smaller than the {} GiB it is to be shrunk to",
            part.node,
            crate::review::gib(table.bytes(part.size)),
            shrink.size_gib
        );
    }
    Ok((part, sectors))
}

/// The partition `shrink` names in `table`, when it has its new size
/// already: an installation that stopped shrunk it.
#[must_use]
pub fn done<'a>(
    table: &'a PartitionTable,
    shrink: &Shrink
) -> Option<&'a TablePartition> {
    let (part, sectors) = target(table, shrink).ok()?;
    (sectors == part.size).then_some(part)
}

/// `table` once `shrink` is done.
///
/// # Errors
///
/// As [`target`].
pub fn shrunk(
    table: &PartitionTable,
    shrink: &Shrink
) -> Result<PartitionTable> {
    let (part, sectors) = target(table, shrink)?;
    let node = part.node.clone();
    let mut table = table.clone();
    for part in &mut table.partitions {
        if part.node == node {
            part.size = sectors;
        }
    }
    Ok(table)
}

/// Shrinks the partition `shrink` names on the disk of `details`, whose
/// table it returns as it is then.
///
/// # Errors
///
/// Returns an error if the filesystem needs more, or a step fails. Nothing
/// is changed before the filesystem was found to be sound.
pub fn apply(
    runner: &mut Runner,
    details: &DiskDetails,
    shrink: &Shrink
) -> Result<PartitionTable> {
    let table = &details.table;
    let (part, sectors) = target(table, shrink)?;
    let node = part.node.as_str();
    let after = shrunk(table, shrink)?;
    let bytes = table.bytes(sectors);
    if sectors == part.size {
        runner.note(&format!(
            "{node} is {} GiB already: it is not shrunk again",
            shrink.size_gib
        ));
        return Ok(after);
    }
    let fstype = filesystem(details, node).map_or("", |(f, _)| f);
    runner.stage(&format!(
        "Shrinking {node} from {} to {} GiB (this can take long; do not turn \
         the computer off)",
        crate::review::gib(table.bytes(part.size)),
        shrink.size_gib
    ));
    let fits = !runner.dry_run() && fstype == "ntfs" && ntfs_fits(node, bytes);
    if fits {
        check_windows(node)?;
    } else if !runner.dry_run() {
        let needed = minimum(details, node)?;
        if needed.saturating_add(MARGIN) > bytes {
            bail!(
                "{node} needs {}, and cannot be shrunk to {} GiB",
                crate::review::gib(needed),
                shrink.size_gib
            );
        }
    }
    let size = bytes - MARGIN;
    match fstype {
        "ntfs" if fits => runner.note("Its filesystem is small enough already"),
        "ntfs" => {
            // It asks once more before it starts.
            runner.run_with_input(
                "ntfsresize",
                &["--no-progress-bar", "--size", &size.to_string(), node],
                "y\n"
            )?;
        }
        "btrfs" => {
            let id = if runner.dry_run() {
                "1".to_string()
            } else {
                btrfs_device(&Runner::query(
                    "btrfs",
                    &["filesystem", "show", "--raw", node]
                )?)?
            };
            runner.run("mkdir", &["-p", MOUNT])?;
            runner.run(
                "mount",
                &["-t", "btrfs", "-o", "subvolid=5", node, MOUNT]
            )?;
            let resized = runner.run(
                "btrfs",
                &["filesystem", "resize", &format!("{id}:{size}"), MOUNT]
            );
            runner.run("umount", &[MOUNT])?;
            resized?;
        }
        _ => {
            // 1 is that errors were corrected.
            runner.run(
                "sh",
                &["-c", "e2fsck -f -p \"$1\"; [ $? -le 1 ]", "sh", node]
            )?;
            runner.run("resize2fs", &[node, &format!("{}K", size >> 10)])?;
        }
    }
    let number = crate::beside::partition_number(node)
        .ok_or_else(|| anyhow!("{node} has no number"))?;
    runner.run_with_input(
        "sfdisk",
        &[
            "--wipe",
            "never",
            "--wipe-partitions",
            "never",
            "-N",
            &number.to_string(),
            &table.device
        ],
        &format!("size={sectors}\n")
    )?;
    runner.run("udevadm", &["settle"])?;
    if !runner.dry_run() && Path::new(node).exists() {
        let real = Runner::query("blockdev", &["--getsize64", node])?
            .trim()
            .parse::<u64>()
            .context("blockdev's size")?;
        if real != bytes {
            bail!(
                "the kernel still sees {node} at its old size: restart the \
                 live system, and install into the free space"
            );
        }
    }
    Ok(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 512 GiB disk full of Windows.
    fn details() -> DiskDetails {
        DiskDetails {
            table: crate::beside::parse_sfdisk(
                r#"{"partitiontable": {"label": "gpt", "id": "X",
                "device": "/dev/sda", "unit": "sectors", "firstlba": 2048,
                "lastlba": 1073741790, "sectorsize": 512, "partitions": [
                  {"node": "/dev/sda1", "start": 2048, "size": 204800,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"},
                  {"node": "/dev/sda2", "start": 206848,
                   "size": 1072099328,
                   "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
                   "uuid": "ABCD"},
                  {"node": "/dev/sda3", "start": 1072306176,
                   "size": 1433600,
                   "type": "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC"}
                ]}}"#
            )
            .expect("parses"),
            filesystems: vec![(
                "/dev/sda2".to_string(),
                "ntfs".to_string(),
                "Windows".to_string()
            )],
            esp_free: 0,
            esp_files: Vec::new()
        }
    }

    #[test]
    fn the_tools_answers_are_read() {
        let ntfs = "Collecting resizing constraints ...\nYou might resize at \
                    11264000 bytes or 12 MB (freeing 2136 MB).";
        assert_eq!(number_after(ntfs, "You might resize at"), Some(11_264_000));
        assert_eq!(
            number_after("5368709120 bytes (5.00GiB)", ""),
            Some(5 << 30)
        );
        let show = "Label: none  uuid: x\n\tTotal devices 1 FS bytes used \
                    147456\n\tdevid    3 size 107374 used 1 path /dev/sda2";
        assert_eq!(btrfs_device(show).expect("id"), "3");
        assert_eq!(number_after(show, "Total devices"), Some(1));
        assert_eq!(with_room(100 * GIB), 112);
    }

    #[test]
    fn a_hibernated_swap_file_is_found() {
        let dir = tempfile::tempdir().expect("dir");
        let write = |name: &str, signature: &[u8]| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent"))
                .expect("directory");
            let mut page = vec![0; 4086];
            page.extend_from_slice(signature);
            page.resize(8192, 0);
            std::fs::write(path, page).expect("file");
        };
        assert!(!hibernated_in(dir.path()));
        write("@swap/swapfile", b"SWAPSPACE2");
        assert!(!hibernated_in(dir.path()));
        write("@swap/swapfile", b"S1SUSPEND\0");
        assert!(hibernated_in(dir.path()));
        assert!(!is_hibernation(b"S1SUSPEND"));
    }

    #[test]
    fn a_shrunk_partition_only_gets_shorter() {
        let details = details();
        let shrink = Shrink {
            partition: "PARTUUID=abcd".to_string(),
            size_gib: 200
        };
        let after = shrunk(&details.table, &shrink).expect("shrinks");
        let (before, now) = (&details.table.partitions, &after.partitions);
        assert_eq!(before.first(), now.first());
        assert_eq!(before.last(), now.last());
        let part = now.get(1).expect("Windows");
        assert_eq!(part.start, 206_848);
        assert_eq!(after.bytes(part.size), 200 * GIB);
        // An installation that stopped after shrinking starts again.
        let again = shrunk(&after, &shrink).expect("is done");
        assert_eq!(again, after);
        assert_eq!(done(&details.table, &shrink), None);
        assert!(done(&after, &shrink).is_some());
        for size_gib in [0, 600] {
            let shrink = Shrink {
                size_gib,
                ..shrink.clone()
            };
            assert!(shrunk(&details.table, &shrink).is_err());
        }
    }

    #[test]
    fn a_partition_that_has_the_size_is_left_alone() {
        let mut details = details();
        let shrink = Shrink {
            partition: "/dev/sda2".to_string(),
            size_gib: 200
        };
        details.table = shrunk(&details.table, &shrink).expect("shrinks");
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let table = apply(&mut runner, &details, &shrink).expect("done");
        assert_eq!(table, details.table);
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .unwrap_or_default();
        assert!(!log.contains("ntfsresize"), "{log}");
        assert!(!log.contains("sfdisk"), "{log}");
    }

    #[test]
    fn the_size_of_an_ntfs_is_read_from_its_first_sector() {
        let mut sector = vec![0; 512];
        assert_eq!(ntfs_size(&sector), None);
        let mut put = |at: usize, bytes: &[u8]| {
            for (to, from) in sector.iter_mut().skip(at).zip(bytes) {
                *to = *from;
            }
        };
        put(3, b"NTFS    ");
        put(11, &512u16.to_le_bytes());
        put(40, &2047u64.to_le_bytes());
        assert_eq!(ntfs_size(&sector), Some(1 << 20));
        assert_eq!(ntfs_size(b"short"), None);
    }

    #[test]
    fn sizes_are_kept_within_what_fits() {
        let windows = Candidate {
            node: "/dev/sda2".to_string(),
            reference: "PARTUUID=abcd".to_string(),
            what: "ntfs \"Windows\"".to_string(),
            size_gib: 511,
            min_gib: Ok(90)
        };
        assert_eq!(windows.suggested_gib(), 255);
        assert!(windows.to(89).is_err());
        assert!(windows.to(511).is_err());
        assert_eq!(windows.to(90).map(|s| s.size_gib), Ok(90));
        let locked = Candidate {
            min_gib: Err("encrypted with BitLocker".to_string()),
            ..windows
        };
        assert!(locked.to(200).is_err());
        assert!(locked.describe().contains("BitLocker"));
    }

    #[test]
    fn the_filesystem_shrinks_before_its_partition() {
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let shrink = Shrink {
            partition: "/dev/sda2".to_string(),
            size_gib: 200
        };
        for (fstype, first) in [
            ("ntfs", "ntfsresize --no-progress-bar --size 214747316224"),
            ("ext4", "resize2fs /dev/sda2 209714176K"),
            ("btrfs", "btrfs filesystem resize 1:214747316224")
        ] {
            let mut details = details();
            if let Some(fs) = details.filesystems.first_mut() {
                fs.1 = fstype.to_string();
            }
            apply(&mut runner, &details, &shrink).expect("steps");
            let log = std::fs::read_to_string(dir.path().join("install.log"))
                .expect("log");
            let fs = log.rfind(first).unwrap_or_else(|| panic!("{log}"));
            let table = log.rfind("-N 2 /dev/sda").expect("the partition");
            assert!(fs < table, "{log}");
            assert!(log.contains("size=419430400"), "{log}");
        }
    }
}
