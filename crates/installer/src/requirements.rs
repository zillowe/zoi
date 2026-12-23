//! What an installation needs of the machine, checked before the choices
//! are made: memory, a disk, the network (or a package set) and power.
//!
//! Nothing here stops an installation: the checks that do are
//! [`crate::review::preflight`]'s, once the disk is chosen. These say early
//! what is worth fixing first.

use crate::disk::{Disk, MIN_ROOT_GIB};
use crate::hardware::LiveStatus;

/// The memory an installation should have, in GiB: the live system runs
/// from it, with everything it writes.
pub const MEMORY_GIB: u64 = 2;

/// The size the largest disk should have, in GiB: the smallest `/`, and a
/// boot partition beside it.
pub const DISK_GIB: u64 = MIN_ROOT_GIB + 1;

/// What the machine has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// RAM in KiB (0: unknown).
    pub memory_kib: u64,
    /// The largest disk's size in bytes, if there is a disk.
    pub largest_disk: Option<u64>,
    /// The network and power.
    pub status: LiveStatus,
    /// There is a package set to install from without a network.
    pub package_set: bool
}

impl Found {
    /// What a machine with `memory_kib`, `disks` and `status` has.
    #[must_use]
    pub fn new<'a>(
        memory_kib: u64,
        disks: impl IntoIterator<Item = &'a Disk>,
        status: LiveStatus,
        package_set: bool
    ) -> Self {
        Self {
            memory_kib,
            largest_disk: disks.into_iter().map(|d| d.size).max(),
            status,
            package_set
        }
    }
}

/// One requirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// A short name for it (`memory`).
    pub id: &'static str,
    /// What it is, for people.
    pub name: &'static str,
    /// What the machine has.
    pub value: String,
    /// What to do about it; `None` when it is met.
    pub advice: Option<String>
}

/// `bytes` in GiB, for people.
fn gib(bytes: u64) -> String {
    let tenths = bytes / ((1 << 30) / 10);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

/// The requirements and whether the machine meets them.
#[must_use]
pub fn checks(found: &Found) -> Vec<Check> {
    // The firmware and the kernel keep some of it: 2 GiB show as less.
    let low = found.memory_kib > 0
        && found.memory_kib < MEMORY_GIB * (1 << 20) * 85 / 100;
    let memory = Check {
        id: "memory",
        name: "Memory",
        value: if found.memory_kib == 0 {
            "unknown".to_string()
        } else {
            gib(found.memory_kib * 1024)
        },
        advice: low.then(|| {
            format!(
                "{MEMORY_GIB} GiB or more are recommended. With less, the \
                 installation can run out of memory; the text installer \
                 (zoios-installer) needs the least."
            )
        })
    };
    let disk = Check {
        id: "disk",
        name: "Disk",
        value: found.largest_disk.map_or_else(
            || "none found".to_string(),
            |size| format!("{}, the largest", gib(size))
        ),
        advice: match found.largest_disk {
            None => Some(
                "There is no disk to install to. If the computer has one, \
                 look in the firmware settings for its storage mode (use \
                 AHCI, not RAID or RST)."
                    .to_string()
            ),
            Some(size) if size < DISK_GIB << 30 => Some(format!(
                "At least {DISK_GIB} GiB are needed, and more for a desktop."
            )),
            Some(_) => None
        }
    };
    let network = Check {
        id: "network",
        name: "Network",
        value: if !found.status.online && found.package_set {
            "Not connected, but there is a package set".to_string()
        } else {
            found.status.network.clone()
        },
        advice: (!found.status.online && !found.package_set).then(|| {
            "The packages are downloaded during the installation. Connect a \
             cable or a Wi-Fi network, or attach a drive with an offline \
             package set."
                .to_string()
        })
    };
    let power = Check {
        id: "power",
        name: "Power",
        value: found.status.power.clone(),
        advice: found.status.on_battery.then(|| {
            "Plug the computer in: one that runs out of power during the \
             installation is left without a working system."
                .to_string()
        })
    };
    vec![memory, disk, network, power]
}

/// Whether every requirement in `checks` is met.
#[must_use]
pub fn met(checks: &[Check]) -> bool {
    checks.iter().all(|c| c.advice.is_none())
}

/// The requirements that are not met, as text.
#[must_use]
pub fn unmet_text(checks: &[Check]) -> String {
    checks
        .iter()
        .filter_map(|c| {
            let advice = c.advice.as_ref()?;
            Some(format!("{}: {}\n  {advice}", c.name, c.value))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine that meets everything.
    fn good() -> Found {
        Found {
            memory_kib: 8 << 20,
            largest_disk: Some(256 << 30),
            status: LiveStatus {
                network: "Wired · connected".to_string(),
                online: true,
                power: "AC power".to_string(),
                on_battery: false
            },
            package_set: false
        }
    }

    /// The ids of what `found` lacks.
    fn lacking(found: &Found) -> Vec<&'static str> {
        checks(found)
            .into_iter()
            .filter(|c| c.advice.is_some())
            .map(|c| c.id)
            .collect()
    }

    #[test]
    fn a_good_machine_meets_everything() {
        assert!(met(&checks(&good())));
        assert_eq!(unmet_text(&checks(&good())), "");
        // 2 GiB, as the kernel reports them.
        let two = Found {
            memory_kib: 1_990_000,
            ..good()
        };
        assert!(met(&checks(&two)));
        // Unknown memory is not a problem.
        let unknown = Found {
            memory_kib: 0,
            ..good()
        };
        assert!(met(&checks(&unknown)));
    }

    #[test]
    fn what_is_missing_is_said() {
        let mut found = Found {
            memory_kib: 1 << 20,
            largest_disk: None,
            ..good()
        };
        found.status.online = false;
        found.status.on_battery = true;
        assert_eq!(lacking(&found), ["memory", "disk", "network", "power"]);
        let text = unmet_text(&checks(&found));
        assert!(text.contains("Memory: 1.0 GiB"), "{text}");
        assert!(text.contains("Disk: none found"), "{text}");

        found.largest_disk = Some(8 << 30);
        assert!(lacking(&found).contains(&"disk"));
        // A package set does without the network.
        found.package_set = true;
        assert!(!lacking(&found).contains(&"network"));
    }
}
