//! Installing beside other systems, into a disk's free space.
//!
//! As Anaconda's automatic partitioning does with free space, and unlike
//! archinstall (which erases or takes a layout as given), the installer
//! reads the disk's GPT, takes its largest free region and appends the new
//! system's partitions there with `sfdisk --append`; no existing partition
//! is moved or formatted, and one is only resized when asked, to make that
//! room (see [`crate::shrink`]). Only UEFI machines are handled: every
//! system then starts from the EFI system partition, which is shared.
//!
//! The ESP is reused: as `/boot` when it has room for kernels (1 GiB free),
//! else at `/efi` beside a new 1 GiB XBOOTLDR partition holding `/boot`
//! (systemd-boot and Limine read both), or at `/boot/efi` with GRUB, which
//! keeps `/boot` on the root filesystem. The other systems' EFI loaders found
//! on the ESP go into the boot menu: systemd-boot lists Windows by itself and
//! gets entries for the others; GRUB and Limine get a chainloading entry
//! for each. A Limine already on the ESP is another system's: a second one
//! would replace it, so then another bootloader is needed.
//!
//! Everything here is planned from `sfdisk --json` output and a listing of
//! the ESP, so it is tested without disks.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::config::{Bootloader, WholeDisk};
use crate::disk::{
    MIN_HOME_GIB, MIN_ROOT_GIB, OtherLoader, PartitionRole, PlannedPartition
};
use crate::parttype;
use crate::run::Runner;

/// The size of a new XBOOTLDR `/boot`, in MiB.
const XBOOTLDR_MIB: u64 = 1024;

/// Free room on the ESP for it to hold `/boot` (kernels and initramfs
/// images, or unified kernel images) itself, in bytes.
const ESP_BOOT_ROOM: u64 = 1 << 30;

/// Free room on the ESP GRUB needs (its EFI executable), in bytes.
const ESP_GRUB_ROOM: u64 = 16 << 20;

/// Partitions start on 1 MiB boundaries.
const ALIGN_BYTES: u64 = 1 << 20;

/// One partition of a GPT, from `sfdisk --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TablePartition {
    /// Its device (`/dev/nvme0n1p1`).
    pub node: String,
    /// First sector.
    pub start: u64,
    /// Length in sectors.
    pub size: u64,
    /// Partition type GUID.
    #[serde(rename = "type")]
    pub kind: String,
    /// GPT partition name.
    #[serde(default)]
    pub name: Option<String>,
    /// Its PARTUUID.
    #[serde(default)]
    pub uuid: Option<String>
}

/// A disk's partition table, from `sfdisk --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartitionTable {
    /// `gpt` or `dos`.
    pub label: String,
    /// The disk.
    pub device: String,
    /// First sector partitions may use.
    #[serde(default)]
    pub firstlba: u64,
    /// Last sector partitions may use.
    #[serde(default)]
    pub lastlba: u64,
    /// Bytes per sector.
    #[serde(default = "default_sector_size")]
    pub sectorsize: u64,
    /// The partitions.
    #[serde(default)]
    pub partitions: Vec<TablePartition>
}

/// The usual sector size.
fn default_sector_size() -> u64 {
    512
}

/// `sfdisk --json` output.
#[derive(Debug, Deserialize)]
struct Sfdisk {
    /// The table.
    partitiontable: PartitionTable
}

/// A free region of a disk, in sectors, aligned to 1 MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// First sector.
    pub start: u64,
    /// Length in sectors.
    pub sectors: u64
}

/// Parses `sfdisk --json <disk>` output.
///
/// # Errors
///
/// Returns an error if it is not sfdisk's JSON.
pub fn parse_sfdisk(json: &str) -> Result<PartitionTable> {
    let parsed: Sfdisk =
        serde_json::from_str(json).context("parsing sfdisk --json")?;
    Ok(parsed.partitiontable)
}

/// The partition number at the end of `node` (`/dev/nvme0n1p5` -> 5).
pub(crate) fn partition_number(node: &str) -> Option<u32> {
    let digits: String = node
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

impl PartitionTable {
    /// Sectors per 1 MiB.
    fn align(&self) -> u64 {
        (ALIGN_BYTES / self.sectorsize.max(1)).max(1)
    }

    /// `sectors` in bytes.
    #[must_use]
    pub fn bytes(&self, sectors: u64) -> u64 {
        sectors.saturating_mul(self.sectorsize)
    }

    /// `mib` MiB in sectors.
    fn sectors_of_mib(&self, mib: u64) -> u64 {
        mib.saturating_mul(self.align())
    }

    /// The free regions, 1 MiB aligned, of at least 1 MiB.
    #[must_use]
    pub fn free_regions(&self) -> Vec<Region> {
        let align = self.align();
        let mut used: Vec<(u64, u64)> = self
            .partitions
            .iter()
            .map(|p| (p.start, p.start + p.size))
            .collect();
        used.sort_unstable();
        let mut regions = Vec::new();
        let mut cursor = self.firstlba;
        // One past the last usable sector.
        let end = self.lastlba + 1;
        for (start, stop) in used.into_iter().chain([(end, end)]) {
            let from = cursor.div_ceil(align) * align;
            let to = start.min(end) / align * align;
            if to > from && to - from >= align {
                regions.push(Region {
                    start: from,
                    sectors: to - from
                });
            }
            cursor = cursor.max(stop);
        }
        regions
    }

    /// The largest free region.
    #[must_use]
    pub fn largest_free(&self) -> Option<Region> {
        self.free_regions().into_iter().max_by_key(|r| r.sectors)
    }

    /// The EFI system partition.
    #[must_use]
    pub fn esp(&self) -> Option<&TablePartition> {
        self.partitions
            .iter()
            .find(|p| parttype::is(&p.kind, parttype::ESP))
    }

    /// The `count` lowest partition numbers no partition uses.
    fn free_numbers(&self, count: usize) -> Vec<u32> {
        let used: Vec<u32> = self
            .partitions
            .iter()
            .filter_map(|p| partition_number(&p.node))
            .collect();
        (1..).filter(|n| !used.contains(n)).take(count).collect()
    }
}

/// A new partition in the free region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPartition {
    /// Its device.
    pub node: String,
    /// First sector.
    pub start: u64,
    /// Length in sectors.
    pub sectors: u64,
    /// What it is for.
    pub role: PartitionRole
}

/// How the new system goes beside the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BesidePlan {
    /// The `sfdisk --append` script.
    pub script: String,
    /// The new partitions, in order.
    pub partitions: Vec<NewPartition>,
    /// The free region they fill.
    pub region: Region,
    /// The ESP, reused.
    pub esp: String,
    /// Where the ESP is mounted in the new system.
    pub esp_mount: &'static str,
    /// The new XBOOTLDR `/boot`, when the ESP is too small for kernels.
    pub xbootldr: Option<String>,
    /// The partition holding `/` (or LVM's physical volume).
    pub root: String,
    /// A separate `/home` partition.
    pub home: Option<String>
}

/// Plans installing `disk` (its options; the device is `table`'s) beside
/// what is on `table`, booting with `bootloader` on a UEFI machine whose
/// ESP has `esp_free` bytes free.
///
/// # Errors
///
/// Returns an error, saying what to do, when the disk is not GPT, has no
/// ESP, the bootloader cannot share it, or the free space is too small.
pub fn plan(
    table: &PartitionTable,
    disk: &WholeDisk,
    bootloader: Bootloader,
    esp_free: u64
) -> Result<BesidePlan> {
    if table.label != "gpt" {
        bail!(
            "{} has an MBR (dos) partition table: installing beside other \
             systems needs GPT and UEFI",
            table.device
        );
    }
    let esp = table.esp().ok_or_else(|| {
        anyhow!(
            "{} has no EFI system partition to share: create one, or install \
             on a whole disk",
            table.device
        )
    })?;
    let (esp_mount, xbootldr) = match bootloader {
        Bootloader::Grub => {
            if esp_free < ESP_GRUB_ROOM {
                bail!(
                    "the EFI system partition {} has too little free space \
                     for GRUB",
                    esp.node
                );
            }
            ("/boot/efi", false)
        }
        Bootloader::SystemdBoot | Bootloader::Limine
            if esp_free >= ESP_BOOT_ROOM =>
        {
            ("/boot", false)
        }
        Bootloader::SystemdBoot | Bootloader::Limine => ("/efi", true)
    };
    let shrunk = disk
        .shrink
        .as_ref()
        .map(|shrink| crate::shrink::shrunk(table, shrink))
        .transpose()?;
    let table = shrunk.as_ref().unwrap_or(table);
    let region = table
        .largest_free()
        .ok_or_else(|| anyhow!("{} has no free space", table.device))?;
    if let Some(shrink) = &disk.shrink
        && let Some(part) = crate::manual::find_in(table, &shrink.partition)
        && region.start.abs_diff(part.start + part.size) > table.align()
    {
        bail!(
            "{} has more free space elsewhere ({}) than shrinking {} makes: \
             install into that, or make it smaller",
            table.device,
            crate::review::gib(table.bytes(region.sectors)),
            part.node
        );
    }

    let separate_home = disk.separate_home && !disk.filesystem.divides_itself();
    let lvm = disk.lvm;
    // The fixed sizes, then what takes the rest.
    let mut wanted: Vec<(Option<u64>, PartitionRole, uuid::Uuid, &str)> =
        Vec::new();
    if xbootldr {
        wanted.push((
            Some(XBOOTLDR_MIB),
            PartitionRole::FatBoot,
            parttype::XBOOTLDR,
            "boot"
        ));
    }
    if lvm {
        wanted.push((None, PartitionRole::Lvm, parttype::LVM, "lvm"));
    } else if separate_home {
        wanted.push((
            Some(disk.root_size_gib.saturating_mul(1024)),
            PartitionRole::Root,
            parttype::ROOT,
            "root"
        ));
        wanted.push((None, PartitionRole::Home, parttype::HOME, "home"));
    } else {
        wanted.push((None, PartitionRole::Root, parttype::ROOT, "root"));
    }
    let fixed_mib: u64 = wanted.iter().filter_map(|w| w.0).sum();
    let rest_min_mib = if separate_home {
        MIN_HOME_GIB * 1024
    } else if lvm && disk.separate_home {
        crate::disk::lvm_min_mib(disk)
    } else {
        MIN_ROOT_GIB * 1024
    };
    let needed = table.sectors_of_mib(fixed_mib + rest_min_mib);
    if region.sectors < needed {
        bail!(
            "the largest free space on {} is {}, but the installation needs \
             {}: shrink a partition for it, or make room another way",
            table.device,
            crate::review::gib(table.bytes(region.sectors)),
            crate::review::gib(table.bytes(needed))
        );
    }

    let numbers = table.free_numbers(wanted.len());
    let mut script = String::new();
    let mut partitions = Vec::new();
    let mut cursor = region.start;
    let region_end = region.start + region.sectors;
    for ((size_mib, role, kind, name), number) in wanted.iter().zip(numbers) {
        let node = crate::disk::partition_path(&table.device, number);
        let sectors = size_mib
            .map_or(region_end - cursor, |mib| table.sectors_of_mib(mib));
        let _ = writeln!(
            script,
            "{node} : start={cursor}, size={sectors}, type={}, name=\"{name}\"",
            parttype::sfdisk(*kind)
        );
        partitions.push(NewPartition {
            node,
            start: cursor,
            sectors,
            role: *role
        });
        cursor += sectors;
    }
    let find = |role: PartitionRole| {
        partitions
            .iter()
            .find(|p| p.role == role)
            .map(|p| p.node.clone())
    };
    let root = find(PartitionRole::Lvm)
        .or_else(|| find(PartitionRole::Root))
        .ok_or_else(|| anyhow!("no root partition planned"))?;
    Ok(BesidePlan {
        script,
        xbootldr: find(PartitionRole::FatBoot),
        home: find(PartitionRole::Home),
        root,
        partitions,
        region,
        esp: esp.node.clone(),
        esp_mount
    })
}

/// How a small system would go beside those on `details`'s disk, with
/// `shrink` done: whether there is room at all. Checked with systemd-boot,
/// GRUB's needs being smaller.
///
/// # Errors
///
/// As [`plan`].
pub fn probe(
    details: &DiskDetails,
    shrink: Option<&crate::config::Shrink>
) -> Result<BesidePlan> {
    let mut disk = WholeDisk::plain(&details.table.device);
    disk.shrink = shrink.cloned();
    check_esp_filesystem(details)?;
    plan(
        &details.table,
        &disk,
        Bootloader::SystemdBoot,
        details.boot_room()
    )
}

impl BesidePlan {
    /// The new partitions as the shared planning type (for sizes).
    #[must_use]
    pub fn planned(&self, table: &PartitionTable) -> Vec<PlannedPartition> {
        self.partitions
            .iter()
            .filter_map(|p| {
                Some(PlannedPartition {
                    number: partition_number(&p.node)?,
                    size_mib: Some(table.bytes(p.sectors) >> 20),
                    min_mib: 0,
                    role: p.role
                })
            })
            .collect()
    }
}

/// Whether Limine is among `files` (paths on the ESP).
#[must_use]
pub fn holds_limine(files: &[String]) -> bool {
    files.iter().any(|file| {
        let file = file.trim_start_matches('/').to_ascii_lowercase();
        file.starts_with("efi/limine/")
    })
}

/// A kernel or initramfs lying on the ESP itself among `files`: that of
/// another system whose `/boot` the ESP is. The new system's have the same
/// names (`vmlinuz-linux`) and would replace them.
#[must_use]
pub(crate) fn foreign_kernel(files: &[String]) -> Option<&str> {
    files
        .iter()
        .map(|file| file.trim_start_matches('/'))
        .find(|file| !file.contains('/') && is_boot_image(file))
}

/// Whether `name` is what a kernel or an initramfs is called in `/boot`.
fn is_boot_image(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["vmlinuz", "initramfs", "initrd"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The partition of `details`'s disk that holds a hibernated Linux, if any.
#[must_use]
pub fn hibernated(details: &DiskDetails) -> Option<&str> {
    details
        .filesystems
        .iter()
        .find(|(_, fstype, _)| fstype == "swsuspend")
        .map(|(node, _, _)| node.as_str())
}

/// Whether `files` (paths on the ESP) has boot files of a system installed
/// with Zoi: the distribution `own`'s EFI directory, or boot entries and
/// kernel images, which are named alike on all of them.
pub(crate) fn holds_own(files: &[String], own: &str) -> bool {
    let directory = format!("efi/{}/", own.to_ascii_lowercase());
    files.iter().any(|file| {
        let file = file.trim_start_matches('/').to_ascii_lowercase();
        (!own.is_empty() && file.starts_with(&directory))
            || file.starts_with("efi/linux/zoios-")
            || file.starts_with("loader/entries/zoios-")
    })
}

/// Checks that the ESP to share has a filesystem.
fn check_esp_filesystem(details: &DiskDetails) -> Result<()> {
    if let Some(esp) = details.table.esp()
        && details
            .filesystems
            .iter()
            .any(|(node, fstype, _)| *node == esp.node && fstype.is_empty())
        && details.esp_files.is_empty()
        && details.esp_free == 0
    {
        bail!(
            "the EFI system partition {} has no filesystem yet: partition \
             manually, which can format it, or use the whole disk",
            esp.node
        );
    }
    Ok(())
}

/// Checks that installing `bootloader` beside the systems `details`
/// describes leaves each its own boot files, and that the new one's are
/// found. `own` is the distribution's id.
///
/// # Errors
///
/// Returns an error, saying what to do, when it would not.
pub fn check_shared_esp(
    bootloader: Bootloader,
    details: &DiskDetails,
    own: &str
) -> Result<()> {
    let files = &details.esp_files;
    check_esp_filesystem(details)?;
    let has = |kind| {
        details
            .table
            .partitions
            .iter()
            .find(|p| parttype::is(&p.kind, kind))
    };
    if let Some(node) = hibernated(details) {
        bail!(
            "a Linux on this disk is hibernated (in {node}), and would find \
             the shared EFI system partition changed when it wakes up: start \
             it and shut it down"
        );
    }
    // Files alone may be left of one whose partitions are gone.
    let root = details
        .table
        .partitions
        .iter()
        .find(|p| parttype::is_root(&p.kind));
    if let Some(root) = root.or_else(|| has(parttype::LVM))
        && holds_own(files, own)
    {
        bail!(
            "a system like this one is already on this disk ({}), and both \
             would use the same boot files: replace it, keeping /home, or use \
             another disk (if it is gone, delete its files from the EFI \
             system partition)",
            root.node
        );
    }
    if bootloader == Bootloader::SystemdBoot
        && details.boot_room() < ESP_BOOT_ROOM
        && let Some(boot) = has(parttype::XBOOTLDR)
    {
        bail!(
            "another system on this disk has a \"Linux extended boot\" \
             partition ({}), the only one systemd-boot would look at: choose \
             GRUB or Limine",
            boot.node
        );
    }
    if bootloader == Bootloader::Limine && holds_limine(files) {
        bail!(
            "another system on this disk already starts with Limine, which \
             this one's would replace: choose systemd-boot or GRUB"
        );
    }
    Ok(())
}

/// The other systems' EFI loaders among `files` (paths on the ESP, as
/// `EFI/fedora/shimx64.efi`), leaving out the fallback loader, systemd-boot
/// and unified kernel images, and `own` (this distribution's directory).
#[must_use]
pub fn other_loaders(files: &[String], own: &str) -> Vec<OtherLoader> {
    /// Loaders preferred in a directory holding several.
    const PREFERRED: &[&str] =
        &["shimx64.efi", "grubx64.efi", "systemd-bootx64.efi"];
    let mut by_dir: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for file in files {
        let parts: Vec<&str> =
            file.trim_start_matches('/').split('/').collect();
        let [efi, dir, rest @ ..] = parts.as_slice() else {
            continue;
        };
        if !efi.eq_ignore_ascii_case("EFI")
            || rest.is_empty()
            || !Path::new(file)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("efi"))
        {
            continue;
        }
        let skip = ["boot", "linux", "systemd", own];
        if skip.iter().any(|s| dir.eq_ignore_ascii_case(s)) {
            continue;
        }
        by_dir
            .entry((*dir).to_string())
            .or_default()
            .push(format!("/{}", parts.join("/")));
    }
    let mut found = Vec::new();
    for (dir, loaders) in by_dir {
        if dir.eq_ignore_ascii_case("Microsoft") {
            if let Some(path) = loaders
                .iter()
                .find(|l| l.to_ascii_lowercase().ends_with("/bootmgfw.efi"))
            {
                found.push(OtherLoader {
                    title: "Windows Boot Manager".to_string(),
                    path: path.clone(),
                    found_by_systemd_boot: true
                });
            }
            continue;
        }
        let chosen = PREFERRED
            .iter()
            .find_map(|name| {
                loaders.iter().find(|l| {
                    l.to_ascii_lowercase().ends_with(&format!("/{name}"))
                })
            })
            .or_else(|| loaders.first());
        if let Some(path) = chosen {
            found.push(OtherLoader {
                title: dir,
                path: path.clone(),
                found_by_systemd_boot: false
            });
        }
    }
    found
}

/// A systemd-boot entry starting `loader` (written on the ESP, as the
/// loader is there).
#[must_use]
pub fn systemd_boot_entry(loader: &OtherLoader) -> String {
    format!(
        "title {}\nsort-key zz-other\nefi {}\n",
        loader.title, loader.path
    )
}

/// The file name of `loader`'s systemd-boot entry.
#[must_use]
pub fn systemd_boot_entry_name(loader: &OtherLoader) -> String {
    let name: String = loader
        .title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("other-{name}.conf")
}

/// `/etc/grub.d/30_zoios_other`: a chainloading menu entry for each of
/// `loaders`, found on the ESP with the filesystem UUID `esp_uuid`.
#[must_use]
pub fn grub_other_script(loaders: &[OtherLoader], esp_uuid: &str) -> String {
    let mut text = String::from(
        "#!/bin/sh\n# zoios-installer: the other systems found on the EFI \
         system partition.\ncat <<'EOF'\n"
    );
    for loader in loaders {
        let title = loader.title.replace('\'', "");
        let _ = write!(
            text,
            "menuentry '{title}' {{\n\tinsmod part_gpt\n\tinsmod \
             fat\n\tinsmod chain\n\tsearch --no-floppy --fs-uuid --set=root \
             {esp_uuid}\n\tchainloader {}\n}}\n",
            loader.path
        );
    }
    text.push_str("EOF\n");
    text
}

/// The other systems as Limine's menu lists them: title and loader. An
/// older Limine is what the new one replaces, not another system.
#[must_use]
pub fn limine_systems(loaders: &[OtherLoader]) -> Vec<(String, String)> {
    loaders
        .iter()
        .filter(|l| !holds_limine(std::slice::from_ref(&l.path)))
        .map(|l| (l.title.clone(), l.path.clone()))
        .collect()
}

/// What the installer learnt about a disk to install beside its systems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskDetails {
    /// Its partition table.
    pub table: PartitionTable,
    /// Each partition's filesystem type and label (`ntfs`, `Windows`).
    pub filesystems: Vec<(String, String, String)>,
    /// Free bytes on the ESP.
    pub esp_free: u64,
    /// The files under the ESP's `EFI` directory (`EFI/x/y.efi`), its boot
    /// entries (`loader/entries/x.conf`), and the kernels and initramfs
    /// images lying on it (`vmlinuz-linux`).
    pub esp_files: Vec<String>
}

impl DiskDetails {
    /// The free bytes on the ESP for it to be the new system's `/boot` too.
    /// None when it already is another system's, whose kernels would be
    /// replaced: the new one then gets a `/boot` of its own.
    #[must_use]
    pub fn boot_room(&self) -> u64 {
        if foreign_kernel(&self.esp_files).is_some() {
            // GRUB, whose kernels are elsewhere, still fits.
            self.esp_free.min(ESP_BOOT_ROOM - 1)
        } else {
            self.esp_free
        }
    }
}

/// `lsblk` output of partitions' filesystems.
#[derive(Debug, Deserialize)]
struct LsblkFs {
    /// The devices.
    blockdevices: Vec<LsblkFsDevice>
}

/// One device in it.
#[derive(Debug, Deserialize)]
struct LsblkFsDevice {
    /// Path.
    path: String,
    /// Filesystem type.
    #[serde(default)]
    fstype: Option<String>,
    /// Filesystem label.
    #[serde(default)]
    label: Option<String>
}

/// Parses `lsblk -J -l -o PATH,FSTYPE,LABEL` output.
///
/// # Errors
///
/// Returns an error if it is not lsblk's JSON.
pub fn parse_filesystems(json: &str) -> Result<Vec<(String, String, String)>> {
    let parsed: LsblkFs =
        serde_json::from_str(json).context("parsing lsblk")?;
    Ok(parsed
        .blockdevices
        .into_iter()
        .map(|d| {
            (
                d.path,
                d.fstype.unwrap_or_default(),
                d.label.unwrap_or_default()
            )
        })
        .collect())
}

/// Lists the files under `dir/EFI`, three levels deep, as `EFI/...`, and
/// those in `dir/loader/entries`, and the kernels and initramfs images in
/// `dir` itself.
fn list_efi(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_boot_image(name))
        .collect();
    let mut stack = vec![
        (dir.join("EFI"), "EFI".to_string(), 0),
        (dir.join("loader/entries"), "loader/entries".to_string(), 3),
    ];
    while let Some((path, shown, depth)) = stack.pop() {
        for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = format!("{shown}/{name}");
            if entry.path().is_dir() {
                if depth < 3 {
                    stack.push((entry.path(), child, depth + 1));
                }
            } else {
                found.push(child);
            }
        }
    }
    found.sort();
    found
}

/// Whether `node` has a filesystem in `filesystems` ([`parse_filesystems`]).
fn has_filesystem(
    filesystems: &[(String, String, String)],
    node: &str
) -> bool {
    filesystems
        .iter()
        .any(|(path, fstype, _)| path == node && !fstype.is_empty())
}

/// Reads `device`'s partition table and filesystems, and its ESP's free
/// space and EFI loaders: where the ESP is mounted, or with `mount_esp`
/// mounting it read-only for a moment (else it counts as full).
///
/// # Errors
///
/// Returns an error if the table cannot be read, or the filesystem of the
/// ESP not be mounted. An ESP without one, as cfdisk makes it, is empty.
pub fn inspect(device: &str, mount_esp: bool) -> Result<DiskDetails> {
    let table = parse_sfdisk(&Runner::query("sfdisk", &["--json", device])?)?;
    let filesystems = parse_filesystems(&Runner::query(
        "lsblk",
        &["-J", "-l", "-o", "PATH,FSTYPE,LABEL", device]
    )?)?;
    let mut esp_free = 0;
    let mut esp_files = Vec::new();
    if let Some(esp) = table.esp() {
        let mounted = Runner::query(
            "findmnt",
            &["-n", "-o", "TARGET", "--source", &esp.node]
        )
        .ok()
        .and_then(|out| out.lines().next().map(str::to_string))
        .filter(|t| !t.is_empty());
        let (dir, ours) = if let Some(dir) = mounted {
            (dir, false)
        } else if !mount_esp {
            return Ok(DiskDetails {
                table,
                filesystems,
                esp_free,
                esp_files
            });
        } else {
            let dir = "/run/zoios-installer/esp".to_string();
            std::fs::create_dir_all(&dir)?;
            // Tried even when no filesystem is known, which may only be
            // lsblk not having noticed yet: other systems must be seen.
            if let Err(e) =
                Runner::query("mount", &["-o", "ro", &esp.node, &dir])
            {
                if has_filesystem(&filesystems, &esp.node) {
                    return Err(e.context(format!(
                        "mounting {} to look at it",
                        esp.node
                    )));
                }
                return Ok(DiskDetails {
                    table,
                    filesystems,
                    esp_free,
                    esp_files
                });
            }
            (dir, true)
        };
        esp_free = Runner::query("df", &["-B1", "--output=avail", &dir])
            .ok()
            .and_then(|out| crate::review::parse_df_avail(&out))
            .unwrap_or(0);
        esp_files = list_efi(Path::new(&dir));
        if ours {
            let _ = Runner::query("umount", &[&dir]);
        }
    }
    Ok(DiskDetails {
        table,
        filesystems,
        esp_free,
        esp_files
    })
}

/// Adds the new system's partitions to `disk.device` (described by
/// `details`) as [`plan`] says, keeping every other partition, then
/// encrypts, formats and mounts them at `target` (see
/// [`crate::disk::format_and_mount`]), sharing the ESP. `own` is the
/// distribution's id, whose EFI directory is not another system.
///
/// # Errors
///
/// Returns an error if the plan is impossible or a step fails.
#[allow(clippy::too_many_arguments)]
pub fn set_up(
    runner: &mut Runner,
    disk: &WholeDisk,
    details: &DiskDetails,
    bootloader: Bootloader,
    passphrase: Option<&str>,
    swap_file: bool,
    own: &str,
    target: &Path
) -> Result<crate::disk::Layout> {
    check_shared_esp(bootloader, details, own)?;
    let plan = plan(&details.table, disk, bootloader, details.boot_room())?;
    crate::disk::ensure_free(runner, &[&disk.device])?;
    crate::disk::log_table(runner, &disk.device);
    if let Some(shrink) = &disk.shrink {
        crate::shrink::apply(runner, details, shrink)?;
    }
    runner.stage(&format!(
        "Adding partitions to {} (the others are kept as they are)",
        disk.device
    ));
    // What a deleted partition left in the free space goes: the kernel or
    // udev could take a new partition there for an old volume.
    runner.run_with_input(
        "sfdisk",
        &[
            "--wipe",
            "never",
            "--wipe-partitions",
            "always",
            "--append",
            &disk.device
        ],
        &plan.script
    )?;
    runner.added_partitions(
        &disk.device,
        plan.partitions.iter().map(|p| p.node.clone()).collect()
    );
    runner.run("udevadm", &["settle"])?;
    let mut fat = vec![crate::disk::FatMount {
        device: plan.esp.clone(),
        mount: plan.esp_mount.to_string(),
        format: None,
        esp: true
    }];
    if let Some(xbootldr) = &plan.xbootldr {
        fat.push(crate::disk::FatMount {
            device: xbootldr.clone(),
            mount: "/boot".to_string(),
            format: Some("BOOT"),
            esp: false
        });
    }
    let prepared = crate::disk::Prepared {
        root: plan.root.clone(),
        root_members: Vec::new(),
        home: plan.home.clone(),
        fat,
        spare_fat: Vec::new()
    };
    let mut layout = crate::disk::format_and_mount(
        runner, disk, &prepared, passphrase, swap_file, target
    )?;
    layout.boot_disk = Some(disk.device.clone());
    layout.other_systems = other_loaders(&details.esp_files, own);
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Filesystem, Unlock};

    /// A 512 GiB disk with Windows: a 100 MiB ESP, the MSR, Windows
    /// (200 GiB), its recovery partition, and free space after.
    fn windows_disk() -> PartitionTable {
        parse_sfdisk(
            r#"{"partitiontable": {"label": "gpt", "id": "X",
            "device": "/dev/nvme0n1", "unit": "sectors", "firstlba": 2048,
            "lastlba": 1073741790, "sectorsize": 512, "partitions": [
              {"node": "/dev/nvme0n1p1", "start": 2048, "size": 204800,
               "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
               "name": "EFI system partition"},
              {"node": "/dev/nvme0n1p2", "start": 206848, "size": 32768,
               "type": "E3C9E316-0B5C-4DB8-817D-F92DF00215AE"},
              {"node": "/dev/nvme0n1p3", "start": 239616, "size": 419430400,
               "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"},
              {"node": "/dev/nvme0n1p4", "start": 419670016, "size": 1435648,
               "type": "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC"}
            ]}}"#
        )
        .expect("parses")
    }

    /// The options of a plain btrfs installation.
    fn options() -> WholeDisk {
        WholeDisk {
            device: "/dev/nvme0n1".to_string(),
            filesystem: Filesystem::Btrfs,
            separate_home: false,
            root_size_gib: 40,
            encrypt: false,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }
    }

    #[test]
    fn free_space_is_found_and_aligned() {
        let table = windows_disk();
        let regions = table.free_regions();
        assert_eq!(regions.len(), 1, "{regions:?}");
        let region = table.largest_free().expect("free space");
        // Right after the recovery partition, on a 1 MiB boundary.
        assert_eq!(region.start, 421_105_664);
        assert_eq!(region.start % 2048, 0);
        assert_eq!(region.start + region.sectors, 1_073_739_776);
        assert_eq!(
            table.esp().map(|e| e.node.as_str()),
            Some("/dev/nvme0n1p1")
        );
        assert_eq!(table.free_numbers(2), [5, 6]);
    }

    #[test]
    fn a_small_esp_gets_an_xbootldr_beside_it() {
        let table = windows_disk();
        let plan = plan(&table, &options(), Bootloader::SystemdBoot, 70 << 20)
            .expect("plan");
        assert_eq!(plan.esp, "/dev/nvme0n1p1");
        assert_eq!(plan.esp_mount, "/efi");
        assert_eq!(plan.xbootldr.as_deref(), Some("/dev/nvme0n1p5"));
        assert_eq!(plan.root, "/dev/nvme0n1p6");
        assert_eq!(
            plan.script.lines().collect::<Vec<_>>(),
            [
                "/dev/nvme0n1p5 : start=421105664, size=2097152, \
                 type=BC13C2FF-59E6-4262-A352-B275FD6F7172, name=\"boot\""
                    .to_string(),
                format!(
                    "/dev/nvme0n1p6 : start=423202816, size=650536960, \
                     type={}, name=\"root\"",
                    parttype::sfdisk(parttype::ROOT)
                )
            ]
        );
        // Room on the ESP: it is /boot, and no XBOOTLDR is made.
        let roomy = plan_ok(&table, Bootloader::SystemdBoot, 2 << 30);
        assert_eq!((roomy.esp_mount, roomy.xbootldr), ("/boot", None));
        let limine = plan_ok(&table, Bootloader::Limine, 70 << 20);
        assert_eq!(limine.esp_mount, "/efi");
        assert!(limine.xbootldr.is_some());
        let grub = plan_ok(&table, Bootloader::Grub, 70 << 20);
        assert_eq!((grub.esp_mount, grub.xbootldr), ("/boot/efi", None));
    }

    /// [`plan`] that must succeed.
    fn plan_ok(
        table: &PartitionTable,
        boot: Bootloader,
        free: u64
    ) -> BesidePlan {
        plan(table, &options(), boot, free).expect("plan")
    }

    #[test]
    fn what_cannot_be_shared_is_refused() {
        let mut table = windows_disk();
        let mut details = DiskDetails {
            table: windows_disk(),
            filesystems: Vec::new(),
            esp_free: 70 << 20,
            esp_files: vec!["EFI/Limine/BOOTX64.EFI".to_string()]
        };
        let check = |boot, details: &DiskDetails| {
            check_shared_esp(boot, details, "parlex").map_err(|e| e.to_string())
        };
        // Another system's Limine is not replaced.
        let err = check(Bootloader::Limine, &details).expect_err("limine");
        assert!(err.contains("Limine"), "{err}");
        check(Bootloader::Grub, &details).expect("GRUB fits");
        details.esp_files.clear();
        check(Bootloader::Limine, &details).expect("no Limine yet");
        // Nor are this distribution's own files, unless its system is gone.
        for file in [
            "EFI/parlex/grubx64.efi",
            "EFI/Linux/zoios-6.12.1.efi",
            "loader/entries/zoios-6.12.1.conf"
        ] {
            details.esp_files = vec![file.to_string()];
            details.table = windows_disk();
            check(Bootloader::SystemdBoot, &details).expect("only files");
            if let Some(p) = details.table.partitions.last_mut() {
                p.kind = parttype::ROOT.to_string();
            }
            let err = check(Bootloader::SystemdBoot, &details)
                .expect_err("the same system");
            assert!(err.contains("already on this disk"), "{err}");
        }
        details.esp_files.clear();
        // systemd-boot would only find the other system's kernels.
        if let Some(p) = details.table.partitions.last_mut() {
            p.kind = parttype::XBOOTLDR.to_string();
        }
        assert!(check(Bootloader::SystemdBoot, &details).is_err());
        check(Bootloader::Grub, &details).expect("GRUB has its own");
        // The ESP is not changed under a hibernated system.
        details.filesystems = vec![(
            "/dev/nvme0n1p4".to_string(),
            "swsuspend".to_string(),
            String::new()
        )];
        let err = check(Bootloader::Grub, &details).expect_err("hibernated");
        assert!(err.contains("/dev/nvme0n1p4"), "{err}");
        // Little free space left.
        if let Some(p) = table.partitions.last_mut() {
            p.size = 1_073_741_790 - 419_670_016 - 4 * 2048 * 1024;
        }
        let err = plan(&table, &options(), Bootloader::SystemdBoot, 0)
            .expect_err("too small");
        assert!(err.to_string().contains("shrink a partition"), "{err}");
        let mut dos = windows_disk();
        dos.label = "dos".to_string();
        assert!(plan(&dos, &options(), Bootloader::Grub, 1 << 30).is_err());
        let mut no_esp = windows_disk();
        no_esp.partitions.remove(0);
        let err = plan(&no_esp, &options(), Bootloader::Grub, 1 << 30)
            .expect_err("no esp");
        assert!(err.to_string().contains("no EFI system partition"), "{err}");
    }

    #[test]
    fn other_loaders_are_found_on_the_esp() {
        let files: Vec<String> = [
            "EFI/Boot/bootx64.efi",
            "EFI/Microsoft/Boot/bootmgfw.efi",
            "EFI/Microsoft/Boot/memtest.efi",
            "EFI/fedora/grubx64.efi",
            "EFI/fedora/shimx64.efi",
            "EFI/fedora/mmx64.efi",
            "EFI/parlex/grubx64.efi",
            "EFI/systemd/systemd-bootx64.efi",
            "EFI/Linux/zoios-6.12.1.efi"
        ]
        .map(String::from)
        .to_vec();
        let found = other_loaders(&files, "parlex");
        assert_eq!(
            found,
            [
                OtherLoader {
                    title: "Windows Boot Manager".to_string(),
                    path: "/EFI/Microsoft/Boot/bootmgfw.efi".to_string(),
                    found_by_systemd_boot: true
                },
                OtherLoader {
                    title: "fedora".to_string(),
                    path: "/EFI/fedora/shimx64.efi".to_string(),
                    found_by_systemd_boot: false
                }
            ]
        );
        let fedora = found.get(1).expect("fedora");
        assert_eq!(
            systemd_boot_entry(fedora),
            "title fedora\nsort-key zz-other\nefi /EFI/fedora/shimx64.efi\n"
        );
        assert_eq!(systemd_boot_entry_name(fedora), "other-fedora.conf");
        let grub = grub_other_script(&found, "ABCD-1234");
        assert!(grub.contains("menuentry 'Windows Boot Manager'"), "{grub}");
        assert!(grub.contains("--set=root ABCD-1234"), "{grub}");
        assert!(
            grub.contains("chainloader /EFI/fedora/shimx64.efi"),
            "{grub}"
        );
    }

    /// A dry run adds partitions without wiping, and formats only the new
    /// ones.
    #[test]
    fn a_dry_run_keeps_the_other_partitions() {
        let details = DiskDetails {
            table: windows_disk(),
            filesystems: Vec::new(),
            esp_free: 70 << 20,
            esp_files: vec![
                "EFI/Microsoft/Boot/bootmgfw.efi".to_string(),
                "EFI/fedora/shimx64.efi".to_string(),
            ]
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let layout = set_up(
            &mut runner,
            &options(),
            &details,
            Bootloader::SystemdBoot,
            None,
            false,
            "parlex",
            &dir.path().join("mnt")
        )
        .expect("dry run");
        assert_eq!(layout.esp.as_deref(), Some("/efi"));
        assert_eq!(layout.xbootldr.as_deref(), Some("/boot"));
        assert_eq!(layout.other_systems.len(), 2);
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for step in [
            "$ sfdisk --wipe never --wipe-partitions always --append \
             /dev/nvme0n1",
            "mkfs.fat -F 32 -n BOOT /dev/nvme0n1p5",
            "mkfs.btrfs -f -L root /dev/nvme0n1p6",
            "mount -o umask=0077 /dev/nvme0n1p1"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        for never in ["wipefs", "/dev/nvme0n1p1 ", "mkfs.fat -F 32 -n ESP"] {
            let formatted =
                log.lines().any(|l| l.contains("mkfs") && l.contains(never));
            assert!(!formatted && !log.contains("wipefs"), "{never}\n{log}");
        }
    }

    #[test]
    fn an_esp_with_another_system_s_kernels_is_not_boot() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("EFI/BOOT")).expect("mkdir");
        for file in ["vmlinuz-linux", "readme.txt", "EFI/BOOT/BOOTX64.EFI"] {
            std::fs::write(dir.path().join(file), "").expect("write");
        }
        let mut details = DiskDetails {
            table: windows_disk(),
            filesystems: Vec::new(),
            esp_free: 2 << 30,
            esp_files: list_efi(dir.path())
        };
        assert_eq!(
            details.esp_files,
            ["EFI/BOOT/BOOTX64.EFI", "vmlinuz-linux"]
        );
        let plan_with = |details: &DiskDetails, boot| {
            plan_ok(&details.table, boot, details.boot_room())
        };
        let plan = plan_with(&details, Bootloader::SystemdBoot);
        assert_eq!(plan.esp_mount, "/efi");
        assert!(plan.xbootldr.is_some());
        plan_with(&details, Bootloader::Grub);
        details.esp_files.pop();
        let plan = plan_with(&details, Bootloader::SystemdBoot);
        assert_eq!(plan.esp_mount, "/boot");
    }

    #[test]
    fn an_esp_without_a_filesystem_cannot_be_shared() {
        let esp = |fstype: &str| {
            vec![(
                "/dev/nvme0n1p1".to_string(),
                fstype.to_string(),
                String::new()
            )]
        };
        assert!(!has_filesystem(&esp(""), "/dev/nvme0n1p1"));
        assert!(has_filesystem(&esp("vfat"), "/dev/nvme0n1p1"));
        let mut details = DiskDetails {
            table: windows_disk(),
            filesystems: esp(""),
            esp_free: 0,
            esp_files: Vec::new()
        };
        let err = probe(&details, None).expect_err("blank");
        assert!(err.to_string().contains("no filesystem yet"), "{err}");
        assert!(
            check_shared_esp(Bootloader::Limine, &details, "parlex").is_err()
        );
        details.filesystems = esp("vfat");
        probe(&details, None).expect("room for a /boot of its own");
    }

    #[test]
    fn filesystems_are_read_from_lsblk() {
        let json = r#"{"blockdevices":[{"path":"/dev/sda","fstype":null,"label":null},
          {"path":"/dev/sda3","fstype":"ntfs","label":"Windows"}]}"#;
        assert_eq!(
            parse_filesystems(json).expect("parses"),
            [
                ("/dev/sda".to_string(), String::new(), String::new()),
                (
                    "/dev/sda3".to_string(),
                    "ntfs".to_string(),
                    "Windows".to_string()
                )
            ]
        );
    }
}
