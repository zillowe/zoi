//! Disks: listing them, laying one out, and reading a layout the user
//! mounted.
//!
//! A whole disk gets a GPT with, in order: an EFI system partition (UEFI) or
//! a 1 MiB BIOS boot partition (GRUB on BIOS), then `/`, then `/home` when it
//! is separate. `/` (and `/home`) can be LUKS2 volumes. btrfs gets
//! subvolumes for `/`, `/home`, `/var/log`, `/var/cache` and `/.snapshots`,
//! and for the data a rollback of `/` leaves alone ([`BTRFS_SUBVOLUMES`]).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::config::{Bootloader, Filesystem, RaidLevel, Unlock, WholeDisk};
use crate::parttype;
use crate::run::Runner;

/// A disk the installer can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// Device path (`/dev/nvme0n1`).
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Model, if the kernel reports one.
    pub model: String,
    /// Removable (a USB stick).
    pub removable: bool,
    /// How it is attached (`nvme`, `sata`, `usb`, ...).
    pub transport: String
}

impl Disk {
    /// A one-line description: `/dev/sda  500.1 GB  Samsung SSD (sata)`.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut text = format!("{}  {}", self.path, human_size(self.size));
        if !self.model.is_empty() {
            text.push_str("  ");
            text.push_str(&self.model);
        }
        if !self.transport.is_empty() {
            let _ = write!(text, " ({})", self.transport);
        }
        if self.removable {
            text.push_str(" [removable]");
        }
        text
    }
}

/// `bytes` in GB (decimal, as disks are sold).
#[must_use]
pub fn human_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gb = bytes as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1000.0)
    } else {
        format!("{gb:.1} GB")
    }
}

/// `lsblk --json` output.
#[derive(Debug, Deserialize)]
struct Lsblk {
    /// The devices.
    blockdevices: Vec<LsblkDevice>
}

/// One device in `lsblk --json` output.
#[derive(Debug, Deserialize)]
struct LsblkDevice {
    /// Device path.
    path: String,
    /// Size in bytes.
    #[serde(default)]
    size: Option<u64>,
    /// Model.
    #[serde(default)]
    model: Option<String>,
    /// `disk`, `part`, `rom`, `loop`, ...
    #[serde(rename = "type")]
    kind: String,
    /// Removable.
    #[serde(default)]
    rm: bool,
    /// Read-only.
    #[serde(default)]
    ro: bool,
    /// Transport.
    #[serde(default)]
    tran: Option<String>,
    /// Where it (or a partition, in `children`) is mounted.
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    /// Partitions and devices built on it.
    #[serde(default)]
    children: Vec<LsblkDevice>
}

impl LsblkDevice {
    /// Every mount point of this device and what is built on it.
    fn all_mountpoints(&self) -> Vec<String> {
        let mut found: Vec<String> =
            self.mountpoints.iter().flatten().cloned().collect();
        for child in &self.children {
            found.extend(child.all_mountpoints());
        }
        found
    }

    /// Devices built on this one that keep it busy without being mounted:
    /// opened LUKS volumes, LVM volumes and RAID arrays.
    fn all_holders(&self) -> Vec<String> {
        let mut found = Vec::new();
        for child in &self.children {
            if child.kind == "crypt"
                || child.kind == "lvm"
                || child.kind.starts_with("raid")
            {
                found.push(format!("{} ({})", child.path, child.kind));
            }
            found.extend(child.all_holders());
        }
        found
    }
}

/// Mount points of a live system's own medium (dracut's dmsquash-live,
/// archiso, Debian live).
const LIVE_MOUNTS: &[&str] =
    &["/run/initramfs/live", "/run/archiso", "/run/live", "/cdrom"];

/// A whole disk and what is using it, for the checks before installing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskUse {
    /// The disk.
    pub disk: Disk,
    /// It is read-only.
    pub read_only: bool,
    /// Where it or something on it is mounted (`[SWAP]` for swap in use).
    pub mountpoints: Vec<String>,
    /// Opened LUKS volumes, LVM volumes and RAID arrays on it, and what
    /// else keeps it busy ([`HELD`]).
    pub holders: Vec<String>
}

/// The holder of a disk the kernel says is in use, where lsblk names none:
/// it shows a btrfs on several disks as mounted from one of them, and an
/// imported ZFS pool not at all.
pub const HELD: &str = "a filesystem or pool on several disks";

/// Whether something in the kernel holds the disk `device`, or a partition
/// of it: it cannot be opened exclusively then. Without root it cannot tell.
#[cfg(target_os = "linux")]
fn held(device: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_EXCL)
        .open(device)
        .is_err_and(|e| e.raw_os_error() == Some(nix::libc::EBUSY))
}

/// Only Linux is asked.
#[cfg(not(target_os = "linux"))]
fn held(_device: &str) -> bool {
    false
}

impl DiskUse {
    /// Whether nothing uses it and it can be written.
    #[must_use]
    pub fn is_free(&self) -> bool {
        !self.read_only
            && self.mountpoints.is_empty()
            && self.holders.is_empty()
    }

    /// Whether it holds the medium the live system started from.
    #[must_use]
    pub fn is_live_medium(&self) -> bool {
        self.mountpoints
            .iter()
            .any(|m| LIVE_MOUNTS.iter().any(|live| m.starts_with(live)))
    }
}

/// Parses `lsblk -J -b -o PATH,SIZE,MODEL,TYPE,RM,RO,TRAN,MOUNTPOINTS`
/// output into every whole disk and what uses it.
///
/// # Errors
///
/// Returns an error if the output is not lsblk's JSON.
pub fn parse_disk_use(json: &str) -> Result<Vec<DiskUse>> {
    let lsblk: Lsblk = serde_json::from_str(json).context("parsing lsblk")?;
    Ok(lsblk
        .blockdevices
        .into_iter()
        .filter(|d| d.kind == "disk")
        .map(|d| DiskUse {
            read_only: d.ro,
            mountpoints: d.all_mountpoints(),
            holders: d.all_holders(),
            disk: Disk {
                path: d.path,
                size: d.size.unwrap_or(0),
                model: d.model.unwrap_or_default().trim().to_string(),
                removable: d.rm,
                transport: d.tran.unwrap_or_default()
            }
        })
        .collect())
}

/// Parses lsblk output (as [`parse_disk_use`]) into the disks an
/// installation can go to: writable whole disks nothing uses (which leaves
/// out the live system's own medium).
///
/// # Errors
///
/// Returns an error if the output is not lsblk's JSON.
pub fn parse_disks(json: &str) -> Result<Vec<Disk>> {
    Ok(parse_disk_use(json)?
        .into_iter()
        .filter(DiskUse::is_free)
        .map(|d| d.disk)
        .collect())
}

/// `lsblk` output for [`parse_disk_use`].
fn lsblk_json() -> Result<String> {
    Runner::query(
        "lsblk",
        &[
            "--json",
            "--bytes",
            "--tree",
            "-o",
            "PATH,SIZE,MODEL,TYPE,RM,RO,TRAN,MOUNTPOINTS"
        ]
    )
}

/// Every whole disk and what uses it.
///
/// # Errors
///
/// Returns an error if `lsblk` fails.
pub fn disk_use() -> Result<Vec<DiskUse>> {
    let mut disks = parse_disk_use(&lsblk_json()?)?;
    for disk in &mut disks {
        if disk.is_free() && held(&disk.disk.path) {
            disk.holders.push(HELD.to_string());
        }
    }
    Ok(disks)
}

/// The disks an installation can go to.
///
/// # Errors
///
/// Returns an error if `lsblk` fails.
pub fn list_disks() -> Result<Vec<Disk>> {
    Ok(disk_use()?
        .into_iter()
        .filter(DiskUse::is_free)
        .map(|d| d.disk)
        .collect())
}

/// Checks, right before `devices` are changed, that each is a writable disk
/// nothing uses.
///
/// # Errors
///
/// Returns an error if one is not, or if that cannot be found out.
pub(crate) fn ensure_free(runner: &Runner, devices: &[&str]) -> Result<()> {
    if runner.dry_run() {
        return Ok(());
    }
    let free = list_disks().context("finding out which disks are in use")?;
    for device in devices {
        if !free.iter().any(|d| d.path == *device) {
            return Err(anyhow!(
                "{device} is in use (something on it is mounted or open) or \
                 is not a writable disk"
            ));
        }
    }
    Ok(())
}

/// Writes the partition table of `device` to the log before it is changed:
/// `sfdisk` can put it back from that.
pub(crate) fn log_table(runner: &mut Runner, device: &str) {
    if runner.dry_run() {
        return;
    }
    // A disk without a table has nothing to keep.
    if let Ok(dump) = Runner::query("sfdisk", &["--dump", device]) {
        runner.log(&format!("the partition table of {device} until now:"));
        for line in dump.lines() {
            runner.log(&format!("   | {line}"));
        }
    }
}

/// The PARTUUIDs of the partitions on `device`; none when it has no table.
fn partition_uuids(runner: &Runner, device: &str) -> Vec<String> {
    if runner.dry_run() {
        return Vec::new();
    }
    Runner::query("sfdisk", &["--json", device])
        .and_then(|json| crate::beside::parse_sfdisk(&json))
        .map(|table| {
            table
                .partitions
                .into_iter()
                .filter_map(|part| part.uuid)
                .collect()
        })
        .unwrap_or_default()
}

/// The path of partition `number` on `disk`: `/dev/sda2`, but
/// `/dev/nvme0n1p2` when the disk name ends in a digit, and `-part2` behind
/// one of udev's links (in a review for another machine).
#[must_use]
pub fn partition_path(disk: &str, number: u32) -> String {
    if disk.starts_with("/dev/disk/") {
        format!("{disk}-part{number}")
    } else if disk.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{disk}p{number}")
    } else {
        format!("{disk}{number}")
    }
}

/// A filesystem of the installed system, for `/etc/fstab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedFs {
    /// What to mount: `UUID=...` or `/dev/mapper/root`.
    pub device: String,
    /// Where, in the installed system (`/`, `/home`).
    pub mount: String,
    /// Filesystem type.
    pub fstype: String,
    /// Mount options.
    pub options: String
}

/// A LUKS volume the installed system unlocks at boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuksVolume {
    /// The UUID of the LUKS partition.
    pub uuid: String,
    /// Its `/dev/mapper` name.
    pub name: String
}

/// A partition that is kept the same as the EFI system partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EspCopy {
    /// The partition.
    pub device: String,
    /// How `system.lua` names it: `UUID=...`.
    pub reference: String
}

/// How the EFI system partition is mounted when there are copies of it: the
/// system also starts without it, after its disk failed. What needs it at
/// boot still waits for it.
const REPLACEABLE_ESP: &str = "umask=0077,nofail,x-systemd.device-timeout=10s,\
                               x-systemd.before=local-fs.target";

/// The installation's disks, set up and mounted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    /// The filesystems, `/` first.
    pub filesystems: Vec<MountedFs>,
    /// The root filesystem's device for `root=` (`UUID=...`,
    /// `/dev/mapper/root`, `ZFS=<dataset>` or `/dev/stratis/...`).
    pub root_device: String,
    /// The root filesystem type.
    pub root_fstype: String,
    /// The btrfs subvolume holding `/`, if any.
    pub root_subvolume: Option<String>,
    /// LUKS volumes to unlock at boot.
    pub luks: Vec<LuksVolume>,
    /// Where the FAT boot partition (the ESP on UEFI, Limine's `/boot` on
    /// BIOS) is mounted in the installed system (`/boot` or `/boot/efi`).
    pub esp: Option<String>,
    /// The FAT boot partition's device.
    pub fat_partition: Option<String>,
    /// The disk the system boots from (where GRUB or Limine goes on BIOS).
    pub boot_disk: Option<String>,
    /// The number of its BIOS boot partition, when known.
    pub bios_boot_partition: Option<u32>,
    /// A filesystem is on LVM.
    pub lvm: bool,
    /// The logical volumes are thin.
    pub lvm_thin: bool,
    /// The logical volume holding `/` (`zoios/root`), when the installer
    /// created it.
    pub lvm_root: Option<String>,
    /// What else unlocks the LUKS volumes (enrolled by the installer).
    pub unlock: Unlock,
    /// Where an XBOOTLDR partition (a FAT `/boot` beside a shared ESP) is
    /// mounted in the installed system, when there is one.
    pub xbootldr: Option<String>,
    /// Other systems' EFI loaders on the ESP, for the boot menu.
    pub other_systems: Vec<OtherLoader>,
    /// The EFI system partitions (or Limine's FAT partitions) on a
    /// mirror's other disks, which Zoi keeps the same as the first.
    pub esp_copies: Vec<EspCopy>,
    /// More disks to install the BIOS bootloader to (a RAID set's).
    pub extra_boot_disks: Vec<String>,
    /// The PARTUUIDs of the partitions that were on the erased disks: what
    /// the firmware remembers of them is gone.
    pub erased_partitions: Vec<String>,
    /// The UUIDs of the mdadm arrays to assemble at boot.
    pub md_uuids: Vec<String>,
    /// `/etc/mdadm.conf` for the new system.
    pub md_conf: Option<String>,
    /// `/etc/crypttab` for the new system: a swap partition encrypted with a
    /// random key.
    pub crypttab: Option<String>,
    /// The UUID of the Stratis pool holding `/`, started at boot, when the
    /// installer created one.
    pub stratis_pool: Option<String>
}

/// Another system's EFI loader on the ESP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherLoader {
    /// The menu title (`Windows Boot Manager`, `fedora`).
    pub title: String,
    /// The loader's path on the ESP (`/EFI/fedora/shimx64.efi`).
    pub path: String,
    /// systemd-boot finds it by itself (Windows on the same ESP).
    pub found_by_systemd_boot: bool
}

impl OtherLoader {
    /// The system it starts, as people call it (`Windows`).
    #[must_use]
    pub fn system(&self) -> &str {
        self.title
            .strip_suffix(" Boot Manager")
            .unwrap_or(&self.title)
    }
}

/// The UUID of the filesystem or LUKS header on `device`; a placeholder in
/// a dry run, where nothing was created.
pub(crate) fn uuid_of(runner: &Runner, device: &str) -> Result<String> {
    if runner.dry_run() {
        return Ok(format!("<UUID of {device}>"));
    }
    let uuid = Runner::query("blkid", &["-s", "UUID", "-o", "value", device])?
        .trim()
        .to_string();
    if uuid.is_empty() {
        return Err(anyhow!("{device} has no UUID"));
    }
    Ok(uuid)
}

/// The btrfs subvolumes created, and where they are mounted. Snapshots of
/// `/` leave out the others. Zoi's records (`/var/lib/zoi`), `/etc` and
/// `/opt` are not among them: they go back together with the packages.
pub const BTRFS_SUBVOLUMES: &[(&str, &str)] = &[
    ("@", "/"),
    ("@home", "/home"),
    ("@log", "/var/log"),
    ("@cache", "/var/cache"),
    ("@snapshots", "/.snapshots"),
    ("@srv", "/srv"),
    // Not `@root`, which other distributions call the subvolume of `/`.
    ("@roothome", "/root"),
    ("@machines", "/var/lib/machines"),
    ("@containers", "/var/lib/containers"),
    ("@libvirt", "/var/lib/libvirt/images")
];

/// The subvolumes with people's data beside `@home`: replacing a system
/// keeps those there are.
pub const BTRFS_DATA_SUBVOLUMES: &[&str] =
    &["@srv", "@machines", "@containers", "@libvirt"];

/// The btrfs subvolume holding a swap file, and where it is mounted: its
/// own, so snapshots of `/` leave the swap file out.
pub const BTRFS_SWAP_SUBVOLUME: (&str, &str) = ("@swap", "/swap");

/// The btrfs subvolumes to create, with [`BTRFS_SWAP_SUBVOLUME`] when a
/// swap file goes on it.
#[must_use]
pub fn btrfs_subvolumes(swap_file: bool) -> Vec<(&'static str, &'static str)> {
    let mut list = BTRFS_SUBVOLUMES.to_vec();
    if swap_file {
        list.push(BTRFS_SWAP_SUBVOLUME);
    }
    list
}

/// The mode of the directory mounted at `mount`, when others may not read
/// it: a new subvolume can be read by everyone.
fn subvolume_mode(mount: &str) -> Option<&'static str> {
    match mount {
        "/root" => Some("0750"),
        "/var/lib/machines" => Some("0700"),
        "/var/lib/libvirt/images" => Some("0711"),
        _ => None
    }
}

/// The mount options of the btrfs subvolume `subvolume`, compressed with
/// zstd when `compress`.
#[must_use]
pub fn btrfs_options(subvolume: &str, compress: bool) -> String {
    // Old programs in a snapshot may have holes fixed since: none of them
    // runs as root from there. Booting one mounts it on its own.
    if subvolume == "@snapshots" {
        let compress = if compress { "compress=zstd," } else { "" };
        return format!("subvol={subvolume},{compress}noatime,nosuid,nodev");
    }
    // A swap file is never compressed (it is NOCOW).
    if compress && subvolume != BTRFS_SWAP_SUBVOLUME.0 {
        format!("subvol={subvolume},compress=zstd,noatime")
    } else {
        format!("subvol={subvolume},noatime")
    }
}

/// What a partition the installer creates is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionRole {
    /// The BIOS boot partition (GRUB's or Limine's stage 2).
    BiosBoot,
    /// The EFI system partition.
    Esp,
    /// A FAT `/boot` beside a BIOS boot partition (Limine on BIOS).
    FatBoot,
    /// `/`.
    Root,
    /// `/home`.
    Home,
    /// An LVM physical volume holding `/` (and `/home`).
    Lvm
}

/// A partition the installer creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedPartition {
    /// Its number on the disk.
    pub number: u32,
    /// Its size in MiB; `None` for the rest of the disk.
    pub size_mib: Option<u64>,
    /// The least it needs in MiB, when it takes the rest of the disk.
    pub min_mib: u64,
    /// What it is for.
    pub role: PartitionRole
}

/// The smallest `/` the installer creates, in GiB.
pub const MIN_ROOT_GIB: u64 = 8;

/// The smallest separate `/home` the installer creates, in GiB.
pub const MIN_HOME_GIB: u64 = 1;

/// The LVM volume group the installer creates.
pub const VOLUME_GROUP: &str = "zoios";

/// The sfdisk script of a `/home` disk: one partition.
#[must_use]
pub fn home_disk_script() -> String {
    format!(
        "label: gpt\ntype={}, name=\"home\"\n",
        parttype::sfdisk(parttype::HOME)
    )
}

/// Room GPT needs besides the partitions (its two tables and alignment),
/// in MiB.
const GPT_OVERHEAD_MIB: u64 = 2;

/// How a whole disk is partitioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionPlan {
    /// The sfdisk script.
    pub script: String,
    /// The partitions, in order.
    pub partitions: Vec<PlannedPartition>,
    /// The BIOS boot partition (GRUB's or Limine's stage 2 on BIOS).
    pub bios_boot: Option<u32>,
    /// The FAT partition: the ESP on UEFI, or Limine's `/boot` on BIOS.
    pub fat_boot: Option<u32>,
    /// `/`.
    pub root: u32,
    /// `/home`, when separate.
    pub home: Option<u32>
}

/// Where the FAT partition is mounted in the installed system, if there is
/// one: `/boot` for systemd-boot and Limine, `/boot/efi` for GRUB on UEFI.
#[must_use]
pub fn fat_boot_mount(
    uefi: bool,
    bootloader: Bootloader
) -> Option<&'static str> {
    match (uefi, bootloader) {
        (true, Bootloader::Grub) => Some("/boot/efi"),
        (true, _) | (false, Bootloader::Limine) => Some("/boot"),
        (false, _) => None
    }
}

/// The least the physical volume holding `/` and `/home` of `disk` needs, in
/// MiB. A thin pool takes only [`THIN_POOL_PERCENT`] of it, and has metadata
/// beside it.
pub(crate) fn lvm_min_mib(disk: &WholeDisk) -> u64 {
    let volumes = disk
        .root_size_gib
        .saturating_add(MIN_HOME_GIB)
        .saturating_mul(1024);
    if disk.lvm_thin {
        volumes
            .saturating_mul(100)
            .div_ceil(THIN_POOL_PERCENT)
            .saturating_add(1024)
    } else {
        volumes
    }
}

/// How `disk` is partitioned for `bootloader` on a UEFI (`uefi`) or BIOS
/// machine.
#[must_use]
pub fn partition_plan(
    disk: &WholeDisk,
    uefi: bool,
    bootloader: Bootloader
) -> PartitionPlan {
    let mut script = String::from("label: gpt\n");
    let mut partitions: Vec<PlannedPartition> = Vec::new();
    let separate_home = disk.separate_home && !disk.filesystem.divides_itself();
    let mut add = |script: &mut String,
                   size_mib: Option<u64>,
                   kind: &str,
                   name: &str,
                   role: PartitionRole| {
        let number = u32::try_from(partitions.len()).unwrap_or(0) + 1;
        if let Some(size) = size_mib {
            let _ = write!(script, "size={size}MiB, ");
        }
        let _ = writeln!(script, "type={kind}, name=\"{name}\"");
        let min_mib = match role {
            PartitionRole::Home => MIN_HOME_GIB * 1024,
            PartitionRole::Lvm if separate_home => lvm_min_mib(disk),
            _ => MIN_ROOT_GIB * 1024
        };
        partitions.push(PlannedPartition {
            number,
            size_mib,
            min_mib,
            role
        });
        number
    };
    let mut bios_boot = None;
    let mut fat_boot = None;
    if uefi {
        fat_boot = Some(add(
            &mut script,
            Some(1024),
            &parttype::sfdisk(parttype::ESP),
            "ESP",
            PartitionRole::Esp
        ));
    } else {
        bios_boot = Some(add(
            &mut script,
            Some(1),
            &parttype::sfdisk(parttype::BIOS_BOOT),
            "BIOS boot",
            PartitionRole::BiosBoot
        ));
        if bootloader == Bootloader::Limine {
            // Limine reads only FAT, so /boot is a FAT partition.
            fat_boot = Some(add(
                &mut script,
                Some(1024),
                &parttype::sfdisk(parttype::XBOOTLDR),
                "boot",
                PartitionRole::FatBoot
            ));
        }
    }
    let root;
    let mut home = None;
    if disk.lvm {
        // The logical volumes divide it.
        root = add(
            &mut script,
            None,
            &parttype::sfdisk(parttype::LVM),
            "lvm",
            PartitionRole::Lvm
        );
    } else if separate_home {
        root = add(
            &mut script,
            Some(disk.root_size_gib.saturating_mul(1024)),
            &parttype::sfdisk(parttype::ROOT),
            "root",
            PartitionRole::Root
        );
        home = Some(add(
            &mut script,
            None,
            &parttype::sfdisk(parttype::HOME),
            "home",
            PartitionRole::Home
        ));
    } else {
        root = add(
            &mut script,
            None,
            &parttype::sfdisk(parttype::ROOT),
            "root",
            PartitionRole::Root
        );
    }
    // mdadm's members are RAID partitions, whatever they hold.
    if disk.raid.is_some_and(RaidLevel::is_md) {
        let raid = parttype::sfdisk(parttype::RAID);
        for kind in [parttype::ROOT, parttype::HOME, parttype::LVM] {
            script = script.replace(&parttype::sfdisk(kind), &raid);
        }
    }
    PartitionPlan {
        script,
        partitions,
        bios_boot,
        fat_boot,
        root,
        home
    }
}

impl PartitionPlan {
    /// The smallest disk this plan fits on, in bytes: the fixed sizes, and
    /// the least a partition taking the rest needs.
    #[must_use]
    pub fn required_bytes(&self) -> u64 {
        let mib: u64 = self
            .partitions
            .iter()
            .map(|p| p.size_mib.unwrap_or(p.min_mib))
            .fold(GPT_OVERHEAD_MIB, u64::saturating_add);
        mib.saturating_mul(1024 * 1024)
    }
}

/// Creates a filesystem of type `fs` labelled `label` on `device`.
pub(crate) fn mkfs(
    runner: &mut Runner,
    fs: Filesystem,
    label: &str,
    device: &str
) -> Result<()> {
    match fs {
        Filesystem::Ext4 => {
            runner.run("mkfs.ext4", &["-F", "-L", label, device])
        }
        Filesystem::Btrfs => {
            runner.run("mkfs.btrfs", &["-f", "-L", label, device])
        }
        Filesystem::Xfs => runner.run("mkfs.xfs", &["-f", "-L", label, device]),
        Filesystem::F2fs => {
            runner.run("mkfs.f2fs", &["-f", "-l", label, device])
        }
        Filesystem::Zfs | Filesystem::Stratis => Err(anyhow!(
            "{} is only for a disk the installer lays out itself",
            fs.title()
        ))
    }
}

/// Opens `partition` as LUKS2 volume `name` after formatting it with
/// `passphrase`, the drive encrypting too (or alone) with `opal`. Returns
/// the volume's device and its LUKS details.
pub(crate) fn luks(
    runner: &mut Runner,
    partition: &str,
    name: &str,
    passphrase: &str,
    opal: Option<crate::config::Opal>
) -> Result<(String, LuksVolume)> {
    let format = ["luksFormat", "--type", "luks2", "--batch-mode"];
    if let Some(opal) = opal {
        // Without --key-file each is a line: the passphrase, then the
        // drive's administrator password. How good they are was said when
        // they were typed.
        let args = [
            &format[..],
            &["--force-password", crate::opal::option(opal), partition]
        ]
        .concat();
        let lines = format!("{passphrase}\n{passphrase}\n");
        runner.run_with_secret("cryptsetup", &args, &lines)?;
    } else {
        let args = [&format[..], &["--key-file=-", partition]].concat();
        runner.run_with_secret("cryptsetup", &args, passphrase)?;
    }
    runner.run_with_secret(
        "cryptsetup",
        &["open", "--key-file=-", partition, name],
        passphrase
    )?;
    let uuid = uuid_of(runner, partition)?;
    Ok((
        format!("/dev/mapper/{name}"),
        LuksVolume {
            uuid,
            name: name.to_string()
        }
    ))
}

/// Enrolls `unlock` (a FIDO2 key) into the LUKS volume on `partition`,
/// which `passphrase` opens. A TPM2 is enrolled later, once the boot chain
/// it is sealed to is in place.
pub(crate) fn enroll(
    runner: &mut Runner,
    partition: &str,
    unlock: Unlock,
    passphrase: &str
) -> Result<()> {
    if unlock == Unlock::Passphrase {
        return Ok(());
    }
    if unlock == Unlock::Tpm2 {
        // PCR 7 measures the Secure Boot keys: the volume is sealed once
        // they are enrolled and the bootloader is installed
        // (crate::install::seal_tpm2).
        runner.note(&format!(
            "{partition} is sealed to the TPM2 at the end of the installation"
        ));
        return Ok(());
    }
    if unlock == Unlock::Fido2 {
        runner.note("touch the security key when it blinks");
    }
    let mut args = vec!["--unlock-key-file=/dev/stdin"];
    args.extend_from_slice(unlock.enroll_args());
    args.push(partition);
    runner.run_with_secret("systemd-cryptenroll", &args, passphrase)
}

/// The thin pool in [`VOLUME_GROUP`] holding thin logical volumes.
const THIN_POOL: &str = "pool";

/// How much of the volume group's room the thin pool takes, in percent.
const THIN_POOL_PERCENT: u64 = 95;

/// How large the thin `/` and `/home` are, of a pool of `pool` bytes: `/`
/// as asked and `/home` the rest, or all for `/`. Together they are never
/// larger than the pool, which would stop the system when it fills.
fn thin_sizes(
    pool: u64,
    root_gib: u64,
    separate_home: bool
) -> Result<(u64, Option<u64>)> {
    if !separate_home {
        return Ok((pool, None));
    }
    let root = root_gib.saturating_mul(1 << 30);
    pool.checked_sub(root)
        .filter(|home| *home > 0)
        .map(|home| (root, Some(home)))
        .ok_or_else(|| {
            anyhow!("the thin pool has no room for /home beside {root_gib} GiB")
        })
}

/// Makes the thin pool and the thin volumes `root` and `home` in
/// [`VOLUME_GROUP`]. A little of the group stays free, for the pool's
/// metadata to grow.
fn thin_volumes(
    runner: &mut Runner,
    disk: &WholeDisk,
    separate_home: bool
) -> Result<()> {
    let share = format!("{THIN_POOL_PERCENT}%FREE");
    runner.run(
        "lvcreate",
        &[
            "--yes",
            "--type",
            "thin-pool",
            "-l",
            &share,
            "-n",
            THIN_POOL,
            VOLUME_GROUP
        ]
    )?;
    let pool = format!("{VOLUME_GROUP}/{THIN_POOL}");
    let size = if runner.dry_run() {
        (disk.root_size_gib + 1) << 30
    } else {
        let out = Runner::query(
            "lvs",
            &[
                "--noheadings",
                "--nosuffix",
                "--units",
                "b",
                "-o",
                "lv_size",
                &pool
            ]
        )?;
        out.trim()
            .parse()
            .with_context(|| format!("the size of {pool}: '{out}'"))?
    };
    let (root, home) = thin_sizes(size, disk.root_size_gib, separate_home)?;
    for (name, bytes) in [("root", Some(root)), ("home", home)] {
        if let Some(bytes) = bytes {
            let size = format!("{bytes}b");
            runner.run(
                "lvcreate",
                &["--yes", "-V", &size, "--thinpool", &pool, "-n", name]
            )?;
        }
    }
    Ok(())
}

/// Makes `pv` an LVM physical volume in [`VOLUME_GROUP`] holding the
/// logical volume `root` and, with a separate `/home`, `home`. Returns
/// their devices.
fn logical_volumes(
    runner: &mut Runner,
    disk: &WholeDisk,
    pv: &str
) -> Result<(String, Option<String>)> {
    runner.run("pvcreate", &["--yes", pv])?;
    runner.run("vgcreate", &["--yes", VOLUME_GROUP, pv])?;
    let separate_home = disk.separate_home && !disk.filesystem.divides_itself();
    let root_device = format!("/dev/{VOLUME_GROUP}/root");
    let home_device = format!("/dev/{VOLUME_GROUP}/home");
    if disk.lvm_thin {
        thin_volumes(runner, disk, separate_home)?;
        return Ok((root_device, separate_home.then_some(home_device)));
    }
    let root_size = format!("{}G", disk.root_size_gib);
    let size: [&str; 2] = if separate_home {
        ["-L", &root_size]
    } else {
        ["-l", "100%FREE"]
    };
    runner.run(
        "lvcreate",
        &["--yes", size[0], size[1], "-n", "root", VOLUME_GROUP]
    )?;
    let home = if separate_home {
        runner.run(
            "lvcreate",
            &["--yes", "-l", "100%FREE", "-n", "home", VOLUME_GROUP]
        )?;
        Some(home_device)
    } else {
        None
    };
    Ok((root_device, home))
}

/// Erases `disk` and lays it out, mounting the result at `target`. `uefi`
/// and `bootloader` decide the boot partition; `passphrase` encrypts `/`
/// (and `/home`) when the disk asks for it; `swap_file` adds a btrfs
/// subvolume for one.
///
/// # Errors
///
/// Returns an error if the disk is in use or a step fails.
pub fn set_up_whole_disk(
    runner: &mut Runner,
    disk: &WholeDisk,
    uefi: bool,
    bootloader: Bootloader,
    passphrase: Option<&str>,
    swap_file: bool,
    target: &Path
) -> Result<Layout> {
    ensure_free(runner, &disk.disks())?;
    let mut erased_partitions = Vec::new();
    for device in disk.disks() {
        log_table(runner, device);
        erased_partitions.extend(partition_uuids(runner, device));
    }
    let plan = partition_plan(disk, uefi, bootloader);
    // The RAID set's disks, each laid out as the first.
    let mut members = vec![disk.device.as_str()];
    members.extend(disk.raid_disks.iter().map(String::as_str));
    for device in disk.disks() {
        crate::opal::release(runner, device, passphrase)?;
    }
    for device in &members {
        runner.stage(&format!("Partitioning {device}"));
        // Without --force it refuses a disk that is in use after all.
        runner.run("wipefs", &["--all", device])?;
        runner.run_with_input(
            "sfdisk",
            &["--wipe", "always", "--wipe-partitions", "always", device],
            &plan.script
        )?;
    }
    if let Some(home) = &disk.home_disk {
        runner.stage(&format!("Partitioning {home} for /home"));
        runner.run("wipefs", &["--all", home])?;
        runner.run_with_input(
            "sfdisk",
            &["--wipe", "always", "--wipe-partitions", "always", home],
            &home_disk_script()
        )?;
    }
    runner.run("udevadm", &["settle"])?;

    let roots: Vec<String> = members
        .iter()
        .map(|m| partition_path(m, plan.root))
        .collect();
    let homes: Option<Vec<String>> = plan
        .home
        .map(|n| members.iter().map(|m| partition_path(m, n)).collect());
    let mut md = MdArrays::default();
    let (root, root_members, home) = match disk.raid {
        Some(level) if level.is_md() => {
            runner.stage("Creating the RAID arrays");
            let root = md.create(runner, "root", level, &roots)?;
            let home = match &homes {
                Some(parts) => Some(md.create(runner, "home", level, parts)?),
                None => None
            };
            md.scan(runner);
            (root, Vec::new(), home)
        }
        Some(_) => (
            roots.first().cloned().unwrap_or_default(),
            roots.iter().skip(1).cloned().collect(),
            None
        ),
        None => (
            roots.first().cloned().unwrap_or_default(),
            Vec::new(),
            homes.and_then(|h| h.into_iter().next())
        )
    };
    let home =
        home.or_else(|| disk.home_disk.as_ref().map(|d| partition_path(d, 1)));

    let fat_partition = plan.fat_boot.map(|n| partition_path(&disk.device, n));
    let mut fat = Vec::new();
    if let (Some(mount), Some(part)) =
        (fat_boot_mount(uefi, bootloader), &fat_partition)
    {
        fat.push(FatMount {
            device: part.clone(),
            mount: mount.to_string(),
            format: Some(if uefi { "ESP" } else { "BOOT" }),
            esp: true
        });
    }
    // The other disks' ESPs, copies of the first to boot from if it fails,
    // are not mounted.
    let spare_fat: Vec<String> = plan
        .fat_boot
        .map(|n| {
            members
                .iter()
                .skip(1)
                .map(|m| partition_path(m, n))
                .collect()
        })
        .unwrap_or_default();
    let prepared = Prepared {
        root,
        root_members,
        home,
        fat,
        spare_fat
    };
    let mut layout = format_and_mount(
        runner, disk, &prepared, passphrase, swap_file, target
    )?;
    layout.fat_partition = fat_partition;
    layout.boot_disk = Some(disk.device.clone());
    layout.erased_partitions = erased_partitions;
    layout.bios_boot_partition = plan.bios_boot;
    layout.extra_boot_disks =
        members.iter().skip(1).map(ToString::to_string).collect();
    layout.md_uuids = md.uuids;
    layout.md_conf = md.conf;
    Ok(layout)
}

/// The mdadm arrays an installation creates.
#[derive(Debug, Default)]
struct MdArrays {
    /// Their UUIDs, for `rd.md.uuid=`.
    uuids: Vec<String>,
    /// `mdadm --detail --scan` once they exist, for `/etc/mdadm.conf`.
    conf: Option<String>
}

impl MdArrays {
    /// Creates the array `/dev/md/<name>` of `level` from `parts`.
    fn create(
        &mut self,
        runner: &mut Runner,
        name: &str,
        level: RaidLevel,
        parts: &[String]
    ) -> Result<String> {
        let device = format!("/dev/md/{name}");
        let level_arg = format!("--level={}", level.md_level());
        let count = format!("--raid-devices={}", parts.len());
        let name_arg = format!("--name={name}");
        let mut args = vec![
            "--create",
            device.as_str(),
            "--run",
            level_arg.as_str(),
            count.as_str(),
            "--metadata=1.2",
            name_arg.as_str(),
        ];
        args.extend(parts.iter().map(String::as_str));
        runner.run("mdadm", &args)?;
        let uuid = if runner.dry_run() {
            format!("<UUID of {device}>")
        } else {
            let detail =
                Runner::query("mdadm", &["--detail", "--export", &device])?;
            md_uuid(&detail)
                .ok_or_else(|| anyhow!("{device} has no MD_UUID"))?
        };
        self.uuids.push(uuid);
        Ok(device)
    }

    /// Records `mdadm --detail --scan`, for `/etc/mdadm.conf`.
    fn scan(&mut self, runner: &mut Runner) {
        if runner.dry_run() {
            runner
                .note("would record mdadm --detail --scan as /etc/mdadm.conf");
            return;
        }
        self.conf = Runner::query("mdadm", &["--detail", "--scan"]).ok();
    }
}

/// `MD_UUID` in `mdadm --detail --export` output.
#[must_use]
pub fn md_uuid(detail: &str) -> Option<String> {
    detail
        .lines()
        .find_map(|l| l.strip_prefix("MD_UUID="))
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
}

/// A FAT partition of the new system: an ESP, an XBOOTLDR `/boot`, or
/// Limine's `/boot` on BIOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FatMount {
    /// The partition.
    pub device: String,
    /// Where it is mounted in the new system.
    pub mount: String,
    /// The label to format it with; `None` keeps it (a shared ESP).
    pub format: Option<&'static str>,
    /// It is the ESP (or the FAT `/boot` standing in for it): `layout.esp`.
    pub esp: bool
}

/// The block devices an installation formats and mounts, once they exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// What holds `/`: a partition, or a RAID array (encrypted, or made a
    /// physical volume, as the disk configuration says).
    pub root: String,
    /// More devices of a btrfs RAID1 or ZFS mirror (each encrypted alike).
    pub root_members: Vec<String>,
    /// What holds a separate `/home`, if any (a partition, an array, or a
    /// disk of its own).
    pub home: Option<String>,
    /// The FAT partitions.
    pub fat: Vec<FatMount>,
    /// FAT partitions formatted as ESPs but not mounted: the RAID set's
    /// other disks'.
    pub spare_fat: Vec<String>
}

/// Encrypts, divides (LVM), formats and mounts `prepared` at `target` as
/// `disk` says, with a btrfs subvolume for a swap file when `swap_file`.
///
/// # Errors
///
/// Returns an error if a step fails.
pub fn format_and_mount(
    runner: &mut Runner,
    disk: &WholeDisk,
    prepared: &Prepared,
    passphrase: Option<&str>,
    swap_file: bool,
    target: &Path
) -> Result<Layout> {
    let target_str = target.to_string_lossy().into_owned();
    let mut layout = Layout::default();
    let root_partition = prepared.root.clone();
    let home_partition = prepared.home.clone();

    let passphrase = if disk.encrypt {
        Some(
            passphrase
                .ok_or_else(|| anyhow!("disk encryption needs a passphrase"))?
        )
    } else {
        None
    };

    runner.stage("Creating filesystems");
    let luks_name = if disk.lvm { "cryptlvm" } else { "root" };
    let mut root_device = match passphrase {
        Some(secret) => {
            let (device, volume) =
                luks(runner, &root_partition, luks_name, secret, disk.opal)?;
            enroll(runner, &root_partition, disk.unlock, secret)?;
            layout.luks.push(volume);
            device
        }
        None => root_partition.clone()
    };
    if passphrase.is_some() {
        layout.unlock = disk.unlock;
    }
    // A btrfs RAID1's or ZFS mirror's other devices, encrypted alike.
    let mut root_members = Vec::new();
    for (i, member) in prepared.root_members.iter().enumerate() {
        root_members.push(match passphrase {
            Some(secret) => {
                let name = format!("root{}", i + 1);
                let (device, volume) =
                    luks(runner, member, &name, secret, disk.opal)?;
                enroll(runner, member, disk.unlock, secret)?;
                layout.luks.push(volume);
                device
            }
            None => member.clone()
        });
    }
    let mut lvm_home = None;
    if disk.lvm {
        let (root_lv, home_lv) = logical_volumes(runner, disk, &root_device)?;
        root_device = root_lv;
        lvm_home = home_lv;
        layout.lvm = true;
        layout.lvm_thin = disk.lvm_thin;
        layout.lvm_root = Some(format!("{VOLUME_GROUP}/root"));
    }
    let home_device = match (&home_partition, passphrase) {
        (Some(part), Some(secret)) => {
            let (device, volume) =
                luks(runner, part, "home", secret, disk.opal)?;
            enroll(runner, part, disk.unlock, secret)?;
            layout.luks.push(volume);
            Some(device)
        }
        (Some(part), None) => Some(part.clone()),
        (None, _) => lvm_home
    };

    let pool = disk.filesystem.is_pool();
    if pool {
        // The pool is made and mounted in one go, below.
    } else if root_members.is_empty() {
        mkfs(runner, disk.filesystem, "root", &root_device)?;
    } else {
        // btrfs mirrors data and metadata across the devices itself.
        let mut args = vec!["-f", "-L", "root", "-d", "raid1", "-m", "raid1"];
        args.push(&root_device);
        args.extend(root_members.iter().map(String::as_str));
        runner.run("mkfs.btrfs", &args)?;
    }
    if let Some(home) = &home_device {
        mkfs(runner, disk.filesystem, "home", home)?;
    }
    for fat in &prepared.fat {
        if let Some(label) = fat.format {
            runner.run("mkfs.fat", &["-F", "32", "-n", label, &fat.device])?;
        }
    }
    for spare in &prepared.spare_fat {
        runner.run("mkfs.fat", &["-F", "32", "-n", "ESP", spare])?;
        // Without its first disk, a RAID0 has no system to start.
        if disk.raid != Some(RaidLevel::Raid0) {
            layout.esp_copies.push(EspCopy {
                device: spare.clone(),
                reference: format!("UUID={}", uuid_of(runner, spare)?)
            });
        }
    }

    let fs_name = disk.filesystem.name().to_string();
    // An encrypted root is named by its mapper device (the initramfs
    // creates it), a plain one by its filesystem UUID; the pools name theirs.
    let root_ref = if pool || passphrase.is_some() {
        root_device.clone()
    } else {
        format!("UUID={}", uuid_of(runner, &root_device)?)
    };
    layout.root_device.clone_from(&root_ref);
    layout.root_fstype.clone_from(&fs_name);

    runner.stage(&format!("Mounting at {target_str}"));
    if disk.filesystem == Filesystem::Stratis {
        crate::stratis::create(runner, &root_device, target, &mut layout)?;
    } else if disk.filesystem == Filesystem::Zfs {
        let mut devices = vec![root_device.as_str()];
        devices.extend(root_members.iter().map(String::as_str));
        crate::zfs::create(
            runner,
            &devices,
            disk.compress,
            target,
            &mut layout
        )?;
    } else if disk.filesystem == Filesystem::Btrfs {
        mount_btrfs_subvolumes(
            runner,
            &BtrfsRoot {
                device: &root_device,
                reference: &root_ref,
                compress: disk.compress,
                swap_file,
                replace: false,
                elsewhere: if home_device.is_some() {
                    vec!["/home"]
                } else {
                    Vec::new()
                }
            },
            target,
            &mut layout
        )?;
        if let Some(home) = &home_device {
            let dir = format!("{}/home", target_str.trim_end_matches('/'));
            let options = if disk.compress {
                "compress=zstd,noatime"
            } else {
                "noatime"
            };
            runner.run("mkdir", &["-p", &dir])?;
            runner.run("mount", &["-o", options, home, &dir])?;
            let home_ref = if passphrase.is_some() {
                home.clone()
            } else {
                format!("UUID={}", uuid_of(runner, home)?)
            };
            layout.filesystems.push(MountedFs {
                device: home_ref,
                mount: "/home".to_string(),
                fstype: fs_name.clone(),
                options: options.to_string()
            });
        }
    } else {
        runner.run("mount", &[&root_device, &target_str])?;
        layout.filesystems.push(MountedFs {
            device: root_ref,
            mount: "/".to_string(),
            fstype: fs_name.clone(),
            options: "defaults,noatime".to_string()
        });
        if let Some(home) = &home_device {
            let dir = format!("{}/home", target_str.trim_end_matches('/'));
            runner.run("mkdir", &["-p", &dir])?;
            runner.run("mount", &[home, &dir])?;
            let home_ref = if passphrase.is_some() {
                home.clone()
            } else {
                format!("UUID={}", uuid_of(runner, home)?)
            };
            layout.filesystems.push(MountedFs {
                device: home_ref,
                mount: "/home".to_string(),
                fstype: fs_name.clone(),
                options: "defaults,noatime".to_string()
            });
        }
    }

    // Parents first: /boot before /boot/efi.
    let mut fats: Vec<&FatMount> = prepared.fat.iter().collect();
    fats.sort_by_key(|f| f.mount.len());
    for fat in fats {
        let dir = format!("{}{}", target_str.trim_end_matches('/'), fat.mount);
        runner.run("mkdir", &["-p", &dir])?;
        runner.run("mount", &["-o", "umask=0077", &fat.device, &dir])?;
        layout.filesystems.push(MountedFs {
            device: format!("UUID={}", uuid_of(runner, &fat.device)?),
            mount: fat.mount.clone(),
            fstype: "vfat".to_string(),
            options: if layout.esp_copies.is_empty() {
                "umask=0077".to_string()
            } else {
                REPLACEABLE_ESP.to_string()
            }
        });
        if fat.esp {
            layout.esp = Some(fat.mount.clone());
            layout.fat_partition = Some(fat.device.clone());
        } else {
            layout.xbootldr = Some(fat.mount.clone());
        }
    }
    Ok(layout)
}

/// A new btrfs `/` to lay out in subvolumes.
pub(crate) struct BtrfsRoot<'a> {
    /// Its device.
    pub device: &'a str,
    /// How `/etc/fstab` names it.
    pub reference: &'a str,
    /// Compress with zstd.
    pub compress: bool,
    /// Make `@swap` for a swap file.
    pub swap_file: bool,
    /// It holds an old system: its subvolumes are replaced, all but
    /// `@home`, [`BTRFS_DATA_SUBVOLUMES`] and those the installer does not
    /// make.
    pub replace: bool,
    /// Where other filesystems are mounted: no subvolumes for these.
    pub elsewhere: Vec<&'a str>
}

/// Creates the subvolumes of the freshly made btrfs `root` (or replaces an
/// old system's) and mounts them at `target`, adding them to `layout`.
///
/// # Errors
///
/// Returns an error if a step fails.
pub(crate) fn mount_btrfs_subvolumes(
    runner: &mut Runner,
    root: &BtrfsRoot<'_>,
    target: &Path,
    layout: &mut Layout
) -> Result<()> {
    let target_str = target.to_string_lossy().into_owned();
    let mut subvolumes = btrfs_subvolumes(root.swap_file);
    if root.replace {
        runner.run("mount", &["-o", "subvolid=5", root.device, &target_str])?;
        for (subvolume, mount) in btrfs_subvolumes(true) {
            let path = format!("{target_str}/{subvolume}");
            if mount != "/home"
                && !BTRFS_DATA_SUBVOLUMES.contains(&subvolume)
                && (runner.dry_run() || Path::new(&path).exists())
            {
                // With the subvolumes in it: snapshots, and those services
                // make under /var/lib.
                runner.run("btrfs", &["subvolume", "delete", "-R", &path])?;
            }
        }
    } else {
        runner.run("mount", &[root.device, &target_str])?;
    }
    subvolumes.retain(|(_, mount)| !root.elsewhere.contains(mount));
    for (subvolume, mount) in &subvolumes {
        let path = format!("{target_str}/{subvolume}");
        let kept = *mount == "/home"
            || (BTRFS_DATA_SUBVOLUMES.contains(subvolume)
                && Path::new(&path).exists());
        if root.replace && kept {
            continue;
        }
        runner.run("btrfs", &["subvolume", "create", &path])?;
        if let Some(mode) = subvolume_mode(mount) {
            runner.run("chmod", &[mode, &path])?;
        }
    }
    runner.run("umount", &[&target_str])?;
    for (subvolume, mount) in &subvolumes {
        let dir = format!("{}{}", target_str.trim_end_matches('/'), mount);
        let options = btrfs_options(subvolume, root.compress);
        if *mount != "/" {
            runner.run("mkdir", &["-p", &dir])?;
        }
        runner.run("mount", &["-o", &options, root.device, &dir])?;
        layout.filesystems.push(MountedFs {
            device: root.reference.to_string(),
            mount: (*mount).to_string(),
            fstype: "btrfs".to_string(),
            options
        });
    }
    layout.root_subvolume = Some("@".to_string());
    Ok(())
}

/// `findmnt --json` output.
#[derive(Debug, Deserialize)]
struct Findmnt {
    /// The mounts.
    filesystems: Vec<FindmntEntry>
}

/// One mount in `findmnt --json` output.
#[derive(Debug, Deserialize)]
struct FindmntEntry {
    /// Mount point.
    target: String,
    /// Device, with `[/subvolume]` for btrfs subvolumes.
    source: String,
    /// Filesystem type.
    fstype: String,
    /// Mount options.
    #[serde(default)]
    options: String,
    /// Filesystem UUID.
    #[serde(default)]
    uuid: Option<String>,
    /// Mounts below it.
    #[serde(default)]
    children: Vec<FindmntEntry>
}

/// Filesystem types that are not disks (`/proc`, `/run`, ...).
const VIRTUAL_FS: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "tmpfs",
    "efivarfs",
    "cgroup2",
    "securityfs",
    "debugfs",
    "tracefs",
    "fusectl",
    "configfs",
    "overlay",
    "squashfs",
    "autofs",
    "mqueue",
    "hugetlbfs",
    "binfmt_misc",
    "pstore",
    "bpf"
];

/// Mount options not worth keeping in `/etc/fstab` (they are defaults, or
/// change between mounts).
fn fstab_options(options: &str) -> String {
    let kept: Vec<&str> = options
        .split(',')
        .filter(|o| {
            !matches!(*o, "rw" | "relatime" | "seclabel")
                && !o.starts_with("subvolid=")
                && !o.starts_with("space_cache")
        })
        .collect();
    if kept.is_empty() {
        "defaults".to_string()
    } else {
        kept.join(",")
    }
}

/// Reads a layout the user mounted at `target` from `findmnt` JSON,
/// with the device and LUKS details `inspect` finds (`lsblk` and `blkid`
/// queries; replaced in tests).
///
/// # Errors
///
/// Returns an error if nothing is mounted at `target`.
pub fn parse_mounted(
    json: &str,
    target: &Path,
    inspect: &dyn Fn(&str) -> Option<DeviceInfo>
) -> Result<Layout> {
    /// Flattens the mount tree.
    fn walk(entry: FindmntEntry, out: &mut Vec<FindmntEntry>) {
        let mut entry = entry;
        let children = std::mem::take(&mut entry.children);
        out.push(entry);
        for child in children {
            walk(child, out);
        }
    }
    let findmnt: Findmnt =
        serde_json::from_str(json).context("parsing findmnt")?;
    let mut mounts = Vec::new();
    for entry in findmnt.filesystems {
        walk(entry, &mut mounts);
    }
    let target = target.to_string_lossy();
    let target = target.trim_end_matches('/');
    let mut layout = Layout::default();
    // The FAT boot partitions: mount point, device and partition type.
    let mut fat: Vec<(String, String, String)> = Vec::new();
    for mount in mounts {
        if VIRTUAL_FS.contains(&mount.fstype.as_str()) {
            continue;
        }
        let Some(inside) = mount.target.strip_prefix(target) else {
            continue;
        };
        let inside = if inside.is_empty() { "/" } else { inside }.to_string();
        let source = mount.source.split('[').next().unwrap_or(&mount.source);
        let info = inspect(source).unwrap_or_default();
        layout.lvm |= info.lvm;
        let device = if info.luks.is_empty() {
            mount
                .uuid
                .as_ref()
                .map_or_else(|| source.to_string(), |u| format!("UUID={u}"))
        } else {
            // Named by its device path, which exists once the initramfs
            // has opened the LUKS volumes under it.
            for volume in &info.luks {
                if !layout.luks.iter().any(|l| l.uuid == volume.uuid) {
                    layout.luks.push(volume.clone());
                }
            }
            source.to_string()
        };
        if inside == "/" {
            layout.root_device = if mount.fstype == "zfs" {
                format!("ZFS={source}")
            } else {
                device.clone()
            };
            layout.root_fstype.clone_from(&mount.fstype);
            layout.root_subvolume = mount
                .options
                .split(',')
                .find_map(|o| o.strip_prefix("subvol="))
                .map(|s| s.trim_start_matches('/').to_string());
            layout.boot_disk.clone_from(&info.disk);
        }
        if FAT_MOUNTS.contains(&inside.as_str()) && mount.fstype == "vfat" {
            fat.push((
                inside.clone(),
                source.to_string(),
                info.part_type.unwrap_or_default()
            ));
        }
        layout.filesystems.push(MountedFs {
            device,
            mount: inside,
            fstype: mount.fstype.clone(),
            options: fstab_options(&mount.options)
        });
    }
    if layout.root_device.is_empty() {
        return Err(anyhow!(
            "nothing is mounted at {target}: partition the disk (cfdisk, \
             gdisk, parted), create the filesystems and mount the new / \
             there, with the other filesystems under it"
        ));
    }
    // The ESP by its partition type, else by where one usually is.
    let esp = fat
        .iter()
        .find(|(_, _, kind)| parttype::is(kind, parttype::ESP))
        .or_else(|| {
            FAT_MOUNTS
                .iter()
                .find_map(|at| fat.iter().find(|(mount, _, _)| mount == at))
        });
    if let Some((mount, source, _)) = esp {
        layout.esp = Some(mount.clone());
        layout.fat_partition = Some(source.clone());
        // A FAT /boot beside a GRUB ESP is just /boot.
        layout.xbootldr = fat
            .iter()
            .find(|(at, _, kind)| {
                mount == "/efi"
                    && at == "/boot"
                    && parttype::is(kind, parttype::XBOOTLDR)
            })
            .map(|(at, _, _)| at.clone());
    }
    layout.filesystems.sort_by_key(|a| a.mount.len());
    Ok(layout)
}

/// Where a FAT boot partition can be mounted; an ESP whose type is not known
/// is the first of them.
const FAT_MOUNTS: [&str; 3] = ["/boot/efi", "/efi", "/boot"];

/// Why the mounted `layout` cannot start with `bootloader` on a UEFI (`uefi`)
/// or BIOS machine: its boot partitions are missing, or not where the
/// bootloader finds the kernels. With `uki` systemd-boot starts unified
/// kernel images, which are on the ESP itself.
#[must_use]
pub fn mounted_boot_problem(
    layout: &Layout,
    uefi: bool,
    bootloader: Bootloader,
    uki: bool
) -> Option<String> {
    let esp = layout.esp.as_deref();
    if !uefi {
        return (bootloader == Bootloader::Limine && esp != Some("/boot"))
            .then(|| {
                "Limine needs a FAT partition mounted at /boot of the new \
                 system"
                    .to_string()
            });
    }
    let Some(esp) = esp else {
        return Some(
            "no EFI system partition is mounted at /boot, /efi or /boot/efi \
             of the new system"
                .to_string()
        );
    };
    let on_esp = bootloader == Bootloader::SystemdBoot && uki;
    if bootloader == Bootloader::Grub
        || on_esp
        || esp == "/boot"
        || layout.xbootldr.is_some()
    {
        return None;
    }
    Some(format!(
        "{} cannot read the kernels in /boot with the EFI system partition at \
         {esp}: mount that at /boot, or at /efi with a FAT partition of type \
         \"Linux extended boot\" at /boot",
        bootloader.label()
    ))
}

/// What the installer needs to know about a mounted device: what it is
/// built on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The LUKS volumes under it (to unlock at boot).
    pub luks: Vec<LuksVolume>,
    /// It is (or is built on) an LVM logical volume.
    pub lvm: bool,
    /// The whole disk it is on (the first, if several).
    pub disk: Option<String>,
    /// Its own GPT partition type, when it is a partition.
    pub part_type: Option<String>
}

/// A device and what it is built on, in `lsblk --inverse --json` output.
#[derive(Debug, Deserialize)]
struct StackDevice {
    /// Device path.
    path: String,
    /// `part`, `crypt`, `lvm`, `disk`, ...
    #[serde(rename = "type")]
    kind: String,
    /// Its UUID (the LUKS header's, on a LUKS partition).
    #[serde(default)]
    uuid: Option<String>,
    /// Its GPT partition type.
    #[serde(default)]
    parttype: Option<String>,
    /// The devices it is built on.
    #[serde(default)]
    children: Vec<StackDevice>
}

/// `lsblk --inverse --json` output.
#[derive(Debug, Deserialize)]
struct Stack {
    /// The device asked about.
    blockdevices: Vec<StackDevice>
}

/// Reads what a device is built on from
/// `lsblk --inverse --json -p -o PATH,TYPE,UUID,PARTTYPE <device>` output:
/// LUKS volumes (an LV on LUKS, LUKS on a partition), LVM, the disk, and its
/// partition type.
///
/// # Errors
///
/// Returns an error if the output is not lsblk's JSON.
pub fn parse_device_stack(json: &str) -> Result<DeviceInfo> {
    /// Gathers what `device` and everything under it are.
    fn walk(device: &StackDevice, info: &mut DeviceInfo) {
        match device.kind.as_str() {
            "lvm" => info.lvm = true,
            "disk" if info.disk.is_none() => {
                info.disk = Some(device.path.clone());
            }
            "crypt" => {
                let name = Path::new(&device.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                // The LUKS header is on what the volume is opened from.
                let uuid = device.children.iter().find_map(|c| c.uuid.clone());
                if let Some(uuid) = uuid
                    && !info.luks.iter().any(|l| l.uuid == uuid)
                {
                    info.luks.push(LuksVolume { uuid, name });
                }
            }
            _ => {}
        }
        for under in &device.children {
            walk(under, info);
        }
    }
    let stack: Stack =
        serde_json::from_str(json).context("parsing lsblk --inverse")?;
    let mut info = DeviceInfo {
        part_type: stack
            .blockdevices
            .first()
            .and_then(|device| device.parttype.clone()),
        ..Default::default()
    };
    for device in &stack.blockdevices {
        walk(device, &mut info);
    }
    Ok(info)
}

/// Finds out what `device` is built on, with `lsblk`.
#[must_use]
pub fn inspect_device(device: &str) -> Option<DeviceInfo> {
    let json = Runner::query(
        "lsblk",
        &[
            "--inverse",
            "--json",
            "-p",
            "-o",
            "PATH,TYPE,UUID,PARTTYPE",
            device
        ]
    )
    .ok()?;
    parse_device_stack(&json).ok()
}

/// Reads the layout mounted at `target`.
///
/// # Errors
///
/// Returns an error if nothing is mounted there.
pub fn read_mounted(target: &Path) -> Result<Layout> {
    let target_str = target.to_string_lossy();
    let json = Runner::query(
        "findmnt",
        &[
            "--json",
            "-R",
            "-o",
            "TARGET,SOURCE,FSTYPE,OPTIONS,UUID",
            &target_str
        ]
    )
    .map_err(|_| {
        anyhow!(
            "nothing is mounted at {target_str}: mount the new system's / \
             there first"
        )
    })?;
    parse_mounted(&json, target, &inspect_device)
}

/// The mount point the installer works in.
#[must_use]
pub fn default_target() -> PathBuf {
    PathBuf::from("/mnt")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thin_volumes_never_promise_more_than_the_pool_has() {
        let gib = 1 << 30;
        assert_eq!(
            thin_sizes(100 * gib, 40, true).expect("sizes"),
            (40 * gib, Some(60 * gib))
        );
        assert_eq!(
            thin_sizes(100 * gib, 40, false).expect("sizes"),
            (100 * gib, None)
        );
        assert!(thin_sizes(40 * gib, 40, true).is_err());
    }

    #[test]
    fn the_bios_boot_type_is_grubs() {
        // A GUID's first three fields are stored little-endian, the rest as
        // written: GRUB's BIOS boot partition type spells "Hah!IdontNeedEFI".
        let mut bytes = Vec::new();
        for (i, field) in
            parttype::sfdisk(parttype::BIOS_BOOT).split('-').enumerate()
        {
            let mut group: Vec<u8> = (0..field.len())
                .step_by(2)
                .map(|at| {
                    let pair = field.get(at..at + 2).expect("a hex pair");
                    u8::from_str_radix(pair, 16).expect("hex")
                })
                .collect();
            if i < 3 {
                group.reverse();
            }
            bytes.extend(group);
        }
        assert_eq!(bytes, b"Hah!IdontNeedEFI");
    }

    #[test]
    fn a_drive_can_encrypt_too() {
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        for opal in [None, Some(crate::config::Opal::Only)] {
            luks(&mut runner, "/dev/vda2", "root", "secret", opal)
                .expect("steps");
        }
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for step in [
            "--batch-mode --key-file=- /dev/vda2",
            "--batch-mode --force-password --hw-opal-only /dev/vda2"
        ] {
            assert!(log.contains(step), "{log}");
        }
        assert!(!log.contains("secret"), "{log}");
    }

    #[test]
    fn partitions_are_named_after_their_disk() {
        assert_eq!(partition_path("/dev/sda", 2), "/dev/sda2");
        assert_eq!(partition_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(partition_path("/dev/mmcblk0", 3), "/dev/mmcblk0p3");
        assert_eq!(
            partition_path("/dev/disk/by-id/ata-Disk_S1", 2),
            "/dev/disk/by-id/ata-Disk_S1-part2"
        );
    }

    #[test]
    fn only_free_writable_disks_are_offered() {
        let json = r#"{"blockdevices":[
          {"path":"/dev/sda","size":500107862016,"model":"Samsung SSD ","type":"disk","rm":false,"ro":false,"tran":"sata","mountpoints":[null],
           "children":[{"path":"/dev/sda1","size":1,"type":"part","mountpoints":[null]}]},
          {"path":"/dev/sdb","size":16000000000,"model":"USB","type":"disk","rm":true,"ro":false,"tran":"usb","mountpoints":[null],
           "children":[{"path":"/dev/sdb1","size":1,"type":"part","mountpoints":["/run/initramfs/live"]}]},
          {"path":"/dev/sr0","size":1,"type":"rom","rm":true,"ro":true,"mountpoints":[null]},
          {"path":"/dev/loop0","size":1,"type":"loop","rm":false,"ro":true,"mountpoints":["/run/rootfsbase"]}
        ]}"#;
        let disks = parse_disks(json).expect("parses");
        assert_eq!(disks.len(), 1);
        let disk = disks.first().expect("one disk");
        assert_eq!(disk.path, "/dev/sda");
        assert_eq!(disk.describe(), "/dev/sda  500.1 GB  Samsung SSD (sata)");
        let all = parse_disk_use(json).expect("parses");
        let usb = all.get(1).expect("the USB stick");
        assert!(usb.is_live_medium() && !usb.is_free());
        assert!(all.first().is_some_and(|d| !d.is_live_medium()));
    }

    #[test]
    fn opened_volumes_and_swap_keep_a_disk_busy() {
        let json = r#"{"blockdevices":[
          {"path":"/dev/vda","size":1,"type":"disk","mountpoints":[null],
           "children":[{"path":"/dev/vda1","size":1,"type":"part","mountpoints":[null],
             "children":[{"path":"/dev/mapper/old","size":1,"type":"crypt","mountpoints":[null]}]}]},
          {"path":"/dev/vdb","size":1,"type":"disk","mountpoints":[null],
           "children":[{"path":"/dev/vdb1","size":1,"type":"part","mountpoints":["[SWAP]"]}]}
        ]}"#;
        let all = parse_disk_use(json).expect("parses");
        let vda = all.first().expect("vda");
        assert_eq!(vda.holders, ["/dev/mapper/old (crypt)"]);
        let vdb = all.get(1).expect("vdb");
        assert_eq!(vdb.mountpoints, ["[SWAP]"]);
        assert_eq!(parse_disks(json).expect("parses"), []);
    }

    #[test]
    fn partition_scripts_follow_firmware_and_layout() {
        let mut disk = WholeDisk {
            device: "/dev/vda".to_string(),
            filesystem: Filesystem::Ext4,
            separate_home: true,
            root_size_gib: 30,
            encrypt: false,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        };
        let plan = partition_plan(&disk, true, Bootloader::SystemdBoot);
        let script = &plan.script;
        assert!(
            script.starts_with(
                "label: gpt\nsize=1024MiB, \
                 type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
            ),
            "{script}"
        );
        assert!(script.contains("size=30720MiB"), "{script}");
        assert!(script.ends_with("name=\"home\"\n"), "{script}");
        // 1 GiB ESP, 30 GiB /, at least 1 GiB /home, and GPT's own room.
        assert_eq!(plan.required_bytes(), (1024 + 30_720 + 1024 + 2) << 20);
        assert_eq!(
            (plan.fat_boot, plan.root, plan.home),
            (Some(1), 2, Some(3))
        );
        disk.filesystem = Filesystem::Btrfs;
        let plan = partition_plan(&disk, false, Bootloader::Grub);
        assert!(
            plan.script.contains(&parttype::sfdisk(parttype::BIOS_BOOT)),
            "{}",
            plan.script
        );
        assert_eq!((plan.bios_boot, plan.fat_boot), (Some(1), None));
        assert_eq!(plan.home, None, "btrfs keeps /home in a subvolume");
        // Limine on BIOS: its stage 2 partition, then a FAT /boot.
        let plan = partition_plan(&disk, false, Bootloader::Limine);
        assert_eq!(
            (plan.bios_boot, plan.fat_boot, plan.root),
            (Some(1), Some(2), 3)
        );
        assert!(
            plan.script.contains(&parttype::sfdisk(parttype::XBOOTLDR)),
            "{}",
            plan.script
        );
        assert_eq!(fat_boot_mount(false, Bootloader::Limine), Some("/boot"));
        assert_eq!(fat_boot_mount(true, Bootloader::Grub), Some("/boot/efi"));
        assert_eq!(fat_boot_mount(false, Bootloader::Grub), None);
    }

    #[test]
    fn a_device_stack_finds_luks_under_lvm() {
        // An LV on LUKS on a partition, as `lsblk --inverse` shows it.
        let json = r#"{"blockdevices":[
          {"path":"/dev/mapper/vg-root","type":"lvm","uuid":"fs-uuid","children":[
            {"path":"/dev/mapper/cryptlvm","type":"crypt","uuid":"pv-uuid","children":[
              {"path":"/dev/nvme0n1p2","type":"part","uuid":"luks-uuid","children":[
                {"path":"/dev/nvme0n1","type":"disk","uuid":null}]}]}]}]}"#;
        let info = parse_device_stack(json).expect("parses");
        assert!(info.lvm);
        assert_eq!(info.disk.as_deref(), Some("/dev/nvme0n1"));
        assert_eq!(
            info.luks,
            [LuksVolume {
                uuid: "luks-uuid".to_string(),
                name: "cryptlvm".to_string()
            }]
        );
        let plain = r#"{"blockdevices":[{"path":"/dev/sda2","type":"part",
          "uuid":"x","children":[{"path":"/dev/sda","type":"disk"}]}]}"#;
        let info = parse_device_stack(plain).expect("parses");
        assert_eq!((info.lvm, info.luks.len()), (false, 0));
        assert_eq!(info.disk.as_deref(), Some("/dev/sda"));
    }

    #[test]
    fn lvm_takes_one_partition() {
        let disk = WholeDisk {
            device: "/dev/vda".to_string(),
            filesystem: Filesystem::Ext4,
            separate_home: true,
            root_size_gib: 30,
            encrypt: true,
            compress: true,
            lvm: true,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        };
        let plan = partition_plan(&disk, true, Bootloader::SystemdBoot);
        assert_eq!((plan.root, plan.home), (2, None));
        assert!(
            plan.script.contains(&parttype::sfdisk(parttype::LVM)),
            "{}",
            plan.script
        );
        // The ESP, then / and at least 1 GiB of /home in the volume group.
        assert_eq!(plan.required_bytes(), (1024 + 30_720 + 1024 + 2) << 20);
        // A thin pool that takes 95% of the group still has to hold both.
        let thin = WholeDisk {
            lvm_thin: true,
            root_size_gib: 97,
            ..disk
        };
        let plan = partition_plan(&thin, true, Bootloader::SystemdBoot);
        assert!(plan.required_bytes() > 100 << 30);
        let pool = lvm_min_mib(&thin) * 95 / 100;
        assert!(thin_sizes(pool << 20, 97, true).is_ok());
    }

    /// The layout of an ESP and an XBOOTLDR partition mounted by hand, read
    /// in the order `mounts` lists them: mount point and partition type.
    fn mounted(mounts: &[(&str, uuid::Uuid)]) -> Layout {
        let mut json = r#"{"filesystems":[{"target":"/mnt",
          "source":"/dev/vda3","fstype":"ext4","options":"rw","uuid":"a"}"#
            .to_string();
        for (at, _) in mounts {
            let _ = write!(
                json,
                r#",{{"target":"/mnt{at}","source":"/dev{at}",
                "fstype":"vfat","options":"rw","uuid":"b"}}"#
            );
        }
        json.push_str("]}");
        let inspect = |device: &str| {
            let (_, kind) = mounts
                .iter()
                .find(|(at, _)| device == format!("/dev{at}"))?;
            Some(DeviceInfo {
                part_type: Some(kind.to_string()),
                ..Default::default()
            })
        };
        parse_mounted(&json, Path::new("/mnt"), &inspect).expect("layout")
    }

    #[test]
    fn an_esp_mounted_at_efi_needs_a_boot_partition() {
        let both = [("/boot", parttype::XBOOTLDR), ("/efi", parttype::ESP)];
        let mut reversed = both;
        reversed.reverse();
        for mounts in [both, reversed] {
            let layout = mounted(&mounts);
            assert_eq!(layout.esp.as_deref(), Some("/efi"));
            assert_eq!(layout.fat_partition.as_deref(), Some("/dev/efi"));
            assert_eq!(layout.xbootldr.as_deref(), Some("/boot"));
            for boot in [Bootloader::SystemdBoot, Bootloader::Limine] {
                assert_eq!(
                    mounted_boot_problem(&layout, true, boot, false),
                    None
                );
            }
        }
        let layout = mounted(&[("/efi", parttype::ESP)]);
        let problem = |boot, uki| {
            mounted_boot_problem(&layout, true, boot, uki).is_some()
        };
        assert!(problem(Bootloader::SystemdBoot, false));
        assert!(!problem(Bootloader::SystemdBoot, true));
        assert!(problem(Bootloader::Limine, true));
        assert!(!problem(Bootloader::Grub, false));
        let none = mounted(&[]);
        assert!(
            mounted_boot_problem(&none, true, Bootloader::Grub, false)
                .is_some()
        );
        assert_eq!(
            mounted_boot_problem(&none, false, Bootloader::Grub, false),
            None
        );
    }

    #[test]
    fn the_partition_type_is_read_from_lsblk() {
        let json = r#"{"blockdevices":[{"path":"/dev/sda1","type":"part",
          "uuid":"x","parttype":"c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
          "children":[{"path":"/dev/sda","type":"disk","parttype":null}]}]}"#;
        let info = parse_device_stack(json).expect("parses");
        assert!(
            info.part_type
                .is_some_and(|kind| parttype::is(&kind, parttype::ESP))
        );
    }

    #[test]
    fn nothing_in_a_snapshot_runs_as_root() {
        assert_eq!(
            btrfs_options("@snapshots", true),
            "subvol=@snapshots,compress=zstd,noatime,nosuid,nodev"
        );
        assert_eq!(
            btrfs_options("@snapshots", false),
            "subvol=@snapshots,noatime,nosuid,nodev"
        );
        assert!(!btrfs_options("@", true).contains("nosuid"));
    }

    #[test]
    fn a_mounted_layout_is_read_back() {
        let json = r#"{"filesystems":[{"target":"/mnt","source":"/dev/mapper/root[/@]","fstype":"btrfs","options":"rw,relatime,compress=zstd:3,space_cache=v2,subvolid=256,subvol=/@","uuid":"aaaa",
          "children":[
            {"target":"/mnt/boot","source":"/dev/vda1","fstype":"vfat","options":"rw,relatime,fmask=0077","uuid":"BBBB-CCCC"},
            {"target":"/mnt/home","source":"/dev/mapper/root[/@home]","fstype":"btrfs","options":"rw,subvol=/@home","uuid":"aaaa"},
            {"target":"/mnt/proc","source":"proc","fstype":"proc","options":"rw","uuid":null}
          ]}]}"#;
        let inspect = |dev: &str| {
            (dev == "/dev/mapper/root").then(|| DeviceInfo {
                luks: vec![LuksVolume {
                    uuid: "luks-uuid".to_string(),
                    name: "root".to_string()
                }],
                lvm: false,
                disk: Some("/dev/vda".to_string()),
                part_type: None
            })
        };
        let layout =
            parse_mounted(json, Path::new("/mnt"), &inspect).expect("layout");
        assert_eq!(layout.root_device, "/dev/mapper/root");
        assert_eq!(layout.root_subvolume.as_deref(), Some("@"));
        assert_eq!(layout.esp.as_deref(), Some("/boot"));
        assert_eq!(
            layout.luks,
            vec![LuksVolume {
                uuid: "luks-uuid".to_string(),
                name: "root".to_string()
            }]
        );
        let mounts: Vec<&str> = layout
            .filesystems
            .iter()
            .map(|f| f.mount.as_str())
            .collect();
        assert_eq!(mounts, ["/", "/boot", "/home"]);
        let root = layout.filesystems.first().expect("root");
        assert_eq!(root.options, "compress=zstd:3,subvol=/@");
        assert!(
            parse_mounted(r#"{"filesystems":[]}"#, Path::new("/mnt"), &inspect)
                .is_err()
        );
    }
}
