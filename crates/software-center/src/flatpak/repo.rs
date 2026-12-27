//! The files that say where a remote is and what it signs with
//! (`.flatpakrepo`).

use std::collections::BTreeMap;
use std::io::Read as _;

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;

use super::is_name;
use super::known::FLATHUB;
use crate::process::plain;

/// Flathub's own file. Its key is there too, so that it does not matter who
/// answers for Flathub's address.
const FLATHUB_FILE: &str = include_str!("../../data/flathub.flatpakrepo");

/// Where that is from.
pub const FLATHUB_SOURCE: &str =
    "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// The fingerprint of Flathub's key.
const FLATHUB_KEY: &str = "6E5C05D979C76DAF93C081354184DD4D907A7CAE";

/// The most bytes such a file has.
const MOST: u64 = 1024 * 1024;

/// What such a file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The name people see.
    pub title: String,
    /// Where the remote is.
    pub url: String,
    /// What it says of itself.
    pub about: String,
    /// The fingerprints of the keys that what it offers is signed with.
    pub keys: Vec<String>,
    /// Where the file is from: an address or a path.
    pub source: String,
    /// The file as Flatpak gets it: with what was read, and nothing else.
    text: String,
    /// The name it is to have, when an application's file told of it.
    suggested: Option<String>
}

/// The lines of the group `header` in `text`, or `None` without one. The last
/// of two for the same counts, as for Flatpak.
pub(super) fn group<'a>(
    text: &'a str,
    header: &str
) -> Option<BTreeMap<&'a str, &'a str>> {
    let mut lines = text.lines().map(str::trim);
    lines.find(|line| *line == header)?;
    Some(
        lines
            .take_while(|line| !line.starts_with('['))
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect()
    )
}

/// What is read from `from`, unless that is too large to be such a file.
fn take(from: impl std::io::Read) -> Result<String> {
    let mut bytes = Vec::new();
    from.take(MOST + 1).read_to_end(&mut bytes)?;
    // A whole application says so at its start.
    if u64::try_from(bytes.len())? > MOST && !bytes.starts_with(b"flatpak\0") {
        bail!("This is no file for Flatpak.");
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Fetches the file at `address`.
///
/// # Errors
///
/// Returns why there is none.
pub(super) fn fetch(address: &str) -> Result<String> {
    let response = crate::pictures::client()?
        .get(address)
        .send()?
        .error_for_status()?;
    take(response)
}

/// Reads the file at `path`.
///
/// # Errors
///
/// Returns why it cannot be read.
pub(super) fn open(path: &std::path::Path) -> Result<String> {
    take(std::fs::File::open(path)?)
}

impl Repo {
    /// Flathub.
    ///
    /// # Errors
    ///
    /// Returns an error if the file that is part of this program is broken.
    pub fn flathub() -> Result<Self> {
        Self::read(FLATHUB_FILE, FLATHUB_SOURCE)
    }

    /// Reads the file `text`, which is from `source`.
    ///
    /// # Errors
    ///
    /// Returns an error if it is no such file, is not reached over HTTPS, or
    /// has no key: nobody could tell then who made what the remote offers.
    pub fn read(text: &str, source: &str) -> Result<Self> {
        let values = group(text, "[Flatpak Repo]")
            .context("This is no file for a Flatpak source.")?;
        let of = |key: &str| values.get(key).copied().unwrap_or_default();
        ensure!(
            matches!(of("Version"), "" | "1"),
            "This file is for a newer Flatpak."
        );
        let url = of("Url");
        ensure!(
            url.starts_with("https://")
                && !url.contains(|c: char| c.is_whitespace() || c.is_control()),
            "Only a source with an address that starts with https:// can be \
             added here."
        );
        let key: String = of("GPGKey").split_whitespace().collect();
        ensure!(
            !key.is_empty(),
            "This source does not sign what it offers, so nobody can tell \
             whether somebody else changed it. It can only be added in a \
             terminal, with flatpak remote-add."
        );
        let key = base64::engine::general_purpose::STANDARD
            .decode(key)
            .context("The key of this source is broken")?;
        let keys = zoi_core::pgp::fingerprints(&key)
            .context("The key of this source is broken")?;
        let mut kept = String::from("[Flatpak Repo]\n");
        for (key, value) in &values {
            kept.push_str(key);
            kept.push('=');
            kept.push_str(value);
            kept.push('\n');
        }
        let title = plain(of("Title"));
        let about = ["Comment", "Description"]
            .into_iter()
            .map(|key| plain(of(key)))
            .find(|text| !text.is_empty());
        Ok(Self {
            title: if title.is_empty() { plain(url) } else { title },
            url: url.to_string(),
            about: about.unwrap_or_default(),
            keys,
            source: source.to_string(),
            text: kept,
            suggested: None
        })
    }

    /// The remote that the file of an application tells of in `values`, to
    /// be called `name`. That is Flathub itself, if it has its address and
    /// key.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::read`] returns.
    pub(super) fn of_ref(
        values: &BTreeMap<&str, &str>,
        source: &str,
        name: String
    ) -> Result<Self> {
        let mut text = String::from("[Flatpak Repo]\n");
        for key in [
            "Url",
            "GPGKey",
            "DeploySideloadCollectionID",
            "DeployCollectionID",
            "CollectionID"
        ] {
            if let Some(value) = values.get(key) {
                text = format!("{text}{key}={value}\n");
            }
        }
        // The title in there is that of the application.
        let url = values.get("Url").copied().unwrap_or_default();
        let host = url.split('/').nth(2).unwrap_or(url);
        text = format!("{text}Title={host}\n");
        let repo = Self::read(&text, source)?;
        if repo.is_flathub() {
            return Self::flathub();
        }
        Ok(Self {
            suggested: Some(name),
            ..repo
        })
    }

    /// Whether it has a file of its own, which Flatpak can be given.
    #[must_use]
    pub fn has_file(&self) -> bool {
        self.suggested.is_none()
    }

    /// The file as Flatpak gets it.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether it is Flathub itself.
    #[must_use]
    pub fn is_flathub(&self) -> bool {
        self.is_at(FLATHUB) && self.keys == [FLATHUB_KEY]
    }

    /// Whether `url` is the address of the same remote.
    #[must_use]
    pub fn is_at(&self, url: &str) -> bool {
        self.url.trim_end_matches('/') == url.trim_end_matches('/')
    }

    /// A name for the remote that is not among `taken`: that of the file, as
    /// everyone calls it.
    #[must_use]
    pub fn name(&self, taken: &[&str]) -> String {
        let file = self.source.split(['?', '#']).next().unwrap_or_default();
        let file = file.rsplit('/').next().unwrap_or_default();
        let stem = self.suggested.as_deref().unwrap_or_else(|| {
            file.strip_suffix(".flatpakrepo").unwrap_or(file)
        });
        let name: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') {
                    c
                } else {
                    '-'
                }
            })
            .take(60)
            .collect();
        let name = if is_name(&name) {
            name
        } else {
            "source".into()
        };
        if !taken.contains(&name.as_str()) {
            return name;
        }
        // One more than are taken always has a free one.
        (2..=taken.len() + 2)
            .map(|n| format!("{name}-{n}"))
            .find(|other| !taken.contains(&other.as_str()))
            .unwrap_or(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flathub's file with `from` replaced by `to`.
    fn changed(from: &str, to: &str) -> Result<Repo> {
        assert!(FLATHUB_FILE.contains(from), "{from}");
        Repo::read(&FLATHUB_FILE.replace(from, to), "/tmp/a b.flatpakrepo")
    }

    /// Why that is refused.
    fn refused(from: &str, to: &str) -> String {
        format!("{:#}", changed(from, to).expect_err("it is refused"))
    }

    #[test]
    fn flathub_is_flathub() {
        let flathub = Repo::flathub().expect("flathub");
        assert!(flathub.is_flathub());
        assert_eq!(flathub.title, "Flathub");
        assert_eq!(flathub.keys, [FLATHUB_KEY]);
        assert_eq!(flathub.name(&[]), "flathub");
        assert_eq!(flathub.name(&["flathub", "flathub-2"]), "flathub-3");
        // Flatpak gets what was read.
        let again = Repo::read(flathub.text(), FLATHUB_SOURCE);
        assert_eq!(again.expect("a file"), flathub);
    }

    #[test]
    fn another_address_with_the_name_of_flathub_is_not_flathub() {
        let url = "Url=https://dl.flathub.org/repo/";
        let other = changed(url, "Url=https://example.org/repo/");
        let other = other.expect("a file");
        assert!(!other.is_flathub());
        assert_eq!(other.name(&[]), "a-b");
    }

    #[test]
    fn what_cannot_be_trusted_is_refused() {
        assert!(refused("GPGKey=", "Key=").contains("does not sign"));
        assert!(refused("GPGKey=mQ", "GPGKey=!").contains("broken"));
        assert!(refused("Url=https:", "Url=http:").contains("https://"));
        assert!(refused("[Flatpak Repo]", "<html>").contains("no file"));
        let newer = "[Flatpak Repo]\nVersion=2";
        assert!(refused("[Flatpak Repo]", newer).contains("newer"));
    }

    #[test]
    fn only_what_was_read_goes_to_flatpak() {
        let more = "[Flatpak Repo]\nUrl=https://a.example/\n# x";
        let repo = changed("[Flatpak Repo]", more).expect("a file");
        // The later address counts, and is the only one left.
        assert_eq!(repo.url, "https://dl.flathub.org/repo/");
        assert_eq!(repo.text().matches("Url=").count(), 1);
        assert!(!repo.text().contains('#'));
    }
}
