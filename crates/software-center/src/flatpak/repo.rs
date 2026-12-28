//! The files that say where a remote is and what it signs with
//! (`.flatpakrepo`).

use std::collections::BTreeMap;
use std::io::Read as _;

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use zoi_system::home::flatpak::FLATHUB_FILE;

use super::is_name;
use super::known::FLATHUB;
use crate::process::plain;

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

/// The computer that `url` leads to, without a name or password before it:
/// `https://flathub.org@example.org/` is at `example.org`.
pub(super) fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    place.rsplit('@').next().unwrap_or(place)
}

/// The remote whose file is at `address`, for a runtime. That is no address
/// people were shown, so it says nothing when there is none.
pub(super) fn for_runtime(address: &str) -> Option<Repo> {
    if address == FLATHUB_SOURCE {
        return Repo::flathub().ok();
    }
    Repo::read(&fetch(address).ok()?, address).ok()
}

/// Whether people would read `title` as that of Flathub, also when it is
/// written with letters that only look like those.
fn looks_like_flathub(title: &str) -> bool {
    let letters: String = title
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            // A dotless i, and Cyrillic and Greek letters.
            '1' | 'i' | '|' | '\u{131}' | '\u{456}' | '\u{4cf}' | '\u{3b9}' => {
                'l'
            }
            '\u{430}' | '\u{3b1}' => 'a',
            '\u{442}' | '\u{3c4}' => 't',
            '\u{4bb}' | '\u{43d}' | '\u{3b7}' => 'h',
            '\u{3c5}' => 'u',
            '\u{432}' | '\u{44c}' | '\u{3b2}' => 'b',
            c => c
        })
        .filter(|c| c.is_alphanumeric())
        .collect();
    letters.contains("flathub")
}

/// What people see as the title of the remote at `url`, which calls itself
/// `title`. Only Flathub itself is shown as that; another that says so is
/// shown by where it is.
pub(super) fn shown_title(title: &str, url: &str, is_flathub: bool) -> String {
    if is_flathub || !looks_like_flathub(title) {
        return title.to_string();
    }
    let host = plain(host(url));
    if host.contains('.') {
        return host;
    }
    let url = plain(url);
    if url.is_empty() {
        "Unknown source".to_string()
    } else {
        url
    }
}

/// `text` with only what the name of a remote can have.
fn as_name(text: &str) -> String {
    let name: String = text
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
    if is_name(&name) {
        name
    } else {
        "source".to_string()
    }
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
        let mut repo = Self {
            title: if title.is_empty() { plain(url) } else { title },
            url: url.to_string(),
            about: about.unwrap_or_default(),
            keys,
            source: source.to_string(),
            text: kept,
            suggested: None
        };
        repo.title = shown_title(&repo.title, url, repo.is_flathub());
        Ok(repo)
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
        text = format!("{text}Title={}\n", host(url));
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
    /// everyone calls it. Only Flathub itself is called `flathub`, as what
    /// is installed from that in a terminal has to be from there.
    #[must_use]
    pub fn name(&self, taken: &[&str]) -> String {
        let file = self.source.split(['?', '#']).next().unwrap_or_default();
        let file = file.rsplit('/').next().unwrap_or_default();
        let stem = self.suggested.as_deref().unwrap_or_else(|| {
            file.strip_suffix(".flatpakrepo").unwrap_or(file)
        });
        let is_free = |name: &str| {
            self.is_flathub() || !name.eq_ignore_ascii_case("flathub")
        };
        let mut name = as_name(stem);
        if !is_free(&name) {
            name = as_name(host(&self.url));
        }
        if !is_free(&name) {
            name.push_str("-source");
        }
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

#[cfg(all(test, target_os = "linux"))]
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
        assert_eq!(other.title, "example.org");
    }

    #[test]
    fn only_flathub_is_called_flathub() {
        let named = |url: &str, file: &str| {
            let text =
                FLATHUB_FILE.replace("https://dl.flathub.org/repo/", url);
            let repo = Repo::read(&text, &format!("/tmp/{file}.flatpakrepo"));
            repo.expect("a file").name(&[])
        };
        for file in ["flathub", "Flathub", "FLATHUB"] {
            assert_eq!(named("https://example.org/a/", file), "example.org");
        }
        let hidden = "https://flathub@example.org/";
        assert_eq!(named(hidden, "flathub"), "example.org");
        assert_eq!(named("https://flathub/", "flathub"), "flathub-source");
        // Flathub's other one is known by this name.
        let beta = "https://dl.flathub.org/beta-repo/";
        assert_eq!(named(beta, "flathub-beta"), "flathub-beta");
        assert_eq!(named("https://dl.flathub.org/repo/", "flathub"), "flathub");
        // The address alone does not make it Flathub.
        let mut repo = Repo::flathub().expect("flathub");
        repo.keys = vec!["0".repeat(40)];
        assert_eq!(repo.name(&[]), "dl.flathub.org");
    }

    #[test]
    fn only_flathub_is_shown_as_flathub() {
        let url = "https://flathub.org@apps.example.org/repo/";
        for title in [
            "Flathub",
            "FLATHUB",
            " Flat-hub (official)",
            "FIathub",
            "Fl\u{430}thub",
            "Flat\u{200b}hub"
        ] {
            let shown = shown_title(title, url, false);
            assert_eq!(shown, "apps.example.org", "{title}");
        }
        assert_eq!(shown_title("Flathub", url, true), "Flathub");
        assert_eq!(shown_title("GNOME Nightly", url, false), "GNOME Nightly");
        let odd = "https://flathub/repo";
        assert_eq!(shown_title("Flathub", odd, false), odd);
        assert_eq!(shown_title("flathub", "", false), "Unknown source");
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
