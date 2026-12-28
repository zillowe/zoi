//! Asks snapd, the service that looks after snaps, over its socket: HTTP with
//! JSON, as its own command does. Only questions that anybody may ask are
//! asked here, and nothing is changed.

use std::fmt;
use std::io::{self, Read as _};
use std::path::Path;
use std::time::{Duration, Instant};

use reqwest::Url;
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use serde_json::Value;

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
    /// Something else, in snapd's words.
    Said(String)
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "Its service is not running.",
            Self::Slow => "There was no answer in time.",
            Self::Nonsense => "Its answer could not be read.",
            Self::Offline => {
                "The Snap Store cannot be reached. Check your connection."
            }
            Self::NotFound => "The Snap Store does not have this snap.",
            Self::BadWords => "The Snap Store cannot look for this.",
            Self::Said(words) => words
        })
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
    result: Value
}

/// What went wrong, as snapd tells it.
#[derive(Deserialize)]
struct Problem {
    /// In words.
    #[serde(default)]
    message: String,
    /// For programs. Many have none.
    #[serde(default)]
    kind: String
}

impl Problem {
    /// What it means here.
    fn trouble(self) -> Trouble {
        match self.kind.as_str() {
            "network-timeout" | "dns-failure" => Trouble::Offline,
            "snap-not-found" => Trouble::NotFound,
            "bad-query" => Trouble::BadWords,
            _ => {
                let words: String =
                    plain(&self.message).chars().take(MAX_WORDS).collect();
                if words.trim().is_empty() {
                    Trouble::Nonsense
                } else {
                    Trouble::Said(words)
                }
            }
        }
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

/// What snapd behind `socket` answers to `path` (`/v2/snaps`) with `query`,
/// within `patience`.
pub(super) fn get(
    socket: &Path,
    path: &str,
    query: &[(&str, &str)],
    patience: Duration
) -> Result<Value, Trouble> {
    let until = Instant::now() + patience;
    // The host is only there for the form: the socket is where it goes.
    let mut url = Url::parse("http://localhost")
        .and_then(|base| base.join(path))
        .map_err(|_| Trouble::Nonsense)?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let response = connection(socket)
        .and_then(|client| client.get(url).timeout(patience).send())
        .map_err(|e| failed(&e))?;
    let bytes = read(response, until)?;
    let envelope: Envelope =
        serde_json::from_slice(&bytes).map_err(|_| Trouble::Nonsense)?;
    match envelope.kind.as_str() {
        "sync" => Ok(envelope.result),
        "error" => Err(serde_json::from_value::<Problem>(envelope.result)
            .map_or(Trouble::Nonsense, Problem::trouble)),
        _ => Err(Trouble::Nonsense)
    }
}
