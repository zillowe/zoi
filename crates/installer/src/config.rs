//! What to install: the answers to the installer's questions.
//!
//! Like archinstall's `user_configuration.json` and `user_credentials.json`,
//! a configuration is two JSON files: [`InstallConfig`] (everything but
//! secrets) and [`Credentials`] (password hashes, and the disk encryption
//! passphrase, which cannot be hashed). Either can be read from a file or a
//! URL, so an installation can be repeated with `--config` and `--creds`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use zoi_core::types::SnapshotPolicy;
use zoi_system::config::{AccessControl, TailscaleConfig};
use zoi_system::dns::Dns;
use zoi_system::machine::MachineConfig;

use crate::distro::Distro;

/// The version of the configuration format.
pub const CONFIG_VERSION: u32 = 1;

/// The file name a configuration is saved under.
pub const CONFIG_FILE: &str = "zoios-install.json";

/// The file name credentials are saved under.
pub const CREDENTIALS_FILE: &str = "zoios-credentials.json";

/// Everything the installer asks, but secrets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InstallConfig {
    /// The configuration format version.
    #[serde(default = "config_version")]
    pub version: u32,
    /// The distribution this was made for (its id), to catch a configuration
    /// used with another distribution's installer.
    #[serde(default)]
    pub distro: String,
    /// Host name.
    pub hostname: String,
    /// Time zone (`Europe/Berlin`).
    pub timezone: String,
    /// Locale (`en_US.UTF-8`).
    pub locale: String,
    /// Console keymap (`us`).
    pub keymap: String,
    /// Synchronise the clock over the network.
    #[serde(default = "yes")]
    pub ntp: bool,
    /// How the disks are set up.
    #[serde(default)]
    pub disk: Option<DiskConfig>,
    /// The bootloader.
    #[serde(default)]
    pub bootloader: Option<BootloaderConfig>,
    /// The kernel, by name, from those the distribution offers (default:
    /// the distribution's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// The kernel started when that one does not start, by name, or
    /// [`NO_FALLBACK`] (default: the profile's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_kernel: Option<String>,
    /// Swap.
    #[serde(default)]
    pub swap: Swap,
    /// The size of a swap file in GiB (default: [`default_swap_gib`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_size_gib: Option<u64>,
    /// Set the system up to hibernate: a swap file as large as the RAM
    /// (beside zram, when that is the swap), and what the kernel needs to
    /// resume from it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hibernate: bool,
    /// The size and compression of zram, when that is (part of) the swap.
    /// Unset: half
    /// the RAM, at most 8 GiB, with zstd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zram: Option<Zram>,
    /// Networking of the installed system.
    #[serde(default)]
    pub network: Network,
    /// Interfaces made of others: VLANs, bonds and bridges
    /// (`vlan=vlan10:enp1s0`; see [`crate::netlink`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<crate::netlink::Link>,
    /// The HTTP proxy to the internet (`http://proxy.lan:3128`), for the
    /// installation and the installed system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Who answers DNS queries (`quad9`, `cloudflare`, `network` or a list
    /// of servers; unset: the distribution's default). See
    /// [`InstallConfig::dns_choice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<Dns>,
    /// The distribution profile (`minimal`, `server`, ...).
    pub profile: String,
    /// Groups of applications to add, by name, from those the distribution
    /// offers with the profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_groups: Vec<String>,
    /// Privacy and security options turned on, by name, from those the
    /// distribution offers ([`crate::hardening`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardening: Vec<String>,
    /// What the new system shows while it starts, by name, from those the
    /// distribution offers ([`crate::boot_screen`]). Unset: the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_screen: Option<String>,
    /// Which firmware to install.
    #[serde(default)]
    pub firmware: Firmware,
    /// User accounts (their passwords are in [`Credentials`]).
    #[serde(default)]
    pub users: Vec<User>,
    /// The SSH public keys that may log in as root, with or without a root
    /// password.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub root_ssh_keys: Vec<String>,
    /// Leave the user to whoever starts the computer first
    /// ([`crate::first_boot`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_boot_user: bool,
    /// The Active Directory domain to join ([`crate::domain`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<crate::domain::Domain>,
    /// Disks on the network, attached before the disks are looked at
    /// ([`crate::netdisk`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_disks: Vec<crate::netdisk::NetworkDisk>,
    /// The name iSCSI servers know this computer by; unset: a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iscsi_initiator: Option<String>,
    /// Extra packages.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Extra systemd units to enable.
    #[serde(default)]
    pub services: Vec<String>,
    /// Extra registry URLs, beside the distribution's.
    #[serde(default)]
    pub registries: Vec<String>,
    /// When Zoi snapshots `/` (the `snapshots` setting of the new system's
    /// `/etc/zoi/config.yaml`); only a btrfs root with `/.snapshots` has
    /// snapshots. Unset keeps Zoi's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<SnapshotPolicy>,
    /// Read all of a btrfs `/`'s filesystem once a month to find damaged
    /// data (`btrfs-scrub@-.timer`). Unset: yes, with `/` on btrfs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btrfs_scrub: Option<bool>,
    /// Shell commands run in the live system before anything is changed, in
    /// order (kickstart's `%pre`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_commands: Vec<String>,
    /// Shell commands run inside the new system once it is installed, in
    /// order (archinstall's `custom_commands`).
    #[serde(default)]
    pub custom_commands: Vec<String>,
    /// Shell commands run in the live system when the installation fails,
    /// in order (kickstart's `%onerror`), with `ZOIOS_ERROR` saying why and
    /// `ZOIOS_LOG` naming the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_commands: Vec<String>,
    /// Also send the log to this machine as it is written: `host[:port]`,
    /// syslog over TCP (see [`crate::remote_log`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_server: Option<String>,
    /// What the computer does once an installation nobody watches is done.
    /// Unset: nothing, and the new system stays mounted. The guided
    /// installers ask instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<After>,
    /// The user a desktop logs in when the computer starts, without asking
    /// for the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autologin: Option<String>,
    /// Install offline from this package set (or folder of archives): a
    /// path, or `LABEL=<label>[/<subdirectory>]` (see
    /// [`crate::offline`]). Unset downloads from the registries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_packages: Option<String>,
    /// A folder of firmware and kernel modules this machine needs, as
    /// [`InstallConfig::offline_packages`] names one (see
    /// [`crate::drivers`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drivers: Option<String>,
    /// Set up UEFI Secure Boot with the owner's own keys (see
    /// [`crate::secureboot`]). Unset leaves it as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_boot: Option<SecureBootSetup>,
    /// Also make a recovery key for the encrypted disks: a long random
    /// passphrase, shown once when the installation is done (see
    /// [`crate::recovery`]). Without encryption it means nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recovery_key: bool,
    /// A company's certificate (a PEM file, or its URL): the recovery key is
    /// made and left in the new system encrypted for whoever has the
    /// certificate's private key (see [`crate::recovery::escrow`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_key_certificate: Option<String>,
    /// What confines programs. Unset: `SELinux`, or else `AppArmor`, when
    /// the distribution has the feature of that name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_control: Option<AccessControl>,
    /// The firewall guarding the new system.
    #[serde(default, skip_serializing_if = "Firewall::is_default")]
    pub firewall: Firewall,
    /// Reach the new system through Tailscale, and over SSH only through it
    /// (see [`crate::tailscale`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleConfig>,
    /// How the new system looks after itself, where it is not as the profile
    /// says (see [`crate::machine`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineConfig>
}

/// What the computer does after an installation nobody watches
/// (kickstart's `reboot` and `poweroff`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum After {
    /// Restarts, into the new system.
    Reboot,
    /// Turns off.
    Poweroff
}

impl After {
    /// The `systemctl` verb that does it.
    #[must_use]
    pub fn verb(self) -> &'static str {
        match self {
            Self::Reboot => "reboot",
            Self::Poweroff => "poweroff"
        }
    }
}

/// How Secure Boot is set up (`"secure_boot": {...}` in the configuration).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SecureBootSetup {
    /// Enroll the new keys into the firmware when it is in setup mode
    /// (`sbctl enroll-keys`); otherwise they are only created, and the
    /// boot chain signed, ready to be enrolled later.
    #[serde(default = "yes")]
    pub enroll: bool,
    /// Enroll Microsoft's certificates too (`--microsoft`): option ROMs
    /// (graphics cards, network boot) and Windows need them.
    #[serde(default = "yes")]
    pub microsoft: bool,
    /// Start through shim, which firmware with its manufacturer's keys
    /// starts, and have the new key confirmed at the first start
    /// ([`zoi_system::shim`]). The firmware's own keys stay, so `enroll` and
    /// `microsoft` do nothing then.
    #[serde(default)]
    pub shim: bool
}

impl Default for SecureBootSetup {
    fn default() -> Self {
        Self {
            enroll: true,
            microsoft: true,
            shim: false
        }
    }
}

/// The current configuration version.
fn config_version() -> u32 {
    CONFIG_VERSION
}

/// `true`, as a serde default.
fn yes() -> bool {
    true
}

/// How the installation's disks are prepared.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DiskConfig {
    /// Erase a whole disk and lay it out.
    WholeDisk(WholeDisk),
    /// Install beside the systems on a disk, into its largest free space
    /// (UEFI and GPT), sharing its EFI system partition: see
    /// [`crate::beside`]. The options are a whole disk's.
    Beside(WholeDisk),
    /// Use filesystems the user prepared and mounted at the mount point
    /// (archinstall's "pre-mounted configuration").
    PreMounted,
    /// Partitions the user made (in cfdisk), each given a use: see
    /// [`crate::manual`].
    Manual(ManualLayout)
}

/// Partitions made by hand, and what each is for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManualLayout {
    /// The disk they are on.
    pub device: String,
    /// The partitions given a use; the others are left alone.
    #[serde(default)]
    pub partitions: Vec<ManualPartition>,
    /// Encrypt `/` with LUKS2 (it is then formatted); the passphrase is in
    /// [`Credentials`].
    #[serde(default)]
    pub encrypt: bool,
    /// What else unlocks `/` at boot, besides the passphrase.
    #[serde(default)]
    pub unlock: Unlock,
    /// Compress a btrfs `/` and `/home` with zstd.
    #[serde(default = "yes")]
    pub compress: bool,
    /// Replace the system of this distribution on them, keeping `/home`:
    /// LUKS is opened instead of made, and a btrfs `/` keeps `@home` (see
    /// [`crate::reinstall`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_home: bool
}

/// A partition made by hand, given a use.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManualPartition {
    /// `PARTUUID=<uuid>` (stays right when partitions are renumbered) or a
    /// device path (`/dev/sda2`).
    pub partition: String,
    /// What it is for.
    pub mount: ManualMount,
    /// The filesystem of `/`, `/home`, `/var`, `/srv` or a non-FAT `/boot`
    /// (an ESP and an XBOOTLDR `/boot` are FAT, swap is swap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<Filesystem>,
    /// Create the filesystem, erasing what it holds; else use it as it is.
    #[serde(default)]
    pub format: bool,
    /// Format it even though it holds other systems' boot loaders (an ESP).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub format_anyway: bool
}

/// What a partition made by hand is for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ManualMount {
    /// `/`.
    #[serde(rename = "/")]
    Root,
    /// `/boot`: the ESP, an XBOOTLDR partition, or (GRUB) any filesystem.
    #[serde(rename = "/boot")]
    Boot,
    /// `/efi`: the ESP beside an XBOOTLDR `/boot`.
    #[serde(rename = "/efi")]
    Efi,
    /// `/boot/efi`: the ESP, with GRUB.
    #[serde(rename = "/boot/efi")]
    BootEfi,
    /// `/home`.
    #[serde(rename = "/home")]
    Home,
    /// `/var`: logs, caches, databases and Zoi's record of what is
    /// installed. Always formatted, and not beside a btrfs `/`.
    #[serde(rename = "/var")]
    Var,
    /// `/srv`: what a server serves.
    #[serde(rename = "/srv")]
    Srv,
    /// Swap space.
    #[serde(rename = "swap")]
    Swap
}

impl ManualMount {
    /// Every use, in the order offered.
    pub const ALL: [Self; 8] = [
        Self::Root,
        Self::Boot,
        Self::Efi,
        Self::BootEfi,
        Self::Home,
        Self::Var,
        Self::Srv,
        Self::Swap
    ];

    /// Its mount point (`swap` for swap).
    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Root => "/",
            Self::Boot => "/boot",
            Self::Efi => "/efi",
            Self::BootEfi => "/boot/efi",
            Self::Home => "/home",
            Self::Var => "/var",
            Self::Srv => "/srv",
            Self::Swap => "swap"
        }
    }

    /// Whether the partition needs a filesystem chosen.
    #[must_use]
    pub fn takes_filesystem(self) -> bool {
        matches!(self, Self::Root | Self::Home | Self::Var | Self::Srv)
    }
}

impl DiskConfig {
    /// The filesystem `/` gets, when it is known: not one mounted or kept.
    #[must_use]
    pub fn root_filesystem(&self) -> Option<Filesystem> {
        match self {
            Self::Manual(manual) => {
                manual.at(ManualMount::Root).and_then(|p| p.filesystem)
            }
            _ => self.layout().map(|d| d.filesystem)
        }
    }

    /// The layout options, when the installer lays out a disk (erased, or
    /// its free space).
    #[must_use]
    pub fn layout(&self) -> Option<&WholeDisk> {
        match self {
            Self::WholeDisk(disk) | Self::Beside(disk) => Some(disk),
            Self::PreMounted | Self::Manual(_) => None
        }
    }

    /// [`DiskConfig::layout`], to change.
    pub fn layout_mut(&mut self) -> Option<&mut WholeDisk> {
        match self {
            Self::WholeDisk(disk) | Self::Beside(disk) => Some(disk),
            Self::PreMounted | Self::Manual(_) => None
        }
    }
}

/// A whole disk, erased and laid out by the installer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WholeDisk {
    /// The disk (`/dev/nvme0n1`).
    pub device: String,
    /// The root filesystem.
    pub filesystem: Filesystem,
    /// A separate `/home` partition (with btrfs, a subvolume always holds
    /// it instead).
    #[serde(default)]
    pub separate_home: bool,
    /// The size of `/` in GiB when `/home` is separate.
    #[serde(default = "default_root_gib")]
    pub root_size_gib: u64,
    /// Encrypt `/` (and `/home`) with LUKS2; the passphrase is in
    /// [`Credentials`].
    #[serde(default)]
    pub encrypt: bool,
    /// Compress btrfs with zstd (the `compress=zstd` mount option); other
    /// filesystems ignore it.
    #[serde(default = "yes")]
    pub compress: bool,
    /// Put `/` (and a separate `/home`) on LVM logical volumes, in one
    /// physical volume filling the disk (inside LUKS when encrypted).
    #[serde(default)]
    pub lvm: bool,
    /// Make the logical volumes thin: they take room from a shared pool as
    /// it is written, and can be snapshotted cheaply. Only with
    /// [`WholeDisk::lvm`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lvm_thin: bool,
    /// Have the drive encrypt too, or alone, when it can (see
    /// [`crate::opal`]). Only with [`WholeDisk::encrypt`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opal: Option<Opal>,
    /// What else unlocks the LUKS volumes at boot, besides the passphrase.
    #[serde(default)]
    pub unlock: Unlock,
    /// How `device` and [`WholeDisk::raid_disks`] make one: mdadm RAID
    /// under `/` (and a separate `/home`), or btrfs's own RAID1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raid: Option<RaidLevel>,
    /// The other disks of the RAID set, erased and laid out as `device`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raid_disks: Vec<String>,
    /// Another disk, erased, holding `/home` (one partition).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_disk: Option<String>,
    /// Shrink a partition first, to install into the room behind it. Only
    /// with [`DiskConfig::Beside`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shrink: Option<Shrink>
}

impl WholeDisk {
    /// `device` with one plain ext4 `/`.
    #[must_use]
    pub fn plain(device: &str) -> Self {
        Self {
            device: device.to_string(),
            filesystem: Filesystem::Ext4,
            separate_home: false,
            root_size_gib: default_root_gib(),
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
}

/// A partition of another system, made smaller to make room (see
/// [`crate::shrink`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Shrink {
    /// `PARTUUID=<uuid>` or a device path (`/dev/sda3`).
    pub partition: String,
    /// Its new size in GiB.
    pub size_gib: u64
}

/// What part a drive that encrypts itself (TCG OPAL) has in the encryption.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Opal {
    /// The drive encrypts, and the system too.
    WithSoftware,
    /// Only the drive does: faster, and trusting its maker.
    Only
}

impl Opal {
    /// The encryption, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::WithSoftware => "LUKS2 and the drive's own (OPAL)",
            Self::Only => "the drive's own (OPAL), opened through LUKS2"
        }
    }
}

/// A RAID level across several disks.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RaidLevel {
    /// mdadm RAID0: striped, no redundancy.
    Raid0,
    /// mdadm RAID1: mirrored.
    Raid1,
    /// mdadm RAID4: striped, with a disk of parity (one may fail).
    Raid4,
    /// mdadm RAID5: striped, parity spread over the disks (one may fail).
    Raid5,
    /// mdadm RAID6: striped, with double parity (two may fail).
    Raid6,
    /// mdadm RAID10: striped mirrors (four disks or more).
    Raid10,
    /// btrfs's own RAID1 of data and metadata (btrfs only).
    BtrfsRaid1,
    /// A pool whose disks are copies of each other (ZFS only, and its only
    /// one).
    ZfsMirror
}

impl RaidLevel {
    /// Every level, in the order offered.
    pub const ALL: [Self; 8] = [
        Self::Raid1,
        Self::Raid5,
        Self::Raid6,
        Self::Raid10,
        Self::Raid0,
        Self::Raid4,
        Self::BtrfsRaid1,
        Self::ZfsMirror
    ];

    /// The levels a disk with `filesystem` can use, in the order offered.
    #[must_use]
    pub fn offered(filesystem: Filesystem) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|level| match level {
                Self::BtrfsRaid1 => filesystem == Filesystem::Btrfs,
                Self::ZfsMirror => filesystem == Filesystem::Zfs,
                Self::Raid10
                | Self::Raid0
                | Self::Raid1
                | Self::Raid4
                | Self::Raid5
                | Self::Raid6 => filesystem != Filesystem::Zfs
            })
            .collect()
    }

    /// The least disks it takes.
    #[must_use]
    pub fn min_disks(self) -> usize {
        match self {
            Self::Raid6 | Self::Raid10 => 4,
            Self::Raid4 | Self::Raid5 => 3,
            _ => 2
        }
    }

    /// Whether mdadm builds it (else the filesystem does).
    #[must_use]
    pub fn is_md(self) -> bool {
        !matches!(self, Self::BtrfsRaid1 | Self::ZfsMirror)
    }

    /// mdadm's `--level`.
    #[must_use]
    pub fn md_level(self) -> &'static str {
        match self {
            Self::Raid0 => "0",
            Self::Raid1 | Self::BtrfsRaid1 | Self::ZfsMirror => "1",
            Self::Raid4 => "4",
            Self::Raid5 => "5",
            Self::Raid6 => "6",
            Self::Raid10 => "10"
        }
    }

    /// Its name, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Raid0 => "RAID0 (striped, no redundancy)",
            Self::Raid1 => "RAID1 (mirrored)",
            Self::Raid4 => "RAID4 (one disk of parity)",
            Self::Raid5 => "RAID5 (parity: one disk may fail)",
            Self::Raid6 => "RAID6 (double parity: two disks may fail)",
            Self::Raid10 => "RAID10 (striped mirrors)",
            Self::BtrfsRaid1 => "btrfs RAID1 (btrfs mirrors data and metadata)",
            Self::ZfsMirror => "ZFS mirror (every disk holds a copy)"
        }
    }
}

impl ManualLayout {
    /// The partition given `mount`, if one is.
    #[must_use]
    pub fn at(&self, mount: ManualMount) -> Option<&ManualPartition> {
        self.partitions.iter().find(|p| p.mount == mount)
    }

    /// What is wrong with it, without looking at the disk (see
    /// [`crate::manual::validate`] for that).
    fn problems(
        &self,
        credentials: &Credentials,
        distro: &Distro,
        bootloader: Option<&BootloaderConfig>
    ) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.device.starts_with("/dev/") || !plain_path(&self.device) {
            problems.push(format!(
                "'{}' is not a disk device path (/dev/...)",
                self.device
            ));
        }
        for part in &self.partitions {
            if let Some(fs) = part.filesystem.filter(|f| f.is_pool()) {
                problems.push(format!(
                    "{} is only for a disk the installer lays out itself",
                    fs.title()
                ));
            }
            let id = &part.partition;
            let ok = match id.strip_prefix("PARTUUID=") {
                Some(uuid) => {
                    !uuid.is_empty()
                        && uuid
                            .chars()
                            .all(|c| c.is_ascii_hexdigit() || c == '-')
                }
                None => id.starts_with("/dev/") && plain_path(id)
            };
            if !ok {
                problems.push(format!(
                    "'{id}' is neither PARTUUID=<uuid> nor a /dev path"
                ));
            }
            if part.mount.takes_filesystem() && part.filesystem.is_none() {
                problems.push(format!(
                    "choose a filesystem for {}",
                    part.mount.path()
                ));
            }
        }
        let roots = self
            .partitions
            .iter()
            .filter(|p| p.mount == ManualMount::Root)
            .count();
        if roots != 1 {
            problems.push(
                "give exactly one partition the mount point /".to_string()
            );
        }
        for mount in ManualMount::ALL {
            if mount != ManualMount::Swap
                && self.partitions.iter().filter(|p| p.mount == mount).count()
                    > 1
            {
                problems.push(format!(
                    "{} is given to more than one partition",
                    mount.path()
                ));
            }
        }
        if let Some(var) = self.at(ManualMount::Var) {
            if !var.format {
                problems.push(
                    "/var must be formatted: it records which packages are \
                     installed, and those of an old system are not"
                        .to_string()
                );
            }
            if self
                .at(ManualMount::Root)
                .is_some_and(|p| p.filesystem == Some(Filesystem::Btrfs))
            {
                problems.push(
                    "/var cannot be a partition of its own beside a btrfs /, \
                     whose snapshots would leave out what is installed: \
                     choose another filesystem for /, or keep /var on it"
                        .to_string()
                );
            }
        }
        let mut ids: Vec<&str> = self
            .partitions
            .iter()
            .map(|p| p.partition.as_str())
            .collect();
        ids.sort_unstable();
        if ids.windows(2).any(|w| w.first() == w.get(1)) {
            problems.push("a partition is given two uses".to_string());
        }
        if self.encrypt {
            if credentials
                .encryption_password
                .as_deref()
                .is_none_or(str::is_empty)
            {
                problems.push("disk encryption needs a passphrase".to_string());
            }
            if !self.keep_home
                && self.at(ManualMount::Root).is_some_and(|p| !p.format)
            {
                problems.push(
                    "encrypting / formats it: set it to be formatted"
                        .to_string()
                );
            }
            if bootloader.is_some_and(|b| b.kind == Bootloader::Grub)
                && self.at(ManualMount::Boot).is_none()
            {
                problems.push(
                    "GRUB cannot read /boot from an encrypted /: give a \
                     partition the mount point /boot, or choose systemd-boot"
                        .to_string()
                );
            }
        }
        if let Some(feature) = self.unlock.feature() {
            if !self.encrypt {
                problems.push(format!("{feature} unlocking needs encryption"));
            }
            if !distro.features.contains_key(feature) {
                problems.push(format!(
                    "{} does not support {feature} unlocking",
                    distro.name
                ));
            }
        }
        problems
    }
}

impl WholeDisk {
    /// Whether GRUB could not read a `/boot` inside `/`: it is encrypted, on
    /// a thin LVM volume, or in a pool (ZFS, of which GRUB only knows old
    /// versions, or Stratis).
    #[must_use]
    pub fn hides_boot_from_grub(&self) -> bool {
        self.encrypt
            || self.filesystem.is_pool()
            || crate::disk_checks::on_thin_lvm(self)
    }

    /// Every disk it erases: `device`, the RAID set's others and the
    /// `/home` disk.
    #[must_use]
    pub fn disks(&self) -> Vec<&str> {
        let mut disks = vec![self.device.as_str()];
        disks.extend(self.raid_disks.iter().map(String::as_str));
        disks.extend(self.home_disk.as_deref());
        disks
    }

    /// What is wrong with its RAID set and `/home` disk.
    fn multi_disk_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let disks = self.disks();
        for disk in &disks {
            if !disk.starts_with("/dev/") || !plain_path(disk) {
                problems.push(format!("'{disk}' is not a disk device path"));
            }
        }
        let mut unique = disks.clone();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() != disks.len() {
            problems.push("each disk can only be used once".to_string());
        }
        match self.raid {
            Some(level) => {
                let count = 1 + self.raid_disks.len();
                if count < level.min_disks() {
                    problems.push(format!(
                        "{} needs {} disks or more",
                        level.label(),
                        level.min_disks()
                    ));
                }
                if level == RaidLevel::BtrfsRaid1 {
                    if self.filesystem != Filesystem::Btrfs {
                        problems.push("btrfs RAID1 needs btrfs".to_string());
                    }
                    if self.lvm {
                        problems.push(
                            "btrfs RAID1 and LVM do not go together"
                                .to_string()
                        );
                    }
                }
            }
            None if !self.raid_disks.is_empty() => {
                problems.push("choose a RAID level for the disks".to_string());
            }
            None => {}
        }
        let zfs = self.filesystem == Filesystem::Zfs;
        if self
            .raid
            .is_some_and(|l| (l == RaidLevel::ZfsMirror) != zfs)
        {
            problems.push(
                if zfs {
                    "ZFS mirrors the disks itself: choose a ZFS mirror"
                } else {
                    "a ZFS mirror needs ZFS"
                }
                .to_string()
            );
        }
        let pool = self.filesystem.is_pool();
        let title = self.filesystem.title();
        if pool && self.lvm {
            problems.push(format!(
                "{title} divides the disk itself: it does not go on LVM"
            ));
        }
        if pool && self.home_disk.is_some() {
            problems.push(format!(
                "{title} keeps /home in the same pool as /, not on another \
                 disk"
            ));
        }
        if self.lvm_thin && !self.lvm {
            problems.push("thin volumes need LVM".to_string());
        }
        if self.home_disk.is_some() && self.separate_home {
            problems.push(
                "/home is either on its own disk or a partition, not both"
                    .to_string()
            );
        }
        problems
    }
}

/// What unlocks the LUKS volumes at boot. The passphrase always can, as a
/// fallback.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum Unlock {
    /// The passphrase, typed at boot.
    #[default]
    Passphrase,
    /// This machine's TPM2, sealed to the Secure Boot state (PCR 7).
    Tpm2,
    /// A FIDO2 security key, plugged in during the installation.
    Fido2
}

impl Unlock {
    /// The distribution feature (packages) it needs, and the
    /// `rd.luks.options` it adds; `None` for the passphrase.
    #[must_use]
    pub fn feature(self) -> Option<&'static str> {
        match self {
            Self::Passphrase => None,
            Self::Tpm2 => Some("tpm2"),
            Self::Fido2 => Some("fido2")
        }
    }

    /// The `systemd-cryptenroll` arguments enrolling it.
    #[must_use]
    pub fn enroll_args(self) -> &'static [&'static str] {
        match self {
            Self::Passphrase => &[],
            Self::Tpm2 => &["--tpm2-device=auto", "--tpm2-pcrs=7"],
            Self::Fido2 => &["--fido2-device=auto"]
        }
    }

    /// The crypttab option unlocking with it.
    #[must_use]
    pub fn crypttab_option(self) -> Option<&'static str> {
        match self {
            Self::Passphrase => None,
            Self::Tpm2 => Some("tpm2-device=auto"),
            Self::Fido2 => Some("fido2-device=auto")
        }
    }

    /// Its name, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Passphrase => "the passphrase",
            Self::Tpm2 => "the TPM2 (PCR 7), or the passphrase",
            Self::Fido2 => "a FIDO2 security key, or the passphrase"
        }
    }
}

/// The default size of `/` beside a separate `/home`.
fn default_root_gib() -> u64 {
    40
}

/// A filesystem the installer can create.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Filesystem {
    /// ext4.
    Ext4,
    /// btrfs, with subvolumes for `/`, `/home`, `/var/log`, `/var/cache`,
    /// `/.snapshots` and the data a rollback leaves alone
    /// ([`crate::disk::BTRFS_SUBVOLUMES`]), compressed with zstd unless
    /// [`WholeDisk::compress`] is off.
    Btrfs,
    /// XFS.
    Xfs,
    /// F2FS, for flash storage.
    F2fs,
    /// ZFS, in a pool with datasets for `/`, `/home`, `/var/log` and
    /// `/var/cache`, compressed with zstd unless [`WholeDisk::compress`] is
    /// off. Only on a disk the installer lays out itself, and with a
    /// distribution that has the `zfs` feature.
    Zfs,
    /// Stratis, in a pool with XFS filesystems for `/` and `/home` that
    /// share its room. Only on a disk the installer lays out itself, and
    /// with a distribution that has the `stratis` feature.
    Stratis
}

impl Filesystem {
    /// The filesystems of one partition, in the order they are offered, the
    /// one suggested first: all but the pools (see
    /// [`Filesystem::offered`]).
    pub const ALL: [Self; 4] = [Self::Btrfs, Self::Ext4, Self::Xfs, Self::F2fs];

    /// The one suggested for a new partition at `mount`: btrfs, but ext4 for
    /// `/boot`, which every bootloader reads and GRUB can write.
    #[must_use]
    pub fn suggested(mount: ManualMount) -> Self {
        if mount == ManualMount::Boot {
            Self::Ext4
        } else {
            Self::Btrfs
        }
    }

    /// The filesystems offered for a disk the installer lays out, with
    /// `distro`.
    #[must_use]
    pub fn offered(distro: &Distro) -> Vec<Self> {
        let mut list = Self::ALL.to_vec();
        for pool in [Self::Zfs, Self::Stratis] {
            if distro.features.contains_key(pool.name()) {
                list.push(pool);
            }
        }
        list
    }

    /// Whether the installer makes a pool of its own for it (ZFS or
    /// Stratis): only on a disk it lays out itself, with systemd-boot or
    /// Limine, and without LVM, a swap file or another disk for `/home`.
    #[must_use]
    pub fn is_pool(self) -> bool {
        matches!(self, Self::Zfs | Self::Stratis)
    }

    /// Whether it can compress what is written.
    #[must_use]
    pub fn compresses(self) -> bool {
        matches!(self, Self::Btrfs | Self::Zfs)
    }

    /// Its name as its project writes it.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Xfs => "XFS",
            Self::F2fs => "F2FS",
            Self::Zfs => "ZFS",
            Self::Stratis => "Stratis",
            other => other.name()
        }
    }

    /// Whether it keeps `/home` apart from `/` by itself, in subvolumes,
    /// datasets or a pool, so no partition is made for it.
    #[must_use]
    pub fn divides_itself(self) -> bool {
        matches!(self, Self::Btrfs | Self::Zfs | Self::Stratis)
    }

    /// Its name and what it brings, for lists.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Btrfs => "btrfs (subvolumes, compression, snapshots)",
            Self::Zfs => "ZFS (datasets, compression, checksums)",
            Self::Stratis => "Stratis (XFS in a pool that shares its room)",
            other => other.name()
        }
    }

    /// Its name in `/etc/fstab` and for the distribution's feature packages.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ext4 => "ext4",
            Self::Btrfs => "btrfs",
            Self::Xfs => "xfs",
            Self::F2fs => "f2fs",
            Self::Zfs => "zfs",
            Self::Stratis => "stratis"
        }
    }
}

/// The `fallback_kernel` of a system that has none.
pub const NO_FALLBACK: &str = "none";

/// A bootloader the installer can set up.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Bootloader {
    /// systemd-boot (UEFI only), with the ESP at `/boot`.
    SystemdBoot,
    /// GRUB, for BIOS or UEFI (with the ESP at `/boot/efi`).
    Grub,
    /// Limine, for BIOS or UEFI, with a FAT `/boot` (the ESP on UEFI).
    Limine
}

impl Bootloader {
    /// Its `bootloader({ type = ... })` name in `system.lua`.
    #[must_use]
    pub fn system_lua_type(self) -> &'static str {
        match self {
            Self::SystemdBoot => "systemd-boot",
            Self::Grub => "grub2",
            Self::Limine => "limine"
        }
    }

    /// Its name, shown to people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemdBoot => "systemd-boot",
            Self::Grub => "GRUB",
            Self::Limine => "Limine"
        }
    }

    /// The bootloader a new system gets unless one is chosen: the
    /// profile's (`preferred`) when it can boot this machine (`uefi`) and
    /// disk, otherwise systemd-boot on UEFI and GRUB on BIOS. When GRUB
    /// cannot read the `/boot` inside `/` (`hidden_boot`: an encrypted disk,
    /// ZFS or Stratis), it gets systemd-boot (UEFI) or Limine (BIOS) instead.
    #[must_use]
    pub fn default_for(
        preferred: Option<Self>,
        uefi: bool,
        hidden_boot: bool
    ) -> Self {
        let fits = |kind: Self| match kind {
            Self::SystemdBoot => uefi,
            Self::Grub => !hidden_boot,
            Self::Limine => true
        };
        match preferred {
            Some(kind) if fits(kind) => kind,
            _ if uefi => Self::SystemdBoot,
            _ if hidden_boot => Self::Limine,
            _ => Self::Grub
        }
    }
}

/// The bootloader and how it is installed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BootloaderConfig {
    /// Which bootloader.
    #[serde(rename = "type")]
    pub kind: Bootloader,
    /// Install to the removable-media path (`EFI/BOOT/BOOTX64.EFI`) without
    /// an EFI boot entry, for firmware that forgets entries or a disk that
    /// moves between machines.
    #[serde(default)]
    pub removable: bool,
    /// Seconds the boot menu waits.
    #[serde(default)]
    pub timeout: Option<u32>,
    /// Boot unified kernel images (systemd-boot only), which Zoi rebuilds
    /// with `ukify` on every kernel, initramfs or command line change.
    #[serde(default)]
    pub uki: bool
}

/// Swap.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum Swap {
    /// Compressed swap in RAM (zram-generator), half the RAM up to 8 GiB.
    #[default]
    Zram,
    /// A swap file: `/swapfile`, or on btrfs `/swap/swapfile` in an `@swap`
    /// subvolume (so snapshots leave it out).
    File,
    /// Both: the swap file is used once zram is full.
    #[serde(rename = "zram-and-file")]
    ZramAndFile,
    /// No swap.
    None
}

impl Swap {
    /// Its name, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Zram => "zram (compressed, in RAM)",
            Self::File => "swap file",
            Self::ZramAndFile => "zram and a swap file",
            Self::None => "none"
        }
    }

    /// Whether zram is (part of) it.
    #[must_use]
    pub fn has_zram(self) -> bool {
        matches!(self, Self::Zram | Self::ZramAndFile)
    }

    /// Whether a swap file is (part of) it, hibernation aside
    /// ([`InstallConfig::has_swap_file`]).
    #[must_use]
    pub fn has_file(self) -> bool {
        matches!(self, Self::File | Self::ZramAndFile)
    }
}

/// How zram is set up.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(deny_unknown_fields)]
pub struct Zram {
    /// How much memory it can take in, uncompressed, in GiB. Unset: half
    /// the RAM, at most 8 GiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_gib: Option<u64>,
    /// How it is compressed.
    #[serde(default)]
    pub algorithm: ZramAlgorithm
}

impl Zram {
    /// zram-generator's configuration. The priority is its default, written
    /// out: a swap file has none in `/etc/fstab`, which the kernel takes for
    /// less than any given, so zram is filled first.
    #[must_use]
    pub fn generator_conf(self) -> String {
        format!(
            "[zram0]\nzram-size = {}\ncompression-algorithm = \
             {}\nswap-priority = 100\n",
            self.size_gib.map_or_else(
                || "min(ram / 2, 8192)".to_string(),
                |gib| gib.saturating_mul(1024).to_string()
            ),
            self.algorithm.name()
        )
    }

    /// It, for people: `4 GiB, lz4`.
    #[must_use]
    pub fn label(self) -> String {
        format!(
            "{}, {}",
            self.size_gib.map_or_else(
                || "half the RAM, up to 8 GiB".to_string(),
                |gib| format!("{gib} GiB")
            ),
            self.algorithm.name()
        )
    }
}

/// How zram compresses.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "kebab-case")]
pub enum ZramAlgorithm {
    /// zstd: holds the most.
    #[default]
    Zstd,
    /// LZ4: the fastest, holds less.
    Lz4,
    /// LZO-RLE: between them.
    LzoRle
}

impl ZramAlgorithm {
    /// Every algorithm, in the order offered.
    pub const ALL: [Self; 3] = [Self::Zstd, Self::Lz4, Self::LzoRle];

    /// The kernel's name for it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Lz4 => "lz4",
            Self::LzoRle => "lzo-rle"
        }
    }

    /// It and what it is good for.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Zstd => "zstd (holds the most)",
            Self::Lz4 => "lz4 (the fastest, holds less)",
            Self::LzoRle => "lzo-rle (between them)"
        }
    }
}

/// The firewall guarding the new system.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum Firewall {
    /// firewalld, as the distribution's profiles set it up.
    #[default]
    Firewalld,
    /// ufw instead, refusing what comes in but SSH when its server runs.
    Ufw
}

impl Firewall {
    /// Every firewall, in the order offered.
    pub const ALL: [Self; 2] = [Self::Firewalld, Self::Ufw];

    /// Its name, which is also that of the distribution's feature.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Firewalld => "firewalld",
            Self::Ufw => "ufw"
        }
    }

    /// Its systemd unit.
    #[must_use]
    pub fn unit(self) -> &'static str {
        match self {
            Self::Firewalld => "firewalld.service",
            Self::Ufw => "ufw.service"
        }
    }

    /// Whether it is the default (left out of the configuration).
    #[must_use]
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether `distro` lets one choose between them.
    #[must_use]
    pub fn offered(distro: &Distro) -> bool {
        Self::ALL
            .iter()
            .all(|f| distro.features.contains_key(f.name()))
    }
}

/// The default swap file size in GiB for `memory_kib` of RAM: as much as
/// the RAM, between 1 and 8 GiB.
#[must_use]
pub fn default_swap_gib(memory_kib: u64) -> u64 {
    memory_kib.div_ceil(1024 * 1024).clamp(1, 8)
}

/// Why a system on F2FS cannot hibernate.
pub(crate) const F2FS_HIBERNATION: &str =
    "hibernation does not work with / on F2FS, which moves the swap file when \
     it is turned on: choose another filesystem";

/// Why a system on `disk` cannot hibernate, if so. It has to find its swap
/// file where it was, and the disk as it left it.
fn no_hibernation(disk: &DiskConfig) -> Option<&'static str> {
    if disk.root_filesystem() == Some(Filesystem::F2fs) {
        return Some(F2FS_HIBERNATION);
    }
    // Writing the image to a swap file that a snapshot shares changes the
    // pool's metadata after the memory was saved.
    disk.layout()
        .is_some_and(|d| d.lvm && d.lvm_thin)
        .then_some(
            "hibernation does not work on thin LVM volumes, whose pool would \
             change while the memory is saved: turn one of them off"
        )
}

/// The swap file size in GiB to hibernate with `memory_kib` of RAM: all of
/// it, so that a machine with its memory full still can.
#[must_use]
pub fn hibernation_gib(memory_kib: u64) -> u64 {
    memory_kib.div_ceil(1024 * 1024).max(1)
}

/// Networking of the installed system.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Network {
    /// systemd-networkd with DHCP, and iwd for Wi-Fi (Wi-Fi networks the live
    /// system knows are copied).
    #[default]
    Networkd,
    /// `NetworkManager` (`nmcli`).
    NetworkManager,
    /// A fixed address on one interface, with systemd-networkd.
    Static(StaticNetwork),
    /// Nothing; configure it after booting.
    None
}

impl From<crate::distro::ProfileNetwork> for Network {
    fn from(network: crate::distro::ProfileNetwork) -> Self {
        match network {
            crate::distro::ProfileNetwork::Networkd => Self::Networkd,
            crate::distro::ProfileNetwork::Networkmanager => {
                Self::NetworkManager
            }
            crate::distro::ProfileNetwork::None => Self::None
        }
    }
}

/// A fixed network configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StaticNetwork {
    /// The interface (`enp1s0`).
    pub interface: String,
    /// Address with prefix length (`192.168.1.15/24`).
    pub address: String,
    /// Default gateway.
    #[serde(default)]
    pub gateway: Option<String>,
    /// DNS servers.
    #[serde(default)]
    pub dns: Vec<String>
}

/// Which firmware to install.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum Firmware {
    /// What this machine's devices and CPU need.
    #[default]
    Detect,
    /// Firmware for every supported device, for a disk that may move.
    All,
    /// None, as for a virtual machine.
    None
}

/// A user account.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct User {
    /// Login name.
    pub name: String,
    /// May use sudo (member of `wheel`).
    #[serde(default)]
    pub sudo: bool,
    /// Login shell (`/usr/bin/bash` when unset).
    #[serde(default)]
    pub shell: Option<String>,
    /// Supplementary groups besides `wheel` (`video`, `docker`); a group no
    /// package creates is created.
    #[serde(default)]
    pub groups: Vec<String>,
    /// The person's name, shown on login screens (the login name when
    /// unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_name: Option<String>,
    /// SSH public keys that may log in as this user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_keys: Vec<String>
}

/// What stands for the password hash of an account that is locked on purpose,
/// because something else lets its user in later (cloud-init, a first start
/// that asks for the password).
pub const LOCKED: &str = "!";

/// Passwords: hashes for accounts, the passphrase for disk encryption.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    /// The root password's hash (yescrypt); `None` leaves root locked.
    #[serde(default)]
    pub root_password_hash: Option<String>,
    /// Each user's password hash, by login name; [`LOCKED`] is an account
    /// that has none on purpose.
    #[serde(default)]
    pub users: BTreeMap<String, String>,
    /// The disk encryption passphrase.
    #[serde(default)]
    pub encryption_password: Option<String>,
    /// A second passphrase that also opens the encrypted disks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_passphrase: Option<String>,
    /// The password of the account joining the domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_password: Option<String>,
    /// The password of the user names in [`InstallConfig::network_disks`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_disk_password: Option<String>,
    /// The one-time password the new Secure Boot key is confirmed with at the
    /// first start, with [`SecureBootSetup::shim`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mok_password: Option<String>,
    /// The key that lets the computer into the Tailscale network, with
    /// [`InstallConfig::tailscale`]. Without one a link does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_key: Option<String>
}

impl Credentials {
    /// Whether the user `name` has a password; an empty hash is none.
    #[must_use]
    pub fn has_password(&self, name: &str) -> bool {
        self.users.get(name).is_some_and(|hash| !hash.is_empty())
    }

    /// The root password's hash; an empty one is none.
    #[must_use]
    pub fn root_hash(&self) -> Option<&str> {
        self.root_password_hash.as_deref().filter(|h| !h.is_empty())
    }

    /// The hash of the password of the user `name`; an empty one is none.
    #[must_use]
    pub fn user_hash(&self, name: &str) -> Option<&str> {
        self.users
            .get(name)
            .map(String::as_str)
            .filter(|h| !h.is_empty())
    }

    /// Whether the user `name` is locked on purpose ([`LOCKED`]).
    #[must_use]
    pub fn is_locked(&self, name: &str) -> bool {
        self.user_hash(name) == Some(LOCKED)
    }
}

impl InstallConfig {
    /// A configuration with `distro`'s defaults and nothing chosen yet.
    #[must_use]
    pub fn defaults(distro: &Distro) -> Self {
        Self {
            version: CONFIG_VERSION,
            distro: distro.id.clone(),
            hostname: distro.defaults.hostname.clone(),
            timezone: distro.defaults.timezone.clone(),
            locale: distro.defaults.locale.clone(),
            keymap: distro.defaults.keymap.clone(),
            ntp: true,
            disk: None,
            bootloader: None,
            kernel: None,
            fallback_kernel: None,
            swap: Swap::default(),
            swap_size_gib: None,
            zram: None,
            hibernate: false,
            network: distro
                .default_profile
                .as_deref()
                .or_else(|| distro.profiles.first().map(|p| p.name.as_str()))
                .and_then(|name| distro.network_of(name))
                .unwrap_or_default(),
            links: Vec::new(),
            proxy: None,
            dns: None,
            profile: distro
                .default_profile
                .clone()
                .or_else(|| distro.profiles.first().map(|p| p.name.clone()))
                .unwrap_or_default(),
            app_groups: Vec::new(),
            hardening: Vec::new(),
            boot_screen: None,
            firmware: Firmware::default(),
            users: Vec::new(),
            root_ssh_keys: Vec::new(),
            first_boot_user: false,
            domain: None,
            network_disks: Vec::new(),
            iscsi_initiator: None,
            packages: Vec::new(),
            services: Vec::new(),
            registries: Vec::new(),
            snapshots: None,
            btrfs_scrub: None,
            pre_commands: Vec::new(),
            custom_commands: Vec::new(),
            error_commands: Vec::new(),
            log_server: None,
            after: None,
            autologin: None,
            offline_packages: None,
            drivers: None,
            secure_boot: None,
            firewall: Firewall::default(),
            tailscale: None,
            machine: None,
            recovery_key: false,
            recovery_key_certificate: None,
            access_control: None
        }
    }

    /// Chooses `profile`: with the network it wants, and without the
    /// application groups and the privacy and security options that are not
    /// for it. Choosing the same one again keeps the network, which may have
    /// been set up since.
    pub fn choose_profile(&mut self, distro: &Distro, profile: &str) {
        let changed = self.profile != profile;
        self.profile = profile.to_string();
        if changed && let Some(network) = distro.network_of(profile) {
            self.network = network;
        }
        self.app_groups.retain(|name| {
            distro.app_groups_for(profile).any(|g| g.name == *name)
        });
        if !crate::machine::offers_charge_limit(self, distro) {
            crate::machine::limit_charge(self, false);
        }
        let mut hardening = std::mem::take(&mut self.hardening);
        hardening.retain(|name| {
            distro
                .hardening
                .iter()
                .find(|h| h.name == *name)
                .is_none_or(|h| h.obstacle(self, distro).is_none())
        });
        self.hardening = hardening;
    }

    /// Adds the application group `name`, or takes it out.
    pub fn toggle_app_group(&mut self, name: &str) {
        if self.app_groups.iter().any(|g| g == name) {
            self.app_groups.retain(|g| g != name);
        } else {
            self.app_groups.push(name.to_string());
        }
    }

    /// The titles of the application groups chosen.
    #[must_use]
    pub fn app_group_titles(&self, distro: &Distro) -> Vec<String> {
        distro
            .app_groups
            .iter()
            .filter(|g| self.app_groups.contains(&g.name))
            .map(|g| g.title().to_string())
            .collect()
    }

    /// The kernel started when the chosen one does not start: as
    /// configured, else the profile's. `None` when it is turned off, or the
    /// same as the chosen kernel.
    #[must_use]
    pub fn fallback_kernel<'a>(
        &self,
        distro: &'a Distro
    ) -> Option<&'a crate::distro::Kernel> {
        let name = self.fallback_kernel.as_deref().or_else(|| {
            distro.profile(&self.profile)?.fallback_kernel.as_deref()
        })?;
        let chosen = distro.chosen_kernel(self.kernel.as_deref());
        distro
            .kernel(name)
            .filter(|kernel| chosen.is_none_or(|c| c.name != kernel.name))
    }

    /// The bootloader the installers set up unless one is chosen:
    /// [`Bootloader::default_for`] this configuration's profile and disk,
    /// with a 3 second menu and no unified kernel images.
    #[must_use]
    pub fn default_bootloader(
        &self,
        distro: &Distro,
        uefi: bool
    ) -> BootloaderConfig {
        let hidden_boot = match &self.disk {
            Some(DiskConfig::WholeDisk(d) | DiskConfig::Beside(d)) => {
                d.hides_boot_from_grub()
            }
            Some(DiskConfig::Manual(m)) => m.encrypt,
            Some(DiskConfig::PreMounted) | None => false
        };
        let kind = Bootloader::default_for(
            distro.profile(&self.profile).and_then(|p| p.bootloader),
            uefi,
            hidden_boot
        );
        BootloaderConfig {
            kind,
            removable: false,
            timeout: Some(3),
            uki: false
        }
    }

    /// What confines programs in the installed system: as configured, else
    /// the first that `distro` has.
    #[must_use]
    pub fn access_control(&self, distro: &Distro) -> AccessControl {
        self.access_control.unwrap_or_else(|| {
            distro
                .access_controls()
                .first()
                .copied()
                .unwrap_or(AccessControl::Off)
        })
    }

    /// Who answers the installed system's DNS queries: as configured, else
    /// `distro`'s default. The servers given with a fixed address are asked
    /// instead of either, and a system without a network set up is left
    /// without a choice.
    #[must_use]
    pub fn dns_choice(&self, distro: &Distro) -> Dns {
        match &self.network {
            Network::None => Dns::Network,
            Network::Static(net) if !net.dns.is_empty() => Dns::Network,
            _ => self
                .dns
                .clone()
                .unwrap_or_else(|| distro.defaults.dns.clone())
        }
    }

    /// Whether the installer encrypts the disk, or opens and keeps one
    /// encrypted before, so that it can add a recovery key.
    #[must_use]
    pub fn encrypts(&self) -> bool {
        match &self.disk {
            Some(DiskConfig::Manual(m)) => m.encrypt,
            Some(d) => d.layout().is_some_and(|w| w.encrypt),
            None => false
        }
    }

    /// What unlocks the encrypted disk at boot, besides the passphrase.
    #[must_use]
    pub fn unlock(&self) -> Unlock {
        match &self.disk {
            Some(DiskConfig::Manual(m)) => m.unlock,
            Some(d) => d.layout().map_or(Unlock::Passphrase, |w| w.unlock),
            None => Unlock::Passphrase
        }
    }

    /// The size of the swap file in GiB on a machine with `memory_kib` of
    /// RAM, when there is one.
    #[must_use]
    pub fn swap_file_gib(&self, memory_kib: u64) -> Option<u64> {
        self.has_swap_file().then(|| {
            self.swap_size_gib.unwrap_or_else(|| {
                if self.hibernate {
                    hibernation_gib(memory_kib)
                } else {
                    default_swap_gib(memory_kib)
                }
            })
        })
    }

    /// Whether the new system runs an SSH server: its profile's, one the
    /// user enables, or the one reached through Tailscale.
    #[must_use]
    pub fn runs_ssh(&self, distro: &Distro) -> bool {
        self.tailscale.as_ref().is_some_and(|t| t.ssh_only)
            || distro
                .profile(&self.profile)
                .into_iter()
                .flat_map(|p| &p.services)
                .chain(&self.services)
                .any(|unit| matches!(unit.as_str(), "sshd.service" | "sshd"))
    }

    /// Whether somebody can administer the new system: root with a password
    /// or by SSH key, a user with sudo and a password (which sudo asks for),
    /// or the one made at the first start. A user with sudo who is locked on
    /// purpose ([`LOCKED`]) counts: whoever wrote that knows.
    #[must_use]
    pub fn has_administrator(
        &self,
        credentials: &Credentials,
        distro: &Distro
    ) -> bool {
        credentials.root_hash().is_some()
            || self
                .users
                .iter()
                .any(|u| u.sudo && credentials.user_hash(&u.name).is_some())
            || self.first_boot_user
            || (!self.root_ssh_keys.is_empty() && self.runs_ssh(distro))
    }

    /// Whether the new system has a swap file: its swap, or to hibernate.
    #[must_use]
    pub fn has_swap_file(&self) -> bool {
        self.swap.has_file() || self.hibernate
    }

    /// Why the system cannot be started through shim.
    fn shim_problems(
        &self,
        credentials: &Credentials,
        distro: &Distro
    ) -> Vec<String> {
        use crate::secureboot::{ShimOffer, mok_password_problem};

        let mut problems = Vec::new();
        match ShimOffer::new(self, distro) {
            ShimOffer::Unknown => problems.push(format!(
                "{} does not support Secure Boot through shim (its definition \
                 has no 'shim' feature)",
                distro.name
            )),
            ShimOffer::Refused(why) => problems
                .push(format!("{why}: choose another bootloader, or no shim")),
            ShimOffer::Offered => {}
        }
        let password = credentials.mok_password.as_deref().unwrap_or_default();
        problems.extend(mok_password_problem(password).map(str::to_string));
        problems
    }

    /// The time zone, locale, keymap and services that cannot be the name of
    /// one. Whether this system has the first three is checked apart
    /// ([`crate::review::Machine::with_disk_details`]).
    fn name_problems(&self) -> Vec<String> {
        let plain = |text: &str, others: &str| {
            !text.is_empty()
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || others.contains(c))
        };
        let mut problems = Vec::new();
        if !plain(&self.timezone, "/_+-")
            || self.timezone.starts_with('/')
            || self.timezone.ends_with('/')
        {
            problems.push(format!(
                "'{}' is not a time zone, as Europe/Berlin is",
                self.timezone
            ));
        }
        if !plain(&self.locale, "_.@-") {
            problems.push(format!(
                "'{}' is not a locale, as en_US.UTF-8 is",
                self.locale
            ));
        }
        if !plain(&self.keymap, "_.-") {
            problems.push(format!(
                "'{}' is not a keyboard layout, as us is",
                self.keymap
            ));
        }
        for unit in &self.services {
            if !plain(unit, ":_.\\@-") || unit.starts_with('-') {
                problems.push(format!(
                    "'{unit}' is not a service, as sshd.service is"
                ));
            }
        }
        problems
    }

    /// What is missing or contradictory before installing; empty when it
    /// can be installed. `uefi` is whether this machine booted with UEFI.
    #[must_use]
    pub fn problems(
        &self,
        credentials: &Credentials,
        distro: &Distro,
        uefi: bool
    ) -> Vec<String> {
        let mut problems = Vec::new();
        if !valid_hostname(&self.hostname) {
            problems.push(format!(
                "the host name '{}' must be 1-63 letters, digits or -, not \
                 starting or ending with -",
                self.hostname
            ));
        }
        problems.extend(self.name_problems());
        match &self.disk {
            None => problems.push("choose how to set up the disk".to_string()),
            Some(
                config @ (DiskConfig::WholeDisk(disk)
                | DiskConfig::Beside(disk))
            ) => {
                if matches!(config, DiskConfig::Beside(_)) && !uefi {
                    problems.push(
                        "installing beside other systems needs a machine \
                         started with UEFI"
                            .to_string()
                    );
                }
                if matches!(config, DiskConfig::Beside(_))
                    && (disk.raid.is_some() || disk.home_disk.is_some())
                {
                    problems.push(
                        "installing beside other systems uses one disk: no \
                         RAID or /home disk"
                            .to_string()
                    );
                }
                if matches!(config, DiskConfig::WholeDisk(_))
                    && disk.shrink.is_some()
                {
                    problems.push(
                        "a partition is only shrunk to install beside it: \
                         erasing the disk needs no room"
                            .to_string()
                    );
                }
                problems.extend(disk.multi_disk_problems());
                if !disk.device.starts_with("/dev/")
                    || !plain_path(&disk.device)
                {
                    problems.push(format!(
                        "'{}' is not a disk device path (/dev/...)",
                        disk.device
                    ));
                }
                if disk.encrypt
                    && credentials
                        .encryption_password
                        .as_deref()
                        .is_none_or(str::is_empty)
                {
                    problems
                        .push("disk encryption needs a passphrase".to_string());
                }
                if disk.encrypt
                    && self
                        .bootloader
                        .as_ref()
                        .is_some_and(|b| b.kind == Bootloader::Grub)
                {
                    problems.push(
                        "an encrypted disk needs systemd-boot or Limine: GRUB \
                         would have to read /boot from the encrypted partition"
                            .to_string()
                    );
                }
                problems.extend(self.bootloader.as_ref().and_then(|b| {
                    crate::disk_checks::thin_lvm_with_grub(disk, b.kind)
                }));
                if disk.filesystem.is_pool() {
                    let title = disk.filesystem.title();
                    let feature = disk.filesystem.name();
                    if !distro.features.contains_key(feature) {
                        problems.push(format!(
                            "{} does not support {title} (its definition has \
                             no '{feature}' feature)",
                            distro.name
                        ));
                    }
                    if self
                        .bootloader
                        .as_ref()
                        .is_some_and(|b| b.kind == Bootloader::Grub)
                    {
                        problems.push(format!(
                            "{title} needs systemd-boot or Limine: GRUB \
                             cannot read /boot from it"
                        ));
                    }
                    if self.has_swap_file() {
                        problems.push(format!(
                            "{title} takes no swap file: use zram without \
                             hibernation, or no swap"
                        ));
                    }
                }
                if disk.opal.is_some() {
                    if !disk.encrypt {
                        problems.push(
                            "a drive encrypting itself needs disk encryption"
                                .to_string()
                        );
                    }
                    if disk.raid.is_some_and(RaidLevel::is_md) {
                        problems.push(
                            "drives cannot encrypt a RAID array themselves"
                                .to_string()
                        );
                    }
                }
                if let Some(feature) = disk.unlock.feature() {
                    if !disk.encrypt {
                        problems.push(format!(
                            "{feature} unlocking needs disk encryption"
                        ));
                    }
                    if !distro.features.contains_key(feature) {
                        problems.push(format!(
                            "{} does not support {feature} unlocking (its \
                             definition has no '{feature}' feature)",
                            distro.name
                        ));
                    }
                }
                if disk.separate_home
                    && !disk.filesystem.divides_itself()
                    && disk.root_size_gib < 8
                {
                    problems.push(
                        "the root partition needs at least 8 GiB".to_string()
                    );
                }
            }
            Some(DiskConfig::PreMounted) => {}
            Some(DiskConfig::Manual(manual)) => {
                problems.extend(manual.problems(
                    credentials,
                    distro,
                    self.bootloader.as_ref()
                ));
            }
        }
        if credentials.backup_passphrase.is_some()
            && credentials.backup_passphrase == credentials.encryption_password
        {
            problems.push(
                "the backup passphrase is the same as the passphrase"
                    .to_string()
            );
        }
        match &self.bootloader {
            None => problems.push("choose a bootloader".to_string()),
            Some(b) if b.kind == Bootloader::SystemdBoot && !uefi => {
                problems.push(
                    "systemd-boot needs UEFI, but this machine started in \
                     BIOS mode: choose GRUB"
                        .to_string()
                );
            }
            Some(b) if b.uki && b.kind != Bootloader::SystemdBoot => {
                problems.push(
                    "unified kernel images need systemd-boot".to_string()
                );
            }
            Some(_) => {}
        }
        if self.secure_boot.is_some() {
            if !uefi {
                problems.push(
                    "Secure Boot needs a machine started with UEFI".to_string()
                );
            }
            if !distro.features.contains_key("secureboot") {
                problems.push(format!(
                    "{} does not support Secure Boot (its definition has no \
                     'secureboot' feature)",
                    distro.name
                ));
            }
        }
        if self.secure_boot.is_some_and(|s| s.shim) {
            problems.extend(self.shim_problems(credentials, distro));
        }
        if let Some(chosen) = self.access_control
            && chosen != AccessControl::Off
            && !distro.features.contains_key(chosen.name())
        {
            problems.push(format!(
                "{} does not package {} (its definition has no '{}' feature)",
                distro.name,
                chosen.label(),
                chosen.name()
            ));
        }
        if self.hibernate && self.swap == Swap::None {
            problems.push(
                "hibernation needs swap: choose zram or a swap file"
                    .to_string()
            );
        }
        if self.hibernate && self.secure_boot.is_some() {
            problems.push(
                "hibernation does not work with Secure Boot, whose kernel \
                 lockdown forbids it: choose one of them"
                    .to_string()
            );
        }
        if self.hibernate
            && let Some(why) = self.disk.as_ref().and_then(no_hibernation)
        {
            problems.push(why.to_string());
        }
        if self.has_swap_file()
            && self
                .disk
                .as_ref()
                .and_then(DiskConfig::layout)
                .is_some_and(|d| d.raid == Some(RaidLevel::BtrfsRaid1))
        {
            problems.push(
                "btrfs has no swap files on a RAID1: use zram without \
                 hibernation, or mdadm's RAID1"
                    .to_string()
            );
        }
        if self.has_swap_file() && self.swap_size_gib == Some(0) {
            problems.push(
                "the swap file needs a size of 1 GiB or more".to_string()
            );
        }
        if self.swap.has_zram()
            && self.zram.is_some_and(|z| z.size_gib == Some(0))
        {
            problems.push("zram needs a size of 1 GiB or more".to_string());
        }
        if self.btrfs_scrub == Some(true)
            && self
                .disk
                .as_ref()
                .and_then(DiskConfig::root_filesystem)
                .is_some_and(|f| f != Filesystem::Btrfs)
        {
            problems.push(
                "the monthly check of the disk needs / on btrfs".to_string()
            );
        }
        if !self.firewall.is_default() && !Firewall::offered(distro) {
            problems.push(format!(
                "{} does not offer {} (its definition has no such feature)",
                distro.name,
                self.firewall.name()
            ));
        }
        problems.extend(crate::tailscale::problems(self, credentials, distro));
        if !self
            .root_ssh_keys
            .iter()
            .all(|k| zoi_system::account::valid_ssh_key(k))
        {
            problems.push(
                "an SSH key of root is not a public key (ssh-ed25519 AAAA...)"
                    .to_string()
            );
        }
        if self.first_boot_user && !self.users.is_empty() {
            problems.push(
                "the first user is made at the first start, so there is none \
                 to add now"
                    .to_string()
            );
        }
        problems.extend(crate::netdisk::problem(
            &self.network_disks,
            credentials.network_disk_password.as_deref()
        ));
        for protocol in [
            crate::netdisk::Protocol::Iscsi,
            crate::netdisk::Protocol::Nvme
        ] {
            let feature = protocol.name();
            if self.network_disks.iter().any(|d| d.protocol == protocol)
                && !distro.features.contains_key(feature)
            {
                problems.push(format!(
                    "{} does not support network disks over {feature}",
                    distro.name
                ));
            }
        }
        if self.iscsi_initiator.as_deref().is_some_and(|name| {
            name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c))
        }) {
            problems.push(
                "the iSCSI name must be one, as iqn.2026-01.org.example:box"
                    .to_string()
            );
        }
        if let Some(domain) = &self.domain {
            problems.extend(domain.problem(&self.hostname));
            if credentials
                .domain_password
                .as_deref()
                .is_none_or(str::is_empty)
            {
                problems.push(format!(
                    "joining {} needs the password of {}",
                    domain.name, domain.user
                ));
            }
            if !distro.features.contains_key("domain") {
                problems.push(format!(
                    "{} cannot join a domain (its definition has no 'domain' \
                     feature)",
                    distro.name
                ));
            }
            if matches!(self.dns_choice(distro), Dns::Quad9 | Dns::Cloudflare) {
                problems.push(
                    "a domain is found through the network's own DNS servers: \
                     choose them, or give their addresses"
                        .to_string()
                );
            }
        }
        if !self.has_administrator(credentials, distro) {
            problems.push(
                "set a root password, or add a user who has a password and \
                 may use sudo"
                    .to_string()
            );
        }
        for user in &self.users {
            if let Some(shell) = &user.shell
                && !(shell.starts_with('/') && plain_path(shell))
            {
                problems.push(format!(
                    "the login shell '{shell}' of {} is not a path",
                    user.name
                ));
            }
            if !valid_username(&user.name) {
                problems.push(format!(
                    "the user name '{}' must start with a lowercase letter or \
                     _ and hold only lowercase letters, digits, _ or -",
                    user.name
                ));
            }
            for group in &user.groups {
                if !valid_username(group) {
                    problems.push(format!(
                        "the group '{group}' of {} must start with a \
                         lowercase letter or _ and hold only lowercase \
                         letters, digits, _ or -",
                        user.name
                    ));
                }
            }
            if user
                .full_name
                .as_deref()
                .is_some_and(|n| !zoi_system::account::valid_full_name(n))
            {
                problems.push(format!(
                    "the full name of {} must not contain ':' or ','",
                    user.name
                ));
            }
            if !user
                .ssh_keys
                .iter()
                .all(|k| zoi_system::account::valid_ssh_key(k))
            {
                problems.push(format!(
                    "an SSH key of {} is not a public key (ssh-ed25519 \
                     AAAA...)",
                    user.name
                ));
            }
            if user.name == "root" {
                problems.push(
                    "root is not a user to add; set its password instead"
                        .to_string()
                );
            } else if system_account(&user.name) {
                problems.push(format!(
                    "'{}' is an account of the system itself: choose another \
                     user name",
                    user.name
                ));
            }
        }
        if let Some(name) = &self.autologin
            && !self.users.iter().any(|u| u.name == *name)
        {
            problems.push(format!(
                "there is no user '{name}' to log in automatically"
            ));
        }
        if let Some(server) = &self.log_server
            && !crate::remote_log::valid_server(server)
        {
            problems.push(format!(
                "'{server}' is not a machine to send the log to: give its \
                 name or address, and maybe a port (logs.lan:514)"
            ));
        }
        let known_profile = distro.profiles.is_empty()
            || distro.profile(&self.profile).is_some();
        if !known_profile {
            problems.push(distro.no_profile(&self.profile));
        }
        for name in &self.app_groups {
            match distro.app_groups.iter().find(|g| g.name == *name) {
                None => problems
                    .push(format!("there is no application group '{name}'")),
                Some(group) if known_profile && !group.suits(&self.profile) => {
                    problems.push(format!(
                        "the application group '{name}' is not for the \
                         profile '{}'",
                        self.profile
                    ));
                }
                Some(_) => {}
            }
        }
        // What suits a profile that does not exist cannot be told.
        if known_profile {
            problems.extend(self.hardening_problems(distro));
        }
        problems.extend(self.boot_screen_problem(distro));
        if let Some(spec) = &self.offline_packages
            && !crate::offline::valid_spec(spec)
        {
            problems.push(format!(
                "'{spec}' names no package folder: give an absolute path, or \
                 LABEL=<label>[/<folder>]"
            ));
        }
        if let Some(spec) = &self.drivers
            && !crate::offline::valid_spec(spec)
        {
            problems.push(format!(
                "'{spec}' names no driver folder: give an absolute path, or \
                 LABEL=<label>[/<folder>]"
            ));
        }
        if let Some(kernel) = &self.kernel
            && distro.kernel(kernel).is_none()
        {
            problems.push(format!("there is no kernel '{kernel}'"));
        }
        if let Some(kernel) = &self.fallback_kernel
            && kernel != NO_FALLBACK
        {
            if distro.kernel(kernel).is_none() {
                problems.push(format!("there is no kernel '{kernel}'"));
            } else if self.fallback_kernel(distro).is_none() {
                problems.push(format!(
                    "the fallback kernel is the kernel itself ('{kernel}'): \
                     choose another, or '{NO_FALLBACK}'"
                ));
            }
        }
        problems.extend(crate::netlink::problem(&self.links));
        if !self.links.is_empty() && self.network == Network::None {
            problems.push(
                "VLANs, bonds and bridges need systemd-networkd or \
                 NetworkManager to set them up"
                    .to_string()
            );
        }
        problems.extend(
            self.proxy
                .as_deref()
                .and_then(crate::netlink::proxy_problem)
        );
        if let Network::Static(net) = &self.network {
            let address = |a: &str| a.parse::<std::net::IpAddr>().is_ok();
            if !crate::netlink::valid_interface(&net.interface)
                || !valid_network_address(&net.address)
            {
                problems.push(
                    "a fixed address needs an interface name and an address \
                     with its prefix length (192.168.1.15/24)"
                        .to_string()
                );
            }
            if net.gateway.as_deref().is_some_and(|g| !address(g))
                || net.dns.iter().any(|d| !address(d))
            {
                problems.push(
                    "the gateway and DNS servers must be IP addresses"
                        .to_string()
                );
            }
        }
        problems
    }

    /// Writes this configuration and `credentials` into `dir`, the
    /// credentials readable by their owner only, and sealed with
    /// `password` when one is given ([`crate::seal`]). Returns the two
    /// paths.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be written.
    pub fn save(
        &self,
        credentials: &Credentials,
        dir: &Path,
        password: Option<&str>
    ) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
        std::fs::create_dir_all(dir)?;
        let config_path = dir.join(CONFIG_FILE);
        let saved = crate::diskname::stable(self);
        std::fs::write(&config_path, serde_json::to_string_pretty(&saved)?)?;
        let creds_path = dir.join(CREDENTIALS_FILE);
        let mut text = serde_json::to_string_pretty(credentials)?;
        if let Some(password) = password {
            text = crate::seal::seal(&text, password)?;
        }
        write_private(&creds_path, &text)?;
        Ok((config_path, creds_path))
    }
}

/// Whether `address` is an IP address with its prefix length
/// (`192.168.1.15/24`).
fn valid_network_address(address: &str) -> bool {
    let Some((ip, prefix)) = address.split_once('/') else {
        return false;
    };
    let longest = match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => 32,
        Ok(std::net::IpAddr::V6(_)) => 128,
        Err(_) => return false
    };
    prefix.parse::<u8>().is_ok_and(|p| p <= longest)
}

/// Writes `contents` to `path`, readable and writable by its owner only
/// (on Unix: elsewhere the file gets the directory's default permissions).
/// A file already there is replaced, not written into: it would keep its own
/// permissions.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write_private(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    let new = path.with_file_name(name);
    // One left by a save that was stopped.
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let written = options
        .open(&new)
        .and_then(|mut file| {
            file.write_all(contents.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&new, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

/// Reads JSON from a file path or an `http(s)://` URL (fetched with curl).
///
/// # Errors
///
/// Returns an error if it cannot be read or is not the expected JSON.
pub fn read_json<T: serde::de::DeserializeOwned>(source: &str) -> Result<T> {
    let text = read_text(source)?;
    serde_json::from_str(&text).with_context(|| format!("parsing {source}"))
}

/// Reads a configuration as [`read_json`] does, refusing one made for a
/// newer version of the format, whose settings would be lost. Without a
/// `network`, it gets the one its profile in `distro` wants, as when the
/// profile is chosen in an installer.
///
/// # Errors
///
/// Returns an error if it cannot be read, is for a newer version, or has a
/// setting there is not (a typo must not go unnoticed).
pub fn read_config(source: &str, distro: &Distro) -> Result<InstallConfig> {
    /// What is looked at before the rest.
    #[derive(Deserialize)]
    struct Head {
        /// The version of the format.
        #[serde(default = "config_version")]
        version: u32,
        /// The network, if there is one.
        network: Option<serde::de::IgnoredAny>
    }

    let text = read_text(source)?;
    let parsing = || format!("parsing {source}");
    let found: Head = serde_json::from_str(&text).with_context(parsing)?;
    if found.version > CONFIG_VERSION {
        return Err(anyhow!(
            "{source} is version {} of the configuration, and this installer \
             reads up to version {CONFIG_VERSION}: use a newer installer",
            found.version
        ));
    }
    let mut config: InstallConfig =
        serde_json::from_str(&text).with_context(parsing)?;
    if found.network.is_none()
        && let Some(network) = distro.network_of(&config.profile)
    {
        config.network = network;
    }
    Ok(config)
}

/// The environment variable a sealed credentials file's password can be
/// given in.
pub const CREDS_KEY_ENV: &str = "ZOIOS_CREDS_DECRYPTION_KEY";

/// Reads credentials from a file path or URL, opening a sealed file with
/// `key`, or else with what `ask` returns (asked again after a wrong
/// password, three times at most; `None` gives up).
///
/// # Errors
///
/// Returns an error if it cannot be read, opened or parsed.
pub fn read_credentials(
    source: &str,
    key: Option<&str>,
    ask: &mut dyn FnMut(bool) -> Result<Option<String>>
) -> Result<Credentials> {
    let mut text = read_text(source)?;
    if crate::seal::is_sealed(&text) {
        text = if let Some(key) = key {
            crate::seal::unseal(&text, key)
                .with_context(|| format!("opening {source}"))?
        } else {
            let mut opened = None;
            for attempt in 0..3 {
                let Some(password) = ask(attempt > 0)? else {
                    break;
                };
                if let Ok(plain) = crate::seal::unseal(&text, &password) {
                    opened = Some(plain);
                    break;
                }
            }
            opened.ok_or_else(|| {
                anyhow!("{source} is encrypted, and was not opened")
            })?
        };
    }
    serde_json::from_str(&text).with_context(|| format!("parsing {source}"))
}

/// The text of a file path or an `http(s)://` URL (fetched with curl).
fn read_text(source: &str) -> Result<String> {
    read_text_through(source, None)
}

/// The text of a file path or an `http(s)://` URL, fetched with curl through
/// the HTTP proxy `proxy` when there is one.
pub(crate) fn read_text_through(
    source: &str,
    proxy: Option<&str>
) -> Result<String> {
    let text =
        if source.starts_with("http://") || source.starts_with("https://") {
            let output = std::process::Command::new("curl")
                .args(["-fsSL", "--retry", "3"])
                .args(crate::netlink::curl_proxy_args(proxy))
                .arg(source)
                .output()
                .context("running curl")?;
            if !output.status.success() {
                return Err(anyhow!(
                    "could not download {source}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            String::from_utf8(output.stdout)?
        } else {
            std::fs::read_to_string(source)
                .with_context(|| format!("reading {source}"))?
        };
    Ok(text)
}

/// The SSH public keys `source` names: a key itself, `gh:NAME` or `gl:NAME`
/// (the keys of a GitHub or GitLab account), a URL or a file.
///
/// # Errors
///
/// Returns an error if they cannot be read, or there is no key in them.
pub fn read_ssh_keys(source: &str) -> Result<Vec<String>> {
    read_ssh_keys_through(source, None)
}

/// [`read_ssh_keys`], through the HTTP proxy `proxy` when there is one.
///
/// # Errors
///
/// Returns an error if they cannot be read, or there is no key in them.
pub fn read_ssh_keys_through(
    source: &str,
    proxy: Option<&str>
) -> Result<Vec<String>> {
    let source = source.trim();
    if zoi_system::account::valid_ssh_key(source) {
        return Ok(vec![source.to_string()]);
    }
    let account = |host: &str, name: &str| {
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        plain
            .then(|| format!("https://{host}/{name}.keys"))
            .ok_or_else(|| anyhow!("'{name}' is not an account name"))
    };
    let place = if let Some(name) = source.strip_prefix("gh:") {
        account("github.com", name)?
    } else if let Some(name) = source.strip_prefix("gl:") {
        account("gitlab.com", name)?
    } else {
        source.to_string()
    };
    let keys: Vec<String> = read_text_through(&place, proxy)?
        .lines()
        .map(str::trim)
        .filter(|line| zoi_system::account::valid_ssh_key(line))
        .map(String::from)
        .collect();
    if keys.is_empty() {
        return Err(anyhow!("there is no SSH public key in {place}"));
    }
    Ok(keys)
}

/// Whether `path` is a plain absolute path: letters, digits and `/._-+:`,
/// without `..`. Values a configuration file can set and that reach commands
/// (disk devices, login shells) are held to it.
#[must_use]
pub fn plain_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.split('/').any(|part| part == "..")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:".contains(c))
}

/// Whether `name` is a valid host name label.
#[must_use]
pub fn valid_hostname(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Whether `name` is a valid login name (as `useradd` accepts by default).
#[must_use]
pub fn valid_username(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name.len() <= 32
        && chars.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
        })
}

/// Accounts the packages of a system make for themselves.
const SYSTEM_ACCOUNTS: &[&str] = &[
    "root",
    "adm",
    "avahi",
    "bin",
    "colord",
    "daemon",
    "dbus",
    "dnsmasq",
    "ftp",
    "games",
    "gdm",
    "geoclue",
    "greeter",
    "halt",
    "http",
    "lp",
    "mail",
    "man",
    "messagebus",
    "news",
    "nobody",
    "nscd",
    "ntp",
    "operator",
    "polkitd",
    "rpc",
    "rtkit",
    "sddm",
    "shutdown",
    "sshd",
    "sync",
    "sys",
    "tss",
    "usbmux",
    "uucp",
    "uuidd"
];

/// Whether `name` is an account of the system itself. A person given that
/// name would get its user ID and its directory, and no home of their own.
#[must_use]
pub fn system_account(name: &str) -> bool {
    SYSTEM_ACCOUNTS.contains(&name) || name.starts_with("systemd-")
}

/// What the installers say about an access control.
#[must_use]
pub fn access_control_help(choice: AccessControl) -> &'static str {
    match choice {
        AccessControl::Selinux => {
            "Every service can only reach the files and ports made for it. The \
             most thorough, as on Fedora and Android; your own programs are \
             not limited."
        }
        AccessControl::Apparmor => {
            "Programs that have a profile are limited to what it lists, as on \
             Ubuntu. Simpler to change, and covers fewer programs."
        }
        AccessControl::Off => {
            "A service someone breaks into can do everything its user can."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A complete configuration for a UEFI machine.
    fn complete(distro: &Distro) -> (InstallConfig, Credentials) {
        let mut config = InstallConfig::defaults(distro);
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
            unlock: Unlock::Passphrase,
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
        let credentials = Credentials {
            encryption_password: Some("secret".to_string()),
            users: BTreeMap::from([("zaid".to_string(), "$y$x".to_string())]),
            ..Default::default()
        };
        (config, credentials)
    }

    #[test]
    fn a_complete_configuration_has_no_problems() {
        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn problems_are_reported() {
        let distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        credentials.encryption_password = None;
        config.users.clear();
        config.hostname = "-bad".to_string();
        let problems = config.problems(&credentials, &distro, false);
        let all = problems.join("\n");
        assert!(all.contains("passphrase"), "{all}");
        assert!(all.contains("root password"), "{all}");
        assert!(all.contains("host name"), "{all}");
        assert!(all.contains("needs UEFI"), "{all}");
        // GRUB cannot boot an encrypted disk here.
        config.bootloader = Some(BootloaderConfig {
            kind: Bootloader::Grub,
            removable: false,
            timeout: None,
            uki: false
        });
        let all = config.problems(&credentials, &distro, false).join("\n");
        assert!(all.contains("needs systemd-boot or Limine"), "{all}");
        if let Some(b) = &mut config.bootloader {
            b.uki = true;
        }
        let all = config.problems(&credentials, &distro, false).join("\n");
        assert!(all.contains("unified kernel images need systemd-boot"));
    }

    // It checks the credentials' Unix permissions too.
    #[cfg(unix)]
    #[test]
    fn configuration_round_trips_through_json() {
        use std::os::unix::fs::PermissionsExt;

        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        let dir = tempfile::tempdir().expect("tempdir");
        let (config_path, creds_path) =
            config.save(&credentials, dir.path(), None).expect("save");
        let mut read: InstallConfig =
            read_json(&config_path.to_string_lossy()).expect("read");
        // The machine running this may have such a disk.
        crate::diskname::find(&mut read);
        assert_eq!(read, config);
        let read: Credentials =
            read_json(&creds_path.to_string_lossy()).expect("read creds");
        assert_eq!(read, credentials);
        let mode = std::fs::metadata(&creds_path)
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn sealed_credentials_need_their_password() {
        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        let dir = tempfile::tempdir().expect("tempdir");
        let (_, creds_path) = config
            .save(&credentials, dir.path(), Some("open sesame"))
            .expect("save");
        let creds = creds_path.to_string_lossy();
        let text = std::fs::read_to_string(&*creds_path).expect("read");
        assert!(!text.contains("secret"), "{text}");
        let mut never = |_| -> Result<Option<String>> { Ok(None) };
        let read = read_credentials(&creds, Some("open sesame"), &mut never)
            .expect("opens with the key");
        assert_eq!(read, credentials);
        assert!(read_credentials(&creds, Some("wrong"), &mut never).is_err());
        assert!(read_credentials(&creds, None, &mut never).is_err());
        // Asked again after a wrong password.
        let mut answers = vec!["open sesame", "wrong"];
        let mut retried = false;
        let mut ask = |again: bool| -> Result<Option<String>> {
            retried |= again;
            Ok(answers.pop().map(String::from))
        };
        let read =
            read_credentials(&creds, None, &mut ask).expect("opens when asked");
        assert_eq!(read, credentials);
        assert!(retried);
    }

    #[test]
    fn values_reaching_commands_are_checked() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        if let Some(DiskConfig::WholeDisk(disk)) = &mut config.disk {
            disk.device = "/dev/sda; rm -rf /".to_string();
        }
        config.network = Network::Static(StaticNetwork {
            interface: "eth0$(id)".to_string(),
            address: "10.0.0.2/24".to_string(),
            gateway: Some("10.0.0.1`x`".to_string()),
            dns: vec![]
        });
        if let Some(user) = config.users.first_mut() {
            user.shell = Some("/bin/sh -c x".to_string());
        }
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("not a disk device path"), "{all}");
        assert!(all.contains("interface name"), "{all}");
        assert!(all.contains("IP addresses"), "{all}");
        assert!(all.contains("is not a path"), "{all}");
        assert!(plain_path("/dev/nvme0n1"));
        assert!(!plain_path("/dev/../etc/passwd"));
        assert!(!plain_path("dev/sda"));
    }

    #[test]
    fn older_configurations_still_read() {
        let config: InstallConfig = serde_json::from_str(
            r#"{"hostname": "h", "timezone": "UTC", "locale": "C.UTF-8",
                "keymap": "us", "profile": "minimal",
                "disk": {"mode": "whole_disk", "device": "/dev/vda",
                         "filesystem": "btrfs"}}"#
        )
        .expect("parses");
        let Some(DiskConfig::WholeDisk(disk)) = &config.disk else {
            panic!("a whole disk");
        };
        assert!(disk.compress, "btrfs is compressed unless turned off");
        assert_eq!(config.snapshots, None);
        let text = serde_json::to_string(&config).expect("json");
        assert!(!text.contains("snapshots"), "{text}");
    }

    #[test]
    fn hibernation_needs_a_swap_file_that_stays_put() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        config.hibernate = true;
        let problems = |config: &InstallConfig| {
            config.problems(&credentials, &distro, true).join("\n")
        };
        assert!(!problems(&config).contains("hibernation"));
        let set = |config: &mut InstallConfig, filesystem, thin| {
            let disk = config.disk.as_mut().and_then(DiskConfig::layout_mut);
            let disk = disk.expect("a disk");
            disk.filesystem = filesystem;
            (disk.lvm, disk.lvm_thin) = (thin, thin);
        };
        set(&mut config, Filesystem::F2fs, false);
        assert!(problems(&config).contains("F2FS"));
        set(&mut config, Filesystem::Ext4, true);
        assert!(problems(&config).contains("thin LVM"));
        config.hibernate = false;
        assert!(!problems(&config).contains("thin LVM"));
    }

    #[test]
    fn secure_boot_and_access_control_are_read_and_checked() {
        let mut distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        assert_eq!(config.secure_boot, None);
        assert_eq!(config.access_control(&distro), AccessControl::Selinux);
        let read: InstallConfig = serde_json::from_str(
            r#"{"hostname": "h", "timezone": "UTC", "locale": "C.UTF-8",
                "keymap": "us", "profile": "minimal",
                "secure_boot": {"microsoft": false}, "access_control": "none"}"#
        )
        .expect("parses");
        assert_eq!(
            read.secure_boot,
            Some(SecureBootSetup {
                microsoft: false,
                ..SecureBootSetup::default()
            })
        );
        assert_eq!(read.access_control(&distro), AccessControl::Off);
        let read: InstallConfig = serde_json::from_str(
            r#"{"hostname": "h", "timezone": "UTC", "locale": "C.UTF-8",
                "keymap": "us", "profile": "minimal",
                "access_control": "apparmor"}"#
        )
        .expect("parses");
        assert_eq!(read.access_control(&distro), AccessControl::Apparmor);
        config.secure_boot = Some(SecureBootSetup::default());
        let all = config.problems(&credentials, &distro, false).join("\n");
        assert!(all.contains("Secure Boot needs a machine started"), "{all}");
        distro.features.remove("secureboot");
        distro.features.remove("apparmor");
        assert_eq!(config.access_control(&distro), AccessControl::Selinux);
        config.access_control = Some(AccessControl::Apparmor);
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("does not support Secure Boot"), "{all}");
        assert!(all.contains("does not package AppArmor"), "{all}");
    }

    #[test]
    fn shim_needs_a_loader_it_starts_and_a_password() {
        let mut distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        let setup: SecureBootSetup =
            serde_json::from_str(r#"{"shim": true}"#).expect("parses");
        config.secure_boot = Some(setup);
        let boot = |kind| {
            Some(BootloaderConfig {
                kind,
                removable: false,
                timeout: None,
                uki: false
            })
        };
        config.bootloader = boot(Bootloader::Limine);
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("shim cannot start Limine"), "{all}");
        assert!(all.contains("one-time password"), "{all}");
        config.bootloader = boot(Bootloader::Grub);
        credentials.mok_password = Some("12345678".to_string());
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(!all.contains("shim"), "{all}");
        assert!(!all.contains("password"), "{all}");
        distro.features.remove("shim");
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("no 'shim' feature"), "{all}");
    }

    /// Parlex Linux had a `development` profile once: its answer files
    /// are told so, and nothing else that follows from it.
    #[test]
    fn a_profile_that_is_gone_is_told_with_those_there_are() {
        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        let mut saved = serde_json::to_value(&config).expect("json");
        for (key, value) in [
            ("profile", serde_json::json!("development")),
            ("app_groups", serde_json::json!(["development", "graphics"])),
            ("hardening", serde_json::json!(["sandbox"]))
        ] {
            saved
                .as_object_mut()
                .expect("an object")
                .insert(key.to_string(), value);
        }
        let read: InstallConfig = serde_json::from_value(saved).expect("reads");
        assert_eq!(
            read.problems(&credentials, &distro, true),
            [
                "Example Linux has no profile 'development' (it has: minimal, \
                 server, plasma, gnome)"
            ]
        );
    }

    #[test]
    fn swap_files_are_sized_after_the_ram() {
        assert_eq!(default_swap_gib(0), 1);
        assert_eq!(default_swap_gib(4 * 1024 * 1024 - 100), 4);
        assert_eq!(default_swap_gib(64 * 1024 * 1024), 8);
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        assert_eq!(config.swap_file_gib(1 << 20), None);
        config.swap = Swap::File;
        assert_eq!(config.swap_file_gib(2 << 20), Some(2));
        config.swap_size_gib = Some(0);
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("swap file"), "{all}");
        // To hibernate it holds all the RAM, beside zram.
        config.swap = Swap::Zram;
        config.swap_size_gib = None;
        config.hibernate = true;
        assert_eq!(config.swap_file_gib(31 << 20), Some(31));
        config.hibernate = false;
        config.swap = Swap::File;
        config.swap_size_gib = Some(16);
        assert_eq!(config.swap_file_gib(2 << 20), Some(16));
    }

    #[test]
    fn zram_goes_with_a_swap_file_without_hibernation() {
        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        let read = |swap: serde_json::Value| -> InstallConfig {
            let mut saved = serde_json::to_value(&config).expect("json");
            let all = saved.as_object_mut().expect("an object");
            all.extend(swap.as_object().expect("an object").clone());
            serde_json::from_value(saved).expect("reads")
        };
        let both = read(serde_json::json!({
            "swap": "zram-and-file", "swap_size_gib": 8,
            "zram": {"size_gib": 16}
        }));
        assert_eq!(both.swap, Swap::ZramAndFile);
        assert!(both.swap.has_zram() && both.has_swap_file());
        assert!(!both.hibernate);
        assert_eq!(both.swap_file_gib(16 << 20), Some(8));
        assert_eq!(both.problems(&credentials, &distro, true), [""; 0]);
        let mut empty = both;
        empty.zram = Some(Zram {
            size_gib: Some(0),
            ..Zram::default()
        });
        empty.swap_size_gib = Some(0);
        let all = empty.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("zram needs a size"), "{all}");
        assert!(all.contains("the swap file needs a size"), "{all}");

        // A swap without a size gets one.
        for (swap, zram, file) in [
            (serde_json::json!({"swap": "zram"}), true, None),
            (serde_json::json!({"swap": "file"}), false, Some(8)),
            (serde_json::json!({"swap": "none"}), false, None),
            (
                serde_json::json!({"swap": "zram", "hibernate": true}),
                true,
                Some(16)
            )
        ] {
            let old = read(swap.clone());
            assert_eq!(old.swap.has_zram(), zram, "{swap}");
            assert_eq!(old.swap_file_gib(16 << 20), file, "{swap}");
            let new = serde_json::to_value(&old).expect("json");
            assert_eq!(new.get("swap"), swap.get("swap"));
            assert_eq!(new.get("btrfs_scrub"), None);
        }
    }

    #[test]
    fn the_monthly_check_needs_btrfs() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        let refused = |config: &InstallConfig| {
            config
                .problems(&credentials, &distro, true)
                .iter()
                .any(|p| p.contains("monthly check"))
        };
        for (filesystem, scrub, wrong) in [
            (Filesystem::Btrfs, Some(true), false),
            (Filesystem::Ext4, None, false),
            (Filesystem::Ext4, Some(false), false),
            (Filesystem::Ext4, Some(true), true)
        ] {
            let disk = config.disk.as_mut().and_then(DiskConfig::layout_mut);
            disk.expect("a disk").filesystem = filesystem;
            config.btrfs_scrub = scrub;
            assert_eq!(refused(&config), wrong, "{filesystem:?} {scrub:?}");
        }
    }

    #[test]
    fn tpm2_unlocking_needs_encryption_and_the_distros_support() {
        let mut distro = Distro::example();
        assert!(distro.features.contains_key("fido2"));
        let tpm2 = distro.features.remove("tpm2").expect("it has TPM2");
        let (mut config, credentials) = complete(&distro);
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.unlock = Unlock::Tpm2;
            d.encrypt = false;
        }
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("needs disk encryption"), "{all}");
        assert!(all.contains("does not support tpm2"), "{all}");
        distro.features.insert("tpm2".to_string(), tpm2);
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.encrypt = true;
        }
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn zfs_is_kept_from_what_it_cannot_do() {
        let mut distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.filesystem = Filesystem::Zfs;
            d.encrypt = false;
        }
        config.bootloader = Some(config.default_bootloader(&distro, false));
        assert_eq!(
            config.bootloader.as_ref().map(|b| b.kind),
            Some(Bootloader::Limine)
        );
        assert_eq!(
            config.problems(&credentials, &distro, false),
            Vec::<String>::new()
        );
        if let Some(b) = &mut config.bootloader {
            b.kind = Bootloader::Grub;
        }
        config.swap = Swap::File;
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.lvm = true;
            d.home_disk = Some("/dev/vdz".to_string());
            d.raid = Some(RaidLevel::Raid1);
            d.raid_disks = vec!["/dev/vdy".to_string()];
        }
        distro.features.remove("zfs");
        assert!(!Filesystem::offered(&distro).contains(&Filesystem::Zfs));
        let all = config.problems(&credentials, &distro, false).join("\n");
        for part in [
            "GRUB cannot",
            "no swap file",
            "on LVM",
            "same pool",
            "a ZFS mirror",
            "does not support ZFS"
        ] {
            assert!(all.contains(part), "{part}: {all}");
        }
    }

    #[test]
    fn stratis_goes_on_an_array_but_not_on_lvm() {
        let mut distro = Distro::example();
        assert!(Filesystem::offered(&distro).contains(&Filesystem::Stratis));
        let (mut config, credentials) = complete(&distro);
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.filesystem = Filesystem::Stratis;
            d.encrypt = false;
            d.raid = Some(RaidLevel::Raid1);
            d.raid_disks = vec!["/dev/vdy".to_string()];
        }
        config.bootloader = Some(config.default_bootloader(&distro, false));
        assert_eq!(
            config.problems(&credentials, &distro, false),
            Vec::<String>::new()
        );
        config.swap = Swap::File;
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.lvm = true;
            d.raid = Some(RaidLevel::ZfsMirror);
        }
        distro.features.remove("stratis");
        let all = config.problems(&credentials, &distro, false).join("\n");
        for part in [
            "Stratis takes no swap file",
            "on LVM",
            "a ZFS mirror needs ZFS",
            "does not support Stratis"
        ] {
            assert!(all.contains(part), "{part}: {all}");
        }
    }

    #[test]
    fn a_drive_encrypts_itself_only_where_it_can() {
        let distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.opal = Some(Opal::WithSoftware);
        }
        let json = serde_json::to_string(&config).expect("json");
        assert!(json.contains("\"opal\":\"with-software\""), "{json}");
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
        if let Some(DiskConfig::WholeDisk(d)) = &mut config.disk {
            d.encrypt = false;
            d.raid = Some(RaidLevel::Raid1);
            d.raid_disks = vec!["/dev/sdy".to_string()];
        }
        credentials.backup_passphrase = credentials.encryption_password.clone();
        let all = config.problems(&credentials, &distro, true).join("\n");
        for part in [
            "itself needs disk encryption",
            "a RAID array themselves",
            "backup passphrase is the same"
        ] {
            assert!(all.contains(part), "{all}");
        }
    }

    #[test]
    fn the_first_user_can_be_left_to_the_first_start() {
        let distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        config.first_boot_user = true;
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("made at the first start"), "{all}");
        config.users.clear();
        credentials.root_password_hash = None;
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn zram_is_sized_and_compressed_as_chosen() {
        assert_eq!(
            Zram::default().generator_conf(),
            "[zram0]\nzram-size = min(ram / 2, 8192)\ncompression-algorithm = \
             zstd\nswap-priority = 100\n"
        );
        let zram: Zram =
            serde_json::from_str(r#"{"size_gib": 4, "algorithm": "lzo-rle"}"#)
                .expect("zram");
        assert_eq!(
            zram.generator_conf(),
            "[zram0]\nzram-size = 4096\ncompression-algorithm = \
             lzo-rle\nswap-priority = 100\n"
        );
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        config.zram = Some(Zram {
            size_gib: Some(0),
            ..zram
        });
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("zram needs a size"), "{all}");
    }

    #[test]
    fn root_s_ssh_keys_are_checked_and_can_administer() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        config.users.clear();
        config.root_ssh_keys = vec!["not a key".to_string()];
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("an SSH key of root"), "{all}");
        config.root_ssh_keys = vec![
            "ssh-ed25519 \
             AAAAC3NzaC1lZDI1NTE5AAAAIM8xbdDRSWQnuYyd7kP5wj7zLqNpnJxaFknhG1SHNQzr"
                .to_string(),
        ];
        // Without an SSH server the key opens nothing.
        config.profile = "minimal".to_string();
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("set a root password"), "{all}");
        config.profile = "server".to_string();
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn another_firewall_needs_the_distros_support() {
        let mut distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        assert!(
            !serde_json::to_string(&config)
                .expect("json")
                .contains("firewall")
        );
        config.firewall = Firewall::Ufw;
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
        distro.features.remove("ufw");
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("does not offer ufw"), "{all}");
    }

    #[test]
    fn a_var_partition_is_formatted_and_not_beside_btrfs() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        let part = |n: u8, mount, filesystem, format| ManualPartition {
            partition: format!("/dev/vda{n}"),
            mount,
            filesystem: Some(filesystem),
            format,
            format_anyway: false
        };
        let mut problems = |root, var_format| {
            config.disk = Some(DiskConfig::Manual(ManualLayout {
                device: "/dev/vda".to_string(),
                partitions: vec![
                    part(2, ManualMount::Root, root, true),
                    part(3, ManualMount::Var, Filesystem::Ext4, var_format),
                    part(4, ManualMount::Srv, Filesystem::Btrfs, false),
                ],
                encrypt: false,
                unlock: Unlock::Passphrase,
                compress: true,
                keep_home: false
            }));
            config.problems(&credentials, &distro, true).join("\n")
        };
        assert_eq!(problems(Filesystem::Ext4, true), "");
        assert!(
            problems(Filesystem::Ext4, false).contains("must be formatted")
        );
        assert!(problems(Filesystem::Btrfs, true).contains("snapshots"));
    }

    #[test]
    fn joining_a_domain_needs_a_password_and_its_dns() {
        let distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        config.hostname = "desk-1".to_string();
        config.domain = Some(crate::domain::Domain {
            name: "ad.example.org".to_string(),
            user: "Administrator".to_string(),
            computer_ou: None
        });
        config.dns = Some(Dns::Quad9);
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("needs the password"), "{all}");
        assert!(all.contains("own DNS"), "{all}");
        config.dns = Some(Dns::Network);
        credentials.domain_password = Some("secret".to_string());
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn installing_beside_needs_uefi() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        let Some(DiskConfig::WholeDisk(disk)) = config.disk.clone() else {
            panic!("a whole disk");
        };
        config.disk = Some(DiskConfig::Beside(disk));
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
        let text = serde_json::to_string(&config.disk).expect("json");
        assert!(text.contains(r#""mode":"beside""#), "{text}");
        let all = config.problems(&credentials, &distro, false).join("\n");
        assert!(all.contains("needs a machine started with UEFI"), "{all}");
        assert!(
            config
                .disk
                .as_ref()
                .and_then(DiskConfig::layout)
                .is_some_and(|d| d.encrypt)
        );
    }

    #[test]
    fn raid_sets_are_checked() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        let problems = |config: &InstallConfig| {
            config.problems(&credentials, &distro, true).join("\n")
        };
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.raid = Some(RaidLevel::Raid10);
            d.raid_disks = vec!["/dev/vdb".to_string(), "/dev/vda".to_string()];
            d.home_disk = Some("/dev/vdc".to_string());
            d.separate_home = true;
        }
        let all = problems(&config);
        assert!(all.contains("needs 4 disks"), "{all}");
        assert!(all.contains("only be used once"), "{all}");
        assert!(all.contains("not both"), "{all}");
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.raid = Some(RaidLevel::BtrfsRaid1);
            d.raid_disks = vec!["/dev/vdb".to_string()];
            d.separate_home = false;
            d.filesystem = Filesystem::Ext4;
        }
        assert!(problems(&config).contains("btrfs RAID1 needs btrfs"));
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.filesystem = Filesystem::Btrfs;
            assert_eq!(d.disks(), ["/dev/vda", "/dev/vdb", "/dev/vdc"]);
        }
        assert_eq!(problems(&config), "");
        let text = serde_json::to_string(&config.disk).expect("json");
        assert!(text.contains(r#""raid":"btrfs-raid1""#), "{text}");
    }

    #[test]
    fn a_sudo_user_without_a_password_is_no_administrator() {
        let distro = Distro::example();
        let (config, mut credentials) = complete(&distro);
        assert!(config.has_administrator(&credentials, &distro));
        // An empty hash locks the account as none does.
        for hash in [Some(""), None] {
            credentials.users.clear();
            if let Some(hash) = hash {
                credentials
                    .users
                    .insert("zaid".to_string(), hash.to_string());
            }
            credentials.root_password_hash = hash.map(String::from);
            let all = config.problems(&credentials, &distro, true).join("\n");
            assert!(all.contains("set a root password"), "{hash:?}: {all}");
        }
        credentials.root_password_hash = Some("$y$x".to_string());
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_sudo_user_can_be_locked_on_purpose() {
        let distro = Distro::example();
        let (config, mut credentials) = complete(&distro);
        credentials.root_password_hash = None;
        credentials.users =
            serde_json::from_str(r#"{"zaid": "!"}"#).expect("users");
        assert!(credentials.is_locked("zaid"));
        assert!(!credentials.is_locked("ada"));
        assert!(config.has_administrator(&credentials, &distro));
        assert_eq!(
            config.problems(&credentials, &distro, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_missing_network_follows_the_profile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        let network = |profile: &str, rest: &str| {
            let text = format!(
                r#"{{"hostname": "h", "timezone": "UTC", "locale": "C.UTF-8",
                    "keymap": "us", "profile": "{profile}"{rest}}}"#
            );
            std::fs::write(&path, text).expect("written");
            read_config(&path.to_string_lossy(), &Distro::example())
                .expect("reads")
                .network
        };
        assert_eq!(network("gnome", ""), Network::NetworkManager);
        assert_eq!(network("minimal", ""), Network::Networkd);
        // One that is given stays, also the default.
        let networkd = r#", "network": {"type": "networkd"}"#;
        assert_eq!(network("gnome", networkd), Network::Networkd);
        let none = r#", "network": {"type": "none"}"#;
        assert_eq!(network("gnome", none), Network::None);
    }

    #[test]
    fn a_misspelled_setting_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        let read = |rest: &str| {
            let text = format!(
                r#"{{"hostname": "h", "timezone": "UTC", "locale": "C.UTF-8",
                    "keymap": "us", "profile": "minimal", {rest}}}"#
            );
            std::fs::write(&path, text).expect("written");
            read_config(&path.to_string_lossy(), &Distro::example())
                .map_err(|e| format!("{e:#}"))
        };
        assert!(read(r#""hibernate": false"#).is_ok());
        for (text, wrong) in [
            (r#""hibernat": true"#, "hibernat"),
            (
                r#""disk": {"mode": "whole_disk", "device": "/dev/vda",
                    "filesystem": "ext4", "encrypted": true}"#,
                "encrypted"
            ),
            (
                r#""disk": {"mode": "manual", "device": "/dev/vda",
                    "partitions": [], "keephome": true}"#,
                "keephome"
            ),
            (r#""users": [{"name": "a", "sudoer": true}]"#, "sudoer")
        ] {
            let error = read(text).expect_err(wrong);
            assert!(error.contains(&format!("`{wrong}`")), "{error}");
        }
        assert!(
            serde_json::from_str::<Credentials>(r#"{"root_password": "x"}"#)
                .is_err()
        );
        let error = read(r#""version": 2, "new": 1"#).expect_err("too new");
        assert!(error.contains("newer installer"), "{error}");
    }

    #[test]
    fn settings_that_cannot_be_right_are_problems() {
        let distro = Distro::example();
        let (config, credentials) = complete(&distro);
        let problems = |change: &dyn Fn(&mut InstallConfig)| {
            let mut config = config.clone();
            change(&mut config);
            config.problems(&credentials, &distro, true).join("\n")
        };
        let all = problems(&|c| c.timezone = "Europe/Ber lin".to_string());
        assert!(all.contains("not a time zone"), "{all}");
        let all = problems(&|c| c.timezone = "/etc/passwd".to_string());
        assert!(all.contains("not a time zone"), "{all}");
        let all = problems(&|c| c.locale = "de_DE.UTF-8;".to_string());
        assert!(all.contains("not a locale"), "{all}");
        let all = problems(&|c| c.keymap = String::new());
        assert!(all.contains("not a keyboard layout"), "{all}");
        let all = problems(&|c| c.services = vec!["sshd service".to_string()]);
        assert!(all.contains("not a service"), "{all}");
        let good = problems(&|c| {
            c.timezone = "America/Port-au-Prince".to_string();
            c.locale = "sr_RS@latin".to_string();
            c.keymap = "de-latin1".to_string();
            c.services = vec![r"getty@tty\x2d1.service".to_string()];
        });
        assert_eq!(good, "");
    }

    #[test]
    fn a_fixed_address_has_to_be_one() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        let mut problems = |address: &str, gateway: &str| {
            config.network = Network::Static(StaticNetwork {
                interface: "enp1s0".to_string(),
                address: address.to_string(),
                gateway: Some(gateway.to_string()),
                dns: vec!["9.9.9.9".to_string()]
            });
            config.problems(&credentials, &distro, true).join("\n")
        };
        assert_eq!(problems("10.0.0.2/24", "10.0.0.1"), "");
        assert_eq!(problems("fd00::2/64", "fe80::1"), "");
        for address in ["10.0.0.2/99", "10.0.0.256/24", "a/b", "10.0.0.2"] {
            let all = problems(address, "10.0.0.1");
            assert!(all.contains("prefix length"), "{address}: {all}");
        }
        let all = problems("10.0.0.2/24", "10.0.0.1/24");
        assert!(all.contains("must be IP addresses"), "{all}");
    }

    #[test]
    fn the_same_profile_again_keeps_the_network() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        assert_eq!(config.network, Network::NetworkManager);
        let fixed = Network::Static(StaticNetwork {
            interface: "enp1s0".to_string(),
            address: "10.0.0.2/24".to_string(),
            gateway: None,
            dns: Vec::new()
        });
        config.network = fixed.clone();
        config.choose_profile(&distro, "plasma");
        assert_eq!(config.network, fixed);
        config.choose_profile(&distro, "gnome");
        assert_eq!(config.network, Network::NetworkManager);
    }

    #[cfg(unix)]
    #[test]
    fn saved_credentials_do_not_keep_an_old_file_s_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(CREDENTIALS_FILE);
        std::fs::write(&path, "old").expect("written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("mode");
        write_private(&path, "new").expect("saved");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "new");
        let mode = std::fs::metadata(&path).expect("meta").permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("folder").count(),
            1,
            "nothing else is left"
        );
    }

    #[test]
    fn grub_does_not_start_from_thin_volumes() {
        let distro = Distro::example();
        let (mut config, credentials) = complete(&distro);
        config.profile = "minimal".to_string();
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.encrypt = false;
            d.filesystem = Filesystem::Ext4;
            d.lvm = true;
        }
        let kind = |config: &InstallConfig| {
            config.default_bootloader(&distro, false).kind
        };
        assert_eq!(kind(&config), Bootloader::Grub);
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.lvm_thin = true;
        }
        assert_eq!(kind(&config), Bootloader::Limine);
        if let Some(b) = &mut config.bootloader {
            b.kind = Bootloader::Grub;
        }
        let all = config.problems(&credentials, &distro, false).join("\n");
        assert!(all.contains("thin LVM"), "{all}");
    }

    #[test]
    fn people_do_not_get_the_accounts_of_the_system() {
        let distro = Distro::example();
        let (mut config, mut credentials) = complete(&distro);
        if let Some(user) = config.users.first_mut() {
            user.name = "mail".to_string();
        }
        credentials
            .users
            .insert("mail".to_string(), "$y$x".to_string());
        let all = config.problems(&credentials, &distro, true).join("\n");
        assert!(all.contains("account of the system"), "{all}");
        assert!(system_account("systemd-network"));
        assert!(!system_account("alex"));
    }

    #[test]
    fn what_to_do_after_installing_is_read() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let text = serde_json::to_string(&config).expect("json");
        assert!(!text.contains("\"after\""), "{text}");
        config.after = Some(After::Poweroff);
        let text = serde_json::to_string(&config).expect("json");
        assert!(text.contains(r#""after":"poweroff""#), "{text}");
        assert_eq!(After::Reboot.verb(), "reboot");
    }

    #[test]
    fn names_are_checked() {
        assert!(valid_hostname("parlex-01"));
        assert!(!valid_hostname("a.b"));
        assert!(valid_username("zaid"));
        assert!(valid_username("_svc"));
        assert!(!valid_username("Zaid"));
        assert!(!valid_username("1abc"));
    }

    #[test]
    fn desktops_default_to_limine() {
        let distro = Distro::example();
        let (mut config, _) = complete(&distro);
        let kind = |config: &InstallConfig, uefi| {
            config.default_bootloader(&distro, uefi).kind
        };
        if let Some(DiskConfig::WholeDisk(disk)) = &mut config.disk {
            disk.encrypt = false;
        }
        for (profile, uefi, expected) in [
            ("plasma", true, Bootloader::Limine),
            ("plasma", false, Bootloader::Limine),
            ("gnome", true, Bootloader::Limine),
            ("gnome", false, Bootloader::Limine),
            ("minimal", true, Bootloader::SystemdBoot),
            ("minimal", false, Bootloader::Grub),
            ("server", true, Bootloader::SystemdBoot),
            ("server", false, Bootloader::Grub)
        ] {
            config.profile = profile.to_string();
            assert_eq!(kind(&config, uefi), expected, "{profile} {uefi}");
        }
        // GRUB cannot read /boot inside an encrypted disk.
        if let Some(DiskConfig::WholeDisk(disk)) = &mut config.disk {
            disk.encrypt = true;
        }
        for profile in ["minimal", "server"] {
            config.profile = profile.to_string();
            assert_eq!(kind(&config, true), Bootloader::SystemdBoot);
            assert_eq!(kind(&config, false), Bootloader::Limine);
        }
        for profile in ["plasma", "gnome"] {
            config.profile = profile.to_string();
            assert_eq!(kind(&config, true), Bootloader::Limine);
            assert_eq!(kind(&config, false), Bootloader::Limine);
        }
        let default = config.default_bootloader(&distro, true);
        assert_eq!(default.timeout, Some(3));
        assert!(!default.uki && !default.removable);
    }

    #[test]
    fn a_profile_bootloader_yields_to_the_machine() {
        // systemd-boot needs UEFI, and GRUB a /boot it can read.
        let boot = Some(Bootloader::SystemdBoot);
        assert_eq!(
            Bootloader::default_for(boot, false, false),
            Bootloader::Grub
        );
        assert_eq!(
            Bootloader::default_for(boot, true, true),
            Bootloader::SystemdBoot
        );
        let limine = Some(Bootloader::Limine);
        assert_eq!(
            Bootloader::default_for(limine, true, true),
            Bootloader::Limine
        );
        assert_eq!(
            Bootloader::default_for(limine, false, false),
            Bootloader::Limine
        );
        assert_eq!(
            Bootloader::default_for(None, true, false),
            Bootloader::SystemdBoot
        );
    }

    #[test]
    fn a_profile_bootloader_reads_and_writes() {
        let yaml = "name: X\nid: x\nprofiles:\n  - name: d\n    bootloader: \
                    systemd-boot\n  - name: e\n";
        let distro = Distro::parse(yaml).expect("parses");
        let profile = distro.profile("d").expect("d");
        assert_eq!(profile.bootloader, Some(Bootloader::SystemdBoot));
        let text =
            serde_yaml::to_string(&distro.profile("e")).expect("serializes");
        assert!(!text.contains("bootloader"), "{text}");
    }
}
