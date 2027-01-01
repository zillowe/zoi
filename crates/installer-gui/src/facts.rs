//! What the installer knows about the machine: its disks, keymaps,
//! locales, firmware and so on.
//!
//! Everything is read at start-up ([`Facts::detect`]), except what needs a
//! disk chosen first (its partition table, the checks before installing) or
//! changes meanwhile (the disks plugged in), which goes through functions
//! held here. Tests build
//! [`Facts`] by hand ([`Facts::fake`]), so every screen can be shown
//! without disks or root.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use zoi_system::secure_boot::SecureBootState;
use zoios_installer::beside::DiskDetails;
use zoios_installer::cleanup::Opened;
use zoios_installer::config::{Credentials, InstallConfig, ManualLayout};
use zoios_installer::disk::Disk;
use zoios_installer::distro::Distro;
pub use zoios_installer::hardware::{LiveStatus, live_status};
use zoios_installer::install::Options;
use zoios_installer::netdisk::NetworkDisk;
use zoios_installer::offline::Candidate;
use zoios_installer::report::Drive;
use zoios_installer::review::Machine;
use zoios_installer::security::{SecurityCheck, Vantage};

use crate::worker::Message;

/// Reads a disk's partition table and EFI system partition.
pub type InspectFn = dyn Fn(&str) -> Result<DiskDetails, String> + Send + Sync;

/// Looks at the machine for the checks before installing a configuration.
pub type MachineFn = dyn Fn(&InstallConfig) -> Machine + Send + Sync;

/// Looks for the known security problems of what a configuration installs.
pub type SecurityFn = dyn Fn(&InstallConfig, &Credentials, &Options) -> SecurityCheck
    + Send
    + Sync;

/// Checks that a layout keeping `/home` can replace the system on the disk
/// described, which the passphrase opens.
pub type ReplaceableFn = dyn Fn(&ManualLayout, &DiskDetails, Option<&str>) -> Result<(), String>
    + Send
    + Sync;

/// Finds offline package sets.
pub type OfflineFn = dyn Fn() -> Vec<Candidate> + Send + Sync;

/// Finds the removable drives the log can be saved to.
pub type DrivesFn = dyn Fn() -> Result<Vec<Drive>, String> + Send + Sync;

/// Attaches the network disks to the live system (under the iSCSI name and
/// with the password given), and lists the disks again.
pub type AttachFn = dyn Fn(
        &[NetworkDisk],
        Option<&str>,
        Option<&str>
    ) -> Result<Vec<DiskInfo>, String>
    + Send
    + Sync;

/// Loads the drivers in a folder, and lists the disks again.
pub type DriversFn =
    dyn Fn(&str) -> Result<Vec<DiskInfo>, String> + Send + Sync;

/// Looks at how small the partitions of a disk can get.
pub type ShrinkFn = dyn Fn(&DiskDetails) -> Vec<zoios_installer::shrink::Candidate>
    + Send
    + Sync;

/// Lists the disks and the network interfaces again; `None` when that
/// tells nothing new.
pub type RescanFn =
    dyn Fn() -> Option<(Vec<DiskInfo>, Vec<String>)> + Send + Sync;

/// Switches the live system to a console keymap.
pub type KeymapFn = dyn Fn(&str) + Send + Sync;

/// Closes what a stopped installation left open, or in a dry run shows it.
pub type CloseFn = dyn Fn(Opened, bool) -> Receiver<Message> + Send + Sync;

/// Reads the live system's network and power.
pub type StatusFn = dyn Fn() -> LiveStatus + Send + Sync;

/// A disk an installation can go to, with what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    /// The disk.
    pub disk: Disk,
    /// What is on it, for people (`ntfs Windows, vfat SYSTEM`), or empty.
    pub holds: String,
    /// It can encrypt itself (OPAL).
    pub opal: bool
}

/// What the installer knows about this machine.
#[derive(Clone)]
pub struct Facts {
    /// It started with UEFI.
    pub uefi: bool,
    /// The installer runs as root.
    pub root: bool,
    /// The disks an installation can go to.
    pub disks: Vec<DiskInfo>,
    /// The console keymaps.
    pub keymaps: Vec<String>,
    /// The locales.
    pub locales: Vec<String>,
    /// The time zones.
    pub timezones: Vec<String>,
    /// The time zones by country: the text of
    /// [`zoios_installer::guess::ZONE_TAB`].
    pub zone_tab: String,
    /// The desktop the live system runs (`XDG_CURRENT_DESKTOP`).
    pub desktop: Option<String>,
    /// The network interfaces.
    pub interfaces: Vec<String>,
    /// The firmware packages this machine needs.
    pub firmware: Vec<String>,
    /// RAM in KiB.
    pub memory_kib: u64,
    /// It has a battery whose charging can be limited.
    pub charge_limit: bool,
    /// The firmware's Secure Boot state.
    pub secure_boot: SecureBootState,
    /// The live system's release (`2026.12.19`), from `/etc/os-release`;
    /// empty when it names none.
    pub release: String,
    /// What the machine is called (its model), if its firmware says.
    pub product: Option<String>,
    /// Reads a disk's partition table.
    pub inspect: Arc<InspectFn>,
    /// Checks that a system can be replaced, keeping `/home`.
    pub replaceable: Arc<ReplaceableFn>,
    /// Looks at the machine for the checks before installing.
    pub machine: Arc<MachineFn>,
    /// Looks for the known security problems of what is installed.
    pub security: Arc<SecurityFn>,
    /// Finds offline package sets.
    pub offline: Arc<OfflineFn>,
    /// Finds the removable drives the log can be saved to.
    pub drives: Arc<DrivesFn>,
    /// Attaches network disks.
    pub attach: Arc<AttachFn>,
    /// The partitions that can be shrunk to make room.
    pub shrinkable: Arc<ShrinkFn>,
    /// Loads extra drivers.
    pub load_drivers: Arc<DriversFn>,
    /// The volume with drivers that is plugged in, as the setting names it.
    pub drivers: Option<String>,
    /// Lists the disks and network interfaces again.
    pub rescan: Arc<RescanFn>,
    /// Switches the live system to a keymap.
    pub load_keymap: Arc<KeymapFn>,
    /// Closes what a stopped installation left open.
    pub close: Arc<CloseFn>,
    /// Reads the network and power.
    pub status: Arc<StatusFn>
}

impl std::fmt::Debug for Facts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Facts")
            .field("uefi", &self.uefi)
            .field("root", &self.root)
            .field("disks", &self.disks)
            .finish_non_exhaustive()
    }
}

/// What the filesystems in `lsblk -J -l -o PATH,FSTYPE,LABEL` of a disk
/// are, for people.
fn holds(device: &str) -> String {
    let Ok(json) = zoios_installer::run::Runner::query(
        "lsblk",
        &["-J", "-l", "-o", "PATH,FSTYPE,LABEL", device]
    ) else {
        return String::new();
    };
    let found = zoios_installer::beside::parse_filesystems(&json)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, fstype, _)| !fstype.is_empty())
        .map(|(_, fstype, label)| {
            if label.is_empty() {
                fstype
            } else {
                format!("{fstype} {label}")
            }
        })
        .collect::<Vec<_>>();
    found.join(", ")
}

/// The disks an installation can go to, with what they hold, if they can
/// be listed.
fn read_disks() -> Option<Vec<DiskInfo>> {
    let disks = zoios_installer::disk::list_disks().ok()?;
    Some(
        disks
            .into_iter()
            .map(|disk| DiskInfo {
                holds: holds(&disk.path),
                opal: zoios_installer::opal::supported(&disk.path),
                disk
            })
            .collect()
    )
}

/// [`read_disks`], none when they cannot be listed.
fn disks() -> Vec<DiskInfo> {
    read_disks().unwrap_or_default()
}

/// The release of the live system, from its `/etc/os-release`: `VERSION`,
/// else the image's `IMAGE_VERSION` (a rolling distribution's live image
/// names only its build, `2026.12.19`); empty when it has neither. The
/// release is never built in.
fn release() -> String {
    std::fs::read_to_string("/etc/os-release")
        .map(|text| os_release_version(&text))
        .unwrap_or_default()
}

/// `VERSION`, else `IMAGE_VERSION`, of an os-release file's text.
fn os_release_version(text: &str) -> String {
    let mut fields = zoi_core::utils::parse_os_release(text);
    ["VERSION", "IMAGE_VERSION"]
        .iter()
        .find_map(|key| fields.remove(*key).filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

impl Facts {
    /// Looks at this machine, for an installation of `distro` into
    /// `target` (which `dry_run` only shows).
    #[must_use]
    pub fn detect(distro: &Distro, target: &Path, dry_run: bool) -> Self {
        let uefi = zoios_installer::hardware::uefi();
        let target: PathBuf = target.to_path_buf();
        let offline_target = target.clone();
        let drives_target = target.clone();
        let own = distro.id.clone();
        let installed = distro.clone();
        // Without root nothing can be synced for the system.
        let vantage = if dry_run || !zoi_core::utils::is_effective_root() {
            Vantage::DryRun
        } else {
            Vantage::Target
        };
        Self {
            uefi,
            root: zoi_core::utils::is_effective_root(),
            disks: disks(),
            keymaps: zoios_installer::tui::keymaps(),
            locales: zoios_installer::tui::locales(),
            timezones: zoios_installer::tui::timezones(),
            zone_tab: std::fs::read_to_string(zoios_installer::guess::ZONE_TAB)
                .unwrap_or_default(),
            desktop: std::env::var("XDG_CURRENT_DESKTOP").ok(),
            interfaces: zoios_installer::hardware::interfaces(),
            firmware: zoios_installer::hardware::detect_firmware(distro),
            memory_kib: zoios_installer::hardware::memory_kib(),
            charge_limit: zoios_installer::machine::has_limited_battery(),
            secure_boot: zoi_system::secure_boot::firmware_state(),
            release: release(),
            product: zoios_installer::guess::product(Path::new(
                "/sys/class/dmi/id"
            )),
            inspect: Arc::new(|device| {
                zoios_installer::beside::inspect(device, true)
                    .map_err(|e| format!("{e:#}"))
            }),
            replaceable: Arc::new(move |layout, details, passphrase| {
                zoios_installer::reinstall::check(
                    layout, details, passphrase, &own
                )
                .map_err(|e| format!("{e:#}"))
            }),
            machine: Arc::new(move |config| {
                Machine::detect(uefi, &target).with_disk_details(config)
            }),
            security: Arc::new(move |config, credentials, options| {
                zoios_installer::security::check(
                    &installed,
                    config,
                    credentials,
                    options,
                    vantage
                )
            }),
            offline: Arc::new(move || {
                zoios_installer::offline::detect(&offline_target)
            }),
            drives: Arc::new(move || {
                zoios_installer::report::drives(&drives_target)
                    .map_err(|e| format!("{e:#}"))
            }),
            attach: Arc::new(|network, initiator, password| {
                zoios_installer::netdisk::attach_quietly(
                    network, initiator, password
                )
                .map_err(|e| format!("{e:#}"))?;
                Ok(disks())
            }),
            shrinkable: Arc::new(zoios_installer::shrink::candidates),
            load_drivers: Arc::new(|spec| {
                zoios_installer::drivers::load_quietly(spec)
                    .map_err(|e| format!("{e:#}"))?;
                Ok(disks())
            }),
            drivers: zoios_installer::drivers::detect(),
            rescan: Arc::new(|| {
                Some((read_disks()?, zoios_installer::hardware::interfaces()))
            }),
            load_keymap: Arc::new(crate::system::load_keymap),
            close: Arc::new(crate::worker::close),
            status: Arc::new(live_status)
        }
    }
}

/// Reading the live system's release.
#[cfg(test)]
mod tests {
    use super::os_release_version;

    /// `VERSION` wins; a rolling live image falls back to `IMAGE_VERSION`.
    #[test]
    fn release_from_os_release() {
        assert_eq!(
            os_release_version("NAME=\"A\"\nVERSION=\"1.0 Beta\"\n"),
            "1.0 Beta"
        );
        assert_eq!(
            os_release_version("NAME=Parlex\nIMAGE_VERSION=2026.12.19\n"),
            "2026.12.19"
        );
        assert_eq!(os_release_version("NAME=x\n"), "");
    }
}
