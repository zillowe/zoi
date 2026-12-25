//! Partitioning by hand in cfdisk, then giving each partition a use.
//!
//! As Anaconda's custom partitioning and archinstall's manual mode do, the
//! user lays the disk out and the installer takes it from there: before
//! cfdisk starts, [`instructions`] says exactly which partitions to make
//! for this machine and these choices; afterwards the partition table is
//! read again ([`crate::beside::inspect`]), each partition gets a use
//! ([`prefill`] guesses from the GPT partition types), [`validate`] says
//! what to fix, and [`set_up`] formats what is to be formatted and mounts
//! everything. Manual layouts are plain filesystems, with LUKS on `/` if
//! asked (a swap partition formatted beside it then gets a random key at
//! each start); LVM and RAID are the whole-disk mode's.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, anyhow};

use crate::beside::{DiskDetails, PartitionTable, TablePartition};
use crate::config::{
    Bootloader, Filesystem, ManualLayout, ManualMount, ManualPartition
};
use crate::disk::{self, FatMount, Layout, MountedFs};
use crate::parttype::{BIOS_BOOT, ESP, HOME, ROOT, ROOT_NAME, SWAP, XBOOTLDR};
use crate::reinstall::{self, LUKS_FSTYPE};
use crate::review::{Finding, Severity, gib};
use crate::run::Runner;

/// The smallest ESP that holds kernels, in bytes.
const ESP_KERNELS: u64 = 512 << 20;

/// Whether `partition`'s type is `kind`.
fn is(partition: &TablePartition, kind: uuid::Uuid) -> bool {
    crate::parttype::is(&partition.kind, kind)
}

/// The name cfdisk shows for a partition type.
#[must_use]
pub fn type_name(kind: &str) -> &'static str {
    use crate::parttype as types;
    let names = [
        (ESP, "EFI System"),
        (BIOS_BOOT, "BIOS boot"),
        (XBOOTLDR, "Linux extended boot"),
        (HOME, "Linux home"),
        (SWAP, "Linux swap"),
        (types::LINUX_FS, "Linux filesystem"),
        (types::LVM, "Linux LVM"),
        (types::RAID, "Linux RAID"),
        (types::LUKS, "Linux LUKS"),
        (types::MICROSOFT_BASIC, "Microsoft basic data"),
        (types::MICROSOFT_RESERVED, "Microsoft reserved"),
        (types::WINDOWS_RECOVERY, "Windows recovery")
    ];
    names
        .iter()
        .chain(&types::ROOTS)
        .find(|(guid, _)| crate::parttype::is(kind, *guid))
        .map_or("other", |(_, name)| name)
}

/// What the instructions depend on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Situation<'a> {
    /// The disk.
    pub device: &'a str,
    /// The machine started with UEFI.
    pub uefi: bool,
    /// The bootloader chosen.
    pub bootloader: Bootloader,
    /// The disk as it is now (`None`: it has no partition table yet).
    pub details: Option<&'a DiskDetails>,
    /// `/` is to be encrypted.
    pub encrypt: bool,
    /// The distribution's id (its own EFI directory is not another system).
    pub own: &'a str
}

/// The cfdisk keys, as the instructions list them.
const KEYS: &str = "In cfdisk: Up/Down choose a partition or \"Free space\"; \
                    Left/Right choose an action at the bottom. [New] makes a \
                    partition (type its size: 1M, 1G, 40G, or Enter for all \
                    the free space), [Type] sets its type from the list, \
                    [Write] saves the table (type \"yes\"), [Quit] leaves. \
                    Nothing changes on the disk before [Write].";

/// What to do in cfdisk on the disk of `situation`, step by step.
#[must_use]
pub fn instructions(situation: &Situation<'_>) -> String {
    let mut text = format!("Partitioning {} in cfdisk\n\n", situation.device);
    let details = situation.details;
    let label = details.map_or("", |d| d.table.label.as_str());
    match label {
        "" => text.push_str(
            "The disk has no partition table: cfdisk first asks for the label \
             type. Choose \"gpt\".\n\n"
        ),
        "gpt" => {}
        other => {
            let _ = writeln!(
                text,
                "The disk has a \"{other}\" partition table, and the \
                 installer needs GPT. Delete every partition, then write a \
                 GPT (or start again with \"Use a whole disk\").\n"
            );
        }
    }
    let partitions: &[TablePartition] =
        details.map_or(&[], |d| d.table.partitions.as_slice());
    let others: Vec<&TablePartition> = partitions
        .iter()
        .filter(|p| !is(p, ESP) && !is(p, BIOS_BOOT))
        .collect();
    if !others.is_empty() {
        text.push_str(
            "Other partitions are on this disk. Make the new ones in \"Free \
             space\" only: do not delete or resize the others. To make room \
             beside Windows, shrink its partition from Windows first (Disk \
             Management, Shrink Volume), then come back.\n\n"
        );
    }
    text.push_str("Make these partitions:\n");
    let mut step = 0;
    let mut item = |text: &mut String, line: String| {
        step += 1;
        let _ = writeln!(text, "  {step}. {line}");
    };
    let esp = partitions.iter().find(|p| is(p, ESP));
    if situation.uefi {
        let holds_kernels = situation.bootloader != Bootloader::Grub;
        match esp {
            Some(esp) => {
                let loaders = crate::beside::other_loaders(
                    &details.map(|d| d.esp_files.clone()).unwrap_or_default(),
                    situation.own
                );
                let size = details.map_or(0, |d| d.table.bytes(esp.size));
                let free = details.map_or(0, DiskDetails::boot_room);
                item(
                    &mut text,
                    format!(
                        "Keep the EFI System partition {} ({}{}): do not \
                         delete or format it.",
                        esp.node,
                        gib(size),
                        if loaders.is_empty() {
                            String::new()
                        } else {
                            format!(
                                ", holding {}",
                                loaders
                                    .iter()
                                    .map(|l| l.title.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        }
                    )
                );
                if holds_kernels && free < 1 << 30 {
                    item(
                        &mut text,
                        format!(
                            "It is too small for kernels, or holds those of \
                             another system: [New] 1G, [Type] \"Linux \
                             extended boot\" (a /boot {} reads beside the \
                             ESP).",
                            situation.bootloader.label()
                        )
                    );
                }
            }
            None => item(
                &mut text,
                if holds_kernels {
                    "[New] 1G, [Type] \"EFI System\" (the ESP; it holds the \
                     kernels)."
                        .to_string()
                } else {
                    "[New] 512M, [Type] \"EFI System\" (the ESP; GRUB keeps \
                     the kernels on /)."
                        .to_string()
                }
            )
        }
    } else {
        if !partitions.iter().any(|p| is(p, BIOS_BOOT)) {
            item(
                &mut text,
                "[New] 1M, [Type] \"BIOS boot\" (where the bootloader puts \
                 itself on a GPT disk)."
                    .to_string()
            );
        }
        if situation.bootloader == Bootloader::Limine {
            item(
                &mut text,
                "[New] 1G, [Type] \"Linux extended boot\" (Limine reads /boot \
                 from FAT)."
                    .to_string()
            );
        }
    }
    item(
        &mut text,
        format!(
            "[New] 8G or more (Enter takes all the free space), [Type] \
             \"{ROOT_NAME}\": /{}.",
            if situation.encrypt {
                " (leave it unformatted: the installer encrypts it with LUKS2)"
            } else {
                ""
            }
        )
    );
    if situation.encrypt && situation.bootloader == Bootloader::Grub {
        item(
            &mut text,
            "[New] 1G, [Type] \"Linux filesystem\": an unencrypted /boot, \
             which GRUB needs beside an encrypted /."
                .to_string()
        );
    }
    text.push_str(if situation.encrypt {
        "  Optional: \"Linux swap\" for swap, encrypted with a new random key \
         at each start. None for /home: it would not be encrypted, and has \
         room on the encrypted /.\n\n"
    } else {
        "  Optional: \"Linux home\" for /home, \"Linux swap\" (as large as the \
         RAM) for swap.\n\n"
    });
    text.push_str(
        "LVM and RAID are not set up here: use \"Use a whole disk\" for them, \
         or set them up yourself and use \"already mounted\".\n\n"
    );
    text.push_str(KEYS);
    text
}

/// The reference to `partition` a layout keeps: its PARTUUID, else its
/// device.
#[must_use]
pub fn reference(partition: &TablePartition) -> String {
    partition.uuid.as_ref().map_or_else(
        || partition.node.clone(),
        |u| format!("PARTUUID={}", u.to_ascii_lowercase())
    )
}

/// The partition of `details` that `reference` (a PARTUUID or a device)
/// names.
#[must_use]
pub fn find<'a>(
    details: &'a DiskDetails,
    reference: &str
) -> Option<&'a TablePartition> {
    find_in(&details.table, reference)
}

/// [`find`], in a partition table.
#[must_use]
pub fn find_in<'a>(
    table: &'a PartitionTable,
    reference: &str
) -> Option<&'a TablePartition> {
    table.partitions.iter().find(|p| {
        match reference.strip_prefix("PARTUUID=") {
            Some(uuid) => p
                .uuid
                .as_deref()
                .is_some_and(|u| u.eq_ignore_ascii_case(uuid)),
            None => p.node == reference
        }
    })
}

/// The filesystem type and label on `partition` (empty when none).
#[must_use]
pub fn filesystem_of<'a>(
    details: &'a DiskDetails,
    partition: &TablePartition
) -> (&'a str, &'a str) {
    details
        .filesystems
        .iter()
        .find(|(path, _, _)| *path == partition.node)
        .map(|(_, f, l)| (f.as_str(), l.as_str()))
        .unwrap_or_default()
}

/// The installer's filesystem named `fstype`, if it is one.
fn known_filesystem(fstype: &str) -> Option<Filesystem> {
    Filesystem::ALL.into_iter().find(|f| f.name() == fstype)
}

/// The uses the partition types of `details` suggest, with `bootloader`:
/// "EFI System" for the ESP (`/boot`, `/efi` beside an XBOOTLDR `/boot`,
/// or `/boot/efi` with GRUB), "Linux extended boot" for `/boot`, "Linux
/// root" of this architecture for `/`, "Linux home" and "Linux swap". A
/// partition with no filesystem is to be formatted; one with a filesystem is
/// kept, but `/`, which is formatted unless encryption is off and it holds
/// data.
#[must_use]
pub fn prefill(details: &DiskDetails, bootloader: Bootloader) -> ManualLayout {
    let table = &details.table;
    let has_xbootldr = table.partitions.iter().any(|p| is(p, XBOOTLDR));
    let mut partitions = Vec::new();
    for part in &table.partitions {
        let (fstype, _) = filesystem_of(details, part);
        let mount = if is(part, ESP) {
            match bootloader {
                Bootloader::Grub => ManualMount::BootEfi,
                _ if has_xbootldr => ManualMount::Efi,
                _ => ManualMount::Boot
            }
        } else if is(part, XBOOTLDR) {
            ManualMount::Boot
        } else if is(part, ROOT) {
            ManualMount::Root
        } else if is(part, HOME) {
            ManualMount::Home
        } else if is(part, SWAP) {
            ManualMount::Swap
        } else {
            continue;
        };
        let filesystem = mount.takes_filesystem().then(|| {
            known_filesystem(fstype)
                .unwrap_or_else(|| Filesystem::suggested(mount))
        });
        let format = match mount {
            ManualMount::Root => true,
            ManualMount::Swap => fstype != "swap",
            ManualMount::Boot | ManualMount::Efi | ManualMount::BootEfi => {
                fstype != "vfat"
            }
            _ => fstype.is_empty()
        };
        partitions.push(ManualPartition {
            partition: reference(part),
            mount,
            filesystem,
            format,
            format_anyway: false
        });
    }
    ManualLayout {
        device: table.device.clone(),
        partitions,
        encrypt: false,
        unlock: crate::config::Unlock::Passphrase,
        compress: true,
        keep_home: false
    }
}

/// An error telling what to fix.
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

/// What is wrong with `layout` on the disk `details` describes, for a
/// machine started with UEFI (`uefi`) booting with `bootloader`. `own` is
/// the distribution's id.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn validate(
    layout: &ManualLayout,
    details: &DiskDetails,
    uefi: bool,
    bootloader: Bootloader,
    own: &str
) -> Vec<Finding> {
    let mut found = Vec::new();
    let table = &details.table;
    if table.label != "gpt" {
        found.push(error(format!(
            "{} has no GPT: open cfdisk again and create a \"gpt\" label",
            layout.device
        )));
    }
    let mut assigned: Vec<(&ManualPartition, &TablePartition)> = Vec::new();
    for part in &layout.partitions {
        match find(details, &part.partition) {
            Some(found_part) => assigned.push((part, found_part)),
            None => found.push(error(format!(
                "{} is not a partition of {} any more: give the uses again",
                part.partition, layout.device
            )))
        }
    }
    let at = |mount: ManualMount| {
        assigned.iter().find(|(p, _)| p.mount == mount).copied()
    };
    match at(ManualMount::Root) {
        None => found.push(error(format!(
            "give one partition the mount point / (in cfdisk, of type \
             \"{ROOT_NAME}\")"
        ))),
        Some((_, part))
            if table.bytes(part.size) < disk::MIN_ROOT_GIB << 30 =>
        {
            found.push(error(format!(
                "{} is {}, too small for /: make it {} GiB or more in cfdisk",
                part.node,
                gib(table.bytes(part.size)),
                disk::MIN_ROOT_GIB
            )));
        }
        Some(_) => {}
    }
    if let Some((_, part)) = at(ManualMount::Home)
        && table.bytes(part.size) < disk::MIN_HOME_GIB << 30
    {
        found.push(error(format!("{} is too small for /home", part.node)));
    }

    // The ESP, and /boot.
    let esp_mounts =
        [ManualMount::Boot, ManualMount::Efi, ManualMount::BootEfi];
    let esp = assigned
        .iter()
        .find(|(p, t)| esp_mounts.contains(&p.mount) && is(t, ESP))
        .copied();
    let boot = at(ManualMount::Boot);
    if uefi {
        match esp {
            None => found.push(error(
                "this machine starts with UEFI: give the \"EFI System\" \
                 partition a mount point (make one in cfdisk if there is \
                 none: 1G, type \"EFI System\")"
                    .to_string()
            )),
            Some((p, t)) => {
                let wanted: &[ManualMount] = match bootloader {
                    Bootloader::Grub => &[ManualMount::BootEfi],
                    Bootloader::SystemdBoot | Bootloader::Limine => {
                        &[ManualMount::Boot, ManualMount::Efi]
                    }
                };
                if !wanted.contains(&p.mount) {
                    found.push(error(format!(
                        "with {}, the ESP {} is mounted at {}",
                        bootloader.label(),
                        t.node,
                        wanted
                            .iter()
                            .map(|m| m.path())
                            .collect::<Vec<_>>()
                            .join(" or ")
                    )));
                }
                let (fstype, _) = filesystem_of(details, t);
                if !p.format && fstype != "vfat" {
                    found.push(error(format!(
                        "the ESP {} holds no FAT filesystem: set it to be \
                         formatted",
                        t.node
                    )));
                }
                let loaders =
                    crate::beside::other_loaders(&details.esp_files, own);
                if p.format && !loaders.is_empty() && !p.format_anyway {
                    found.push(error(format!(
                        "the ESP {} holds {}: formatting it would make them \
                         unbootable. Keep it (do not format), or confirm \
                         formatting anyway",
                        t.node,
                        loaders
                            .iter()
                            .map(|l| l.title.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                if p.mount == ManualMount::Boot {
                    // The old system's kernels make room for the new ones.
                    let room = if p.format || layout.keep_home {
                        table.bytes(t.size)
                    } else {
                        details.esp_free
                    };
                    if room < ESP_KERNELS {
                        found.push(error(format!(
                            "the ESP {} has {} for kernels and needs 512 MiB: \
                             make a 1G \"Linux extended boot\" partition in \
                             cfdisk for /boot and mount the ESP at /efi",
                            t.node,
                            gib(room)
                        )));
                    }
                }
                if p.mount == ManualMount::Efi {
                    match boot {
                        Some((_, b)) if is(b, XBOOTLDR) => {}
                        _ => found.push(error(
                            "with the ESP at /efi, /boot must be a \"Linux \
                             extended boot\" partition (systemd-boot and \
                             Limine read the kernels from it)"
                                .to_string()
                        ))
                    }
                }
            }
        }
    } else if bootloader == Bootloader::Grub
        && !table.partitions.iter().any(|p| is(p, BIOS_BOOT))
    {
        found.push(error(
            "GRUB on a GPT disk in BIOS mode needs a \"BIOS boot\" partition: \
             make one in cfdisk ([New] 1M, [Type] \"BIOS boot\")"
                .to_string()
        ));
    } else if bootloader == Bootloader::Limine {
        if !table.partitions.iter().any(|p| is(p, BIOS_BOOT)) {
            found.push(error(
                "Limine on a GPT disk in BIOS mode needs a \"BIOS boot\" \
                 partition (1M)"
                    .to_string()
            ));
        }
        if boot.is_none() {
            found.push(error(
                "Limine needs a FAT /boot: give a \"Linux extended boot\" \
                 partition the mount point /boot"
                    .to_string()
            ));
        }
    }
    if let Some((p, t)) = boot
        && !is(t, ESP)
        && bootloader != Bootloader::Grub
    {
        if !is(t, XBOOTLDR) {
            found.push(error(format!(
                "/boot ({}) must be of type \"Linux extended boot\" for {}: \
                 change its type in cfdisk ([Type])",
                t.node,
                bootloader.label()
            )));
        } else if !p.format && filesystem_of(details, t).0 != "vfat" {
            found.push(error(format!(
                "/boot ({}) holds no FAT filesystem: set it to be formatted",
                t.node
            )));
        }
    }

    if uefi {
        found.extend(crate::disk_checks::replaced_on_kept_esp(
            layout, details, bootloader, own
        ));
    }

    // Each partition's own checks.
    for (p, t) in &assigned {
        let (fstype, label) = filesystem_of(details, t);
        // What it holds is known once it is open.
        let sealed = layout.keep_home && fstype == LUKS_FSTYPE;
        if is(t, BIOS_BOOT) {
            found.push(error(format!(
                "{} is the BIOS boot partition: give it no mount point",
                t.node
            )));
        }
        if is(t, ESP) && !esp_mounts.contains(&p.mount) {
            found.push(error(format!(
                "{} is an EFI System partition: it cannot be {}",
                t.node,
                p.mount.path()
            )));
        }
        if p.mount == ManualMount::Swap && !p.format && fstype != "swap" {
            found.push(error(format!(
                "{} holds no swap: set it to be formatted",
                t.node
            )));
        }
        // A FAT one is mounted as it is; others need the kernel's driver and
        // their tools, which come with the filesystems known here.
        if p.mount == ManualMount::Boot
            && !p.format
            && !is(t, ESP)
            && !is(t, XBOOTLDR)
            && p.filesystem.is_none()
            && fstype != "vfat"
            && known_filesystem(fstype).is_none()
        {
            found.push(error(format!(
                "/boot ({}) holds {}: set it to be formatted",
                t.node,
                if fstype.is_empty() {
                    "no filesystem".to_string()
                } else {
                    format!("{fstype}, which cannot be used for it")
                }
            )));
        }
        if (p.mount.takes_filesystem()
            || (p.mount == ManualMount::Boot
                && !is(t, ESP)
                && !is(t, XBOOTLDR)))
            && !p.format
            && !sealed
            && p.filesystem.is_some_and(|f| f.name() != fstype)
        {
            found.push(error(format!(
                "{} holds {}, not {}: format it, or choose {}",
                t.node,
                if fstype.is_empty() {
                    "no filesystem"
                } else {
                    fstype
                },
                p.filesystem.map_or("", Filesystem::name),
                if fstype.is_empty() {
                    "to format it"
                } else {
                    fstype
                }
            )));
        }
        if p.format && !fstype.is_empty() && !p.format_anyway {
            found.push(warning(format!(
                "formatting {} erases its {fstype} filesystem{}",
                t.node,
                if label.is_empty() {
                    String::new()
                } else {
                    format!(" \"{label}\"")
                }
            )));
        }
    }
    if !layout.keep_home
        && layout
            .partitions
            .iter()
            .any(|p| p.mount == ManualMount::Root && !p.format)
    {
        found.push(warning(
            "/ is not formatted: the system is installed over what it holds"
                .to_string()
        ));
    }
    found.extend(crate::disk_checks::unencrypted_beside_root(layout, details));
    found
}

/// The device `reference` names: from `details`, else (a PARTUUID not
/// read yet) as `/dev/disk/by-partuuid` has it.
pub(crate) fn device_of(details: &DiskDetails, reference: &str) -> String {
    find(details, reference).map_or_else(
        || {
            reference.strip_prefix("PARTUUID=").map_or_else(
                || reference.to_string(),
                |uuid| format!("/dev/disk/by-partuuid/{uuid}")
            )
        },
        |p| p.node.clone()
    )
}

/// The PARTUUID of the swap partition `part` when it is encrypted with a
/// new random key at each start: it is formatted, beside a `/` that gets
/// encrypted. `None` otherwise, and for a partition without a PARTUUID, as
/// another one could take its device's name and be overwritten.
#[must_use]
pub fn random_key_swap(
    layout: &ManualLayout,
    details: &DiskDetails,
    part: &ManualPartition
) -> Option<String> {
    if part.mount != ManualMount::Swap
        || !part.format
        || !layout.encrypt
        || layout.keep_home
    {
        return None;
    }
    find(details, &part.partition)?
        .uuid
        .as_ref()
        .map(|uuid| uuid.to_ascii_lowercase())
}

/// Formats what `layout` says to format on the disk `details` describes,
/// opens LUKS on `/` when asked, and mounts everything at `target`.
///
/// # Errors
///
/// Returns an error if a step fails.
#[allow(clippy::too_many_arguments)]
pub fn set_up(
    runner: &mut Runner,
    layout: &ManualLayout,
    details: &DiskDetails,
    passphrase: Option<&str>,
    swap_file: bool,
    own: &str,
    target: &Path
) -> Result<Layout> {
    let target_str = target.to_string_lossy().into_owned();
    let root = layout
        .at(ManualMount::Root)
        .ok_or_else(|| anyhow!("no partition is given /"))?;
    let root_partition = device_of(details, &root.partition);
    let mut result = Layout::default();

    disk::ensure_free(runner, &[&layout.device])?;
    // Nothing is changed before the system to replace was looked at.
    let previous = if layout.keep_home {
        runner.stage("Checking the system to replace");
        Some(reinstall::open(runner, layout, details, passphrase, own)?)
    } else {
        None
    };
    let root_fs = previous.as_ref().map_or_else(
        || root.filesystem.unwrap_or(Filesystem::Ext4),
        |p| p.root_fs
    );
    // A kept btrfs has its subvolumes replaced instead.
    let format_root =
        root.format || (previous.is_some() && root_fs != Filesystem::Btrfs);

    runner.stage("Creating filesystems");
    let root_device = if let Some(previous) = &previous {
        if layout.encrypt {
            reinstall::enroll(
                runner,
                previous,
                layout.unlock,
                passphrase.unwrap_or_default()
            )?;
            result.unlock = layout.unlock;
        }
        result.luks.clone_from(&previous.luks);
        previous.root.clone()
    } else if layout.encrypt {
        let secret = passphrase
            .ok_or_else(|| anyhow!("disk encryption needs a passphrase"))?;
        let (device, volume) =
            disk::luks(runner, &root_partition, "root", secret, None)?;
        disk::enroll(runner, &root_partition, layout.unlock, secret)?;
        result.luks.push(volume);
        result.unlock = layout.unlock;
        device
    } else {
        root_partition
    };
    if format_root {
        disk::mkfs(runner, root_fs, "root", &root_device)?;
    }
    let mut others: Vec<&ManualPartition> = layout
        .partitions
        .iter()
        .filter(|p| p.mount != ManualMount::Root && p.format)
        .collect();
    others.sort_by_key(|p| p.mount.path().len());
    for part in &others {
        let device = device_of(details, &part.partition);
        let table_part = find(details, &part.partition);
        match part.mount {
            ManualMount::Swap
                if random_key_swap(layout, details, part).is_some() =>
            {
                // Made anew at each start: only what it was goes now.
                runner.run("wipefs", &["--all", &device])?;
            }
            ManualMount::Swap => {
                runner.run("mkswap", &["-L", "swap", &device])?;
            }
            ManualMount::Home | ManualMount::Var | ManualMount::Srv => {
                disk::mkfs(
                    runner,
                    part.filesystem.unwrap_or(Filesystem::Ext4),
                    part.mount.path().trim_start_matches('/'),
                    &device
                )?;
            }
            _ if is_fat(part, table_part, "") => {
                let label = if table_part.is_some_and(|t| is(t, ESP)) {
                    "ESP"
                } else {
                    "BOOT"
                };
                runner.run("mkfs.fat", &["-F", "32", "-n", label, &device])?;
            }
            _ => disk::mkfs(
                runner,
                part.filesystem.unwrap_or(Filesystem::Ext4),
                "boot",
                &device
            )?
        }
    }

    let root_ref = if layout.encrypt {
        root_device.clone()
    } else {
        format!("UUID={}", disk::uuid_of(runner, &root_device)?)
    };
    result.root_device.clone_from(&root_ref);
    result.root_fstype = root_fs.name().to_string();
    runner.stage(&format!("Mounting at {target_str}"));
    if root_fs == Filesystem::Btrfs && (format_root || layout.keep_home) {
        disk::mount_btrfs_subvolumes(
            runner,
            &disk::BtrfsRoot {
                device: &root_device,
                reference: &root_ref,
                compress: layout.compress,
                swap_file,
                replace: layout.keep_home,
                elsewhere: [ManualMount::Home, ManualMount::Srv]
                    .into_iter()
                    .filter(|mount| layout.at(*mount).is_some())
                    .map(ManualMount::path)
                    .collect()
            },
            target,
            &mut result
        )?;
    } else {
        runner.run("mount", &[&root_device, &target_str])?;
        result.filesystems.push(MountedFs {
            device: root_ref,
            mount: "/".to_string(),
            fstype: root_fs.name().to_string(),
            options: if root_fs == Filesystem::Btrfs && layout.compress {
                "compress=zstd,noatime".to_string()
            } else {
                "defaults,noatime".to_string()
            }
        });
    }

    // The rest, parents first.
    let mut mounts: Vec<&ManualPartition> = layout
        .partitions
        .iter()
        .filter(|p| p.mount != ManualMount::Root)
        .collect();
    mounts.sort_by_key(|p| p.mount.path().len());
    let esp_kept = layout.partitions.iter().any(|p| {
        !p.format && find(details, &p.partition).is_some_and(|t| is(t, ESP))
    });
    let mut encrypted_swaps = 0;
    for part in mounts {
        let table_part = find(details, &part.partition);
        if let Some(uuid) = random_key_swap(layout, details, part) {
            encrypted_swaps += 1;
            let name = match encrypted_swaps {
                1 => "swap".to_string(),
                number => format!("swap{number}")
            };
            let crypttab = result.crypttab.get_or_insert_default();
            let _ = writeln!(
                crypttab,
                "{name} PARTUUID={uuid} /dev/urandom \
                 swap,nofail,cipher=aes-xts-plain64,size=512"
            );
            result.filesystems.push(MountedFs {
                device: format!("/dev/mapper/{name}"),
                mount: "none".to_string(),
                fstype: "swap".to_string(),
                options: "defaults,nofail".to_string()
            });
            continue;
        }
        // The kept /home, open if it is encrypted.
        let kept_home = previous
            .as_ref()
            .filter(|_| part.mount == ManualMount::Home)
            .and_then(|p| p.home.clone());
        let device = kept_home.as_ref().map_or_else(
            || device_of(details, &part.partition),
            |(device, _)| device.clone()
        );
        let reference = if device.starts_with("/dev/mapper/") {
            device.clone()
        } else {
            format!("UUID={}", disk::uuid_of(runner, &device)?)
        };
        if part.mount == ManualMount::Swap {
            result.filesystems.push(MountedFs {
                device: reference,
                mount: "none".to_string(),
                fstype: "swap".to_string(),
                options: "defaults".to_string()
            });
            continue;
        }
        let path = part.mount.path();
        let dir = format!("{}{path}", target_str.trim_end_matches('/'));
        runner.run("mkdir", &["-p", &dir])?;
        // What a partition used as it is holds, which /etc/fstab must say.
        let held = table_part
            .filter(|_| !part.format)
            .map_or("", |t| filesystem_of(details, t).0);
        if is_fat(part, table_part, held) {
            let fat = FatMount {
                device: device.clone(),
                mount: path.to_string(),
                format: None,
                esp: table_part.is_some_and(|t| is(t, ESP))
            };
            runner.run("mount", &["-o", "umask=0077", &device, &dir])?;
            if layout.keep_home {
                reinstall::clean_boot(runner, &dir, own)?;
            }
            result.filesystems.push(MountedFs {
                device: reference,
                mount: path.to_string(),
                fstype: "vfat".to_string(),
                options: "umask=0077".to_string()
            });
            if fat.esp {
                result.esp = Some(path.to_string());
                result.fat_partition = Some(device);
            } else if table_part.is_none_or(|t| is(t, XBOOTLDR)) {
                result.xbootldr = Some(path.to_string());
            }
        } else {
            let fs = kept_home.map_or_else(
                || {
                    known_filesystem(held)
                        .or(part.filesystem)
                        .unwrap_or(Filesystem::Ext4)
                },
                |(_, fs)| fs
            );
            let options = if fs == Filesystem::Btrfs && layout.compress {
                "compress=zstd,noatime"
            } else {
                "defaults,noatime"
            };
            runner.run("mount", &["-o", options, &device, &dir])?;
            result.filesystems.push(MountedFs {
                device: reference,
                mount: path.to_string(),
                fstype: fs.name().to_string(),
                options: options.to_string()
            });
        }
    }
    // A FAT /boot beside a GRUB ESP is just /boot, not XBOOTLDR.
    if result.esp.as_deref() == Some("/boot/efi") {
        result.xbootldr = None;
    }
    result.boot_disk = Some(layout.device.clone());
    result.bios_boot_partition = details
        .table
        .partitions
        .iter()
        .find(|p| is(p, BIOS_BOOT))
        .and_then(|p| crate::beside::partition_number(&p.node));
    if esp_kept {
        result.other_systems =
            crate::beside::other_loaders(&details.esp_files, own);
    }
    Ok(result)
}

/// Whether `part` is a FAT partition: the ESP, an XBOOTLDR `/boot`, or a
/// `/boot` used as it is that `held` (the filesystem on it) says is FAT.
fn is_fat(
    part: &ManualPartition,
    table: Option<&TablePartition>,
    held: &str
) -> bool {
    matches!(
        part.mount,
        ManualMount::Boot | ManualMount::Efi | ManualMount::BootEfi
    ) && (table.is_some_and(|t| is(t, ESP) || is(t, XBOOTLDR))
        || part.mount != ManualMount::Boot
        || held == "vfat")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beside::parse_sfdisk;

    /// A GPT disk the user laid out in cfdisk: ESP, root, home, swap.
    fn laid_out() -> DiskDetails {
        DiskDetails {
            table: parse_sfdisk(
                &r#"{"partitiontable": {"label": "gpt", "device": "/dev/vda",
                "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/vda1", "start": 2048, "size": 2097152,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
                   "uuid": "AAAA-1"},
                  {"node": "/dev/vda2", "start": 2099200, "size": 83886080,
                   "type": "ROOT",
                   "uuid": "BBBB-2"},
                  {"node": "/dev/vda3", "start": 85985280, "size": 104857600,
                   "type": "933AC7E1-2EB4-4F13-B844-0E14E2AEF915",
                   "uuid": "CCCC-3"},
                  {"node": "/dev/vda4", "start": 190842880, "size": 8388608,
                   "type": "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F",
                   "uuid": "DDDD-4"}
                ]}}"#
                    .replace("ROOT", &crate::parttype::sfdisk(ROOT))
            )
            .expect("table"),
            filesystems: vec![(
                "/dev/vda3".to_string(),
                "ext4".to_string(),
                "home".to_string()
            )],
            esp_free: 0,
            esp_files: Vec::new()
        }
    }

    /// The situation of `details` on a UEFI machine with systemd-boot.
    fn situation(details: Option<&DiskDetails>) -> Situation<'_> {
        Situation {
            device: "/dev/vda",
            uefi: true,
            bootloader: Bootloader::SystemdBoot,
            details,
            encrypt: false,
            own: "parlex"
        }
    }

    #[test]
    fn an_empty_disk_gets_a_gpt_and_an_esp_for_kernels() {
        let text = instructions(&situation(None));
        for wanted in [
            "cfdisk first asks for the label type. Choose \"gpt\"",
            "1. [New] 1G, [Type] \"EFI System\" (the ESP; it holds the \
             kernels)",
            "2. [New] 8G or more",
            ROOT_NAME,
            "\"Linux home\"",
            "\"Linux swap\"",
            "[Write] saves the table (type \"yes\")",
            "[Quit]"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
        assert!(!text.contains("Windows"), "{text}");
    }

    #[test]
    fn bios_grub_and_encryption_change_the_instructions() {
        let mut s = situation(None);
        s.uefi = false;
        s.bootloader = Bootloader::Grub;
        s.encrypt = true;
        let text = instructions(&s);
        assert!(text.contains("[New] 1M, [Type] \"BIOS boot\""), "{text}");
        assert!(!text.contains("EFI System"), "{text}");
        assert!(text.contains("installer encrypts it with LUKS2"), "{text}");
        assert!(text.contains("an unencrypted /boot"), "{text}");
        // It would stay unencrypted.
        assert!(!text.contains("\"Linux home\""), "{text}");
        assert!(text.contains("new random key"), "{text}");
        s.uefi = true;
        s.encrypt = false;
        let text = instructions(&s);
        assert!(text.contains("[New] 512M, [Type] \"EFI System\""), "{text}");
    }

    #[test]
    fn beside_windows_the_esp_is_kept_and_xbootldr_added() {
        let details = DiskDetails {
            table: parse_sfdisk(
                r#"{"partitiontable": {"label": "gpt", "device": "/dev/nvme0n1",
                "firstlba": 2048, "lastlba": 1073741790, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/nvme0n1p1", "start": 2048, "size": 204800,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"},
                  {"node": "/dev/nvme0n1p2", "start": 206848, "size": 419430400,
                   "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"}]}}"#
            )
            .expect("table"),
            filesystems: Vec::new(),
            esp_free: 60 << 20,
            esp_files: vec!["EFI/Microsoft/Boot/bootmgfw.efi".to_string()]
        };
        let mut s = situation(Some(&details));
        s.device = "/dev/nvme0n1";
        let text = instructions(&s);
        for wanted in [
            "Make the new ones in \"Free space\" only",
            "shrink its partition from Windows first",
            "Keep the EFI System partition /dev/nvme0n1p1 (0.1 GiB, holding \
             Windows Boot Manager)",
            "[Type] \"Linux extended boot\""
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
        assert!(!text.contains("cfdisk first asks"), "{text}");
    }

    #[test]
    fn uses_are_guessed_from_the_partition_types() {
        let details = laid_out();
        let layout = prefill(&details, Bootloader::SystemdBoot);
        let uses: Vec<(&str, ManualMount, bool)> = layout
            .partitions
            .iter()
            .map(|p| (p.partition.as_str(), p.mount, p.format))
            .collect();
        assert_eq!(
            uses,
            [
                ("PARTUUID=aaaa-1", ManualMount::Boot, true),
                ("PARTUUID=bbbb-2", ManualMount::Root, true),
                // /home holds data: kept.
                ("PARTUUID=cccc-3", ManualMount::Home, false),
                ("PARTUUID=dddd-4", ManualMount::Swap, true)
            ]
        );
        let grub = prefill(&details, Bootloader::Grub);
        assert_eq!(
            grub.partitions.first().map(|p| p.mount),
            Some(ManualMount::BootEfi)
        );
        assert_eq!(type_name(&crate::parttype::sfdisk(SWAP)), "Linux swap");
        assert_eq!(
            type_name("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"),
            "Microsoft basic data"
        );
        assert_eq!(type_name("0000"), "other");
    }

    #[test]
    fn a_good_layout_passes_and_mistakes_are_explained() {
        let details = laid_out();
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        let found = validate(
            &layout,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        assert!(!crate::review::has_errors(&found), "{found:?}");

        // GRUB wants the ESP at /boot/efi; no root; home formatted.
        layout.partitions.retain(|p| p.mount != ManualMount::Root);
        if let Some(home) = layout.partitions.get_mut(1) {
            home.format = true;
        }
        let found =
            validate(&layout, &details, true, Bootloader::Grub, "parlex");
        let all: Vec<&str> = found.iter().map(|f| f.text.as_str()).collect();
        assert!(all.iter().any(|t| t.contains("mount point /")), "{all:?}");
        assert!(
            all.iter().any(|t| t.contains("mounted at /boot/efi")),
            "{all:?}"
        );
        assert!(
            found.iter().any(|f| f.severity == Severity::Warning
                && f.text.contains("erases its ext4 filesystem \"home\"")),
            "{all:?}"
        );
    }

    #[test]
    fn other_systems_loaders_and_bios_boot_are_protected() {
        let mut details = laid_out();
        details.esp_files = vec!["EFI/fedora/shimx64.efi".to_string()];
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        let found = validate(
            &layout,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        assert!(
            found.iter().any(|f| f.text.contains("holds fedora")),
            "{found:?}"
        );
        if let Some(esp) = layout.partitions.first_mut() {
            esp.format_anyway = true;
        }
        let found = validate(
            &layout,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        assert!(!found.iter().any(|f| f.text.contains("holds fedora")));

        // BIOS: GRUB needs a BIOS boot partition.
        let found =
            validate(&layout, &details, false, Bootloader::Grub, "parlex");
        assert!(found.iter().any(|f| f.text.contains("\"BIOS boot\"")));

        // A kept ESP without FAT, a kept swap without swap, and a
        // partition that is gone.
        if let Some(esp) = layout.partitions.first_mut() {
            esp.format = false;
        }
        if let Some(swap) = layout.partitions.get_mut(3) {
            swap.format = false;
        }
        layout.partitions.push(ManualPartition {
            partition: "/dev/vda9".to_string(),
            mount: ManualMount::Efi,
            filesystem: None,
            format: false,
            format_anyway: false
        });
        let found = validate(
            &layout,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        let all: Vec<&str> = found.iter().map(|f| f.text.as_str()).collect();
        assert!(all.iter().any(|t| t.contains("holds no FAT")), "{all:?}");
        assert!(all.iter().any(|t| t.contains("holds no swap")), "{all:?}");
        assert!(
            all.iter()
                .any(|t| t.contains("/dev/vda9 is not a partition"))
        );
        let mut dos = laid_out();
        dos.table = PartitionTable {
            label: "dos".to_string(),
            ..dos.table
        };
        let found = validate(
            &prefill(&dos, Bootloader::Grub),
            &dos,
            false,
            Bootloader::Grub,
            "parlex"
        );
        assert!(found.iter().any(|f| f.text.contains("has no GPT")));
    }

    #[test]
    fn var_and_srv_can_have_partitions_of_their_own() {
        let details = laid_out();
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        for part in &mut layout.partitions {
            match part.mount {
                ManualMount::Root => part.filesystem = Some(Filesystem::Ext4),
                ManualMount::Home => {
                    part.mount = ManualMount::Srv;
                    part.format = true;
                }
                ManualMount::Swap => {
                    part.mount = ManualMount::Var;
                    part.filesystem = Some(Filesystem::Xfs);
                }
                _ => {}
            }
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let result = set_up(
            &mut runner,
            &layout,
            &details,
            None,
            false,
            "parlex",
            &dir.path().join("mnt")
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for step in ["-L srv /dev/vda3", "mkfs.xfs", "-L var /dev/vda4"] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        for (mount, fstype) in [("/srv", "ext4"), ("/var", "xfs")] {
            assert!(
                result
                    .filesystems
                    .iter()
                    .any(|f| f.mount == mount && f.fstype == fstype),
                "{mount}: {:?}",
                result.filesystems
            );
        }
    }

    /// A `/boot` used as it is with GRUB, holding `fstype`: the layout, and
    /// the disk with it.
    fn with_kept_boot(fstype: &str) -> (ManualLayout, DiskDetails) {
        let mut details = laid_out();
        // The swap partition of the layout becomes /boot.
        if let Some(part) = details.table.partitions.get_mut(3) {
            part.kind = crate::parttype::LINUX_FS.to_string();
        }
        details.filesystems.push((
            "/dev/vda4".to_string(),
            fstype.to_string(),
            String::new()
        ));
        let mut layout = prefill(&details, Bootloader::Grub);
        layout.partitions.push(ManualPartition {
            partition: "/dev/vda4".to_string(),
            mount: ManualMount::Boot,
            filesystem: None,
            format: false,
            format_anyway: false
        });
        (layout, details)
    }

    #[test]
    fn a_kept_boot_is_mounted_as_what_it_holds() {
        for (fstype, wanted) in
            [("xfs", "xfs"), ("vfat", "vfat"), ("btrfs", "btrfs")]
        {
            let (layout, details) = with_kept_boot(fstype);
            let found =
                validate(&layout, &details, true, Bootloader::Grub, "parlex");
            assert!(!crate::review::has_errors(&found), "{found:?}");
            let dir = tempfile::tempdir().expect("tempdir");
            let mut runner = Runner::new(true, Some(dir.path()));
            let result = set_up(
                &mut runner,
                &layout,
                &details,
                None,
                false,
                "parlex",
                &dir.path().join("mnt")
            )
            .expect("dry run");
            let boot = result.filesystems.iter().find(|f| f.mount == "/boot");
            assert_eq!(boot.map(|b| b.fstype.as_str()), Some(wanted));
            assert_eq!(result.xbootldr, None);
        }
    }

    #[test]
    fn a_kept_boot_has_to_hold_a_usable_filesystem() {
        let errors = |layout: &ManualLayout, details: &DiskDetails| {
            validate(layout, details, true, Bootloader::Grub, "parlex")
                .into_iter()
                .filter(|f| f.severity == Severity::Error)
                .map(|f| f.text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        for fstype in ["", "ntfs"] {
            let (layout, details) = with_kept_boot(fstype);
            let all = errors(&layout, &details);
            assert!(all.contains("/boot (/dev/vda4) holds"), "{all}");
        }
        let (mut layout, details) = with_kept_boot("xfs");
        if let Some(boot) = layout.partitions.last_mut() {
            boot.filesystem = Some(Filesystem::Ext4);
        }
        let all = errors(&layout, &details);
        assert!(all.contains("holds xfs, not ext4"), "{all}");
    }

    #[test]
    fn unencrypted_partitions_beside_an_encrypted_root_are_told() {
        let details = laid_out();
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        let told = |layout: &ManualLayout| {
            validate(layout, &details, true, Bootloader::SystemdBoot, "parlex")
                .into_iter()
                .filter(|f| f.text.contains("is not encrypted"))
                .count()
        };
        assert_eq!(told(&layout), 0);
        layout.encrypt = true;
        assert_eq!(told(&layout), 1, "/home, not the new swap");
        for part in &mut layout.partitions {
            if part.mount == ManualMount::Swap {
                part.format = false;
            }
        }
        assert_eq!(told(&layout), 2, "a swap used as it is, and /home");
    }

    #[test]
    fn a_dry_run_formats_only_what_it_is_told_to() {
        let details = laid_out();
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        layout.encrypt = true;
        if let Some(root) = layout.partitions.get_mut(1) {
            root.filesystem = Some(Filesystem::Btrfs);
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let result = set_up(
            &mut runner,
            &layout,
            &details,
            Some("secret"),
            false,
            "parlex",
            &dir.path().join("mnt")
        )
        .expect("dry run");
        assert_eq!(result.esp.as_deref(), Some("/boot"));
        assert_eq!(result.root_device, "/dev/mapper/root");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for step in [
            "luksFormat --type luks2 --batch-mode --key-file=- /dev/vda2",
            "mkfs.btrfs -f -L root /dev/mapper/root",
            "mkfs.fat -F 32 -n ESP /dev/vda1",
            "wipefs --all /dev/vda4",
            "btrfs subvolume create",
            "mount -o umask=0077 /dev/vda1",
            "mount -o defaults,noatime /dev/vda3"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("mkfs.ext4"), "/home is kept\n{log}");
        assert!(!log.contains("@home"), "/home is its own partition\n{log}");
        assert!(!log.contains("mkswap"), "it is made at each start\n{log}");
        let swap = result.filesystems.iter().find(|f| f.fstype == "swap");
        assert!(
            swap.is_some_and(|s| s.device == "/dev/mapper/swap"
                && s.options.contains("nofail"))
        );
        let crypttab = result.crypttab.unwrap_or_default();
        assert!(
            crypttab.starts_with("swap PARTUUID=dddd-4 /dev/urandom swap,"),
            "{crypttab}"
        );
    }

    #[test]
    fn every_encrypted_swap_has_a_name_of_its_own() {
        let mut details = laid_out();
        let mut second =
            details.table.partitions.last().cloned().expect("swap");
        second.node = "/dev/vda5".to_string();
        second.uuid = Some("eeee-5".to_string());
        details.table.partitions.push(second);
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        layout.encrypt = true;
        layout
            .partitions
            .retain(|p| p.partition != "PARTUUID=eeee-5");
        layout.partitions.push(ManualPartition {
            partition: "PARTUUID=eeee-5".to_string(),
            mount: ManualMount::Swap,
            filesystem: None,
            format: true,
            format_anyway: false
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let result = set_up(
            &mut Runner::new(true, Some(dir.path())),
            &layout,
            &details,
            Some("secret"),
            false,
            "parlex",
            &dir.path().join("mnt")
        )
        .expect("dry run");
        let crypttab = result.crypttab.unwrap_or_default();
        let opened: Vec<String> = crypttab
            .lines()
            .map(|l| l.split(' ').take(2).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(opened, ["swap PARTUUID=dddd-4", "swap2 PARTUUID=eeee-5"]);
        let used: Vec<&str> = result
            .filesystems
            .iter()
            .filter(|f| f.fstype == "swap")
            .map(|f| f.device.as_str())
            .collect();
        assert_eq!(used, ["/dev/mapper/swap", "/dev/mapper/swap2"]);
    }

    #[test]
    fn swap_beside_an_unencrypted_root_is_formatted_once() {
        let details = laid_out();
        let layout = prefill(&details, Bootloader::SystemdBoot);
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let result = set_up(
            &mut runner,
            &layout,
            &details,
            None,
            false,
            "parlex",
            &dir.path().join("mnt")
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(log.contains("mkswap -L swap /dev/vda4"), "{log}");
        assert_eq!(result.crypttab, None);
        let swap = result.filesystems.iter().find(|f| f.fstype == "swap");
        assert!(swap.is_some_and(|s| s.device == "UUID=<UUID of /dev/vda4>"));
    }

    #[test]
    fn only_a_new_swap_with_a_name_of_its_own_gets_a_random_key() {
        let mut details = laid_out();
        let mut layout = prefill(&details, Bootloader::SystemdBoot);
        let key = |layout: &ManualLayout, details: &DiskDetails| {
            layout
                .at(ManualMount::Swap)
                .and_then(|p| random_key_swap(layout, details, p))
        };
        assert_eq!(key(&layout, &details), None);
        layout.encrypt = true;
        assert_eq!(key(&layout, &details).as_deref(), Some("dddd-4"));
        layout.keep_home = true;
        assert_eq!(key(&layout, &details), None);
        layout.keep_home = false;
        // Without a PARTUUID, /dev/vda4 could be another disk's tomorrow.
        for part in &mut details.table.partitions {
            part.uuid = None;
        }
        for part in &mut layout.partitions {
            if part.mount == ManualMount::Swap {
                part.partition = "/dev/vda4".to_string();
            }
        }
        assert_eq!(key(&layout, &details), None);
    }
}
