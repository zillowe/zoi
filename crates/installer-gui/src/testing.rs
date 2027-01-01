//! A machine made up for tests and screenshots: three disks (one with
//! Windows on it), a UEFI firmware in setup mode, a TPM2, 16 GiB of RAM.
//!
//! Nothing here touches the real machine.

use std::path::PathBuf;
use std::sync::Arc;

use zoi_core::progress::KnownProblem;
use zoi_core::types::SnapshotPolicy;
use zoi_system::secure_boot::SecureBootState;
use zoios_installer::beside::{DiskDetails, parse_filesystems, parse_sfdisk};
use zoios_installer::config::{
    Bootloader, BootloaderConfig, Credentials, DiskConfig, Filesystem,
    InstallConfig, Network, SecureBootSetup, Unlock, User, WholeDisk
};
use zoios_installer::disk::{Disk, DiskUse};
use zoios_installer::distro::Distro;
use zoios_installer::report::Drive;
use zoios_installer::review::Machine;
use zoios_installer::security::SecurityCheck;
use zoios_installer::shrink::Candidate;

use crate::facts::{DiskInfo, Facts, LiveStatus};
use crate::worker::Message;

/// The made-up disks.
#[must_use]
pub fn disks() -> Vec<Disk> {
    vec![
        Disk {
            path: "/dev/nvme0n1".to_string(),
            size: 1_000_204_886_016,
            model: "Samsung SSD 990 PRO".to_string(),
            removable: false,
            transport: "nvme".to_string()
        },
        Disk {
            path: "/dev/nvme1n1".to_string(),
            size: 500_107_862_016,
            model: "WD Blue SN580".to_string(),
            removable: false,
            transport: "nvme".to_string()
        },
        Disk {
            path: "/dev/sda".to_string(),
            size: 64_023_257_088,
            model: "SanDisk Ultra".to_string(),
            removable: true,
            transport: "usb".to_string()
        },
    ]
}

/// The partition table of the first disk: Windows, with an XBOOTLDR and a
/// Linux root partition made in cfdisk.
const SFDISK: &str = r#"{"partitiontable": {
  "label": "gpt", "id": "5D3A9A12-0000-4000-8000-000000000001",
  "device": "/dev/nvme0n1", "unit": "sectors",
  "firstlba": 2048, "lastlba": 1953525134, "sectorsize": 512,
  "partitions": [
    {"node": "/dev/nvme0n1p1", "start": 2048, "size": 614400,
     "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
     "uuid": "0A1B2C3D-0000-4000-8000-000000000001", "name": "EFI system partition"},
    {"node": "/dev/nvme0n1p2", "start": 616448, "size": 32768,
     "type": "E3C9E316-0B5C-4DB8-817D-F92DF00215AE",
     "uuid": "0A1B2C3D-0000-4000-8000-000000000002", "name": "Microsoft reserved partition"},
    {"node": "/dev/nvme0n1p3", "start": 649216, "size": 996566016,
     "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
     "uuid": "0A1B2C3D-0000-4000-8000-000000000003", "name": "Basic data partition"},
    {"node": "/dev/nvme0n1p4", "start": 997215232, "size": 2097152,
     "type": "BC13C2FF-59E6-4262-A352-B275FD6F7172",
     "uuid": "0A1B2C3D-0000-4000-8000-000000000004"},
    {"node": "/dev/nvme0n1p5", "start": 999312384, "size": 953974784,
     "type": "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709",
     "uuid": "0A1B2C3D-0000-4000-8000-000000000005"}
  ]}}"#;

/// The filesystems on the first disk.
const LSBLK: &str = r#"{"blockdevices": [
  {"path": "/dev/nvme0n1", "fstype": null, "label": null},
  {"path": "/dev/nvme0n1p1", "fstype": "vfat", "label": "SYSTEM"},
  {"path": "/dev/nvme0n1p2", "fstype": null, "label": null},
  {"path": "/dev/nvme0n1p3", "fstype": "ntfs", "label": "Windows"},
  {"path": "/dev/nvme0n1p4", "fstype": null, "label": null},
  {"path": "/dev/nvme0n1p5", "fstype": null, "label": null}
]}"#;

/// What reading the first disk gives (the others hold nothing).
///
/// # Errors
///
/// Returns an error for a disk without a table.
pub fn inspect(device: &str) -> Result<DiskDetails, String> {
    if device != "/dev/nvme0n1" {
        return Err(format!("{device} has no partition table"));
    }
    let table = parse_sfdisk(SFDISK).map_err(|e| format!("{e:#}"))?;
    let filesystems = parse_filesystems(LSBLK).map_err(|e| format!("{e:#}"))?;
    Ok(DiskDetails {
        table,
        filesystems,
        esp_free: 180 << 20,
        esp_files: vec![
            "EFI/Microsoft/Boot/bootmgfw.efi".to_string(),
            "EFI/Boot/bootx64.efi".to_string(),
        ]
    })
}

/// The known security problems of what is installed, made up.
#[must_use]
pub fn security() -> SecurityCheck {
    let problem = |id: &str,
                   package: &str,
                   version: &str,
                   severity: &str,
                   summary: &str,
                   fixed_in: Option<&str>| KnownProblem {
        id: id.to_string(),
        package: format!("#zoidberg@{package}"),
        version: version.to_string(),
        severity: severity.to_string(),
        summary: summary.to_string(),
        fixed_in: fixed_in.map(str::to_string)
    };
    SecurityCheck {
        problems: vec![
            problem(
                "ZSA-2026-D0042",
                "core/openssl:libs",
                "3.5.1-1",
                "critical",
                "A certificate with a long name overwrites memory",
                Some("3.5.2")
            ),
            problem(
                "ZSA-2026-C0117",
                "core/linux",
                "7.3.11.parlex.1-1",
                "high",
                "A local user can become root through io_uring",
                Some("7.3.12.parlex.1")
            ),
            problem(
                "ZSA-2026-B0008",
                "main/libarchive",
                "3.8.1-2",
                "medium",
                "Unpacking a damaged RAR archive stops the program",
                None
            ),
        ],
        ..SecurityCheck::default()
    }
}

/// The made-up machine, for the checks before installing.
#[must_use]
pub fn machine() -> Machine {
    Machine {
        uefi: true,
        efi_vars: true,
        disks: disks()
            .into_iter()
            .map(|disk| DiskUse {
                disk,
                read_only: false,
                mountpoints: Vec::new(),
                holders: Vec::new()
            })
            .collect(),
        target: PathBuf::from("/mnt"),
        target_free: None,
        memory_kib: 16 << 20,
        volume_groups: Vec::new(),
        zfs_pools: Vec::new(),
        tpm2: true,
        zfs: true,
        stratis: true,
        secure_boot: SecureBootState::SetupMode,
        details: None,
        unknown_settings: Vec::new(),
        unknown_services: Vec::new(),
        security: Some(security())
    }
}

/// The made-up machine's facts.
#[must_use]
pub fn facts() -> Facts {
    let strings = |items: &[&str]| {
        items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
    };
    Facts {
        uefi: true,
        root: true,
        disks: disks()
            .into_iter()
            .map(|disk| DiskInfo {
                opal: disk.path == "/dev/nvme0n1",
                holds: match disk.path.as_str() {
                    "/dev/nvme0n1" => {
                        "Windows 11, ntfs Windows, vfat SYSTEM".to_string()
                    }
                    _ => String::new()
                },
                disk
            })
            .collect(),
        keymaps: strings(&[
            "ar",
            "de",
            "de-latin1",
            "dvorak",
            "es",
            "fr",
            "it",
            "ru",
            "trq",
            "uk",
            "us"
        ]),
        locales: strings(&[
            "ar_JO.UTF-8",
            "ar_SA.UTF-8",
            "de_AT.UTF-8",
            "de_DE.UTF-8",
            "en_AU.UTF-8",
            "en_CA.UTF-8",
            "en_GB.UTF-8",
            "en_IE.UTF-8",
            "en_IN.UTF-8",
            "en_NZ.UTF-8",
            "en_US.UTF-8",
            "en_ZA.UTF-8",
            "es_ES.UTF-8",
            "es_MX.UTF-8",
            "fr_FR.UTF-8",
            "it_IT.UTF-8",
            "ja_JP.UTF-8",
            "pt_BR.UTF-8",
            "pt_PT.UTF-8",
            "ru_RU.UTF-8",
            "tr_TR.UTF-8",
            "zh_CN.UTF-8"
        ]),
        timezones: strings(&[
            "Africa/Cairo",
            "America/New_York",
            "Asia/Amman",
            "Asia/Tokyo",
            "Europe/Berlin",
            "UTC"
        ]),
        zone_tab: [
            "DE\t+5230+01322\tEurope/Berlin\tmost of Germany",
            "JO\t+3157+03556\tAsia/Amman",
            "JP\t+353916+1394441\tAsia/Tokyo",
            "US\t+404251-0740023\tAmerica/New_York\tEastern"
        ]
        .join("\n"),
        desktop: Some("KDE".to_string()),
        interfaces: strings(&["enp5s0", "wlan0"]),
        firmware: strings(&["@core/intel-ucode", "@core/linux/firmware:intel"]),
        memory_kib: 16 << 20,
        charge_limit: false,
        secure_boot: SecureBootState::SetupMode,
        release: "2026.12.19".to_string(),
        product: Some("ThinkPad X1 Carbon".to_string()),
        inspect: Arc::new(inspect),
        replaceable: Arc::new(|_, _, passphrase| match passphrase {
            Some("wrong") => {
                Err("the passphrase does not open the disk".to_string())
            }
            _ => Ok(())
        }),
        security: Arc::new(|_, _, _| security()),
        machine: Arc::new(|config| {
            let mut machine = machine();
            if let Some(device) = match &config.disk {
                Some(zoios_installer::config::DiskConfig::Beside(b)) => {
                    Some(b.device.clone())
                }
                Some(zoios_installer::config::DiskConfig::Manual(m)) => {
                    Some(m.device.clone())
                }
                _ => None
            } {
                machine.details = Some(inspect(&device));
            }
            machine
        }),
        offline: Arc::new(Vec::new),
        attach: Arc::new(|network, _, password| {
            if password == Some("wrong") {
                return Err("The server refused the login.".to_string());
            }
            let found = network.iter().map(|n| DiskInfo {
                holds: String::new(),
                opal: false,
                disk: Disk {
                    path: "/dev/sdx".to_string(),
                    size: 500_000_000_000,
                    model: "Network disk".to_string(),
                    removable: false,
                    transport: n.protocol.name().to_string()
                }
            });
            Ok(self::disks()
                .into_iter()
                .map(|disk| DiskInfo {
                    holds: String::new(),
                    opal: false,
                    disk
                })
                .chain(found)
                .collect())
        }),
        shrinkable: Arc::new(|details| {
            details
                .filesystems
                .iter()
                .filter(|(_, fstype, _)| fstype == "ntfs")
                .map(|(node, fstype, label)| Candidate {
                    node: node.clone(),
                    reference: node.clone(),
                    what: format!("{fstype} \"{label}\""),
                    size_gib: 475,
                    min_gib: Ok(90)
                })
                .collect()
        }),
        load_drivers: Arc::new(|spec| {
            if spec.contains("empty") {
                Err(format!("{spec} has no drivers"))
            } else {
                Ok(self::disks()
                    .into_iter()
                    .map(|disk| DiskInfo {
                        holds: String::new(),
                        opal: false,
                        disk
                    })
                    .collect())
            }
        }),
        drivers: None,
        drives: Arc::new(|| {
            Ok(vec![Drive {
                device: "/dev/sdb1".to_string(),
                label: "STICK".to_string(),
                size: "57.7G".to_string(),
                mounted: None
            }])
        }),
        rescan: Arc::new(|| None),
        load_keymap: Arc::new(|_| {}),
        close: Arc::new(|opened, _| {
            let (sender, messages) = std::sync::mpsc::channel();
            let _ = sender.send(Message::Closed(opened, Ok(())));
            messages
        }),
        status: Arc::new(|| LiveStatus {
            network: "Wired · connected".to_string(),
            online: true,
            power: "AC power".to_string(),
            on_battery: false
        })
    }
}

/// A complete configuration: btrfs on the first disk, encrypted with TPM2
/// unlocking, systemd-boot, the Plasma profile, one administrator: every
/// item done, ready for the review.
#[must_use]
pub fn complete(distro: &Distro) -> (InstallConfig, Credentials) {
    let mut config = InstallConfig::defaults(distro);
    config.disk = Some(DiskConfig::WholeDisk(WholeDisk {
        device: "/dev/nvme0n1".to_string(),
        filesystem: Filesystem::Btrfs,
        separate_home: false,
        root_size_gib: 40,
        encrypt: true,
        compress: true,
        lvm: false,
        lvm_thin: false,
        opal: None,
        unlock: Unlock::Tpm2,
        raid: None,
        raid_disks: Vec::new(),
        home_disk: None,
        shrink: None
    }));
    config.bootloader = Some(BootloaderConfig {
        kind: Bootloader::SystemdBoot,
        removable: false,
        timeout: Some(3),
        uki: true
    });
    config.snapshots = Some(SnapshotPolicy::Upgrades);
    config.secure_boot = Some(SecureBootSetup::default());
    if distro.profile("plasma").is_some() {
        config.profile = "plasma".to_string();
        config.network = Network::NetworkManager;
    }
    config.hostname = "example".to_string();
    config.timezone = "Europe/Berlin".to_string();
    config.users.push(User {
        name: "alex".to_string(),
        sudo: true,
        shell: None,
        groups: vec!["video".to_string(), "audio".to_string()],
        ..Default::default()
    });
    let mut credentials = Credentials {
        encryption_password: Some("correct horse battery".to_string()),
        ..Default::default()
    };
    credentials
        .users
        .insert("alex".to_string(), "$y$fake".to_string());
    (config, credentials)
}
