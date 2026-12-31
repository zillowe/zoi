//! What the Software Center shows: software, updates and past changes, and
//! what can be done with them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use crate::firmware;
use crate::flatpak::{Installation, Offer, OnDisk, Order, Ref, same};
use crate::form::Target;
use crate::snap::{self, Snap};

/// Where a picture is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Picture {
    /// A file on this computer.
    File(PathBuf),
    /// An `https://` URL, fetched once and kept.
    Url(String)
}

/// A screenshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shot {
    /// The picture.
    pub picture: Picture,
    /// What it shows, or nothing.
    pub caption: String,
    /// Its width and height, or those of a smaller copy, where that is known
    /// before it is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>
}

/// Which of them software is from. Where several have it, or it fits a search
/// as well, the first one goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// Zoi's registries.
    Zoi,
    /// Flatpak's remotes.
    Flatpak,
    /// Canonical's Snap Store.
    Snap
}

impl Origin {
    /// Whose the entry with this source is.
    #[must_use]
    pub fn of(source: &str) -> Self {
        if source.starts_with(same::PREFIX) {
            Self::Flatpak
        } else if source.starts_with(snap::PREFIX) {
            Self::Snap
        } else {
            Self::Zoi
        }
    }
}

/// What sort of software something is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// It has a window.
    App,
    /// It is used in a terminal.
    Tool,
    /// It is there for other software.
    Library
}

/// What software is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Drawing, photos, 3D.
    Create,
    /// Music and video.
    Media,
    /// Programming.
    Develop,
    /// Browsers, mail, chat.
    Internet,
    /// Documents and calculation.
    Office,
    /// Games.
    Games,
    /// Learning and science.
    Education,
    /// Looking after the computer.
    System,
    /// Small helpers.
    Utilities
}

impl Category {
    /// Every category, in the order they are shown.
    pub const ALL: [Self; 9] = [
        Self::Create,
        Self::Media,
        Self::Develop,
        Self::Internet,
        Self::Office,
        Self::System,
        Self::Games,
        Self::Education,
        Self::Utilities
    ];

    /// The name a recipe's `categories` uses.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Media => "media",
            Self::Develop => "develop",
            Self::Internet => "internet",
            Self::Office => "office",
            Self::Games => "games",
            Self::Education => "education",
            Self::System => "system",
            Self::Utilities => "utilities"
        }
    }

    /// The name people see.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Create => "Create",
            Self::Media => "Media",
            Self::Develop => "Develop",
            Self::Internet => "Internet",
            Self::Office => "Office",
            Self::Games => "Games",
            Self::Education => "Education",
            Self::System => "System",
            Self::Utilities => "Utilities"
        }
    }

    /// The category a recipe names `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }

    /// The category an `AppStream` (desktop entry) category belongs to.
    #[must_use]
    pub fn from_appstream(name: &str) -> Option<Self> {
        Some(match name {
            "Graphics" => Self::Create,
            "AudioVideo" | "Audio" | "Video" => Self::Media,
            "Development" => Self::Develop,
            "Network" => Self::Internet,
            "Office" => Self::Office,
            "Game" => Self::Games,
            "Education" | "Science" => Self::Education,
            "System" | "Settings" => Self::System,
            "Utility" => Self::Utilities,
            _ => return None
        })
    }
}

/// What an application is started by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Its desktop entry (`org.kde.okular.desktop`), on Linux.
    Entry(String),
    /// Its bundle (`/Applications/Krita.app`), on macOS.
    Bundle(PathBuf),
    /// Its program, found on `PATH`.
    Program(String),
    /// Flatpak, on Linux.
    Flatpak {
        /// The `flatpak` command.
        program: PathBuf,
        /// Where it is installed.
        installation: Installation,
        /// What it is.
        reference: Ref
    }
}

/// How something is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The installed version.
    pub version: String,
    /// Where it is installed.
    pub scope: Scope,
    /// Asked for, not only needed by something else.
    pub direct: bool
}

/// A piece of software.
#[derive(Debug, Clone)]
pub struct Software {
    /// What Zoi installs it by: `#registry@repo/name`, with `:sub` for a
    /// sub-package.
    pub source: String,
    /// The package's name.
    pub name: String,
    /// The name people see.
    pub title: String,
    /// One line about it.
    pub summary: String,
    /// All about it, as Markdown.
    pub description: String,
    /// The names of the applications in it, when it has several.
    pub apps: Vec<String>,
    /// The parts of a split package that installing it by its name brings,
    /// each of which stands for it too (`main` of `#zoidberg@core/zoi`).
    pub parts: Vec<String>,
    /// Its icon.
    pub icon: Option<Picture>,
    /// Its screenshots.
    pub screenshots: Vec<Shot>,
    /// What it is for.
    pub categories: Vec<Category>,
    /// What sort of software it is.
    pub kind: Kind,
    /// The version on offer.
    pub version: String,
    /// Its SPDX licence expression.
    pub license: String,
    /// Its website.
    pub website: Option<String>,
    /// Its source code.
    pub code: Option<String>,
    /// Who makes it.
    pub author: Option<String>,
    /// The registry it comes from.
    pub registry: String,
    /// Its repository in the registry.
    pub repo: String,
    /// Where it can be installed.
    pub scopes: Vec<Scope>,
    /// Bytes to download, if known.
    pub download_size: Option<u64>,
    /// Bytes on disk, if known.
    pub installed_size: Option<u64>,
    /// Words to find it by.
    pub tags: Vec<String>,
    /// What to start it by, when it is an application.
    pub launch: Option<Launch>,
    /// The installed copies: one for the system, one for the user, or both.
    pub installed: Vec<Installed>,
    /// Whether none of the sources in use offers it: it is only listed
    /// because it is installed.
    pub orphan: bool,
    /// Its names and the words to find it by in other languages.
    pub translated: Vec<String>,
    /// The ID applications have everywhere (`org.gimp.GIMP`).
    pub app_id: Option<String>,
    /// The other IDs it goes by.
    pub provides: Vec<String>,
    /// Who offers it as a Flatpak, the best first. Nothing Zoi does is about
    /// these.
    pub flatpaks: Vec<Offer>,
    /// The copies Flatpak installed, which are not among `installed`.
    pub copies: Vec<OnDisk>,
    /// The snap of it that is installed, or that the store has of an entry
    /// that is nothing but a snap.
    pub snap: Option<Box<Snap>>
}

impl Software {
    /// Whether it can be installed in `scope`.
    #[must_use]
    pub fn allows(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// The scopes to offer, the user's own first: it needs no password.
    #[must_use]
    pub fn offered_scopes(&self) -> Vec<Scope> {
        [Scope::User, Scope::System]
            .into_iter()
            .filter(|s| self.allows(*s))
            .collect()
    }

    /// Whether it is installed at all.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        !self.installed.is_empty()
    }

    /// Whose entry it is: the first of those that have it.
    #[must_use]
    pub fn origin(&self) -> Origin {
        Origin::of(&self.source)
    }

    /// Whether Zoi has it, so that Zoi can be asked about it.
    #[must_use]
    pub fn is_from_zoi(&self) -> bool {
        self.origin() == Origin::Zoi
    }

    /// Whether only Flatpak has it, not Zoi.
    #[must_use]
    pub fn is_flatpak(&self) -> bool {
        self.origin() == Origin::Flatpak
    }

    /// Whether only the Snap Store has it.
    #[must_use]
    pub fn is_snap(&self) -> bool {
        self.origin() == Origin::Snap
    }

    /// The IDs Flatpak knows it by: each source can spell it with other
    /// capitals. The best offer's comes first.
    pub fn flatpak_ids(&self) -> impl Iterator<Item = &str> {
        self.flatpaks
            .iter()
            .map(|offer| &offer.reference)
            .chain(self.copies.iter().map(|copy| &copy.installed.reference))
            .map(|reference| reference.id.as_str())
    }

    /// The IDs it has, wherever it is from.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.app_id.as_deref().into_iter().chain(self.flatpak_ids())
    }

    /// The snap of it that is installed.
    #[must_use]
    pub fn snap_here(&self) -> Option<&Snap> {
        self.snap.as_deref().filter(|snap| snap.is_here())
    }

    /// What Flatpak offers of it where it is not installed yet.
    pub fn free_offers(&self) -> impl Iterator<Item = &Offer> {
        self.flatpaks.iter().filter(|offer| {
            !self.copies.iter().any(|copy| {
                copy.installed.reference == offer.reference
                    && copy.installed.installation == offer.installation
            })
        })
    }

    /// Whether `reference` is this, as Flatpak offers or has it.
    #[must_use]
    pub fn is_ref(&self, reference: &Ref) -> bool {
        self.flatpaks.iter().any(|one| one.reference == *reference)
            || self
                .copies
                .iter()
                .any(|one| one.installed.reference == *reference)
    }

    /// Whether it is installed, by whichever of them.
    #[must_use]
    pub fn is_here(&self) -> bool {
        self.is_installed()
            || !self.copies.is_empty()
            || self.snap_here().is_some()
    }

    /// Whether it is, or can be, installed in `scope`, by whichever of them.
    /// Snaps are always there for everyone.
    #[must_use]
    pub fn goes_to(&self, scope: Scope) -> bool {
        if self.is_here() {
            self.installed.iter().any(|copy| copy.scope == scope)
                || self
                    .copies
                    .iter()
                    .any(|c| c.installed.installation.scope() == scope)
                || (scope == Scope::System && self.snap_here().is_some())
        } else {
            self.allows(scope)
                || self
                    .flatpaks
                    .iter()
                    .any(|offer| offer.installation.scope() == scope)
                || (scope == Scope::System && self.snap.is_some())
        }
    }

    /// What starts it: Zoi's copy, else Flatpak's, else the snap.
    #[must_use]
    pub fn starts(&self) -> Option<&Launch> {
        self.launch
            .as_ref()
            .or_else(|| self.copies.iter().find_map(|c| c.launch.as_ref()))
            .or_else(|| self.snap.as_ref()?.launch())
    }

    /// The package as Zoi's documentation writes it (`main/btop`), or the ID
    /// of what only Flatpak has, or the name of a snap.
    #[must_use]
    pub fn short_source(&self) -> String {
        if !self.is_from_zoi() {
            return self.name.clone();
        }
        let sub = self
            .source
            .rsplit_once('/')
            .and_then(|(_, name)| name.split_once(':'))
            .map_or_else(String::new, |(_, sub)| format!(":{sub}"));
        format!("{}/{}{sub}", self.repo, self.name)
    }
}

/// Something with a newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// What Zoi updates it by.
    pub source: String,
    /// The name people see.
    pub title: String,
    /// The installed version.
    pub from: String,
    /// The new version.
    pub to: String,
    /// Bytes to download.
    pub download_size: u64,
    /// Where it is installed.
    pub scope: Scope,
    /// Whether it fixes known security problems.
    pub security: bool
}

/// An update that does not go with other software now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    /// What is held back.
    pub source: String,
    /// The name people see.
    pub title: String,
    /// The installed version.
    pub from: String,
    /// The new version.
    pub to: String,
    /// What keeps it back, if that is known (`@main/kate needs ...`).
    pub reason: Option<String>,
    /// Where it is installed.
    pub scope: Scope
}

/// A newer Zoi than the one that is here, which is no package of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewZoi {
    /// The version here.
    pub from: String,
    /// The new one.
    pub to: String,
    /// Whether it takes the administrator to put it in place.
    pub scope: Scope
}

/// A change made earlier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The transaction's identifier.
    pub id: String,
    /// When it was made (RFC 3339).
    pub time: String,
    /// What was done ("Installed GIMP").
    pub title: String,
    /// More about it ("With 12 packages it needs").
    pub detail: String,
    /// Where it was made.
    pub scope: Scope,
    /// The snapshot of the system taken before it, by number.
    pub snapshot: Option<u32>,
    /// The packages it changed, in the order it did.
    pub moved: Vec<Moved>,
    /// The builds that undoing it brings back.
    pub returns: Vec<Returning>,
    /// Whether it was interrupted, and how far it was.
    pub unfinished: Option<Unfinished>,
    /// The steps after the packages that failed: the computer may not start
    /// with what it installed.
    pub failed_steps: Vec<String>,
    /// Whether it can be undone here. A change to the system made from the
    /// user's own terminal is in the user's records, where the
    /// administrator does not look: `zoi transaction undo` there undoes it.
    pub undoable: bool
}

/// A change that was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unfinished {
    /// In the middle of its packages.
    Halfway,
    /// All its packages are in place, only the steps after them are missing.
    InPlace
}

/// A build that comes back when a change is undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Returning {
    /// The package (`#zoidberg@core/gcc:libs`).
    pub source: String,
    /// The build (`1.4.5-1`).
    pub build: String,
    /// Where it was installed.
    pub scope: Scope
}

/// A package that a change installed, removed or replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The name people see.
    pub title: String,
    /// The version there was.
    pub old: Option<String>,
    /// The version there is since.
    pub new: Option<String>
}

impl Moved {
    /// What was done.
    #[must_use]
    pub fn done(&self) -> String {
        let title = &self.title;
        match (&self.old, &self.new) {
            (Some(old), Some(new)) => {
                format!("Updated {title} from {old} to {new}")
            }
            (Some(old), None) => format!("Removed {title} {old}"),
            (None, Some(new)) => format!("Installed {title} {new}"),
            (None, None) => title.clone()
        }
    }

    /// What undoing it does.
    #[must_use]
    pub fn undone(&self) -> String {
        let title = &self.title;
        match (&self.old, &self.new) {
            (Some(old), Some(new)) => {
                format!("{title} goes back from {new} to {old}")
            }
            (Some(old), None) => format!("{title} {old} comes back"),
            _ => format!("{title} is removed")
        }
    }
}

/// Something the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Install `source` in `scope`.
    Install {
        /// What to install.
        source: String,
        /// Where to.
        scope: Scope,
        /// Whether `system.lua` or `home.lua` lists it from then on.
        declare: bool
    },
    /// Remove `source` from `scope`.
    Remove {
        /// What to remove.
        source: String,
        /// Where from.
        scope: Scope,
        /// Whether it is taken off `system.lua` or `home.lua` too.
        declare: bool
    },
    /// Install or remove several packages at once.
    Several {
        /// The packages.
        sources: Vec<String>,
        /// Where.
        scope: Scope,
        /// Whether they are removed.
        removes: bool,
        /// Whether `system.lua` or `home.lua` changes too.
        declare: bool
    },
    /// Update `sources`, or everything in `scope`.
    Update {
        /// What to update; everything when there are none.
        sources: Vec<String>,
        /// Where.
        scope: Scope,
        /// Whether the updates are only downloaded, to be installed later.
        download: bool
    },
    /// Undo the transaction `id`.
    Undo {
        /// The transaction.
        id: String,
        /// Where it was made.
        scope: Scope
    },
    /// Go back to snapshot `number` at the next start.
    GoBack {
        /// The snapshot.
        number: u32
    },
    /// Fetch the registries' lists of software again.
    Refresh {
        /// The system's lists, or the user's.
        scope: Scope
    },
    /// Anything else Zoi can do.
    Run(Task),
    /// Something that Flatpak does, not Zoi.
    Flatpak(Order),
    /// Something that snapd does.
    Snap(snap::Order),
    /// Installing newer firmware, which fwupd does.
    Firmware(firmware::Order)
}

impl Action {
    /// Whether it names something that Zoi does not have, which it must not
    /// be asked for.
    #[must_use]
    pub fn names_others(&self) -> bool {
        let is_one = |source: &String| Origin::of(source) != Origin::Zoi;
        match self {
            Self::Install { source, .. } | Self::Remove { source, .. } => {
                is_one(source)
            }
            Self::Several { sources, .. } | Self::Update { sources, .. } => {
                sources.iter().any(is_one)
            }
            Self::Run(task) => task.args.iter().any(is_one),
            Self::Undo { .. }
            | Self::GoBack { .. }
            | Self::Refresh { .. }
            | Self::Firmware(_) => false,
            Self::Flatpak(_) | Self::Snap(_) => true
        }
    }
}

/// How an action is carried out: what the person chose besides it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choices {
    /// Only with what is on this computer already.
    pub offline: bool,
    /// Patterns of the files that may be replaced, whoever they belong to.
    pub replace: Vec<String>,
    /// Whether they read what Zoi warns of, and want to go on.
    pub warned: bool,
    /// The IDs of the known security problems they read of.
    pub accepted: Vec<String>,
    /// The dependencies picked where a package leaves a choice.
    pub choose: Vec<String>,
    /// The optional dependencies wanted.
    pub with: Vec<String>
}

impl Choices {
    /// The options that tell Zoi.
    #[must_use]
    pub fn arguments(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.offline {
            args.push("--offline".to_string());
        }
        for pattern in &self.replace {
            args.extend(["--overwrite".to_string(), pattern.clone()]);
        }
        for id in &self.accepted {
            args.extend(["--accept-advisory".to_string(), id.clone()]);
        }
        for entry in &self.choose {
            args.extend(["--choose".to_string(), entry.clone()]);
        }
        for entry in &self.with {
            args.extend(["--with".to_string(), entry.clone()]);
        }
        args
    }
}

/// What is done with what Zoi prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Nothing: it is there to change something.
    Change,
    /// It is shown.
    Show,
    /// It tells whether files are as they were installed.
    Check,
    /// It is what `system.lua` declares.
    Unlock,
    /// It is what an extension changes, to be asked about before it is added.
    Extension,
    /// Nothing, but the changes to this are done then.
    Apply(Target)
}

/// A command of Zoi's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// What it does, as it is being done.
    pub title: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Whether it needs the administrator.
    pub scope: Scope,
    /// What it reads: the argument `-` stands for it.
    pub input: Option<String>,
    /// What it is for.
    pub purpose: Purpose
}

impl Task {
    /// Whether other software is on offer after it, once the lists of it are
    /// fetched.
    #[must_use]
    pub fn changes_sources(&self) -> bool {
        let words: Vec<&str> =
            self.args.iter().take(2).map(String::as_str).collect();
        self.purpose == Purpose::Change
            && matches!(
                words.as_slice(),
                ["sync", "add" | "set"] | ["extension", "add" | "remove"]
            )
    }

    /// The command with `args`.
    #[must_use]
    pub fn new(
        title: impl Into<String>,
        args: &[&str],
        scope: Scope,
        purpose: Purpose
    ) -> Self {
        Self {
            title: title.into(),
            args: args.iter().map(ToString::to_string).collect(),
            scope,
            input: None,
            purpose
        }
    }
}

impl Task {
    /// The file it installs a package from, if that is what it does.
    #[must_use]
    pub fn archive(&self) -> Option<&Path> {
        let is_one = self.args.first().is_some_and(|arg| arg == "install")
            && self.args.iter().any(|arg| arg == "--sha256");
        self.args.last().filter(|_| is_one).map(Path::new)
    }

    /// The package it puts another build of in place, if that is what it
    /// does: it changes nothing but packages, as an update does.
    #[must_use]
    pub fn replaces(&self) -> Option<&str> {
        let command = self.args.first()?;
        if !matches!(command.as_str(), "downgrade" | "rollback" | "install") {
            return None;
        }
        let source = self.args.iter().find(|arg| arg.starts_with('#'))?;
        // `#registry@repo/name@version`
        let name = source.rfind('/')?;
        let end = source
            .get(name..)?
            .find('@')
            .map_or(source.len(), |at| name + at);
        source.get(..end)
    }
}

impl Action {
    /// Updates `source` in `scope`.
    #[must_use]
    pub fn update(source: String, scope: Scope) -> Self {
        Self::Update {
            sources: vec![source],
            scope,
            download: false
        }
    }

    /// Updates everything in `scope`.
    #[must_use]
    pub fn update_all(scope: Scope) -> Self {
        Self::Update {
            sources: Vec::new(),
            scope,
            download: false
        }
    }

    /// Whether it changes nothing: what Zoi prints is what it is for.
    #[must_use]
    pub fn only_reads(&self) -> bool {
        matches!(
            self,
            Self::Run(Task {
                purpose: Purpose::Show
                    | Purpose::Check
                    | Purpose::Unlock
                    | Purpose::Extension,
                ..
            }) | Self::Flatpak(Order {
                change: crate::flatpak::Change::Repair { mends: false, .. }
                    | crate::flatpak::Change::Copy { .. },
                ..
            })
        )
    }

    /// Where it changes something: whether it needs the administrator.
    #[must_use]
    pub fn scope(&self) -> Scope {
        match self {
            Self::Install { scope, .. }
            | Self::Remove { scope, .. }
            | Self::Several { scope, .. }
            | Self::Update { scope, .. }
            | Self::Undo { scope, .. }
            | Self::Refresh { scope } => *scope,
            Self::GoBack { .. } | Self::Snap(_) | Self::Firmware(_) => {
                Scope::System
            }
            Self::Run(task) => task.scope,
            Self::Flatpak(order) => order.change.scope()
        }
    }

    /// The arguments `zoi`, `flatpak` or `snap` does it with. `yes` adds the
    /// option that answers its questions, which the window has asked already.
    #[must_use]
    pub fn arguments(&self, yes: bool) -> Vec<String> {
        if let Self::Flatpak(order) = self {
            return order.change.arguments();
        }
        if let Self::Snap(order) = self {
            return order.arguments();
        }
        let mut args: Vec<String> = Vec::new();
        if yes {
            args.push("--yes".into());
        }
        let scoped = |args: &mut Vec<String>, command: &str, scope: Scope| {
            args.push(command.into());
            args.push("--scope".into());
            args.push(scope_name(scope).into());
        };
        match self {
            Self::Install {
                source,
                scope,
                declare
            } => {
                if *declare {
                    args.extend([file_command(*scope), "add"].map(Into::into));
                } else {
                    scoped(&mut args, "install", *scope);
                }
                args.push(source.clone());
            }
            Self::Remove {
                source,
                scope,
                declare
            } => {
                if *declare {
                    args.extend(
                        [file_command(*scope), "remove"].map(Into::into)
                    );
                } else {
                    scoped(&mut args, "uninstall", *scope);
                }
                args.push(source.clone());
            }
            Self::Several {
                sources,
                scope,
                removes,
                declare
            } => {
                let (word, command) = if *removes {
                    ("remove", "uninstall")
                } else {
                    ("add", "install")
                };
                if *declare {
                    args.extend([file_command(*scope), word].map(Into::into));
                } else {
                    scoped(&mut args, command, *scope);
                }
                args.extend(sources.iter().cloned());
            }
            Self::Update {
                sources,
                scope,
                download
            } => {
                scoped(&mut args, "update", *scope);
                if sources.is_empty() {
                    args.push("--all".into());
                }
                args.extend(sources.iter().cloned());
                if *download {
                    args.push("--download-only".into());
                }
            }
            Self::Undo { id, .. } => {
                args.extend(["transaction", "undo"].map(String::from));
                args.push(id.clone());
            }
            Self::GoBack { number } => {
                args.extend(
                    ["system", "snapshot", "rollback"].map(String::from)
                );
                args.push(number.to_string());
            }
            Self::Refresh { scope } => {
                scoped(&mut args, "sync", *scope);
                args.push("--no-outdated".into());
            }
            Self::Run(task) => args.extend(task.args.iter().cloned()),
            Self::Firmware(order) => {
                args.extend(["system", "firmware", "update"].map(String::from));
                args.push(order.id.clone());
            }
            // See above.
            Self::Flatpak(_) | Self::Snap(_) => {}
        }
        args
    }

    /// The command that does the same in a terminal, quoted for a shell: a
    /// package's `#` would begin a comment there.
    #[must_use]
    pub fn command_line(&self) -> String {
        self.command_line_with(&Choices::default())
    }

    /// [`Self::command_line`] with `choices`.
    #[must_use]
    pub fn command_line_with(&self, choices: &Choices) -> String {
        if let Self::Flatpak(order) = self {
            return order.change.command_line();
        }
        if let Self::Snap(order) = self {
            return order.command_line();
        }
        let words: Vec<String> = self
            .arguments(false)
            .iter()
            .chain(&choices.arguments())
            .map(|word| shell_quote(word))
            .collect();
        let command = format!("zoi {}", words.join(" "));
        // Zoi asks for the password itself when it installs or removes.
        match self {
            Self::Undo {
                scope: Scope::System,
                ..
            }
            | Self::Refresh {
                scope: Scope::System
            }
            | Self::Install {
                scope: Scope::System,
                declare: true,
                ..
            }
            | Self::Remove {
                scope: Scope::System,
                declare: true,
                ..
            }
            | Self::Several {
                scope: Scope::System,
                declare: true,
                ..
            }
            | Self::Run(Task {
                scope: Scope::System,
                ..
            })
            | Self::GoBack { .. } => format!("sudo {command}"),
            _ => command
        }
    }
}

/// The command that changes the file which declares what `scope` has.
fn file_command(scope: Scope) -> &'static str {
    if scope == Scope::System {
        "system"
    } else {
        "home"
    }
}

/// A scope as Zoi's options name it.
#[must_use]
pub fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        Scope::System => "system",
        Scope::Project => "project"
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn another_build_of_a_package_is_told_apart() {
        let task =
            |args: &[&str]| Task::new("", args, Scope::User, Purpose::Change);
        let gcc = "#zoidberg@core/gcc:libs";
        let again = format!("{gcc}@15.2-1");
        assert_eq!(task(&["install", "--force", &again]).replaces(), Some(gcc));
        assert_eq!(task(&["downgrade", gcc, "1.0-1"]).replaces(), Some(gcc));
        assert_eq!(task(&["pin", gcc]).replaces(), None);
    }

    #[test]
    fn a_copied_command_is_the_same_command_in_a_shell() {
        let actions = [
            Action::Install {
                source: "#zoidberg@main/btop".to_string(),
                scope: Scope::User,
                declare: false
            },
            Action::Remove {
                source: "#zoidberg@core/gcc:libs".to_string(),
                scope: Scope::System,
                declare: true
            },
            Action::Run(Task::new(
                "Taking a snapshot",
                &["system", "snapshot", "create", "-d", "it's $HOME; \"x\""],
                Scope::System,
                Purpose::Change
            ))
        ];
        for action in actions {
            // The shell itself says what it makes of it.
            let script = format!(
                "sudo() {{ \"$@\"; }}; zoi() {{ printf '%s\\n' \"$@\"; }}; {}",
                action.command_line()
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .expect("a shell");
            let words: Vec<String> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_string)
                .collect();
            assert_eq!(words, action.arguments(false), "{script}");
        }
    }
}
