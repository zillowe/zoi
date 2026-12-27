//! Updates of the devices' own firmware (UEFI, SSDs, docks, mice), through
//! the fwupd daemon.
//!
//! [`Fwupd`] asks the daemon over D-Bus for the devices, their updates and
//! what was updated before, and has it install an update. fwupd decides what
//! fits a device, checks the signatures and asks polkit whether the user may:
//! nothing here needs root. What fwupd leaves to its clients is done here:
//! getting the lists of updates and the firmware from the servers it names
//! ([`remote`]), and telling the user what an update means ([`Warning`]).
//!
//! The `zoi system firmware` commands use this, and programs with a window
//! can as they are: nothing is printed or asked here. The functions block, so
//! such programs call them on a thread of their own.

use std::fmt;

use serde::{Serialize, Serializer};

mod fwupd;
mod notes;
mod remote;

pub use fwupd::Fwupd;

/// Why something about firmware did not work.
#[derive(Debug, thiserror::Error)]
pub enum FirmwareError {
    /// There is no fwupd on this system.
    #[error("fwupd, which updates firmware, is not installed")]
    NoFwupd,
    /// fwupd is there but does not answer.
    #[error("fwupd does not answer: {0}")]
    NotRunning(String),
    /// The user may not do it, or did not give the password.
    #[error("fwupd was not allowed to do this: {0}")]
    Refused(String),
    /// The battery is too low, or the power is not plugged in.
    #[error("there is not enough power: {0}")]
    Power(String),
    /// The user has to do something with the device first.
    #[error("{0}")]
    NeedsUser(String),
    /// What was downloaded is not what fwupd expects.
    #[error(
        "the checksum of {file} is wrong (expected {expected}, got {actual}); \
         nothing was installed"
    )]
    Checksum {
        /// The file.
        file: String,
        /// The checksum fwupd names.
        expected: String,
        /// The one it has.
        actual: String
    },
    /// Zoi is in offline mode.
    #[error("the firmware has to be downloaded, and Zoi is offline")]
    Offline,
    /// The download failed.
    #[error("the download failed: {0:#}")]
    Download(anyhow::Error),
    /// The [`Observer`] stopped it, before anything was installed.
    #[error("it was stopped; nothing was installed")]
    Stopped,
    /// Anything else, as fwupd says it.
    #[error("{0}")]
    Failed(String)
}

/// The result of asking fwupd.
pub type Result<T> = std::result::Result<T, FirmwareError>;

/// Flags of a device (`FwupdDeviceFlags`), as far as they matter here.
mod device_flag {
    /// It is a part of the computer.
    pub(super) const INTERNAL: u64 = 1;
    /// It can be updated.
    pub(super) const UPDATABLE: u64 = 1 << 1;
    /// It is only updated with the power plugged in.
    pub(super) const REQUIRE_AC: u64 = 1 << 3;
    /// A server has firmware for it.
    pub(super) const SUPPORTED: u64 = 1 << 5;
    /// The update is done at a restart.
    pub(super) const NEEDS_REBOOT: u64 = 1 << 8;
    /// The update is done once the computer was off.
    pub(super) const NEEDS_SHUTDOWN: u64 = 1 << 17;
    /// The new firmware is used from a later shutdown or restart.
    pub(super) const NEEDS_ACTIVATION: u64 = 1 << 20;
    /// It can be used while it is updated.
    pub(super) const USABLE_DURING_UPDATE: u64 = 1 << 29;
    /// It could be updated without one of its problems.
    pub(super) const UPDATABLE_HIDDEN: u64 = 1 << 37;
    /// An update may lock an encrypted disk.
    pub(super) const AFFECTS_FDE: u64 = 1 << 45;
}

/// The flag of a release (`FwupdReleaseFlags`) that its device's maker did
/// not publish.
const RELEASE_IS_COMMUNITY: u64 = 1 << 7;

/// Protocols whose updates change what the TPM measures at boot.
const MEASURED_PROTOCOLS: [&str; 4] = [
    "org.uefi.capsule",
    "org.uefi.dbx",
    "org.uefi.dbx2",
    "com.uefi.sbat"
];

/// Plugins of fwupd whose devices' updates change what the TPM measures at
/// boot: the system's firmware and the keys and lists of Secure Boot.
const MEASURED_PLUGINS: [&str; 7] = [
    "uefi_capsule",
    "uefi_dbx",
    "uefi_db",
    "uefi_kek",
    "uefi_pk",
    "uefi_sbat",
    "flashrom"
];

/// What happened to a device's last update (`FwupdUpdateState`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// fwupd does not say.
    #[default]
    Unknown,
    /// It is waiting to be done.
    Pending,
    /// It is done.
    Success,
    /// It failed.
    Failed,
    /// It is done after a restart.
    NeedsRestart,
    /// It failed, and may work another time.
    FailedForNow
}

impl State {
    /// The state fwupd calls `number`.
    fn from_number(number: u32) -> Self {
        match number {
            1 => Self::Pending,
            2 => Self::Success,
            3 => Self::Failed,
            4 => Self::NeedsRestart,
            5 => Self::FailedForNow,
            _ => Self::Unknown
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "unknown",
            Self::Pending => "waiting to be installed",
            Self::Success => "installed",
            Self::Failed => "failed",
            Self::NeedsRestart => "waiting for a restart",
            Self::FailedForNow => "failed, and may work another time"
        })
    }
}

/// How much an update matters, as its publisher says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Urgency {
    /// Nobody said.
    #[default]
    Unknown,
    /// It can wait.
    Low,
    /// It should be installed.
    Medium,
    /// It should be installed soon.
    High,
    /// It should be installed at once.
    Critical
}

impl Urgency {
    /// The urgency fwupd calls `number`.
    fn from_number(number: u32) -> Self {
        match number {
            1 => Self::Low,
            2 => Self::Medium,
            3 => Self::High,
            4 => Self::Critical,
            _ => Self::Unknown
        }
    }
}

impl fmt::Display for Urgency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "unknown",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical"
        })
    }
}

/// How full a battery is, and how full it has to be for an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Battery {
    /// How full it is, in percent.
    pub level: u32,
    /// How full it has to be, in percent, if fwupd says.
    pub needed: Option<u32>
}

impl Battery {
    /// The battery fwupd describes with `level` and `needed`, where anything
    /// over 100 means that there is none or that it is not known.
    fn new(level: Option<u32>, needed: Option<u32>) -> Option<Self> {
        let known = |percent: &u32| *percent <= 100;
        Some(Self {
            level: level.filter(known)?,
            needed: needed.filter(known)
        })
    }
}

/// The computer, as far as updates are concerned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Host {
    /// Its name.
    pub product: String,
    /// The version of fwupd.
    pub fwupd: String,
    /// Its battery; none for a computer without.
    pub battery: Option<Battery>
}

/// A device with firmware.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Device {
    /// What fwupd calls it: 40 hexadecimal digits.
    pub id: String,
    /// The kinds of device it is, by which firmware is found.
    pub guids: Vec<String>,
    /// Its name.
    pub name: String,
    /// Its maker.
    pub vendor: String,
    /// What it is.
    pub summary: String,
    /// The version of its firmware.
    pub version: String,
    /// The part of fwupd that looks after it.
    pub plugin: String,
    /// How it is updated.
    pub protocols: Vec<String>,
    /// Whether fwupd can update it, once its `problems` are gone.
    pub updatable: bool,
    /// Whether a server has firmware for it, new or not.
    pub supported: bool,
    /// Why it cannot be updated now.
    pub problems: Vec<String>,
    /// Why fwupd can never update it, or what its last update failed with.
    pub error: String,
    /// What happened to its last update.
    pub state: State,
    /// Its own battery, such as a mouse's.
    pub battery: Option<Battery>,
    /// What the devices that are parts of one thing, such as a dock, have in
    /// common.
    #[serde(skip)]
    pub composite: String,
    /// Its flags, as fwupd sends them.
    #[serde(skip)]
    pub flags: u64,
    /// Its problems, as fwupd sends them.
    #[serde(skip)]
    pub problem_flags: u64
}

impl Device {
    /// Whether it has `flag`.
    fn has(&self, flag: u64) -> bool {
        self.flags & flag != 0
    }

    /// Whether it is a part of the computer.
    #[must_use]
    pub fn is_internal(&self) -> bool {
        self.has(device_flag::INTERNAL)
    }

    /// Whether it cannot be updated now; its `problems` say why.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.problem_flags != 0 || !self.has(device_flag::UPDATABLE)
    }

    /// Whether an update of it changes what the TPM measures at boot (its
    /// PCRs), so that a disk the TPM unlocks asks for its passphrase.
    ///
    /// fwupd's own flag is not enough: it says so only where it finds
    /// `BitLocker`, snapd's encryption or systemd's `pcrlock`, and not for a
    /// LUKS disk enrolled with `systemd-cryptenroll`.
    #[must_use]
    pub fn is_measured(&self) -> bool {
        self.has(device_flag::AFFECTS_FDE)
            || MEASURED_PLUGINS.contains(&self.plugin.as_str())
            || self
                .protocols
                .iter()
                .any(|p| MEASURED_PROTOCOLS.contains(&p.as_str()))
    }

    /// What finishes an update of it.
    #[must_use]
    pub fn finish(&self) -> Finish {
        if self.has(device_flag::NEEDS_SHUTDOWN) {
            Finish::ShutDown
        } else if self
            .has(device_flag::NEEDS_REBOOT | device_flag::NEEDS_ACTIVATION)
            || self.state == State::NeedsRestart
        {
            Finish::Restart
        } else {
            Finish::Nothing
        }
    }

    /// Whether `wanted` means this device: the start of its ID (4 characters
    /// or more), one of its GUIDs, or a part of its name.
    #[must_use]
    pub fn is_called(&self, wanted: &str) -> bool {
        let wanted = wanted.trim().to_lowercase();
        !wanted.is_empty()
            && ((wanted.len() >= 4 && self.id.starts_with(&wanted))
                || self.guids.contains(&wanted)
                || self.name.to_lowercase().contains(&wanted))
    }
}

/// A version of a device's firmware.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Release {
    /// The version.
    pub version: String,
    /// What the firmware is, in a line.
    pub summary: String,
    /// What is new, as plain text; empty when the maker does not say.
    pub notes: String,
    /// How much it matters.
    pub urgency: Urgency,
    /// The known security problems it fixes, such as `CVE-2026-0001`.
    pub fixes: Vec<String>,
    /// Who published it.
    pub vendor: String,
    /// A page with more about it.
    pub details: String,
    /// When it was published, in seconds since 1970; 0 if it is not known.
    pub published: u64,
    /// The size of the firmware in bytes; 0 if it is not known.
    pub size: u64,
    /// How long installing it takes, in seconds; 0 if it is not known.
    pub duration: u32,
    /// Whether the device's maker neither made nor supports it.
    pub community: bool,
    /// The server it is on, as fwupd calls it.
    pub remote: String,
    /// Where the file is.
    #[serde(skip)]
    pub locations: Vec<String>,
    /// The checksums of the file.
    #[serde(skip)]
    pub checksums: Vec<String>
}

/// Newer firmware for a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Update {
    /// The device.
    pub device: Device,
    /// The versions newer than the device's, at least one. The first is the
    /// one to install: the newest, unless the device has to be given each in
    /// its turn.
    pub releases: Vec<Release>
}

impl Update {
    /// The version to install.
    #[must_use]
    pub fn release(&self) -> Option<&Release> {
        self.releases.first()
    }

    /// Whether it cannot be installed now; the device's `problems` say why.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.device.is_blocked()
    }

    /// What the user has to know before it is installed on `host`.
    #[must_use]
    pub fn warnings(&self, host: &Host) -> Vec<Warning> {
        let device = &self.device;
        let mut warnings = Vec::new();
        if device.is_measured() {
            warnings.push(Warning::Unlock);
        }
        if let Some(battery) = host.battery
            && (device.is_internal() || device.has(device_flag::REQUIRE_AC))
        {
            warnings.push(Warning::PlugIn(battery));
        }
        if device.is_internal() {
            warnings.push(Warning::KeepOn);
        } else {
            warnings.push(Warning::KeepConnected);
        }
        if !device.has(device_flag::USABLE_DURING_UPDATE) {
            warnings.push(Warning::NotUsable);
        }
        if self.release().is_some_and(|release| release.community) {
            warnings.push(Warning::Community);
        }
        match device.finish() {
            Finish::Nothing => {}
            Finish::Restart => warnings.push(Warning::Restart),
            Finish::ShutDown => warnings.push(Warning::ShutDown)
        }
        warnings
    }
}

/// Something to know before an update is installed.
///
/// It is displayed as whole sentences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    /// A disk that the TPM unlocks asks for its passphrase afterwards.
    Unlock,
    /// The power has to be plugged in. Holds the computer's battery.
    PlugIn(Battery),
    /// The computer must not be switched off.
    KeepOn,
    /// The device must stay connected.
    KeepConnected,
    /// The device does not work meanwhile.
    NotUsable,
    /// The device's maker has nothing to do with this firmware.
    Community,
    /// The computer has to be restarted.
    Restart,
    /// The computer has to be shut down.
    ShutDown
}

impl Warning {
    /// Whether something can be lost by not heeding it, so that it should
    /// stand out.
    #[must_use]
    pub fn is_serious(self) -> bool {
        matches!(self, Self::Unlock | Self::PlugIn(_) | Self::Community)
    }

    /// Its short name, in the output for programs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Unlock => "unlock",
            Self::PlugIn(_) => "plug-in",
            Self::KeepOn => "keep-on",
            Self::KeepConnected => "keep-connected",
            Self::NotUsable => "not-usable",
            Self::Community => "community",
            Self::Restart => "restart",
            Self::ShutDown => "shut-down"
        }
    }
}

impl Serialize for Warning {
    fn serialize<S: Serializer>(
        &self,
        serializer: S
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unlock => {
                "This changes what the TPM measures (its PCRs). A disk that \
                 the TPM unlocks asks for its passphrase or recovery key at \
                 the next start: have it at hand before you go on."
            }
            Self::PlugIn(battery) => {
                f.write_str(
                    "Plug in the power, and leave it plugged in until the \
                     update is done."
                )?;
                return match battery.needed {
                    Some(needed) => write!(
                        f,
                        " The battery has to be at {needed}% or more; it is \
                         at {}%.",
                        battery.level
                    ),
                    None => Ok(())
                };
            }
            Self::KeepOn => {
                "Do not switch the computer off while it is updated, also when \
                 it restarts for that."
            }
            Self::KeepConnected => {
                "Leave the device connected until the update is done."
            }
            Self::NotUsable => "The device may not work while it is updated.",
            Self::Community => {
                "This firmware is from members of the community, not from the \
                 device's maker, who does not support it. It may end the \
                 warranty."
            }
            Self::Restart => "The computer has to be restarted to finish it.",
            Self::ShutDown => {
                "The computer has to be shut down and started again to finish \
                 it."
            }
        })
    }
}

/// A device whose updates could not be asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unchecked {
    /// The device.
    pub device: Device,
    /// Why, as fwupd says it.
    pub error: String
}

/// The updates there are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Updates {
    /// The devices with newer firmware.
    pub updates: Vec<Update>,
    /// The devices that could not be checked.
    pub unchecked: Vec<Unchecked>
}

/// An update that was installed, or tried, before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Past {
    /// The device's name.
    pub device: String,
    /// What fwupd calls the device.
    pub device_id: String,
    /// The version before.
    pub from: String,
    /// The version installed.
    pub to: String,
    /// How it went.
    pub state: State,
    /// Why it failed.
    pub error: String,
    /// When, in seconds since 1970; 0 if it is not known.
    pub time: u64
}

/// What finishes an update.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Finish {
    /// Nothing: it is done.
    #[default]
    Nothing,
    /// A restart of the computer.
    Restart,
    /// Shutting the computer down and starting it again.
    ShutDown
}

/// What came of installing an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// It is installed, up to what finishes it.
    Installed(Finish),
    /// The device has no update any more, as when it was updated together
    /// with another part of the same thing.
    AlreadyDone
}

/// What is being done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The list of updates is fetched from the server of this name.
    Refreshing(String),
    /// The firmware is downloaded.
    Downloading {
        /// How many bytes are there.
        done: u64,
        /// How many it will be; 0 if it is not known.
        total: u64
    },
    /// fwupd waits for the user's password.
    Authorising,
    /// fwupd installs it. It cannot be stopped any more.
    Installing {
        /// What it does to the device.
        action: &'static str,
        /// How far that is, in percent, if it is known.
        percent: Option<u32>
    },
    /// The user has to do this with the device now, such as pressing a button
    /// on it.
    Ask(String)
}

/// Follows what is done, and can stop it until fwupd installs something.
pub trait Observer {
    /// This is done now.
    fn step(&self, step: Step);

    /// Whether to stop.
    fn stopped(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An update of a device with `flags`, by `plugin`.
    fn update(flags: u64, plugin: &str) -> Update {
        Update {
            device: Device {
                id: "0123456789abcdef0123456789abcdef01234567".to_string(),
                guids: vec!["f3412d03-864d-5d7d-8c1e-f839a51df1c4".to_string()],
                name: "System Firmware".to_string(),
                plugin: plugin.to_string(),
                updatable: true,
                flags,
                ..Device::default()
            },
            releases: vec![Release::default()]
        }
    }

    #[test]
    fn system_firmware_warns_of_the_tpm_the_power_and_the_restart() {
        // As fwupd sends them for a UEFI capsule on a system whose LUKS disk
        // it knows nothing of: without `affects-fde`.
        let flags = device_flag::INTERNAL
            | device_flag::REQUIRE_AC
            | device_flag::NEEDS_REBOOT;
        let battery = Battery {
            level: 40,
            needed: Some(30)
        };
        let laptop = Host {
            battery: Some(battery),
            ..Host::default()
        };
        let update = update(flags, "uefi_capsule");
        assert_eq!(
            update.warnings(&laptop),
            [
                Warning::Unlock,
                Warning::PlugIn(battery),
                Warning::KeepOn,
                Warning::NotUsable,
                Warning::Restart
            ]
        );
        assert!(
            Warning::PlugIn(battery)
                .to_string()
                .ends_with("at 30% or more; it is at 40%.")
        );
        // Nothing to plug in on a desktop.
        assert!(
            !update
                .warnings(&Host::default())
                .iter()
                .any(|w| matches!(w, Warning::PlugIn(_)))
        );
    }

    #[test]
    fn a_mouse_warns_only_of_itself() {
        let update =
            update(device_flag::USABLE_DURING_UPDATE, "logitech_hidpp");
        let laptop = Host {
            battery: Battery::new(Some(40), None),
            ..Host::default()
        };
        assert_eq!(update.warnings(&laptop), [Warning::KeepConnected]);
    }

    #[test]
    fn the_lists_of_secure_boot_are_measured() {
        for plugin in ["uefi_dbx", "uefi_db", "uefi_kek"] {
            assert!(update(0, plugin).device.is_measured(), "{plugin}");
        }
        let mut other = update(0, "nvme").device;
        assert!(!other.is_measured());
        other.protocols = vec!["org.uefi.dbx2".to_string()];
        assert!(other.is_measured());
    }

    #[test]
    fn a_battery_over_100_percent_is_none() {
        assert_eq!(Battery::new(Some(101), Some(10)), None);
        assert_eq!(Battery::new(None, None), None);
        assert_eq!(
            Battery::new(Some(80), Some(101)),
            Some(Battery {
                level: 80,
                needed: None
            })
        );
    }

    #[test]
    fn a_device_is_found_by_id_guid_and_name() {
        let device = update(0, "").device;
        for wanted in [
            "0123",
            "F3412D03-864d-5d7d-8c1e-f839a51df1c4",
            "system firm"
        ] {
            assert!(device.is_called(wanted), "{wanted}");
        }
        for wanted in ["", " ", "012", "f3412d03", "dock"] {
            assert!(!device.is_called(wanted), "{wanted}");
        }
    }
}
