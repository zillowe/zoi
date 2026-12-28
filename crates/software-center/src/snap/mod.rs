//! Snaps, the applications in Canonical's Snap Store, next to Zoi's packages
//! and Flatpak's applications.
//!
//! snapd, a service of the system, knows and does everything about them. It
//! is asked over its socket (see [`client`]), so nothing here runs its
//! command. The store has no list that could be kept here: what is searched
//! for is sent to it. Where there is no snapd, nothing of this is in the
//! window but a page that tells how to get it.

pub mod answers;
pub mod care;
pub mod change;
pub mod client;
pub mod file;
pub mod rights;
pub mod sandbox;
pub mod saved;
pub mod services;
pub mod times;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

pub use self::answers::{
    Before, Channel, Confinement, Here, Publisher, Snap, Standing, is_name
};
pub use self::care::Care;
pub use self::change::{Newer, Order};
pub use self::client::Trouble;
pub use self::file::Packed;
pub use self::rights::{Link, Right};
pub use self::sandbox::Sandbox;
pub use self::saved::Saved;
pub use self::services::{Does, Service};
pub use self::times::{Often, Times};
use crate::launch::is_ready;
use crate::model::{Kind, Launch, Software};
use crate::same::{Names, pairs};

/// Whether there can be snaps on this system.
pub const SUPPORTED: bool = cfg!(target_os = "linux");

/// What an entry that only the Snap Store has starts its source with.
pub const PREFIX: &str = "snap:";

/// What snapd calls itself where its settings are.
pub const SYSTEM: &str = "system";

/// The oldest snapd that can be used: it was the first to tell the
/// categories.
pub const OLDEST: (u32, u32) = (2, 60);

/// How long snapd may take to say what it knows itself: it may have to start
/// first.
const SOON: Duration = Duration::from_secs(10);

/// How long it may take to ask the store: it tries for 38 seconds.
const LATER: Duration = Duration::from_secs(45);

/// How long it may take until a change begins: the password is typed first,
/// and the store is asked.
const TYPING: Duration = Duration::from_secs(600);

/// How often it is asked how far a change is.
const PAUSE: Duration = Duration::from_millis(400);

/// How long snapd may be silent during a change. It starts anew when it
/// updates itself, or installs itself as a snap.
const SILENCE: Duration = Duration::from_secs(120);

/// How many characters of what is searched for the store is sent.
const LONGEST: usize = 100;

/// Where snapd is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Its socket.
    pub socket: PathBuf,
    /// Where its program can be.
    pub programs: Vec<PathBuf>,
    /// The directory that changes with every snap that comes or goes.
    pub changes: PathBuf,
    /// The newest rules for the sandbox that `AppArmor` brings.
    pub rules: PathBuf,
    /// The program that looks into the file of a snap.
    pub unpacker: PathBuf,
    /// How long it may take for what it knows itself.
    pub soon: Duration,
    /// How long it may take to ask the store.
    pub later: Duration,
    /// How long it may take until a change begins.
    pub typing: Duration,
    /// How long it is not asked how far a change is.
    pub pause: Duration,
    /// How long it may be silent during a change.
    pub silence: Duration
}

impl Default for Place {
    fn default() -> Self {
        Self {
            socket: PathBuf::from("/run/snapd.socket"),
            programs: ["/usr/lib/snapd/snapd", "/usr/libexec/snapd/snapd"]
                .map(PathBuf::from)
                .to_vec(),
            changes: PathBuf::from("/var/lib/snapd/sequence"),
            rules: PathBuf::from("/etc/apparmor.d/abi/5.0"),
            unpacker: PathBuf::from("unsquashfs"),
            soon: SOON,
            later: LATER,
            typing: TYPING,
            pause: PAUSE,
            silence: SILENCE
        }
    }
}

/// What tells that snaps or snapd came, changed or went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mark {
    /// Whether the socket is there.
    socket: bool,
    /// When a snap last came or went.
    changed: Option<SystemTime>
}

/// snapd, when it can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    /// Its version.
    pub version: String,
    /// What the sandbox is worth here.
    pub sandbox: Sandbox,
    /// When it updates the snaps.
    pub times: Times
}

/// Whether there is a snapd.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Found {
    /// It is not installed.
    #[default]
    Absent,
    /// It is installed, but its service is turned off.
    Off,
    /// It cannot be used now, and why.
    Failing(String),
    /// It is this version, which is too old.
    TooOld(String),
    /// It is still setting itself up.
    Starting,
    /// It can be used.
    Ready(System)
}

impl Found {
    /// It, when it can be used.
    #[must_use]
    pub fn ready(&self) -> Option<&System> {
        match self {
            Self::Ready(system) => Some(system),
            _ => None
        }
    }
}

/// What is known without the store.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Known {
    /// snapd itself.
    pub found: Found,
    /// The snaps that are installed.
    pub snaps: Vec<Snap>,
    /// Why those could not be read, if they could not.
    pub unread: Option<String>,
    /// The copies of the settings and files of snaps, where snapd told them.
    pub saved: Option<Vec<Saved>>,
    /// How things were when this was read.
    pub mark: Mark
}

/// The first two numbers of `version` (`2.63+24.04`).
fn numbers(version: &str) -> Option<(u32, u32)> {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .map(str::parse::<u32>);
    Some((parts.next()?.ok()?, parts.next()?.ok()?))
}

impl Place {
    /// How things are now. This does not wake snapd.
    #[must_use]
    pub fn mark(&self) -> Mark {
        Mark {
            socket: self.socket.exists(),
            changed: fs::metadata(&self.changes)
                .and_then(|data| data.modified())
                .ok()
        }
    }

    /// Looks for snapd, and for the snaps that are installed.
    #[must_use]
    pub fn read(&self) -> Known {
        // First, so that what changes meanwhile is read again.
        let mark = self.mark();
        let of = |found| Known {
            found,
            mark,
            ..Known::default()
        };
        if !SUPPORTED {
            return of(Found::Absent);
        }
        if !mark.socket {
            let is_here = self.programs.iter().any(|path| path.is_file());
            return of(if is_here { Found::Off } else { Found::Absent });
        }
        let (system, mounts) = match self.look() {
            Ok(found) => found,
            Err(found) => return of(found)
        };
        let snaps = client::get(&self.socket, "/v2/snaps", &[], self.soon)
            .and_then(|told| {
                answers::snaps(told, Some(&mounts))
                    .map_err(|_| Trouble::Nonsense)
            });
        let (snaps, unread) = match snaps {
            Ok(mut snaps) => {
                // Looked up here, once: it reads files, which drawing must
                // not.
                for here in snaps.iter_mut().filter_map(|s| s.here.as_mut()) {
                    here.launch = here.launch.take().filter(is_ready);
                }
                (snaps, None)
            }
            Err(why) => (Vec::new(), Some(why.to_string()))
        };
        let saved = client::get(&self.socket, "/v2/snapshots", &[], self.soon)
            .ok()
            .and_then(|told| saved::saved(told).ok());
        Known {
            found: Found::Ready(system),
            snaps,
            unread,
            saved,
            mark
        }
    }

    /// Asks snapd about itself: what it is, and where the snaps' files are.
    fn look(&self) -> Result<(System, PathBuf), Found> {
        let ask = |path: &str, query: &[(&str, &str)]| {
            client::get(&self.socket, path, query, self.soon).map_err(|why| {
                match why {
                    Trouble::Off => Found::Off,
                    why => Found::Failing(why.to_string())
                }
            })
        };
        let nonsense = |_| Found::Failing(Trouble::Nonsense.to_string());
        let about = ask("/v2/system-info", &[])?;
        let about: answers::About =
            serde_json::from_value(about).map_err(nonsense)?;
        let version: String = crate::process::plain(&about.version)
            .chars()
            .take(40)
            .collect();
        // One without numbers was built by somebody who knows what they do.
        if numbers(&version).is_some_and(|found| found < OLDEST) {
            return Err(Found::TooOld(version));
        }
        let doing = ask("/v2/changes", &[("select", "in-progress")])?;
        if answers::is_starting(doing).map_err(nonsense)? {
            return Err(Found::Starting);
        }
        let mounts = about
            .locations
            .and_then(|places| places.snap_mount_dir)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/snap"));
        let sandbox = Sandbox::of(
            &about.confinement,
            &about.sandbox_features.unwrap_or_default(),
            self.rules.is_file()
        );
        let times = about.refresh.as_ref().map(Times::of).unwrap_or_default();
        let system = System {
            version,
            sandbox,
            times
        };
        Ok((system, mounts))
    }

    /// Asks the store.
    fn find(&self, query: (&str, &str)) -> Result<Vec<Snap>, Trouble> {
        let told = client::get(&self.socket, "/v2/find", &[query], self.later)?;
        answers::snaps(told, None).map_err(|_| Trouble::Nonsense)
    }

    /// The snaps the store finds for `words`, which [`query`] made, the best
    /// first.
    ///
    /// # Errors
    ///
    /// Returns why the store could not be asked.
    pub fn search(&self, words: &str) -> Result<Vec<Snap>, Trouble> {
        match self.find(("q", words)) {
            // Nothing has such a name either.
            Err(Trouble::NotFound) => Ok(Vec::new()),
            found => found
        }
    }

    /// All the store says of the snap `name`.
    ///
    /// # Errors
    ///
    /// Returns why the store could not be asked, or that it does not have it.
    pub fn one(&self, name: &str) -> Result<Snap, Trouble> {
        if !is_name(name) {
            return Err(Trouble::NotFound);
        }
        self.find(("name", name))?
            .into_iter()
            .find(|snap| snap.name == name)
            .ok_or(Trouble::NotFound)
    }
}

/// What the store is asked for when `typed` is searched for: without what
/// snapd refuses. `None` when too little is left.
#[must_use]
pub fn query(typed: &str) -> Option<String> {
    /// The characters it refuses.
    const REFUSED: &str = "+=&|><!(){}[]^\"~*?:\\/";
    let words = typed
        .split(|c: char| {
            c.is_whitespace() || c.is_control() || REFUSED.contains(c)
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let words: String = words.chars().take(LONGEST).collect();
    let words = words.trim_end();
    (words.chars().count() >= 2).then(|| words.to_string())
}

/// The snap's name in the source of an entry, if it is one of a snap.
#[must_use]
pub fn name_in(source: &str) -> Option<&str> {
    source.strip_prefix(PREFIX).filter(|name| is_name(name))
}

/// The source of the snap `name`.
#[must_use]
pub fn source_of(name: &str) -> String {
    format!("{PREFIX}{name}")
}

/// The entry of a snap that is nothing else here.
#[must_use]
pub fn entry(snap: Snap) -> Software {
    Software {
        source: source_of(&snap.name),
        name: snap.name.clone(),
        title: snap.title.clone(),
        summary: snap.summary.clone(),
        description: snap.description.clone(),
        apps: Vec::new(),
        parts: Vec::new(),
        icon: snap.icon.clone(),
        screenshots: snap.screenshots.clone(),
        categories: snap.categories.clone(),
        kind: if snap.graphical {
            Kind::App
        } else {
            Kind::Tool
        },
        version: snap.version.clone(),
        license: snap.license.clone(),
        website: snap.website.clone(),
        code: snap.code.clone(),
        author: snap.publisher.as_ref().map(|one| one.name.clone()),
        registry: String::new(),
        repo: String::new(),
        scopes: Vec::new(),
        download_size: snap.download,
        installed_size: snap.size,
        tags: Vec::new(),
        translated: Vec::new(),
        app_id: only_id(&snap).map(ToString::to_string),
        provides: Vec::new(),
        launch: None,
        installed: Vec::new(),
        orphan: false,
        flatpaks: Vec::new(),
        copies: Vec::new(),
        snap: Some(Box::new(snap))
    }
}

/// The ID of the one application in `snap`. One with several is a set of
/// them, which is not the same as any one of those.
fn only_id(snap: &Snap) -> Option<&str> {
    match snap.ids.as_slice() {
        [id] => Some(id),
        _ => None
    }
}

/// The places in `software` that are the same as one of `snaps`, by the
/// place of that. What has a snap already has no second one.
#[must_use]
pub(crate) fn matches(
    software: &[Software],
    snaps: &[Snap]
) -> HashMap<usize, usize> {
    let names: Vec<Names<'_>> = snaps
        .iter()
        .map(|snap| Names {
            id: only_id(snap),
            provides: &[]
        })
        .collect();
    let mut found = pairs(software, &names);
    found.retain(|_, place| {
        software.get(*place).is_some_and(|one| one.snap.is_none())
    });
    found
}

/// `software` with the installed `snaps`: applications of both are one
/// entry, which keeps its own words and pictures. A publisher chooses the
/// IDs in a snap as they like, so it must not change what others look like.
#[must_use]
pub fn merge(mut software: Vec<Software>, snaps: &[Snap]) -> Vec<Software> {
    let found = matches(&software, snaps);
    for (index, snap) in snaps.iter().enumerate() {
        match found.get(&index).and_then(|at| software.get_mut(*at)) {
            Some(one) => one.snap = Some(Box::new(snap.clone())),
            None => software.push(entry(snap.clone()))
        }
    }
    software
}

impl Snap {
    /// Whether it is installed.
    #[must_use]
    pub fn is_here(&self) -> bool {
        self.here.is_some()
    }

    /// Whether the version on offer is a finished one: others have to be
    /// asked for in a terminal.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.channel
            .as_ref()
            .is_none_or(|name| name.split('/').any(|part| part == "stable"))
    }

    /// Whether it is installed and held at its version.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.here.as_ref().is_some_and(|here| here.held)
    }

    /// What starts it, when it is installed and has something to start.
    #[must_use]
    pub fn launch(&self) -> Option<&Launch> {
        self.here.as_ref()?.launch.as_ref()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
