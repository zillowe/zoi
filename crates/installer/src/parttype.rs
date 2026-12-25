//! GPT partition types, as the installer writes them for sfdisk and reads
//! them back from sfdisk and lsblk.
//!
//! The type GUIDs come from the `gpt` crate's [`gpt::partition_types`]; only
//! the extended boot loader partition, which it does not have, is defined
//! here. Comparisons parse the GUID, so the case sfdisk or lsblk print it in
//! does not matter.

use gpt::partition_types as types;
use uuid::Uuid;

/// EFI system partition.
pub const ESP: Uuid = types::EFI.guid;

/// BIOS boot partition (where GRUB and Limine put their next stage on a
/// GPT disk booted by BIOS).
pub const BIOS_BOOT: Uuid = types::BIOS.guid;

/// Extended boot loader partition (XBOOTLDR, "Linux extended boot"): a FAT
/// `/boot` systemd-boot reads beside the ESP. Defined by the UAPI Group's
/// Discoverable Partitions Specification,
/// <https://uapi-group.org/specifications/specs/discoverable_partitions_specification/>;
/// the `gpt` crate has no constant for it.
pub const XBOOTLDR: Uuid = uuid::uuid!("BC13C2FF-59E6-4262-A352-B275FD6F7172");

/// Linux root partition of the architecture the installer is built for.
#[cfg(target_arch = "aarch64")]
pub const ROOT: Uuid = types::LINUX_ROOT_ARM_64.guid;
/// Linux root partition of the architecture the installer is built for.
#[cfg(target_arch = "arm")]
pub const ROOT: Uuid = types::LINUX_ROOT_ARM_32.guid;
/// Linux root partition of the architecture the installer is built for.
#[cfg(target_arch = "x86")]
pub const ROOT: Uuid = types::LINUX_ROOT_X86.guid;
/// Linux root partition of the architecture the installer is built for.
#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "x86"
)))]
pub const ROOT: Uuid = types::LINUX_ROOT_X64.guid;

/// The name cfdisk gives [`ROOT`].
#[cfg(target_arch = "aarch64")]
pub const ROOT_NAME: &str = "Linux root (ARM-64)";
/// The name cfdisk gives [`ROOT`].
#[cfg(target_arch = "arm")]
pub const ROOT_NAME: &str = "Linux root (ARM)";
/// The name cfdisk gives [`ROOT`].
#[cfg(target_arch = "x86")]
pub const ROOT_NAME: &str = "Linux root (x86)";
/// The name cfdisk gives [`ROOT`].
#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "x86"
)))]
pub const ROOT_NAME: &str = "Linux root (x86-64)";

/// The Linux root partitions of the architectures, and the names cfdisk
/// gives them. One of another architecture is another system's.
pub const ROOTS: [(Uuid, &str); 4] = [
    (types::LINUX_ROOT_X64.guid, "Linux root (x86-64)"),
    (types::LINUX_ROOT_ARM_64.guid, "Linux root (ARM-64)"),
    (types::LINUX_ROOT_X86.guid, "Linux root (x86)"),
    (types::LINUX_ROOT_ARM_32.guid, "Linux root (ARM)")
];

/// `/home` partition.
pub const HOME: Uuid = types::LINUX_HOME.guid;

/// Swap partition.
pub const SWAP: Uuid = types::LINUX_SWAP.guid;

/// LVM physical volume.
pub const LVM: Uuid = types::LINUX_LVM.guid;

/// Linux RAID member.
pub const RAID: Uuid = types::LINUX_RAID.guid;

/// LUKS volume (of unspecified use).
pub const LUKS: Uuid = types::LINUX_LUKS.guid;

/// Linux filesystem (of unspecified use).
pub const LINUX_FS: Uuid = types::LINUX_FS.guid;

/// Microsoft basic data (Windows' NTFS volumes).
pub const MICROSOFT_BASIC: Uuid = types::BASIC.guid;

/// Microsoft reserved partition.
pub const MICROSOFT_RESERVED: Uuid = types::MICROSOFT_RESERVED.guid;

/// Windows recovery environment.
pub const WINDOWS_RECOVERY: Uuid = types::WINDOWS_RECOVERY.guid;

/// `guid` as sfdisk takes it: uppercase and hyphenated.
#[must_use]
pub fn sfdisk(guid: Uuid) -> String {
    guid.hyphenated().to_string().to_ascii_uppercase()
}

/// Whether `kind` (as sfdisk or lsblk print it) is `guid`.
#[must_use]
pub fn is(kind: &str, guid: Uuid) -> bool {
    Uuid::parse_str(kind.trim()).is_ok_and(|parsed| parsed == guid)
}

/// Whether `kind` is a Linux root partition, of any architecture.
#[must_use]
pub fn is_root(kind: &str) -> bool {
    ROOTS.iter().any(|(guid, _)| is(kind, *guid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_of_every_architecture_are_known() {
        assert!(ROOTS.contains(&(ROOT, ROOT_NAME)));
        for (guid, name) in ROOTS {
            assert!(is_root(&sfdisk(guid)), "{name}");
            assert_eq!(crate::manual::type_name(&sfdisk(guid)), name);
        }
        assert!(!is_root(&sfdisk(HOME)));
    }

    #[test]
    fn types_are_the_guids_sfdisk_and_lsblk_print() {
        for (guid, printed) in [
            (ESP, "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"),
            (BIOS_BOOT, "21686148-6449-6E6F-744E-656564454649"),
            (XBOOTLDR, "BC13C2FF-59E6-4262-A352-B275FD6F7172"),
            (HOME, "933AC7E1-2EB4-4F13-B844-0E14E2AEF915"),
            (SWAP, "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F"),
            (LVM, "E6D6D379-F507-44C2-A23C-238F2A3DF928"),
            (RAID, "A19D880F-05FC-4D3B-A006-743F0F84911E"),
            (LUKS, "CA7D7CCB-63ED-4C53-861C-1742536059CC"),
            (LINUX_FS, "0FC63DAF-8483-4772-8E79-3D69D8477DE4"),
            (MICROSOFT_BASIC, "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"),
            (MICROSOFT_RESERVED, "E3C9E316-0B5C-4DB8-817D-F92DF00215AE"),
            (WINDOWS_RECOVERY, "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC")
        ] {
            assert_eq!(sfdisk(guid), printed);
            // lsblk prints them in lowercase.
            assert!(is(&printed.to_ascii_lowercase(), guid), "{printed}");
            assert!(is(printed, guid), "{printed}");
        }
        assert!(!is("not a guid", ESP));
        assert!(!is("C12A7328-F81F-11D2-BA4B-00A0C93EC93C", ESP));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_root_type_is_this_architectures() {
        assert_eq!(sfdisk(ROOT), "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709");
        assert_eq!(ROOT_NAME, "Linux root (x86-64)");
    }
}
