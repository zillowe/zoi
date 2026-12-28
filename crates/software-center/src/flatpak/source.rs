//! What can be set up of a remote besides whether it is in use.
//!
//! The command does it, also for everyone: Flatpak itself asks for the
//! password then.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::{Flatpak, Installation, is_name};

/// The highest place in the order that is set here.
pub const HIGHEST: i32 = 99;

/// What Flathub is called on a drive, as it says itself.
const FLATHUB_ON_DRIVES: &str = "org.flathub.Stable";

/// How much the file with an allow list may have in it: it is read each time
/// Flatpak looks at the remote.
const MOST: u64 = 1024 * 1024;

/// How much the file with the keys of a remote may have in it.
const MOST_KEYS: u64 = 4 * 1024 * 1024;

/// The parts of Flathub that can be used by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Everything.
    All,
    /// What comes from who makes it.
    Verified,
    /// What is free software.
    Free,
    /// What is both.
    VerifiedAndFree
}

impl Part {
    /// Each of them, in the order they are shown.
    pub const EVERY: [Self; 4] =
        [Self::All, Self::Verified, Self::Free, Self::VerifiedAndFree];

    /// What Flatpak calls it; nothing for everything.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Verified => "verified",
            Self::Free => "floss",
            Self::VerifiedAndFree => "verified_floss"
        }
    }
}

/// Something that is set up of a remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    /// Its place in the order: the highest comes first.
    Order(i32),
    /// The part of it that is used.
    Only(Part),
    /// The file that says what of it is on offer; none offers everything.
    Allow(Option<PathBuf>),
    /// Whether runtimes that applications need can come from it.
    Runtimes(bool),
    /// What it is called on a drive: Flathub's own name for itself.
    Drives
}

impl Setting {
    /// The option of `flatpak remote-modify` for it.
    pub(super) fn option(&self) -> String {
        match self {
            Self::Order(order) => format!("--prio={order}"),
            Self::Only(part) => format!("--subset={}", part.name()),
            Self::Allow(Some(file)) => {
                format!("--filter={}", file.to_string_lossy())
            }
            Self::Allow(None) => "--no-filter".to_string(),
            Self::Runtimes(true) => "--use-for-deps".to_string(),
            Self::Runtimes(false) => "--no-use-for-deps".to_string(),
            Self::Drives => format!("--collection-id={FLATHUB_ON_DRIVES}")
        }
    }

    /// Whether it is something Flatpak can be given.
    pub(super) fn is_valid(&self) -> bool {
        match self {
            Self::Order(order) => (0..=HIGHEST).contains(order),
            Self::Allow(Some(file)) => {
                file.is_absolute()
                    && file
                        .to_str()
                        .is_some_and(|path| !path.contains(char::is_control))
            }
            Self::Only(_)
            | Self::Allow(None)
            | Self::Runtimes(_)
            | Self::Drives => true
        }
    }

    /// Whether other applications are on offer with it.
    #[must_use]
    pub fn changes_offer(&self) -> bool {
        matches!(self, Self::Only(_) | Self::Allow(_))
    }
}

/// Checks that `file` is an allow list as Flatpak reads them: a line for each
/// pattern, after `allow` or `deny`. Flatpak would take a broken one, and
/// then have nothing on offer from its remote.
///
/// # Errors
///
/// Returns what is wrong with it.
pub fn check_list(file: &Path) -> Result<()> {
    let about = fs::metadata(file).context("The file could not be read")?;
    ensure!(about.is_file(), "This is not a file.");
    ensure!(
        about.len() <= MOST,
        "The file is too large for such a list."
    );
    let text = fs::read_to_string(file)
        .context("The file could not be read as text")?;
    let mut has_rule = false;
    for (at, line) in (1..).zip(text.lines()) {
        let rule = line.split('#').next().unwrap_or_default();
        let mut words = rule.split_whitespace();
        let Some(does) = words.next() else {
            continue;
        };
        ensure!(
            matches!(does, "allow" | "deny")
                && words.next().is_some()
                && words.next().is_none(),
            "Line {at} of the file is not \u{201c}allow\u{201d} or \
             \u{201c}deny\u{201d} with one pattern."
        );
        has_rule = true;
    }
    ensure!(
        has_rule,
        "The file has no line that allows or denies anything."
    );
    Ok(())
}

/// What is only read of a remote when its page is open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Facts {
    /// The part of it that is used, as Flatpak calls it.
    pub part: String,
    /// The fingerprints of the keys that what it offers is signed with.
    pub keys: Vec<String>
}

/// The part of the remote `name` that is used, by what `flatpak remotes`
/// printed.
fn part_in(printed: &str, name: &str) -> Option<String> {
    printed.lines().find_map(|line| {
        let (one, part) = line.split_once('\t')?;
        (one.trim() == name).then(|| match part.trim() {
            "-" => String::new(),
            part => part.to_string()
        })
    })
}

impl Flatpak {
    /// What else there is to know of the remote `name` in `at`.
    ///
    /// # Errors
    ///
    /// Returns why Flatpak did not tell.
    pub fn facts(&self, name: &str, at: &Installation) -> Result<Facts> {
        ensure!(is_name(name), "This is not the name of a source.");
        let columns = "--columns=name,subset";
        let args = ["remotes", &at.option(), "--show-disabled", columns];
        let part = part_in(&self.ask(&args)?, name)
            .context("Flatpak does not have this source any more.")?;
        let keys = self
            .dir(at)
            .map(|dir| dir.join(format!("repo/{name}.trustedkeys.gpg")))
            .filter(|file| {
                fs::metadata(file).is_ok_and(|file| file.len() <= MOST_KEYS)
            })
            .and_then(|file| fs::read(file).ok())
            .and_then(|bytes| zoi_core::pgp::fingerprints(&bytes).ok());
        Ok(Facts {
            part,
            keys: keys.unwrap_or_default()
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::fake::Fake;

    #[test]
    fn only_what_flatpak_takes_is_set() {
        let allow = |path: &str| Setting::Allow(Some(PathBuf::from(path)));
        for (setting, option, valid) in [
            (Setting::Order(3), "--prio=3", true),
            (Setting::Order(-1), "--prio=-1", false),
            (Setting::Order(100), "--prio=100", false),
            (Setting::Only(Part::All), "--subset=", true),
            (Setting::Only(Part::Free), "--subset=floss", true),
            (allow("/etc/a list"), "--filter=/etc/a list", true),
            (allow("list"), "--filter=list", false),
            (Setting::Allow(None), "--no-filter", true),
            (Setting::Runtimes(false), "--no-use-for-deps", true)
        ] {
            assert_eq!(setting.option(), option);
            assert_eq!(setting.is_valid(), valid, "{option}");
        }
    }

    #[test]
    fn a_broken_allow_list_is_refused() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("list");
        let check = |text: &str| {
            fs::write(&file, text).expect("a file");
            check_list(&file).map_err(|e| format!("{e:#}"))
        };
        assert_eq!(
            check("# Ours\ndeny *\n\nallow org.gimp.GIMP # the editor\n"),
            Ok(())
        );
        for (text, why) in [
            ("deny *\nallowed org.gimp.GIMP\n", "Line 2 "),
            ("allow\n", "Line 1 "),
            ("allow a b\n", "Line 1 "),
            ("# nothing\n", "has no line")
        ] {
            let error = check(text).expect_err("it is broken");
            assert!(error.contains(why), "{error}");
        }
        assert!(check_list(dir.path()).is_err());
        assert!(check_list(&dir.path().join("gone")).is_err());
    }

    #[test]
    fn the_part_in_use_is_read() {
        let fake = Fake::new();
        let flatpak = fake.flatpak();
        fake.answer(
            "remotes --user --show-disabled --columns=name,subset",
            "flathub\tverified\nother\t-\n",
            0
        );
        let part = |name: &str| {
            flatpak
                .facts(name, &Installation::User)
                .map(|facts| facts.part)
        };
        assert_eq!(part("flathub").expect("facts"), "verified");
        assert_eq!(part("other").expect("facts"), "");
        assert!(part("gone").is_err());
        assert!(part("--all").is_err());
    }
}
