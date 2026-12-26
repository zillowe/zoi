//! What is said when something goes wrong: what happened, and what to do.

use zoi_media::Error;
use zoi_media::drive::{DriveError, Holder, Refusal};
use zoi_media::write::WriteError;

use crate::pace::size;

/// Something that went wrong, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    /// What happened.
    pub title: String,
    /// What that means, and what to do.
    pub text: String,
    /// What the button says that tries again, if that can help.
    pub again: Option<&'static str>,
    /// What the program would tell its makers.
    pub detail: Option<String>
}

impl Trouble {
    /// Trouble that cannot be tried away.
    fn new(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
            again: None,
            detail: None
        }
    }

    /// With a button that tries again.
    fn again(mut self, label: &'static str) -> Self {
        self.again = Some(label);
        self
    }

    /// With what the program would tell its makers.
    fn detail(mut self, detail: &impl ToString) -> Self {
        self.detail = Some(detail.to_string());
        self
    }
}

/// What to say of `error`, which came up with an image of `name`, whose
/// releases `signer` signs.
#[must_use]
pub fn of_image(error: &Error, name: &str, signer: &str) -> Trouble {
    match error {
        Error::Cancelled => {
            Trouble::new("Stopped", "Nothing was written.").again("Start again")
        }
        Error::Unreachable { host, detail } => Trouble::new(
            format!("Cannot reach {host}"),
            "Check your connection and try again, or go back and choose an \
             ISO file on this computer."
        )
        .again("Try again")
        .detail(detail),
        Error::WrongSignature { .. } => Trouble::new(
            "Do not use this release",
            format!(
                "It is not signed by {signer}. Somebody may have changed it. \
                 Nothing was written."
            )
        )
        .detail(error),
        Error::WrongContent { .. } => Trouble::new(
            format!("This release of {name} is not right"),
            "Its files do not belong together. Try again later."
        )
        .again("Try again")
        .detail(error),
        Error::NothingOffered => Trouble::new(
            format!("There is no release of {name} for this app yet"),
            "It only offers releases that it can check. Look again later, or \
             go back and choose an ISO file on this computer."
        )
        .again("Look again"),
        Error::WrongChecksum { .. } => Trouble::new(
            "The download is damaged",
            "It is not what the signed list says, or somebody changed it. It \
             was deleted."
        )
        .again("Download again")
        .detail(error),
        Error::NoSpace { needed, free } => Trouble::new(
            "Not enough space for the download",
            format!(
                "{} are needed, and {} are free. Make some room and try again.",
                size(*needed),
                size(*free)
            )
        )
        .again("Try again"),
        Error::File { file, detail } => Trouble::new(
            "A file cannot be used",
            format!("{file} cannot be read or written.")
        )
        .again("Try again")
        .detail(detail),
        Error::MissingKey(_) => Trouble::new(
            "This app is not complete",
            format!(
                "It cannot check who made {name}. Get the app again from our \
                 website."
            )
        )
        .detail(error)
    }
}

/// What to say when the desktop cannot show its window for choosing a file,
/// for the reason `detail`.
#[must_use]
pub fn of_file_window(detail: &str) -> Trouble {
    Trouble::new(
        "Cannot open the window for choosing a file",
        if cfg!(target_os = "linux") {
            "Drop the ISO file here instead. The window needs the \
             xdg-desktop-portal service and the part of it for your desktop."
        } else {
            "Drop the ISO file here instead."
        }
    )
    .detail(&detail)
}

/// What to say when the drives cannot be listed.
#[must_use]
pub fn of_drives(error: &DriveError) -> Trouble {
    match error {
        DriveError::NoService(_) => Trouble::new(
            "Cannot look for USB drives",
            if cfg!(target_os = "linux") {
                "This app needs the udisks2 service. Install the package \
                 udisks2 and try again."
            } else {
                "A program that belongs to your system did not start."
            }
        ),
        _ => Trouble::new(
            "Cannot look for USB drives",
            "Something went wrong with the service for them."
        )
    }
    .again("Try again")
    .detail(error)
}

/// What to say when the drive called `drive` could not be written, or not be
/// made a normal one.
#[must_use]
pub fn of_drive(error: &WriteError, drive: &str) -> Trouble {
    let unwritten = "Nothing was written to it.";
    match error {
        WriteError::Cancelled => Trouble::new(
            "Stopped",
            format!(
                "If writing had begun, {drive} is empty now. You can write it \
                 again, or make it a normal drive."
            )
        )
        .again("Start again"),
        WriteError::Changed => Trouble::new(
            "The drive changed",
            format!(
                "It is not the one you chose any more. {unwritten} Choose \
                 again."
            )
        )
        .again("Choose again"),
        WriteError::Refused(refusal) => Trouble::new(
            "This drive cannot be used",
            match refusal {
                Refusal::System => {
                    "The running system uses it. Nothing was written to it."
                }
                Refusal::Internal => {
                    "It is a disk of this computer. Nothing was written to it."
                }
                Refusal::HoldsImage => {
                    "The ISO file is on it. Copy the file to this computer \
                     first."
                }
                Refusal::Empty => {
                    "There is nothing in it. Plug the drive in again."
                }
                Refusal::ReadOnly => {
                    "It is write protected. Look for a small switch on it."
                }
                Refusal::Sectors => {
                    "It is built in a way that computers cannot start from. \
                     Use another one."
                }
            }
        )
        .again("Choose again"),
        WriteError::TooSmall { drive, image } => Trouble::new(
            "This drive is too small",
            format!(
                "It holds {}. The image needs {}.",
                size(*drive),
                size(*image)
            )
        )
        .again("Choose again"),
        WriteError::Image(detail) => Trouble::new(
            "The image cannot be read",
            "It may have been moved or deleted. If writing had begun, the \
             drive is empty now."
        )
        .detail(detail),
        WriteError::ImageChanged => Trouble::new(
            "The image changed",
            format!(
                "It is not the one that was checked any more. {drive} is \
                 empty now."
            )
        ),
        WriteError::ReadBack => Trouble::new(
            "The drive did not keep what was written",
            format!("{drive} may be broken. Use another one.")
        )
        .again("Try again"),
        WriteError::Drive(error) => of_drive_error(error, drive)
    }
}

/// What to say of `error` with the drive called `drive`.
fn of_drive_error(error: &DriveError, drive: &str) -> Trouble {
    match error {
        DriveError::NoService(_) => of_drives(error),
        DriveError::NotAllowed => Trouble::new(
            "You did not allow it",
            if cfg!(windows) {
                format!(
                    "Writing to {drive} needs your permission. Nothing was \
                     written to it."
                )
            } else if cfg!(target_os = "macos") {
                format!(
                    "Writing to {drive} needs your password. Nothing was \
                     written to it. If you gave it, allow this app to use \
                     removable drives in System Settings, under Privacy & \
                     Security."
                )
            } else {
                format!(
                    "Writing to {drive} needs your password. Nothing was \
                     written to it."
                )
            }
        )
        .again("Try again"),
        DriveError::InUse(detail) => Trouble::new(
            "The drive is in use",
            format!(
                "Another program uses {drive}. Close its files and folders \
                 and try again."
            )
        )
        .again("Try again")
        .detail(detail),
        DriveError::Held(holder) => {
            let (what, command) = match holder {
                Holder::Volumes(name) => (
                    format!("the LVM volume group {name}"),
                    format!("sudo vgchange -an {name}")
                ),
                Holder::Raid(name) => (
                    format!("the RAID {name}"),
                    format!("sudo mdadm --stop /dev/{name}")
                ),
                Holder::Encryption(name) => (
                    format!("the encrypted storage {name}"),
                    format!("sudo cryptsetup close {name}")
                )
            };
            Trouble::new(
                "The drive is in use",
                format!(
                    "Your system uses {drive} for {what}. Eject that in the \
                     file manager if it is open there. Then turn it off with \
                     this command in a terminal, and try again."
                )
            )
            .again("Try again")
            .detail(&command)
        }
        DriveError::ReadOnly => Trouble::new(
            "The drive is write protected",
            "Look for a small switch on it."
        )
        .again("Try again"),
        DriveError::Gone => Trouble::new(
            "The drive was unplugged",
            "If writing had begun, it cannot be used until you write it again."
        )
        .again("Choose again"),
        DriveError::Failed(detail) => Trouble::new(
            "Something went wrong with the drive",
            format!(
                "If writing had begun, {drive} cannot be used until you write \
                 it again. If this happens again, it may be broken."
            )
        )
        .again("Try again")
        .detail(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every error with an image there is.
    fn of_images() -> Vec<Trouble> {
        let text = || "x".to_string();
        [
            Error::Cancelled,
            Error::Unreachable {
                host: "gitlab.com".to_string(),
                detail: text()
            },
            Error::WrongSignature {
                file: text(),
                detail: text()
            },
            Error::WrongContent {
                file: text(),
                detail: text()
            },
            Error::NothingOffered,
            Error::WrongChecksum { file: text() },
            Error::NoSpace {
                needed: 2_900_000_000,
                free: 1_100_000_000
            },
            Error::File {
                file: text(),
                detail: text()
            },
            Error::MissingKey(text())
        ]
        .iter()
        .map(|error| of_image(error, "Parlex Linux", "Zillowe"))
        .collect()
    }

    /// Every error with a drive there is.
    fn of_all_drives() -> Vec<Trouble> {
        let text = || "x".to_string();
        [
            WriteError::Cancelled,
            WriteError::Changed,
            WriteError::Refused(Refusal::System),
            WriteError::Refused(Refusal::Internal),
            WriteError::Refused(Refusal::HoldsImage),
            WriteError::Refused(Refusal::Empty),
            WriteError::Refused(Refusal::ReadOnly),
            WriteError::Refused(Refusal::Sectors),
            WriteError::TooSmall {
                drive: 2_000_000_000,
                image: 2_900_000_000
            },
            WriteError::Image(text()),
            WriteError::ImageChanged,
            WriteError::ReadBack,
            WriteError::Drive(DriveError::NoService(text())),
            WriteError::Drive(DriveError::NotAllowed),
            WriteError::Drive(DriveError::InUse(text())),
            WriteError::Drive(DriveError::Held(Holder::Volumes(text()))),
            WriteError::Drive(DriveError::Held(Holder::Raid(text()))),
            WriteError::Drive(DriveError::Held(Holder::Encryption(text()))),
            WriteError::Drive(DriveError::ReadOnly),
            WriteError::Drive(DriveError::Gone),
            WriteError::Drive(DriveError::Failed(text()))
        ]
        .iter()
        .map(|error| of_drive(error, "SanDisk Ultra"))
        .collect()
    }

    #[test]
    fn everything_that_goes_wrong_is_said_in_plain_words() {
        for trouble in of_images()
            .into_iter()
            .chain(of_all_drives())
            .chain([of_file_window("x")])
        {
            assert!(!trouble.title.ends_with('.'), "{trouble:?}");
            assert!(trouble.text.ends_with('.'), "{trouble:?}");
            for text in [&trouble.title, &trouble.text] {
                assert!(!text.contains("  "), "{trouble:?}");
                for word in ["error", "failed", "invalid", "sorry", "please"] {
                    assert!(
                        !text.to_lowercase().contains(word),
                        "{word}: {trouble:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_wrong_signature_cannot_be_tried_away() {
        let wrong = Error::WrongSignature {
            file: "release.json".to_string(),
            detail: String::new()
        };
        let trouble = of_image(&wrong, "Parlex Linux", "Zillowe");
        assert_eq!(trouble.again, None);
        assert!(trouble.text.contains("not signed by Zillowe"));
    }

    #[test]
    fn what_holds_a_drive_comes_with_the_command() {
        let error = DriveError::Held(Holder::Volumes("vgs".to_string()));
        let trouble = of_drive(&WriteError::Drive(error), "SanDisk Ultra");
        assert!(trouble.text.contains("LVM volume group vgs"));
        assert_eq!(trouble.detail.as_deref(), Some("sudo vgchange -an vgs"));
    }

    #[test]
    fn numbers_say_what_is_missing() {
        let small = WriteError::TooSmall {
            drive: 2_000_000_000,
            image: 2_900_000_000
        };
        assert_eq!(
            of_drive(&small, "x").text,
            "It holds 2 GB. The image needs 2.9 GB."
        );
    }
}
