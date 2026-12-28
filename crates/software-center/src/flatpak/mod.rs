//! Applications from Flatpak's remotes, such as Flathub, next to Zoi's
//! packages.
//!
//! A helper with Flatpak's library reads and changes everything (see
//! [`asking`]). The `flatpak` command does what the library cannot: it tells
//! and changes what the user holds, tells of older versions, forgets what an
//! application was allowed, and starts applications. Flatpak asks for a
//! password itself where it needs one. Only what it does for nobody but root
//! runs as root: see [`holding`] and [`versions`]. Where there is no Flatpak,
//! there is nothing of this in the window.

pub mod addons;
pub mod answers;
pub mod asking;
pub mod bundle;
pub mod care;
pub mod change;
pub mod data;
pub mod documents;
pub mod drive;
pub mod holding;
pub mod index;
pub mod known;
pub mod leftovers;
pub mod links;
pub mod moving;
pub mod overrides;
pub mod permissions;
pub mod protocol;
pub mod repo;
pub mod same;
pub mod source;
pub mod terms;
pub mod updates;
pub mod versions;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use zoi_core::types::Scope;

pub use self::change::Change;
pub use self::index::Offering;
pub use self::known::{Known, Offer, OnDisk};
use self::protocol::{Message, More, Request, Thing};
pub use self::terms::{Coming, Order, Terms};
pub use self::updates::{Newer, Outdated};
use crate::process::{flatpak_error, in_english, output_within};

/// Whether this system can have Flatpak: only Linux has it. Elsewhere there is
/// nothing of it in the window, and nothing looks for it.
pub const SUPPORTED: bool = cfg!(target_os = "linux");

/// The oldest Flatpak that can be used.
pub const OLDEST: (u32, u32) = (1, 12);

/// How long Flatpak may take to read what is on this computer.
const HERE: Duration = Duration::from_secs(30);

/// How long it may take to ask a remote something.
const THERE: Duration = Duration::from_mins(2);

/// A place Flatpak installs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Installation {
    /// The user's own.
    User,
    /// The one for everyone.
    System,
    /// Another one for everyone, which the administrator set up.
    Named(String)
}

impl Installation {
    /// The option that names it.
    #[must_use]
    pub fn option(&self) -> String {
        match self {
            Self::User => "--user".to_string(),
            Self::System => "--system".to_string(),
            Self::Named(name) => format!("--installation={name}")
        }
    }

    /// Whom what is in it is for.
    #[must_use]
    pub fn scope(&self) -> Scope {
        match self {
            Self::User => Scope::User,
            Self::System | Self::Named(_) => Scope::System
        }
    }
}

/// What names an application or a runtime in full
/// (`app/org.gimp.GIMP/x86_64/stable`). There are only valid ones, so that
/// none can be taken for an option.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ref {
    /// Whether it is an application, not a runtime or an add-on.
    pub app: bool,
    /// Its ID.
    pub id: String,
    /// The processor it is for.
    pub arch: String,
    /// The branch: `stable`, or a runtime's version.
    pub branch: String
}

impl Ref {
    /// Reads `kind/id/arch/branch`; `None` when it is not valid.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('/');
        let app = match parts.next()? {
            "app" => true,
            "runtime" => false,
            _ => return None
        };
        let id = parts.next().filter(|id| is_id(id))?;
        let arch = parts.next().filter(|arch| is_name(arch))?;
        let branch = parts.next().filter(|branch| is_name(branch))?;
        parts.next().is_none().then(|| Self {
            app,
            id: id.to_string(),
            arch: arch.to_string(),
            branch: branch.to_string()
        })
    }
}

impl std::fmt::Display for Ref {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.app { "app" } else { "runtime" };
        write!(f, "{kind}/{}/{}/{}", self.id, self.arch, self.branch)
    }
}

/// Whether `text` can be the ID of an application or a runtime.
#[must_use]
pub fn is_id(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    let last = parts.len().saturating_sub(1);
    text.len() <= 255
        && parts.len() > 2
        && parts.iter().enumerate().all(|(index, part)| {
            !part.starts_with(|c: char| c.is_ascii_digit())
                && !part.is_empty()
                && part.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || c == '_'
                        || (c == '-' && index == last)
                })
        })
}

/// Whether `text` can be the name of a remote, a branch, a processor or an
/// installation.
#[must_use]
pub fn is_name(text: &str) -> bool {
    text.len() <= 255
        && text.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// A place that offers applications, in one installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    /// Its name (`flathub`).
    pub name: String,
    /// The name people see.
    pub title: String,
    /// Where it is.
    pub url: String,
    /// The installation it is set up for.
    pub installation: Installation,
    /// Whether it is in use.
    pub enabled: bool,
    /// Whether it wants no one to look through what it offers, like the one
    /// Flatpak sets up for an application installed from a file.
    pub hidden: bool,
    /// Whether what it offers is signed.
    pub signed: bool,
    /// Whether it is a registry of container images, which has its
    /// catalogue in another place.
    pub oci: bool,
    /// The one thing it is there for, if it is one that Flatpak set up for a
    /// file.
    pub main_ref: Option<Ref>,
    /// What else there is to know of it.
    pub more: More
}

/// Why nobody looks after something any more.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EndOfLife {
    /// The reason its remote gives.
    pub reason: String,
    /// What takes its place.
    pub successor: Option<Ref>
}

/// An installed application, runtime or add-on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// What it is.
    pub reference: Ref,
    /// Where it is.
    pub installation: Installation,
    /// The remote it came from. One it was installed from as a file is there
    /// too, but has no address, and one can be gone.
    pub origin: String,
    /// Its build's checksum.
    pub commit: String,
    /// How many bytes it takes.
    pub size: u64,
    /// The runtime an application needs.
    pub runtime: Option<Ref>,
    /// Set when nobody looks after it any more.
    pub end_of_life: Option<EndOfLife>,
    /// The newest build that was downloaded of it.
    pub latest: Option<String>
}

/// What Flatpak has.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    /// The remotes, also those not in use.
    pub remotes: Vec<Remote>,
    /// What is installed.
    pub installed: Vec<Installed>,
    /// The patterns of what the user holds with `flatpak mask`.
    pub masked: Vec<(Installation, String)>,
    /// The patterns of the runtimes that stay though nothing needs them, as
    /// the user pinned them or installed them by themselves.
    pub pinned: Vec<(Installation, String)>,
    /// What could not be read, with the reason.
    pub unread: Vec<String>
}

/// Whether Flatpak can be used.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Found {
    /// There is none.
    #[default]
    Absent,
    /// It is there, but failed or took too long when it was asked for its
    /// version or where it installs to; this is why.
    Failing(String),
    /// It is older than [`OLDEST`]; this is its version.
    TooOld(String),
    /// It is there, but its library is not.
    NoLibrary,
    /// It is there.
    Ready(Flatpak)
}

impl Found {
    /// It, when it can be used.
    #[must_use]
    pub fn ready(&self) -> Option<&Flatpak> {
        match self {
            Self::Ready(flatpak) => Some(flatpak),
            Self::Absent
            | Self::Failing(_)
            | Self::TooOld(_)
            | Self::NoLibrary => None
        }
    }
}

/// The `flatpak` command, and the helper with its library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flatpak {
    /// The command.
    program: PathBuf,
    /// The helper.
    helper: PathBuf,
    /// The installations and where each is, the user's first.
    installations: Vec<(Installation, PathBuf)>,
    /// How long it may take to read what is on this computer.
    limit: Duration,
    /// How long the helper may say nothing at all.
    silence: Duration
}

/// The program `flatpak` on `PATH`.
fn program() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("flatpak"))
        .find(|path| path.is_file())
}

/// Looks for Flatpak, where it is [`SUPPORTED`].
#[must_use]
pub fn find() -> Found {
    if !SUPPORTED {
        return Found::Absent;
    }
    let Some(program) = program() else {
        return Found::Absent;
    };
    Flatpak::look(program, asking::helper())
}

/// Whether `error` is that there is no such program to start.
fn is_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Reads `Flatpak 1.18.6`.
fn version(printed: &str) -> Option<(u32, u32)> {
    let mut parts = printed.split_whitespace().last()?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

impl Flatpak {
    /// The Flatpak that `program` is, if it can be used with `helper`.
    #[must_use]
    pub fn look(program: PathBuf, helper: PathBuf) -> Found {
        Self::look_within(program, helper, HERE)
    }

    /// [`Self::look`], where each answer may take `limit`.
    fn look_within(
        program: PathBuf,
        helper: PathBuf,
        limit: Duration
    ) -> Found {
        let mut flatpak = Self {
            program,
            helper,
            installations: Vec::new(),
            limit,
            silence: asking::SILENCE
        };
        let printed = match flatpak.ask(&["--version"]) {
            Ok(printed) => printed,
            Err(e) if is_missing(&e) => return Found::Absent,
            Err(e) => return Found::Failing(format!("{e:#}"))
        };
        let Some(version) = version(&printed) else {
            return Found::Failing("It did not tell its version.".to_string());
        };
        if version < OLDEST {
            let words = printed.split_whitespace().last();
            return Found::TooOld(words.unwrap_or_default().to_string());
        }
        match flatpak.told(&Request::Installations, limit) {
            Ok(told) => {
                flatpak.installations =
                    told.into_iter().filter_map(read_installation).collect();
                Found::Ready(flatpak)
            }
            Err(e) if e.is::<asking::NoLibrary>() => Found::NoLibrary,
            Err(e) => Found::Failing(format!("{e:#}"))
        }
    }

    /// One for the tests of the window, which never runs `program`.
    #[must_use]
    #[cfg(target_os = "linux")]
    pub(crate) fn made_up(program: PathBuf) -> Self {
        Self {
            helper: PathBuf::new(),
            program,
            installations: vec![
                (Installation::User, PathBuf::new()),
                (Installation::System, PathBuf::new()),
            ],
            limit: HERE,
            silence: asking::SILENCE
        }
    }

    /// The command.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The helper.
    fn helper(&self) -> &Path {
        &self.helper
    }

    /// The installations, the user's first.
    pub fn installations(&self) -> impl Iterator<Item = &Installation> {
        self.installations.iter().map(|(one, _)| one)
    }

    /// Where `installation` is.
    #[must_use]
    pub fn dir(&self, installation: &Installation) -> Option<&Path> {
        self.installations
            .iter()
            .find(|(one, _)| one == installation)
            .map(|(_, dir)| dir.as_path())
    }

    /// What the command prints for `args`, which only read what is on this
    /// computer.
    ///
    /// # Errors
    ///
    /// Returns why it could not be told, in Flatpak's words when it has any.
    pub fn ask(&self, args: &[&str]) -> Result<String> {
        self.ask_within(args, self.limit)
    }

    /// [`Self::ask`], where it may take `limit`.
    fn ask_within(&self, args: &[&str], limit: Duration) -> Result<String> {
        let output = output_within(
            in_english(&mut Command::new(&self.program)).args(args),
            limit
        )
        .context("Flatpak could not be asked")?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            bail!("{}", flatpak_error(&said));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The remotes and what is installed. No remote is asked for that.
    #[must_use]
    pub fn read(&self) -> State {
        let mut state = State::default();
        for installation in self.installations() {
            match self.remotes(installation) {
                Ok(remotes) => state.remotes.extend(remotes),
                Err(e) => state.unread.push(format!("{e:#}"))
            }
            match self.installed(installation) {
                Ok(installed) => state.installed.extend(installed),
                Err(e) => state.unread.push(format!("{e:#}"))
            }
            for (command, patterns) in
                [("mask", &mut state.masked), ("pin", &mut state.pinned)]
            {
                match self.patterns(command, installation) {
                    Ok(all) => patterns.extend(
                        all.into_iter().map(|one| (installation.clone(), one))
                    ),
                    Err(e) => state.unread.push(format!("{e:#}"))
                }
            }
        }
        state
    }

    /// The remotes of `installation`.
    fn remotes(&self, installation: &Installation) -> Result<Vec<Remote>> {
        let request = Request::Remotes {
            at: installation.into()
        };
        let told = self.told(&request, self.limit)?;
        Ok(told
            .into_iter()
            .filter_map(|message| match message {
                Message::Remote(remote) => read_remote(remote, installation),
                _ => None
            })
            .collect())
    }

    /// What is in `installation`: first the applications, then the runtimes
    /// and add-ons.
    fn installed(&self, installation: &Installation) -> Result<Vec<Installed>> {
        let request = Request::Installed {
            at: installation.into()
        };
        let mut all: Vec<Installed> = self
            .told(&request, self.limit)?
            .into_iter()
            .filter_map(|message| match message {
                Message::Thing(thing) => read_installed(*thing, installation),
                _ => None
            })
            .collect();
        all.sort_by_cached_key(|one| {
            (!one.reference.app, one.reference.clone())
        });
        Ok(all)
    }

    /// The patterns of what the user holds in `installation`. The library
    /// does not tell them.
    fn masks(&self, installation: &Installation) -> Result<Vec<String>> {
        self.patterns("mask", installation)
    }

    /// The patterns that `flatpak mask` or `flatpak pin` lists for
    /// `installation`.
    fn patterns(
        &self,
        command: &str,
        installation: &Installation
    ) -> Result<Vec<String>> {
        let printed = self.ask(&[command, &installation.option()])?;
        Ok(printed
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .map(ToString::to_string)
            .collect())
    }
}

/// An installation the helper told of.
fn read_installation(message: Message) -> Option<(Installation, PathBuf)> {
    let Message::Installation { at, path } = message else {
        return None;
    };
    let installation = match at {
        protocol::Place::User => Installation::User,
        protocol::Place::System => Installation::System,
        protocol::Place::Named(name) if is_name(&name) => {
            Installation::Named(name)
        }
        protocol::Place::Named(_) => return None
    };
    Some((installation, PathBuf::from(path)))
}

/// A remote the helper told of, in `installation`.
fn read_remote(
    told: protocol::Remote,
    installation: &Installation
) -> Option<Remote> {
    let name = Some(told.name).filter(|name| is_name(name))?;
    let url = told.url.unwrap_or_default();
    let title = crate::process::plain(&told.title.unwrap_or_default());
    // How Flatpak itself tells them.
    let oci = url.starts_with("oci+");
    let mut remote = Remote {
        title: if title.trim().is_empty() {
            name.clone()
        } else {
            title
        },
        name,
        url,
        installation: installation.clone(),
        enabled: told.enabled,
        hidden: told.hidden,
        // Flatpak does not check signatures of container images.
        signed: !oci && told.signed,
        oci,
        main_ref: told.main_ref.as_deref().and_then(Ref::parse),
        more: read_more(told.more)
    };
    // It can be set up elsewhere, and change its title later.
    remote.title =
        repo::shown_title(&remote.title, &remote.url, remote.is_flathub());
    Some(remote)
}

/// What the helper told of a remote besides, as it can be shown.
fn read_more(told: More) -> More {
    let shown = |text: Option<String>| {
        text.map(|text| crate::process::plain(&text))
            .filter(|text| !text.trim().is_empty())
    };
    More {
        about: shown(told.about),
        // It is opened in the browser.
        website: shown(told.website).filter(|url| {
            url.starts_with("https://") || url.starts_with("http://")
        }),
        allow: shown(told.allow),
        branch: shown(told.branch),
        collection: shown(told.collection),
        ..told
    }
}

/// Something the helper told of that is installed in `installation`.
fn read_installed(
    thing: Thing,
    installation: &Installation
) -> Option<Installed> {
    Some(Installed {
        reference: Ref::parse(&thing.reference)?,
        installation: installation.clone(),
        end_of_life: end_of_life(&thing),
        latest: thing.latest,
        origin: thing.origin.unwrap_or_default(),
        commit: thing.commit,
        size: thing.size,
        runtime: thing.runtime.as_deref().and_then(Ref::parse)
    })
}

/// What `thing` says about its end of life, if anything.
fn end_of_life(thing: &Thing) -> Option<EndOfLife> {
    let successor = thing.successor.as_deref().and_then(Ref::parse);
    (thing.ended.is_some() || successor.is_some()).then(|| EndOfLife {
        reason: crate::process::plain(thing.ended.as_deref().unwrap_or("")),
        successor
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_valid_refs_are_taken() {
        let gimp = "app/org.gimp.GIMP/x86_64/stable";
        let read = Ref::parse(gimp).expect("a ref");
        assert!(read.app);
        assert_eq!(read.id, "org.gimp.GIMP");
        assert_eq!(read.to_string(), gimp);
        for valid in [
            "runtime/org.freedesktop.Platform.GL.nvidia-580-95/x86_64/1.4",
            "app/com.github.tchx84.Flatseal/aarch64/stable",
            "app/org._0ad.game/x86_64/beta"
        ] {
            assert!(Ref::parse(valid).is_some(), "{valid}");
        }
        for wrong in [
            "",
            "org.gimp.GIMP",
            "app/gimp/x86_64/stable",
            "app/org.gimp/x86_64/stable",
            "app/org.gimp.GIMP/x86_64",
            "app/org.gimp.GIMP/x86_64/stable/more",
            "app/org.gimp.GIMP//stable",
            "app/org.gimp.GIMP/x86_64/--force",
            "app/org.gi-mp.GIMP/x86_64/stable",
            "app/org.0ad.game/x86_64/stable",
            "app/org.gimp.GI MP/x86_64/stable",
            "app/../../etc/x86_64/stable",
            "other/org.gimp.GIMP/x86_64/stable"
        ] {
            assert_eq!(Ref::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_name_is_never_an_option() {
        assert!(is_name("flathub-beta"));
        assert!(is_name("22.08"));
        for wrong in ["", "-y", "--system", "a b", "a/b", ".hidden", "a\nb"] {
            assert!(!is_name(wrong), "{wrong:?}");
        }
    }

    #[test]
    fn the_end_of_life_is_told_with_its_reason() {
        let of = |ended: Option<&str>, successor: Option<&str>| {
            end_of_life(&Thing {
                reference: "app/org.a.Old/x86_64/stable".to_string(),
                commit: "ab".to_string(),
                origin: None,
                download: None,
                size: 0,
                runtime: None,
                ended: ended.map(ToString::to_string),
                successor: successor.map(ToString::to_string),
                metadata: None,
                latest: None
            })
        };
        let new = Some("app/org.gnome.Manuals/x86_64/stable");
        let renamed = of(Some("It was renamed.\u{1b}[1m"), new);
        let renamed = renamed.expect("it ended");
        assert_eq!(renamed.reason, "It was renamed.");
        assert_eq!(
            renamed.successor.map(|s| s.id).as_deref(),
            Some("org.gnome.Manuals")
        );
        let ended = of(Some("Archived"), Some("nonsense")).expect("it ended");
        assert_eq!(ended.successor, None);
        assert_eq!(of(None, None), None);
    }

    #[test]
    fn only_valid_installations_are_taken() {
        let read = |at| {
            read_installation(Message::Installation {
                at,
                path: "/srv/games".to_string()
            })
        };
        let named = |name: &str| protocol::Place::Named(name.to_string());
        let (games, path) = read(named("games")).expect("games");
        assert_eq!(games.option(), "--installation=games");
        assert_eq!(games.scope(), Scope::System);
        assert_eq!(path, PathBuf::from("/srv/games"));
        assert_eq!(read(named("--bad")), None);
    }

    #[test]
    fn a_version_is_compared_by_its_numbers() {
        assert_eq!(version("Flatpak 1.18.6\n"), Some((1, 18)));
        assert!(version("Flatpak 1.9.3").expect("a version") < OLDEST);
        assert!(version("Flatpak 2.0.0").expect("a version") > OLDEST);
        assert_eq!(version("nonsense"), None);
    }

    #[test]
    fn a_remote_is_not_shown_as_flathub_when_it_is_another() {
        let title = |url: &str, title: &str| {
            let told = protocol::Remote {
                name: "flathub".to_string(),
                title: Some(title.to_string()),
                url: Some(url.to_string()),
                enabled: true,
                hidden: false,
                signed: true,
                main_ref: None,
                more: More::default()
            };
            let remote = read_remote(told, &Installation::User);
            remote.expect("a remote").title
        };
        let flathub = "https://dl.flathub.org/repo/";
        assert_eq!(title(flathub, "Flathub"), "Flathub");
        let other = "https://apps.example.org/repo/";
        assert_eq!(title(other, "Flathub"), "apps.example.org");
        // Without a title it would be shown by its name.
        assert_eq!(title(other, ""), "apps.example.org");
        assert_eq!(title(other, "Radio"), "Radio");
    }

    #[test]
    fn flatpak_tells_its_remotes_and_what_is_installed() {
        let fake = crate::testing::fake::Fake::new();
        let state = fake.flatpak().read();
        assert_eq!(state.unread, [] as [String; 0]);
        let remotes: Vec<_> = state
            .remotes
            .iter()
            .map(|r| {
                (r.name.as_str(), &r.installation, r.enabled, r.signed, r.oci)
            })
            .collect();
        assert_eq!(
            remotes,
            [
                ("flathub", &Installation::User, true, true, false),
                ("fedora", &Installation::System, true, false, true),
                ("flathub", &Installation::System, true, true, false),
                ("testing", &Installation::System, false, true, false)
            ]
        );
        assert_eq!(state.remotes.last().expect("one").title, "testing");
        let apps: Vec<_> =
            state.installed.iter().filter(|i| i.reference.app).collect();
        let ids: Vec<_> =
            apps.iter().map(|i| i.reference.id.as_str()).collect();
        assert_eq!(
            ids,
            ["org.example.Local", "org.gimp.GIMP", "org.gnome.Builder"]
        );
        let gimp = apps.get(1).expect("gimp");
        assert_eq!(gimp.size, 268_800_000);
        assert!(gimp.commit.starts_with("01eacaf5a764"));
        assert_eq!(
            gimp.runtime.as_ref().map(ToString::to_string).as_deref(),
            Some("runtime/org.gnome.Platform/x86_64/51")
        );
        assert!(gimp.end_of_life.is_none());
        assert!(apps.get(2).expect("builder").end_of_life.is_some());
        assert_eq!(
            state.installed.iter().filter(|i| !i.reference.app).count(),
            3
        );
    }

    #[test]
    fn what_cannot_be_read_does_not_hide_the_rest() {
        let fake = crate::testing::fake::Fake::new();
        fake.fail(r#"{"installed":{"at":"user""#, "The repository is broken");
        let state = fake.flatpak().read();
        assert_eq!(state.unread, ["The repository is broken"]);
        assert_eq!(state.remotes.len(), 4);
        assert_ne!(state.installed, []);
    }

    #[test]
    fn a_flatpak_that_does_not_answer_is_not_waited_for() {
        let fake = crate::testing::fake::Fake::new();
        let mut flatpak = fake.flatpak();
        fake.hang("mask");
        let before = std::time::Instant::now();
        flatpak.limit = Duration::from_millis(200);
        let error = flatpak.ask(&["mask", "--user"]).expect_err("it hangs");
        flatpak.limit = HERE;
        assert!(before.elapsed() < Duration::from_secs(20));
        assert!(format!("{error:#}").contains("no answer in time"));
        assert!(flatpak.ask(&["--version"]).is_ok());
    }

    #[test]
    fn an_old_flatpak_or_none_is_told_apart() {
        let fake = crate::testing::fake::Fake::new();
        fake.answer("--version", "Flatpak 1.10.8", 0);
        assert_eq!(fake.found(), Found::TooOld("1.10.8".to_string()));
        let none = Path::new("/nonexistent/flatpak");
        assert_eq!(Flatpak::look(none.into(), none.into()), Found::Absent);
    }

    #[test]
    fn a_flatpak_that_fails_is_not_a_missing_one() {
        let fake = crate::testing::fake::Fake::new();
        fake.answer("--version", "error: Out of memory", 1);
        assert_eq!(fake.found(), Found::Failing("Out of memory".to_string()));
        fake.answer("--version", "", 0);
        assert!(matches!(fake.found(), Found::Failing(_)));

        fake.hang("--version");
        let found = Flatpak::look_within(
            fake.path().join("flatpak"),
            fake.path().join("helper"),
            Duration::from_millis(200)
        );
        let Found::Failing(why) = found else {
            panic!("{found:?}");
        };
        assert!(why.contains("no answer in time"), "{why}");
    }

    #[test]
    fn sources_that_are_not_listed_in_time_are_told_of() {
        let fake = crate::testing::fake::Fake::new();
        let mut flatpak = fake.flatpak();
        fake.hang(r#"{"remotes""#);
        flatpak.limit = Duration::from_millis(200);
        let known = flatpak.known(fake.path());
        assert_eq!(known.state.remotes, []);
        let why = known.state.unread.first().expect("a reason");
        assert!(why.contains("no answer in time"), "{why}");
    }
}
