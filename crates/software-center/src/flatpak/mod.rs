//! Applications from Flatpak's remotes, such as Flathub, next to Zoi's
//! packages.
//!
//! Everything goes through the `flatpak` command, as Zoi's part does through
//! `zoi`: what it prints for programs is read, and what the user chose is
//! done with it. Flatpak asks for a password itself where it needs one, so
//! nothing here runs as root. Where there is no Flatpak, there is nothing of
//! this in the window.

pub mod addons;
pub mod change;
pub mod index;
pub mod known;
pub mod leftovers;
pub mod links;
pub mod permissions;
pub mod repo;
pub mod same;
pub mod terms;
pub mod updates;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use zoi_core::types::Scope;

pub use self::change::Change;
pub use self::index::Offering;
pub use self::known::{Known, Offer, OnDisk};
pub use self::terms::{Coming, Order, Terms};
pub use self::updates::{Newer, Outdated};
use crate::process::{flatpak_error, in_english, output_within};

/// The oldest Flatpak that can be used.
pub const OLDEST: (u32, u32) = (1, 12);

/// How long Flatpak may take to read what is on this computer.
const HERE: Duration = Duration::from_secs(30);

/// How long it may take to ask a remote something.
const THERE: Duration = Duration::from_mins(2);

/// Where Flatpak's further installations for everyone are set up.
const INSTALLATIONS: &str = "/etc/flatpak/installations.d";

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
    pub oci: bool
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
    /// The start of its build's checksum.
    pub commit: String,
    /// About how many bytes it takes.
    pub size: u64,
    /// The runtime an application needs.
    pub runtime: Option<Ref>,
    /// Set when nobody looks after it any more.
    pub end_of_life: Option<EndOfLife>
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
    /// version; this is why.
    Failing(String),
    /// It is older than [`OLDEST`]; this is its version.
    TooOld(String),
    /// It is there.
    Ready(Flatpak)
}

impl Found {
    /// It, when it can be used.
    #[must_use]
    pub fn ready(&self) -> Option<&Flatpak> {
        match self {
            Self::Ready(flatpak) => Some(flatpak),
            Self::Absent | Self::Failing(_) | Self::TooOld(_) => None
        }
    }
}

/// The `flatpak` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flatpak {
    /// The program.
    program: PathBuf,
    /// The installations and where each is, the user's first.
    installations: Vec<(Installation, PathBuf)>,
    /// How long it may take to read what is on this computer.
    limit: Duration
}

/// The program `flatpak` on `PATH`.
fn program() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("flatpak"))
        .find(|path| path.is_file())
}

/// Looks for Flatpak, which only Linux has.
#[must_use]
pub fn find() -> Found {
    if !cfg!(target_os = "linux") {
        return Found::Absent;
    }
    let Some(program) = program() else {
        return Found::Absent;
    };
    let own = std::env::var_os("FLATPAK_USER_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::data_dir().map(|dir| dir.join("flatpak")));
    Flatpak::look(program, own, Path::new(INSTALLATIONS))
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

/// The installations that the file `text` sets up, with where each is.
fn set_up_in(text: &str) -> Vec<(Installation, PathBuf)> {
    let mut found = Vec::new();
    let mut name = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            name = line
                .strip_prefix("[Installation \"")
                .and_then(|rest| rest.strip_suffix("\"]"))
                .filter(|name| is_name(name));
        } else if let Some((key, path)) = line.split_once('=')
            && key.trim() == "Path"
            && let Some(name) = name
        {
            found.push((
                Installation::Named(name.to_string()),
                PathBuf::from(path.trim())
            ));
        }
    }
    found
}

/// The installations set up by the files in `dir`.
fn further(dir: &Path) -> Vec<(Installation, PathBuf)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "conf"))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|text| set_up_in(&text))
        .collect()
}

impl Flatpak {
    /// The Flatpak that `program` is, if it can be used. `own` is where the
    /// user's applications are, and the files in `more` set up further
    /// installations.
    #[must_use]
    pub fn look(program: PathBuf, own: Option<PathBuf>, more: &Path) -> Found {
        Self::look_within(program, own, more, HERE)
    }

    /// [`Self::look`], where each answer may take `limit`.
    fn look_within(
        program: PathBuf,
        own: Option<PathBuf>,
        more: &Path,
        limit: Duration
    ) -> Found {
        let mut flatpak = Self {
            program,
            installations: own
                .into_iter()
                .map(|dir| (Installation::User, dir))
                .collect(),
            limit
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
        // The paths of those for everyone, without their names.
        let paths = flatpak.ask(&["--installations"]).unwrap_or_default();
        let named = further(more);
        let system = paths
            .lines()
            .map(PathBuf::from)
            .find(|path| !named.iter().any(|(_, dir)| dir == path))
            .unwrap_or_else(|| PathBuf::from("/var/lib/flatpak"));
        flatpak.installations.push((Installation::System, system));
        flatpak.installations.extend(named);
        Found::Ready(flatpak)
    }

    /// One for the tests of the window, which never runs `program`.
    #[must_use]
    pub(crate) fn made_up(program: PathBuf) -> Self {
        Self {
            program,
            installations: vec![
                (Installation::User, PathBuf::new()),
                (Installation::System, PathBuf::new()),
            ],
            limit: HERE
        }
    }

    /// The program.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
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

    /// What Flatpak prints for `args`, a command that only reads what is on
    /// this computer.
    ///
    /// # Errors
    ///
    /// Returns why it could not be told, in Flatpak's words when it has any.
    pub fn ask(&self, args: &[&str]) -> Result<String> {
        self.ask_within(args, self.limit)
    }

    /// [`Self::ask`] for a command that may need the network, which can take
    /// `limit`.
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
            for app in [true, false] {
                match self.installed(installation, app) {
                    Ok(installed) => state.installed.extend(installed),
                    Err(e) => state.unread.push(format!("{e:#}"))
                }
            }
            match self.ask(&["mask", &installation.option()]) {
                Ok(printed) => state.masked.extend(
                    printed
                        .lines()
                        .filter_map(|line| line.strip_prefix("  "))
                        .map(|mask| (installation.clone(), mask.to_string()))
                ),
                Err(e) => state.unread.push(format!("{e:#}"))
            }
        }
        state
    }

    /// The remotes of `installation`.
    fn remotes(&self, installation: &Installation) -> Result<Vec<Remote>> {
        let printed = self.ask(&[
            "remotes",
            &installation.option(),
            "--show-disabled",
            // The title is last: only there can anything be in it.
            "--columns=name,url,options,title"
        ])?;
        Ok(printed
            .lines()
            .filter_map(|line| read_remote(line, installation))
            .collect())
    }

    /// The applications in `installation`, or the runtimes and add-ons.
    fn installed(
        &self,
        installation: &Installation,
        app: bool
    ) -> Result<Vec<Installed>> {
        let printed = self.ask(&[
            "list",
            &installation.option(),
            if app { "--app" } else { "--runtime" },
            "--all",
            // Not the names and versions: the applications choose those, and
            // one with a line break would look like another row.
            "--columns=ref,origin,active,size,runtime,options"
        ])?;
        Ok(printed
            .lines()
            .filter_map(|line| read_installed(line, installation, app))
            .collect())
    }
}

/// Reads a line of `flatpak remotes`. An empty title is left out.
fn read_remote(line: &str, installation: &Installation) -> Option<Remote> {
    let mut cells = line.splitn(4, '\t');
    let name = cells.next().filter(|name| is_name(name))?;
    let url = cells.next()?;
    let options: Vec<&str> = cells.next()?.split(',').collect();
    let title = crate::process::plain(cells.next().unwrap_or_default());
    let oci = options.contains(&"oci");
    let mut remote = Remote {
        name: name.to_string(),
        title: if matches!(title.as_str(), "" | "-") {
            name.to_string()
        } else {
            title
        },
        url: Some(url)
            .filter(|u| *u != "-")
            .unwrap_or_default()
            .to_string(),
        installation: installation.clone(),
        enabled: !options.contains(&"disabled"),
        hidden: options.contains(&"no-enumerate"),
        // Flatpak does not check signatures of container images.
        signed: !oci && !options.contains(&"no-gpg-verify"),
        oci
    };
    // It can be set up elsewhere, and change its title later.
    remote.title =
        repo::shown_title(&remote.title, &remote.url, remote.is_flathub());
    Some(remote)
}

/// Reads a line of `flatpak list`, which has no kind in front of the ref.
/// Flatpak leaves out empty cells at the end of a line.
fn read_installed(
    line: &str,
    installation: &Installation,
    app: bool
) -> Option<Installed> {
    let mut cells = line.splitn(6, '\t');
    let kind = if app { "app" } else { "runtime" };
    let reference = Ref::parse(&format!("{kind}/{}", cells.next()?))?;
    let origin = cells.next()?.to_string();
    let commit = cells.next()?.to_string();
    let size = bytes(cells.next()?).unwrap_or_default();
    let runtime = cells.next().unwrap_or_default();
    let runtime = Ref::parse(&format!("runtime/{runtime}"));
    Some(Installed {
        reference,
        installation: installation.clone(),
        origin,
        commit,
        size,
        runtime,
        end_of_life: end_of_life(cells.next().unwrap_or_default())
    })
}

/// What the options of a row say about its end of life, if anything:
/// `current,eol=No longer maintained,eol-rebase=app/...`.
#[must_use]
pub fn end_of_life(options: &str) -> Option<EndOfLife> {
    let (options, successor) = match options.rsplit_once("eol-rebase=") {
        Some((before, successor)) => (before, Ref::parse(successor.trim())),
        None => (options, None)
    };
    let reason = options
        .strip_prefix("eol=")
        .or_else(|| options.split_once(",eol=").map(|(_, reason)| reason))
        .map(|reason| crate::process::plain(reason.trim_end_matches(',')));
    (reason.is_some() || successor.is_some()).then(|| EndOfLife {
        reason: reason.unwrap_or_default(),
        successor
    })
}

/// The bytes in a size for people (`102.6 MB`), which is rounded.
#[must_use]
pub fn bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let end = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (number, unit) = text.split_at_checked(end)?;
    let unit: u64 = match unit.trim() {
        "byte" | "bytes" => 1,
        "kB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        _ => return None
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    let whole = whole.parse::<u64>().ok()?.checked_mul(unit)?;
    if part.is_empty() {
        return Some(whole);
    }
    let digits = u32::try_from(part.len()).ok()?;
    let part = part.parse::<u64>().ok()?.checked_mul(unit)?;
    whole.checked_add(part / 10_u64.checked_pow(digits)?)
}

#[cfg(test)]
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
    fn sizes_are_read_as_flatpak_rounds_them() {
        for (text, size) in [
            ("102.6\u{a0}MB", Some(102_600_000)),
            ("1.1 GB", Some(1_100_000_000)),
            ("12\u{a0}bytes", Some(12)),
            ("0 bytes", Some(0)),
            ("8.2 kB", Some(8_200)),
            ("large", None),
            ("", None),
            ("5", None),
            ("99999999999999999999 TB", None)
        ] {
            assert_eq!(bytes(text), size, "{text}");
        }
    }

    #[test]
    fn the_end_of_life_is_told_with_its_reason() {
        let renamed = end_of_life(
            "current,eol=It was renamed, for \
             good.,eol-rebase=app/org.gnome.Manuals/x86_64/stable"
        )
        .expect("it ended");
        assert_eq!(renamed.reason, "It was renamed, for good.");
        assert_eq!(
            renamed.successor.map(|s| s.id).as_deref(),
            Some("org.gnome.Manuals")
        );
        let ended = end_of_life("eol=Archived").expect("it ended");
        assert_eq!(ended.reason, "Archived");
        assert_eq!(ended.successor, None);
        assert_eq!(end_of_life("current,partial (/de)"), None);
        assert_eq!(end_of_life(""), None);
    }

    #[test]
    fn further_installations_are_known_by_their_files() {
        let dir = tempfile::tempdir().expect("a directory");
        std::fs::write(
            dir.path().join("games.conf"),
            "[Installation \
             \"games\"]\nPath=/srv/games\nDisplayName=Games\n\n[Installation \
             \"--bad\"]\nPath=/srv/bad\n"
        )
        .expect("a file");
        std::fs::write(dir.path().join("notes.txt"), "Path=/x")
            .expect("a file");
        let found = further(dir.path());
        assert_eq!(
            found,
            [(
                Installation::Named("games".to_string()),
                PathBuf::from("/srv/games")
            )]
        );
        let (games, _) = found.first().expect("games");
        assert_eq!(games.option(), "--installation=games");
        assert_eq!(games.scope(), Scope::System);
        assert_eq!(further(&dir.path().join("none")), []);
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
        let title = |url: &str, options: &str, title: &str| {
            let line = ["flathub", url, options, title].join("\t");
            let remote = read_remote(line.trim_end(), &Installation::User);
            remote.expect("a remote").title
        };
        let flathub = "https://dl.flathub.org/repo/";
        assert_eq!(title(flathub, "user", "Flathub"), "Flathub");
        let other = "https://apps.example.org/repo/";
        assert_eq!(title(other, "user", "Flathub"), "apps.example.org");
        // Without a title it would be shown by its name.
        assert_eq!(title(other, "user", ""), "apps.example.org");
        assert_eq!(title(other, "user", "Radio"), "Radio");
    }

    #[cfg(unix)]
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
        assert_eq!(gimp.commit, "01eacaf5a764");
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

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_read_does_not_hide_the_rest() {
        let fake = crate::testing::fake::Fake::new();
        fake.answer("list --user", "error: The repository is broken", 1);
        let state = fake.flatpak().read();
        assert_eq!(
            state.unread,
            ["The repository is broken", "The repository is broken"]
        );
        assert_eq!(state.remotes.len(), 4);
        assert_ne!(state.installed, []);
    }

    #[cfg(unix)]
    #[test]
    fn a_flatpak_that_does_not_answer_is_not_waited_for() {
        let fake = crate::testing::fake::Fake::new();
        let flatpak = fake.flatpak();
        fake.hang("remote-ls");
        let before = std::time::Instant::now();
        let error = flatpak
            .ask_within(&["remote-ls", "flathub"], Duration::from_millis(200))
            .expect_err("it hangs");
        assert!(before.elapsed() < Duration::from_secs(20));
        assert!(format!("{error:#}").contains("no answer in time"));
        assert!(flatpak.ask(&["--version"]).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn an_old_flatpak_or_none_is_told_apart() {
        let fake = crate::testing::fake::Fake::new();
        fake.answer("--version", "Flatpak 1.10.8", 0);
        assert_eq!(fake.found(), Found::TooOld("1.10.8".to_string()));
        let none = Path::new("/nonexistent/flatpak");
        assert_eq!(Flatpak::look(none.into(), None, none), Found::Absent);
    }

    #[cfg(unix)]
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
            None,
            fake.path(),
            Duration::from_millis(200)
        );
        let Found::Failing(why) = found else {
            panic!("{found:?}");
        };
        assert!(why.contains("no answer in time"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn sources_that_are_not_listed_in_time_are_told_of() {
        let fake = crate::testing::fake::Fake::new();
        let mut flatpak = fake.flatpak();
        fake.hang("remotes");
        flatpak.limit = Duration::from_millis(200);
        let known = flatpak.known(fake.path());
        assert_eq!(known.state.remotes, []);
        let why = known.state.unread.first().expect("a reason");
        assert!(why.contains("no answer in time"), "{why}");
    }
}
