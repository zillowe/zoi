//! Installing again over a system of this distribution, keeping `/home`.
//!
//! The disk keeps its partitions: a [`ManualLayout`] with `keep_home` is made
//! from them ([`layout`]). On btrfs only the subvolumes the installer makes
//! for the system are replaced, so `@home`, `@srv`, those of containers and
//! virtual machines, and subvolumes of the user's own stay; a separate `/home`
//! partition is mounted as it is, and `/` beside it formatted. LUKS volumes are
//! opened, not made again. Before anything is changed, the old system is looked
//! at ([`check`]): what is not this distribution, or has no `/home` that can be
//! kept, is refused.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::beside::{DiskDetails, TablePartition};
use crate::config::{
    Bootloader, Filesystem, ManualLayout, ManualMount, Unlock
};
use crate::disk::{self, LuksVolume};
use crate::parttype::{HOME, ROOT, XBOOTLDR};
use crate::run::{Event, Progress, Runner};

/// What `blkid` and `lsblk` call a LUKS partition.
pub const LUKS_FSTYPE: &str = "crypto_LUKS";

/// Where the old system is mounted, read-only, to look at it.
const CHECK_DIR: &str = "/run/zoios-installer/previous";

/// The partitions of `details` whose type is `kind`.
fn of_type(details: &DiskDetails, kind: uuid::Uuid) -> Vec<&TablePartition> {
    details
        .table
        .partitions
        .iter()
        .filter(|p| crate::parttype::is(&p.kind, kind))
        .collect()
}

/// The filesystem type of `partition`.
fn fstype<'a>(details: &'a DiskDetails, partition: &TablePartition) -> &'a str {
    crate::manual::filesystem_of(details, partition).0
}

/// The installer's filesystem named `name`, if it is one.
fn known(name: &str) -> Option<Filesystem> {
    Filesystem::ALL.into_iter().find(|f| f.name() == name)
}

/// The bootloader the system on the disk was installed with, as far as its
/// partitions tell, so the new one fits them: GRUB when its directory (named
/// `own`) is on the ESP, Limine when it is on the ESP or a BIOS machine has
/// a FAT `/boot`.
#[must_use]
pub fn previous_bootloader(
    details: &DiskDetails,
    uefi: bool,
    own: &str
) -> Option<Bootloader> {
    if uefi {
        let grub = format!("EFI/{own}/grub").to_ascii_lowercase();
        details
            .esp_files
            .iter()
            .any(|f| f.to_ascii_lowercase().starts_with(&grub))
            .then_some(Bootloader::Grub)
            .or_else(|| {
                crate::beside::holds_limine(&details.esp_files)
                    .then_some(Bootloader::Limine)
            })
    } else {
        (!of_type(details, XBOOTLDR).is_empty()).then_some(Bootloader::Limine)
    }
}

/// The layout installing again on the disk `details` describes with
/// `bootloader`, keeping `/home`.
///
/// # Errors
///
/// Returns why `/home` cannot be kept on this disk, for people.
pub fn layout(
    details: &DiskDetails,
    bootloader: Bootloader
) -> Result<ManualLayout, String> {
    let device = &details.table.device;
    let roots = of_type(details, ROOT);
    let root = match roots.as_slice() {
        [root] => *root,
        [] => {
            return Err(format!(
                "{device} has no \"{}\" partition holding a system to replace \
                 (one on LVM or RAID cannot be replaced here)",
                crate::parttype::ROOT_NAME
            ));
        }
        _ => {
            return Err(format!(
                "{device} has several \"{}\" partitions: partition manually, \
                 choosing the one to format and the /home to keep",
                crate::parttype::ROOT_NAME
            ));
        }
    };
    let homes = of_type(details, HOME);
    if homes.len() > 1 {
        return Err(format!(
            "{device} has several \"Linux home\" partitions: partition \
             manually, choosing the one to keep"
        ));
    }
    let home = homes.first().copied();
    let root_type = fstype(details, root);
    let encrypt = root_type == LUKS_FSTYPE;
    // What LUKS holds is only known once it is open.
    let root_fs = if encrypt {
        Filesystem::Btrfs
    } else {
        known(root_type).ok_or_else(|| {
            format!(
                "{} holds {}, not a system this installer can replace",
                root.node,
                if root_type.is_empty() {
                    "no filesystem"
                } else {
                    root_type
                }
            )
        })?
    };
    if root_fs != Filesystem::Btrfs && home.is_none() {
        return Err(format!(
            "/home is on the same {} filesystem as the system on {}, which is \
             formatted: back it up, then use the whole disk",
            root_fs.name(),
            root.node
        ));
    }
    if let Some(home) = home {
        match fstype(details, home) {
            LUKS_FSTYPE if encrypt => {}
            LUKS_FSTYPE => {
                return Err(format!(
                    "/home ({}) is encrypted and / is not: open it and use \
                     \"already mounted\"",
                    home.node
                ));
            }
            other if known(other).is_some() => {}
            other => {
                return Err(format!(
                    "/home ({}) holds {}, which cannot be kept",
                    home.node,
                    if other.is_empty() {
                        "no filesystem"
                    } else {
                        other
                    }
                ));
            }
        }
    }
    let mut layout = crate::manual::prefill(details, bootloader);
    layout.keep_home = true;
    layout.encrypt = encrypt;
    for part in &mut layout.partitions {
        if part.mount == ManualMount::Root {
            part.filesystem = Some(root_fs);
            part.format = root_fs != Filesystem::Btrfs;
        }
    }
    Ok(layout)
}

/// The old system's volumes, open.
#[derive(Debug, Clone)]
pub(crate) struct Previous {
    /// The device of `/`.
    pub root: String,
    /// Its filesystem.
    pub root_fs: Filesystem,
    /// The device and filesystem of a separate `/home`.
    pub home: Option<(String, Filesystem)>,
    /// The LUKS volumes opened.
    pub luks: Vec<LuksVolume>,
    /// The partitions they are on.
    pub luks_partitions: Vec<String>
}

/// Opens the LUKS volume on `partition` as `name`; its device.
fn open_luks(
    runner: &mut Runner,
    partition: &str,
    name: &str,
    passphrase: &str,
    luks: &mut Vec<LuksVolume>
) -> Result<String> {
    runner
        .run_with_secret(
            "cryptsetup",
            &["open", "--key-file=-", partition, name],
            passphrase
        )
        .with_context(|| {
            format!("the passphrase does not open the encrypted {partition}")
        })?;
    luks.push(LuksVolume {
        uuid: disk::uuid_of(runner, partition)?,
        name: name.to_string()
    });
    Ok(format!("/dev/mapper/{name}"))
}

/// The filesystem on `device`; `planned` in a dry run, where it is not open.
fn filesystem_on(
    runner: &Runner,
    device: &str,
    planned: Filesystem
) -> Result<Filesystem> {
    if runner.dry_run() {
        return Ok(planned);
    }
    let found = Runner::query("blkid", &["-s", "TYPE", "-o", "value", device])?;
    let found = found.trim();
    known(found).ok_or_else(|| {
        anyhow!(
            "{device} holds {found}, not a system this installer can replace \
             (LVM and RAID are not supported here)"
        )
    })
}

/// Opens the old system's volumes and looks at it, changing nothing; what
/// was opened is closed again when it is refused.
pub(crate) fn open(
    runner: &mut Runner,
    layout: &ManualLayout,
    details: &DiskDetails,
    passphrase: Option<&str>,
    own: &str
) -> Result<Previous> {
    let mut luks = Vec::new();
    let result =
        open_volumes(runner, layout, details, passphrase, own, &mut luks);
    if result.is_err() {
        close(runner, &luks);
    }
    result
}

/// Closes the LUKS volumes `luks`.
fn close(runner: &mut Runner, luks: &[LuksVolume]) {
    for volume in luks.iter().rev() {
        let _ = runner.run("cryptsetup", &["close", &volume.name]);
    }
}

/// [`open`], adding each LUKS volume it opens to `luks`.
fn open_volumes(
    runner: &mut Runner,
    layout: &ManualLayout,
    details: &DiskDetails,
    passphrase: Option<&str>,
    own: &str,
    luks: &mut Vec<LuksVolume>
) -> Result<Previous> {
    let root = layout
        .at(ManualMount::Root)
        .ok_or_else(|| anyhow!("no partition is given /"))?;
    let mut luks_partitions = Vec::new();
    let mut device = crate::manual::device_of(details, &root.partition);
    let secret = passphrase.unwrap_or_default();
    if layout.encrypt {
        luks_partitions.push(device.clone());
        device = open_luks(runner, &device, "root", secret, luks)?;
    }
    let root_fs = filesystem_on(
        runner,
        &device,
        root.filesystem.unwrap_or(Filesystem::Btrfs)
    )?;
    let home = match layout.at(ManualMount::Home) {
        None => None,
        Some(part) => {
            let mut home = crate::manual::device_of(details, &part.partition);
            let encrypted = crate::manual::find(details, &part.partition)
                .is_some_and(|t| fstype(details, t) == LUKS_FSTYPE);
            if encrypted {
                luks_partitions.push(home.clone());
                home = open_luks(runner, &home, "home", secret, luks)?;
            }
            let fs = filesystem_on(
                runner,
                &home,
                part.filesystem.unwrap_or(Filesystem::Ext4)
            )?;
            Some((home, fs))
        }
    };
    let btrfs = root_fs == Filesystem::Btrfs;
    let options = if btrfs { "ro,subvolid=5" } else { "ro" };
    runner.run("mkdir", &["-p", CHECK_DIR])?;
    runner.run("mount", &["-o", options, &device, CHECK_DIR])?;
    let verdict = if runner.dry_run() {
        Ok(())
    } else {
        judge(Path::new(CHECK_DIR), btrfs, home.is_some(), own)
    };
    runner.run("umount", &[CHECK_DIR])?;
    verdict.map_err(|e| anyhow!("{device} is left as it is: {e}"))?;
    Ok(Previous {
        root: device,
        root_fs,
        home,
        luks: luks.clone(),
        luks_partitions
    })
}

/// The `ID` of the os-release of the system in `root`. An
/// `/etc/os-release` that is a symlink could lead out of it.
fn os_id(root: &Path) -> Option<String> {
    let etc = root.join("etc/os-release");
    let text = std::fs::read_to_string(root.join("usr/lib/os-release"))
        .or_else(|e| {
            if etc.is_symlink() {
                Err(e)
            } else {
                std::fs::read_to_string(&etc)
            }
        })
        .ok()?;
    zoi_core::utils::parse_os_release(&text).remove("ID")
}

/// Whether the filesystem mounted at `top` holds a system of the
/// distribution `own` (or what an interrupted installation left of one),
/// and a `/home` to keep unless that is elsewhere.
fn judge(
    top: &Path,
    btrfs: bool,
    home_elsewhere: bool,
    own: &str
) -> Result<(), String> {
    let root = if btrfs {
        top.join("@")
    } else {
        top.to_path_buf()
    };
    // Another system's btrfs, without the subvolume of /. What is left of an
    // interrupted installation has only the installer's (@home, @log).
    if btrfs
        && !root.is_dir()
        && std::fs::read_dir(top)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| !e.file_name().to_string_lossy().starts_with('@'))
    {
        return Err(format!("it does not hold {own}"));
    }
    match os_id(&root) {
        Some(id) if id == own => {}
        Some(id) => return Err(format!("it holds {id}, not {own}")),
        None => {
            let empty = std::fs::read_dir(&root)
                .into_iter()
                .flatten()
                .flatten()
                .all(|e| e.file_name() == "lost+found");
            if !empty && !root.join("etc/zoi").is_dir() {
                return Err(format!("it does not hold {own}"));
            }
        }
    }
    if btrfs && !home_elsewhere && !top.join("@home").is_dir() {
        return Err("it has no /home of its own (subvolume @home)".to_string());
    }
    Ok(())
}

/// Shows nothing.
struct Quiet;

impl Progress for Quiet {
    fn event(&mut self, _event: Event<'_>, _dry_run: bool) {}

    fn captures_output(&self) -> bool {
        true
    }
}

/// Checks that `layout` can replace the system on the disk `details`
/// describes: that `passphrase` opens it, and that it is of the distribution
/// `own` with a `/home` to keep. Nothing is changed. Without root it cannot
/// tell, and says nothing.
///
/// # Errors
///
/// Returns why it cannot.
pub fn check(
    layout: &ManualLayout,
    details: &DiskDetails,
    passphrase: Option<&str>,
    own: &str
) -> Result<()> {
    if !zoi_core::utils::is_effective_root() {
        return Ok(());
    }
    let mut runner = Runner::new(false, None).with_progress(Box::new(Quiet));
    let previous = open(&mut runner, layout, details, passphrase, own)?;
    close(&mut runner, &previous.luks);
    Ok(())
}

/// Has only `unlock` and the passphrase open the kept LUKS volumes of
/// `previous`: what the old system enrolled goes with it. A TPM2 is enrolled
/// at the end of the installation.
pub(crate) fn enroll(
    runner: &mut Runner,
    previous: &Previous,
    unlock: Unlock,
    passphrase: &str
) -> Result<()> {
    for partition in &previous.luks_partitions {
        // One without such a slot is as wanted, whatever the tool says.
        if let Err(e) = runner.run(
            "systemd-cryptenroll",
            &["--wipe-slot=tpm2,fido2", partition]
        ) {
            runner.note(&format!("{e}"));
        }
        disk::enroll(runner, partition, unlock, passphrase)?;
    }
    Ok(())
}

/// The files the old system `own` left on the boot partition mounted at
/// `dir`: its EFI directory, and Zoi's boot entries with the kernels they
/// start. Other systems' files share the partition and are not among them.
fn own_boot_files(dir: &Path, own: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mine = |sub: &str| {
        std::fs::read_dir(dir.join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("zoios-"))
            .map(|e| e.path())
            .collect::<Vec<_>>()
    };
    for entry in mine("loader/entries") {
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if !matches!(words.next(), Some("linux" | "initrd")) {
                continue;
            }
            let Some(path) = words.next() else { continue };
            let file = Path::new(path.trim_start_matches('/'));
            let plain = file
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            let file = dir.join(file);
            if plain && file.is_file() && !found.contains(&file) {
                found.push(file);
            }
        }
        found.push(entry);
    }
    found.extend(mine("EFI/Linux"));
    let efi = dir.join("EFI").join(own);
    if !own.is_empty() && efi.is_dir() {
        found.push(efi);
    }
    found.sort();
    found
}

/// Removes the old system's files ([`own_boot_files`]) from the boot
/// partition mounted at `dir`, making room for the new one's.
pub(crate) fn clean_boot(
    runner: &mut Runner,
    dir: &str,
    own: &str
) -> Result<()> {
    if runner.dry_run() {
        return Ok(());
    }
    for path in own_boot_files(Path::new(dir), own) {
        runner.run("rm", &["-rf", "--", &path.to_string_lossy()])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beside::parse_sfdisk;

    /// A disk the installer laid out: an ESP and `/` holding `root`, and
    /// `/home` holding `home` when there is one.
    fn installed(root: &str, home: Option<&str>) -> DiskDetails {
        let home_part = if home.is_some() {
            r#", {"node": "/dev/vda3", "start": 85985280, "size": 104857600,
                "type": "933AC7E1-2EB4-4F13-B844-0E14E2AEF915",
                "uuid": "CCCC-3"}"#
        } else {
            ""
        };
        let json = format!(
            r#"{{"partitiontable": {{"label": "gpt", "device": "/dev/vda",
            "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
            "partitions": [
              {{"node": "/dev/vda1", "start": 2048, "size": 2097152,
               "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
               "uuid": "AAAA-1"}},
              {{"node": "/dev/vda2", "start": 2099200, "size": 83886080,
               "type": "{}", "uuid": "BBBB-2"}}{home_part}]}}}}"#,
            crate::parttype::sfdisk(ROOT)
        );
        let mut filesystems = vec![
            ("/dev/vda1".to_string(), "vfat".to_string(), String::new()),
            ("/dev/vda2".to_string(), root.to_string(), String::new()),
        ];
        if let Some(home) = home {
            filesystems.push((
                "/dev/vda3".to_string(),
                home.to_string(),
                String::new()
            ));
        }
        DiskDetails {
            table: parse_sfdisk(&json).expect("table"),
            filesystems,
            esp_free: 100 << 20,
            esp_files: vec!["EFI/Linux/zoios-6.12.1.efi".to_string()]
        }
    }

    /// The log of a dry run of `layout` on `details`, and its result.
    fn dry_run(
        layout: &ManualLayout,
        details: &DiskDetails
    ) -> (String, disk::Layout) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let result = crate::manual::set_up(
            &mut runner,
            layout,
            details,
            Some("secret"),
            false,
            "parlex",
            Path::new("/mnt")
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        (log, result)
    }

    #[test]
    fn btrfs_keeps_home_and_replaces_the_rest() {
        let details = installed("btrfs", None);
        let plan = layout(&details, Bootloader::SystemdBoot).expect("layout");
        assert!(plan.partitions.iter().all(|p| !p.format), "{plan:?}");
        let found = crate::manual::validate(
            &plan,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        // The old kernels fill the ESP, and make room.
        assert_eq!(found, []);
        let (log, result) = dry_run(&plan, &details);
        for step in [
            "mount -o ro,subvolid=5 /dev/vda2",
            "mount -o subvolid=5 /dev/vda2 /mnt",
            "btrfs subvolume delete -R /mnt/@\n",
            "btrfs subvolume delete -R /mnt/@snapshots",
            "btrfs subvolume create /mnt/@\n",
            "subvol=@home,"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        for never in [
            "mkfs",
            "delete -R /mnt/@home",
            "create /mnt/@home",
            "delete -R /mnt/@srv",
            "delete -R /mnt/@containers"
        ] {
            assert!(!log.contains(never), "{never}\n{log}");
        }
        assert!(result.filesystems.iter().any(|f| f.mount == "/home"));
        assert_eq!(result.root_subvolume.as_deref(), Some("@"));
    }

    #[test]
    fn encrypted_volumes_are_opened_not_made() {
        let details = installed(LUKS_FSTYPE, Some(LUKS_FSTYPE));
        let mut plan =
            layout(&details, Bootloader::SystemdBoot).expect("layout");
        assert!(plan.encrypt);
        plan.unlock = Unlock::Tpm2;
        let found = crate::manual::validate(
            &plan,
            &details,
            true,
            Bootloader::SystemdBoot,
            "parlex"
        );
        assert_eq!(found, []);
        let (log, result) = dry_run(&plan, &details);
        for step in [
            "cryptsetup open --key-file=- /dev/vda2 root",
            "cryptsetup open --key-file=- /dev/vda3 home",
            "systemd-cryptenroll --wipe-slot=tpm2,fido2 /dev/vda2",
            "/dev/mapper/home /mnt/home"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(
            !log.contains("luksFormat") && !log.contains("mkfs"),
            "{log}"
        );
        assert_eq!(result.luks.len(), 2);
        assert_eq!(result.unlock, Unlock::Tpm2);
        assert_eq!(result.root_device, "/dev/mapper/root");
    }

    #[test]
    fn a_home_partition_is_kept_beside_a_formatted_root() {
        let details = installed("ext4", Some("xfs"));
        let plan = layout(&details, Bootloader::SystemdBoot).expect("layout");
        let (log, result) = dry_run(&plan, &details);
        assert!(log.contains("mkfs.ext4 -F -L root /dev/vda2"), "{log}");
        assert_eq!(log.matches("mkfs").count(), 1, "{log}");
        assert!(
            result
                .filesystems
                .iter()
                .any(|f| f.mount == "/home" && f.fstype == "xfs")
        );
    }

    #[test]
    fn a_home_that_cannot_be_kept_is_refused() {
        for (root, home, why) in [
            ("ext4", None, "same ext4 filesystem"),
            ("", None, "no filesystem"),
            ("LVM2_member", None, "LVM2_member"),
            ("btrfs", Some(LUKS_FSTYPE), "encrypted and / is not"),
            ("btrfs", Some(""), "cannot be kept")
        ] {
            let error = layout(&installed(root, home), Bootloader::SystemdBoot)
                .expect_err(why);
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    fn only_this_distribution_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let top = dir.path();
        let release = |id: &str| {
            let lib = top.join("@/usr/lib");
            std::fs::create_dir_all(&lib).expect("directory");
            std::fs::write(
                lib.join("os-release"),
                format!("NAME=x\nID=\"{id}\"\n")
            )
            .expect("os-release");
        };
        release("fedora");
        let error = judge(top, true, false, "parlex").expect_err("fedora");
        assert!(error.contains("holds fedora"), "{error}");
        release("parlex");
        let error = judge(top, true, false, "parlex").expect_err("no home");
        assert!(error.contains("@home"), "{error}");
        assert_eq!(judge(top, true, true, "parlex"), Ok(()));
        std::fs::create_dir(top.join("@home")).expect("home");
        assert_eq!(judge(top, true, false, "parlex"), Ok(()));

        // An installation that stopped half way can be started again;
        // unknown files are left alone.
        std::fs::remove_dir_all(top.join("@")).expect("remove");
        assert_eq!(judge(top, true, false, "parlex"), Ok(()));
        std::fs::create_dir(top.join("root")).expect("subvolume");
        assert!(judge(top, true, true, "parlex").is_err());
        std::fs::remove_dir(top.join("root")).expect("remove");
        std::fs::create_dir_all(top.join("@/etc/zoi")).expect("directory");
        assert_eq!(judge(top, true, false, "parlex"), Ok(()));
        std::fs::remove_dir(top.join("@/etc/zoi")).expect("remove");
        assert!(judge(top, true, false, "parlex").is_err());
    }

    #[test]
    fn only_the_old_systems_boot_files_go() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent"))
                .expect("directory");
            std::fs::write(path, text).expect("file");
        };
        write("EFI/parlex/grubx64.efi", "");
        write("EFI/fedora/shimx64.efi", "");
        write("EFI/Linux/zoios-6.12.1.efi", "");
        write("EFI/Linux/arch-linux.efi", "");
        write("vmlinuz-6.12.1", "");
        write("vmlinuz-linux", "");
        write(
            "loader/entries/zoios-6.12.1.conf",
            "title Parlex\nlinux /vmlinuz-6.12.1\ninitrd /../outside\n"
        );
        write("loader/entries/arch.conf", "linux /vmlinuz-linux\n");
        let found: Vec<String> = own_boot_files(dir.path(), "parlex")
            .iter()
            .filter_map(|p| p.strip_prefix(dir.path()).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            found,
            [
                "EFI/Linux/zoios-6.12.1.efi",
                "EFI/parlex",
                "loader/entries/zoios-6.12.1.conf",
                "vmlinuz-6.12.1"
            ]
        );
    }

    #[test]
    fn the_old_bootloader_is_recognised() {
        let mut details = installed("btrfs", None);
        assert_eq!(previous_bootloader(&details, true, "parlex"), None);
        details.esp_files = vec!["EFI/parlex/grubx64.efi".to_string()];
        assert_eq!(
            previous_bootloader(&details, true, "parlex"),
            Some(Bootloader::Grub)
        );
        assert_eq!(previous_bootloader(&details, false, "parlex"), None);
        details.esp_files = vec!["EFI/limine/BOOTX64.EFI".to_string()];
        assert_eq!(
            previous_bootloader(&details, true, "parlex"),
            Some(Bootloader::Limine)
        );
    }
}
