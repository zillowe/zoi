//! The distribution being installed: its packages, profiles, registries and
//! defaults.
//!
//! zoios-installer installs any ZoiOS distribution. What makes one different
//! from another (Parlex Linux is the built-in one) lives in a YAML file, read
//! from `--distro`, `/etc/zoios-installer/distro.yaml`,
//! `/usr/share/zoios-installer/distro.yaml`, or else the built-in Parlex
//! definition (`distros/parlex.yaml`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

/// The Parlex Linux definition, used when no other is found.
const BUILTIN: &str = include_str!("../distros/parlex.yaml");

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
    /// Default answers.
    #[serde(default)]
    pub defaults: Defaults
}

/// A set of packages and services for a kind of machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Profile {
    /// The name the user picks (`server`).
    pub name: String,
    /// What it is for.
    #[serde(default)]
    pub description: String,
    /// Packages it adds.
    #[serde(default)]
    pub packages: Vec<String>,
    /// systemd units it enables.
    #[serde(default)]
    pub services: Vec<String>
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
    pub keymap: String
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            hostname: default_hostname(),
            timezone: default_timezone(),
            locale: default_locale(),
            keymap: default_keymap()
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
    /// The built-in definition (Parlex Linux).
    ///
    /// # Errors
    ///
    /// Returns an error if the built-in definition does not parse, which the
    /// tests rule out.
    pub fn builtin() -> Result<Self> {
        Self::parse(BUILTIN).context("the built-in distribution definition")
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
        Ok(distro)
    }

    /// Loads `path`, or else the first definition in [`SEARCH_PATHS`], or
    /// else the built-in one. Returns it with where it came from.
    ///
    /// # Errors
    ///
    /// Returns an error if the definition found cannot be read or parsed.
    pub fn load(path: Option<&Path>) -> Result<(Self, Option<PathBuf>)> {
        let found = path.map(Path::to_path_buf).or_else(|| {
            SEARCH_PATHS.iter().map(PathBuf::from).find(|p| p.is_file())
        });
        match found {
            Some(path) => {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                let distro = Self::parse(&text)
                    .with_context(|| format!("parsing {}", path.display()))?;
                Ok((distro, Some(path)))
            }
            None => Ok((Self::builtin()?, None))
        }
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

    /// The profile named `name`.
    #[must_use]
    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_definition_parses() {
        let distro = Distro::builtin().expect("built-in parses");
        assert_eq!(distro.id, "parlex");
        assert!(distro.base_packages.contains(&"@core/parlex".to_string()));
        let default = distro.default_profile.clone().expect("a default");
        assert!(distro.profile(&default).is_some());
        assert_ne!(distro.feature("luks"), [] as [std::string::String; 0]);
        let kernel = distro.chosen_kernel(None).expect("a kernel");
        assert_eq!(kernel.packages, ["@core/linux"]);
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
