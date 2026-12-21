//! Telling people that their `ZoiOS` distribution reached a new version.
//!
//! A distribution such as Parlex Linux rolls: its packages always follow the
//! registry, and its version (`VERSION_ID` in os-release, which a package
//! installs) is a milestone that every installation reaches by updating, not
//! a separate upgrade. When a transaction changes the version, Zoi says so
//! once, with where to read what is new.
//!
//! The version last seen is kept in `/var/lib/zoi/os-version`. The first
//! check only records it: a new installation is already on its version.
//! A distribution without `VERSION_ID` (rolling, before its first version)
//! is recorded as having none, so reaching its first version is announced.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use colored::Colorize;

/// Where the version last seen is kept, under the root.
pub const STAMP: &str = "var/lib/zoi/os-version";

/// The os-release field a distribution may set to the page describing its
/// versions (os-release's own fields have none; new ones take a prefix).
pub const NOTES_FIELD: &str = "ZOIOS_RELEASE_NOTES_URL";

/// What os-release says about the distribution's version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsVersion {
    /// `NAME` (`Parlex Linux`).
    pub name: String,
    /// `VERSION_ID` (`1.0`), empty when the distribution has none.
    pub id: String,
    /// `VERSION` (`1.0 Beta`), for people; `VERSION_ID` when unset.
    pub label: String,
    /// [`NOTES_FIELD`], else `HOME_URL`.
    pub notes_url: Option<String>
}

/// A field's value in os-release text, unquoted.
fn field(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (k, v) = line.trim().split_once('=')?;
        if k != key {
            return None;
        }
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(v);
        Some(v.replace("\\\"", "\"").replace("\\\\", "\\"))
    })
}

impl OsVersion {
    /// Reads it from os-release text.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let id = field(text, "VERSION_ID").unwrap_or_default();
        let label = field(text, "VERSION")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| id.clone());
        Self {
            name: field(text, "NAME")
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "The system".to_string()),
            id,
            label,
            notes_url: field(text, NOTES_FIELD)
                .or_else(|| field(text, "HOME_URL"))
                .filter(|u| !u.is_empty())
        }
    }

    /// Reads it from the os-release file under `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if neither `usr/lib/os-release` nor
    /// `etc/os-release` can be read.
    pub fn read(root: &Path) -> Result<Self> {
        let text = fs::read_to_string(root.join("etc/os-release"))
            .or_else(|_| fs::read_to_string(root.join("usr/lib/os-release")))
            .context("reading os-release")?;
        Ok(Self::parse(&text))
    }
}

/// The distribution moved from one version to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionChange {
    /// The version before (empty `id`: none, while it was rolling).
    pub from: OsVersion,
    /// The version now.
    pub to: OsVersion
}

impl VersionChange {
    /// What to tell people.
    #[must_use]
    pub fn message(&self) -> String {
        let mut text = format!("{} is now {}", self.to.name, self.to.label);
        if !self.from.id.is_empty() {
            let _ = write!(text, " (was {})", self.from.label);
        }
        text.push('.');
        if let Some(url) = &self.to.notes_url {
            let _ = write!(text, " What is new: {url}");
        }
        text
    }

    /// Prints [`Self::message`].
    pub fn print(&self) {
        println!("{} {}", "::".bold().green(), self.message());
    }
}

/// The stamp file under `root`.
#[must_use]
pub fn stamp_path(root: &Path) -> PathBuf {
    root.join(STAMP)
}

/// Compares the version under `root` with the one last seen and records it.
/// Returns the change when there was one to announce: a recorded version
/// that differs from the current one, which has a `VERSION_ID`.
///
/// # Errors
///
/// Returns an error if os-release cannot be read or the stamp cannot be
/// written.
pub fn check(root: &Path) -> Result<Option<VersionChange>> {
    let now = OsVersion::read(root)?;
    let stamp = stamp_path(root);
    let before = fs::read_to_string(&stamp)
        .ok()
        .map(|t| OsVersion::parse(&t));
    if before.as_ref().is_some_and(|b| b.id == now.id) {
        return Ok(None);
    }
    if let Some(dir) = stamp.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let record =
        format!("VERSION_ID=\"{}\"\nVERSION=\"{}\"\n", now.id, now.label);
    fs::write(&stamp, record)
        .with_context(|| format!("writing {}", stamp.display()))?;
    Ok(before
        .filter(|_| !now.id.is_empty())
        .map(|from| VersionChange { from, to: now }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes an os-release with `version` lines under `root`.
    fn os_release(root: &Path, version: &str) {
        let dir = root.join("usr/lib");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(
            dir.join("os-release"),
            format!(
                "NAME=\"Parlex Linux\"\nID=parlex\n{version}\
                 HOME_URL=\"https://example.org/parlex\"\n"
            )
        )
        .expect("write");
    }

    #[test]
    fn the_first_check_only_records_the_version() {
        let dir = tempfile::tempdir().expect("tempdir");
        os_release(dir.path(), "VERSION=\"1.0 Beta\"\nVERSION_ID=1.0\n");
        assert_eq!(check(dir.path()).expect("check"), None);
        assert_eq!(check(dir.path()).expect("check"), None);
        assert!(stamp_path(dir.path()).exists());
    }

    #[test]
    fn a_new_version_is_announced_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        os_release(dir.path(), "VERSION=\"1.0 Beta\"\nVERSION_ID=1.0\n");
        assert_eq!(check(dir.path()).expect("check"), None);
        os_release(dir.path(), "VERSION=\"1.1 Beta\"\nVERSION_ID=1.1\n");
        let change = check(dir.path()).expect("check").expect("a change");
        assert_eq!(
            change.message(),
            "Parlex Linux is now 1.1 Beta (was 1.0 Beta). \
             What is new: https://example.org/parlex"
        );
        assert_eq!(check(dir.path()).expect("check"), None);
    }

    #[test]
    fn leaving_rolling_for_a_first_version_is_announced() {
        let dir = tempfile::tempdir().expect("tempdir");
        os_release(dir.path(), "BUILD_ID=rolling\n");
        assert_eq!(check(dir.path()).expect("check"), None);
        os_release(dir.path(), "VERSION=\"1.0 Beta\"\nVERSION_ID=1.0\n");
        let change = check(dir.path()).expect("check").expect("a change");
        assert_eq!(
            change.message(),
            "Parlex Linux is now 1.0 Beta. What is new: https://example.org/parlex"
        );
    }

    #[test]
    fn the_release_notes_field_wins_over_the_home_page() {
        let parsed = OsVersion::parse(
            "NAME=Parlex\nVERSION_ID=1.0\n\
             ZOIOS_RELEASE_NOTES_URL='https://example.org/notes'\n\
             HOME_URL=https://example.org\n"
        );
        assert_eq!(parsed.label, "1.0");
        assert_eq!(
            parsed.notes_url.as_deref(),
            Some("https://example.org/notes")
        );
    }
}
