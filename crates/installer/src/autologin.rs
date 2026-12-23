//! Logging a user in when the computer starts, through the desktop's
//! display manager.

use std::path::Path;

use anyhow::Result;

use crate::config::InstallConfig;
use crate::distro::{Distro, Profile};
use crate::run::Runner;

/// A display manager the installer can set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayManager {
    /// Plasma's own, a fork of SDDM.
    PlasmaLogin,
    /// SDDM.
    Sddm,
    /// GNOME's.
    Gdm
}

impl DisplayManager {
    /// The one `profile` enables, if it is known.
    #[must_use]
    pub fn of(profile: &Profile) -> Option<Self> {
        profile.services.iter().find_map(|s| match s.as_str() {
            "plasmalogin.service" => Some(Self::PlasmaLogin),
            "sddm.service" => Some(Self::Sddm),
            "gdm.service" => Some(Self::Gdm),
            _ => None
        })
    }

    /// The one of the profile `config` installs.
    #[must_use]
    pub fn installed(distro: &Distro, config: &InstallConfig) -> Option<Self> {
        distro.profile(&config.profile).and_then(Self::of)
    }

    /// Its settings file, the section, and the settings logging `user` in.
    fn settings(
        self,
        user: &str
    ) -> (&'static str, &'static str, Vec<(&'static str, String)>) {
        let user = user.to_string();
        match self {
            Self::PlasmaLogin | Self::Sddm => (
                if self == Self::Sddm {
                    "/etc/sddm.conf"
                } else {
                    "/etc/plasmalogin.conf"
                },
                "Autologin",
                vec![("User", user), ("Session", "plasma".to_string())]
            ),
            Self::Gdm => (
                "/etc/gdm/custom.conf",
                "daemon",
                vec![
                    ("AutomaticLoginEnable", "True".to_string()),
                    ("AutomaticLogin", user),
                ]
            )
        }
    }
}

/// `text` (an INI file) with `settings` set in `section`, the rest kept.
fn with_settings(
    text: &str,
    section: &str,
    settings: &[(&str, String)]
) -> String {
    let header = format!("[{section}]");
    let mut lines: Vec<String> = Vec::new();
    let mut inside = false;
    let mut written = false;
    let new = || settings.iter().map(|(k, v)| format!("{k}={v}"));
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            inside = trimmed == header;
        }
        let replaced = inside
            && trimmed
                .split_once('=')
                .is_some_and(|(k, _)| settings.iter().any(|s| s.0 == k.trim()));
        if replaced {
            continue;
        }
        lines.push(line.to_string());
        if inside && trimmed == header && !written {
            lines.extend(new());
            written = true;
        }
    }
    if !written {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(header);
        lines.extend(new());
    }
    lines.join("\n") + "\n"
}

/// Sets up the display manager in `target` to log the configuration's
/// `autologin` user in, once the packages are there.
///
/// # Errors
///
/// Returns an error if its settings cannot be written.
pub fn set_up(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    target: &Path
) -> Result<()> {
    let Some(user) = &config.autologin else {
        return Ok(());
    };
    let Some(manager) = DisplayManager::installed(distro, config) else {
        runner.note(&format!(
            "{user} is not logged in automatically: the profile '{}' has no \
             login screen",
            config.profile
        ));
        return Ok(());
    };
    runner.stage(&format!("Logging {user} in automatically"));
    let (file, section, settings) = manager.settings(user);
    let path = target.join(file.trim_start_matches('/'));
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    runner.write(&path, &with_settings(&text, section, &settings), 0o644)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_replace_the_ones_there_and_keep_the_rest() {
        let settings = [
            ("AutomaticLoginEnable", "True".to_string()),
            ("AutomaticLogin", "alex".to_string())
        ];
        assert_eq!(
            with_settings(
                "# GDM\n[daemon]\nAutomaticLogin=old\nX=1\n\n[debug]\nY=2\n",
                "daemon",
                &settings
            ),
            concat!(
                "# GDM\n[daemon]\nAutomaticLoginEnable=True\n",
                "AutomaticLogin=alex\nX=1\n\n[debug]\nY=2\n"
            )
        );
        assert_eq!(
            with_settings("", "Autologin", &[("User", "alex".to_string())]),
            "[Autologin]\nUser=alex\n"
        );
    }

    #[test]
    fn the_desktops_have_a_display_manager() {
        let distro = Distro::builtin().expect("distro");
        for (profile, expected) in [
            ("plasma", Some(DisplayManager::PlasmaLogin)),
            ("gnome", Some(DisplayManager::Gdm)),
            ("minimal", None)
        ] {
            let mut config = InstallConfig::defaults(&distro);
            config.profile = profile.to_string();
            assert_eq!(DisplayManager::installed(&distro, &config), expected);
        }
    }

    #[test]
    fn the_new_system_gets_the_settings() {
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        config.profile = "gnome".to_string();
        config.autologin = Some("alex".to_string());
        let target = tempfile::tempdir().expect("temporary directory");
        let mut runner = Runner::new(false, None);
        set_up(&mut runner, &distro, &config, target.path()).expect("set up");
        let text =
            std::fs::read_to_string(target.path().join("etc/gdm/custom.conf"))
                .expect("written");
        assert!(text.contains("[daemon]\nAutomaticLoginEnable=True\n"));
    }
}
