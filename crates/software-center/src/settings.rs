//! The user's own settings.

use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;

/// The theme.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// As the desktop has it.
    #[default]
    Desktop,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
    /// Always Night: dark, on pure black.
    Night
}

/// Whose software is chosen first when both have it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Prefers {
    /// Zoi's packages.
    #[default]
    Zoi,
    /// What Flatpak's remotes have.
    Flatpak
}

/// The settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The theme.
    pub appearance: Appearance,
    /// Where software goes when it can go anywhere.
    pub scope: Scope,
    /// Whose software is chosen first when both have it.
    pub prefers: Prefers,
    /// Whether what is searched for is also sent to the Snap Store, where
    /// there is snapd.
    pub snaps: bool,
    /// Whether it was offered to have the terminal find the commands that
    /// are installed for the user.
    pub told_of_terminal: bool
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::Desktop,
            scope: Scope::User,
            prefers: Prefers::Zoi,
            snaps: true,
            told_of_terminal: false
        }
    }
}

impl Settings {
    /// The settings in `path`, or the usual ones.
    #[must_use]
    pub fn load(path: Option<&Path>) -> Self {
        path.and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Keeps the settings in `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("no directory")?;
        std::fs::create_dir_all(dir)?;
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("new/settings.json");
        let settings = Settings {
            appearance: Appearance::Light,
            scope: Scope::System,
            prefers: Prefers::Flatpak,
            snaps: false,
            told_of_terminal: true
        };
        settings.save(&path).expect("saved");
        assert_eq!(Settings::load(Some(&path)), settings);
        std::fs::write(&path, "nonsense").expect("write");
        assert_eq!(Settings::load(Some(&path)), Settings::default());
    }
}
