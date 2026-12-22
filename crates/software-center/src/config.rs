//! How a distribution sets the Software Center up: its name, its logo and
//! what it features. Without a file, it is Zoi's own.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::Deserialize;

/// Where the file is looked for: the administrator's first.
pub const PATHS: [&str; 2] = [
    "/etc/zoi-software-center/config.yaml",
    "/usr/share/zoi-software-center/config.yaml"
];

/// The set-up.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// What it is called.
    pub name: String,
    /// What is under the name: the distribution's.
    pub distribution: Option<String>,
    /// A picture beside the name (PNG or SVG).
    pub logo: Option<PathBuf>,
    /// The picture for the light theme, when `logo` cannot be seen there.
    pub logo_light: Option<PathBuf>,
    /// The packages the front page features one of a day; every one with a
    /// screenshot when empty.
    pub featured: Vec<String>,
    /// The rows of the front page.
    pub sections: Vec<Section>
}

/// A row of the front page.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    /// Its heading.
    pub title: String,
    /// Its packages (`btop` or `main/btop`), in order. Those not on offer
    /// are left out.
    pub packages: Vec<String>
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "Software Center".to_string(),
            distribution: None,
            logo: None,
            logo_light: None,
            featured: Vec::new(),
            sections: Vec::new()
        }
    }
}

impl Config {
    /// The picture beside the name in the dark or the light theme.
    #[must_use]
    pub fn logo_for(&self, dark: bool) -> Option<&Path> {
        self.logo_light
            .as_deref()
            .filter(|_| !dark)
            .or(self.logo.as_deref())
    }

    /// Reads `path`, or the first of [`PATHS`] there is.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or is not valid.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let found = path.map(Path::to_path_buf).or_else(|| {
            PATHS.iter().map(PathBuf::from).find(|path| path.is_file())
        });
        let Some(path) = found else {
            return Ok(Self::default());
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("{} is not valid", path.display()))
    }

    /// Reads a set-up from YAML.
    ///
    /// # Errors
    ///
    /// Returns an error if it is not valid.
    pub fn parse(text: &str) -> Result<Self> {
        // An empty file changes nothing.
        if text
            .lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#'))
        {
            return Ok(Self::default());
        }
        Ok(serde_yaml::from_str(text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_set_is_as_without_a_file() {
        let config =
            Config::parse("distribution: Parlex Linux\n").expect("valid");
        assert_eq!(config.name, "Software Center");
        assert_eq!(config.distribution.as_deref(), Some("Parlex Linux"));
        assert_eq!(
            Config::parse("# nothing\n").expect("valid"),
            Config::default()
        );
    }

    #[test]
    fn a_misspelt_setting_is_an_error() {
        assert!(Config::parse("distro: Parlex\n").is_err());
    }

    #[test]
    fn the_example_is_valid() {
        let config = Config::parse(include_str!("../data/config.example.yaml"))
            .expect("valid");
        assert_ne!(config.sections.len(), 0);
    }
}
