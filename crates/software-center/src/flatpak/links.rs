//! What the window can be asked to open from outside: links to
//! applications, and the files that name one (`.flatpakref`), have one in
//! them (`.flatpak`), or name a remote (`.flatpakrepo`). Snaps have links and
//! files (`.snap`) too, and Zoi's packages files (`.zpa`).
//!
//! Such a file can come from anywhere. It is read here and shown, and
//! nothing in it is done before somebody agreed to it: given the file itself,
//! Flatpak would with `-y` also add the remotes it names, without a word.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};

use super::bundle::{self, Bundle};
use super::index::ARCH;
use super::repo::{self, Repo};
use super::{Known, Offering, Ref};
use crate::appstream::Component;
use crate::{archive, snap};

/// What the program is given to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// A package, by its name.
    Package(String),
    /// An application, by its ID (`appstream:org.gimp.GIMP`).
    App(String),
    /// A snap, by its name (`snap://krita`).
    Snap(String),
    /// A file at an address.
    Address(String),
    /// A file on this computer.
    File(PathBuf)
}

/// `text` after `scheme`, in whatever case that is written.
fn after<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(scheme.len())?;
    start.eq_ignore_ascii_case(scheme).then_some(rest)
}

/// The snap that `text` links to: `snap://NAME`, or its page on the web.
fn snap_in(text: &str) -> Option<&str> {
    let rest = if let Some(rest) = after(text, "snap:") {
        rest.trim_start_matches('/')
    } else {
        let rest = after(text, "https://snapcraft.io/")?;
        after(rest, "install/").unwrap_or(rest)
    };
    let name = rest.split(['/', '?', '#']).next()?;
    snap::is_name(name).then_some(name)
}

/// `text` with what is written as `%20` in an address.
fn decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((first, more)) = rest.split_first() {
        let code = (*first == b'%')
            .then(|| more.split_at_checked(2))
            .flatten()
            .and_then(|(code, after)| {
                let code = std::str::from_utf8(code).ok()?;
                let code = code
                    .chars()
                    .all(|c| c.is_ascii_hexdigit())
                    .then(|| u8::from_str_radix(code, 16).ok())??;
                Some((code, after))
            });
        let (byte, after) = code.unwrap_or((*first, more));
        bytes.push(byte);
        rest = after;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The file that `text` is the path or the `file:` address of. An address on
/// the web is none.
fn file_in(text: &str) -> PathBuf {
    if after(text, "https:")
        .or_else(|| after(text, "http:"))
        .is_some()
    {
        return PathBuf::new();
    }
    let Some(rest) = after(text, "file:") else {
        return PathBuf::from(text);
    };
    // Between the slashes is the name of this computer, or nothing.
    let path = rest
        .strip_prefix("//")
        .and_then(|rest| rest.find('/').and_then(|at| rest.get(at..)))
        .unwrap_or(rest);
    PathBuf::from(decoded(path))
}

/// Whether `path` ends in one of `endings`.
fn ends_in(path: &Path, endings: &[&str]) -> bool {
    path.extension()
        .is_some_and(|end| endings.iter().any(|e| end.eq_ignore_ascii_case(e)))
}

impl Link {
    /// Reads what the program was given.
    #[must_use]
    pub fn read(text: &str) -> Self {
        if let Some(rest) = after(text, "appstream:") {
            let id = rest.trim_start_matches('/');
            let id = id.split(['/', '?', '#']).next().unwrap_or_default();
            return Self::App(decoded(id));
        }
        let file = file_in(text);
        if archive::is_one(&file) || archive::is_source(&file) {
            return Self::File(file);
        }
        // The others are to what only Linux has.
        if !super::SUPPORTED {
            return Self::Package(text.to_string());
        }
        if let Some(name) = snap_in(text) {
            return Self::Snap(name.to_string());
        }
        if let Some(rest) = after(text, "flatpak+") {
            return Self::Address(rest.to_string());
        }
        if after(text, "https:")
            .or_else(|| after(text, "http:"))
            .is_some()
        {
            return Self::Address(text.to_string());
        }
        if after(text, "file:").is_some()
            || ends_in(&file, &["flatpakref", "flatpakrepo", "flatpak"])
            || snap::file::is_one(&file)
        {
            return Self::File(file);
        }
        Self::Package(text.to_string())
    }
}

/// An application that a file names, and where it says that is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    /// The application.
    pub reference: Ref,
    /// The address of its remote.
    pub url: String,
    /// The remote, or why it cannot be added.
    pub repo: Result<Repo, String>,
    /// Another remote, which may have the runtime it needs.
    pub runtime: Option<Repo>,
    /// Where the file of that is.
    runtime_at: Option<String>
}

impl Wish {
    /// Reads the file `text`, which is from `source`.
    fn read(text: &str, source: &str) -> Result<Self> {
        let values = repo::group(text, "[Flatpak Ref]")
            .context("This is no file for Flatpak.")?;
        let of = |key: &str| values.get(key).copied().unwrap_or_default();
        ensure!(
            matches!(of("Version"), "" | "1"),
            "This file is for a newer Flatpak."
        );
        ensure!(
            !matches!(of("IsRuntime"), "true" | "1"),
            "This file is for a runtime or an add-on, not for an application. \
             Flatpak installs it in a terminal, with flatpak install."
        );
        let branch = match of("Branch") {
            "" => "master",
            branch => branch
        };
        let reference =
            Ref::parse(&format!("app/{}/{ARCH}/{branch}", of("Name")))
                .context("This file does not say which application it is.")?;
        let url = of("Url");
        ensure!(!url.is_empty(), "This file does not say where it is from.");
        let name = match of("SuggestRemoteName") {
            "" => format!("{}-origin", reference.id),
            name => name.to_string()
        };
        let repo =
            Repo::of_ref(&values, source, name).map_err(|e| format!("{e:#}"));
        Ok(Self {
            reference,
            url: url.to_string(),
            repo,
            runtime: None,
            runtime_at: values.get("RuntimeRepo").map(ToString::to_string)
        })
    }

    /// It, with the remote for its runtime. Without that, Flatpak says so if
    /// the runtime is missing in the end.
    fn with_runtime(mut self) -> Self {
        let runtime = self.runtime_at.as_deref().and_then(repo::for_runtime);
        self.runtime = runtime.filter(|other| !other.is_at(&self.url));
        self
    }

    /// What it is called as long as nothing else is known of it.
    #[must_use]
    pub fn title(&self) -> &str {
        let id = &self.reference.id;
        id.rsplit('.').next().unwrap_or(id)
    }
}

/// A file that can be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum File {
    /// It names a remote.
    Remote(Box<Repo>),
    /// It names an application.
    App(Box<Wish>),
    /// It has one in it, and Flatpak has to read it.
    Unread(PathBuf),
    /// It has one in it.
    Bundle {
        /// What it says.
        bundle: Box<Bundle>,
        /// The remote that may have its runtime.
        runtime: Option<Box<Repo>>
    }
}

impl File {
    /// Reads the file `text`, which is from `source`.
    ///
    /// # Errors
    ///
    /// Returns why nothing can be done with it.
    pub fn read(text: &str, source: &str) -> Result<Self> {
        ensure!(
            !text.starts_with("flatpak\0"),
            "This file has a whole application in it. Download it, then open \
             it here."
        );
        if repo::group(text, "[Flatpak Ref]").is_some() {
            return Wish::read(text, source).map(|w| Self::App(Box::new(w)));
        }
        Repo::read(text, source).map(|repo| Self::Remote(Box::new(repo)))
    }

    /// Gets what `link` leads to.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be got, or what [`Self::read`] returns.
    pub fn open(link: &Link) -> Result<Self> {
        let file = match link {
            Link::Address(address) => {
                ensure!(
                    after(address, "https:").is_some(),
                    "Only addresses that start with https:// can be opened."
                );
                Self::read(&repo::fetch(address)?, address)?
            }
            Link::File(path) if bundle::is_one(path) => {
                return Ok(Self::Unread(path.clone()));
            }
            Link::File(path) => {
                Self::read(&repo::open(path)?, &path.to_string_lossy())?
            }
            Link::Package(_) | Link::App(_) | Link::Snap(_) => {
                bail!("This is no file.")
            }
        };
        Ok(match file {
            Self::App(wish) => Self::App(Box::new(wish.with_runtime())),
            other => other
        })
    }
}

impl Known {
    /// It, with the application that `wish` names on offer where its remote
    /// is in use: the catalogue of that can be missing, or not have it.
    #[must_use]
    pub fn with(mut self, wish: &Wish) -> Self {
        let name = wish.reference.to_string();
        let apps = Arc::new(vec![Component {
            id: wish.reference.id.clone(),
            title: wish.title().to_string(),
            flatpak: Some(name.clone()),
            graphical: true,
            ..Component::default()
        }]);
        for remote in &self.state.remotes {
            let has_it = self.offerings.iter().any(|one| {
                one.remote == remote.name
                    && one.installation == remote.installation
                    && one
                        .apps
                        .iter()
                        .any(|app| app.flatpak.as_ref() == Some(&name))
            });
            if remote.enabled && remote.is_at(&wish.url) && !has_it {
                self.offerings.push(Offering {
                    remote: remote.name.clone(),
                    installation: remote.installation.clone(),
                    apps: Arc::clone(&apps),
                    from_file: true
                });
            }
        }
        self
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::{self, flatpakref};

    #[test]
    fn a_link_is_told_from_a_name() {
        let file = |path: &str| Link::File(PathBuf::from(path));
        let app = || Link::App("org.gimp.GIMP".to_string());
        let address = |text: &str| Link::Address(text.to_string());
        for (text, link) in [
            ("main/btop", Link::Package("main/btop".to_string())),
            ("flatpak:a.b.C", Link::Package("flatpak:a.b.C".to_string())),
            ("appstream:org.gimp.GIMP", app()),
            ("appstream://org.gimp.GIMP", app()),
            ("AppStream://org.gimp.GIMP/?a=b", app()),
            (
                "flatpak+https://a.example/b.flatpakref",
                address("https://a.example/b.flatpakref")
            ),
            ("snap://krita", Link::Snap("krita".to_string())),
            ("snap:krita?channel=edge", Link::Snap("krita".to_string())),
            (
                "snap:--classic",
                Link::Package("snap:--classic".to_string())
            ),
            (
                "https://snapcraft.io/krita",
                Link::Snap("krita".to_string())
            ),
            (
                "https://snapcraft.io/install/krita/fedora",
                Link::Snap("krita".to_string())
            ),
            ("https://snapcraft.io/", address("https://snapcraft.io/")),
            ("krita_5.snap", file("krita_5.snap")),
            ("file:///tmp/a%20b.snap", file("/tmp/a b.snap")),
            ("https://a.example/b", address("https://a.example/b")),
            ("/tmp/a b.flatpakref", file("/tmp/a b.flatpakref")),
            ("a.FlatpakRepo", file("a.FlatpakRepo")),
            ("/tmp/it's a \"b\" #1.zpa", file("/tmp/it's a \"b\" #1.zpa")),
            ("-b.zpa", file("-b.zpa")),
            ("/tmp/100%25.zpa", file("/tmp/100%25.zpa")),
            ("file:///tmp/%2Da%20%C3%A4%23.zpa", file("/tmp/-a ä#.zpa")),
            ("hello.pkg.lua", file("hello.pkg.lua")),
            (
                "https://a.example/b.zpa",
                address("https://a.example/b.zpa")
            ),
            (
                "file:///tmp/a%20b%C3%A4.flatpakref",
                file("/tmp/a bä.flatpakref")
            ),
            (
                "file://pc/tmp/100%.flatpakref",
                file("/tmp/100%.flatpakref")
            ),
            ("file:/tmp/a.flatpakrepo", file("/tmp/a.flatpakrepo"))
        ] {
            assert_eq!(Link::read(text), link, "{text}");
        }
    }

    /// The application in the made-up file, with `more` in it.
    fn wish(more: &str) -> Wish {
        match File::read(&flatpakref(more), "/tmp/Radio.flatpakref") {
            Ok(File::App(wish)) => *wish,
            other => panic!("{other:?}")
        }
    }

    /// Why the made-up file is refused with `more` in it.
    fn refused(more: &str) -> String {
        let file = File::read(&flatpakref(more), "/tmp/Radio.flatpakref");
        format!("{:#}", file.expect_err("it is refused"))
    }

    #[test]
    fn a_file_names_an_application_and_its_source() {
        let wish = wish("Branch=stable");
        let name = format!("app/org.example.Radio/{ARCH}/stable");
        assert_eq!(wish.reference.to_string(), name);
        assert_eq!(wish.title(), "Radio");
        let repo = wish.repo.expect("a remote");
        assert_eq!(repo.url, "https://apps.example.org/repo/");
        assert_eq!(repo.title, "apps.example.org");
        assert_eq!(repo.name(&[]), "org.example.Radio-origin");
        assert!(!repo.is_flathub() && !repo.has_file());
        // Flatpak gets a file of a remote, not that of the application.
        assert!(repo.text().starts_with("[Flatpak Repo]\n"));
        assert!(!repo.text().contains("Name="), "{}", repo.text());
    }

    #[test]
    fn a_file_says_what_its_source_is_called() {
        let repo = wish("SuggestRemoteName=radio").repo.expect("a remote");
        assert_eq!(repo.name(&[]), "radio");
        // Whoever installs from flathub in a terminal means Flathub.
        for name in ["flathub", "FlatHub"] {
            let repo = wish(&format!("SuggestRemoteName={name}")).repo;
            let repo = repo.expect("a remote");
            assert_eq!(repo.name(&[]), "apps.example.org");
        }
        let wish = wish("Url=https://dl.flathub.org/repo/");
        // With the key that Zoi knows it is Flathub, whatever the file calls
        // it.
        let repo = wish.repo.expect("a remote");
        assert!(repo.is_flathub() && repo.has_file());
        assert_eq!(repo.name(&[]), "flathub");
    }

    #[test]
    fn a_file_without_a_key_can_only_use_what_is_there() {
        let error = wish("GPGKey=").repo.expect_err("it has no key");
        assert!(error.contains("does not sign"), "{error}");
    }

    #[test]
    fn what_cannot_be_opened_says_why() {
        assert!(refused("IsRuntime=true").contains("runtime or an add-on"));
        assert!(refused("Name=--system").contains("which application"));
        assert!(refused("Branch=a/b").contains("which application"));
        assert!(refused("Version=2").contains("newer"));
        assert!(refused("Url=").contains("where it is from"));
        let bundle = File::read("flatpak\0\u{1}\0", "/tmp/a.flatpak");
        let error = format!("{:#}", bundle.expect_err("it is refused"));
        assert!(error.contains("Download it"), "{error}");
        assert!(File::read("<html>", "/tmp/a.flatpakref").is_err());
        let plain = Link::Address("http://a.example/b.flatpakref".to_string());
        assert!(File::open(&plain).is_err());
    }

    #[test]
    fn a_runtime_source_that_is_the_same_is_none() {
        let flathub = format!("RuntimeRepo={}", repo::FLATHUB_SOURCE);
        let other = wish(&flathub).with_runtime();
        assert!(other.runtime.is_some_and(|repo| repo.is_flathub()));
        let same = format!("Url=https://dl.flathub.org/repo/\n{flathub}");
        assert_eq!(wish(&same).with_runtime().runtime, None);
    }

    #[test]
    fn what_a_file_names_is_on_offer_where_its_source_is() {
        let known = testing::flatpaks(None);
        let elsewhere = known.clone().with(&wish(""));
        assert_eq!(elsewhere, known);
        let wish = wish("Url=https://dl.flathub.org/repo\nBranch=stable");
        let listed = known.with(&wish);
        let apps = listed.apps();
        let radio = apps.iter().find(|app| app.id == "org.example.Radio");
        let offers = &radio.expect("the application").offers;
        assert_eq!(offers.len(), 2);
        // Nobody asked Flathub who makes it.
        assert!(offers.iter().all(|offer| offer.verified.is_none()));
        // It is there once.
        assert_eq!(listed.clone().with(&wish), listed);
    }
}
