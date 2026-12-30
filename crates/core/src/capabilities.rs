//! File capabilities: the few rights of root a program gets when it starts,
//! instead of all of them as with the set-user-ID bit.
//!
//! A recipe names them with `zsetcap`, in the notation of `setcap`
//! (`cap_net_raw=ep`). The archive records them as text and the installer
//! writes them, as an unprivileged build cannot.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, anyhow};

/// The capabilities of Linux, by number.
const NAMES: &[&str] = &[
    "cap_chown",
    "cap_dac_override",
    "cap_dac_read_search",
    "cap_fowner",
    "cap_fsetid",
    "cap_kill",
    "cap_setgid",
    "cap_setuid",
    "cap_setpcap",
    "cap_linux_immutable",
    "cap_net_bind_service",
    "cap_net_broadcast",
    "cap_net_admin",
    "cap_net_raw",
    "cap_ipc_lock",
    "cap_ipc_owner",
    "cap_sys_module",
    "cap_sys_rawio",
    "cap_sys_chroot",
    "cap_sys_ptrace",
    "cap_sys_pacct",
    "cap_sys_admin",
    "cap_sys_boot",
    "cap_sys_nice",
    "cap_sys_resource",
    "cap_sys_time",
    "cap_sys_tty_config",
    "cap_mknod",
    "cap_lease",
    "cap_audit_write",
    "cap_audit_control",
    "cap_setfcap",
    "cap_mac_override",
    "cap_mac_admin",
    "cap_syslog",
    "cap_wake_alarm",
    "cap_block_suspend",
    "cap_audit_read",
    "cap_perfmon",
    "cap_bpf",
    "cap_checkpoint_restore"
];

/// The capabilities of a file. Each number is a set, with the bit of a
/// capability's number set when it is in there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileCapabilities {
    /// Those the program may use (`p`).
    permitted: u64,
    /// Those it may use if whoever starts it passes them on (`i`).
    inheritable: u64,
    /// Whether they are in effect from the start (`e`), without the program
    /// asking for them. The kernel has one such bit for all of them.
    effective: bool
}

impl FromStr for FileCapabilities {
    type Err = anyhow::Error;

    /// Reads the notation of `setcap`: clauses separated by spaces, each a
    /// list of names, `=` or `+`, and the letters `e`, `i` and `p`
    /// (`cap_net_admin,cap_net_raw+ep`).
    fn from_str(text: &str) -> Result<Self> {
        let (mut permitted, mut inheritable, mut effective) = (0, 0, 0);
        for clause in text.split_whitespace() {
            let (names, flags) =
                clause.split_once(['=', '+']).ok_or_else(|| {
                    anyhow!(
                        "'{clause}' does not name capabilities like \
                         'cap_net_raw=ep'"
                    )
                })?;
            // `cap_net_raw=+ep` is common, and the same as without the `+`.
            let flags = flags.strip_prefix('+').unwrap_or(flags);
            let mut set = 0;
            for name in names.split(',') {
                let number = NAMES
                    .iter()
                    .position(|known| known.eq_ignore_ascii_case(name))
                    .ok_or_else(|| {
                        anyhow!("'{name}' is not a capability of Linux")
                    })?;
                set |= 1_u64 << number;
            }
            // `=` means these and no others: a name in two clauses would be
            // read differently from `+`.
            if (permitted | inheritable) & set != 0 {
                return Err(anyhow!("'{text}' names a capability twice"));
            }
            for flag in flags.chars() {
                match flag {
                    'p' => permitted |= set,
                    'i' => inheritable |= set,
                    'e' => effective |= set,
                    _ => {
                        return Err(anyhow!(
                            "'{flag}' in '{clause}' is not one of e, i and p"
                        ));
                    }
                }
            }
            if (permitted | inheritable) & set != set {
                return Err(anyhow!(
                    "'{clause}' needs p or i to have an effect"
                ));
            }
        }
        let all = permitted | inheritable;
        if all == 0 {
            return Err(anyhow!("no capabilities are named"));
        }
        if effective != 0 && effective != all {
            return Err(anyhow!(
                "'{text}' has e for some capabilities only, but it applies to \
                 all of a file's or none"
            ));
        }
        Ok(Self {
            permitted,
            inheritable,
            effective: effective != 0
        })
    }
}

impl fmt::Display for FileCapabilities {
    /// Always the same text for the same capabilities.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let effective = if self.effective { "e" } else { "" };
        let mut separator = "";
        for (set, flags) in [
            (self.permitted & !self.inheritable, "p"),
            (self.inheritable & !self.permitted, "i"),
            (self.permitted & self.inheritable, "ip")
        ] {
            let names: Vec<&str> = NAMES
                .iter()
                .enumerate()
                .filter(|(number, _)| set & (1 << number) != 0)
                .map(|(_, name)| *name)
                .collect();
            if !names.is_empty() {
                write!(f, "{separator}{}={effective}{flags}", names.join(","))?;
                separator = " ";
            }
        }
        Ok(())
    }
}

impl FileCapabilities {
    /// The value of the extended attribute `security.capability`: version 2
    /// of the kernel's `struct vfs_cap_data`, in little-endian order.
    #[must_use]
    pub fn to_xattr(&self) -> Vec<u8> {
        /// `VFS_CAP_REVISION_2`.
        const REVISION: u32 = 0x0200_0000;
        let mut value = (REVISION | u32::from(self.effective))
            .to_le_bytes()
            .to_vec();
        let permitted = self.permitted.to_le_bytes();
        let inheritable = self.inheritable.to_le_bytes();
        // The low half of each set, then the high half of each.
        for (permitted, inheritable) in
            permitted.chunks(4).zip(inheritable.chunks(4))
        {
            value.extend_from_slice(permitted);
            value.extend_from_slice(inheritable);
        }
        value
    }

    /// Reads a value of the attribute `security.capability`. `None` when it
    /// is none Zoi knows.
    #[must_use]
    pub fn from_xattr(value: &[u8]) -> Option<Self> {
        let word = |index: usize| {
            let bytes = value.get(index * 4..index * 4 + 4)?;
            Some(u64::from(u32::from_le_bytes(bytes.try_into().ok()?)))
        };
        let head = word(0)?;
        // Version 2, or 3, which has the user namespace behind it.
        if !matches!(head >> 24, 2 | 3) {
            return None;
        }
        Some(Self {
            permitted: word(1)? | (word(3)? << 32),
            inheritable: word(2)? | (word(4)? << 32),
            effective: head & 1 != 0
        })
    }

    /// Those of the file at `path`, if it has any.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    #[must_use]
    pub fn of(path: &std::path::Path) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;

            let path = CString::new(path.as_os_str().as_bytes()).ok()?;
            let mut value = [0_u8; 24];
            // SAFETY: both strings end in a zero byte, and no more than the
            // length of `value` is written to it.
            let length = unsafe {
                nix::libc::lgetxattr(
                    path.as_ptr(),
                    c"security.capability".as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len()
                )
            };
            value
                .get(..usize::try_from(length).ok()?)
                .and_then(Self::from_xattr)
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// Gives them to the file at `path`. Changing its owner or content takes
    /// them away again.
    ///
    /// # Errors
    ///
    /// Returns an error without the right to do so (`cap_setfcap`), on a
    /// file system that has no place for them, and on other systems than
    /// Linux.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    pub fn set_on(&self, path: &std::path::Path) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;

            let path = CString::new(path.as_os_str().as_bytes())?;
            let value = self.to_xattr();
            // SAFETY: both strings end in a zero byte, and `value` has the
            // length that is passed.
            let result = unsafe {
                nix::libc::lsetxattr(
                    path.as_ptr(),
                    c"security.capability".as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0
                )
            };
            if result == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        }
        #[cfg(not(target_os = "linux"))]
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text`, read and written again.
    fn normal(text: &str) -> String {
        text.parse::<FileCapabilities>()
            .expect("valid capabilities")
            .to_string()
    }

    #[test]
    fn the_notation_of_setcap_is_read() {
        assert_eq!(normal("cap_net_raw+ep"), "cap_net_raw=ep");
        assert_eq!(normal("CAP_FOWNER=pe"), "cap_fowner=ep");
        assert_eq!(normal("cap_net_raw=+ep"), "cap_net_raw=ep");
        assert_eq!(normal("cap_sys_nice=p"), "cap_sys_nice=p");
        assert_eq!(
            normal("cap_perfmon=ep cap_dac_read_search=ep"),
            "cap_dac_read_search,cap_perfmon=ep"
        );
        assert_eq!(
            normal("cap_kill=i cap_chown,cap_setuid+p"),
            "cap_chown,cap_setuid=p cap_kill=i"
        );
    }

    #[test]
    fn mistakes_are_refused() {
        for text in [
            "",
            "cap_net_raw",
            "cap_unknown=ep",
            "all=ep",
            "=ep",
            "cap_net_raw=x",
            "cap_net_raw=e",
            "cap_net_raw=",
            "cap_net_raw-ep",
            "cap_net_raw=ep cap_kill=p",
            "cap_net_raw=p cap_net_raw=i"
        ] {
            assert!(text.parse::<FileCapabilities>().is_err(), "{text}");
        }
    }

    #[test]
    fn the_attribute_is_read_as_it_is_written() {
        for text in ["cap_net_raw=ep", "cap_perfmon,cap_kill=p", "cap_bpf=i"] {
            let given = text.parse::<FileCapabilities>().expect("valid");
            assert_eq!(
                FileCapabilities::from_xattr(&given.to_xattr()),
                Some(given),
                "{text}"
            );
        }
        assert_eq!(FileCapabilities::from_xattr(&[]), None);
        assert_eq!(FileCapabilities::from_xattr(&[0; 20]), None);
    }

    #[test]
    fn the_attribute_is_what_the_kernel_reads() {
        // As `setcap` writes them: `getfattr -e hex -n security.capability`.
        let hex = |text: &str| {
            hex::encode(
                text.parse::<FileCapabilities>()
                    .expect("valid capabilities")
                    .to_xattr()
            )
        };
        assert_eq!(
            hex("cap_net_raw=ep"),
            "0100000200200000000000000000000000000000"
        );
        assert_eq!(
            hex("cap_dac_read_search,cap_perfmon=ep"),
            "0100000204000000000000004000000000000000"
        );
        assert_eq!(
            hex("cap_kill=i"),
            "0000000200000000200000000000000000000000"
        );
    }
}
