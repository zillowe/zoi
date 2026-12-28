//! What the Software Center and its helper for Flatpak say to each other.
//!
//! One JSON value per line. The helper says [`Message::Hello`] first, is
//! given one [`Request`], answers with other messages and ends with
//! [`Message::Done`] or [`Message::Failed`]. What it asks meanwhile
//! ([`Message::Renamed`] and [`Message::Ready`]) is answered with a
//! [`Reply`]. When its input ends, it cancels what it does and ends too.
//!
//! Both programs are built from this file, the helper without anything else
//! of the Software Center: it needs none of the libraries for the window.

use std::io::{self, BufRead, Read as _, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The version of all this. It goes up once for each release of Zoi that
/// changes it, as both programs are of the same release.
pub const VERSION: u32 = 1;

/// The most bytes in a line. The longest has the metadata of all that is
/// updated at once.
pub const LONGEST: u64 = 8 * 1024 * 1024;

/// How often the helper says that it is still there, in seconds.
pub const PULSE: u64 = 10;

/// A place Flatpak installs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    /// The user's own.
    User,
    /// The one for everyone.
    System,
    /// Another one for everyone, by its name.
    Named(String)
}

/// How much of an update is done.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    /// All of it.
    #[default]
    Whole,
    /// It is only downloaded, to be installed later.
    Download,
    /// What was downloaded is installed, without the network.
    Install
}

impl Part {
    /// Whether it is [`Self::Whole`].
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde calls it like this"
    )]
    fn is_whole(&self) -> bool {
        *self == Self::Whole
    }
}

/// What the helper is to do. Refs are whole ones, such as
/// `app/org.gimp.GIMP/x86_64/stable`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Tell where the installations are.
    Installations,
    /// Tell the remotes.
    Remotes {
        /// Of which installation.
        at: Place
    },
    /// Tell what is installed.
    Installed {
        /// Where.
        at: Place
    },
    /// Tell which runtimes nothing needs.
    Unused {
        /// Where.
        at: Place
    },
    /// Tell all that a remote offers.
    Offered {
        /// Where the remote is set up.
        at: Place,
        /// Its name.
        remote: String,
        /// Whether what Flatpak has of it already will do.
        cached: bool
    },
    /// Tell what a remote says of one thing now, with its metadata.
    About {
        /// Where the remote is set up.
        at: Place,
        /// Its name.
        remote: String,
        /// The thing.
        reference: String
    },
    /// Fetch the catalogue of a remote.
    Catalogue {
        /// Where the remote is set up.
        at: Place,
        /// Its name.
        remote: String
    },
    /// Use another remote.
    AddRemote {
        /// Where to.
        at: Place,
        /// Its name from now on.
        remote: String,
        /// The text of its `.flatpakrepo` file.
        file: String
    },
    /// Stop using a remote that nothing is installed from.
    RemoveRemote {
        /// Where from.
        at: Place,
        /// Its name.
        remote: String
    },
    /// Use a remote again, or not for now.
    TurnRemote {
        /// Where.
        at: Place,
        /// Its name.
        remote: String,
        /// Whether it is used from then on.
        on: bool
    },
    /// Install something, with what it needs.
    Install {
        /// Where to.
        at: Place,
        /// The remote it comes from.
        remote: String,
        /// The thing.
        reference: String
    },
    /// Tell what is in a `.flatpak` file, which changes nothing.
    Bundle {
        /// Where the file is.
        path: String
    },
    /// Tell which files an application was given.
    Documents {
        /// Its ID.
        app: String
    },
    /// Take files back from an application.
    TakeBack {
        /// Its ID.
        app: String,
        /// Which, by [`Document::id`].
        documents: Vec<String>
    },
    /// Install what is in a `.flatpak` file, with what it needs.
    InstallBundle {
        /// Where to.
        at: Place,
        /// Where the file is.
        path: String,
        /// The name of the source of its updates. It is not installed if
        /// Flatpak would use another one.
        remote: String,
        /// The address of that, as [`Bundle::address`] was. It
        /// is not installed if that is another one now.
        address: Option<String>,
        /// Whether they are signed, as [`Bundle::signed`] was. The same goes
        /// for that.
        signed: bool,
        /// Whether what it needs is there. That is not looked for then, which
        /// takes the network.
        alone: bool
    },
    /// Update what is named.
    Update {
        /// Where.
        at: Place,
        /// The things.
        references: Vec<String>,
        /// The build to go to, which can be an older one, instead of the
        /// newest. There is only one thing then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        /// How much of it is done.
        #[serde(default, skip_serializing_if = "Part::is_whole")]
        part: Part
    },
    /// Remove what is named.
    Remove {
        /// Where from.
        at: Place,
        /// The things.
        references: Vec<String>,
        /// Whether what came with them goes too.
        related: bool
    }
}

/// What the helper is told while it works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reply {
    /// Yes, to what it asked last.
    Go,
    /// No, to what it asked last.
    Stop,
    /// Cancel everything.
    Cancel
}

/// What else is set up of a remote, and what it says of itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct More {
    /// Its place in the order: the highest comes first.
    pub order: i32,
    /// What it says it is.
    pub about: Option<String>,
    /// Its website.
    pub website: Option<String>,
    /// The file that says what of it is on offer.
    pub allow: Option<String>,
    /// The branch that is installed from it when none is named.
    pub branch: Option<String>,
    /// What it is called on a drive.
    pub collection: Option<String>,
    /// Whether no runtime that an application needs comes from it.
    pub no_runtimes: bool
}

/// A remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    /// Its name.
    pub name: String,
    /// The name people see.
    pub title: Option<String>,
    /// Where it is.
    pub url: Option<String>,
    /// Whether it is in use.
    pub enabled: bool,
    /// Whether it wants no one to look through what it offers.
    pub hidden: bool,
    /// Whether signatures are checked.
    pub signed: bool,
    /// The one thing it is there for, if it is one that Flatpak set up for a
    /// file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_ref: Option<String>,
    /// What else there is to know of it.
    #[serde(default)]
    pub more: More
}

/// Something that is installed or on offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thing {
    /// What it is.
    pub reference: String,
    /// The checksum of its build.
    pub commit: String,
    /// The remote it came from, when it is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// How many bytes are downloaded at most, when it is on offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<u64>,
    /// How many bytes it takes.
    pub size: u64,
    /// The runtime an application needs, as its metadata has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Why nobody looks after it any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// What takes its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor: Option<String>,
    /// Its metadata, for [`Request::About`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
    /// The checksum of the newest build that was downloaded of it, when it
    /// is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>
}

/// What a `.flatpak` file has in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    /// The application, with its metadata.
    pub thing: Thing,
    /// The address its updates come from, if the file has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Whether the file has a key that they, and it, are signed with.
    pub signed: bool,
    /// The address of the `.flatpakrepo` file of the remote that may have the
    /// runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_at: Option<String>,
    /// What it says of the application for people: compressed `AppStream` in
    /// base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appstream: Option<String>
}

/// A file or a folder that an application was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    /// What the desktop calls it.
    pub id: String,
    /// Where it is.
    pub path: String,
    /// Whether the application may change it too.
    pub writes: bool
}

/// What is done to a [`Step`]'s thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Doing {
    /// It is installed.
    Install,
    /// It is updated.
    Update,
    /// It is removed.
    Remove
}

/// One of the things Flatpak is about to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// What.
    pub doing: Doing,
    /// To which thing.
    pub reference: String,
    /// The checksum of the build that will be there.
    pub commit: String,
    /// The metadata of that build. Of what came along only applications have
    /// it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
    /// The metadata of the build that is there now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>
}

/// What the helper says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Message {
    /// The first.
    Hello {
        /// Its [`VERSION`].
        protocol: u32
    },
    /// It is still there: every [`PULSE`] seconds.
    Alive,
    /// An installation.
    Installation {
        /// Which.
        at: Place,
        /// Where it is.
        path: String
    },
    /// A remote.
    Remote(Remote),
    /// Something that is installed or on offer.
    Thing(Box<Thing>),
    /// What a file has in it.
    Bundle(Box<Bundle>),
    /// A file that an application was given.
    Document(Document),
    /// Something that nothing needs.
    Unused(String),
    /// May another thing take the place of this one? Without that it stays
    /// as it is called now.
    Renamed {
        /// This one.
        reference: String,
        /// The other one.
        successor: String
    },
    /// This is all that is about to be done. Shall it be?
    Ready(Vec<Step>),
    /// How far it is.
    Progress {
        /// The step, from 1.
        step: u32,
        /// How many there are.
        steps: u32,
        /// How much of the step is done, in percent.
        percent: u8,
        /// Whether it is a removal.
        removes: bool
    },
    /// A step is done.
    Finished {
        /// The thing.
        reference: String,
        /// Whether it is another one now.
        changed: bool
    },
    /// Something for people.
    Line(String),
    /// It did what it was asked.
    Done,
    /// It did not, or not all of it.
    Failed {
        /// Whether that was because it was cancelled.
        cancelled: bool,
        /// Why.
        why: String
    }
}

/// Writes `value` as a line.
///
/// # Errors
///
/// Returns an error if nobody reads it any more.
pub fn send(to: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    to.write_all(&line)?;
    to.flush()
}

/// Reads a line; `None` at the end.
///
/// # Errors
///
/// Returns an error if it cannot be read, is longer than [`LONGEST`], ends
/// in its middle, or is not one of these values.
pub fn receive<T: DeserializeOwned>(
    from: &mut impl BufRead
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let count = from.by_ref().take(LONGEST).read_until(b'\n', &mut line)?;
    if count == 0 {
        return Ok(None);
    }
    // Also one that ends in its middle is not the end of what is said.
    let wrong = |why| io::Error::new(io::ErrorKind::InvalidData, why);
    if line.pop() != Some(b'\n') {
        return Err(wrong("a line that does not end".to_string()));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|e| wrong(e.to_string()))
}
