//! What the summary tiles say: one line per choice, and which choices
//! still need attention ("Required").
//!
//! These are plain functions of the configuration, so they are tested
//! without a window.

use zoi_system::dns::Dns;
use zoi_system::secure_boot::SecureBootState;
use zoios_installer::config::{
    Credentials, DiskConfig, Filesystem, Firewall, Firmware, InstallConfig,
    Network, Swap, Unlock
};
use zoios_installer::distro::Distro;

use crate::facts::Facts;

/// A detail page of the summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    /// The keyboard layout.
    Keyboard,
    /// The language and locale.
    Language,
    /// The time zone and NTP.
    Time,
    /// The profile.
    Profile,
    /// The kernel.
    Kernel,
    /// Additional packages.
    Packages,
    /// Where the packages come from.
    Source,
    /// Additional registries (advanced).
    Registries,
    /// Firmware.
    Firmware,
    /// The disks.
    Destination,
    /// Partitions made by hand, given a use.
    Manual,
    /// Disk encryption.
    Encryption,
    /// Swap.
    Swap,
    /// The bootloader.
    Bootloader,
    /// Secure Boot.
    SecureBoot,
    /// `SELinux` or `AppArmor`.
    AccessControl,
    /// Privacy and security options.
    Hardening,
    /// What the starting system shows.
    BootScreen,
    /// Which firewall.
    Firewall,
    /// Reaching the system only through Tailscale.
    Tailscale,
    /// When the battery stops charging.
    Battery,
    /// The network and host name.
    Network,
    /// The root account.
    Root,
    /// User accounts.
    Users,
    /// Commands run in the new system (advanced).
    Commands
}

impl Page {
    /// The page's title (and its tile's).
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Keyboard => "Keyboard",
            Self::Language => "Language",
            Self::Time => "Time & date",
            Self::Profile => "Profile",
            Self::Kernel => "Kernel",
            Self::Packages => "Additional packages",
            Self::Source => "Installation source",
            Self::Registries => "Registries",
            Self::Firmware => "Firmware",
            Self::Destination => "Installation destination",
            Self::Manual => "Partition manually",
            Self::Encryption => "Encryption",
            Self::Swap => "Swap",
            Self::Bootloader => "Bootloader",
            Self::SecureBoot => "Secure Boot",
            Self::AccessControl => "Access control",
            Self::Hardening => "Privacy & security",
            Self::BootScreen => "Boot screen",
            Self::Firewall => "Firewall",
            Self::Tailscale => "Tailscale",
            Self::Battery => "Battery",
            Self::Network => "Network & hostname",
            Self::Root => "Root account",
            Self::Users => "User accounts",
            Self::Commands => "Custom commands"
        }
    }

    /// The element id of its tile.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Keyboard => "tile-keyboard",
            Self::Language => "tile-language",
            Self::Time => "tile-time",
            Self::Profile => "tile-profile",
            Self::Kernel => "tile-kernel",
            Self::Packages => "tile-packages",
            Self::Source => "tile-source",
            Self::Registries => "tile-registries",
            Self::Firmware => "tile-firmware",
            Self::Destination => "tile-destination",
            Self::Manual => "tile-manual",
            Self::Encryption => "tile-encryption",
            Self::Swap => "tile-swap",
            Self::Bootloader => "tile-bootloader",
            Self::SecureBoot => "tile-secure-boot",
            Self::AccessControl => "tile-access-control",
            Self::Hardening => "tile-hardening",
            Self::BootScreen => "tile-boot-screen",
            Self::Firewall => "tile-firewall",
            Self::Tailscale => "tile-tailscale",
            Self::Battery => "tile-battery",
            Self::Network => "tile-network",
            Self::Root => "tile-root",
            Self::Users => "tile-users",
            Self::Commands => "tile-commands"
        }
    }
}

/// A group of tiles on the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Its heading.
    pub title: &'static str,
    /// Its pages, in order.
    pub pages: Vec<Page>
}

/// The tiles of the summary, grouped as Anaconda groups its hub, with the
/// choices this machine and distribution offer for `config` (the TUI's menu
/// items).
#[must_use]
pub fn groups(
    config: &InstallConfig,
    distro: &Distro,
    facts: &Facts,
    advanced: bool
) -> Vec<Group> {
    let mut software = vec![Page::Profile];
    if distro.kernels.len() >= 2 {
        software.push(Page::Kernel);
    }
    software.extend([Page::Packages, Page::Source]);
    if advanced {
        software.push(Page::Registries);
    }
    software.push(Page::Firmware);
    let mut system = vec![
        Page::Destination,
        Page::Encryption,
        Page::Swap,
        Page::Bootloader,
    ];
    if facts.uefi && distro.features.contains_key("secureboot") {
        system.push(Page::SecureBoot);
    }
    if !distro.access_controls().is_empty() {
        system.push(Page::AccessControl);
    }
    if Firewall::offered(distro) {
        system.push(Page::Firewall);
    }
    if zoios_installer::tailscale::offered(config, distro) {
        system.push(Page::Tailscale);
    }
    if facts.charge_limit
        && zoios_installer::machine::offers_charge_limit(config, distro)
    {
        system.push(Page::Battery);
    }
    if !distro.hardening.is_empty() {
        system.push(Page::Hardening);
    }
    if !distro.boot_screens.is_empty() {
        system.push(Page::BootScreen);
    }
    system.push(Page::Network);
    let mut users = vec![Page::Root, Page::Users];
    if advanced {
        users.push(Page::Commands);
    }
    vec![
        Group {
            title: "Localization",
            pages: vec![Page::Keyboard, Page::Language, Page::Time]
        },
        Group {
            title: "Software",
            pages: software
        },
        Group {
            title: "System",
            pages: system
        },
        Group {
            title: "User settings",
            pages: users
        },
    ]
}

/// A locale for people: `English (United States) · en_US.UTF-8`.
#[must_use]
pub fn locale_label(locale: &str) -> String {
    let (language, region) = crate::lang::split(locale);
    let name = crate::lang::language_name(language).map_or_else(
        || language.to_string(),
        |(english, _)| english.to_string()
    );
    match region.and_then(crate::lang::region_name) {
        Some(region) => format!("{name} ({region}) · {locale}"),
        None => format!("{name} · {locale}")
    }
}

/// A keymap for people: `English (US) · us`.
#[must_use]
pub fn keymap_label(keymap: &str) -> String {
    match crate::lang::keymap_name(keymap) {
        Some(name) => format!("{name} · {keymap}"),
        None => keymap.to_string()
    }
}

/// `items` joined with spaces, or `none` as `None`.
fn list(items: &[String]) -> String {
    if items.is_empty() {
        "None".to_string()
    } else {
        items.join(" ")
    }
}

/// `text` with its first letter in upper case.
#[must_use]
pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A secure boot state for people, short.
fn firmware_mode(state: SecureBootState) -> &'static str {
    match state {
        SecureBootState::SetupMode => "firmware in setup mode",
        SecureBootState::Enabled => "firmware has keys, Secure Boot on",
        SecureBootState::Disabled => "firmware has keys, Secure Boot off",
        SecureBootState::Unsupported => "no Secure Boot"
    }
}

/// What the tile of `page` says.
#[must_use]
pub fn value(
    page: Page,
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro,
    facts: &Facts
) -> String {
    match page {
        Page::Keyboard => keymap_label(&config.keymap),
        Page::Language => locale_label(&config.locale),
        Page::Time => format!(
            "{} · {}",
            config.timezone,
            if config.ntp {
                "synchronised with NTP"
            } else {
                "set by hand"
            }
        ),
        Page::Profile => {
            let profile = distro.profile(&config.profile).map_or_else(
                || config.profile.clone(),
                |p| {
                    if p.description.is_empty() {
                        p.name.clone()
                    } else {
                        p.description.clone()
                    }
                }
            );
            std::iter::once(profile)
                .chain(config.app_group_titles(distro))
                .collect::<Vec<_>>()
                .join(" + ")
        }
        Page::Kernel => {
            distro.chosen_kernel(config.kernel.as_deref()).map_or_else(
                || "The base packages' kernel".to_string(),
                |k| {
                    if k.description.is_empty() {
                        k.name.clone()
                    } else {
                        format!("{} ({})", k.name, k.description)
                    }
                }
            ) + &config
                .fallback_kernel(distro)
                .map(|k| format!(" · fallback: {}", k.name))
                .unwrap_or_default()
        }
        Page::Packages => list(&config.packages),
        Page::Source => config.offline_packages.as_ref().map_or_else(
            || "Network · the registries".to_string(),
            |spec| format!("Offline · {spec}")
        ),
        Page::Registries => {
            if config.registries.is_empty() {
                "Official registry only".to_string()
            } else {
                format!("Official + {}", config.registries.join(" "))
            }
        }
        Page::Firmware => match config.firmware {
            Firmware::Detect if facts.firmware.is_empty() => {
                "Detected: nothing needed".to_string()
            }
            Firmware::Detect => {
                format!("Detected: {}", facts.firmware.join(", "))
            }
            Firmware::All => "All firmware".to_string(),
            Firmware::None => "None".to_string()
        },
        Page::Destination | Page::Manual => destination(config, facts),
        Page::Encryption => encryption(config),
        Page::Swap => match config.swap {
            _ if config.hibernate => format!(
                "{}Swap file, {} GiB, to hibernate",
                if config.swap.has_zram() {
                    "zram · "
                } else {
                    ""
                },
                config.swap_file_gib(facts.memory_kib).unwrap_or(1)
            ),
            Swap::Zram => config.zram.map_or_else(
                || "zram (compressed, in RAM)".to_string(),
                |zram| format!("zram · {}", zram.label())
            ),
            Swap::File => format!(
                "Swap file, {} GiB",
                config.swap_file_gib(facts.memory_kib).unwrap_or(1)
            ),
            Swap::ZramAndFile => format!(
                "zram · {}, and a swap file, {} GiB",
                config.zram.unwrap_or_default().label(),
                config.swap_file_gib(facts.memory_kib).unwrap_or(1)
            ),
            Swap::None => "None".to_string()
        },
        Page::Bootloader => config.bootloader.as_ref().map_or_else(
            || {
                if config.disk.is_none() {
                    "Chosen with the disk".to_string()
                } else {
                    "Not chosen".to_string()
                }
            },
            |b| {
                let mut text = b.kind.label().to_string();
                if b.uki {
                    text.push_str(" · unified kernel images");
                }
                if b.removable {
                    text.push_str(" · removable");
                }
                text.push_str(if facts.uefi { " · UEFI" } else { " · BIOS" });
                text
            }
        ),
        Page::SecureBoot => {
            let plan = zoios_installer::secureboot::Plan::new(
                config.secure_boot.as_ref(),
                facts.secure_boot
            );
            format!(
                "{} · {}",
                capitalized(plan.summary()),
                firmware_mode(facts.secure_boot)
            )
        }
        Page::AccessControl => {
            config.access_control(distro).label().to_string()
        }
        Page::Hardening => {
            if config.hardening.is_empty() {
                "The usual settings".to_string()
            } else {
                config.hardening_titles(distro).join(" · ")
            }
        }
        Page::BootScreen => config
            .boot_screen(distro)
            .map(|s| s.title().to_string())
            .unwrap_or_default(),
        Page::Firewall => config.firewall.name().to_string(),
        Page::Battery => config
            .machine
            .as_ref()
            .and_then(|machine| machine.charge_limit)
            .map_or_else(
                || "Charged all the way".to_string(),
                |percent| format!("Charged to {percent} %")
            ),
        Page::Tailscale => match &config.tailscale {
            None => "SSH answers every network".to_string(),
            Some(_) if credentials.tailscale_key.is_some() => {
                "SSH only through it · joins with a key".to_string()
            }
            Some(_) => "SSH only through it · joins with a link".to_string()
        },
        Page::Network => format!(
            "{} · {}{}",
            config.hostname,
            match &config.network {
                Network::Networkd => "systemd-networkd".to_string(),
                Network::NetworkManager => "NetworkManager".to_string(),
                Network::Static(n) =>
                    format!("{} on {}", n.address, n.interface),
                Network::None => "no network".to_string()
            },
            match config.dns_choice(distro) {
                Dns::Network => String::new(),
                Dns::Custom(_) => " · your own DNS".to_string(),
                named => format!(" · {} DNS", named.title())
            }
        ),
        Page::Root => {
            let keys = match config.root_ssh_keys.len() {
                0 => String::new(),
                1 => " · 1 SSH key".to_string(),
                n => format!(" · {n} SSH keys")
            };
            if credentials.root_password_hash.is_some() {
                format!("Password set{keys}")
            } else if keys.is_empty() {
                "Locked (use sudo)".to_string()
            } else {
                format!("Locked{keys}")
            }
        }
        Page::Users => {
            if config.first_boot_user {
                "Asked for at the first start".to_string()
            } else if config.users.is_empty() {
                "No user will be created".to_string()
            } else {
                config
                    .users
                    .iter()
                    .map(|u| {
                        if u.sudo {
                            format!("{} (administrator)", u.name)
                        } else {
                            u.name.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Page::Commands => match config.pre_commands.len()
            + config.custom_commands.len()
            + config.error_commands.len()
        {
            0 => "None".to_string(),
            1 => "1 command".to_string(),
            n => format!("{n} commands")
        }
    }
}

/// The destination tile: the disk and how it is used.
fn destination(config: &InstallConfig, facts: &Facts) -> String {
    let name = |device: &str| {
        facts
            .disks
            .iter()
            .find(|d| d.disk.path == device)
            .filter(|d| !d.disk.model.is_empty())
            .map_or_else(|| device.to_string(), |d| d.disk.model.clone())
    };
    match &config.disk {
        None => "No disk selected".to_string(),
        Some(DiskConfig::PreMounted) => {
            "Filesystems already mounted".to_string()
        }
        Some(DiskConfig::Manual(m)) if m.keep_home => {
            format!("{} · replace the system, keep /home", name(&m.device))
        }
        Some(DiskConfig::Manual(m)) => {
            format!("{} · partitioned by hand", name(&m.device))
        }
        Some(DiskConfig::WholeDisk(d)) => {
            let mut text =
                format!("Erase {} · {}", name(&d.device), d.filesystem.name());
            if d.raid.is_some() {
                text.push_str(" · RAID");
            }
            if d.lvm {
                text.push_str(if d.lvm_thin {
                    " · thin LVM"
                } else {
                    " · LVM"
                });
            }
            text
        }
        Some(DiskConfig::Beside(d)) => {
            format!(
                "Beside the systems on {} · {}",
                name(&d.device),
                d.filesystem.name()
            )
        }
    }
}

/// The encryption tile.
fn encryption(config: &InstallConfig) -> String {
    let what = encryption_kind(config);
    if config.recovery_key && config.encrypts() {
        format!("{what} · recovery key")
    } else {
        what
    }
}

/// What encrypts the disk, and what unlocks it.
fn encryption_kind(config: &InstallConfig) -> String {
    let unlock = |u: Unlock| match u {
        Unlock::Passphrase => "LUKS2 · passphrase",
        Unlock::Tpm2 => "LUKS2 · TPM2 or passphrase",
        Unlock::Fido2 => "LUKS2 · FIDO2 key or passphrase"
    };
    match &config.disk {
        Some(DiskConfig::Manual(m)) if m.encrypt && m.keep_home => {
            format!("{} (kept)", unlock(m.unlock))
        }
        Some(DiskConfig::Manual(m)) if m.encrypt => {
            format!("{} (/ only)", unlock(m.unlock))
        }
        Some(d) => match d.layout() {
            Some(w) if w.encrypt && w.opal.is_some() => {
                format!("{} · OPAL", unlock(w.unlock))
            }
            Some(w) if w.encrypt => unlock(w.unlock).to_string(),
            _ => "Off".to_string()
        },
        None => "Off".to_string()
    }
}

/// Whether `page` needs attention before installing: the TUI's "Still
/// to do" problems that belong to it.
#[must_use]
pub fn required(
    page: Page,
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro
) -> bool {
    let no_passphrase = credentials
        .encryption_password
        .as_deref()
        .is_none_or(str::is_empty);
    match page {
        Page::Destination => config.disk.is_none(),
        // Choosing the disk chooses a bootloader (as in the TUI), so it
        // is only wanted once there is a disk.
        Page::Bootloader => {
            config.disk.is_some() && config.bootloader.is_none()
        }
        Page::Encryption => match &config.disk {
            Some(DiskConfig::Manual(m)) => m.encrypt && no_passphrase,
            Some(d) => d.layout().is_some_and(|w| w.encrypt) && no_passphrase,
            None => false
        },
        Page::Users => !config.has_administrator(credentials, distro),
        Page::Network => {
            !zoios_installer::config::valid_hostname(&config.hostname)
        }
        _ => false
    }
}

/// Whether a disk layout uses btrfs for `/`.
#[must_use]
pub fn btrfs_root(config: &InstallConfig) -> bool {
    config
        .disk
        .as_ref()
        .and_then(DiskConfig::layout)
        .is_some_and(|d| d.filesystem == Filesystem::Btrfs)
}
