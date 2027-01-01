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
use zoi_system::dns::Dns;

use crate::beside::DiskDetails;
use crate::config::{
    After, Bootloader, Credentials, DiskConfig, Filesystem, Firewall, Firmware,
    InstallConfig, Network, Swap, Unlock, User, WholeDisk
};
use crate::disk::{self, DiskUse, PartitionRole};
use crate::distro::Distro;
use crate::run::Runner;
use crate::security::SecurityCheck;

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
    /// The ZFS pools already on the machine ([`crate::zfs::pools`]).
    pub zfs_pools: Vec<(String, String)>,
    /// It has a TPM 2.0.
    pub tpm2: bool,
    /// It can make ZFS pools ([`crate::zfs::usable`]).
    pub zfs: bool,
    /// It has Stratis ([`crate::stratis::usable`]).
    pub stratis: bool,
    /// The firmware's Secure Boot state.
    pub secure_boot: zoi_system::secure_boot::SecureBootState,
    /// The disk to install beside other systems on, or partitioned by hand,
    /// as read (see [`Machine::with_disk_details`]), or why it could not
    /// be.
    pub details: Option<std::result::Result<DiskDetails, String>>,
    /// What the configuration names and this system does not have, for
    /// people: the time zone, locale or keymap (see
    /// [`Machine::with_disk_details`]).
    pub unknown_settings: Vec<String>,
    /// The services the user added that no package is known to have (see
    /// [`Machine::with_unknown_services`]).
    pub unknown_services: Vec<String>,
    /// The known security problems of what is installed, once they were
    /// looked for ([`crate::security::check`]).
    pub security: Option<SecurityCheck>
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
            .is_ok_and(|v| v.trim() == "2"),
            zfs_pools: crate::zfs::pools(),
            zfs: crate::zfs::usable(),
            stratis: crate::stratis::usable(),
            secure_boot: zoi_system::secure_boot::firmware_state(),
            details: None,
            unknown_settings: Vec::new(),
            unknown_services: Vec::new(),
            security: None
        }
    }

    /// Reads the disk `config` installs beside other systems on, or that
    /// was partitioned by hand (its partitions, and the ESP's room and
    /// loaders), when it does. Also looks for the time zone, locale and
    /// keymap of `config` on this system.
    #[must_use]
    pub fn with_disk_details(self, config: &InstallConfig) -> Self {
        let mut machine = self.with_unknown_settings(config);
        let device = match &config.disk {
            Some(DiskConfig::Beside(beside)) => Some(&beside.device),
            Some(DiskConfig::Manual(manual)) => Some(&manual.device),
            _ => None
        };
        if let Some(device) = device {
            machine.details = Some(
                crate::beside::inspect(device, true)
                    .map_err(|e| format!("{e:#}"))
            );
        }
        machine
    }

    /// Looks for the time zone, locale and keymap of `config` on this
    /// system.
    #[must_use]
    pub fn with_unknown_settings(mut self, config: &InstallConfig) -> Self {
        self.unknown_settings = unknown_settings(config, Path::new("/"));
        self
    }

    /// Asks `zoi` for the packages with the services the user added, when
    /// the registries it has synced are all there is to install from.
    #[must_use]
    pub fn with_unknown_services(
        mut self,
        config: &InstallConfig,
        distro: &Distro,
        zoi: &str
    ) -> Self {
        let others = config.offline_packages.is_some()
            || !config.registries.is_empty()
            || !distro.registries.is_empty();
        if !others {
            let added = crate::system_lua::added_services(
                config,
                distro,
                &disk::Layout::default(),
                &crate::system_lua::Extras::default()
            );
            self.unknown_services = unknown_services(added, |file| {
                let path = format!("systemd/system/{file}");
                Runner::query(zoi, &["provides", &path])
                    .is_ok_and(|found| !found.contains("No packages found"))
            });
        }
        self
    }

    /// The disk at `path`.
    fn disk(&self, path: &str) -> Option<&DiskUse> {
        self.disks.iter().find(|d| d.disk.path == path)
    }
}

/// The time zone, locale and keymap of `config` that the system at `root`
/// does not have: the new system, made of the same packages, would not
/// either, and its installation fail at its end. Those `root` has no list of
/// are not checked.
fn unknown_settings(config: &InstallConfig, root: &Path) -> Vec<String> {
    let mut unknown = Vec::new();
    let zones = root.join("usr/share/zoneinfo");
    if zones.is_dir() && !zones.join(&config.timezone).is_file() {
        unknown.push(format!(
            "there is no time zone '{}': see timedatectl list-timezones",
            config.timezone
        ));
    }
    if let Ok(list) =
        std::fs::read_to_string(root.join("usr/share/i18n/SUPPORTED"))
        && !list.lines().any(|line| {
            line.split_whitespace().next() == Some(config.locale.as_str())
        })
    {
        unknown.push(format!(
            "there is no locale '{}': see /usr/share/i18n/SUPPORTED",
            config.locale
        ));
    }
    let keymaps = crate::tui::keymaps_in(&root.join("usr/share/kbd/keymaps"));
    if !keymaps.is_empty() && !keymaps.contains(&config.keymap) {
        unknown.push(format!(
            "there is no keyboard layout '{}': see localectl list-keymaps",
            config.keymap
        ));
    }
    unknown
}

/// The services in `added` whose unit files no package has, as `provided`
/// tells. None when not even systemd's own are found: then the registries'
/// file lists are not there.
fn unknown_services(
    mut added: Vec<String>,
    provided: impl Fn(&str) -> bool
) -> Vec<String> {
    added.retain(|unit| {
        // Zoi writes the units of its packages' services itself.
        !unit.starts_with("zoi-")
            && !zoi_system::service::unit_files(unit)
                .iter()
                .any(|file| provided(file))
    });
    if !added.is_empty() && !provided("multi-user.target") {
        added.clear();
    }
    added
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

/// What a recovery key is, in the review.
const RECOVERY_KEY: &str = "Recovery key: made and shown once when the \
                            installation is done; keep it somewhere safe";

/// What the review says of a disk that is not encrypted.
const NOT_ENCRYPTED: &str = "Encryption: none";

/// Why the disk cannot be unlocked with a TPM2.
const NO_TPM2: &str = "this machine has no TPM 2.0 to unlock the disk with \
                       (is it turned on in the firmware settings?)";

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
pub(crate) fn gib(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gib = bytes as f64 / f64::from(1u32 << 30);
    format!("{gib:.1} GiB")
}

/// What to know about the `credentials` that come with `config`: accounts
/// nobody can log in to, and a passphrase that encrypts nothing, which may be
/// a mistake in an answer file.
#[must_use]
pub fn credential_findings(
    config: &InstallConfig,
    credentials: &Credentials
) -> Vec<Finding> {
    let mut found: Vec<Finding> = config
        .users
        .iter()
        .filter(|user| {
            credentials.user_hash(&user.name).is_none()
                && user.ssh_keys.is_empty()
        })
        .map(|user| {
            Finding::warning(format!(
                "{} has no password and no SSH key, and so cannot log in",
                user.name
            ))
        })
        .collect();
    let passphrase = credentials
        .encryption_password
        .as_deref()
        .is_some_and(|p| !p.is_empty());
    // Filesystems mounted already may be on volumes it opens.
    if passphrase
        && !config.encrypts()
        && !matches!(config.disk, Some(DiskConfig::PreMounted))
    {
        found.push(Finding::warning(
            "a passphrase for the disk is given, but the disk is not encrypted"
                .to_string()
        ));
    }
    found
}

/// Warnings for the services of `machine` no package is known to have.
#[must_use]
pub fn service_findings(machine: &Machine) -> Vec<Finding> {
    machine
        .unknown_services
        .iter()
        .map(|unit| {
            Finding::warning(format!(
                "no package has the service {unit}, so it will probably not \
                 be enabled: check its name"
            ))
        })
        .collect()
}

/// Warnings for what was chosen and `machine` has no packages of, once they
/// were looked for.
#[must_use]
pub fn left_out_findings(machine: &Machine) -> Vec<Finding> {
    machine
        .security
        .iter()
        .flat_map(|found| found.left_out.iter().cloned())
        .map(Finding::warning)
        .collect()
}

/// Checks `machine` for installing `config`.
#[must_use]
pub fn preflight(config: &InstallConfig, machine: &Machine) -> Vec<Finding> {
    let mut found: Vec<Finding> = machine
        .unknown_settings
        .iter()
        .cloned()
        .map(Finding::error)
        .collect();
    found.extend(service_findings(machine));
    found.extend(left_out_findings(machine));
    let bootloader = config.bootloader.as_ref();
    let swap = config.swap_file_gib(machine.memory_kib).unwrap_or(0);
    if let Some(setup) = &config.secure_boot {
        use zoi_system::secure_boot::SecureBootState;
        match machine.secure_boot {
            SecureBootState::Unsupported => {}
            _ if setup.shim => found.push(Finding::warning(
                "Secure Boot: somebody has to be in front of this computer at \
                 its first start, to confirm the new system's key with the \
                 one-time password"
                    .to_string()
            )),
            SecureBootState::Enabled => found.push(Finding::warning(format!(
                "Secure Boot: {}",
                crate::secureboot::foreign_keys_advice(machine.secure_boot)
            ))),
            SecureBootState::SetupMode if setup.enroll => {
                found.push(Finding::warning(
                    "Secure Boot: this machine's new keys are enrolled into \
                     the firmware, replacing its setup mode; turn Secure Boot \
                     on in its settings after the installation if it does not \
                     turn on by itself"
                        .to_string()
                ));
            }
            _ => {}
        }
    } else if machine.secure_boot
        == zoi_system::secure_boot::SecureBootState::Enabled
    {
        found.push(Finding::warning(
            "Secure Boot is on in this machine's firmware, and the new system \
             is not signed, so it will not start: turn Secure Boot off in the \
             firmware settings before you restart"
                .to_string()
        ));
    }
    if crate::netdisk::holds_system(config) {
        found.push(Finding::warning(
            "the new system is on a network disk: this computer's firmware \
             has to start from it too (iSCSI or NVMe boot in its settings), \
             unless /boot is on a disk of its own"
                .to_string()
        ));
    }
    // The distribution's own EFI directory is not another system's.
    let own = config.distro.as_str();
    match &config.disk {
        Some(
            disk_config @ (DiskConfig::WholeDisk(whole)
            | DiskConfig::Beside(whole))
        ) => {
            let beside = matches!(disk_config, DiskConfig::Beside(_));
            if beside {
                match (&machine.details, bootloader) {
                    (None, _) => found.push(Finding::error(format!(
                        "{} was not looked at",
                        whole.device
                    ))),
                    (Some(Err(e)), _) => found.push(Finding::error(format!(
                        "cannot read {}: {e}",
                        whole.device
                    ))),
                    (Some(Ok(details)), Some(boot)) => {
                        match crate::beside::check_shared_esp(
                            boot.kind, details, own
                        )
                        .and_then(|()| {
                            crate::beside::plan(
                                &details.table,
                                whole,
                                boot.kind,
                                details.boot_room()
                            )
                        }) {
                            Ok(plan) => {
                                found.extend(
                                    crate::disk_checks::swap_room_beside(
                                        whole,
                                        &details.table,
                                        &plan,
                                        swap
                                    )
                                );
                            }
                            Err(e) => {
                                found.push(Finding::error(format!("{e:#}")));
                            }
                        }
                    }
                    (Some(Ok(_)), None) => {}
                }
            }
            if !beside {
                found.extend(crate::disk_checks::swap_room_whole_disk(
                    whole, swap
                ));
            }
            let plan = bootloader
                .map(|b| disk::partition_plan(whole, machine.uefi, b.kind));
            let mut members = vec![whole.device.as_str()];
            members.extend(whole.raid_disks.iter().map(String::as_str));
            for (i, device) in members.iter().enumerate() {
                let Some(d) = check_disk(&mut found, machine, device) else {
                    continue;
                };
                // Every RAID member holds the whole layout; the swap file
                // is on the first (an mdadm array or btrfs counts it once).
                let needed = plan.as_ref().filter(|_| !beside).map(|p| {
                    p.required_bytes().saturating_add(if i == 0 {
                        swap << 30
                    } else {
                        0
                    })
                });
                if let Some(needed) = needed
                    && d.disk.size < needed
                {
                    found.push(Finding::error(format!(
                        "{device} holds {}, but this layout needs at least {}",
                        gib(d.disk.size),
                        gib(needed)
                    )));
                }
            }
            if let Some(home) = &whole.home_disk
                && let Some(d) = check_disk(&mut found, machine, home)
                && d.disk.size < disk::MIN_HOME_GIB << 30
            {
                found.push(Finding::error(format!(
                    "{home} is too small for /home"
                )));
            }
            if whole.encrypt && whole.unlock == Unlock::Tpm2 && !machine.tpm2 {
                found.push(Finding::error(NO_TPM2.to_string()));
            }
            if whole.encrypt && whole.unlock == Unlock::Fido2 {
                found.push(Finding::warning(
                    "keep the FIDO2 security key plugged in: it is enrolled \
                     while the disk is set up, and asks to be touched"
                        .to_string()
                ));
            }
            if whole.filesystem == Filesystem::Zfs && !machine.zfs {
                found.push(Finding::warning(
                    if config.offline_packages.is_some() {
                        "ZFS is added to this live system first: the offline \
                         package set has to have it"
                    } else {
                        "ZFS is downloaded into this live system first, with \
                         the kernel's package: a few hundred megabytes, kept \
                         in memory"
                    }
                    .to_string()
                ));
            }
            if whole.filesystem == Filesystem::Stratis && !machine.stratis {
                found.push(Finding::warning(
                    if config.offline_packages.is_some() {
                        "Stratis is added to this live system first: the \
                         offline package set has to have it"
                    } else {
                        "Stratis is downloaded into this live system first"
                    }
                    .to_string()
                ));
            }
            // One on the disks themselves goes with them, if they are erased.
            let stays = |partition: &str| {
                beside || !whole.disks().iter().any(|d| on_disk(partition, d))
            };
            if whole.lvm
                && let Some((_, pv)) = machine
                    .volume_groups
                    .iter()
                    .find(|(vg, pv)| vg == disk::VOLUME_GROUP && stays(pv))
            {
                found.push(Finding::error(format!(
                    "a volume group named {} is already on {pv}: rename it \
                     (vgrename) or install without LVM",
                    disk::VOLUME_GROUP
                )));
            }
            if whole.filesystem == Filesystem::Zfs
                && let Some((_, part)) = machine
                    .zfs_pools
                    .iter()
                    .find(|(pool, p)| pool == crate::zfs::POOL && stays(p))
            {
                found.push(Finding::error(format!(
                    "a ZFS pool named {} is already on {part}, and the new \
                     system could not tell them apart: rename it (zpool \
                     import with a new name) or choose another filesystem",
                    crate::zfs::POOL
                )));
            }
        }
        Some(DiskConfig::Manual(manual)) => {
            check_disk(&mut found, machine, &manual.device);
            if manual.encrypt && manual.unlock == Unlock::Tpm2 && !machine.tpm2
            {
                found.push(Finding::error(NO_TPM2.to_string()));
            }
            match (&machine.details, bootloader) {
                (Some(Ok(details)), Some(boot)) => {
                    if let Some(node) = crate::beside::hibernated(details)
                        && !manual.partitions.iter().any(|p| {
                            p.format
                                && crate::manual::device_of(
                                    details,
                                    &p.partition
                                ) == node
                        })
                    {
                        found.push(Finding::error(format!(
                            "a Linux on this disk is hibernated (in {node}), \
                             and would damage what changes while it sleeps: \
                             start it and shut it down, or have {node} \
                             formatted"
                        )));
                    }
                    found.extend(crate::manual::validate(
                        manual,
                        details,
                        machine.uefi,
                        boot.kind,
                        own
                    ));
                    found.extend(crate::disk_checks::swap_room_manual(
                        manual, details, swap
                    ));
                }
                (Some(Err(e)), _) => found.push(Finding::error(format!(
                    "cannot read {}: {e}",
                    manual.device
                ))),
                (None, _) => found.push(Finding::error(format!(
                    "{} was not looked at",
                    manual.device
                ))),
                (Some(Ok(_)), None) => {}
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
    if let Some(spec) = &config.offline_packages {
        found.extend(offline_findings(spec));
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

/// What is wrong with installing offline from `spec` (see
/// [`crate::offline`]).
fn offline_findings(spec: &str) -> Vec<Finding> {
    if spec.starts_with("LABEL=") {
        return vec![Finding::warning(format!(
            "the packages are on the volume {spec}, mounted when installing: \
             keep it plugged in"
        ))];
    }
    match crate::offline::inspect(Path::new(spec)) {
        None => vec![Finding::error(format!(
            "{spec} holds neither an offline package set nor package \
             archives: choose another folder"
        ))],
        Some(candidate) => {
            let platform = zoi_core::utils::get_platform().unwrap_or_default();
            let mut found = Vec::new();
            if let Err(e) = crate::offline::check(&candidate, &platform) {
                found.push(Finding::error(format!("{e:#}")));
            }
            if candidate.manifest.is_none() {
                found.push(Finding::warning(format!(
                    "{spec} has archives but no database: the live system's \
                     synced registries must have their versions"
                )));
            }
            found
        }
    }
}

/// Checks that `device` is a disk the installation can erase, adding
/// what is wrong to `found`; the disk when it exists.
fn check_disk<'a>(
    found: &mut Vec<Finding>,
    machine: &'a Machine,
    device: &str
) -> Option<&'a DiskUse> {
    let Some(d) = machine.disk(device) else {
        found.push(Finding::error(format!(
            "{device} is not a disk on this machine (zoios-installer \
             --list-disks lists them)"
        )));
        return None;
    };
    if d.is_live_medium() {
        found.push(Finding::error(format!(
            "{device} holds the live system this installer runs from"
        )));
    } else if !d.mountpoints.is_empty() {
        found.push(Finding::error(format!(
            "something on {device} is in use ({}): unmount it (umount -R, \
             swapoff) first",
            d.mountpoints.join(", ")
        )));
    }
    if !d.holders.is_empty() {
        found.push(Finding::error(format!(
            "{device} is in use by {}: close them first (cryptsetup close, \
             vgchange -an, mdadm --stop, stratis pool stop, zpool export, \
             umount)",
            d.holders.join(", ")
        )));
    }
    if d.read_only {
        found.push(Finding::error(format!("{device} is read-only")));
    }
    if d.disk.removable || d.disk.transport == "usb" {
        found.push(Finding::warning(format!(
            "{device} is a removable disk: make sure it is the one to install \
             to"
        )));
    }
    Some(d)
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
    pub erases: Option<String>,
    /// The disk whose partition table it changes (adding partitions beside
    /// the others), if it does.
    pub changes: Option<String>,
    /// The disk with a partition it shrinks to add others, if it does.
    pub shrinks: Option<String>,
    /// The disk some of whose partitions it formats (partitioned by hand),
    /// if it does.
    pub formats: Option<String>,
    /// The disk whose system it replaces, keeping `/home`, if it does.
    pub replaces: Option<String>,
    /// The known security problems of what it installs, if they were looked
    /// for.
    pub security: Option<SecurityCheck>
}

/// What typing a disk's name confirms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destruction {
    /// Erasing the whole disk.
    Erase,
    /// Adding partitions beside the others.
    AddPartitions,
    /// Shrinking a partition and adding others.
    Shrink,
    /// Formatting some of its partitions.
    Format,
    /// Replacing the system on it, keeping `/home`.
    Replace
}

impl Destruction {
    /// What is done to the disk, for the prompt ("erase it").
    #[must_use]
    pub fn verb(self) -> &'static str {
        match self {
            Self::Erase => "erase it",
            Self::AddPartitions => "add partitions to it",
            Self::Shrink => "shrink a partition of it and add others",
            Self::Format => "format the partitions listed",
            Self::Replace => "replace the system on it"
        }
    }
}

impl Review {
    /// The disk whose name must be typed to go ahead, and what is done to
    /// it.
    #[must_use]
    pub fn confirm_device(&self) -> Option<(&str, Destruction)> {
        self.erases
            .as_deref()
            .map(|d| (d, Destruction::Erase))
            .or_else(|| {
                self.changes
                    .as_deref()
                    .map(|d| (d, Destruction::AddPartitions))
            })
            .or_else(|| {
                self.shrinks.as_deref().map(|d| (d, Destruction::Shrink))
            })
            .or_else(|| {
                self.formats.as_deref().map(|d| (d, Destruction::Format))
            })
            .or_else(|| {
                self.replaces.as_deref().map(|d| (d, Destruction::Replace))
            })
    }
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
        if let Some(security) = &self.security {
            let _ = writeln!(text, "Security");
            for line in security.lines() {
                let _ = writeln!(text, "  {line}");
            }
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

/// What the review says of the monthly check of a btrfs `/`; `mirrored` with
/// a second copy of everything.
fn scrub_line(config: &InstallConfig, mirrored: bool) -> String {
    match (config.btrfs_scrub, mirrored) {
        (Some(false), _) => "Monthly check for damaged data: no".to_string(),
        (_, true) => "Monthly check for damaged data: yes; it repairs files \
                      from the other disk"
            .to_string(),
        (_, false) => "Monthly check for damaged data: yes; it usually cannot \
                       repair files"
            .to_string()
    }
}

/// An SSH public key short enough for a line: its type, the end of its data
/// and its comment.
#[must_use]
pub fn short_key(key: &str) -> String {
    let words: Vec<&str> = key.split_whitespace().collect();
    let Some(at) = words.iter().position(|w| w.starts_with("AAAA")) else {
        return key.to_string();
    };
    let kind = at
        .checked_sub(1)
        .and_then(|i| words.get(i))
        .copied()
        .unwrap_or_default();
    let data = words.get(at).copied().unwrap_or_default();
    let tail = data
        .char_indices()
        .rev()
        .nth(11)
        .and_then(|(i, _)| data.get(i..))
        .unwrap_or(data);
    let comment = words.get(at + 1..).unwrap_or_default().join(" ");
    format!("{kind} ...{tail} {comment}").trim_end().to_string()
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
fn disk_section(
    config: &InstallConfig,
    machine: &Machine,
    own: &str
) -> Section {
    let mut lines = Vec::new();
    match &config.disk {
        Some(DiskConfig::Beside(whole)) => {
            lines.extend(beside_lines(config, whole, machine, own));
            lines.extend(layout_lines(config, whole));
        }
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
            lines.extend(multi_disk_lines(whole, machine, &plan));
            lines.extend(layout_lines(config, whole));
        }
        Some(DiskConfig::PreMounted) => {
            lines.push(format!(
                "Use the filesystems mounted at {} as they are: nothing is \
                 partitioned or formatted",
                machine.target.display()
            ));
        }
        Some(DiskConfig::Manual(manual)) => {
            lines.extend(manual_lines(config, manual, machine));
        }
        None => lines.push("(not chosen)".to_string())
    }
    lines.extend(
        config
            .network_disks
            .iter()
            .map(|d| format!("Attached at every start: {d}"))
    );
    Section {
        title: "Disk".to_string(),
        lines
    }
}

/// What happens to each partition of a disk partitioned by hand.
fn manual_lines(
    config: &InstallConfig,
    manual: &crate::config::ManualLayout,
    machine: &Machine
) -> Vec<String> {
    let mut lines = vec![if manual.keep_home {
        format!(
            "Replace the system on {} and keep /home (its partition table is \
             not changed)",
            manual.device
        )
    } else {
        format!(
            "Partitioned by hand: {} (its partition table is not changed)",
            manual.device
        )
    }];
    let Some(Ok(details)) = &machine.details else {
        lines.push("(its partitions could not be read)".to_string());
        return lines;
    };
    let table = &details.table;
    for part in &table.partitions {
        let (fstype, label) = crate::manual::filesystem_of(details, part);
        let current = match (fstype, label) {
            ("", _) => "no filesystem".to_string(),
            (f, "") => f.to_string(),
            (f, l) => format!("{f} \"{l}\"")
        };
        let use_of = manual.partitions.iter().find(|p| {
            crate::manual::find(details, &p.partition)
                .is_some_and(|t| t.node == part.node)
        });
        let (action, what) = match use_of {
            None => ("unused", format!("{current}, left alone")),
            Some(p) => {
                let fs = match p.mount {
                    crate::config::ManualMount::Swap => "swap".to_string(),
                    m if m.takes_filesystem() => p
                        .filesystem
                        .map_or("ext4", Filesystem::name)
                        .to_string(),
                    _ if crate::parttype::is(
                        &part.kind,
                        crate::parttype::ESP
                    ) || crate::parttype::is(
                        &part.kind,
                        crate::parttype::XBOOTLDR
                    ) =>
                    {
                        "FAT32".to_string()
                    }
                    _ => p
                        .filesystem
                        .map_or("ext4", Filesystem::name)
                        .to_string()
                };
                let root = p.mount == crate::config::ManualMount::Root;
                let luks = manual.encrypt && root;
                if manual.keep_home && root {
                    ("REPLACE", format!("/, the system on it (now {current})"))
                } else if crate::manual::random_key_swap(manual, details, p)
                    .is_some()
                {
                    (
                        "FORMAT",
                        format!(
                            "swap, encrypted with a new random key at each \
                             start (now {current})"
                        )
                    )
                } else if p.format || luks {
                    (
                        "FORMAT",
                        format!(
                            "{} as {fs}{} (now {current})",
                            p.mount.path(),
                            if luks { " in LUKS2" } else { "" }
                        )
                    )
                } else {
                    ("keep", format!("{}, {current} as it is", p.mount.path()))
                }
            }
        };
        lines.push(format!(
            "  {action:<7} {:<16} {:>10}  {:<22} {what}",
            part.node,
            gib(table.bytes(part.size)),
            crate::manual::type_name(&part.kind)
        ));
    }
    if manual.keep_home {
        lines.push(
            "Kept: /home. Lost: everything else of the old system (its \
             packages, /etc, /root, /var and /srv) and its snapshots"
                .to_string()
        );
        let btrfs = manual
            .at(crate::config::ManualMount::Root)
            .is_some_and(|p| p.filesystem == Some(Filesystem::Btrfs));
        if btrfs {
            lines.push(format!(
                "Also kept, where the old system has them: the btrfs \
                 subvolumes {}",
                disk::BTRFS_SUBVOLUMES
                    .iter()
                    .filter(|(name, _)| {
                        disk::BTRFS_DATA_SUBVOLUMES.contains(name)
                    })
                    .map(|(name, mount)| format!("{name} ({mount})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(
            "A user created with the same name gets their /home directory back"
                .to_string()
        );
    }
    if manual.encrypt && manual.keep_home {
        lines.push(format!(
            "Encryption: kept, with its passphrase; unlocked at boot by {}",
            manual.unlock.label()
        ));
    } else if manual.encrypt {
        lines.push(format!(
            "Encryption: / in LUKS2, unlocked at boot by {}",
            manual.unlock.label()
        ));
    }
    if manual.encrypt {
        lines.extend(key_lines(config));
    } else {
        lines.push(NOT_ENCRYPTED.to_string());
    }
    if manual
        .at(crate::config::ManualMount::Root)
        .is_some_and(|p| p.filesystem == Some(Filesystem::Btrfs))
    {
        lines.push(scrub_line(config, false));
    }
    lines
}

/// What the review says of the encrypted disks' recovery key.
fn key_lines(config: &InstallConfig) -> Vec<String> {
    let mut lines = Vec::new();
    if config.recovery_key {
        lines.push(RECOVERY_KEY.to_string());
    }
    if let Some(certificate) = &config.recovery_key_certificate {
        lines.push(format!(
            "Recovery key: encrypted for the owner of {certificate}, in {}",
            crate::recovery::ESCROW_FILE
        ));
    }
    lines
}

/// The other disks a layout erases: a RAID set's, and the `/home` disk.
fn multi_disk_lines(
    whole: &WholeDisk,
    machine: &Machine,
    plan: &disk::PartitionPlan
) -> Vec<String> {
    let mut lines = Vec::new();
    let describe = |device: &str| {
        machine
            .disk(device)
            .map_or_else(|| device.to_string(), |d| d.disk.describe())
    };
    if let Some(level) = whole.raid {
        for other in &whole.raid_disks {
            lines.push(format!(
                "ERASE {} too, laid out the same",
                describe(other)
            ));
        }
        let mut members = vec![whole.device.as_str()];
        members.extend(whole.raid_disks.iter().map(String::as_str));
        let parts = |n: u32| {
            members
                .iter()
                .map(|m| disk::partition_path(m, n))
                .collect::<Vec<_>>()
                .join(" + ")
        };
        if level.is_md() {
            lines.push(format!(
                "/dev/md/root: {} of {}, holding /",
                level.label(),
                parts(plan.root)
            ));
            if let Some(home) = plan.home {
                lines.push(format!(
                    "/dev/md/home: {} of {}, holding /home",
                    level.label(),
                    parts(home)
                ));
            }
        } else {
            lines.push(format!(
                "/: {} across {}",
                level.label(),
                parts(plan.root)
            ));
        }
        if machine.uefi && level != crate::config::RaidLevel::Raid0 {
            lines.push(
                "The other disks' EFI system partitions are kept the same as \
                 the first, to start from when it fails"
                    .to_string()
            );
        }
    }
    if let Some(home) = &whole.home_disk {
        lines.push(format!(
            "ERASE {} too: one partition, /home, {}{}",
            describe(home),
            whole.filesystem.name(),
            if whole.encrypt { " in LUKS2" } else { "" }
        ));
    }
    lines
}

/// What installing beside the systems on `whole.device` changes there.
fn beside_lines(
    config: &InstallConfig,
    whole: &WholeDisk,
    machine: &Machine,
    own: &str
) -> Vec<String> {
    let mut lines = Vec::new();
    let described = machine
        .disk(&whole.device)
        .map_or_else(|| whole.device.clone(), |d| d.disk.describe());
    lines.push(format!("CHANGE the partition table of {described}"));
    let Some(Ok(details)) = &machine.details else {
        lines.push("(its partitions could not be read)".to_string());
        return lines;
    };
    let boot = config
        .bootloader
        .as_ref()
        .map_or(Bootloader::SystemdBoot, |b| b.kind);
    let Ok(plan) =
        crate::beside::plan(&details.table, whole, boot, details.boot_room())
    else {
        lines.push("(the new system does not fit: see the checks)".to_string());
        return lines;
    };
    let table = &details.table;
    let shrunk = whole
        .shrink
        .as_ref()
        .and_then(|shrink| crate::shrink::target(table, shrink).ok())
        .filter(|(part, sectors)| *sectors < part.size);
    if let Some((part, sectors)) = shrunk {
        lines.push(format!(
            "SHRINK {} from {} to {}: have a backup of what is on it. Do not \
             turn the computer off while it is done.",
            part.node,
            gib(table.bytes(part.size)),
            gib(table.bytes(sectors))
        ));
        lines.push(
            "Its partitions are kept: none is formatted or moved. New \
             partitions go into the room that makes:"
                .to_string()
        );
    } else {
        lines.push(
            "Its partitions are kept: none is formatted, moved or resized. \
             New partitions go into its largest free space:"
                .to_string()
        );
    }
    for part in &table.partitions {
        let (fstype, label) = details
            .filesystems
            .iter()
            .find(|(path, _, _)| *path == part.node)
            .map(|(_, f, l)| (f.as_str(), l.as_str()))
            .unwrap_or_default();
        let mut what = if fstype.is_empty() {
            part.name.clone().unwrap_or_default()
        } else if label.is_empty() {
            fstype.to_string()
        } else {
            format!("{fstype} \"{label}\"")
        };
        if part.node == plan.esp {
            what = format!(
                "EFI system partition ({what}): shared, mounted at {}, {} is \
                 added to it",
                plan.esp_mount,
                boot.label()
            );
        }
        let (word, size) = match shrunk {
            Some((target, sectors)) if target.node == part.node => {
                ("LESS", sectors)
            }
            _ => ("kept", part.size)
        };
        lines.push(format!(
            "  {word} {:<16} {:>10}  {what}",
            part.node,
            gib(table.bytes(size))
        ));
    }
    let fs = whole.filesystem.name();
    let luks = if whole.encrypt { " in LUKS2" } else { "" };
    let last = plan.partitions.len().saturating_sub(1);
    for (i, part) in plan.partitions.iter().enumerate() {
        let what = match part.role {
            PartitionRole::FatBoot => {
                "XBOOTLDR /boot (kernels and their entries), FAT32".to_string()
            }
            PartitionRole::Home => format!("/home, {fs}{luks}"),
            PartitionRole::Lvm => format!(
                "LVM physical volume{luks}, volume group {}:",
                disk::VOLUME_GROUP
            ),
            _ => format!("/, {fs}{luks}")
        };
        let size = if i == last {
            format!("{} (rest)", gib(table.bytes(part.sectors)))
        } else {
            gib(table.bytes(part.sectors))
        };
        lines.push(format!("  NEW  {:<16} {size:>10}  {what}", part.node));
    }
    let others = crate::beside::other_loaders(&details.esp_files, own);
    lines.push(format!(
        "Other systems in the boot menu: {}",
        if others.is_empty() {
            "none found on the ESP".to_string()
        } else {
            others
                .iter()
                .map(|o| o.title.clone())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    lines
}

/// The parts of the review common to an erased disk and free space: LVM's
/// volumes, btrfs and encryption.
fn layout_lines(config: &InstallConfig, whole: &WholeDisk) -> Vec<String> {
    let mut lines = Vec::new();
    let fs = whole.filesystem.name();
    {
        {
            if whole.lvm_thin {
                lines.push(
                    "    The volumes are thin, in a pool filling the group"
                        .to_string()
                );
            }
            if whole.lvm {
                let vg = disk::VOLUME_GROUP;
                if whole.separate_home && !whole.filesystem.divides_itself() {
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
            if whole.filesystem == Filesystem::Zfs {
                let datasets: Vec<String> = crate::zfs::DATASETS
                    .iter()
                    .map(|(name, mount)| format!("{name} ({mount})"))
                    .collect();
                lines.push(format!(
                    "ZFS pool {}, datasets: {}; {}",
                    crate::zfs::POOL,
                    datasets.join(", "),
                    if whole.compress {
                        "zstd compression"
                    } else {
                        "no compression"
                    }
                ));
            }
            if whole.filesystem == Filesystem::Stratis {
                let names: Vec<String> = crate::stratis::FILESYSTEMS
                    .iter()
                    .map(|(name, mount)| format!("{name} ({mount})"))
                    .collect();
                lines.push(format!(
                    "Stratis pool {}, filesystems: {}; they share its room",
                    crate::stratis::POOL,
                    names.join(", ")
                ));
            }
            if whole.filesystem == Filesystem::Btrfs {
                let subvolumes: Vec<String> =
                    disk::btrfs_subvolumes(config.has_swap_file())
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
                lines.push(scrub_line(
                    config,
                    whole.raid == Some(crate::config::RaidLevel::BtrfsRaid1)
                ));
            }
            if whole.encrypt {
                lines.push(format!(
                    "Encryption: {}, unlocked at boot by {}",
                    whole.opal.map_or("LUKS2", crate::config::Opal::label),
                    whole.unlock.label()
                ));
                lines.extend(key_lines(config));
            } else {
                lines.push(NOT_ENCRYPTED.to_string());
            }
        }
    }
    lines
}

/// What the review adds to a user's line when there is no password.
fn password_note(user: &User, credentials: &Credentials) -> &'static str {
    let locked = credentials.is_locked(&user.name);
    if credentials.user_hash(&user.name).is_some() && !locked {
        ""
    } else if locked && user.ssh_keys.is_empty() {
        ", locked on purpose: nobody can log in yet"
    } else if user.ssh_keys.is_empty() {
        ", no password: locked"
    } else if user.sudo {
        ", no password: only its SSH keys log in, and sudo does not work"
    } else {
        ", no password: only its SSH keys log in"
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
    let mut disk = disk_section(config, machine, &distro.id);
    if config.encrypts() && credentials.backup_passphrase.is_some() {
        disk.lines.push(
            "Backup passphrase: opens the encrypted disk too".to_string()
        );
    }
    let mut sections = vec![disk];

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
    if config.secure_boot.is_some()
        || (machine.uefi && distro.features.contains_key("secureboot"))
    {
        let plan = crate::secureboot::Plan::new(
            config.secure_boot.as_ref(),
            machine.secure_boot
        );
        boot.push(format!(
            "Secure Boot (firmware: {}): {}",
            machine.secure_boot.label(),
            plan.describe(machine.secure_boot)
        ));
    }
    if !distro.access_controls().is_empty() || config.access_control.is_some() {
        boot.push(format!(
            "Access control: {}, lockdown when Secure Boot is on",
            config.access_control(distro).label()
        ));
    }
    if let Some(screen) = config.boot_screen(distro) {
        boot.push(format!("Boot screen: {}", screen.title()));
    }
    if !config.hardening.is_empty() {
        boot.push(format!(
            "Privacy and security: {}",
            config.hardening_titles(distro).join(", ")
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
    if let Some(kernel) = config.fallback_kernel(distro) {
        boot.push(format!(
            "Fallback kernel: {}, started when that one does not start",
            kernel.name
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
        if credentials.root_hash().is_some() {
            "password set"
        } else {
            "locked"
        }
    )];
    for key in &config.root_ssh_keys {
        accounts.push(format!("  SSH key: {}", short_key(key)));
    }
    for user in &config.users {
        let groups = crate::system_lua::user_groups(config, distro, user);
        let mut notes = Vec::new();
        notes.extend(user.full_name.clone());
        if !groups.is_empty() {
            notes.push(format!("groups: {}", groups.join(", ")));
        }
        let password = password_note(user, credentials);
        accounts.push(if notes.is_empty() {
            format!("{}{password}", user.name)
        } else {
            format!("{} ({}){password}", user.name, notes.join("; "))
        });
        for key in &user.ssh_keys {
            accounts.push(format!("  SSH key: {}", short_key(key)));
        }
    }
    if let Some(name) = &config.autologin
        && crate::autologin::DisplayManager::installed(distro, config).is_some()
    {
        accounts.push(format!("{name} is logged in at every start"));
    }
    if config.first_boot_user {
        accounts.push(
            "The first user is made by whoever starts the computer first"
                .to_string()
        );
    }
    if let Some(domain) = &config.domain {
        accounts.push(format!(
            "The computer joins the domain {} (as {})",
            domain.name, domain.user
        ));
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
        match &config.offline_packages {
            Some(spec) => format!(
                "Packages: OFFLINE, from {spec} (verified registries and \
                 archives there; the network is not used)"
            ),
            None => "Packages: downloaded from the registries (needs the \
                     network)"
                .to_string()
        },
        format!("Profile: {profile}"),
        format!("Additional packages: {}", list_or_none(&config.packages)),
    ];
    if !config.app_groups.is_empty() {
        software.insert(
            3,
            format!(
                "Applications: {}",
                config.app_group_titles(distro).join(", ")
            )
        );
    }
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
            Network::Static(n) => format!(
                "{} on {}, {}",
                n.address,
                n.interface,
                n.gateway.as_ref().map_or_else(
                    || "no gateway".to_string(),
                    |gateway| format!("gateway {gateway}")
                )
            ),
            Network::None => "none".to_string()
        }
    ));
    if !config.links.is_empty() {
        let links: Vec<String> =
            config.links.iter().map(ToString::to_string).collect();
        software.push(format!("Network links: {}", links.join(" ")));
    }
    if let Some(proxy) = &config.proxy {
        software.push(format!("Proxy: {proxy}"));
    }
    match &config.network {
        Network::None => {}
        Network::Static(n) if !n.dns.is_empty() => {
            software.push(format!("DNS: {}", n.dns.join(" ")));
        }
        _ => {
            let dns = config.dns_choice(distro);
            software.push(format!(
                "DNS: {}{}",
                match &dns {
                    Dns::Custom(servers) => servers.join(" "),
                    named => named.title().to_string()
                },
                if dns.encrypted() { " (encrypted)" } else { "" }
            ));
        }
    }
    software.push(format!(
        "Swap: {}",
        match config.swap_file_gib(machine.memory_kib) {
            Some(gib) => format!(
                "{}a {gib} GiB swap file{}{}",
                match config.zram {
                    _ if !config.swap.has_zram() => String::new(),
                    Some(zram) => format!("zram ({}), and ", zram.label()),
                    None => "zram, and ".to_string()
                },
                match config.disk.as_ref().and_then(DiskConfig::layout) {
                    Some(d) if d.filesystem == Filesystem::Btrfs => {
                        " at /swap/swapfile (btrfs subvolume @swap)"
                    }
                    Some(_) => " at /swapfile",
                    None => ""
                },
                if config.hibernate {
                    " to hibernate"
                } else {
                    ""
                }
            ),
            None => match config.zram.filter(|_| config.swap == Swap::Zram) {
                Some(zram) => format!("zram, {}", zram.label()),
                None => config.swap.label().to_string()
            }
        }
    ));
    if Firewall::offered(distro) {
        software.push(format!(
            "Firewall: {}{}",
            config.firewall.name(),
            match config.firewall {
                Firewall::Firewalld => "",
                Firewall::Ufw if config.runs_ssh(distro) => {
                    " (lets in SSH only)"
                }
                Firewall::Ufw => " (lets nothing in)"
            }
        ));
    }
    if let Some(tailscale) = &config.tailscale {
        software.push(format!(
            "Tailscale: joins {} at the first start, with {}{}",
            tailscale
                .control_server()
                .map_or_else(|| "your network".to_string(), String::from),
            if credentials.tailscale_key.is_some() {
                "an auth key"
            } else {
                "a link shown on the computer's screen"
            },
            if tailscale.ssh_only {
                "; SSH closes for other networks after the first login through \
                 it"
            } else {
                ""
            }
        ));
    }
    software.extend(crate::machine::review(&crate::machine::settings(
        config,
        credentials,
        distro
    )));
    software.push(format!(
        "Firmware: {}",
        match config.firmware {
            Firmware::Detect => "what this machine needs",
            Firmware::All => "all",
            Firmware::None => "none"
        }
    ));
    if let Some(spec) = &config.drivers {
        software.push(format!("Extra drivers from {spec}"));
    }
    sections.push(Section {
        title: "Software".to_string(),
        lines: software
    });

    if !config.pre_commands.is_empty() {
        sections.push(Section {
            title: "Commands run in the live system first".to_string(),
            lines: config
                .pre_commands
                .iter()
                .map(|c| format!("$ {c}"))
                .collect()
        });
    }
    if !config.error_commands.is_empty() {
        sections.push(Section {
            title: "Commands run in the live system if it fails".to_string(),
            lines: config
                .error_commands
                .iter()
                .map(|c| format!("$ {c}"))
                .collect()
        });
    }
    if let Some(server) = &config.log_server {
        sections.push(Section {
            title: "Log".to_string(),
            lines: vec![format!("Also sent to {server}, unencrypted")]
        });
    }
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
    if let Some(after) = config.after {
        sections.push(Section {
            title: "After an installation with --silent".to_string(),
            lines: vec![
                match after {
                    After::Reboot => "The computer restarts",
                    After::Poweroff => "The computer turns off"
                }
                .to_string(),
            ]
        });
    }

    // One that has its new size already is not shrunk again.
    let shrinks = match (&config.disk, &machine.details) {
        (Some(DiskConfig::Beside(beside)), details) => {
            beside.shrink.as_ref().is_some_and(|shrink| {
                !matches!(details, Some(Ok(details))
                    if crate::shrink::done(&details.table, shrink).is_some())
            })
        }
        _ => false
    };
    Review {
        sections,
        security: machine.security.clone(),
        erases: match &config.disk {
            Some(DiskConfig::WholeDisk(whole)) => Some(whole.device.clone()),
            _ => None
        },
        changes: match &config.disk {
            Some(DiskConfig::Beside(beside)) if !shrinks => {
                Some(beside.device.clone())
            }
            _ => None
        },
        shrinks: match &config.disk {
            Some(DiskConfig::Beside(beside)) if shrinks => {
                Some(beside.device.clone())
            }
            _ => None
        },
        formats: match &config.disk {
            Some(DiskConfig::Manual(manual))
                if !manual.keep_home
                    && (manual.encrypt
                        || manual.partitions.iter().any(|p| p.format)) =>
            {
                Some(manual.device.clone())
            }
            _ => None
        },
        replaces: match &config.disk {
            Some(DiskConfig::Manual(manual)) if manual.keep_home => {
                Some(manual.device.clone())
            }
            _ => None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BootloaderConfig, StaticNetwork};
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
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(WholeDisk {
            device: "/dev/vda".to_string(),
            filesystem: Filesystem::Btrfs,
            separate_home: false,
            root_size_gib: 40,
            encrypt: true,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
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
            groups: Vec::new(),
            ..Default::default()
        });
        let machine = Machine {
            uefi: true,
            efi_vars: true,
            disks: vec![free_disk("/dev/vda")],
            target: PathBuf::from("/mnt"),
            target_free: None,
            memory_kib: 4 << 20,
            volume_groups: Vec::new(),
            zfs_pools: Vec::new(),
            tpm2: false,
            zfs: true,
            stratis: true,
            secure_boot: zoi_system::secure_boot::SecureBootState::Disabled,
            details: None,
            unknown_settings: Vec::new(),
            unknown_services: Vec::new(),
            security: None
        };
        (distro, config, machine)
    }

    #[test]
    fn a_free_disk_passes() {
        let (_, config, machine) = setup();
        assert_eq!(preflight(&config, &machine), []);
    }

    #[test]
    fn an_unsigned_system_is_warned_about_with_secure_boot_on() {
        let (_, config, mut machine) = setup();
        assert!(config.secure_boot.is_none());
        machine.secure_boot = zoi_system::secure_boot::SecureBootState::Enabled;
        let found = preflight(&config, &machine);
        assert!(!has_errors(&found));
        assert!(found.iter().any(|f| f.text.contains("will not start")));
    }

    #[test]
    fn shim_needs_somebody_at_the_first_start() {
        let (_, mut config, mut machine) = setup();
        machine.secure_boot = zoi_system::secure_boot::SecureBootState::Enabled;
        config.secure_boot = Some(crate::config::SecureBootSetup {
            shim: true,
            ..Default::default()
        });
        let found = preflight(&config, &machine);
        let all: Vec<&str> = found.iter().map(|f| f.text.as_str()).collect();
        assert!(
            all.iter().any(|t| t.contains("at its first start")),
            "{all:?}"
        );
        assert!(!all.iter().any(|t| t.contains("will not start")), "{all:?}");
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
        config.swap = Swap::ZramAndFile;
        config.swap_size_gib = Some(8);
        config.btrfs_scrub = Some(false);
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        for wanted in [
            "Swap: zram, and a 8 GiB swap file at /swap/swapfile",
            "Monthly check for damaged data: no"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
    }

    #[test]
    fn a_swap_file_has_to_fit_beside_the_system() {
        let (_, mut config, mut machine) = setup();
        machine.memory_kib = 64 << 20;
        config.hibernate = true;
        let refused = |config: &InstallConfig, machine: &Machine| {
            preflight(config, machine)
                .iter()
                .any(|f| f.text.contains("64 GiB swap file"))
        };
        // The whole disk is /, with room for it.
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.filesystem = Filesystem::Ext4;
        }
        assert!(!refused(&config, &machine));
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.separate_home = true;
        }
        assert!(refused(&config, &machine));

        // By hand, on a partition of 40 GiB.
        let details = DiskDetails {
            table: crate::beside::parse_sfdisk(
                r#"{"partitiontable": {"label": "gpt", "device": "/dev/vda",
                "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/vda1", "start": 2048, "size": 2097152,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"},
                  {"node": "/dev/vda2", "start": 2099200, "size": 83886080,
                   "type": "0FC63DAF-8483-4772-8E79-3D69D8477DE4"}]}}"#
            )
            .expect("table"),
            filesystems: Vec::new(),
            esp_free: 0,
            esp_files: Vec::new()
        };
        let mut manual =
            crate::manual::prefill(&details, Bootloader::SystemdBoot);
        manual.partitions.push(crate::config::ManualPartition {
            partition: "/dev/vda2".to_string(),
            mount: crate::config::ManualMount::Root,
            filesystem: Some(Filesystem::Ext4),
            format: true,
            format_anyway: false
        });
        config.disk = Some(DiskConfig::Manual(manual));
        machine.details = Some(Ok(details));
        assert!(refused(&config, &machine));
        config.swap_size_gib = Some(16);
        assert!(!has_errors(&preflight(&config, &machine)));
    }

    #[test]
    fn settings_this_system_does_not_have_are_errors() {
        let (_, mut config, mut machine) = setup();
        let root = tempfile::tempdir().expect("tempdir");
        // Without lists nothing is checked.
        assert_eq!(
            unknown_settings(&config, root.path()),
            Vec::<String>::new()
        );
        let write = |path: &str, text: &str| {
            let path = root.path().join("usr/share").join(path);
            let dir = path.parent().expect("a folder");
            std::fs::create_dir_all(dir).expect("folder");
            std::fs::write(path, text).expect("file");
        };
        write("zoneinfo/Europe/Berlin", "");
        write("i18n/SUPPORTED", "de_DE.UTF-8 UTF-8\nhi_IN UTF-8\n");
        write("kbd/keymaps/i386/qwertz/de-latin1.map.gz", "");
        config.timezone = "Europe/Berlin".to_string();
        config.locale = "hi_IN".to_string();
        config.keymap = "de-latin1".to_string();
        assert_eq!(
            unknown_settings(&config, root.path()),
            Vec::<String>::new()
        );
        config.timezone = "Europe/Berln".to_string();
        config.locale = "de_DE.utf8".to_string();
        config.keymap = "de-latin".to_string();
        machine.unknown_settings = unknown_settings(&config, root.path());
        assert_eq!(machine.unknown_settings.len(), 3);
        let found = preflight(&config, &machine);
        for name in ["Europe/Berln", "de_DE.utf8", "de-latin"] {
            assert!(
                found.iter().any(|f| f.severity == Severity::Error
                    && f.text.contains(&format!("'{name}'"))),
                "{name}: {found:?}"
            );
        }
    }

    #[test]
    fn services_no_package_has_are_warnings() {
        let added = || {
            [
                "sshd",
                "getty@tty5.service",
                "shhd.service",
                "zoi-a.service"
            ]
            .map(String::from)
            .to_vec()
        };
        let known = ["sshd.service", "getty@.service", "multi-user.target"];
        let unknown = unknown_services(added(), |file| known.contains(&file));
        assert_eq!(unknown, ["shhd.service"]);
        // Without file lists nothing is known.
        assert_eq!(unknown_services(added(), |_| false), Vec::<String>::new());

        let (_, config, mut machine) = setup();
        machine.unknown_services = unknown;
        let found = preflight(&config, &machine);
        assert!(!has_errors(&found), "{found:?}");
        assert!(found.iter().any(|f| f.text.contains("shhd.service")));
    }

    #[test]
    fn missing_passwords_and_an_unused_passphrase_are_told() {
        let (distro, mut config, machine) = setup();
        let mut credentials = Credentials {
            encryption_password: Some("secret".to_string()),
            ..Default::default()
        };
        let found = credential_findings(&config, &credentials);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found.iter().all(|f| f.text.starts_with("zaid has no")));
        let text = |config: &InstallConfig, credentials: &Credentials| {
            review(config, credentials, &distro, &machine).text()
        };
        let shown = text(&config, &credentials);
        assert!(
            shown.contains("zaid (groups: wheel), no password: locked"),
            "{shown}"
        );
        let locked = Credentials {
            users: [("zaid".to_string(), "!".to_string())].into(),
            ..Default::default()
        };
        assert_eq!(credential_findings(&config, &locked), []);
        let shown = text(&config, &locked);
        assert!(
            shown.contains("(groups: wheel), locked on purpose"),
            "{shown}"
        );
        if let Some(user) = config.users.first_mut() {
            user.ssh_keys = vec!["ssh-ed25519 AAAA zaid".to_string()];
        }
        assert_eq!(credential_findings(&config, &credentials), []);
        let shown = text(&config, &credentials);
        assert!(shown.contains("sudo does not work"), "{shown}");
        credentials
            .users
            .insert("zaid".to_string(), "$y$x".to_string());
        credentials.backup_passphrase = Some("another".to_string());
        let shown = text(&config, &credentials);
        assert!(!shown.contains("no password"), "{shown}");
        assert!(shown.contains("Backup passphrase"), "{shown}");
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.encrypt = false;
        }
        let found = credential_findings(&config, &credentials);
        assert!(
            found.iter().any(|f| f.text.contains("not encrypted")),
            "{found:?}"
        );
        assert!(text(&config, &credentials).contains("Encryption: none"));
    }

    #[test]
    fn the_gateway_and_what_happens_afterwards_are_shown() {
        let (distro, mut config, machine) = setup();
        config.network = Network::Static(StaticNetwork {
            interface: "enp1s0".to_string(),
            address: "10.0.0.2/24".to_string(),
            gateway: Some("10.0.0.1".to_string()),
            dns: Vec::new()
        });
        config.after = Some(After::Reboot);
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        assert!(
            text.contains("10.0.0.2/24 on enp1s0, gateway 10.0.0.1"),
            "{text}"
        );
        assert!(text.contains("The computer restarts"), "{text}");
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
            "@libvirt (/var/lib/libvirt/images); zstd compression",
            "Snapshots of / (into @snapshots): before system changes and",
            "Monthly check for damaged data: yes",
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
        assert!(found.iter().any(|f| f.text.contains("on /dev/vdab2")));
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
    fn installing_beside_shows_what_is_kept_and_added() {
        let (distro, mut config, mut machine) = setup();
        let Some(DiskConfig::WholeDisk(mut disk)) = config.disk.clone() else {
            panic!("a whole disk");
        };
        disk.device = "/dev/nvme0n1".to_string();
        config.disk = Some(DiskConfig::Beside(disk));
        machine.disks = vec![free_disk("/dev/nvme0n1")];
        let table = crate::beside::parse_sfdisk(
            r#"{"partitiontable": {"label": "gpt", "device": "/dev/nvme0n1",
            "firstlba": 2048, "lastlba": 1073741790, "sectorsize": 512,
            "partitions": [
              {"node": "/dev/nvme0n1p1", "start": 2048, "size": 204800,
               "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"},
              {"node": "/dev/nvme0n1p2", "start": 206848, "size": 419430400,
               "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"}]}}"#
        )
        .expect("table");
        machine.details = Some(Ok(DiskDetails {
            table,
            filesystems: vec![(
                "/dev/nvme0n1p2".to_string(),
                "ntfs".to_string(),
                "Windows".to_string()
            )],
            esp_free: 60 << 20,
            esp_files: vec!["EFI/Microsoft/Boot/bootmgfw.efi".to_string()]
        }));
        assert_eq!(preflight(&config, &machine), []);
        let review =
            review(&config, &Credentials::default(), &distro, &machine);
        assert_eq!(review.erases, None);
        assert_eq!(
            review.confirm_device(),
            Some(("/dev/nvme0n1", Destruction::AddPartitions))
        );
        let text = review.text();
        for wanted in [
            "CHANGE the partition table of /dev/nvme0n1",
            "kept /dev/nvme0n1p1",
            "shared, mounted at /efi, systemd-boot is added to it",
            "ntfs \"Windows\"",
            "NEW  /dev/nvme0n1p3",
            "XBOOTLDR /boot",
            "NEW  /dev/nvme0n1p4",
            "/, btrfs in LUKS2",
            "Other systems in the boot menu: Windows Boot Manager"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
        // An old volume group or pool on the disk stays there.
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.lvm = true;
            d.filesystem = Filesystem::Ext4;
        }
        machine.volume_groups = parse_vgs("  zoios /dev/nvme0n1p2\n");
        assert!(has_errors(&preflight(&config, &machine)));
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.lvm = false;
            d.filesystem = Filesystem::Zfs;
        }
        assert!(!has_errors(&preflight(&config, &machine)));
        machine.zfs_pools =
            vec![("zoios".to_string(), "/dev/nvme0n1p2".to_string())];
        assert!(has_errors(&preflight(&config, &machine)));
        // Not read: no installing.
        machine.details = Some(Err("no such disk".to_string()));
        assert!(has_errors(&preflight(&config, &machine)));
    }

    #[test]
    fn raid_sets_and_home_disks_are_reviewed_and_checked() {
        let (distro, mut config, mut machine) = setup();
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.filesystem = Filesystem::Ext4;
            d.raid = Some(crate::config::RaidLevel::Raid1);
            d.raid_disks = vec!["/dev/vdb".to_string()];
            d.home_disk = Some("/dev/vdc".to_string());
        }
        machine
            .disks
            .extend([free_disk("/dev/vdb"), free_disk("/dev/vdc")]);
        let found = preflight(&config, &machine);
        assert!(!has_errors(&found), "{found:?}");
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        for wanted in [
            "ERASE /dev/vdb  500.0 GB  Disk (nvme) too, laid out the same",
            "/dev/md/root: RAID1 (mirrored) of /dev/vda2 + /dev/vdb2",
            "The other disks' EFI system partitions are kept the same",
            "ERASE /dev/vdc  500.0 GB  Disk (nvme) too: one partition, /home, \
             ext4 in LUKS2"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
        // A RAID member that is in use stops the installation.
        if let Some(d) = machine.disks.get_mut(1) {
            d.mountpoints = vec!["/data".to_string()];
        }
        assert!(has_errors(&preflight(&config, &machine)));
    }

    #[test]
    fn a_layout_made_by_hand_lists_what_is_formatted_and_kept() {
        let (distro, mut config, mut machine) = setup();
        let details = DiskDetails {
            table: crate::beside::parse_sfdisk(
                &r#"{"partitiontable": {"label": "gpt", "device": "/dev/vda",
                "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/vda1", "start": 2048, "size": 2097152,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "uuid": "A-1"},
                  {"node": "/dev/vda2", "start": 2099200, "size": 83886080,
                   "type": "ROOT", "uuid": "B-2"},
                  {"node": "/dev/vda3", "start": 85985280, "size": 104857600,
                   "type": "933AC7E1-2EB4-4F13-B844-0E14E2AEF915", "uuid": "C-3"},
                  {"node": "/dev/vda4", "start": 190842880, "size": 2048,
                   "type": "0FC63DAF-8483-4772-8E79-3D69D8477DE4"}]}}"#
                    .replace(
                        "ROOT",
                        &crate::parttype::sfdisk(crate::parttype::ROOT)
                    )
            )
            .expect("table"),
            filesystems: vec![(
                "/dev/vda3".to_string(),
                "ext4".to_string(),
                "home".to_string()
            )],
            esp_free: 0,
            esp_files: Vec::new()
        };
        let mut manual =
            crate::manual::prefill(&details, Bootloader::SystemdBoot);
        manual.encrypt = true;
        config.disk = Some(DiskConfig::Manual(manual));
        machine.details = Some(Ok(details));
        let credentials = Credentials {
            encryption_password: Some("x".to_string()),
            ..Default::default()
        };
        assert!(!has_errors(&preflight(&config, &machine)));
        let review = review(&config, &credentials, &distro, &machine);
        assert_eq!(
            review.confirm_device(),
            Some(("/dev/vda", Destruction::Format))
        );
        let text = review.text();
        for wanted in [
            "Partitioned by hand: /dev/vda",
            "FORMAT  /dev/vda1",
            "EFI System             /boot as FAT32 (now no filesystem)",
            "FORMAT  /dev/vda2",
            "/ as btrfs in LUKS2",
            "keep    /dev/vda3",
            "/home, ext4 \"home\" as it is",
            "unused  /dev/vda4",
            "Encryption: / in LUKS2"
        ] {
            assert!(text.contains(wanted), "{wanted}\n{text}");
        }
    }

    #[test]
    fn an_offline_install_is_checked_and_shown() {
        let (distro, mut config, machine) = setup();
        let set = tempfile::tempdir().expect("tempdir");
        config.offline_packages =
            Some(set.path().to_string_lossy().into_owned());
        let found = preflight(&config, &machine);
        assert!(
            found.iter().any(|f| f.text.contains("neither an offline")),
            "{found:?}"
        );
        std::fs::write(set.path().join("a-1-1.zpa"), "x").expect("archive");
        let found = preflight(&config, &machine);
        assert!(!has_errors(&found), "{found:?}");
        assert!(found.iter().any(|f| f.text.contains("no database")));
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        assert!(text.contains("Packages: OFFLINE, from"), "{text}");
        config.offline_packages = Some("LABEL=ZOIOS-PKGS".to_string());
        assert!(
            preflight(&config, &machine)
                .iter()
                .any(|f| f.text.contains("keep it plugged in"))
        );
        config.offline_packages = None;
        let text =
            review(&config, &Credentials::default(), &distro, &machine).text();
        assert!(text.contains("downloaded from the registries"), "{text}");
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

    #[test]
    fn the_review_tells_the_known_security_problems() {
        let distro = Distro::example();
        let config = InstallConfig::defaults(&distro);
        let text = |security: Option<SecurityCheck>| {
            let machine = Machine {
                security,
                ..Machine::default()
            };
            review(&config, &Credentials::default(), &distro, &machine).text()
        };
        assert!(!text(None).contains("security problems"));
        assert!(text(Some(SecurityCheck::default())).ends_with(
            "No known security problems in the packages to install"
        ));
        let unknown = SecurityCheck {
            unchecked: vec!["the packages: not synced".to_string()],
            left_out: vec!["Virtual machines is left out".to_string()],
            ..SecurityCheck::default()
        };
        let text = text(Some(unknown));
        assert!(!text.contains("No known"), "{text}");
        assert!(text.contains("Could not check the packages: not"), "{text}");
    }
}
