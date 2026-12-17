//! zoios-installer with a distribution other than Parlex: its definition
//! decides what the installed system gets.

use zoios_installer::config::{
    Bootloader, BootloaderConfig, Credentials, Firmware, InstallConfig,
    Network, Swap
};
use zoios_installer::disk::{Layout, MountedFs};
use zoios_installer::distro::Distro;
use zoios_installer::system_lua::{Extras, render};

/// A small `ZoiOS` distribution of its own.
const OTHER: &str = r#"
name: Example OS
id: example
base_packages: ["@example/base"]
registries: ["https://example.invalid/registry.git"]
profiles:
  - name: kiosk
    description: One program
    packages: ["@example/kiosk"]
    services: ["kiosk.service"]
default_profile: kiosk
features:
  ext4: ["@example/e2fsprogs"]
  grub: ["@example/grub"]
defaults:
  hostname: example
  timezone: Europe/Berlin
  locale: de_DE.UTF-8
  keymap: de
"#;

#[test]
fn another_distribution_decides_the_installed_system() {
    let distro = Distro::parse(OTHER).expect("definition parses");
    let mut config = InstallConfig::defaults(&distro);
    assert_eq!(config.profile, "kiosk");
    assert_eq!(config.keymap, "de");
    config.bootloader = Some(BootloaderConfig {
        kind: Bootloader::Grub,
        removable: false,
        timeout: None,
        uki: false
    });
    config.swap = Swap::None;
    config.network = Network::None;
    config.firmware = Firmware::None;
    let credentials = Credentials {
        root_password_hash: Some("$y$j9T$x".to_string()),
        ..Default::default()
    };
    let layout = Layout {
        filesystems: vec![MountedFs {
            device: "UUID=1234".to_string(),
            mount: "/".to_string(),
            fstype: "ext4".to_string(),
            options: "defaults".to_string()
        }],
        root_device: "UUID=1234".to_string(),
        root_fstype: "ext4".to_string(),
        boot_disk: Some("/dev/sda".to_string()),
        ..Default::default()
    };
    let lua = render(
        &config,
        &credentials,
        &distro,
        &layout,
        &Extras {
            kernel_params: "root=UUID=1234 rw".to_string(),
            ..Default::default()
        }
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("system.lua");
    std::fs::write(&path, &lua).expect("write");
    let read = zoi_system::config::load_system_lua(&path)
        .unwrap_or_else(|e| panic!("{e}\n{lua}"));
    assert_eq!(
        read.packages,
        [
            "@example/base",
            "@example/kiosk",
            "@example/e2fsprogs",
            "@example/grub"
        ]
    );
    assert_eq!(read.system.timezone.as_deref(), Some("Europe/Berlin"));
    assert!(read.services.get("kiosk.service").is_some_and(|s| s.enable));
    assert_eq!(
        read.bootloader.map(|b| b.boot_type).as_deref(),
        Some("grub2")
    );
}
