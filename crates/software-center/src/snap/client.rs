//! Asks snapd, the service that looks after snaps, over its socket: HTTP with
//! JSON, as its own command does. Anybody may ask it questions. Before it
//! changes something, it has the desktop ask for the password.

use std::fmt;
use std::io::{self, Read as _};
use std::path::Path;
use std::time::{Duration, Instant};

use reqwest::blocking::{Body, Client, Response};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::Value;

use super::file::Parcel;
use crate::process::plain;

/// The most bytes of an answer. A list of a hundred snaps is under one
/// million.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// How many bytes are read at a time.
const PIECE: usize = 16 * 1024;

/// How much of snapd's own words is shown.
const MAX_WORDS: usize = 300;

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// Nobody is behind the socket.
    Off,
    /// The answer did not come in time.
    Slow,
    /// It is no answer of snapd's, or too long.
    Nonsense,
    /// snapd does not reach the store.
    Offline,
    /// There is no such snap.
    NotFound,
    /// The store cannot look for these words.
    BadWords,
    /// The password was not given.
    Dismissed,
    /// The user may not do this.
    Refused,
    /// Something else is done with the snap, of this kind.
    Busy(String),
    /// The disk is full.
    NoSpace,
    /// The disk has no room for the copy that is made before a removal.
    NoCopy,
    /// It wants to do more than what was agreed to, or less.
    Changed,
    /// Nothing is left to do.
    Already,
    /// It is not installed.
    NotHere,
    /// There is no version of it for this computer.
    NoVersion,
    /// It cannot be updated while it runs.
    Running,
    /// Nobody knows whether snapd does it.
    Unsure,
    /// snapd stopped answering while it did it.
    Lost,
    /// Somebody else cancelled it.
    Undone,
    /// It did not take the file that it was sent.
    NotTaken,
    /// The file is not the one that was looked at.
    FileChanged,
    /// Something else, in snapd's words.
    Said(String)
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "Snap's service is not running.",
            Self::Slow => "Snap did not answer in time.",
            Self::Nonsense => "Snap's answer could not be read.",
            Self::Offline => {
                "The Snap Store cannot be reached. Check your connection."
            }
            Self::NotFound => "The Snap Store does not have this snap.",
            Self::BadWords => "The Snap Store cannot look for this.",
            Self::Dismissed => {
                "The password was not given, so nothing was changed."
            }
            Self::Refused => "You may not change this.",
            Self::Busy(kind) => {
                return write!(
                    f,
                    "It is being {} already. Another program began that, or \
                     Snap itself. Wait until that is done, then try again.",
                    doing(kind)
                );
            }
            Self::NoSpace => "There is not enough space on the disk.",
            Self::NoCopy => {
                "Snap keeps a copy of the settings and files of what it \
                 removes, and there is not enough space for that. Free some \
                 space, or remove it without a copy."
            }
            Self::Changed => {
                "What it may do on this computer is not what you agreed to any \
                 more. Nothing was changed."
            }
            Self::Already => "There is nothing left to do.",
            Self::NotHere => "It is not installed any more.",
            Self::NoVersion => {
                "The Snap Store has no finished version of it for this \
                 computer."
            }
            Self::Running => {
                "It is running. Close it, then try again: Snap does not update \
                 what is in use."
            }
            Self::Unsure => {
                "Snap did not say whether it began. It may still do it: look \
                 at what is installed in some minutes, before you try again."
            }
            Self::Lost => {
                "Snap stopped answering while it did this. It may still finish \
                 it: look at what is installed in some minutes."
            }
            Self::Undone => {
                "It was cancelled outside of this window. Everything is as it \
                 was before."
            }
            Self::NotTaken => {
                "Snap did not take the file, as when the password is not \
                 given. Nothing was changed."
            }
            Self::FileChanged => {
                "The file is not the one you looked at any more, or it is \
                 gone. Nothing was changed."
            }
            Self::Said(words) => words
        })
    }
}

/// What is done to a snap in a change of this `kind`.
fn doing(kind: &str) -> &'static str {
    match kind {
        "install-snap" => "installed",
        "refresh-snap" | "auto-refresh" => "updated",
        "remove-snap" => "removed",
        _ => "changed"
    }
}

impl std::error::Error for Trouble {}

/// What every answer of snapd's is in.
#[derive(Deserialize)]
struct Envelope {
    /// `sync`, `async` or `error`.
    #[serde(rename = "type")]
    kind: String,
    /// The answer itself.
    #[serde(default)]
    result: Value,
    /// The ID of the change that began, when one did.
    change: Option<String>
}

/// What went wrong, as snapd tells it.
#[derive(Deserialize)]
struct Problem {
    /// In words.
    #[serde(default)]
    message: String,
    /// For programs. Many have none.
    #[serde(default)]
    kind: String,
    /// More about it.
    #[serde(default)]
    value: Value
}

impl Problem {
    /// What it means here.
    fn trouble(self) -> Trouble {
        match self.kind.as_str() {
            "network-timeout" | "dns-failure" => Trouble::Offline,
            "snap-not-found" => Trouble::NotFound,
            "bad-query" => Trouble::BadWords,
            "auth-cancelled" => Trouble::Dismissed,
            "login-required" => Trouble::Refused,
            "snap-change-conflict" => {
                let kind = self.value.get("change-kind");
                Trouble::Busy(
                    kind.and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                )
            }
            "insufficient-disk-space" => Trouble::NoSpace,
            "snap-needs-classic" | "snap-needs-devmode"
            | "snap-not-classic" => Trouble::Changed,
            "snap-already-installed"
            | "snap-no-update-available"
            | "interfaces-unchanged" => Trouble::Already,
            "snap-not-installed" => Trouble::NotHere,
            "snap-channel-not-available"
            | "snap-revision-not-available"
            | "snap-architecture-not-available" => Trouble::NoVersion,
            _ => in_words(&self.message)
        }
    }
}

/// What snapd means where it only says it in `words`, for people.
pub(super) fn in_words(words: &str) -> Trouble {
    let is_one = |parts: &[&str]| parts.iter().any(|p| words.contains(p));
    if is_one(&["has running apps", "has running hooks"]) {
        return Trouble::Running;
    }
    if is_one(&["no space left on device"]) {
        return Trouble::NoSpace;
    }
    if is_one(&["no such host", "network is unreachable", "i/o timeout"]) {
        return Trouble::Offline;
    }
    let words: String = plain(words).chars().take(MAX_WORDS).collect();
    if words.trim().is_empty() {
        Trouble::Nonsense
    } else {
        Trouble::Said(words)
    }
}

/// A connection to `socket` for one question.
#[cfg(unix)]
fn connection(socket: &Path) -> reqwest::Result<Client> {
    Client::builder()
        .unix_socket(socket.to_path_buf())
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("zoi-software-center")
        .build()
}

/// There are no snaps here.
#[cfg(not(unix))]
fn connection(_: &Path) -> reqwest::Result<Client> {
    Client::builder().https_only(true).build()
}

/// What an error of the connection means.
fn failed(error: &reqwest::Error) -> Trouble {
    if error.is_timeout() {
        Trouble::Slow
    } else if error.is_connect() {
        Trouble::Off
    } else {
        Trouble::Nonsense
    }
}

/// What an error while the answer is read means.
fn cut_short(error: &io::Error) -> Trouble {
    error
        .get_ref()
        .and_then(|e| e.downcast_ref::<reqwest::Error>())
        .map_or(Trouble::Nonsense, failed)
}

/// All of `response`, if it is here by `until` and not too long. The
/// connection's own limit begins again with every piece, so a few bytes now
/// and then would keep it going for ever.
fn read(mut response: Response, until: Instant) -> Result<Vec<u8>, Trouble> {
    let mut bytes = Vec::new();
    let mut piece = vec![0; PIECE];
    loop {
        if Instant::now() >= until {
            return Err(Trouble::Slow);
        }
        match response.read(&mut piece) {
            Ok(0) => return Ok(bytes),
            Ok(count) => {
                if bytes.len() + count > MAX_BYTES {
                    return Err(Trouble::Nonsense);
                }
                bytes.extend(piece.iter().take(count));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(cut_short(&e))
        }
    }
}

/// What snapd is sent with a question.
pub(super) enum Sending {
    /// Nothing: it is only asked.
    Nothing,
    /// What it is to do.
    Json(String),
    /// Settings to change.
    Settings(String),
    /// A form with a file.
    Parcel {
        /// What stands between its parts.
        boundary: String,
        /// The form.
        parcel: Parcel,
        /// How many bytes it has.
        length: u64
    }
}

/// Asks snapd behind `socket` for `path` with `query`, or has it do what
/// `sending` says, within `patience`.
fn ask(
    socket: &Path,
    path: &str,
    query: &[(&str, &str)],
    sending: Sending,
    patience: Duration
) -> Result<Envelope, Trouble> {
    let until = Instant::now() + patience;
    // The host is only there for the form: the socket is where it goes.
    let mut url = Url::parse("http://localhost")
        .and_then(|base| base.join(path))
        .map_err(|_| Trouble::Nonsense)?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let response = connection(socket)
        .and_then(|client| {
            let method = match sending {
                Sending::Settings(_) => Method::PUT,
                _ => Method::POST
            };
            let (kind, body) = match sending {
                Sending::Nothing => {
                    return client.get(url).timeout(patience).send();
                }
                Sending::Json(body) | Sending::Settings(body) => {
                    ("application/json".to_string(), Body::from(body))
                }
                Sending::Parcel {
                    boundary,
                    parcel,
                    length
                } => (
                    format!("multipart/form-data; boundary={boundary}"),
                    Body::sized(parcel, length)
                )
            };
            client
                .request(method, url)
                // The desktop asks for the password.
                .header("X-Allow-Interaction", "true")
                .header("Content-Type", kind)
                .body(body)
                .timeout(patience)
                .send()
        })
        .map_err(|e| failed(&e))?;
    let bytes = read(response, until)?;
    let envelope: Envelope =
        serde_json::from_slice(&bytes).map_err(|_| Trouble::Nonsense)?;
    match envelope.kind.as_str() {
        "sync" | "async" => Ok(envelope),
        "error" => Err(serde_json::from_value::<Problem>(envelope.result)
            .map_or(Trouble::Nonsense, Problem::trouble)),
        _ => Err(Trouble::Nonsense)
    }
}

/// What snapd behind `socket` answers to `path` (`/v2/snaps`) with `query`,
/// within `patience`.
pub(super) fn get(
    socket: &Path,
    path: &str,
    query: &[(&str, &str)],
    patience: Duration
) -> Result<Value, Trouble> {
    ask(socket, path, query, Sending::Nothing, patience)
        .map(|answer| answer.result)
}

/// Has snapd behind `socket` do what `body` says at `path`, within
/// `patience`: that includes the time in which the password is typed. The ID
/// of the change that began, if one did.
pub(super) fn post(
    socket: &Path,
    path: &str,
    body: &Value,
    patience: Duration
) -> Result<Option<String>, Trouble> {
    change(socket, path, Sending::Json(body.to_string()), patience)
}

/// The same with anything that can be sent.
pub(super) fn change(
    socket: &Path,
    path: &str,
    sending: Sending,
    patience: Duration
) -> Result<Option<String>, Trouble> {
    let answer = ask(socket, path, &[], sending, patience)?;
    // It becomes a part of a path.
    let is_id = |id: &String| {
        (1..=20).contains(&id.len())
            && id.chars().all(|c| c.is_ascii_alphanumeric())
    };
    Ok(answer.change.filter(is_id))
}
