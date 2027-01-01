//! The distribution being installed: its packages, profiles, registries and
//! defaults.
//!
//! zoios-installer installs any ZoiOS distribution. What makes one different
//! from another lives in a YAML file, read from `--distro`,
//! `/etc/zoios-installer/distro.yaml` or
//! `/usr/share/zoios-installer/distro.yaml`, which a package of the
//! distribution installs (Parlex Linux's is `@core/parlex/installer`). There
//! is none in the installers: without a file they do not start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use zoi_system::config::AccessControl;
use zoi_system::dns::Dns;

/// The command that installs Parlex Linux's definition, for who has none.
const INSTALL_PARLEX: &str =
    "sudo zoi install --scope system @core/parlex/installer";

/// Where a distribution's definition is looked for, in order.
pub const SEARCH_PATHS: &[&str] = &[
    "/etc/zoios-installer/distro.yaml",
    "/usr/share/zoios-installer/distro.yaml"
];

/// A `ZoiOS` distribution, as the installer needs to know it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Distro {
    /// Its name, shown to people (`Parlex Linux`).
    pub name: String,
    /// A short identifier: the bootloader's EFI directory and menu entries.
    pub id: String,
    /// Its logo, an image file (SVG or PNG) on the live system, for the
    /// graphical installer's dark themes; without one, the name is shown
    /// instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    /// The same for its light theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_light: Option<String>,
    /// Packages every installation gets.
    #[serde(default)]
    pub base_packages: Vec<String>,
    /// Registry URLs added before installing, beside the official one.
    #[serde(default)]
    pub registries: Vec<String>,
    /// The profiles to choose from.
    #[serde(default)]
    pub profiles: Vec<Profile>,
    /// The profile chosen unless the user picks another.
    #[serde(default)]
    pub default_profile: Option<String>,
    /// Groups of applications to add to a profile, each on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_groups: Vec<AppGroup>,
    /// Privacy and security options, each on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardening: Vec<crate::hardening::Hardening>,
    /// What a starting system can show, to choose one of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boot_screens: Vec<crate::boot_screen::BootScreen>,
    /// The kernels to choose from (none: the base packages bring one).
    #[serde(default)]
    pub kernels: Vec<Kernel>,
    /// The kernel chosen unless the user picks another (else the first).
    #[serde(default)]
    pub default_kernel: Option<String>,
    /// The packages each installer feature needs, by feature (`luks`,
    /// `btrfs`, `grub`, ...).
    #[serde(default)]
    pub features: BTreeMap<String, Vec<String>>,
    /// Firmware and microcode packages.
    #[serde(default)]
    pub firmware: FirmwareMap,
    /// Graphics drivers, installed for the display controllers they match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drivers: Vec<GpuDriver>,
    /// Default answers.
    #[serde(default)]
    pub defaults: Defaults,
    /// What it wants of passwords. The installers only warn about one that
    /// falls short.
    #[serde(default)]
    pub passwords: crate::strength::Rules,
    /// The service naming the time zone of a network address (`https://`,
    /// answering `{"time_zone": "Europe/Berlin"}`), which the installers
    /// offer to ask. Without one they do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geoip_url: Option<String>,
    /// The profiles with which the installers offer to stop charging a
    /// laptop's battery early.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charge_limit_profiles: Vec<String>,
    /// The command, run inside the new system, that lets the users of a
    /// domain it has joined log in (through SSSD). The `domain` feature's
    /// packages bring it; without that feature domains are not offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_logins: Option<String>
}

/// A set of packages and services for a kind of machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Profile {
    /// The name the user picks (`server`).
    pub name: String,
    /// What the simple installation calls it (`KDE Plasma`; unset: its
    /// name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What it is for.
    #[serde(default)]
    pub description: String,
    /// The desktop it installs, as `XDG_CURRENT_DESKTOP` names it (`KDE`).
    /// The simple installation shows desktops first, and suggests the one
    /// the live system runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<String>,
    /// Packages it adds.
    #[serde(default)]
    pub packages: Vec<String>,
    /// systemd units it enables.
    #[serde(default)]
    pub services: Vec<String>,
    /// The network the installed system gets unless the user picks another
    /// (unset: the installer's default, systemd-networkd).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<ProfileNetwork>,
    /// Kernel command line parameters its systems boot with, after the
    /// installer's own (the root filesystem, LUKS): `system.lua`'s
    /// `kernel_params`, for every bootloader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kernel_params: Vec<String>,
    /// The name of the boot screen its systems have unless another is chosen
    /// (one of [`Distro::boot_screens`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_screen: Option<String>,
    /// How its systems' boot menu shows (unset: visible, for `timeout`
    /// seconds). `hidden` shows it on a key press, and after a boot that
    /// failed: `bootloader({ menu = "hidden" })`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_menu: Option<zoi_system::config::BootMenu>,
    /// The bootloader its systems get unless the user chooses one
    /// (`systemd-boot`, `grub` or `limine`; unset: systemd-boot on UEFI,
    /// GRUB on BIOS). It yields when it cannot boot the machine or disk:
    /// see [`crate::config::Bootloader::default_for`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootloader: Option<crate::config::Bootloader>,
    /// The second kernel its systems get unless the user chooses otherwise
    /// (one of [`Distro::kernels`], by name), started when the first does
    /// not start (unset: none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_kernel: Option<String>,
    /// How its systems look after themselves, unless the user says otherwise:
    /// `machine({...})` in `system.lua`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<zoi_system::machine::MachineConfig>,
    /// Pictures of the systems it installs (a desktop), which the graphical
    /// installer shows. Those missing on the live system are left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<Screenshot>
}

/// A picture of what a profile installs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Screenshot {
    /// The image file (WebP, PNG or JPEG) on the live system.
    pub image: String,
    /// What it shows (`The application launcher`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String
}

impl Profile {
    /// What the simple installation calls it.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Whether its systems hide the boot menu.
    #[must_use]
    pub fn hides_boot_menu(&self) -> bool {
        self.boot_menu == Some(zoi_system::config::BootMenu::Hidden)
    }
}

/// Applications for one kind of work, offered beside a profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppGroup {
    /// The name a configuration has (`graphics`).
    pub name: String,
    /// What the installers call it (unset: its name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What it holds.
    #[serde(default)]
    pub description: String,
    /// The packages installing it, best a single collection.
    #[serde(default)]
    pub packages: Vec<String>,
    /// The systemd units it enables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    /// The profiles it is offered with (none listed: all of them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>
}

impl AppGroup {
    /// What the installers call it.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Whether it is offered with `profile`.
    #[must_use]
    pub fn suits(&self, profile: &str) -> bool {
        self.profiles.is_empty() || self.profiles.iter().any(|p| p == profile)
    }
}

/// How a profile's systems are networked by default.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProfileNetwork {
    /// systemd-networkd with DHCP, and iwd for Wi-Fi.
    Networkd,
    /// `NetworkManager`, as desktops use it.
    #[serde(alias = "network_manager")]
    Networkmanager,
    /// No network set up.
    None
}

/// A kernel the distribution offers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Kernel {
    /// The name the user picks (`linux-lts`).
    pub name: String,
    /// What it is.
    #[serde(default)]
    pub description: String,
    /// The packages installing it.
    #[serde(default)]
    pub packages: Vec<String>
}

/// Which firmware packages a machine needs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FirmwareMap {
    /// Firmware for every supported device.
    #[serde(default)]
    pub all: Vec<String>,
    /// Firmware by PCI vendor ID (`0x8086`).
    #[serde(default)]
    pub pci_vendors: BTreeMap<String, Vec<String>>,
    /// Microcode by CPU vendor (`AuthenticAMD`).
    #[serde(default)]
    pub cpu_vendors: BTreeMap<String, Vec<String>>
}

/// A graphics driver, for a vendor's display controllers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GpuDriver {
    /// The PCI vendor ID (`0x10de`).
    pub vendor: String,
    /// The lowest PCI device ID it supports (`0x1e00`), when the vendor's
    /// older devices need another driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_device: Option<String>,
    /// The packages installing it.
    pub packages: Vec<String>
}

/// The answers the installer starts with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Defaults {
    /// Host name.
    #[serde(default = "default_hostname")]
    pub hostname: String,
    /// Time zone.
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// Locale.
    #[serde(default = "default_locale")]
    pub locale: String,
    /// Console keymap.
    #[serde(default = "default_keymap")]
    pub keymap: String,
    /// Who answers DNS queries: `quad9`, `cloudflare`, `network` (the
    /// servers the network names) or a list of servers.
    #[serde(default)]
    pub dns: Dns
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            hostname: default_hostname(),
            timezone: default_timezone(),
            locale: default_locale(),
            keymap: default_keymap(),
            dns: Dns::default()
        }
    }
}

/// The default host name.
fn default_hostname() -> String {
    "zoios".to_string()
}

/// The default time zone.
fn default_timezone() -> String {
    "UTC".to_string()
}

/// The default locale.
fn default_locale() -> String {
    "en_US.UTF-8".to_string()
}

/// The default console keymap.
fn default_keymap() -> String {
    "us".to_string()
}

impl Distro {
    /// The made-up distribution of the tests.
    #[cfg(test)]
    pub(crate) fn example() -> Self {
        Self::parse(include_str!("../tests/data/distro.yaml"))
            .expect("the tests' definition parses")
    }

    /// Parses a definition.
    ///
    /// # Errors
    ///
    /// Returns an error if `yaml` is not a valid definition.
    pub fn parse(yaml: &str) -> Result<Self> {
        let distro: Self = serde_yaml::from_str(yaml)?;
        if distro.id.is_empty()
            || !distro
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(anyhow!(
                "the distribution id '{}' must be letters, digits, - or _",
                distro.id
            ));
        }
        if let Some(problem) = distro.boot_screens_problem() {
            return Err(anyhow!(problem));
        }
        Ok(distro)
    }

    /// Loads `path`, or else the first definition in [`SEARCH_PATHS`].
    /// Returns it with where it came from.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no definition, which says how to get one,
    /// or if the one found cannot be read or parsed.
    pub fn load(path: Option<&Path>) -> Result<(Self, PathBuf)> {
        let places: Vec<PathBuf> =
            SEARCH_PATHS.iter().map(PathBuf::from).collect();
        Self::load_from(path, &places)
    }

    /// [`Self::load`], looking in `places`.
    fn load_from(
        path: Option<&Path>,
        places: &[PathBuf]
    ) -> Result<(Self, PathBuf)> {
        let path = path
            .or_else(|| {
                places.iter().map(PathBuf::as_path).find(|p| p.is_file())
            })
            .ok_or_else(|| {
                anyhow!(
                    "There is no definition of a distribution to install on \
                     this system: install your distribution's (for Parlex \
                     Linux: {INSTALL_PARLEX}), or name a file with --distro \
                     FILE."
                )
            })?;
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let distro = Self::parse(&text)
            .with_context(|| format!("parsing {}", path.display()))?;
        Ok((distro, path.to_path_buf()))
    }

    /// The definition `name` means: a file, or the installed one when its
    /// `id` is `name` (`parlex`).
    ///
    /// # Errors
    ///
    /// Returns an error if there is no such definition, or it cannot be read
    /// or parsed.
    pub fn named(name: &str) -> Result<Self> {
        let places: Vec<PathBuf> =
            SEARCH_PATHS.iter().map(PathBuf::from).collect();
        Self::named_from(name, &places)
    }

    /// [`Self::named`], looking in `places`.
    fn named_from(name: &str, places: &[PathBuf]) -> Result<Self> {
        let path = Path::new(name);
        // No id has a slash or a dot.
        if path.is_file() || name.contains(['/', '.']) {
            return Ok(Self::load_from(Some(path), places)?.0);
        }
        let (distro, source) = Self::load_from(None, places)?;
        if !distro.id.eq_ignore_ascii_case(name) {
            return Err(anyhow!(
                "{} defines '{}', not '{name}': name the file of '{name}' \
                 with --distro FILE",
                source.display(),
                distro.id
            ));
        }
        Ok(distro)
    }

    /// What can confine programs in this distribution, its default first;
    /// empty when it packages neither `SELinux` nor `AppArmor`.
    #[must_use]
    pub fn access_controls(&self) -> Vec<AccessControl> {
        let mut found: Vec<_> = AccessControl::ALL
            .into_iter()
            .filter(|c| self.features.contains_key(c.name()))
            .collect();
        if !found.is_empty() {
            found.push(AccessControl::Off);
        }
        found
    }

    /// The packages `feature` needs (none if the distribution lists none).
    #[must_use]
    pub fn feature(&self, feature: &str) -> Vec<String> {
        self.features.get(feature).cloned().unwrap_or_default()
    }

    /// The kernel named `name`.
    #[must_use]
    pub fn kernel(&self, name: &str) -> Option<&Kernel> {
        self.kernels.iter().find(|k| k.name == name)
    }

    /// The kernel installed when `chosen` (a configuration's choice) is
    /// unset: the default, else the first; `None` without kernels.
    #[must_use]
    pub fn chosen_kernel(&self, chosen: Option<&str>) -> Option<&Kernel> {
        chosen
            .or(self.default_kernel.as_deref())
            .and_then(|name| self.kernel(name))
            .or_else(|| self.kernels.first())
    }

    /// `package`, for a system with the kernel `chosen` (a configuration's
    /// choice): a sub-package of the default kernel, such as a driver built
    /// with it (`@core/linux:zfs`), is the chosen kernel's own
    /// (`@core/linux/hardened:zfs`).
    #[must_use]
    pub fn for_kernel(&self, package: &str, chosen: Option<&str>) -> String {
        let name = |kernel: Option<&Kernel>| {
            kernel.and_then(|k| k.packages.first()).cloned()
        };
        let (Some(default), Some(chosen)) = (
            name(self.chosen_kernel(None)),
            name(self.chosen_kernel(chosen))
        ) else {
            return package.to_string();
        };
        package
            .strip_prefix(&default)
            .filter(|rest| rest.starts_with(':'))
            .map_or_else(|| package.to_string(), |sub| format!("{chosen}{sub}"))
    }

    /// Every package an installation of this distribution may need, for an
    /// offline package set (`zoi download --deps --distro`): the base
    /// packages, every kernel, the packages of `profiles` (its default
    /// profile when empty), every installer feature's (filesystems,
    /// bootloaders, encryption, networking, ...), every privacy and security
    /// option's, every boot screen's, and all firmware, so any choice in the
    /// installer can be made offline. All but ZFS and Stratis, which have to be
    /// added by name.
    ///
    /// # Errors
    ///
    /// Returns an error if a profile does not exist.
    pub fn offline_packages(&self, profiles: &[String]) -> Result<Vec<String>> {
        let mut list: Vec<String> = Vec::new();
        let mut add = |items: &[String]| {
            for item in items {
                if !list.contains(item) {
                    list.push(item.clone());
                }
            }
        };
        add(&self.base_packages);
        for kernel in &self.kernels {
            add(&kernel.packages);
        }
        let wanted: Vec<String> = if profiles.is_empty() {
            self.default_profile
                .clone()
                .or_else(|| self.profiles.first().map(|p| p.name.clone()))
                .into_iter()
                .collect()
        } else {
            profiles.to_vec()
        };
        for name in &wanted {
            let profile = self
                .profile(name)
                .ok_or_else(|| anyhow!(self.no_profile(name)))?;
            add(&profile.packages);
        }
        for (feature, packages) in &self.features {
            if feature != "zfs" && feature != "stratis" {
                add(packages);
            }
        }
        for option in &self.hardening {
            add(&option.packages);
        }
        for screen in &self.boot_screens {
            add(&screen.packages);
        }
        add(&self.firmware.all);
        for packages in self
            .firmware
            .pci_vendors
            .values()
            .chain(self.firmware.cpu_vendors.values())
        {
            add(packages);
        }
        Ok(list)
    }

    /// The application groups offered with `profile`.
    pub fn app_groups_for(
        &self,
        profile: &str
    ) -> impl Iterator<Item = &AppGroup> {
        self.app_groups.iter().filter(move |g| g.suits(profile))
    }

    /// The profile named `name`.
    #[must_use]
    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// The network the profile named `name` wants, if it wants a certain one.
    #[must_use]
    pub fn network_of(&self, name: &str) -> Option<crate::config::Network> {
        self.profile(name)?.network.map(Into::into)
    }

    /// Says that there is no profile `name`, and which there are.
    #[must_use]
    pub fn no_profile(&self, name: &str) -> String {
        let names: Vec<&str> =
            self.profiles.iter().map(|p| p.name.as_str()).collect();
        format!(
            "{} has no profile '{name}' (it has: {})",
            self.name,
            names.join(", ")
        )
    }

    /// The logo to show on a light background, or on a dark one. One made
    /// for the other could not be read.
    #[must_use]
    pub fn logo_on(&self, light: bool) -> Option<&str> {
        if light { &self.logo_light } else { &self.logo }.as_deref()
    }

    /// The profiles as the simple installation lists them: the desktops
    /// first.
    #[must_use]
    pub fn profiles_desktops_first(&self) -> Vec<&Profile> {
        let (desktops, others): (Vec<_>, Vec<_>) =
            self.profiles.iter().partition(|p| p.desktop.is_some());
        desktops.into_iter().chain(others).collect()
    }

    /// The profile the simple installation suggests on a live system whose
    /// `XDG_CURRENT_DESKTOP` is `running`: the same desktop, else the
    /// default profile when it is a desktop, else the first desktop. `None`
    /// without any desktop.
    #[must_use]
    pub fn suggested_desktop(&self, running: Option<&str>) -> Option<&Profile> {
        let mut names = running.unwrap_or_default().split(':');
        names
            .find_map(|name| {
                self.profiles.iter().find(|p| {
                    p.desktop
                        .as_deref()
                        .is_some_and(|d| d.eq_ignore_ascii_case(name))
                })
            })
            .or_else(|| {
                self.profile(self.default_profile.as_deref()?)
                    .filter(|p| p.desktop.is_some())
            })
            .or_else(|| self.profiles.iter().find(|p| p.desktop.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_systems_desktop_is_suggested() {
        let mut distro = Distro::example();
        let name = |distro: &Distro, running: Option<&str>| {
            distro.suggested_desktop(running).map(|p| p.name.clone())
        };
        for (running, expected) in [
            (Some("KDE"), "plasma"),
            (Some("GNOME"), "gnome"),
            (Some("example:GNOME"), "gnome"),
            (Some("COSMIC"), "plasma"),
            (Some(""), "plasma"),
            (None, "plasma")
        ] {
            assert_eq!(name(&distro, running).as_deref(), Some(expected));
        }
        let names: Vec<&str> = distro
            .profiles_desktops_first()
            .iter()
            .map(|p| p.title())
            .collect();
        assert_eq!(names.first(), Some(&"KDE Plasma"));
        assert_eq!(names.get(1), Some(&"GNOME"));
        assert_eq!(names.len(), distro.profiles.len());
        distro.default_profile = Some("gnome".to_string());
        assert_eq!(name(&distro, None).as_deref(), Some("gnome"));
        distro.profiles.retain(|p| p.desktop.is_none());
        assert_eq!(name(&distro, Some("KDE")), None);
    }

    #[test]
    fn a_definition_is_read() {
        let distro = Distro::example();
        assert_eq!(distro.id, "example");
        assert_eq!(distro.base_packages, ["@core/example"]);
        let default = distro.default_profile.clone().expect("a default");
        assert!(distro.profile(&default).is_some());
        assert_ne!(distro.feature("luks"), [] as [std::string::String; 0]);
        let kernel = distro.chosen_kernel(None).expect("a kernel");
        assert_eq!(kernel.packages, ["@core/linux"]);
        assert!(distro.kernel("linux-hardened").is_some());
    }

    #[test]
    fn without_a_definition_it_says_how_to_get_one() {
        let dir = tempfile::tempdir().expect("dir");
        let places = ["etc.yaml", "usr.yaml"].map(|f| dir.path().join(f));
        for error in [
            Distro::load_from(None, &places).expect_err("no definition"),
            Distro::named_from("parlex", &places).expect_err("no definition")
        ] {
            let text = format!("{error:#}");
            for part in ["no definition", INSTALL_PARLEX, "--distro FILE"] {
                assert!(text.contains(part), "{part}: {text}");
            }
        }

        // The administrator's wins, a file named wins over both.
        let [etc, usr] = &places;
        std::fs::write(usr, "name: Usr\nid: usr\n").expect("write");
        let id = |path| Distro::load_from(path, &places).expect("loads").0.id;
        assert_eq!(id(None), "usr");
        std::fs::write(etc, "name: Etc\nid: etc\n").expect("write");
        assert_eq!(id(None), "etc");
        assert_eq!(id(Some(usr)), "usr");
        let gone = dir.path().join("gone.yaml");
        let error =
            Distro::load_from(Some(&gone), &places).expect_err("no such file");
        assert!(format!("{error:#}").contains("gone.yaml"), "{error:#}");

        let named = |name: &str| Distro::named_from(name, &places);
        assert_eq!(named("ETC").expect("installed").id, "etc");
        let file = usr.to_string_lossy();
        assert_eq!(named(&file).expect("a file").id, "usr");
        let error = named("usr").expect_err("another is installed");
        assert!(error.to_string().contains("defines 'etc'"), "{error}");
    }

    #[test]
    fn drivers_follow_the_kernel() {
        let distro = Distro::example();
        let hardened = Some("linux-hardened");
        let zfs = "@core/linux:zfs";
        assert_eq!(distro.for_kernel(zfs, None), zfs);
        assert_eq!(
            distro.for_kernel(zfs, hardened),
            "@core/linux/hardened:zfs"
        );
        // Other packages below @core/linux are not the kernel's.
        for other in ["@core/linux/firmware:intel", "@extra/zfs"] {
            assert_eq!(distro.for_kernel(other, hardened), other);
        }
    }

    #[test]
    fn app_groups_name_profiles_that_exist() {
        let distro = Distro::example();
        assert_ne!(distro.app_groups, [] as [AppGroup; 0]);
        for group in &distro.app_groups {
            assert!(!group.packages.is_empty(), "{}", group.name);
            for profile in &group.profiles {
                assert!(distro.profile(profile).is_some(), "{profile}");
            }
        }
        let names = |profile: &str| -> Vec<String> {
            distro
                .app_groups_for(profile)
                .map(|g| g.name.clone())
                .collect()
        };
        assert!(names("plasma").contains(&"graphics".to_string()));
        assert!(!names("server").contains(&"graphics".to_string()));
        assert!(names("server").contains(&"containers".to_string()));
        assert!(names("gnome").contains(&"virtualization".to_string()));
        assert!(!names("server").contains(&"virtualization".to_string()));
    }

    #[test]
    fn desktop_profiles_are_networked_with_networkmanager() {
        let distro = Distro::example();
        for name in ["plasma", "gnome"] {
            let profile = distro.profile(name).expect("a desktop profile");
            assert_eq!(profile.network, Some(ProfileNetwork::Networkmanager));
        }
        let minimal = distro.profile("minimal").expect("minimal");
        assert_eq!(minimal.network, None);
        let config = crate::config::InstallConfig::defaults(&distro);
        assert_eq!(config.network, crate::config::Network::Networkd);

        let yaml = "name: X\nid: x\nprofiles:\n  - name: desk\n    network: \
                    networkmanager\ndefault_profile: desk\n";
        let desk = Distro::parse(yaml).expect("parses");
        let config = crate::config::InstallConfig::defaults(&desk);
        assert_eq!(config.network, crate::config::Network::NetworkManager);
        let bad = "name: X\nid: x\nprofiles:\n  - name: d\n    network: wifi\n";
        assert!(Distro::parse(bad).is_err());
    }

    #[test]
    fn desktop_profiles_have_captioned_screenshots() {
        let distro = Distro::example();
        for name in ["plasma", "gnome"] {
            let profile = distro.profile(name).expect("a desktop profile");
            assert!(!profile.screenshots.is_empty(), "{name}");
            for shot in &profile.screenshots {
                assert!(Path::new(&shot.image).is_absolute(), "{shot:?}");
                assert!(!shot.caption.is_empty(), "{shot:?}");
            }
        }
        let minimal = distro.profile("minimal").expect("minimal");
        assert_eq!(minimal.screenshots.len(), 0);

        // A caption is optional, an image is not.
        let yaml = |shot: &str| {
            format!(
                "name: X\nid: x\nprofiles:\n  - name: d\n    screenshots: \
                 [{shot}]\n"
            )
        };
        assert!(Distro::parse(&yaml("{image: /a.png}")).is_ok());
        assert!(Distro::parse(&yaml("{caption: A}")).is_err());
    }

    #[test]
    fn a_profile_says_how_its_systems_boot() {
        let distro = Distro::example();
        let gnome = distro.profile("gnome").expect("gnome");
        assert!(gnome.hides_boot_menu());
        assert_eq!(gnome.bootloader, Some(crate::config::Bootloader::Limine));
        let minimal = distro.profile("minimal").expect("minimal");
        assert!(!minimal.hides_boot_menu());
        assert_eq!(minimal.bootloader, None);
        let mut config = crate::config::InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "gnome");
        config.toggle_hardening("signed-drivers");
        let params = crate::boot::with_chosen_params(
            "root=UUID=x quiet rw",
            &config,
            &distro
        );
        assert_eq!(
            params,
            "root=UUID=x quiet rw splash loglevel=3 rd.udev.log_level=3 \
             systemd.show_status=auto vt.global_cursor_default=0 \
             module.sig_enforce=1"
        );
        let bad = "name: X\nid: x\nprofiles:\n  - name: d\n    boot_menu: \
                   sometimes\n";
        assert!(Distro::parse(bad).is_err());
    }

    #[test]
    fn an_offline_set_holds_every_choice() {
        let distro = Distro::example();
        let all = distro.offline_packages(&[]).expect("default profile");
        for wanted in [
            "@core/example",
            "@core/linux",
            "@core/btrfs-progs",
            "@core/cryptsetup",
            "@core/grub",
            "@core/limine",
            "@core/linux/firmware",
            "@core/linux/firmware:intel",
            "@core/intel-ucode",
            "@main/example/plymouth-theme",
            "@main/bootvine:boot-screen"
        ] {
            assert!(all.contains(&wanted.to_string()), "{wanted}: {all:?}");
        }
        assert!(!all.contains(&"@main/tmux".to_string()), "minimal only");
        for pool in ["@extra/zfs", "@extra/stratisd"] {
            assert!(!all.contains(&pool.to_string()), "by name only");
        }
        let server = distro
            .offline_packages(&["server".to_string()])
            .expect("server");
        assert!(server.contains(&"@main/tmux".to_string()));
        let mut unique = server.clone();
        unique.dedup();
        assert_eq!(unique.len(), server.len());
        let error = distro
            .offline_packages(&["desktop".to_string()])
            .expect_err("no such profile");
        assert!(error.to_string().contains("minimal, server"), "{error}");
    }

    #[test]
    fn ids_are_checked() {
        assert!(Distro::parse("name: X\nid: 'a b'\n").is_err());
        let minimal = Distro::parse("name: X\nid: x\n").expect("minimal");
        assert_eq!(minimal.defaults, Defaults::default());
        assert_eq!(minimal.feature("luks"), Vec::<String>::new());
        assert_eq!(minimal.chosen_kernel(None), None);
        let two = Distro::parse(
            "name: X\nid: x\nkernels:\n  - name: a\n  - name: \
             b\ndefault_kernel: b\n"
        )
        .expect("kernels");
        assert_eq!(two.chosen_kernel(None).map(|k| k.name.as_str()), Some("b"));
        assert_eq!(
            two.chosen_kernel(Some("a")).map(|k| k.name.as_str()),
            Some("a")
        );
    }
}
