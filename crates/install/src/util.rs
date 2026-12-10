use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use zoi_core::{cache, types, utils};
use zoi_db as db;

use crate::resolver::InstallNode;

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

/// Sends telemetry for a package installation event.
pub fn send_telemetry(
    event: &str,
    pkg: &types::Package,
    registry_handle: &str,
    install_type: Option<&str>
) {
    match zoi_telemetry::posthog_capture_event(
        event,
        pkg,
        env!("CARGO_PKG_VERSION"),
        registry_handle,
        install_type
    ) {
        Ok(true) => println!("{} telemetry queued", "Info:".green()),
        Ok(false) => (),
        Err(e) => eprintln!("{} telemetry failed: {}", "Warning:".yellow(), e)
    }
}

/// Displays important updates from the package metadata to the user.
///
/// # Errors
///
/// Returns an error if the user aborts the operation after being warned about
/// updates.
pub fn display_updates(pkg: &types::Package, yes: bool) -> Result<bool> {
    if let Some(updates) = &pkg.updates {
        if updates.is_empty() {
            return Ok(true);
        }
        println!("\n{}", "Important Updates:".bold().yellow());
        for update in updates {
            let type_str = match update.update_type {
                types::UpdateType::Change => "Change".blue(),
                types::UpdateType::Vulnerability => {
                    "Vulnerability".red().bold()
                }
                types::UpdateType::Update => "Update".green()
            };
            println!("  - [{}] {}", type_str, update.message);
        }

        if !utils::ask_for_confirmation("\nDo you want to continue?", yes) {
            return Ok(false);
        }
    }
    Ok(true)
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
/// is not a usable file name falls back to the host, so the progress bar still
/// says something useful.
fn download_label(url: &str) -> &str {
    get_filename_from_url(url).unwrap_or_else(|| {
        url.split("//")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or(url)
    })
}

/// Fetches the text content from a list of candidate URLs.
///
/// # Errors
///
/// Returns an error if the text content cannot be fetched from any of the
/// candidate URLs.
pub fn get_text_from_candidate_urls(
    urls: &[String],
    resource_name: &str
) -> Result<String> {
    let client = zoi_core::utils::get_http_client()?;
    let mut last_error = None;

    for candidate_url in urls {
        match client.get(candidate_url).send() {
            // An error page (GitLab answers a missing file with a JSON 404
            // body) is not the resource: try the next source.
            Ok(response) if !response.status().is_success() => {
                let status = response.status();
                last_error = Some(format!("{candidate_url} (HTTP {status})"));
            }
            Ok(response) => match response.text() {
                Ok(text) => return Ok(text),
                Err(e) => last_error = Some(format!("{candidate_url} ({e})"))
            },
            Err(e) => last_error = Some(format!("{candidate_url} ({e})"))
        }
    }

    Err(anyhow!(
        "Failed to fetch {} from any configured source: {}",
        resource_name,
        last_error
            .unwrap_or_else(|| "no candidate URLs were attempted".to_string())
    ))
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
        match zoi_core::config::read_config()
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
    /// Another attempt would fail the same way (an HTTP error status, the
    /// destination not writable).
    Fatal(anyhow::Error)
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
            zoi_core::utils::HTTP_STALL_TIMEOUT.as_secs()
        )
    } else {
        anyhow!("{error}")
    }
}

/// Makes one attempt at downloading `url` into `dest_path`, resuming a
/// partial file there when its recorded validator lets it.
fn download_attempt(
    client: &reqwest::blocking::Client,
    url: &str,
    dest_path: &Path,
    pb: &ProgressBar,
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
        pb.set_message(format!("Resuming download from byte {partial_size}"));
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
        return Err(AttemptError::Fatal(anyhow!(
            "Failed to download (HTTP {status}): {url}"
        )));
    }

    let body_length = response.content_length();
    let total_size = expected_size
        .unwrap_or_else(|| partial_size + body_length.unwrap_or(0));
    pb.set_length(total_size);
    pb.set_position(partial_size);
    pb.set_message(format!("Downloading {}", download_label(url)));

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
                            zoi_core::utils::HTTP_STALL_TIMEOUT.as_secs()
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
        pb.inc(bytes_read as u64);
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
/// stall (no data for [`zoi_core::utils::HTTP_STALL_TIMEOUT`]) or a lost
/// connection fails an attempt, and the next attempt resumes from the bytes
/// already in `dest_path`. A connection lost after receiving data does not
/// use up the retry setting (up to a limit), so a flaky link still finishes;
/// a stall does, so callers move on to a mirror. At most [`download_jobs`]
/// downloads run at once from one host.
///
/// # Errors
///
/// Returns an error if the download fails after all retry attempts,
/// if the destination file cannot be created, or if the progress bar fails.
pub fn download_file_with_progress(
    url: &str,
    dest_path: &Path,
    pb_override: Option<&ProgressBar>,
    expected_size: Option<u64>
) -> Result<()> {
    if url.starts_with("http://") {
        let msg = format!("downloading over insecure HTTP: {url}");
        if pb_override.is_none() {
            println!("{}: {}", "Warning:".yellow(), msg);
        }
    }

    let pb_style = ProgressStyle::default_bar()
        .template(
            "{spinner:.green} {msg:30.cyan.bold} [{bar:40.cyan/blue}] \
             {bytes}/{total_bytes} ({bytes_per_sec}, {elapsed_precise})"
        )?
        .progress_chars("=>-");

    let mut internal_pb = None;
    let pb = if let Some(p) = pb_override {
        p.set_style(pb_style.clone());
        p.set_length(expected_size.unwrap_or(0));
        p.set_message(format!("Downloading {}", download_label(url)));
        p
    } else {
        let p = ProgressBar::new(expected_size.unwrap_or(0));
        p.set_style(pb_style);
        p.set_message(format!("Downloading {}", download_label(url)));
        internal_pb = Some(p);
        internal_pb.as_ref().ok_or_else(|| {
            anyhow!("internal_pb should be set if not using pb_override")
        })?
    };

    let client = zoi_core::utils::get_download_client()?;
    let _slot = HostSlot::acquire(url);

    let max_attempts = get_download_retry_attempts();
    let mut attempt = 0u32;
    let mut progressing_retries = 0u32;
    loop {
        attempt += 1;
        match download_attempt(client, url, dest_path, pb, expected_size) {
            Ok(()) => break,
            Err(AttemptError::Fatal(e)) => return Err(e),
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
                pb.set_message(format!("Download failed ({e}). Retrying..."));
                zoi_core::utils::retry_backoff_sleep(attempt.max(1));
            }
        }
    }

    fs::remove_file(validator_path(dest_path)).ok();
    if let Some(p) = internal_pb {
        p.finish_and_clear();
        println!("Downloaded {}", download_label(url));
    }
    Ok(())
}

/// Whether a file matches an expected hex digest, without printing
/// anything. The algorithm is told by the digest's length (SHA-512 or
/// SHA-256).
///
/// # Errors
///
/// Returns an error if the digest length is unsupported or the file cannot
/// be read.
pub fn file_hash_matches(
    file_path: &Path,
    expected_hash: &str
) -> Result<bool> {
    let expected_clean = expected_hash.trim().to_lowercase();
    let algo = zoi_core::hash::HashAlgorithm::from_len(expected_clean.len())
        .ok_or_else(|| {
            anyhow!(
                "Unsupported hash length: {}. Expected 128 (SHA-512) or 64 \
                 (SHA-256).",
                expected_clean.len()
            )
        })?;
    let actual = zoi_core::hash::calculate_file_hash(file_path, algo)?;
    Ok(actual.trim().eq_ignore_ascii_case(&expected_clean))
}

/// Verifies the hash of a file against an expected hash.
///
/// # Errors
///
/// Returns an error if the hash algorithm is unsupported or if the hash
/// calculation fails.
pub fn verify_file_hash(
    file_path: &Path,
    expected_hash: &str,
    pb: Option<&ProgressBar>
) -> Result<bool> {
    let expected_clean = expected_hash.trim().to_lowercase();
    let Some(algo) =
        zoi_core::hash::HashAlgorithm::from_len(expected_clean.len())
    else {
        return Err(anyhow!(
            "Unsupported hash length: {}. Expected 128 (SHA-512) or 64 \
             (SHA-256).",
            expected_clean.len()
        ));
    };

    let actual_hash = zoi_core::hash::calculate_file_hash(file_path, algo)?;
    let actual_clean = actual_hash.trim().to_lowercase();

    let name = file_path.file_name().map_or_else(
        || file_path.display().to_string(),
        |n| n.to_string_lossy().to_string()
    );

    let result = actual_clean == expected_clean;
    if result {
        // Condensed output shows only failures.
        if !crate::installer::is_quiet() {
            let msg = format!(
                "{} Hash verified: {} ({})",
                "::".bold().blue(),
                name.cyan(),
                expected_clean.get(..12).unwrap_or_default().dimmed()
            );
            if let Some(p) = pb {
                p.println(msg);
            } else {
                println!("{msg}");
            }
        }
    } else {
        let mut msg = format!(
            "{} {}\n",
            "Hash verification failed:".red().bold(),
            name.cyan()
        );
        let _ = writeln!(msg, "  Expected: {}", expected_clean.yellow());
        let _ = writeln!(msg, "  Actual:   {}", actual_clean.cyan());
        let _ = write!(
            msg,
            "  Lengths:  Expected={}, Actual={}",
            expected_clean.len(),
            actual_clean.len()
        );

        if let Some(p) = pb {
            p.println(msg);
        } else {
            println!("{msg}");
        }
    }
    Ok(result)
}

/// Fetches a list of files from a remote registry.
///
/// # Errors
///
/// Returns an error if the list of files cannot be fetched from the remote
/// registry.
pub fn get_remote_file_list(url: &str) -> Result<Vec<String>> {
    if zoi_core::offline::is_offline() {
        return Ok(Vec::new());
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(url),
        "files list"
    )?;

    Ok(resp
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Fetches the expected hash for a file from a remote source.
///
/// # Errors
///
/// Returns an error if the expected hash cannot be fetched from the remote
/// source.
pub fn get_expected_hash(
    hash_url: &str,
    filename: Option<&str>
) -> Result<String> {
    if zoi_core::offline::is_offline() {
        return Ok(String::new());
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(hash_url),
        "hash file"
    )?;

    let is_valid_hash = |s: &str| {
        let len = s.len();
        (len == 128 || len == 64 || len == 32)
            && s.chars().all(|c| c.is_ascii_hexdigit())
    };

    if let Some(target_file) = filename {
        for line in resp.lines() {
            if line.contains(target_file) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(hash) = parts.iter().find(|&&p| is_valid_hash(p)) {
                    return Ok(hash.to_string());
                }
            }
        }
    }

    resp.split_whitespace()
        .find(|word| is_valid_hash(word))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("No checksum found in {hash_url}"))
}

/// Fetches the expected download and installed sizes for a package.
///
/// # Errors
///
/// Returns an error if the expected size cannot be fetched from the remote
/// source.
pub fn get_expected_size(size_url: &str) -> Result<(u64, u64)> {
    if zoi_core::offline::is_offline() {
        return Ok((0, 0));
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(size_url),
        "size file"
    )?;

    let mut download_size = 0;
    let mut installed_size = 0;
    let mut found_fields = false;

    for line in resp.lines() {
        if let Some((key, val)) = line.split_once(':')
            && let Ok(num) = val.trim().parse::<u64>()
        {
            match key.trim() {
                "down" => {
                    download_size = num;
                    found_fields = true;
                }
                "install" => {
                    installed_size = num;
                    found_fields = true;
                }
                _ => {}
            }
        }
    }

    if !found_fields && let Ok(num) = resp.trim().parse::<u64>() {
        download_size = num;
    }

    Ok((download_size, installed_size))
}

/// Resolves placeholders in a URL with actual values.
///
/// `{version}` is the upstream version, `{revision}` the package revision
/// and `{full_version}` the whole build, `[epoch_]version-revision`, as
/// archive file names carry it.
pub fn resolve_url_placeholders(
    url: &str,
    pkg_name: &str,
    repo: &str,
    version: zoi_core::version::FullVersion<'_>,
    platform: &str
) -> String {
    let (os, arch) = (
        platform.split('-').next().unwrap_or_default(),
        platform.split('-').nth(1).unwrap_or_default()
    );

    let id = if repo.is_empty() {
        pkg_name.to_string()
    } else {
        format!("{}.{}", repo.replace('/', "."), pkg_name)
    };

    let full_version = zoi_core::version::file_version(
        version.epoch,
        version.version,
        version.revision
    );
    url.replace("{os}", os)
        .replace("{arch}", arch)
        .replace("{full_version}", &full_version)
        .replace("{revision}", version.revision)
        .replace("{version}", version.version)
        .replace("{repo}", repo)
        .replace("{name}", pkg_name)
        .replace("{id}", &id)
        .replace("{platform}", platform)
}

/// Finds prebuilt info for a package in the registry.
///
/// # Errors
///
/// Returns an error if the database root or repository configuration cannot be
/// read.
pub fn find_registry_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str,
    is_source: bool
) -> Result<Option<types::PrebuiltInfo>> {
    let platform = zoi_core::utils::get_platform()?;

    let repo_config =
        if zoi_core::utils::is_mini_mode() && registry_handle == "zoidberg" {
            zoi_resolver::mini_resolve::fetch_registry_config().ok()
        } else {
            // Where resolution finds the registry: on a sysroot that is
            // still empty, the host's synced copy. The target's own
            // (missing) one made every archive look unpublished.
            let repo_db_path =
                zoi_resolver::resolve::registry_dir(registry_handle)?;
            zoi_core::config::read_repo_config(&repo_db_path).ok()
        };

    let version =
        zoi_core::version::FullVersion::new(pkg.epoch, version, &pkg.revision);

    if let Some(repo_config) = repo_config {
        let main_type = if is_source { "source-main" } else { "main" };
        let mirror_type = if is_source { "source-mirror" } else { "mirror" };

        let mut pkg_links_to_try = Vec::new();
        if let Some(main_pkg) =
            repo_config.pkg.iter().find(|p| p.link_type == main_type)
        {
            pkg_links_to_try.push(main_pkg.clone());
        }
        pkg_links_to_try.extend(
            repo_config
                .pkg
                .iter()
                .filter(|p| p.link_type == mirror_type)
                .cloned()
        );

        let mut links = pkg_links_to_try.into_iter();
        if let Some(pkg_link) = links.next() {
            let info = info_from_link(
                &pkg_link, pkg, version, &platform, is_source, false
            );
            let legacy = info_from_link(
                &pkg_link, pkg, version, &platform, is_source, true
            );
            let use_legacy = legacy.final_url != info.final_url
                && uses_legacy_name(&info, &legacy);
            let mut info = if use_legacy { legacy } else { info };
            // The mirrors hold the archive under the name the main link
            // turned out to publish it under. Its hash, signature, size and
            // file list stay the main link's: a mirror only serves the
            // bytes, and they are checked against those.
            info.mirror_urls = links
                .map(|link| {
                    info_from_link(
                        &link, pkg, version, &platform, is_source, use_legacy
                    )
                    .final_url
                })
                .filter(|url| *url != info.final_url)
                .collect();
            return Ok(Some(info));
        }
    }

    Ok(None)
}

/// Whether the archive at `info` is known to be missing, asked once per
/// process for each archive.
pub(crate) fn archive_missing_cached(info: &types::PrebuiltInfo) -> bool {
    static MISSING: LazyLock<Mutex<HashMap<String, bool>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let key = info
        .hash_url
        .clone()
        .unwrap_or_else(|| info.final_url.clone());
    if let Some(missing) =
        MISSING.lock().ok().and_then(|m| m.get(&key).copied())
    {
        return missing;
    }
    let missing = crate::published::archive_missing(info);
    if let Ok(mut m) = MISSING.lock() {
        m.insert(key, missing);
    }
    missing
}

/// Falls back to the names registries published under before builds carried
/// their revision, `{name}-{version}-…`, when the full-version archive is
/// not published but the old one is. Builds move to the new names as they
/// are rebuilt.
///
/// Only a 404 counts as missing, so offline or on network errors the
/// full-version names are kept.
fn uses_legacy_name(
    info: &types::PrebuiltInfo,
    legacy: &types::PrebuiltInfo
) -> bool {
    !zoi_core::offline::is_offline()
        && archive_missing_cached(info)
        && !archive_missing_cached(legacy)
}

/// The archive URLs a registry link names for a package. `legacy` uses the
/// plain version where the link (or the default file name) has the full
/// version.
fn info_from_link(
    pkg_link: &types::PkgLink,
    pkg: &types::Package,
    version: zoi_core::version::FullVersion<'_>,
    platform: &str,
    is_source: bool,
    legacy: bool
) -> types::PrebuiltInfo {
    let extension = if is_source { ".zsa" } else { ".zpa" };
    let full_version = if legacy {
        version.version.to_string()
    } else {
        zoi_core::version::file_version(
            version.epoch,
            version.version,
            version.revision
        )
    };
    let resolve = |template: &str| -> String {
        let template = if legacy {
            template.replace("{full_version}", "{version}")
        } else {
            template.to_string()
        };
        resolve_url_placeholders(
            &template, &pkg.name, &pkg.repo, version, platform
        )
    };
    let final_url_base = resolve(&pkg_link.url);

    let sub_opt = if is_source {
        None
    } else {
        pkg.sub_package.as_deref().or_else(|| {
            if pkg
                .sub_packages
                .as_ref()
                .is_some_and(|subs| !subs.is_empty())
            {
                pkg.main_subs
                    .as_ref()
                    .and_then(|ms| ms.first().map(String::as_str))
                    .or(Some("main"))
            } else {
                None
            }
        })
    };

    let adjust_sub = |url: String| -> String {
        if let Some(sub) = sub_opt {
            url.replace(".zpa", &format!(".{sub}.zpa"))
        } else {
            url
        }
    };

    let final_url = if final_url_base.ends_with(extension) {
        adjust_sub(final_url_base)
    } else {
        let archive_filename = if is_source {
            format!("{}-{}{}", pkg.name, full_version, extension)
        } else if let Some(sub) = sub_opt {
            format!(
                "{}-{}-{}.{}{}",
                pkg.name, full_version, platform, sub, extension
            )
        } else {
            format!("{}-{}-{}{}", pkg.name, full_version, platform, extension)
        };
        format!(
            "{}/{}",
            final_url_base.trim_end_matches('/'),
            archive_filename
        )
    };

    let pgp_url = Some(pkg_link.pgp.as_ref().map_or_else(
        || format!("{final_url}.sig"),
        |url| adjust_sub(resolve(url))
    ));
    let hash_url = pkg_link.hash.as_ref().map(|url| adjust_sub(resolve(url)));
    let size_url = pkg_link.size.as_ref().map(|url| adjust_sub(resolve(url)));
    let files_url = pkg_link.files.as_ref().map(|url| adjust_sub(resolve(url)));

    types::PrebuiltInfo {
        final_url,
        pgp_url,
        hash_url,
        size_url,
        files_url,
        mirror_urls: Vec::new()
    }
}

/// Every URL an archive can be downloaded from, in the order to try them:
/// the registry's main link, its `mirror` links, then the configured
/// `cache_mirrors`. A download that fails or stalls moves on to the next.
pub fn archive_candidate_urls(info: &types::PrebuiltInfo) -> Vec<String> {
    let mut urls = vec![info.final_url.clone()];
    urls.extend(info.mirror_urls.iter().cloned());
    for url in cache::mirror_candidate_urls(&info.final_url)
        .into_iter()
        .skip(1)
    {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// Finds prebuilt info for a prebuilt package.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_prebuilt_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> Result<Option<types::PrebuiltInfo>> {
    find_registry_info_for_package(pkg, registry_handle, version, false)
}

/// Finds info for a source bundle package.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_source_bundle_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> Result<Option<types::PrebuiltInfo>> {
    find_registry_info_for_package(pkg, registry_handle, version, true)
}

/// Finds delta patch info for upgrading from one version to another.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info(
    pkg: &types::Package,
    registry_handle: &str,
    _from_version: &str,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let platform = zoi_core::utils::get_platform()?;
    let to_version = zoi_core::version::FullVersion::new(
        pkg.epoch,
        to_version,
        &pkg.revision
    );

    let repo_config =
        if zoi_core::utils::is_mini_mode() && registry_handle == "zoidberg" {
            zoi_resolver::mini_resolve::fetch_registry_config().ok()
        } else {
            // Where resolution finds the registry: on a sysroot that is
            // still empty, the host's synced copy. The target's own
            // (missing) one made every archive look unpublished.
            let repo_db_path =
                zoi_resolver::resolve::registry_dir(registry_handle)?;
            zoi_core::config::read_repo_config(&repo_db_path).ok()
        };

    if let Some(repo_config) = repo_config {
        let mut delta_links_to_try = Vec::new();
        // Try "main" type first, then "mirror"
        if let Some(main_delta) =
            repo_config.delta.iter().find(|d| d.link_type == "main")
        {
            delta_links_to_try.push(main_delta.clone());
        }
        delta_links_to_try.extend(
            repo_config
                .delta
                .iter()
                .filter(|d| d.link_type == "mirror")
                .cloned()
        );

        if let Some(delta_link) = delta_links_to_try.into_iter().next() {
            // Delta URLs are expected to contain {name}, {version} placeholders
            // The version in the URL refers to the "to" version (target
            // version)
            let sub_opt = pkg.sub_package.as_deref().or_else(|| {
                if pkg
                    .sub_packages
                    .as_ref()
                    .is_some_and(|subs| !subs.is_empty())
                {
                    pkg.main_subs
                        .as_ref()
                        .and_then(|ms| ms.first().map(String::as_str))
                        .or(Some("main"))
                } else {
                    None
                }
            });

            let adjust_sub = |url: String| -> String {
                if let Some(sub) = sub_opt {
                    url.replace(".zdelta", &format!(".{sub}.zdelta"))
                } else {
                    url
                }
            };

            let final_url = adjust_sub(resolve_url_placeholders(
                &delta_link.url,
                &pkg.name,
                &pkg.repo,
                to_version,
                &platform
            ));

            let pgp_url = Some(delta_link.pgp.as_ref().map_or_else(
                || format!("{final_url}.sig"),
                |url| {
                    adjust_sub(resolve_url_placeholders(
                        url, &pkg.name, &pkg.repo, to_version, &platform
                    ))
                }
            ));
            let hash_url = delta_link.hash.as_ref().map(|url| {
                adjust_sub(resolve_url_placeholders(
                    url, &pkg.name, &pkg.repo, to_version, &platform
                ))
            });
            let size_url = delta_link.size.as_ref().map(|url| {
                adjust_sub(resolve_url_placeholders(
                    url, &pkg.name, &pkg.repo, to_version, &platform
                ))
            });

            return Ok(Some(types::DeltaInfo {
                final_url,
                pgp_url,
                hash_url,
                size_url
            }));
        }
    }

    Ok(None)
}

/// Finds delta patch info for one upgrade step of an install node, from
/// `base_version` to `to_version`.
///
/// `to_version` is the version this particular step produces. In a
/// multi-step chain it is an intermediate version rather than the node's
/// final target, and the delta URL is keyed by it.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info_for_node(
    node: &InstallNode,
    base_version: &str,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() && node.sub_package.is_some() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    find_delta_info(&pkg, &node.registry_handle, base_version, to_version)
}

/// Finds prebuilt info for an install node.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_prebuilt_info(
    node: &InstallNode
) -> Result<Option<types::PrebuiltInfo>> {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() && node.sub_package.is_some() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    find_prebuilt_info_for_package(&pkg, &node.registry_handle, &node.version)
}

/// Finds source bundle info for an install node.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_source_bundle_info(
    node: &InstallNode
) -> Result<Option<types::PrebuiltInfo>> {
    find_source_bundle_info_for_package(
        &node.pkg,
        &node.registry_handle,
        &node.version
    )
}

/// Gets the expected download and installed sizes for a package.
pub fn get_package_sizes(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> (u64, u64) {
    let download_size = pkg.archive_size.unwrap_or(0);
    let installed_size = pkg.installed_size.unwrap_or(0);

    if download_size > 0 && installed_size > 0 {
        return (download_size, installed_size);
    }

    if let Ok(Some((db_down, db_inst))) = db::get_package_sizes_from_db(
        registry_handle,
        &pkg.name,
        pkg.sub_package.as_deref()
    ) {
        return (db_down, db_inst);
    }

    match find_prebuilt_info_for_package(pkg, registry_handle, version) {
        Ok(Some(info)) => {
            if let Some(size_url) = &info.size_url {
                // An unpublished archive has no size file either; the
                // install command reports it as unpublished instead of
                // warning about the size file.
                if zoi_core::offline::is_offline()
                    || archive_missing_cached(&info)
                {
                    (download_size, installed_size)
                } else {
                    get_expected_size(size_url).unwrap_or_else(|e| {
                        eprintln!(
                            "Warning: could not fetch size for {}: {}. \
                             Falling back to metadata.",
                            pkg.name, e
                        );
                        (download_size, installed_size)
                    })
                }
            } else {
                (download_size, installed_size)
            }
        }
        _ => (download_size, installed_size)
    }
}

#[cfg(test)]
mod tests {
    use zoi_core::types;

    use super::{
        archive_candidate_urls, get_download_retry_attempts, info_from_link,
        set_download_retry_attempts
    };

    #[test]
    fn legacy_names_use_the_plain_version() {
        let base = "https://example.org/{id}/{full_version}";
        let link = types::PkgLink {
            link_type: "main".to_string(),
            url: base.to_string(),
            pgp: None,
            hash: Some(format!("{base}/{{name}}-{{full_version}}.zpa.hash")),
            size: None,
            files: None
        };
        let pkg = types::Package {
            name: "tool".to_string(),
            repo: "core".to_string(),
            version: Some("1.2.0".to_string()),
            revision: "3".to_string(),
            ..Default::default()
        };
        let version = zoi_core::version::FullVersion::new(1, "1.2.0", "3");

        let info =
            info_from_link(&link, &pkg, version, "linux-amd64", false, false);
        assert_eq!(
            info.final_url,
            "https://example.org/core.tool/1_1.2.0-3/\
             tool-1_1.2.0-3-linux-amd64.zpa"
        );
        assert_eq!(
            info.hash_url.as_deref(),
            Some("https://example.org/core.tool/1_1.2.0-3/tool-1_1.2.0-3.zpa.hash")
        );

        let legacy =
            info_from_link(&link, &pkg, version, "linux-amd64", false, true);
        assert_eq!(
            legacy.final_url,
            "https://example.org/core.tool/1.2.0/tool-1.2.0-linux-amd64.zpa"
        );
        assert_eq!(
            legacy.hash_url.as_deref(),
            Some("https://example.org/core.tool/1.2.0/tool-1.2.0.zpa.hash")
        );
    }

    #[test]
    fn archive_candidates_try_the_main_link_then_its_mirrors() {
        let info = types::PrebuiltInfo {
            final_url: "https://main.example/a.zpa".to_string(),
            pgp_url: None,
            hash_url: None,
            size_url: None,
            files_url: None,
            mirror_urls: vec![
                "https://one.example/a.zpa".to_string(),
                "https://two.example/a.zpa".to_string(),
            ]
        };
        let urls = archive_candidate_urls(&info);
        assert_eq!(
            urls.get(..3),
            Some(
                &[
                    "https://main.example/a.zpa".to_string(),
                    "https://one.example/a.zpa".to_string(),
                    "https://two.example/a.zpa".to_string()
                ][..]
            )
        );
    }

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
