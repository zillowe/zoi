//! Downloading an image, and keeping the last good one of every edition.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use zoi_core::download::{Observer, Stopped, download_file_observed};

use crate::job::{Job, Step};
use crate::release::Image;
use crate::web::{self, Web};
use crate::{Error, image};

/// What stays free on the disk beside the image.
const SPARE: u64 = 200_000_000;

/// Only one image is downloaded at a time. One that was stopped may still
/// wait for the network, and must not write into the same file as the next.
static DOWNLOADING: Mutex<()> = Mutex::new(());

/// The folder with the downloaded images:
/// `DISTRIBUTION/PROFILE-ARCH/FILE.iso`.
#[derive(Debug, Clone)]
pub struct Cache {
    /// The folder. Nothing else may be in it.
    dir: PathBuf
}

/// Watches a download for a [`Job`].
struct Watch<'a> {
    /// The job.
    job: &'a Job,
    /// The most bytes the image may have.
    limit: Option<u64>
}

impl Watch<'_> {
    /// Whether the server sent more than the image has.
    fn is_too_much(&self) -> bool {
        self.limit
            .is_some_and(|limit| self.job.progress().done > limit)
    }
}

impl Observer for Watch<'_> {
    fn progress(&self, done: u64, total: u64) {
        self.job.done_of(done, total);
    }

    fn message(&self, _text: String) {}

    fn stopped(&self) -> bool {
        self.job.is_stopped() || self.is_too_much()
    }
}

/// Deletes the file at `path`, if there is one.
fn remove(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(Error::file(path, &e))
        }
        _ => Ok(())
    }
}

/// Deletes the unfinished download at `part`, with what is kept beside it
/// for resuming it.
fn discard(part: &Path) -> Result<(), Error> {
    let mut beside = part.as_os_str().to_owned();
    beside.push(".validator");
    remove(Path::new(&beside))?;
    remove(part)
}

impl Cache {
    /// The images in `dir`.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder for `image` of `distribution`.
    fn dir_of(&self, distribution: &str, image: &Image) -> PathBuf {
        self.dir
            .join(distribution)
            .join(format!("{}-{}", image.profile, image.arch))
    }

    /// Whether `image` was downloaded before. It is checked again before it
    /// is used.
    #[must_use]
    pub fn has(&self, distribution: &str, image: &Image) -> bool {
        fs::metadata(self.dir_of(distribution, image).join(&image.file))
            .is_ok_and(|meta| image.size.is_none_or(|size| meta.len() == size))
    }

    /// The bytes all images use, also those not finished.
    #[must_use]
    pub fn size(&self) -> u64 {
        /// The bytes in `dir`.
        fn of(dir: &Path) -> u64 {
            fs::read_dir(dir).map_or(0, |entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let kind = entry.file_type().ok()?;
                        Some(if kind.is_dir() {
                            of(&entry.path())
                        } else {
                            entry.metadata().ok()?.len()
                        })
                    })
                    .sum()
            })
        }
        of(&self.dir)
    }

    /// Deletes all images.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be deleted.
    pub fn clear(&self) -> Result<(), Error> {
        let _one = DOWNLOADING.lock().unwrap_or_else(PoisonError::into_inner);
        match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::file(&self.dir, &e))
            }
            _ => Ok(())
        }
    }

    /// Gets `image` of `distribution`: the one downloaded before if it still
    /// has the right checksum, else from the server. What a stopped download
    /// left is used.
    ///
    /// Returns where it is. Its checksum was right a moment ago; that of
    /// what is written to a drive is checked again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongChecksum`] if it is not the image, which is
    /// deleted then, [`Error::Cancelled`] if the job was stopped, and an
    /// error if there is no space or no connection.
    pub fn get(
        &self,
        web: &Web,
        distribution: &str,
        image: &Image,
        job: &Job
    ) -> Result<PathBuf, Error> {
        let _one = DOWNLOADING.lock().unwrap_or_else(PoisonError::into_inner);
        if job.is_stopped() {
            return Err(Error::Cancelled);
        }
        let dir = self.dir_of(distribution, image);
        fs::create_dir_all(&dir).map_err(|e| Error::file(&dir, &e))?;
        let path = dir.join(&image.file);
        if self.has(distribution, image) {
            if image::has_sha512(&path, &image.sha512, job)? {
                return Ok(path);
            }
            remove(&path)?;
        }

        let part = dir.join(format!("{}.part", image.file));
        let wrong = || Error::WrongChecksum {
            file: image.file.clone()
        };
        let mut last = Error::Unreachable {
            host: distribution.to_string(),
            detail: "the image has no address".to_string()
        };
        for url in &image.urls {
            match fetch(web, url, &part, image, job) {
                Ok(()) => {}
                Err(e @ Error::Unreachable { .. }) => {
                    last = e;
                    continue;
                }
                Err(e) => return Err(e)
            }
            if !image::has_sha512(&part, &image.sha512, job)? {
                discard(&part)?;
                last = wrong();
                continue;
            }
            fs::rename(&part, &path).map_err(|e| Error::file(&path, &e))?;
            keep_only(&dir, &path);
            return Ok(path);
        }
        Err(last)
    }
}

/// Downloads `url` into `part`, going on where an earlier download stopped.
fn fetch(
    web: &Web,
    url: &str,
    part: &Path,
    image: &Image,
    job: &Job
) -> Result<(), Error> {
    let there = fs::metadata(part).map_or(0, |meta| meta.len());
    if let Some(size) = image.size {
        if there == size {
            // It was stopped while its checksum was made.
            return Ok(());
        }
        let needed = size.saturating_sub(there) + SPARE;
        let dir = part.parent().unwrap_or(part);
        if let Ok(free) = zoi_core::utils::available_space(dir)
            && free < needed
        {
            return Err(Error::NoSpace { needed, free });
        }
    }
    job.begin(Step::Downloading, image.size.unwrap_or(0));
    let watch = Watch {
        job,
        limit: image.size
    };
    download_file_observed(web.client(), url, part, &watch, image.size).map_err(
        |e| {
            if e.is::<Stopped>() {
                if job.is_stopped() {
                    return Error::Cancelled;
                }
                // More than the image has: it is something else.
                discard(part).ok();
                return Error::WrongChecksum {
                    file: image.file.clone()
                };
            }
            match e.downcast_ref::<std::io::Error>() {
                Some(error) => Error::file(part, error),
                None => Error::Unreachable {
                    host: web::host(url),
                    detail: format!("{e:#}")
                }
            }
        }
    )
}

/// Deletes everything in `dir` but `path`: the edition's older images.
/// Failing to only costs space.
fn keep_only(dir: &Path, path: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.path() != path {
            fs::remove_file(entry.path()).ok();
        }
    }
}
