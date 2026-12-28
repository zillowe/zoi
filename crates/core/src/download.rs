//! Resumable HTTP downloads with progress reporting.
//!
//! Shared by archive installs (`zoi-install`), `zoi sync` and the build of
//! recipe `sources` (`zoi-package`): every download honours the retry
//! setting, resumes a partial file with `If-Range`, and runs at most
//! [`download_jobs`] at once from one host.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::progress;
use crate::screen::{Live, Step};
use crate::utils::retry_backoff;

/// The number of times to retry a download before giving up.
static DOWNLOAD_RETRY_ATTEMPTS: AtomicU32 = AtomicU32::new(3);

/// Sets the number of download retry attempts.
pub fn set_download_retry_attempts(attempts: u32) {
    let normalized = attempts.max(1);
    DOWNLOAD_RETRY_ATTEMPTS.store(normalized, Ordering::Relaxed);
}

/// Gets the number of download retry attempts.
fn get_download_retry_attempts() -> u32 {
    DOWNLOAD_RETRY_ATTEMPTS.load(Ordering::Relaxed).max(1)
}

/// Extracts the filename from a URL.
///
/// The last path segment is taken verbatim, which means a URL such as
/// `https://host/..%2F..%2Fetc%2Fpasswd` yields a "filename" full of separators
/// and dot segments. Callers use the result to build cache and download paths,
/// so the value has to be a single inert path component before it is joined
/// onto a directory.
///
/// This uses an **allowlist** of characters rather than a denylist. A denylist
/// of separators and `.`/`..` is not enough: `%2F` is not a literal separator,
/// but it is one the HTTP layer will decode, and other transports may normalise
/// `\` or Unicode look-alikes into a separator. Only characters that have no
/// such ambiguity are accepted.
///
/// Returning `None` for anything else lets callers decide the fallback (the
/// download path substitutes a default; the progress-bar label uses the host).
pub fn get_filename_from_url(url: &str) -> Option<&str> {
    let name = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();

    // Letters, digits, dot, dash, underscore and plus cover every archive
    // name Zoi actually deals in (`zoi-1.0.0.zpa`,
    // `node_20.11.1_linux-x64.tar.gz`, and snapshot versions such as
    // `glibc-2.44+r50+g1848099f063e-linux-amd64.main.zpa`). `+` is not a
    // separator anywhere. Everything else is refused.
    let is_allowlisted = !name.is_empty()
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')
        });

    // A whole `.` or `..` is a directory reference, not a file name. With the
    // allowlist in place `..` is otherwise spellable, so it needs its own
    // check.
    let is_dot_segment = name == "." || name == "..";

    // Windows refuses these device names regardless of extension, and the
    // cache root is shared across platforms in some setups.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let is_reserved_device = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );

    (is_allowlisted && !is_dot_segment && !is_reserved_device).then_some(name)
}

/// A human-readable name for a download URL, for progress output only.
///
/// Unlike the path-building callers this never fails: a URL whose last segment
/// is not a usable file name falls back to the host, so the live line still
/// says something useful.
#[must_use]
pub fn download_label(url: &str) -> &str {
    get_filename_from_url(url).unwrap_or_else(|| {
        url.split("//")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or(url)
    })
}

/// Archives downloaded at once from one server when `download_jobs` is not
/// set.
pub const DEFAULT_DOWNLOAD_JOBS: usize = 6;

/// Further attempts a download may make after attempts that did receive
/// data, on top of the retry setting: a flaky connection that keeps
/// delivering is resumed rather than given up on, but not forever.
const MAX_PROGRESSING_RETRIES: u32 = 10;

/// How many archives Zoi downloads at once, and at most from one server: the
/// `download_jobs` setting, [`DEFAULT_DOWNLOAD_JOBS`] when it is unset and
/// one per CPU when it is 0. Separate from `jobs`, which limits builds and
/// installs: downloads mostly wait on the network.
pub fn download_jobs() -> usize {
    /// The value, read from the configuration once per process.
    static JOBS: OnceLock<usize> = OnceLock::new();
    *JOBS.get_or_init(|| {
        match crate::config::read_config()
            .ok()
            .and_then(|config| config.download_jobs)
        {
            None => DEFAULT_DOWNLOAD_JOBS,
            Some(0) => std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get),
            Some(jobs) => jobs
        }
    })
}

/// The downloads running from each host, for [`HostSlot`], and the
/// condition a waiting download sleeps on until one finishes.
static HOST_SLOTS: LazyLock<(Mutex<HashMap<String, usize>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashMap::new()), Condvar::new()));

/// One of a host's [`download_jobs`] download slots, held while a download
/// runs and given back when dropped. Whichever pool a download runs on (the
/// install preparation, `zoi download`, a dependency install, sync), no
/// server gets more than that many at once.
struct HostSlot {
    /// The host the slot belongs to.
    host: String
}

impl HostSlot {
    /// Waits for a free slot on the host of `url` and takes it.
    fn acquire(url: &str) -> Self {
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        let limit = download_jobs().max(1);
        let (lock, freed) = &*HOST_SLOTS;
        let mut running = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while running.get(&host).copied().unwrap_or(0) >= limit {
            running =
                freed.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        *running.entry(host.clone()).or_default() += 1;
        Self { host }
    }
}

impl Drop for HostSlot {
    fn drop(&mut self) {
        let (lock, freed) = &*HOST_SLOTS;
        let mut running = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = running.get_mut(&self.host) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                running.remove(&self.host);
            }
        }
        freed.notify_all();
    }
}

/// Why one attempt at a download failed.
enum AttemptError {
    /// The network failed or stalled: worth another attempt, which resumes
    /// from what has arrived. Carries whether the attempt received data
    /// before its connection was lost, which does not use up a retry (a
    /// stall always does).
    Retry(anyhow::Error, bool),
    /// The server cannot answer right now: worth another attempt, after the
    /// time it asked for, if it did.
    Busy(anyhow::Error, Option<Duration>),
    /// Another attempt would fail the same way (a status such as "not
    /// found", the destination not writable).
    Fatal(anyhow::Error)
}

/// The longest a server may ask to wait before the next attempt. One that
/// asks for more is given up on, so callers move on to a mirror.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// The failure that an HTTP error `response` for `url` means: temporary
/// for a server that is overloaded, restarting or limiting requests.
fn status_error(
    response: &reqwest::blocking::Response,
    url: &str
) -> AttemptError {
    let status = response.status();
    let error = anyhow!("Failed to download (HTTP {status}): {url}");
    if !matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        return AttemptError::Fatal(error);
    }
    // Seconds; the other form, a date, is left to the usual pause.
    let wait = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .map(Duration::from_secs);
    if wait.is_some_and(|wait| wait > MAX_RETRY_AFTER) {
        return AttemptError::Fatal(error);
    }
    AttemptError::Busy(error, wait)
}

/// The file next to `dest_path` recording the `ETag` (or `Last-Modified`) of
/// the response that started it, so it can be resumed with `If-Range`.
fn validator_path(dest_path: &Path) -> PathBuf {
    let mut name = dest_path.as_os_str().to_owned();
    name.push(".validator");
    PathBuf::from(name)
}

/// Whether an error reading a response body is the download client's stall
/// timeout firing.
fn is_stall(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::TimedOut
        || error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<reqwest::Error>())
            .is_some_and(reqwest::Error::is_timeout)
}

/// Describes a request that got no response.
fn describe_send_error(error: &reqwest::Error) -> anyhow::Error {
    if error.is_connect() {
        anyhow!("could not connect: {error}")
    } else if error.is_timeout() {
        anyhow!(
            "no response within {} s",
            crate::utils::HTTP_STALL_TIMEOUT.as_secs()
        )
    } else {
        anyhow!("{error}")
    }
}

/// Follows a download, and can stop it.
///
/// What it is told comes on the thread that downloads.
pub trait Observer {
    /// `done` bytes of `total` (0 when it is not known) are there.
    fn progress(&self, done: u64, total: u64);

    /// Says what is happening: resuming, or trying again and why.
    fn message(&self, text: String);

    /// Whether the download shall stop. Asked after every piece and while it
    /// waits; what has arrived stays, to be resumed later.
    fn stopped(&self) -> bool {
        false
    }
}

/// The error of a download that its [`Observer`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the download was stopped")
    }
}

impl std::error::Error for Stopped {}

/// A download shown as a bar in the terminal and told to programs. The bar
/// is gone when it is dropped.
struct Bar<'a> {
    /// What it is a step of.
    step: &'a Step,
    /// Whether the size was known before the download.
    size_known: bool
}

impl<'a> Bar<'a> {
    /// Gives `step` a bar for a download of `size` bytes, if that is known.
    fn new(step: &'a Step, size: Option<u64>) -> Self {
        step.set_message("");
        step.count_bytes(true);
        step.set_length(size.unwrap_or(0));
        step.set_position(0);
        step.set_row(true);
        Self {
            step,
            size_known: size.is_some()
        }
    }
}

impl Drop for Bar<'_> {
    fn drop(&mut self) {
        self.step.set_row(false);
        self.step.count_bytes(false);
        self.step.unset_length();
        self.step.set_position(0);
        self.step.set_message("");
    }
}

impl Observer for Bar<'_> {
    fn progress(&self, done: u64, total: u64) {
        self.step.set_length(total);
        self.step.set_position(done);
        progress::bytes(done, Some(total), self.size_known);
    }

    fn message(&self, text: String) {
        // That it downloads is seen.
        if text.starts_with("Downloading ") {
            self.step.set_message("");
        } else {
            self.step.set_message(text);
        }
    }
}

/// Makes one attempt at downloading `url` into `dest_path`, resuming a
/// partial file there when its recorded validator lets it.
fn download_attempt(
    client: &reqwest::blocking::Client,
    url: &str,
    dest_path: &Path,
    observer: &dyn Observer,
    expected_size: Option<u64>
) -> std::result::Result<(), AttemptError> {
    let fatal = |e: std::io::Error| AttemptError::Fatal(e.into());

    // A partial download is only resumed with `If-Range`, carrying the
    // ETag (or Last-Modified) of the response that started it: when the file
    // on the server has changed since (a rebuilt package under the same
    // name), the server sends the whole new file instead of the rest of the
    // old one, which would otherwise be joined to it. A partial file without
    // a recorded validator is not resumed.
    let validator_path = validator_path(dest_path);
    let validator = fs::read_to_string(&validator_path)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let mut partial_size = match &validator {
        Some(_) if dest_path.exists() => {
            dest_path.metadata().map_err(fatal)?.len()
        }
        _ => 0
    };

    let mut request = client.get(url);
    if partial_size > 0
        && let Some(validator) = &validator
    {
        observer.message(format!("Resuming download from byte {partial_size}"));
        request = request
            .header(reqwest::header::RANGE, format!("bytes={partial_size}-"))
            .header(reqwest::header::IF_RANGE, validator.as_str());
    }

    let response = request
        .send()
        .map_err(|e| AttemptError::Retry(describe_send_error(&e), false))?;

    let status = response.status();
    let is_resumed =
        status == reqwest::StatusCode::PARTIAL_CONTENT && partial_size > 0;
    if is_resumed {
        // Appended to below.
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
        && partial_size > 0
    {
        // The partial file is no prefix of what the server has (it is as
        // long as the whole file, or longer): start over.
        fs::remove_file(dest_path).ok();
        fs::remove_file(&validator_path).ok();
        return Err(AttemptError::Retry(
            anyhow!("the server cannot resume from byte {partial_size}"),
            false
        ));
    } else if status.is_success() {
        partial_size = 0;
        // Remember what this download is of, for resuming it later.
        let header = |name: reqwest::header::HeaderName| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        match header(reqwest::header::ETAG)
            .filter(|etag| !etag.starts_with("W/"))
            .or_else(|| header(reqwest::header::LAST_MODIFIED))
        {
            Some(v) => fs::write(&validator_path, v).map_err(fatal)?,
            None => {
                fs::remove_file(&validator_path).ok();
            }
        }
    } else {
        return Err(status_error(&response, url));
    }

    let body_length = response.content_length();
    let total_size = expected_size
        .unwrap_or_else(|| partial_size + body_length.unwrap_or(0));
    observer.message(format!("Downloading {}", download_label(url)));
    let tell = |done: u64| {
        observer.progress(done, total_size);
        if observer.stopped() {
            return Err(AttemptError::Fatal(Stopped.into()));
        }
        Ok(())
    };
    tell(partial_size)?;

    let mut dest_file = if is_resumed {
        fs::OpenOptions::new()
            .append(true)
            .open(dest_path)
            .map_err(fatal)?
    } else {
        File::create(dest_path).map_err(fatal)?
    };

    let mut stream = response;
    let mut buffer = vec![0; 64 * 1024];
    let mut received = 0u64;
    loop {
        let bytes_read = match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let have = partial_size + received;
                // A stall always counts against the retries, data or not:
                // the server stopped answering, and a mirror may not have.
                if is_stall(&e) {
                    return Err(AttemptError::Retry(
                        anyhow!(
                            "stalled: no data received for {} s (after {have} \
                             bytes)",
                            crate::utils::HTTP_STALL_TIMEOUT.as_secs()
                        ),
                        false
                    ));
                }
                return Err(AttemptError::Retry(
                    anyhow!("connection lost after {have} bytes: {e}"),
                    received > 0
                ));
            }
        };
        dest_file
            .write_all(buffer.get(..bytes_read).ok_or_else(|| {
                AttemptError::Fatal(anyhow!("buffer slice out of bounds"))
            })?)
            .map_err(fatal)?;
        received += bytes_read as u64;
        tell(partial_size + received)?;
    }

    // The body ended before the length the server announced: the connection
    // closed early. Resume the rest.
    if let Some(length) = body_length
        && received < length
    {
        return Err(AttemptError::Retry(
            anyhow!(
                "the connection closed after {} of {} bytes",
                partial_size + received,
                partial_size + length
            ),
            received > 0
        ));
    }
    Ok(())
}

/// Downloads a file from a URL with progress reporting.
///
/// No limit applies to how long the download takes as a whole: only a
/// stall (no data for [`crate::utils::HTTP_STALL_TIMEOUT`]) or a lost
/// connection fails an attempt, and the next attempt resumes from the bytes
/// already in `dest_path`. A connection lost after receiving data does not
/// use up the retry setting (up to a limit), so a flaky link still finishes;
/// a stall does, so callers move on to a mirror. So does a server that
/// answers that it is overloaded or restarting. At most [`download_jobs`]
/// downloads run at once from one host.
///
/// # Errors
///
/// Returns an error if the download fails after all retry attempts,
/// or if the destination file cannot be created.
pub fn download_file_with_progress(
    url: &str,
    dest_path: &Path,
    step: Option<&Step>,
    expected_size: Option<u64>
) -> Result<()> {
    if url.starts_with("http://") {
        let msg = format!("downloading over insecure HTTP: {url}");
        if step.is_none() {
            println!("{}: {}", "Warning:".yellow(), msg);
        }
    }
    let Some(step) = step else {
        let live = Live::new("Downloading", 0);
        let step = live.step(download_label(url));
        download_in(&step, url, dest_path, expected_size)?;
        drop(live);
        println!("Downloaded {}", download_label(url));
        return Ok(());
    };
    download_in(step, url, dest_path, expected_size)
}

/// Does the work of [`download_file_with_progress`], shown as `step`.
///
/// # Errors
///
/// Returns an error in the cases named there.
fn download_in(
    step: &Step,
    url: &str,
    dest_path: &Path,
    expected_size: Option<u64>
) -> Result<()> {
    let client = crate::utils::get_download_client()?;
    let _slot = HostSlot::acquire(url);
    let observer = Bar::new(step, expected_size);
    download_file_observed(client, url, dest_path, &observer, expected_size)
}

/// Like [`download_file_with_progress`], for programs with a window: tells
/// `observer` instead of the terminal, which can stop it, also while it
/// waits before another attempt. It uses `client`, and reads none of Zoi's
/// configuration.
///
/// # Errors
///
/// Returns an error if the download fails after all attempts or the file
/// cannot be written, and [`Stopped`] if the observer stopped it.
pub fn download_file_observed(
    client: &reqwest::blocking::Client,
    url: &str,
    dest_path: &Path,
    observer: &dyn Observer,
    expected_size: Option<u64>
) -> Result<()> {
    let max_attempts = get_download_retry_attempts();
    let mut attempt = 0u32;
    let mut progressing_retries = 0u32;
    loop {
        attempt += 1;
        match download_attempt(client, url, dest_path, observer, expected_size)
        {
            Ok(()) => break,
            Err(AttemptError::Fatal(e)) => return Err(e),
            Err(AttemptError::Busy(e, asked)) => {
                if attempt >= max_attempts {
                    return Err(e);
                }
                observer.message(format!("Download failed ({e}). Retrying..."));
                pause(
                    asked.unwrap_or_default() + retry_backoff(attempt),
                    observer
                )?;
            }
            Err(AttemptError::Retry(e, progressed)) => {
                // An attempt that got data is not held against the retry
                // setting: the link works, just not for long at a time.
                if progressed && progressing_retries < MAX_PROGRESSING_RETRIES {
                    progressing_retries += 1;
                    attempt -= 1;
                } else if attempt >= max_attempts {
                    return Err(anyhow!(
                        "Failed to download '{url}' after {} attempts: {e}",
                        attempt + progressing_retries
                    ));
                }
                observer.message(format!("Download failed ({e}). Retrying..."));
                pause(retry_backoff(attempt.max(1)), observer)?;
            }
        }
    }

    fs::remove_file(validator_path(dest_path)).ok();
    Ok(())
}

/// Waits before another attempt while `observer` goes on, asking it often
/// enough that stopping feels immediate.
fn pause(wait: Duration, observer: &dyn Observer) -> Result<()> {
    /// How long it sleeps between two questions.
    const STEP: Duration = Duration::from_millis(100);
    let mut left = wait;
    while !left.is_zero() {
        if observer.stopped() {
            return Err(Stopped.into());
        }
        let step = left.min(STEP);
        std::thread::sleep(step);
        left -= step;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{get_download_retry_attempts, set_download_retry_attempts};

    #[test]
    fn download_retry_attempts_are_clamped_to_minimum_one() {
        let previous = get_download_retry_attempts();
        set_download_retry_attempts(0);
        assert_eq!(get_download_retry_attempts(), 1);
        set_download_retry_attempts(previous);
    }

    #[test]
    fn download_retry_attempts_accept_positive_values() {
        let previous = get_download_retry_attempts();
        set_download_retry_attempts(7);
        assert_eq!(get_download_retry_attempts(), 7);
        set_download_retry_attempts(previous);
    }
}
