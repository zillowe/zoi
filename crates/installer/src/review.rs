//! What an installation will do, shown before it starts, and the checks
//! that keep it from starting on the wrong machine or disk.
//!
//! As archinstall prints the configuration and Anaconda lists its storage
//! actions before "Begin installation", [`review`] spells out what will be
//! erased, partitioned, formatted and installed. [`preflight`] checks the
//! machine: the firmware mode against the bootloader, that the disk exists,
//! is big enough, and is not the live medium nor in use. Both are plain
//! functions of the configuration and a [`Machine`], so they are tested
//! without disks or root.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use zoi_core::types::SnapshotPolicy;

use crate::config::{
    Bootloader, Credentials, DiskConfig, Filesystem, Firmware, InstallConfig,
    Network, Swap, Unlock
};
use crate::disk::{self, DiskUse, PartitionRole};
use crate::distro::Distro;
use crate::run::Runner;

/// Seconds to wait, and allow cancelling, before the disks are written.
pub const COUNTDOWN_SECS: u64 = 5;

/// The least free space a pre-mounted target needs, in bytes.
const MIN_TARGET_BYTES: u64 = disk::MIN_ROOT_GIB << 30;

/// What the checks need to know about the machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Machine {
    /// It started with UEFI.
    pub uefi: bool,
    /// The EFI variables can be read (and so boot entries written).
    pub efi_vars: bool,
    /// Every whole disk and what uses it.
    pub disks: Vec<DiskUse>,
    /// Where the new system is assembled.
    pub target: PathBuf,
    /// Free bytes on the filesystem mounted at the target, when one is.
    pub target_free: Option<u64>,
    /// RAM in KiB.
    pub memory_kib: u64,
    /// The LVM volume groups already on the machine, with a physical
    /// volume of each (`vgs -o vg_name,pv_name`).
    pub volume_groups: Vec<(String, String)>,
    /// It has a TPM 2.0.
    pub tpm2: bool
}

impl Machine {
    /// Looks at this machine, for an installation into `target`.
    #[must_use]
    pub fn detect(uefi: bool, target: &Path) -> Self {
        let efi_vars = std::fs::read_dir("/sys/firmware/efi/efivars")
            .is_ok_and(|mut d| d.next().is_some());
        let target_str = target.to_string_lossy();
        let mounted =
            Runner::query("findmnt", &["-n", "--mountpoint", &target_str])
                .is_ok_and(|out| !out.trim().is_empty());
        let target_free = mounted
            .then(|| {
                Runner::query("df", &["-B1", "--output=avail", &target_str])
                    .ok()
            })
            .flatten()
            .and_then(|out| parse_df_avail(&out));
        Self {
            uefi,
            efi_vars,
            disks: disk::disk_use().unwrap_or_default(),
            target: target.to_path_buf(),
            target_free,
            memory_kib: crate::hardware::memory_kib(),
            volume_groups: Runner::query(
                "vgs",
                &["--noheadings", "-o", "vg_name,pv_name"]
            )
            .map(|out| parse_vgs(&out))
            .unwrap_or_default(),
            tpm2: std::fs::read_to_string(
                "/sys/class/tpm/tpm0/tpm_version_major"
            )
            .is_ok_and(|v| v.trim() == "2")
        }
    }

    /// The disk at `path`.
    fn disk(&self, path: &str) -> Option<&DiskUse> {
        self.disks.iter().find(|d| d.disk.path == path)
    }
}

/// The free bytes in `df -B1 --output=avail` output.
#[must_use]
pub fn parse_df_avail(output: &str) -> Option<u64> {
    output.lines().nth(1)?.trim().parse().ok()
}

/// The volume groups and their physical volumes in
/// `vgs --noheadings -o vg_name,pv_name` output.
#[must_use]
pub fn parse_vgs(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.to_string(), fields.next()?.to_string()))
        })
        .collect()
}

/// Whether `partition` is a partition of `disk` (`/dev/nvme0n1p2` of
/// `/dev/nvme0n1`).
fn on_disk(partition: &str, disk: &str) -> bool {
    partition.strip_prefix(disk).is_some_and(|rest| {
        let number = rest.strip_prefix('p').unwrap_or(rest);
        !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
    })
}

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The installation cannot start.
    Error,
    /// The installation can start, but the user should know.
    Warning
}

/// Something [`preflight`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// How much it matters.
    pub severity: Severity,
    /// What it is, for people.
    pub text: String
}

impl Finding {
    /// An error.
    fn error(text: String) -> Self {
        Self {
            severity: Severity::Error,
            text
        }
    }

    /// A warning.
    fn warning(text: String) -> Self {
        Self {
            severity: Severity::Warning,
            text
        }
    }
}

/// Whether any of `findings` keeps the installation from starting.
#[must_use]
pub fn has_errors(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Error)
}

/// `bytes` in GiB, for sizes the installer chose.
fn gib(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gib = bytes as f64 / f64::from(1u32 << 30);
    format!("{gib:.1} GiB")
}

/// Checks `machine` for installing `config`.
#[must_use]
pub fn preflight(config: &InstallConfig, machine: &Machine) -> Vec<Finding> {
    let mut found = Vec::new();
    let bootloader = config.bootloader.as_ref();
    match &config.disk {
        Some(DiskConfig::WholeDisk(whole)) => {
            match machine.disk(&whole.device) {
                None => found.push(Finding::error(format!(
                    "{} is not a disk on this machine (zoios-installer \
                     --list-disks lists them)",
                    whole.device
                ))),
                Some(d) => {
                    if d.is_live_medium() {
                        found.push(Finding::error(format!(
                            "{} holds the live system this installer runs from",
                            whole.device
                        )));
                    } else if !d.mountpoints.is_empty() {
                        found.push(Finding::error(format!(
                            "something on {} is in use ({}): unmount it \
                             (umount -R, swapoff) first",
                            whole.device,
                            d.mountpoints.join(", ")
                        )));
                    }
                    if !d.holders.is_empty() {
                        found.push(Finding::error(format!(
                            "{} is in use by {}: close them first (cryptsetup \
                             close, vgchange -an, mdadm --stop)",
                            whole.device,
                            d.holders.join(", ")
                        )));
                    }
                    if d.read_only {
                        found.push(Finding::error(format!(
                            "{} is read-only",
                            whole.device
                        )));
                    }
                    if let Some(boot) = bootloader {
                        let plan = disk::partition_plan(
                            whole,
                            machine.uefi,
                            boot.kind
                        );
                        let swap = config
                            .swap_file_gib(machine.memory_kib)
                            .unwrap_or(0);
                        let needed =
                            plan.required_bytes().saturating_add(swap << 30);
                        if d.disk.size < needed {
                            found.push(Finding::error(format!(
                                "{} holds {}, but this layout needs at least \
                                 {}",
                                whole.device,
                                gib(d.disk.size),
                                gib(needed)
                            )));
                        }
                    }
                    if whole.encrypt
                        && whole.unlock == Unlock::Tpm2
                        && !machine.tpm2
                    {
                        found.push(Finding::error(
                            "this machine has no TPM 2.0 to unlock the disk \
                             with (is it turned on in the firmware settings?)"
                                .to_string()
                        ));
                    }
                    if whole.encrypt && whole.unlock == Unlock::Fido2 {
                        found.push(Finding::warning(
                            "keep the FIDO2 security key plugged in: it is \
                             enrolled while the disk is set up, and asks to \
                             be touched"
                                .to_string()
                        ));
                    }
                    // One on the disk itself goes with it.
                    if whole.lvm
                        && machine.volume_groups.iter().any(|(vg, pv)| {
                            vg == disk::VOLUME_GROUP
                                && !on_disk(pv, &whole.device)
                        })
                    {
                        found.push(Finding::error(format!(
                            "a volume group named {0} is already on another \
                             disk: remove it (vgremove {0}) or install \
                             without LVM",
                            disk::VOLUME_GROUP
                        )));
                    }
                    if d.disk.removable || d.disk.transport == "usb" {
                        found.push(Finding::warning(format!(
                            "{} is a removable disk: make sure it is the one \
                             to install to",
                            whole.device
                        )));
                    }
                }
            }
        }
        Some(DiskConfig::PreMounted) => match machine.target_free {
            None => found.push(Finding::error(format!(
                "nothing is mounted at {}: mount the new system's / there \
                 first",
                machine.target.display()
            ))),
            Some(free)
                if free
                    < MIN_TARGET_BYTES.saturating_add(
                        config.swap_file_gib(machine.memory_kib).unwrap_or(0)
                            << 30
                    ) =>
            {
                found.push(Finding::error(format!(
                    "{} has {} free, but an installation needs at least {}",
                    machine.target.display(),
                    gib(free),
                    gib(MIN_TARGET_BYTES.saturating_add(
                        config.swap_file_gib(machine.memory_kib).unwrap_or(0)
                            << 30
                    ))
                )));
            }
            Some(_) => {}
        },
        None => {}
    }
    // systemd-boot on BIOS is one of the configuration's problems
    // (InstallConfig::problems), checked before these.
    if let Some(boot) = bootloader
        && machine.uefi
        && !machine.efi_vars
        && !boot.removable
    {
        found.push(Finding::warning(
            "the EFI variables cannot be read, so no boot entry can be \
             written: the firmware may not find the new system (the \
             removable-media path, with --advanced, needs no entry)"
                .to_string()
        ));
    }
    found
}

/// A part of the review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Its title.
    pub title: String,
    /// Its lines.
    pub lines: Vec<String>
}

/// What an installation will do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// What it does, part by part.
    pub sections: Vec<Section>,
    /// The disk it erases, if it erases one.
    pub erases: Option<String>
}

impl Review {
    /// The review as plain text.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = String::new();
        for section in &self.sections {
            let _ = writeln!(text, "{}", section.title);
            for line in &section.lines {
                let _ = writeln!(text, "  {line}");
            }
            text.push('\n');
        }
        text.trim_end().to_string()
    }
}

/// The word that confirms erasing `device`: its name without `/dev/`.
#[must_use]
pub fn confirmation_word(device: &str) -> &str {
    device.strip_prefix("/dev/").unwrap_or(device)
}

/// Whether `typed` confirms erasing `device`: its name, with or without
/// `/dev/`.
#[must_use]
pub fn confirms(typed: &str, device: &str) -> bool {
    let typed = typed.trim();
    !typed.is_empty() && (typed == device || typed == confirmation_word(device))
}

/// A partition size for people.
fn mib_label(size_mib: Option<u64>) -> String {
    match size_mib {
        None => "the rest".to_string(),
        Some(mib) if mib >= 1024 && mib % 1024 == 0 => {
            format!("{} GiB", mib / 1024)
        }
        Some(mib) => format!("{mib} MiB")
    }
}

/// When Zoi snapshots `/`, for people.
#[must_use]
pub fn snapshot_policy_label(policy: SnapshotPolicy) -> &'static str {
    match policy {
        SnapshotPolicy::Auto => {
            "before system changes, updates, installs and removals"
        }
        SnapshotPolicy::Upgrades => "before system changes and updates",
        SnapshotPolicy::ApplyOnly => "only before zoi system apply",
        SnapshotPolicy::Off => "never automatically"
    }
}

/// `items`, or `none`.
fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(" ")
    }
}

/// The disk part of the review.
fn disk_section(config: &InstallConfig, machine: &Machine) -> Section {
    let mut lines = Vec::new();
    match &config.disk {
        Some(DiskConfig::WholeDisk(whole)) => {
            let described = machine
                .disk(&whole.device)
                .map_or_else(|| whole.device.clone(), |d| d.disk.describe());
            lines.push(format!("ERASE {described}"));
            lines.push(
                "Every partition and file on it is lost, and a new GPT \
                 partition table is written:"
                    .to_string()
            );
            let boot = config.bootloader.as_ref().map(|b| b.kind);
            let plan = disk::partition_plan(
                whole,
                machine.uefi,
                boot.unwrap_or(Bootloader::Grub)
            );
            let fat_mount = boot
                .and_then(|b| disk::fat_boot_mount(machine.uefi, b))
                .unwrap_or("/boot");
            let fs = whole.filesystem.name();
            let luks = if whole.encrypt { " in LUKS2" } else { "" };
            for part in &plan.partitions {
                let what = match part.role {
                    PartitionRole::BiosBoot => "BIOS boot partition (the \
                                                bootloader's stage 2)"
                        .to_string(),
                    PartitionRole::Esp => {
                        format!("EFI system partition, FAT32, at {fat_mount}")
                    }
                    PartitionRole::FatBoot => {
                        format!("boot partition, FAT32, at {fat_mount}")
                    }
                    PartitionRole::Root => format!("/, {fs}{luks}"),
                    PartitionRole::Home => format!("/home, {fs}{luks}"),
                    PartitionRole::Lvm => format!(
                        "LVM physical volume{luks}, volume group {}:",
                        disk::VOLUME_GROUP
                    )
                };
                lines.push(format!(
                    "  {:<16} {:>9}  {what}",
                    disk::partition_path(&whole.device, part.number),
                    mib_label(part.size_mib)
                ));
            }
            if whole.lvm {
                let vg = disk::VOLUME_GROUP;
                if whole.separate_home && whole.filesystem != Filesystem::Btrfs
                {
                    lines.push(format!(
                        "    {:<14} {:>9}  /, {fs}",
                        format!("/dev/{vg}/root"),
                        format!("{} GiB", whole.root_size_gib)
                    ));
                    lines.push(format!(
                        "    {:<14} {:>9}  /home, {fs}",
                        format!("/dev/{vg}/home"),
                        "the rest"
                    ));
                } else {
                    lines.push(format!(
                        "    {:<14} {:>9}  /, {fs}",
                        format!("/dev/{vg}/root"),
                        "all of it"
                    ));
                }
            }
            if whole.filesystem == Filesystem::Btrfs {
                let subvolumes: Vec<String> =
                    disk::btrfs_subvolumes(config.swap == Swap::File)
                        .iter()
                        .map(|(name, mount)| format!("{name} ({mount})"))
                        .collect();
                lines.push(format!(
                    "btrfs subvolumes: {}; {}",
                    subvolumes.join(", "),
                    if whole.compress {
                        "zstd compression"
                    } else {
                        "no compression"
                    }
                ));
                lines.push(format!(
                    "Snapshots of / (into @snapshots): {}",
                    snapshot_policy_label(config.snapshots.unwrap_or_default())
                ));
            }
            if whole.encrypt {
                lines.push(format!(
                    "Encryption: LUKS2, unlocked at boot by {}",
                    whole.unlock.label()
                ));
            }
        }
        Some(DiskConfig::PreMounted) => {
            lines.push(format!(
                "Use the filesystems mounted at {} as they are: nothing is \
                 partitioned or formatted",
                machine.target.display()
            ));
        }
        None => lines.push("(not chosen)".to_string())
    }
    Section {
        title: "Disk".to_string(),
        lines
    }
}

/// What `config` will install on `machine`, part by part.
#[must_use]
pub fn review(
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro,
    machine: &Machine
) -> Review {
    let mut sections = vec![disk_section(config, machine)];

    let mut boot = vec![format!(
        "Firmware: {}",
        if machine.uefi { "UEFI" } else { "BIOS" }
    )];
    if let Some(b) = &config.bootloader {
        boot.push(format!(
            "Bootloader: {}{}{}, menu timeout {} s",
            b.kind.label(),
            if b.uki {
                ", booting unified kernel images (EFI/Linux on the ESP)"
            } else {
                ""
            },
            if b.removable && machine.uefi {
                ", at the removable-media path (no EFI boot entry)"
            } else {
                ""
            },
            b.timeout.unwrap_or(3)
        ));
    }
    if let Some(kernel) = distro.chosen_kernel(config.kernel.as_deref()) {
        boot.push(format!(
            "Kernel: {}{}",
            kernel.name,
            if kernel.description.is_empty() {
                String::new()
            } else {
                format!(" ({})", kernel.description)
            }
        ));
    }
    sections.push(Section {
        title: "Boot".to_string(),
        lines: boot
    });

    sections.push(Section {
        title: "System".to_string(),
        lines: vec![
            format!("Hostname: {}", config.hostname),
            format!(
                "Time zone: {}{}",
                config.timezone,
                if config.ntp {
                    ", synchronised (NTP)"
                } else {
                    ""
                }
            ),
            format!("Locale: {}, keymap: {}", config.locale, config.keymap),
        ]
    });

    let mut accounts = vec![format!(
        "root: {}",
        if credentials.root_password_hash.is_some() {
            "password set"
        } else {
            "locked"
        }
    )];
    for user in &config.users {
        let groups = crate::system_lua::user_groups(user);
        accounts.push(if groups.is_empty() {
            user.name.clone()
        } else {
            format!("{} (groups: {})", user.name, groups.join(", "))
        });
    }
    sections.push(Section {
        title: "Accounts".to_string(),
        lines: accounts
    });

    let profile = distro.profile(&config.profile).map_or_else(
        || config.profile.clone(),
        |p| format!("{}: {}", p.name, p.description)
    );
    let mut software = vec![
        format!("Distribution: {}", distro.name),
        format!("Profile: {profile}"),
        format!("Additional packages: {}", list_or_none(&config.packages)),
    ];
    if !config.services.is_empty() {
        software.push(format!("Services: {}", config.services.join(" ")));
    }
    if !config.registries.is_empty() {
        software.push(format!(
            "Additional registries: {}",
            config.registries.join(" ")
        ));
    }
    software.push(format!(
        "Network: {}",
        match &config.network {
            Network::Networkd => "systemd-networkd (DHCP)".to_string(),
            Network::NetworkManager => "NetworkManager".to_string(),
            Network::Static(n) => format!("{} on {}", n.address, n.interface),
            Network::None => "none".to_string()
        }
    ));
    software.push(format!(
        "Swap: {}",
        match config.swap_file_gib(machine.memory_kib) {
            Some(gib) => format!(
                "a {gib} GiB swap file{}",
                match &config.disk {
                    Some(DiskConfig::WholeDisk(d))
                        if d.filesystem == Filesystem::Btrfs =>
                    {
                        " at /swap/swapfile (btrfs subvolume @swap)"
                    }
                    Some(DiskConfig::WholeDisk(_)) => " at /swapfile",
                    _ => ""
                }
            ),
            None => config.swap.label().to_string()
        }
    ));
    software.push(format!(
        "Firmware: {}",
        match config.firmware {
            Firmware::Detect => "what this machine needs",
            Firmware::All => "all",
            Firmware::None => "none"
        }
    ));
    sections.push(Section {
        title: "Software".to_string(),
        lines: software
    });

    if !config.custom_commands.is_empty() {
        sections.push(Section {
            title: "Commands run in the new system afterwards".to_string(),
            lines: config
                .custom_commands
                .iter()
                .map(|c| format!("$ {c}"))
                .collect()
        });
    }

    Review {
        sections,
        erases: match &config.disk {
            Some(DiskConfig::WholeDisk(whole)) => Some(whole.device.clone()),
            _ => None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BootloaderConfig, User, WholeDisk};
    use crate::disk::Disk;

    /// A free 500 GB disk.
    fn free_disk(path: &str) -> DiskUse {
        DiskUse {
            disk: Disk {
                path: path.to_string(),
                size: 500_000_000_000,
                model: "Disk".to_string(),
                removable: false,
                transport: "nvme".to_string()
            },
            read_only: false,
            mountpoints: Vec::new(),
            holders: Vec::new()
        }
    }

    /// A configuration erasing `/dev/vda` on a UEFI machine.
    fn setup() -> (Distro, InstallConfig, Machine) {
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(WholeDisk {
            device: "/dev/vda".to_string(),
            filesystem: Filesystem::Btrfs,
            separate_home: false,
            root_size_gib: 40,
            encrypt: true,
            compress: true,
            lvm: false,
            unlock: crate::config::Unlock::Passphrase
        }));
        config.bootloader = Some(BootloaderConfig {
            kind: Bootloader::SystemdBoot,
            removable: false,
            timeout: Some(3),
            uki: false
        });
        config.users.push(User {
            name: "zaid".to_string(),
            sudo: true,
            shell: None,
            groups: Vec::new()
        });
        let machine = Machine {
            uefi: true,
            efi_vars: true,
            disks: vec![free_disk("/dev/vda")],
            target: PathBuf::from("/mnt"),
            target_free: None,
            memory_kib: 4 << 20,
            volume_groups: Vec::new(),
            tpm2: false
        };
        (distro, config, machine)
    }

    #[test]
    fn a_free_disk_passes() {
        let (_, config, machine) = setup();
        assert_eq!(preflight(&config, &machine), []);
    }

    #[test]
    fn the_live_medium_and_busy_disks_are_refused() {
        let (_, config, mut machine) = setup();
        if let Some(d) = machine.disks.first_mut() {
            d.mountpoints = vec!["/run/initramfs/live".to_string()];
            d.holders = vec!["/dev/mapper/x (crypt)".to_string()];
        }
        let found = preflight(&config, &machine);
        let all: Vec<&str> = found.iter().map(|f| f.text.as_str()).collect();
        assert!(has_errors(&found));
        assert!(all.iter().any(|t| t.contains("live system")), "{all:?}");
        assert!(
            all.iter().any(|t| t.contains("cryptsetup close")),
            "{all:?}"
        );
        if let Some(d) = machine.disks.first_mut() {
            d.mountpoints = vec!["/home".to_string()];
            d.holders.clear();
        }
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("umount -R")));
        machine.disks.clear();
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("not a disk")));
    }

    #[test]
    fn small_disks_and_bios_are_checked() {
        let (_, mut config, mut machine) = setup();
        if let Some(d) = machine.disks.first_mut() {
            d.disk.size = 4 << 30;
            d.disk.removable = true;
        }
        machine.uefi = false;
        let found = preflight(&config, &machine);
        let errors: Vec<&str> = found
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .map(|f| f.text.as_str())
            .collect();
        assert!(
            errors.iter().any(|t| t.contains("needs at least")),
            "{errors:?}"
        );
        assert!(
            found.iter().any(|f| f.severity == Severity::Warning
                && f.text.contains("removable"))
        );
        // No EFI variables: a warning, unless no entry is needed.
        machine.uefi = true;
        machine.efi_vars = false;
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("EFI variables")));
        if let Some(b) = &mut config.bootloader {
            b.removable = true;
        }
        let found = preflight(&config, &machine);
        assert!(!found.iter().any(|f| f.text.contains("EFI variables")));
    }

    #[test]
    fn a_swap_file_needs_room_and_is_shown() {
        let (distro, mut config, mut machine) = setup();
        config.swap = Swap::File;
        if let Some(d) = machine.disks.first_mut() {
            // Enough for the ESP and /, not for a 4 GiB swap file too.
            d.disk.size = 10 << 30;
        }
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("needs at least")));
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        assert!(
            text.contains("a 4 GiB swap file at /swap/swapfile"),
            "{text}"
        );
        assert!(text.contains("@swap (/swap)"), "{text}");
    }

    #[test]
    fn a_pre_mounted_target_needs_room() {
        let (_, mut config, mut machine) = setup();
        config.disk = Some(DiskConfig::PreMounted);
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("nothing is mounted")));
        machine.target_free = Some(1 << 30);
        assert!(has_errors(&preflight(&config, &machine)));
        machine.target_free = Some(100 << 30);
        assert_eq!(preflight(&config, &machine), []);
        assert_eq!(parse_df_avail("Avail\n12345\n"), Some(12345));
        assert_eq!(parse_df_avail("Avail\n"), None);
    }

    #[test]
    fn the_review_shows_what_is_erased_and_created() {
        let (distro, config, machine) = setup();
        let credentials = Credentials::default();
        let review = review(&config, &credentials, &distro, &machine);
        assert_eq!(review.erases.as_deref(), Some("/dev/vda"));
        let text = review.text();
        for wanted in [
            "ERASE /dev/vda  500.0 GB  Disk (nvme)",
            "/dev/vda1",
            "1 GiB  EFI system partition, FAT32, at /boot",
            "the rest  /, btrfs in LUKS2",
            "@snapshots (/.snapshots); zstd compression",
            "Snapshots of / (into @snapshots): before system changes and",
            "Bootloader: systemd-boot, menu timeout 3 s",
            "root: locked",
            "zaid (groups: wheel)",
            "Profile: minimal"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
    }

    #[test]
    fn lvm_is_reviewed_and_its_group_must_be_free() {
        let (distro, mut config, mut machine) = setup();
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.lvm = true;
            d.filesystem = Filesystem::Ext4;
            d.separate_home = true;
        }
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        for wanted in [
            "LVM physical volume in LUKS2, volume group zoios",
            "/dev/zoios/root    40 GiB  /, ext4",
            "/dev/zoios/home  the rest  /home, ext4"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
        assert_eq!(preflight(&config, &machine), []);
        // An old installation's on the same disk is erased with it.
        machine.volume_groups = parse_vgs("  zoios /dev/vda2\n");
        assert_eq!(preflight(&config, &machine), []);
        machine.volume_groups =
            parse_vgs("  zoios /dev/vdab2\n  data /dev/sdb\n");
        let found = preflight(&config, &machine);
        assert!(found.iter().any(|f| f.text.contains("another disk")));
        assert!(on_disk("/dev/nvme0n1p2", "/dev/nvme0n1"));
        assert!(!on_disk("/dev/sdab1", "/dev/sda"));
    }

    #[test]
    fn tpm2_unlocking_needs_a_tpm() {
        let (distro, mut config, mut machine) = setup();
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.unlock = Unlock::Tpm2;
        }
        assert!(has_errors(&preflight(&config, &machine)));
        machine.tpm2 = true;
        assert_eq!(preflight(&config, &machine), []);
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        assert!(text.contains("unlocked at boot by the TPM2"), "{text}");
    }

    #[test]
    fn a_pre_mounted_review_erases_nothing() {
        let (distro, mut config, machine) = setup();
        config.disk = Some(DiskConfig::PreMounted);
        let review =
            review(&config, &Credentials::default(), &distro, &machine);
        assert_eq!(review.erases, None);
        assert!(review.text().contains("nothing is partitioned"));
    }

    #[test]
    fn erasing_needs_the_disk_name_typed() {
        assert_eq!(confirmation_word("/dev/nvme0n1"), "nvme0n1");
        assert!(confirms(" nvme0n1 ", "/dev/nvme0n1"));
        assert!(confirms("/dev/nvme0n1", "/dev/nvme0n1"));
        assert!(!confirms("yes", "/dev/nvme0n1"));
        assert!(!confirms("", "/dev/nvme0n1"));
        assert!(!confirms("nvme0n", "/dev/nvme0n1"));
    }
}
