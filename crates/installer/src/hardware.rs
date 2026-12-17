//! What the machine is: UEFI or BIOS, its devices' firmware, Wi-Fi.

use std::collections::BTreeSet;
use std::path::Path;

use crate::distro::Distro;

/// Whether the machine started with UEFI (so it can boot systemd-boot).
#[must_use]
pub fn uefi() -> bool {
    Path::new("/sys/firmware/efi").is_dir()
}

/// The PCI vendor IDs present (`0x8086`), read from `pci_root`
/// (`/sys/bus/pci/devices`).
#[must_use]
pub fn pci_vendors(pci_root: &Path) -> BTreeSet<String> {
    std::fs::read_dir(pci_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|dev| {
            std::fs::read_to_string(dev.path().join("vendor")).ok()
        })
        .map(|v| v.trim().to_ascii_lowercase())
        .collect()
}

/// The CPU vendor (`GenuineIntel`, `AuthenticAMD`) in `cpuinfo` text.
#[must_use]
pub fn cpu_vendor(cpuinfo: &str) -> Option<String> {
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "vendor_id").then(|| value.trim().to_string())
    })
}

/// The firmware and microcode packages `distro` lists for these PCI vendors
/// and CPU vendor.
#[must_use]
pub fn firmware_for(
    distro: &Distro,
    pci_vendors: &BTreeSet<String>,
    cpu_vendor: Option<&str>
) -> Vec<String> {
    let mut packages = BTreeSet::new();
    for vendor in pci_vendors {
        if let Some(found) = distro.firmware.pci_vendors.get(vendor) {
            packages.extend(found.iter().cloned());
        }
    }
    if let Some(found) =
        cpu_vendor.and_then(|v| distro.firmware.cpu_vendors.get(v))
    {
        packages.extend(found.iter().cloned());
    }
    packages.into_iter().collect()
}

/// The firmware this machine needs, by `distro`'s map.
#[must_use]
pub fn detect_firmware(distro: &Distro) -> Vec<String> {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    firmware_for(
        distro,
        &pci_vendors(Path::new("/sys/bus/pci/devices")),
        cpu_vendor(&cpuinfo).as_deref()
    )
}

/// `MemTotal` in `meminfo` text (`/proc/meminfo`), in KiB.
#[must_use]
pub fn mem_total_kib(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        line.strip_prefix("MemTotal:")?
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse()
            .ok()
    })
}

/// This machine's RAM in KiB (0 if unknown).
#[must_use]
pub fn memory_kib() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| mem_total_kib(&m))
        .unwrap_or(0)
}

/// Whether the machine has a Wi-Fi interface.
#[must_use]
pub fn has_wifi() -> bool {
    std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .any(|iface| iface.path().join("wireless").exists())
}

/// The network interfaces, but loopback.
#[must_use]
pub fn interfaces() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "lo")
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_read_from_meminfo() {
        let meminfo = "MemTotal:       16314536 kB\nMemFree: 1 kB\n";
        assert_eq!(mem_total_kib(meminfo), Some(16_314_536));
        assert_eq!(mem_total_kib("nothing"), None);
    }

    #[test]
    fn firmware_follows_the_devices() {
        let distro = Distro::builtin().expect("distro");
        let dir = tempfile::tempdir().expect("tempdir");
        for (dev, vendor) in
            [("0000:00:02.0", "0x8086\n"), ("0000:01:00.0", "0x10DE\n")]
        {
            std::fs::create_dir_all(dir.path().join(dev)).expect("dir");
            std::fs::write(dir.path().join(dev).join("vendor"), vendor)
                .expect("vendor");
        }
        let vendors = pci_vendors(dir.path());
        assert!(vendors.contains("0x10de"));
        let cpu = cpu_vendor("processor\t: 0\nvendor_id\t: AuthenticAMD\n");
        assert_eq!(cpu.as_deref(), Some("AuthenticAMD"));
        let firmware = firmware_for(&distro, &vendors, cpu.as_deref());
        assert_eq!(
            firmware,
            [
                "@core/linux-firmware:amd_ucode",
                "@core/linux-firmware:intel",
                "@core/linux-firmware:nvidia"
            ]
        );
    }
}
