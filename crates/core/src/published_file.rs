//! Files a registry publishes outside its tree and names from it by their
//! digest: file lists, the list of older builds, the `AppStream` catalog and
//! its icons.
//!
//! What the synced tree says about such a file is what is trusted; the file
//! may come from anywhere. Fetched ones are kept in Zoi's cache by their
//! digest, one of each kind per registry, so they are there offline too.

use std::fs;
use std::io::Read as _;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::retry::{Failure, Policy, Retries};
use crate::{offline, utils};

/// Where such a file is, and what it has to be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedFile {
    /// A URL or an absolute local path.
    pub location: String,
    /// SHA-512 of the file (hex).
    pub sha512: String,
    /// Size of the file in bytes.
    pub size: u64
}

impl PublishedFile {
    /// Whether it is fetched over HTTP(S) rather than read from disk.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        self.location.starts_with("http://")
            || self.location.starts_with("https://")
    }

    /// Whether `bytes` are its content.
    fn is(&self, bytes: &[u8]) -> bool {
        let digest = format!("sha512-{}", self.sha512);
        u64::try_from(bytes.len()).ok() == Some(self.size)
            && crate::hash::bytes_match_digest(bytes, &digest)
    }

    /// Reads it, at most `max` bytes, checking its size and digest.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be fetched or read, or does not match.
    pub fn fetch(&self, max: u64) -> Result<Vec<u8>> {
        self.fetch_with(max, &Retries::new(Policy::ONCE))
    }

    /// [`Self::fetch`], asking the server again as `retries` allows.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be fetched or read, or does not match.
    pub fn fetch_with(&self, max: u64, retries: &Retries) -> Result<Vec<u8>> {
        if self.size > max {
            return Err(anyhow!(
                "{} is {} bytes, more than the {max} accepted",
                self.location,
                self.size
            ));
        }
        let limit = self.size;
        let bytes = if self.is_remote() {
            if offline::is_offline() {
                return Err(anyhow!("Zoi is offline"));
            }
            // Errors name the server, not the whole URL: the URL is long
            // and says nothing the user can act on.
            let host = reqwest::Url::parse(&self.location)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string))
                .unwrap_or_else(|| self.location.clone());
            let client = utils::get_http_client()?;
            retries.run(|| {
                let response =
                    client.get(&self.location).send().map_err(|e| {
                        let error = anyhow!(
                            "could not reach {host}: {}",
                            root_cause(&e)
                        );
                        Failure::silent(&e, error)
                    })?;
                if !response.status().is_success() {
                    let error =
                        anyhow!("{host} answered {}", response.status());
                    return Err(Failure::status(&response, error));
                }
                let mut bytes = Vec::new();
                response.take(limit + 1).read_to_end(&mut bytes).map_err(
                    |e| Failure::Silent {
                        timed_out: e.kind() == std::io::ErrorKind::TimedOut,
                        error: e.into()
                    }
                )?;
                Ok(bytes)
            })?
        } else {
            let mut bytes = Vec::new();
            fs::File::open(&self.location)?
                .take(limit + 1)
                .read_to_end(&mut bytes)?;
            bytes
        };
        if !self.is(&bytes) {
            return Err(anyhow!(
                "{} does not match the digest the registry gives",
                self.location
            ));
        }
        Ok(bytes)
    }
}

/// The innermost cause of `error`: for a failed request, what actually went
/// wrong (`Connection refused`, a DNS failure), without the URL the
/// outermost error repeats.
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// One kind of such files, as they are kept in the cache.
#[derive(Debug, Clone, Copy)]
pub struct Kind {
    /// What they are called to the user (`file lists`).
    pub what: &'static str,
    /// Their directory in Zoi's cache.
    pub dir: &'static str,
    /// What their names end in, after the digest.
    pub suffix: &'static str,
    /// The largest one accepted, in bytes.
    pub max: u64
}

impl Kind {
    /// The cache directory for registry `handle`: `<cache>/<dir>/<handle>`,
    /// or a digest of the handle when it is not a plain name.
    fn cache_dir(self, handle: &str) -> Option<PathBuf> {
        let plain = !handle.is_empty()
            && !handle.starts_with('.')
            && handle.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
            });
        let name = if plain {
            handle.to_string()
        } else {
            let digest = crate::hash::bytes_digest(handle.as_bytes());
            let hex = digest.trim_start_matches("sha512-");
            hex.get(..32).unwrap_or(hex).to_string()
        };
        let root = crate::cache::get_cache_root().ok()?;
        Some(root.join(self.dir).join(name))
    }

    /// The cached copy of `file`, named by its digest.
    fn cache_path(self, handle: &str, file: &PublishedFile) -> Option<PathBuf> {
        // The digest names the copy: it must be one, not a path.
        if file.sha512.is_empty()
            || !file.sha512.chars().all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
        Some(
            self.cache_dir(handle)?
                .join(format!("{}{}", file.sha512, self.suffix))
        )
    }

    /// `file` from the cache, when it was fetched before and still is what
    /// it has to be. A copy that is not is removed.
    fn cached(self, handle: &str, file: &PublishedFile) -> Option<Vec<u8>> {
        let path = self.cache_path(handle, file)?;
        let bytes = fs::read(&path).ok()?;
        if file.is(&bytes) {
            return Some(bytes);
        }
        let _ = fs::remove_file(&path);
        None
    }

    /// Whether `file` can be read without the network.
    #[must_use]
    pub fn is_here(self, handle: &str, file: &PublishedFile) -> bool {
        !file.is_remote()
            || self
                .cache_path(handle, file)
                .is_some_and(|path| path.is_file())
    }

    /// Keeps `bytes`, the content of `file`, in the cache, in place of the
    /// one of registry `handle` before. A failure only means it is fetched
    /// again next time.
    fn keep(self, handle: &str, file: &PublishedFile, bytes: &[u8]) {
        let Some(path) = self.cache_path(handle, file) else {
            return;
        };
        let Some(dir) = path.parent() else {
            return;
        };
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.path() != path {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = crate::atomic::write(&path, bytes, 0o644);
    }

    /// `file` of registry `handle`: from the cache when it was fetched
    /// before, else read (fetched, saying so, and cached when it is
    /// published at a URL). Offline, only the cache is used.
    ///
    /// # Errors
    ///
    /// Returns an error if it is neither cached nor can be fetched, or does
    /// not match its digest.
    pub fn read(self, handle: &str, file: &PublishedFile) -> Result<Vec<u8>> {
        if !file.is_remote() {
            return file.fetch(self.max);
        }
        if let Some(bytes) = self.cached(handle, file) {
            return Ok(bytes);
        }
        if offline::is_offline() {
            return Err(anyhow!(
                "Zoi is offline, and it was not fetched before"
            ));
        }
        eprintln!(
            "{} Fetching the {} of registry '{handle}'...",
            colored::Colorize::blue(colored::Colorize::bold("::")),
            self.what
        );
        let bytes = file.fetch(self.max)?;
        self.keep(handle, file, &bytes);
        Ok(bytes)
    }
}
