//! Newer firmware for the computer and its devices, which fwupd installs.
//!
//! What fwupd is asked, and how, is in `zoi_system::firmware`, as for `zoi
//! system firmware`; here is what the window makes of it. Nothing here
//! restarts the computer.

#[cfg(target_os = "linux")]
mod fwupd;
#[cfg(not(target_os = "linux"))]
mod nowhere;

#[cfg(target_os = "linux")]
pub(crate) use self::fwupd::{carry_out, read};
#[cfg(not(target_os = "linux"))]
pub(crate) use self::nowhere::{carry_out, read};

/// Newer firmware for a device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Offer {
    /// What fwupd calls the device.
    pub id: String,
    /// The device's name.
    pub title: String,
    /// Who makes it.
    pub vendor: String,
    /// The version it has; empty if that is not known.
    pub from: String,
    /// The new version.
    pub to: String,
    /// What is new, as plain text; empty when its maker does not say.
    pub news: String,
    /// The known security problems it fixes.
    pub fixes: Vec<String>,
    /// A page with more about it; empty when there is none.
    pub details: String,
    /// Bytes to download; 0 if that is not known.
    pub bytes: u64,
    /// How long installing it takes, in seconds; 0 if that is not known.
    pub seconds: u32,
    /// Whether the power has to be plugged in.
    pub charger: bool,
    /// What finishes it.
    pub finish: Option<Finish>,
    /// Whether a disk that the TPM unlocks asks for its passphrase then.
    pub unlocks: bool,
    /// What must not be missed before it is installed, as sentences.
    pub grave: Vec<String>,
    /// What else there is to know before, as sentences.
    pub notes: Vec<String>,
    /// Why it cannot be installed now, as a sentence.
    pub blocked: Option<String>
}

impl Offer {
    /// What installs it.
    #[must_use]
    pub fn order(&self) -> Order {
        Order {
            id: self.id.clone(),
            title: self.title.clone(),
            to: self.to.clone(),
            unlocks: self.unlocks
        }
    }
}

/// Installing newer firmware, once everything about it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// What fwupd calls the device.
    pub id: String,
    /// The device's name.
    pub title: String,
    /// The version to install, and no other.
    pub to: String,
    /// Whether a disk that the TPM unlocks asks for its passphrase then.
    pub unlocks: bool
}

/// What finishes an update of firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Finish {
    /// A restart of the computer.
    Restart,
    /// Shutting the computer down and starting it again.
    ShutDown
}

impl Finish {
    /// What the user has to do.
    #[must_use]
    pub fn line(self) -> &'static str {
        match self {
            Self::Restart => {
                "Restart the computer to finish the firmware update."
            }
            Self::ShutDown => {
                "Shut the computer down and start it again to finish the \
                 firmware update."
            }
        }
    }

    /// What finishes an update that ended with `lines`.
    #[must_use]
    pub fn of(lines: &[String]) -> Option<Self> {
        let first = lines.first()?;
        [Self::Restart, Self::ShutDown]
            .into_iter()
            .find(|finish| finish.line() == first)
    }
}

/// What there is to know while the computer finishes an update.
pub const MEANWHILE: &str = "It can take some minutes. Leave the power \
                             plugged in, and do not switch the computer off \
                             until it has started again.";

/// What fwupd knows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// The devices with newer firmware.
    pub offers: Vec<Offer>,
    /// What could not be checked, each with the reason.
    pub unchecked: Vec<String>,
    /// What finishes the updates that were installed before.
    pub finish: Option<Finish>
}

impl Found {
    /// The newer firmware for the device `id`.
    #[must_use]
    pub fn offer(&self, id: &str) -> Option<&Offer> {
        self.offers.iter().find(|offer| offer.id == id)
    }
}
