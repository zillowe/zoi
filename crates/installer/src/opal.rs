//! The encryption some drives do themselves (TCG OPAL, self-encrypting
//! drives), through cryptsetup's `--hw-opal`: the drive locks the partition
//! when it loses power, and LUKS keeps the key that unlocks it.
//!
//! The drive's own administrator password is the disk's passphrase. It is
//! only needed to erase the partition (`cryptsetup luksErase`).

use anyhow::{Result, anyhow};

use crate::config::Opal;
use crate::run::Runner;

#[cfg(target_os = "linux")]
mod ioctl {
    //! What the kernel knows of a drive.

    use std::os::fd::AsRawFd;

    /// The drive has OPAL, and can lock parts of itself.
    const USABLE: u32 = 0b11;

    /// The kernel's `struct opal_status`.
    #[repr(C)]
    #[derive(Debug, Default)]
    pub(super) struct Status {
        /// `OPAL_FL_*`.
        flags: u32,
        /// Unused.
        reserved: u32
    }

    nix::ioctl_read!(
        /// `IOC_OPAL_GET_STATUS`.
        opal_status,
        b'p',
        236,
        Status
    );

    /// See [`super::supported`].
    pub(super) fn supported(device: &str) -> bool {
        let Ok(file) = std::fs::File::open(device) else {
            return false;
        };
        let mut status = Status::default();
        // SAFETY: the descriptor is open for the whole call, and the kernel
        // writes one `struct opal_status` to the pointer, which `Status` is.
        let asked = unsafe { opal_status(file.as_raw_fd(), &raw mut status) };
        asked.is_ok() && status.flags & USABLE == USABLE
    }
}

/// Whether the disk `device` can encrypt itself.
#[cfg(target_os = "linux")]
#[must_use]
pub fn supported(device: &str) -> bool {
    ioctl::supported(device)
}

/// Only Linux is asked.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn supported(_device: &str) -> bool {
    false
}

/// The option of `cryptsetup luksFormat` for `opal`.
#[must_use]
pub fn option(opal: Opal) -> &'static str {
    match opal {
        Opal::WithSoftware => "--hw-opal",
        Opal::Only => "--hw-opal-only"
    }
}

/// The partitions in `lsblk`'s output (path and filesystem) that hold LUKS.
fn luks_partitions(lsblk: &str) -> Vec<String> {
    lsblk
        .lines()
        .filter_map(|line| line.trim().split_once(' '))
        .filter(|(_, fstype)| fstype.trim() == "crypto_LUKS")
        .map(|(path, _)| path.to_string())
        .collect()
}

/// Unlocks what an earlier system had the drive `device` lock, so that it
/// can be erased: the drive refuses writes there. `passphrase` is taken for
/// the drive's administrator password.
///
/// # Errors
///
/// Returns an error if the drive does not take it.
pub fn release(
    runner: &mut Runner,
    device: &str,
    passphrase: Option<&str>
) -> Result<()> {
    if runner.dry_run() {
        return Ok(());
    }
    let listed = Runner::query("lsblk", &["-nrpo", "PATH,FSTYPE", device])
        .unwrap_or_default();
    for partition in luks_partitions(&listed) {
        let locked = Runner::query(
            "cryptsetup",
            &["luksDump", "--dump-json-metadata", &partition]
        )
        .is_ok_and(|header| header.contains("hw-opal"));
        if !locked {
            continue;
        }
        runner.stage(&format!("Releasing {partition} from the drive's lock"));
        runner
            .run_with_secret(
                "cryptsetup",
                &["luksErase", "--batch-mode", "--key-file=-", &partition],
                passphrase.unwrap_or_default()
            )
            .map_err(|e| {
                anyhow!(
                    "{e}: {device} locks {partition} itself (OPAL), with \
                     another password. Release it with 'cryptsetup luksErase \
                     {partition}' and that password, or erase the whole drive \
                     with 'cryptsetup luksErase --hw-opal-factory-reset \
                     {device}' and the PSID printed on its label"
                )
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luks_partitions_are_found_in_the_list() {
        let list = "/dev/sda \n/dev/sda1 vfat\n/dev/sda2 \
                    crypto_LUKS\n/dev/mapper/root btrfs\n";
        assert_eq!(luks_partitions(list), ["/dev/sda2"]);
        assert_eq!(luks_partitions(""), Vec::<String>::new());
    }

    #[test]
    fn what_is_no_drive_does_not_encrypt_itself() {
        assert!(!supported("/dev/null"));
        assert!(!supported("/nonexistent"));
    }
}
