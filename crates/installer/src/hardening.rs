//! Privacy and security options of the distribution (`hardening` in its
//! file): stricter settings most installations do without, each with what
//! it costs, to turn on one by one.

use serde::{Deserialize, Serialize};

use crate::config::{Firewall, InstallConfig, Network};
use crate::distro::Distro;

/// One option on the installers' privacy and security page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hardening {
    /// The name a configuration has (`usbguard`).
    pub name: String,
    /// What the installers call it (unset: its name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What it does, and what it costs.
    #[serde(default)]
    pub description: String,
    /// The packages it adds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// The systemd units it enables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    /// The groups it adds the users to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// The kernel command line parameters it adds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kernel_params: Vec<String>,
    /// The profiles it is offered with (none listed: all of them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    /// The memory a computer should have for it, in GiB. The installers
    /// advise against it on one with less.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_memory_gib: Option<u64>,
    /// What else has to be chosen for it to do something.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>
}

/// Something a [`Hardening`] option only works with.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// firewalld as the firewall.
    Firewalld,
    /// `NetworkManager` as the network.
    Networkmanager,
    /// No SSH server, which it would lock out.
    NoSshServer
}

impl Need {
    /// Whether `config` has it.
    fn met(self, config: &InstallConfig, distro: &Distro) -> bool {
        match self {
            Self::Firewalld => config.firewall == Firewall::Firewalld,
            Self::Networkmanager => config.network == Network::NetworkManager,
            Self::NoSshServer => !config.runs_ssh(distro)
        }
    }

    /// What it asks for, after "needs".
    fn label(self) -> &'static str {
        match self {
            Self::Firewalld => "firewalld as the firewall",
            Self::Networkmanager => "NetworkManager as the network",
            Self::NoSshServer => "a system without the SSH server"
        }
    }
}

impl Hardening {
    /// What the installers call it.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// What it does and costs, for a computer with `memory_kib` of memory
    /// (0: not known).
    #[must_use]
    pub fn description_for(&self, memory_kib: u64) -> String {
        match self.min_memory_gib {
            // Firmware and the kernel keep some of the memory.
            Some(gib)
                if memory_kib > 0
                    && memory_kib < gib * (1 << 20) * 85 / 100 =>
            {
                format!(
                    "{} Not recommended on this computer: it has less than \
                     {gib} GB of memory.",
                    self.description
                )
            }
            _ => self.description.clone()
        }
    }

    /// Why it cannot be used with `config`, after its name; `None` when it
    /// can.
    #[must_use]
    pub fn obstacle(
        &self,
        config: &InstallConfig,
        distro: &Distro
    ) -> Option<String> {
        if !self.profiles.is_empty() && !self.profiles.contains(&config.profile)
        {
            return Some(format!(
                "is not for the profile '{}'",
                config.profile
            ));
        }
        self.needs
            .iter()
            .find(|need| !need.met(config, distro))
            .map(|need| format!("needs {}", need.label()))
    }
}

impl InstallConfig {
    /// The privacy and security options to show: those that work with the
    /// other choices, and those turned on before a choice made them
    /// useless, to be turned off.
    #[must_use]
    pub fn hardening_offered<'a>(
        &self,
        distro: &'a Distro
    ) -> Vec<&'a Hardening> {
        distro
            .hardening
            .iter()
            .filter(|h| {
                self.hardening.contains(&h.name)
                    || h.obstacle(self, distro).is_none()
            })
            .collect()
    }

    /// The privacy and security options turned on.
    pub fn hardening_chosen<'a>(
        &'a self,
        distro: &'a Distro
    ) -> impl Iterator<Item = &'a Hardening> {
        distro
            .hardening
            .iter()
            .filter(|h| self.hardening.contains(&h.name))
    }

    /// Turns the privacy and security option `name` on, or off.
    pub fn toggle_hardening(&mut self, name: &str) {
        if self.hardening.iter().any(|h| h == name) {
            self.hardening.retain(|h| h != name);
        } else {
            self.hardening.push(name.to_string());
        }
    }

    /// The titles of the privacy and security options turned on.
    #[must_use]
    pub fn hardening_titles(&self, distro: &Distro) -> Vec<String> {
        self.hardening_chosen(distro)
            .map(|h| h.title().to_string())
            .collect()
    }

    /// What is wrong with the privacy and security options turned on.
    #[must_use]
    pub fn hardening_problems(&self, distro: &Distro) -> Vec<String> {
        self.hardening
            .iter()
            .filter_map(|name| {
                let Some(option) =
                    distro.hardening.iter().find(|h| h.name == *name)
                else {
                    return Some(format!(
                        "there is no privacy and security option '{name}'"
                    ));
                };
                option.obstacle(self, distro).map(|why| {
                    format!(
                        "the privacy and security option '{}' {why}",
                        option.title()
                    )
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of the options `config` is offered.
    fn offered(config: &InstallConfig, distro: &Distro) -> Vec<String> {
        config
            .hardening_offered(distro)
            .iter()
            .map(|h| h.name.clone())
            .collect()
    }

    #[test]
    fn parlex_offers_what_suits_the_profile() {
        let distro = Distro::builtin().expect("distro");
        for option in &distro.hardening {
            assert!(!option.description.is_empty(), "{}", option.name);
            assert!(
                !(option.packages.is_empty()
                    && option.kernel_params.is_empty()),
                "{} does nothing",
                option.name
            );
            for profile in &option.profiles {
                assert!(distro.profile(profile).is_some(), "{profile}");
            }
        }
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        let desktop = offered(&config, &distro);
        for name in [
            "kernel",
            "network",
            "firewall",
            "usbguard",
            "sandbox",
            "outgoing",
            "audit",
            "notify",
            "checkup",
            "virus-scan"
        ] {
            assert!(desktop.contains(&name.to_string()), "{name}");
        }
        // The server logs already, and its SSH server has to be reached.
        config.choose_profile(&distro, "server");
        let server = offered(&config, &distro);
        for name in [
            "network",
            "firewall",
            "sandbox",
            "outgoing",
            "audit",
            "notify",
            "virus-scan"
        ] {
            assert!(!server.contains(&name.to_string()), "{name}");
        }
        assert!(server.contains(&"kernel".to_string()));
    }

    #[test]
    fn the_virus_scan_is_advised_against_with_little_memory() {
        let distro = Distro::builtin().expect("distro");
        let scan = distro
            .hardening
            .iter()
            .find(|h| h.name == "virus-scan")
            .expect("the option");
        let advised = |kib| {
            !scan
                .description_for(kib)
                .contains("Not recommended on this")
        };
        assert!(!advised(2 << 20));
        assert!(advised(8 << 20));
        // 4 GB, without what the firmware keeps, and not known.
        assert!(advised(3_900_000));
        assert!(advised(0));
        let config = InstallConfig::defaults(&distro);
        assert_eq!(config.hardening, [] as [String; 0], "off by default");
    }

    #[test]
    fn an_option_made_useless_is_a_problem_until_it_is_off() {
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.toggle_hardening("firewall");
        assert_eq!(config.hardening_problems(&distro), [] as [String; 0]);
        config.firewall = Firewall::Ufw;
        let problems = config.hardening_problems(&distro).join("\n");
        assert!(problems.contains("needs firewalld"), "{problems}");
        // It is still shown, to be turned off.
        assert!(offered(&config, &distro).contains(&"firewall".to_string()));
        config.toggle_hardening("firewall");
        assert_eq!(config.hardening_problems(&distro), [] as [String; 0]);
        assert!(!offered(&config, &distro).contains(&"firewall".to_string()));
        config.hardening = vec!["magic".to_string()];
        let problems = config.hardening_problems(&distro).join("\n");
        assert!(problems.contains("no privacy and security option"));
    }

    #[test]
    fn another_profile_keeps_the_options_that_suit_it() {
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.toggle_hardening("network");
        config.toggle_hardening("usbguard");
        config.choose_profile(&distro, "server");
        assert_eq!(config.hardening, ["usbguard"]);
    }
}
