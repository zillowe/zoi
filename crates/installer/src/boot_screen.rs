//! What a starting system shows (`boot_screens` in the distribution's
//! file): a picture, the units being started, or the boot's messages. Each
//! brings its packages and kernel parameters; every profile names the one
//! its systems have unless another is chosen.

use serde::{Deserialize, Serialize};

use crate::config::InstallConfig;
use crate::distro::Distro;

/// One choice on the installers' boot screen page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BootScreen {
    /// The name a configuration has (`plymouth`).
    pub name: String,
    /// What the installers call it (unset: its name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What one sees.
    #[serde(default)]
    pub description: String,
    /// The packages it adds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// The kernel command line parameters it adds, after the profile's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kernel_params: Vec<String>
}

impl BootScreen {
    /// What the installers call it.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }
}

impl Distro {
    /// The boot screen named `name`.
    #[must_use]
    pub fn boot_screen(&self, name: &str) -> Option<&BootScreen> {
        self.boot_screens.iter().find(|s| s.name == name)
    }

    /// The boot screen the systems of `profile` have unless another is
    /// chosen; `None` when the distribution offers none.
    #[must_use]
    pub fn default_boot_screen(&self, profile: &str) -> Option<&BootScreen> {
        self.boot_screen(self.profile(profile)?.boot_screen.as_deref()?)
    }

    /// What is wrong with the boot screens of the definition: a profile has
    /// to name one that exists, when there are any.
    pub(crate) fn boot_screens_problem(&self) -> Option<String> {
        self.profiles.iter().find_map(|profile| {
            match profile.boot_screen.as_deref() {
                Some(name) if self.boot_screen(name).is_none() => {
                    Some(format!(
                        "the profile '{}' has the boot screen '{name}', which \
                         is not in boot_screens",
                        profile.name
                    ))
                }
                None if !self.boot_screens.is_empty() => Some(format!(
                    "the profile '{}' names none of the boot_screens \
                     (boot_screen)",
                    profile.name
                )),
                _ => None
            }
        })
    }
}

impl InstallConfig {
    /// The boot screen of the new system: the one chosen, or else its
    /// profile's. `None` when the distribution offers none.
    #[must_use]
    pub fn boot_screen<'a>(
        &self,
        distro: &'a Distro
    ) -> Option<&'a BootScreen> {
        match &self.boot_screen {
            Some(name) => distro.boot_screen(name),
            None => distro.default_boot_screen(&self.profile)
        }
    }

    /// Chooses the boot screen `name`. The profile's own is not kept as a
    /// choice, so another profile brings its own again.
    pub fn choose_boot_screen(&mut self, distro: &Distro, name: &str) {
        let own = distro
            .default_boot_screen(&self.profile)
            .is_some_and(|s| s.name == name);
        self.boot_screen = (!own).then(|| name.to_string());
    }

    /// What is wrong with the boot screen chosen.
    #[must_use]
    pub fn boot_screen_problem(&self, distro: &Distro) -> Option<String> {
        let name = self.boot_screen.as_deref()?;
        if distro.boot_screen(name).is_some() {
            return None;
        }
        if distro.boot_screens.is_empty() {
            return Some(format!(
                "{} offers no choice of a boot screen: remove boot_screen",
                distro.name
            ));
        }
        let names: Vec<&str> = distro
            .boot_screens
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        Some(format!(
            "there is no boot screen '{name}' (there are: {})",
            names.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot::with_chosen_params;
    use crate::disk::Layout;
    use crate::system_lua::{self, Extras};

    /// The kernel parameters and packages the boot screen of `config` makes
    /// a difference in.
    fn installed(
        config: &InstallConfig,
        distro: &Distro
    ) -> (String, Vec<String>) {
        (
            with_chosen_params("root=UUID=x rw", config, distro),
            system_lua::packages(
                config,
                distro,
                &Layout::default(),
                &Extras::default()
            )
        )
    }

    #[test]
    fn every_profile_can_have_every_boot_screen() {
        let distro = Distro::example();
        for profile in ["minimal", "server", "plasma", "gnome"] {
            for screen in &distro.boot_screens {
                let mut config = InstallConfig::defaults(&distro);
                config.choose_profile(&distro, profile);
                config.choose_boot_screen(&distro, &screen.name);
                assert_eq!(config.boot_screen_problem(&distro), None);
                assert_eq!(config.boot_screen(&distro), Some(screen));
                let (params, packages) = installed(&config, &distro);
                let words: Vec<&str> = params.split(' ').collect();
                for param in &screen.kernel_params {
                    assert!(words.contains(&param.as_str()), "{params}");
                }
                for package in &screen.packages {
                    assert!(packages.contains(package), "{packages:?}");
                }
                // Nothing of the others.
                assert_eq!(
                    words.contains(&"splash"),
                    screen.name == "plymouth",
                    "{profile} {}: {params}",
                    screen.name
                );
                for other in &distro.boot_screens {
                    for package in &other.packages {
                        assert_eq!(
                            packages.contains(package),
                            screen.packages.contains(package),
                            "{profile} {}: {package}",
                            screen.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_file_without_a_boot_screen_gets_the_profiles() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        assert_eq!(installed(&config, &distro).0, "root=UUID=x rw");
        config.choose_profile(&distro, "plasma");
        let json = serde_json::to_string(&config).expect("json");
        assert!(!json.contains("boot_screen"), "{json}");
        let read: InstallConfig = serde_json::from_str(&json).expect("reads");
        assert_eq!(
            installed(&read, &distro).0,
            "root=UUID=x rw quiet splash loglevel=3 rd.udev.log_level=3 \
             systemd.show_status=auto vt.global_cursor_default=0"
        );
        let title = read.boot_screen(&distro).map(BootScreen::title);
        assert_eq!(title, Some("Plymouth"));
    }

    #[test]
    fn a_choice_stays_with_another_profile_and_a_default_does_not() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let name = |config: &InstallConfig| {
            config.boot_screen(&distro).map(|s| s.name.clone())
        };
        config.choose_boot_screen(&distro, "none");
        assert_eq!(config.boot_screen, None);
        config.choose_profile(&distro, "plasma");
        assert_eq!(name(&config).as_deref(), Some("plymouth"));
        config.choose_boot_screen(&distro, "bootvine");
        config.choose_profile(&distro, "server");
        assert_eq!(name(&config).as_deref(), Some("bootvine"));
        config.choose_boot_screen(&distro, "none");
        assert_eq!(config.boot_screen, None);
    }

    #[test]
    fn what_is_not_offered_is_a_problem() {
        let mut distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.boot_screen = Some("magic".to_string());
        let problem = config.boot_screen_problem(&distro).expect("unknown");
        assert!(problem.contains("plymouth, bootvine, none"), "{problem}");
        assert_eq!(config.boot_screen(&distro), None);
        // An older definition: nothing to choose, and nothing changes.
        distro.boot_screens.clear();
        config.boot_screen = Some("none".to_string());
        let problem = config.boot_screen_problem(&distro).expect("not offered");
        assert!(problem.contains("offers no choice"), "{problem}");
        config.boot_screen = None;
        assert_eq!(config.boot_screen_problem(&distro), None);
        assert_eq!(installed(&config, &distro).0, "root=UUID=x rw");
    }

    #[test]
    fn a_definition_names_boot_screens_that_exist() {
        let parse = |own: &str, screens: &str| {
            Distro::parse(&format!(
                "name: X\nid: x\nprofiles:\n  - name: d\n{own}{screens}"
            ))
        };
        let own = "    boot_screen: none\n";
        let screens = "boot_screens:\n  - name: none\n";
        assert!(parse("", "").is_ok());
        assert!(parse(own, screens).is_ok());
        for (own, screens, part) in [
            (own, "", "not in boot_screens"),
            ("", screens, "names none")
        ] {
            let error = parse(own, screens).expect_err(part).to_string();
            assert!(error.contains(part), "{error}");
        }
    }
}
