//! Which disks the running system uses, from the kernel's own tables.
//!
//! udisks2 has a hint for this, but it goes by how a disk is connected: a USB
//! stick with the running system on it is no system disk to it.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

use crate::drive::Holder;

/// Where the desktops and people mount drives that are not the system's.
/// Whatever is mounted anywhere else makes its disk a system disk.
const MEDIA: [&str; 3] = ["/run/media", "/media", "/mnt"];

/// Whether something mounted at `place` is a drive that people plugged in.
pub(super) fn is_media(place: &Path) -> bool {
    MEDIA.iter().any(|media| place.starts_with(media))
}

/// A mounted filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    /// The number of its device, `major:minor`. A major of 0 is no device.
    number: String,
    /// Where it is mounted.
    place: PathBuf,
    /// Its type.
    kind: String,
    /// What was mounted, often a file in `/dev`.
    source: String
}

/// The mounts and disks, as the kernel tells them now.
#[derive(Debug, Clone)]
pub(super) struct Disks {
    /// `/sys`, or a test's own.
    sys: PathBuf,
    /// `/dev`, or a test's own.
    dev: PathBuf,
    /// The mounts, in the order they were made.
    mounts: Vec<Mount>,
    /// What is swapped to: devices and files.
    swaps: Vec<PathBuf>
}

/// Undoes the kernel's escapes (`\040` is a space).
fn unescape(text: &str) -> PathBuf {
    let bytes = text.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        let escaped = (*byte == b'\\')
            .then(|| text.get(at + 1..at + 4))
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        plain.push(escaped.unwrap_or(*byte));
        at += if escaped.is_some() { 4 } else { 1 };
    }
    OsString::from_vec(plain).into()
}

/// Reads `/proc/self/mountinfo`.
fn read_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            // ID PARENT MAJOR:MINOR ROOT PLACE OPTIONS [MORE] - KIND SOURCE
            let (before, after) = line.split_once(" - ")?;
            let mut before = before.split(' ').skip(2);
            let number = before.next()?.to_string();
            let place = unescape(before.nth(1)?);
            let mut after = after.split(' ');
            Some(Mount {
                number,
                place,
                kind: after.next()?.to_string(),
                source: unescape(after.next()?).to_string_lossy().into_owned()
            })
        })
        .collect()
}

/// Reads `/proc/swaps`.
fn read_swaps(text: &str) -> Vec<PathBuf> {
    text.lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .map(unescape)
        .collect()
}

impl Disks {
    /// Reads the kernel's tables.
    ///
    /// # Errors
    ///
    /// Returns an error if the mounts cannot be read: nothing is known about
    /// any disk then.
    pub(super) fn read(sys: &Path, proc: &Path, dev: &Path) -> Result<Self> {
        let mounts =
            read_mounts(&fs::read_to_string(proc.join("self/mountinfo"))?);
        if mounts.is_empty() {
            return Err(Error::new(ErrorKind::InvalidData, "no mounts"));
        }
        let swaps = match fs::read_to_string(proc.join("swaps")) {
            Ok(text) => read_swaps(&text),
            // A kernel without swap.
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e)
        };
        Ok(Self {
            sys: sys.to_path_buf(),
            dev: dev.to_path_buf(),
            mounts,
            swaps
        })
    }

    /// The names (`sda`) of the disks the running system uses: those of
    /// everything that is mounted but the drives people plugged in, and of
    /// the swap.
    ///
    /// # Errors
    ///
    /// Returns an error if a mounted device cannot be found, or `/` is not
    /// among the mounts: only a part of the system is seen then.
    pub(super) fn of_system(&self) -> Result<BTreeSet<String>> {
        if !self.mounts.iter().any(|m| m.place == Path::new("/")) {
            return Err(Error::new(ErrorKind::NotFound, "nothing is at /"));
        }
        let mut found = BTreeSet::new();
        for mount in &self.mounts {
            if !is_media(&mount.place) {
                self.of_mount(mount, &mut found, 0)?;
            }
        }
        for swap in &self.swaps {
            if swap.starts_with("/dev") {
                self.of_node(swap, &mut found, 0)?;
            } else {
                self.of_path(swap, &mut found, 0)?;
            }
        }
        Ok(found)
    }

    /// The names of the disks the file at `path` is on.
    ///
    /// # Errors
    ///
    /// Returns an error if its device cannot be found.
    pub(super) fn of_file(&self, path: &Path) -> Result<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        self.of_path(&fs::canonicalize(path)?, &mut found, 0)?;
        Ok(found)
    }

    /// Adds the disks the absolute `path` is on.
    fn of_path(
        &self,
        path: &Path,
        found: &mut BTreeSet<String>,
        depth: u8
    ) -> Result<()> {
        // The longest place that has it; of several mounts there, the last
        // one covers the others.
        let mount = self
            .mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.place))
            .max_by_key(|mount| mount.place.components().count());
        match mount {
            Some(mount) => self.of_mount(mount, found, depth),
            None => Ok(())
        }
    }

    /// Adds the disks of `mount`; none for one without a device.
    fn of_mount(
        &self,
        mount: &Mount,
        found: &mut BTreeSet<String>,
        depth: u8
    ) -> Result<()> {
        if !mount.number.starts_with("0:") {
            let link = self.sys.join("dev/block").join(&mount.number);
            let name = name_of(&fs::canonicalize(link)?)?;
            return self.of_name(&name, found, depth);
        }
        // These have several devices, and so a number of their own.
        if matches!(mount.kind.as_str(), "btrfs" | "bcachefs") {
            for device in mount.source.split(':') {
                self.of_node(Path::new(device), found, depth)?;
            }
        }
        Ok(())
    }

    /// Adds the disks of the device file `node`.
    fn of_node(
        &self,
        node: &Path,
        found: &mut BTreeSet<String>,
        depth: u8
    ) -> Result<()> {
        // /dev/mapper/NAME is a link to /dev/dm-N.
        let node = node
            .strip_prefix("/dev")
            .map_or_else(|_| node.to_path_buf(), |rest| self.dev.join(rest));
        self.of_name(&name_of(&fs::canonicalize(node)?)?, found, depth)
    }

    /// Adds the disks of the block device `name`, down through partitions,
    /// encryption, RAID, volume groups and images.
    fn of_name(
        &self,
        name: &str,
        found: &mut BTreeSet<String>,
        depth: u8
    ) -> Result<()> {
        if depth > 16 {
            return Err(Error::other("devices in a circle"));
        }
        let device = fs::canonicalize(self.sys.join("class/block").join(name))?;
        // Every device of a btrfs filesystem that has this one.
        if depth < 8 {
            for other in self.beside_in_btrfs(name) {
                self.of_name(&other, found, depth.max(7) + 1)?;
            }
        }
        if device.join("partition").exists() {
            let disk = name_of(device.parent().unwrap_or(&device))?;
            return self.of_name(&disk, found, depth + 1);
        }
        let below: Vec<String> = fs::read_dir(device.join("slaves"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        for name in &below {
            self.of_name(name, found, depth + 1)?;
        }
        if let Ok(file) = fs::read_to_string(device.join("loop/backing_file")) {
            // A file that cannot be seen from here any more, as a live
            // system's may be, leads nowhere. Its disk stays in use all the
            // same, and is not opened by the kernel for anybody else.
            self.of_path(Path::new(file.trim_end()), found, depth + 1)?;
        } else if below.is_empty() {
            found.insert(name.to_string());
        }
        Ok(())
    }

    /// The other devices of the btrfs filesystem that `name` is in.
    fn beside_in_btrfs(&self, name: &str) -> Vec<String> {
        fs::read_dir(self.sys.join("fs/btrfs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|filesystem| {
                let names: Vec<String> =
                    fs::read_dir(filesystem.path().join("devices"))
                        .ok()?
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect();
                names.iter().any(|n| n == name).then_some(names)
            })
            .flatten()
            .filter(|other| other != name)
            .collect()
    }
}

/// What the system made of the device `name` or its partitions and still
/// uses: of several things on top of each other the uppermost, which has to go
/// first. `None` also for what is not known, or has a strange name.
pub(super) fn holder(sys: &Path, name: &str) -> Option<Holder> {
    held(&sys.join("class/block"), name, 0)
}

/// [`holder`], with the folder of all block devices.
fn held(devices: &Path, name: &str, depth: u8) -> Option<Holder> {
    if depth > 16 {
        return None;
    }
    let device = devices.join(name);
    let names = |folder: &Path| -> BTreeSet<String> {
        fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let parts = names(&device)
        .into_iter()
        .filter(|part| device.join(part).join("partition").exists());
    let holders = names(&device.join("holders"));
    parts
        .chain(holders)
        .find_map(|above| held(devices, &above, depth + 1))
        .or_else(|| what(&device, name))
}

/// What the block device `name` in the folder `device` is, if it is made of
/// others.
fn what(device: &Path, name: &str) -> Option<Holder> {
    // Whoever made the drive chose the names, and they end up in a command.
    let safe = |name: String| {
        let good = |c: char| c.is_ascii_alphanumeric() || "+_.-".contains(c);
        (!name.is_empty() && !name.starts_with('-') && name.chars().all(good))
            .then_some(name)
    };
    if device.join("md").exists() {
        return safe(name.to_string()).map(Holder::Raid);
    }
    let read = |file: &str| fs::read_to_string(device.join("dm").join(file));
    let (kind, name) = (read("uuid").ok()?, read("name").ok()?);
    let name = name.trim_end();
    if kind.starts_with("LVM-") {
        // GROUP-VOLUME, where a dash in either is doubled.
        let group = name.replace("--", "/");
        let group = group.split('-').next()?.replace('/', "-");
        safe(group).map(Holder::Volumes)
    } else if kind.starts_with("CRYPT-") {
        safe(name.to_string()).map(Holder::Encryption)
    } else {
        None
    }
}

/// The last part of `path`.
fn name_of(path: &Path) -> Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| ErrorKind::InvalidInput.into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A computer that is only files: `/sys`, `/proc` and `/dev`.
    struct Computer {
        /// Its files.
        dir: tempfile::TempDir
    }

    impl Computer {
        /// One with `mounts` and `swaps`, as the kernel writes them.
        fn new(mounts: &str, swaps: &str) -> Self {
            let dir = tempfile::tempdir().expect("a folder");
            let made = Self { dir };
            for folder in
                ["sys/class/block", "sys/dev/block", "sys/fs/btrfs", "dev"]
            {
                fs::create_dir_all(made.path(folder)).expect("a folder");
            }
            made.write("proc/self/mountinfo", mounts);
            made.write("proc/swaps", &format!("Filename Type\n{swaps}"));
            made
        }

        /// A path in it.
        fn path(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        /// Writes a file.
        fn write(&self, path: &str, text: &str) {
            let path = self.path(path);
            fs::create_dir_all(path.parent().expect("a folder"))
                .expect("a folder");
            fs::write(path, text).expect("a file");
        }

        /// Adds the block device `path` (`sda/sda1` is a partition) with a
        /// number, on top of the devices `below`.
        fn device(&self, path: &str, number: &str, below: &[&str]) {
            let device = self.path("sys/devices").join(path);
            fs::create_dir_all(device.join("slaves")).expect("a folder");
            let name = name_of(&device).expect("a name");
            if path.contains('/') {
                fs::write(device.join("partition"), "1").expect("a file");
            }
            for other in below {
                fs::write(device.join("slaves").join(other), "")
                    .expect("a file");
            }
            for link in ["class/block", "dev/block"] {
                let name = if link == "dev/block" { number } else { &name };
                symlink(&device, self.path("sys").join(link).join(name))
                    .expect("a link");
            }
            fs::write(self.path("dev").join(name), "").expect("a file");
        }

        /// Its disks.
        fn disks(&self) -> Disks {
            Disks::read(
                &self.path("sys"),
                &self.path("proc"),
                &self.path("dev")
            )
            .expect("its tables")
        }

        /// The disks its system uses.
        fn system(&self) -> Vec<String> {
            self.disks()
                .of_system()
                .expect("they are found")
                .into_iter()
                .collect()
        }
    }

    #[test]
    fn an_encrypted_btrfs_leads_to_its_disks() {
        let computer = Computer::new(
            "45 1 0:34 /root / rw shared:1 - btrfs /dev/mapper/luks-1 rw\n46 \
             45 0:27 / /sys rw - sysfs sysfs rw\n88 45 8:2 / /boot rw - ext4 \
             /dev/sda2 rw\n90 45 8:17 / /run/media/me/PHOTOS rw - vfat \
             /dev/sdb1 rw\n",
            "/dev/nvme0n1p2 partition 1 0 1\n"
        );
        computer.device("sda", "8:0", &[]);
        computer.device("sda/sda2", "8:2", &[]);
        computer.device("sda/sda3", "8:3", &[]);
        computer.device("sdb", "8:16", &[]);
        computer.device("sdb/sdb1", "8:17", &[]);
        computer.device("nvme0n1", "259:0", &[]);
        computer.device("nvme0n1/nvme0n1p2", "259:2", &[]);
        computer.device("dm-0", "253:0", &["sda3"]);
        // The second disk of the same filesystem.
        computer.device("sdc", "8:32", &[]);
        computer.device("sdc/sdc1", "8:33", &[]);
        for name in ["dm-0", "sdc1"] {
            computer.write(&format!("sys/fs/btrfs/uuid/devices/{name}"), "");
        }
        fs::create_dir(computer.path("dev/mapper")).expect("a folder");
        symlink("../dm-0", computer.path("dev/mapper/luks-1")).expect("a link");
        assert_eq!(computer.system(), ["nvme0n1", "sda", "sdc"]);
        // The stick is free, and known to hold what is on it.
        let mut found = BTreeSet::new();
        computer
            .disks()
            .of_path(Path::new("/run/media/me/PHOTOS/a.iso"), &mut found, 0)
            .expect("found");
        assert_eq!(found, BTreeSet::from(["sdb".to_string()]));
    }

    #[test]
    fn what_holds_a_disk_is_named() {
        let computer = Computer::new("", "");
        computer.device("sdb", "8:16", &[]);
        computer.device("sdb/sdb1", "8:17", &[]);
        let holds = |computer: &Computer| holder(&computer.path("sys"), "sdb");
        assert_eq!(holds(&computer), None);
        // Something on `below`, as the device mapper says it.
        let map = |name: &str, below: &str, uuid: &str, called: &str| {
            let of = format!("sys/devices/{name}/dm");
            computer.write(&format!("{of}/uuid"), &format!("{uuid}\n"));
            computer.write(&format!("{of}/name"), &format!("{called}\n"));
            let held = format!("sys/devices/{below}/holders/{name}");
            computer.write(&held, "");
        };
        let volumes = |name: &str| Some(Holder::Volumes(name.to_string()));

        computer.device("dm-0", "253:0", &["sdb1"]);
        map("dm-0", "sdb/sdb1", "CRYPT-LUKS2-1-x", "luks-1");
        let encryption = Holder::Encryption("luks-1".to_string());
        assert_eq!(holds(&computer), Some(encryption));
        // The volumes on it have to go first.
        computer.device("dm-1", "253:1", &["dm-0"]);
        map("dm-1", "dm-0", "LVM-abc", "my--group-root");
        assert_eq!(holds(&computer), volumes("my-group"));
        map("dm-1", "dm-0", "LVM-abc", "vgs-a--b");
        assert_eq!(holds(&computer), volumes("vgs"));
        // Nothing of this belongs in a command.
        map("dm-1", "dm-0", "LVM-abc", "a;reboot-lv");
        map("dm-0", "sdb/sdb1", "CRYPT-LUKS2-1-x", "--x");
        assert_eq!(holds(&computer), None);

        let computer = Computer::new("", "");
        computer.device("sdb", "8:16", &[]);
        computer.device("md127", "9:127", &["sdb"]);
        computer.write("sys/devices/md127/md/level", "raid1");
        computer.write("sys/devices/sdb/holders/md127", "");
        assert_eq!(holds(&computer), Some(Holder::Raid("md127".to_string())));
    }

    #[test]
    fn a_live_system_uses_its_stick() {
        // As Fedora's and Parlex's live images, and one that loads its image
        // through a loop device.
        for place in [
            "/run/initramfs/live",
            "/run/archiso/bootmnt",
            "/run/live/medium",
            "/cdrom"
        ] {
            let computer = Computer::new(
                &format!(
                    "1 1 0:40 / / rw - overlay LiveOS_rootfs rw\n2 1 8:17 / \
                     {place} ro - iso9660 /dev/sdb1 ro\n"
                ),
                ""
            );
            computer.device("sda", "8:0", &[]);
            computer.device("sdb", "8:16", &[]);
            computer.device("sdb/sdb1", "8:17", &[]);
            assert_eq!(computer.system(), ["sdb"], "{place}");
        }
        let computer = Computer::new(
            "1 1 7:0 / / ro - squashfs /dev/loop0 ro\n2 1 8:16 / \
             /mnt/my\\040stick ro - iso9660 /dev/sdb ro\n",
            ""
        );
        computer.device("sdb", "8:16", &[]);
        computer.device("loop0", "7:0", &[]);
        computer.write(
            "sys/devices/loop0/loop/backing_file",
            "/mnt/my stick/LiveOS/squashfs.img\n"
        );
        assert_eq!(computer.system(), ["sdb"]);
    }

    #[test]
    fn a_swap_file_leads_to_its_disk() {
        let computer = Computer::new(
            "1 1 0:40 / / rw - overlay o rw\n2 1 8:17 / /mnt/usb rw - ext4 \
             /dev/sdb1 rw\n",
            "/mnt/usb/swapfile file 1 0 1\n"
        );
        computer.device("sdb", "8:16", &[]);
        computer.device("sdb/sdb1", "8:17", &[]);
        assert_eq!(computer.system(), ["sdb"]);
    }

    #[test]
    fn what_cannot_be_found_is_an_error() {
        let computer =
            Computer::new("1 1 8:2 / / rw - ext4 /dev/sda2 rw\n", "");
        assert!(computer.disks().of_system().is_err());
        let btrfs = Computer::new("1 1 0:34 / / rw - btrfs /dev/sda2 rw\n", "");
        assert!(btrfs.disks().of_system().is_err());
        let empty = Computer::new("", "");
        assert!(
            Disks::read(
                &empty.path("sys"),
                &empty.path("proc"),
                &empty.path("dev")
            )
            .is_err()
        );
    }

    #[test]
    fn escapes_are_undone() {
        assert_eq!(unescape(r"/mnt/a\040b\134"), Path::new(r"/mnt/a b\"));
        assert_eq!(unescape(r"/mnt/\9"), Path::new(r"/mnt/\9"));
    }
}
