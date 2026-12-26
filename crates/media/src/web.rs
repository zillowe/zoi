//! Fetching small files, over HTTPS only.

use std::io::Read as _;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::{Client, ClientBuilder};
use zoi_core::utils::{HTTP_CONNECT_TIMEOUT, HTTP_STALL_TIMEOUT};

use crate::Error;

/// How often a small file is asked for.
const ATTEMPTS: u32 = 3;

/// The server's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The file.
    Found(Vec<u8>),
    /// The server says there is none.
    Missing
}

/// The connection to the servers.
#[derive(Debug, Clone)]
pub struct Web {
    /// The client, which refuses anything but HTTPS, also when a server
    /// sends it elsewhere.
    client: Client,
    /// How long to wait after the first failure; twice that after the next.
    pause: Duration
}

/// What every client has.
fn builder() -> ClientBuilder {
    Client::builder()
        .user_agent("zoios-media-writer")
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        // Per read, not for a whole download.
        .timeout(HTTP_STALL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .tls_backend_rustls()
}

/// The name of the server in `url`.
pub(crate) fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

impl Web {
    /// A connection for real use.
    ///
    /// # Errors
    ///
    /// Returns an error if TLS cannot be set up.
    pub fn new() -> Result<Self, Error> {
        Self::build(builder().https_only(true), Duration::from_millis(700))
    }

    /// A connection that also takes plain HTTP, to a test's own server.
    ///
    /// # Errors
    ///
    /// Returns an error if the client cannot be made.
    #[cfg(feature = "testing")]
    pub fn insecure() -> Result<Self, Error> {
        Self::build(builder(), Duration::from_millis(1))
    }

    /// The connection with the client of `builder`.
    fn build(builder: ClientBuilder, pause: Duration) -> Result<Self, Error> {
        let client = builder.build().map_err(|e| Error::Unreachable {
            host: "the internet".to_string(),
            detail: e.to_string()
        })?;
        Ok(Self { client, pause })
    }

    /// The client, for the download of an image.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Fetches `url`, at most `limit` bytes.
    ///
    /// Only "not found" is [`Answer::Missing`]. A server that has trouble
    /// says nothing about whether the file exists, so that is an error, after
    /// a few attempts.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unreachable`] if there is no such answer.
    pub fn fetch(&self, url: &str, limit: u64) -> Result<Answer, Error> {
        let mut pause = self.pause;
        let mut attempt = 1;
        loop {
            match self.attempt(url, limit) {
                Ok(answer) => return Ok(answer),
                Err((detail, again)) => {
                    if !again || attempt >= ATTEMPTS {
                        return Err(Error::Unreachable {
                            host: host(url),
                            detail
                        });
                    }
                }
            }
            attempt += 1;
            std::thread::sleep(pause);
            pause *= 2;
        }
    }

    /// Fetches `url` once. An error says whether trying again could help.
    fn attempt(&self, url: &str, limit: u64) -> Result<Answer, (String, bool)> {
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|e| (cause(&e), !e.is_builder()))?;
        let status = response.status();
        if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Ok(Answer::Missing);
        }
        if status != StatusCode::OK {
            let again = status.is_server_error()
                || matches!(status.as_u16(), 408 | 429);
            return Err((format!("it answered {status}"), again));
        }
        let mut body = Vec::new();
        response
            .take(limit + 1)
            .read_to_end(&mut body)
            .map_err(|e| (e.to_string(), true))?;
        if body.len() as u64 > limit {
            return Err((format!("it sent over {limit} bytes"), false));
        }
        Ok(Answer::Found(body))
    }
}

/// The innermost reason of `error`, which is the one that says something.
fn cause(error: &reqwest::Error) -> String {
    let mut reason: &dyn std::error::Error = error;
    while let Some(source) = reason.source() {
        reason = source;
    }
    reason.to_string()
}
