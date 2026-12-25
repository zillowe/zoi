//! Checks of a disk layout that need more than the configuration alone:
//! whether a swap file fits beside `/`, whether GRUB can read `/boot`, what
//! stays unencrypted beside an encrypted `/`, and whether the boot files of
//! another system on a kept EFI system partition would be replaced.
//!
//! All are plain functions, for the questions and for
//! [`crate::review::preflight`], so a layout is refused before a disk is
//! changed.

use crate::beside::{
    BesidePlan, DiskDetails, PartitionTable, TablePartition, foreign_kernel,
    holds_limine, holds_own
};
use crate::config::{
    Bootloader, Filesystem, ManualLayout, ManualMount, WholeDisk
};
use crate::disk::MIN_ROOT_GIB;
use crate::manual::{find, random_key_swap};
use crate::parttype;
use crate::review::{Finding, Severity, gib};

/// An error, which keeps the installation from starting.
fn error(text: String) -> Finding {
    Finding {
        severity: Severity::Error,
        text
    }
}

/// A warning.
fn warning(text: String) -> Finding {
    Finding {
        severity: Severity::Warning,
        text
    }
}

/// `gib` GiB in bytes.
fn gib_bytes(gib: u64) -> u64 {
    gib.saturating_mul(1 << 30)
}

/// An error when a filesystem of `room` bytes for `/` (which `what` names)
/// cannot hold the system and a swap file of `swap_gib` GiB.
fn swap_fits(what: &str, room: u64, swap_gib: u64) -> Option<Finding> {
    let needed = gib_bytes(MIN_ROOT_GIB.saturating_add(swap_gib));
    (swap_gib > 0 && room < needed).then(|| {
        error(format!(
            "{what} is {}, but the system and its {swap_gib} GiB swap file \
             need at least {}: make / larger or the swap file smaller",
            gib(room),
            gib(needed)
        ))
    })
}

/// Whether `/home` gets a volume of its own on `disk`, so that `/` only has
/// `root_size_gib`.
fn divided(disk: &WholeDisk) -> bool {
    disk.separate_home && !disk.filesystem.divides_itself()
}

/// Whether the swap file of `swap_gib` GiB (0: none) fits on `/` of
/// `disk`, when a separate `/home` leaves `/` a fixed size. Without one `/`
/// has the rest of the disk, whose size is checked as a whole.
#[must_use]
pub fn swap_room_whole_disk(
    disk: &WholeDisk,
    swap_gib: u64
) -> Option<Finding> {
    if !divided(disk) {
        return None;
    }
    swap_fits("/", gib_bytes(disk.root_size_gib), swap_gib)
}

/// Whether the swap file of `swap_gib` GiB (0: none) fits on `/` as `plan`
/// puts `disk` into the free space of `table`.
#[must_use]
pub fn swap_room_beside(
    disk: &WholeDisk,
    table: &PartitionTable,
    plan: &BesidePlan,
    swap_gib: u64
) -> Option<Finding> {
    if divided(disk) {
        return swap_room_whole_disk(disk, swap_gib);
    }
    let root = plan.partitions.iter().find(|p| p.node == plan.root)?;
    swap_fits("the room for /", table.bytes(root.sectors), swap_gib)
}

/// Whether the swap file of `swap_gib` GiB (0: none) can go on the `/` of
/// a layout made by hand: it has the room, and a btrfs `/` used as it is
/// has no subvolume for one.
#[must_use]
pub fn swap_room_manual(
    layout: &ManualLayout,
    details: &DiskDetails,
    swap_gib: u64
) -> Option<Finding> {
    if swap_gib == 0 {
        return None;
    }
    let root = layout.at(ManualMount::Root)?;
    let part = find(details, &root.partition)?;
    if !root.format
        && !layout.keep_home
        && root.filesystem == Some(Filesystem::Btrfs)
    {
        return Some(error(format!(
            "a swap file on btrfs needs a subvolume of its own, which {} does \
             not get when it is kept as it is: have it formatted, or choose \
             another swap (hibernation needs a swap file)",
            part.node
        )));
    }
    swap_fits(&part.node, details.table.bytes(part.size), swap_gib)
}

/// Why GRUB cannot start a system on `disk`: it keeps `/boot` on `/`, and
/// reads no thin LVM volumes.
#[must_use]
pub fn thin_lvm_with_grub(
    disk: &WholeDisk,
    bootloader: Bootloader
) -> Option<String> {
    (bootloader == Bootloader::Grub && on_thin_lvm(disk)).then(|| {
        "GRUB cannot read /boot from thin LVM volumes: choose systemd-boot or \
         Limine, or LVM without thin volumes"
            .to_string()
    })
}

/// Whether `/` of `disk` is on a thin LVM volume.
#[must_use]
pub fn on_thin_lvm(disk: &WholeDisk) -> bool {
    disk.lvm && disk.lvm_thin
}

/// Warnings for the swap, `/home`, `/var` and `/srv` partitions of
/// `layout` that stay unencrypted although its `/` gets encrypted. A new
/// swap is not among them ([`random_key_swap`]).
#[must_use]
pub fn unencrypted_beside_root(
    layout: &ManualLayout,
    details: &DiskDetails
) -> Vec<Finding> {
    // A system that is replaced keeps the partitions it had.
    if !layout.encrypt || layout.keep_home {
        return Vec::new();
    }
    layout
        .partitions
        .iter()
        .filter_map(|p| {
            let node = find(details, &p.partition)
                .map_or(p.partition.as_str(), |t| t.node.as_str());
            match p.mount {
                ManualMount::Swap
                    if random_key_swap(layout, details, p).is_some() =>
                {
                    None
                }
                ManualMount::Swap => Some(warning(format!(
                    "the swap partition {node} is not encrypted: passwords \
                     and documents in memory can end up readable on it. Set \
                     it to be formatted to have it encrypted, or leave it out \
                     and choose a swap file, which is on the encrypted /"
                ))),
                ManualMount::Home | ManualMount::Var | ManualMount::Srv => {
                    Some(warning(format!(
                        "{} ({node}) is not encrypted: only / is. Leave it \
                         out to keep it on the encrypted /",
                        p.mount.path()
                    )))
                }
                _ => None
            }
        })
        .collect()
}

/// What installing `bootloader` with the EFI system partition `layout`
/// keeps would replace of the systems on the disk: their Limine, the boot
/// files of another system of the distribution `own`, or kernels that are
/// on the partition itself. An error while the disk holds another Linux; a
/// warning when `layout` uses all of it, which is replacing the old system.
#[must_use]
pub fn replaced_on_kept_esp(
    layout: &ManualLayout,
    details: &DiskDetails,
    bootloader: Bootloader,
    own: &str
) -> Vec<Finding> {
    let esp = layout.partitions.iter().find_map(|p| {
        let part = find(details, &p.partition)?;
        (!p.format && parttype::is(&part.kind, parttype::ESP))
            .then_some((p, part))
    });
    let Some((esp, part)) = esp.filter(|_| !layout.keep_home) else {
        return Vec::new();
    };
    // The first root partition, or one of `kinds`, the new system does not
    // use.
    let other = |kinds: &[uuid::Uuid]| -> Option<&TablePartition> {
        details.table.partitions.iter().find(|t| {
            (parttype::is_root(&t.kind)
                || kinds.iter().any(|kind| parttype::is(&t.kind, *kind)))
                && !layout.partitions.iter().any(|p| {
                    find(details, &p.partition)
                        .is_some_and(|used| used.node == t.node)
                })
        })
    };
    let linux = other(&[
        parttype::LVM,
        parttype::RAID,
        parttype::LUKS,
        parttype::LINUX_FS
    ]);
    let same = other(&[parttype::LVM, parttype::RAID]);
    let files = &details.esp_files;
    let node = &part.node;
    let mut found = Vec::new();
    let mut add = |other: Option<&TablePartition>, what: &str, fix: &str| {
        found.push(match other {
            Some(other) => error(format!(
                "{what}, which this one's would replace, and {} may hold that \
                 system: {fix}",
                other.node
            )),
            None => warning(format!("{what}: this system's replace it"))
        });
    };
    if bootloader == Bootloader::Limine && holds_limine(files) {
        add(
            linux,
            &format!("the ESP {node} holds the Limine of another system"),
            "choose systemd-boot or GRUB"
        );
    }
    if holds_own(files, own) {
        add(
            same,
            &format!("the ESP {node} holds boot files of a system like this"),
            "replace it, keeping /home, or use another disk"
        );
    }
    if esp.mount == ManualMount::Boot
        && let Some(kernel) = foreign_kernel(files)
    {
        add(
            linux,
            &format!("the ESP {node} holds another system's kernel ({kernel})"),
            "make a 1G \"Linux extended boot\" partition in cfdisk for /boot \
             and mount the ESP at /efi"
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beside::parse_sfdisk;
    use crate::config::{ManualPartition, Unlock};

    /// A disk with an ESP, a root of 40 GiB, and another root of 20 GiB.
    fn details() -> DiskDetails {
        let mut table = parse_sfdisk(
            r#"{"partitiontable": {"label": "gpt", "device": "/dev/vda",
                "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/vda1", "start": 2048, "size": 2097152,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"},
                  {"node": "/dev/vda2", "start": 2099200, "size": 83886080,
                   "type": "root"},
                  {"node": "/dev/vda3", "start": 85985280, "size": 41943040,
                   "type": "root"}
                ]}}"#
        )
        .expect("table");
        // Its type differs between architectures.
        for part in table.partitions.iter_mut().skip(1) {
            part.kind = parttype::ROOT.to_string();
        }
        DiskDetails {
            table,
            filesystems: vec![(
                "/dev/vda1".to_string(),
                "vfat".to_string(),
                String::new()
            )],
            esp_free: 900 << 20,
            esp_files: Vec::new()
        }
    }

    /// `partition` given the use `mount`.
    fn part(
        partition: &str,
        mount: ManualMount,
        format: bool
    ) -> ManualPartition {
        ManualPartition {
            partition: partition.to_string(),
            mount,
            filesystem: mount.takes_filesystem().then_some(Filesystem::Ext4),
            format,
            format_anyway: false
        }
    }

    /// The ESP kept at `/boot`, and `/` formatted.
    fn layout() -> ManualLayout {
        ManualLayout {
            device: "/dev/vda".to_string(),
            partitions: vec![
                part("/dev/vda1", ManualMount::Boot, false),
                part("/dev/vda2", ManualMount::Root, true),
            ],
            encrypt: false,
            unlock: Unlock::Passphrase,
            compress: true,
            keep_home: false
        }
    }

    #[test]
    fn a_swap_file_has_to_fit_on_its_partition() {
        let mut disk = WholeDisk::plain("/dev/vda");
        disk.root_size_gib = 40;
        assert_eq!(swap_room_whole_disk(&disk, 64), None);
        disk.separate_home = true;
        assert!(swap_room_whole_disk(&disk, 33).is_some());
        assert_eq!(swap_room_whole_disk(&disk, 32), None);
        // btrfs shares the disk between / and /home.
        disk.filesystem = Filesystem::Btrfs;
        assert_eq!(swap_room_whole_disk(&disk, 64), None);

        // About 39 GiB are free behind the last partition.
        let details = details();
        disk.separate_home = false;
        let plan = crate::beside::plan(
            &details.table,
            &disk,
            Bootloader::Grub,
            details.esp_free
        )
        .expect("plan");
        let beside =
            |swap| swap_room_beside(&disk, &details.table, &plan, swap);
        assert!(beside(32).is_some());
        assert_eq!(beside(16), None);
        assert_eq!(beside(0), None);

        let mut layout = layout();
        assert!(swap_room_manual(&layout, &details, 33).is_some());
        assert_eq!(swap_room_manual(&layout, &details, 32), None);
        if let Some(root) = layout.partitions.last_mut() {
            root.filesystem = Some(Filesystem::Btrfs);
            root.format = false;
        }
        let found = swap_room_manual(&layout, &details, 1).expect("refused");
        assert!(found.text.contains("subvolume"), "{found:?}");
        assert_eq!(swap_room_manual(&layout, &details, 0), None);
    }

    #[test]
    fn grub_is_refused_on_thin_volumes_only() {
        let mut disk = WholeDisk::plain("/dev/vda");
        disk.lvm = true;
        assert_eq!(thin_lvm_with_grub(&disk, Bootloader::Grub), None);
        disk.lvm_thin = true;
        assert!(thin_lvm_with_grub(&disk, Bootloader::Grub).is_some());
        assert_eq!(thin_lvm_with_grub(&disk, Bootloader::Limine), None);
    }

    #[test]
    fn what_stays_unencrypted_is_told() {
        let details = details();
        let mut layout = layout();
        layout
            .partitions
            .push(part("/dev/vda3", ManualMount::Swap, false));
        assert_eq!(
            unencrypted_beside_root(&layout, &details),
            Vec::<Finding>::new()
        );
        layout.encrypt = true;
        let found = unencrypted_beside_root(&layout, &details);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found.iter().all(|f| f.severity == Severity::Warning
                && f.text.contains("swap partition /dev/vda3")),
            "{found:?}"
        );
    }

    #[test]
    fn other_systems_boot_files_are_not_replaced() {
        let mut details = details();
        let mut layout = layout();
        let check = |layout: &ManualLayout, details: &DiskDetails, boot| {
            replaced_on_kept_esp(layout, details, boot, "parlex")
        };
        for (file, boot) in [
            ("EFI/limine/BOOTX64.EFI", Bootloader::Limine),
            ("loader/entries/zoios-6.12.1.conf", Bootloader::SystemdBoot),
            ("vmlinuz-linux", Bootloader::SystemdBoot)
        ] {
            details.esp_files = vec![file.to_string()];
            let found = check(&layout, &details, boot);
            assert!(crate::review::has_errors(&found), "{file}: {found:?}");
        }
        // So is a Linux of another architecture on the disk.
        let mut foreign = details.clone();
        foreign.esp_files = vec!["EFI/limine/BOOTX64.EFI".to_string()];
        for (kind, name) in parttype::ROOTS {
            if let Some(other) = foreign.table.partitions.get_mut(2) {
                other.kind = parttype::sfdisk(kind);
            }
            let found = check(&layout, &foreign, Bootloader::Limine);
            assert!(crate::review::has_errors(&found), "{name}: {found:?}");
        }
        // GRUB has its own directory, and an ESP at /efi holds no kernels.
        details.esp_files = vec!["EFI/limine/BOOTX64.EFI".to_string()];
        assert_eq!(
            check(&layout, &details, Bootloader::Grub),
            Vec::<Finding>::new()
        );
        details.esp_files = vec!["vmlinuz-linux".to_string()];
        if let Some(esp) = layout.partitions.first_mut() {
            esp.mount = ManualMount::Efi;
        }
        assert_eq!(
            check(&layout, &details, Bootloader::Limine),
            Vec::<Finding>::new()
        );

        // Formatted, or kept for the system that is replaced.
        details.esp_files = vec!["EFI/limine/BOOTX64.EFI".to_string()];
        layout.keep_home = true;
        assert_eq!(
            check(&layout, &details, Bootloader::Limine),
            Vec::<Finding>::new()
        );
        layout.keep_home = false;
        if let Some(esp) = layout.partitions.first_mut() {
            esp.format = true;
        }
        assert_eq!(
            check(&layout, &details, Bootloader::Limine),
            Vec::<Finding>::new()
        );

        // No other Linux is left on the disk: only a warning.
        if let Some(esp) = layout.partitions.first_mut() {
            esp.format = false;
        }
        details.table.partitions.truncate(2);
        let found = check(&layout, &details, Bootloader::Limine);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!crate::review::has_errors(&found), "{found:?}");
    }
}
