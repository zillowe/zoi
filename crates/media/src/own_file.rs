//! An image file the user has: is it a release that somebody signed?

use std::path::{Path, PathBuf};

use crate::image::{self, Digests, Looks};
use crate::job::Job;
use crate::release::{Listed, ReleaseId, Source};
use crate::{Error, SignedBy};

/// A file that was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnFile {
    /// Where it is.
    pub path: PathBuf,
    /// What its start tells.
    pub looks: Looks,
    /// Its checksums. What is written must have the same.
    pub digests: Digests,
    /// What is known of it.
    pub verdict: Verdict
}

/// What is known of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It is an image of a release, and the release is signed.
    Known {
        /// The distribution's name.
        distribution: String,
        /// The release.
        release: ReleaseId,
        /// The edition's name, if the file's name in the release says it.
        profile: Option<String>,
        /// Which signature was good.
        signed_by: SignedBy
    },
    /// It calls itself a distribution's, but is in none of its releases.
    Pretends {
        /// The distribution's name.
        distribution: String
    },
    /// It is in no release of a distribution known here.
    Unknown,
    /// The releases could not be compared, for the reason given.
    NotCompared(Error)
}

/// Looks at the file at `path`, makes its checksums and compares them with
/// the releases of `sources`.
///
/// # Errors
///
/// Returns an error if the file cannot be read or the job was stopped, and
/// [`Error::WrongSignature`] if it calls itself a distribution's whose list
/// is signed wrongly.
pub fn examine(
    sources: &[Source],
    path: &Path,
    job: &Job
) -> Result<OwnFile, Error> {
    let looks = image::look(path)?;
    let digests = image::digests(path, job)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let label = looks.label.clone().unwrap_or_default().to_lowercase();
    let verdict = compare(sources, &name, &label, &digests, job)?;
    Ok(OwnFile {
        path: path.to_path_buf(),
        looks,
        digests,
        verdict
    })
}

/// Which of `listed`, newest first, may have the file: the release in its
/// name, the newest, then those of the month in its label.
fn candidates<'a>(
    listed: &'a [Listed],
    name: &str,
    label: &str
) -> Vec<&'a Listed> {
    let named = listed
        .iter()
        .filter(|release| name.contains(release.id.as_str()))
        // 2026.12.21.1 also has 2026.12.21 in it.
        .max_by_key(|release| release.id.as_str().len());
    let of_month = listed.iter().filter(|release| {
        release.id.date().is_some_and(|date| {
            label.contains(&format!("{:04}{:02}", date.year(), date.month()))
        })
    });
    let mut all: Vec<&Listed> = Vec::new();
    for release in named.into_iter().chain(listed.first()).chain(of_month) {
        if all.iter().all(|other| other.id != release.id) {
            all.push(release);
        }
    }
    all
}

/// Compares `digests` with the releases of `sources`. `name` and `label` are
/// the file's, in lower case.
fn compare(
    sources: &[Source],
    name: &str,
    label: &str,
    digests: &Digests,
    job: &Job
) -> Result<Verdict, Error> {
    let mut pretends = None;
    let mut failed = None;
    for source in sources {
        let distribution = &source.distribution;
        let id = distribution.id.to_lowercase();
        let is_named = name.starts_with(&id) || label.starts_with(&id);
        let result = (|| {
            for listed in candidates(&source.list()?, name, label) {
                if job.is_stopped() {
                    return Err(Error::Cancelled);
                }
                let (sums, signed_by) = source.sums(listed)?;
                let found = sums
                    .into_iter()
                    .find(|(sha512, _)| *sha512 == digests.sha512);
                if let Some((_, file)) = found {
                    let profile = distribution
                        .image_pattern(listed.id.as_str())
                        .ok()
                        .and_then(|pattern| {
                            let id = pattern
                                .captures(&file)?
                                .name("profile")?
                                .as_str()
                                .to_string();
                            Some(
                                distribution
                                    .profile
                                    .iter()
                                    .find(|profile| profile.id == id)
                                    .map_or(id, |p| p.name.clone())
                            )
                        });
                    return Ok(Some(Verdict::Known {
                        distribution: distribution.name.clone(),
                        release: listed.id.clone(),
                        profile,
                        signed_by
                    }));
                }
            }
            Ok(None)
        })();
        match result {
            Ok(Some(known)) => return Ok(known),
            Ok(None) => {
                if is_named {
                    pretends = Some(distribution.name.clone());
                }
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e @ Error::WrongSignature { .. }) if is_named => {
                return Err(e);
            }
            Err(e) => failed = Some(e)
        }
    }
    Ok(match (pretends, failed) {
        (Some(distribution), _) => Verdict::Pretends { distribution },
        (None, Some(error)) => Verdict::NotCompared(error),
        (None, None) => Verdict::Unknown
    })
}
