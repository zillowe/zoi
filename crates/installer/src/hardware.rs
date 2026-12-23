//! What the machine is: UEFI or BIOS, its devices' firmware, Wi-Fi, and
//! its network and power now.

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

/// A PCI device: its vendor, device and class IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciDevice {
    /// The vendor ID (`0x10de`).
    pub vendor: u32,
    /// The device ID (`0x2684`).
    pub device: u32,
    /// The class code (`0x030000`: a VGA display controller).
    pub class: u32
}

/// A hexadecimal ID as sysfs and the distribution file write it (`0x10DE`).
fn hex_id(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u32::from_str_radix(digits, 16).ok()
}

/// The PCI devices under `pci_root` (`/sys/bus/pci/devices`).
#[must_use]
pub fn pci_devices(pci_root: &Path) -> Vec<PciDevice> {
    std::fs::read_dir(pci_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|dev| {
            let read = |file: &str| {
                std::fs::read_to_string(dev.path().join(file))
                    .ok()
                    .and_then(|text| hex_id(&text))
            };
            Some(PciDevice {
                vendor: read("vendor")?,
                device: read("device")?,
                class: read("class")?
            })
        })
        .collect()
}

/// The driver packages `distro` lists for the display controllers among
/// `devices` (PCI class `0x03`).
#[must_use]
pub fn drivers_for(distro: &Distro, devices: &[PciDevice]) -> Vec<String> {
    let mut packages = BTreeSet::new();
    for device in devices.iter().filter(|d| d.class >> 16 == 0x03) {
        for driver in &distro.drivers {
            let vendor = hex_id(&driver.vendor) == Some(device.vendor);
            let new_enough = driver
                .min_device
                .as_deref()
                .and_then(hex_id)
                .is_none_or(|min| device.device >= min);
            if vendor && new_enough {
                packages.extend(driver.packages.iter().cloned());
            }
        }
    }
    packages.into_iter().collect()
}

/// The drivers this machine's graphics need, by `distro`'s list.
#[must_use]
pub fn detect_drivers(distro: &Distro) -> Vec<String> {
    drivers_for(distro, &pci_devices(Path::new("/sys/bus/pci/devices")))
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

/// The live system's network and power.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStatus {
    /// The network (`Wired · connected`).
    pub network: String,
    /// Whether a network is connected.
    pub online: bool,
    /// The power (`AC power`, `Battery 80 %`).
    pub power: String,
    /// Whether it runs on battery.
    pub on_battery: bool
}

/// Reads a one-line file of `/sys`.
fn sys(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

/// The network and power of the live system, from `/sys`.
#[must_use]
pub fn live_status() -> LiveStatus {
    let mut wired = false;
    let mut wireless = false;
    for entry in std::fs::read_dir("/sys/class/net").into_iter().flatten() {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if entry.file_name() == "lo"
            || sys(&path.join("operstate")).as_deref() != Some("up")
        {
            continue;
        }
        if path.join("wireless").exists() {
            wireless = true;
        } else if path.join("device").exists() {
            wired = true;
        }
    }
    let network = match (wired, wireless) {
        (true, _) => "Wired · connected",
        (false, true) => "Wi-Fi · connected",
        (false, false) => "Not connected"
    };
    let mut on_mains = None;
    let mut battery = None;
    for entry in std::fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
    {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        match sys(&path.join("type")).as_deref() {
            Some("Mains") => {
                on_mains = Some(
                    on_mains.unwrap_or(false)
                        || sys(&path.join("online")).as_deref() == Some("1")
                );
            }
            Some("Battery") => {
                battery = sys(&path.join("capacity"))
                    .and_then(|c| c.parse::<u8>().ok());
            }
            _ => {}
        }
    }
    let (power, on_battery) = match (on_mains, battery) {
        (Some(false), Some(level)) => (format!("Battery {level} %"), true),
        (_, Some(level)) => (format!("AC power · battery {level} %"), false),
        _ => ("AC power".to_string(), false)
    };
    LiveStatus {
        network: network.to_string(),
        online: wired || wireless,
        power,
        on_battery
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A display controller from `vendor`, numbered `device`.
    fn gpu(vendor: u32, device: u32) -> PciDevice {
        PciDevice {
            vendor,
            device,
            class: 0x03_0000
        }
    }

    #[test]
    fn nvidia_driver_only_for_gpus_the_open_modules_support() {
        let distro = Distro::builtin().expect("distro");
        let nvidia = [
            "@core/linux:nvidia-open".to_string(),
            "@extra/nvidia-utils".to_string()
        ];
        // An RTX 4090 (Ada) and a GTX 1650 (Turing): the open modules.
        assert_eq!(drivers_for(&distro, &[gpu(0x10de, 0x2684)]), nvidia);
        assert_eq!(drivers_for(&distro, &[gpu(0x10de, 0x1f82)]), nvidia);
        let none: Vec<String> = Vec::new();
        // A GTX 1080 (Pascal) is too old: it keeps nouveau.
        assert_eq!(drivers_for(&distro, &[gpu(0x10de, 0x1b80)]), none);
        // NVIDIA's HDMI audio function is no display controller.
        let audio = PciDevice {
            vendor: 0x10de,
            device: 0x22ba,
            class: 0x04_0300
        };
        assert_eq!(drivers_for(&distro, &[audio]), none);
        // Intel and AMD graphics need nothing beyond Mesa.
        assert_eq!(
            drivers_for(&distro, &[gpu(0x8086, 0x46a6), gpu(0x1002, 0x744c)]),
            none
        );
    }

    #[test]
    fn pci_devices_are_read_from_sysfs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dev = dir.path().join("0000:01:00.0");
        std::fs::create_dir_all(&dev).expect("dir");
        for (file, value) in [
            ("vendor", "0x10DE\n"),
            ("device", "0x2684\n"),
            ("class", "0x030000\n")
        ] {
            std::fs::write(dev.join(file), value).expect("write");
        }
        assert_eq!(pci_devices(dir.path()), vec![gpu(0x10de, 0x2684)]);
    }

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
