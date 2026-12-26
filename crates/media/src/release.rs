//! A distribution's releases: which there are, checked, and which to offer.

use std::cmp::Ordering;
use std::fmt;

use jiff::civil::Date;
use serde::Deserialize;

use crate::checks::{SignedBy, Trust};
use crate::distribution::{Distribution, is_plain_name};
use crate::web::{Answer, Web};
use crate::{Error, web};

/// The most a signed file may be.
const MAX_FILE: u64 = 1024 * 1024;

/// The most the server's list of releases may be.
const MAX_LIST: u64 = 8 * 1024 * 1024;

/// How many of the newest releases are looked at.
const LOOKED_AT: usize = 10;

/// A release's name, such as `2026.12.21` or `2026.12.21.1`, compared by its
/// numbers.
#[derive(Debug, Clone)]
pub struct ReleaseId {
    /// As it is written.
    text: String,
    /// Its numbers.
    numbers: Vec<u32>
}

impl ReleaseId {
    /// Reads numbers with dots between them.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let numbers = text
            .split('.')
            .map(|part| part.parse().ok())
            .collect::<Option<Vec<u32>>>()?;
        Some(Self {
            text: text.to_string(),
            numbers
        })
    }

    /// The day its first three numbers name.
    #[must_use]
    pub fn date(&self) -> Option<Date> {
        let [year, month, day, ..] = self.numbers.as_slice() else {
            return None;
        };
        Date::new(
            i16::try_from(*year).ok()?,
            i8::try_from(*month).ok()?,
            i8::try_from(*day).ok()?
        )
        .ok()
    }

    /// As it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for ReleaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq for ReleaseId {
    fn eq(&self, other: &Self) -> bool {
        self.numbers == other.numbers
    }
}

impl Eq for ReleaseId {}

impl PartialOrd for ReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers)
    }
}

/// An image of a release that can be written to a drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Its name.
    pub file: String,
    /// Where it is, best first. Only its checksum says that what is there is
    /// the image.
    pub urls: Vec<String>,
    /// The edition, by its id.
    pub profile: String,
    /// The computers it is for, by their id.
    pub arch: String,
    /// Its size in bytes, when the signed files say it.
    pub size: Option<u64>,
    /// Its SHA-512 checksum, from a signed file.
    pub sha512: String,
    /// The size of drive to recommend.
    pub min_drive: u64
}

/// A release whose signature was good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Its name.
    pub id: ReleaseId,
    /// Its version, for people.
    pub version: String,
    /// The day it was made.
    pub date: Option<Date>,
    /// Its channel, such as `beta`.
    pub channel: String,
    /// Its images.
    pub images: Vec<Image>,
    /// Which signature was good.
    pub signed_by: SignedBy
}

impl Release {
    /// The image for `profile` and `arch`.
    #[must_use]
    pub fn image(&self, profile: &str, arch: &str) -> Option<&Image> {
        self.images
            .iter()
            .find(|image| image.profile == profile && image.arch == arch)
    }

    /// How many days old it is `today`.
    #[must_use]
    pub fn age(&self, today: Date) -> Option<i32> {
        Some(self.date?.until(today).ok()?.get_days().max(0))
    }
}

/// The releases to offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offers {
    /// The one to suggest: the newest of the best channel that has one.
    pub best: Release,
    /// The others, newest first.
    pub others: Vec<Release>
}

impl Offers {
    /// All of them.
    pub fn all(&self) -> impl Iterator<Item = &Release> {
        std::iter::once(&self.best).chain(&self.others)
    }

    /// The release called `id`.
    #[must_use]
    pub fn get(&self, id: &ReleaseId) -> Option<&Release> {
        self.all().find(|release| release.id == *id)
    }
}

/// A release in the server's list, of which nothing is checked.
#[derive(Debug, Clone)]
pub(crate) struct Listed {
    /// The release, from its tag.
    pub(crate) id: ReleaseId,
    /// Its files: names and addresses.
    files: Vec<(String, String)>
}

/// A release, as GitLab lists it.
#[derive(Debug, Deserialize)]
struct GitLabRelease {
    /// Its tag.
    tag_name: String,
    /// Whether its day is still to come.
    #[serde(default)]
    upcoming_release: bool,
    /// Its files.
    #[serde(default)]
    assets: GitLabAssets
}

/// A release's files, as GitLab lists them.
#[derive(Debug, Default, Deserialize)]
struct GitLabAssets {
    /// The files that are linked.
    #[serde(default)]
    links: Vec<GitLabLink>
}

/// A file, as GitLab lists it.
#[derive(Debug, Deserialize)]
struct GitLabLink {
    /// Its name.
    name: String,
    /// Its address.
    url: String
}

/// A release's manifest, `release.json`. Fields it does not know are
/// ignored, as the format asks for.
#[derive(Debug, Deserialize)]
struct Manifest {
    /// The version of the format: 1.
    schema: u32,
    /// The distribution.
    id: String,
    /// The version, for people.
    version: String,
    /// The release.
    release: String,
    /// The day.
    date: String,
    /// The channel.
    channel: String,
    /// The images, read one by one: one of an unknown type may look
    /// different.
    images: Vec<serde_json::Value>
}

/// An ISO in a [`Manifest`].
#[derive(Debug, Deserialize)]
struct ManifestImage {
    /// The edition.
    profile: String,
    /// The computers.
    arch: String,
    /// Its name.
    file: String,
    /// Its address.
    url: String,
    /// Its size.
    size: u64,
    /// Its checksum.
    sha512: String,
    /// The size of drive to recommend.
    #[serde(default)]
    min_usb_size: u64
}

/// A distribution with its server and its keys.
#[derive(Debug, Clone)]
pub struct Source {
    /// The distribution.
    pub distribution: Distribution,
    /// The keys.
    trust: Trust,
    /// The connection.
    web: Web
}

/// Whether `text` is a SHA-512 checksum in hexadecimal.
fn is_sha512(text: &str) -> bool {
    text.len() == 128 && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The checksums in a list as `sha512sum` writes it, with the names.
pub(crate) fn read_sums(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (sum, name) = line.split_once(' ')?;
            // A space or, for binary files, an asterisk.
            let name = name.strip_prefix([' ', '*'])?;
            (is_sha512(sum) && is_plain_name(name))
                .then(|| (sum.to_ascii_lowercase(), name.to_string()))
        })
        .collect()
}

impl Source {
    /// The releases of `distribution`, checked with the keys built in.
    ///
    /// # Errors
    ///
    /// Returns an error if a key is not built in.
    pub fn new(distribution: Distribution, web: Web) -> Result<Self, Error> {
        Ok(Self {
            trust: Trust::of(&distribution)?,
            distribution,
            web
        })
    }

    /// The releases of `distribution`, checked with other keys, for tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn in_tests(
        distribution: Distribution,
        web: Web,
        trust: Trust
    ) -> Self {
        Self {
            distribution,
            trust,
            web
        }
    }

    /// The connection.
    #[must_use]
    pub fn web(&self) -> &Web {
        &self.web
    }

    /// An error about the content of `file`.
    fn wrong(file: &str, detail: impl Into<String>) -> Error {
        Error::WrongContent {
            file: file.to_string(),
            detail: detail.into()
        }
    }

    /// The releases in the server's list that may be offered, newest first:
    /// none from before the oldest the distribution allows.
    ///
    /// # Errors
    ///
    /// Returns an error if the server cannot be asked.
    pub(crate) fn list(&self) -> Result<Vec<Listed>, Error> {
        let source = &self.distribution.release;
        let url = format!(
            "{}/api/v4/projects/{}/releases?per_page=50",
            source.host, source.project
        );
        let nothing = |detail: &str| Error::Unreachable {
            host: web::host(&source.host),
            detail: detail.to_string()
        };
        let Answer::Found(body) = self.web.fetch(&url, MAX_LIST)? else {
            return Err(nothing("it has no list of releases"));
        };
        let releases: Vec<GitLabRelease> = serde_json::from_slice(&body)
            .map_err(|e| nothing(&e.to_string()))?;
        let tag = self
            .distribution
            .tag_pattern()
            .map_err(|e| Self::wrong("tag", e))?;
        let oldest = ReleaseId::parse(&source.oldest);
        let mut listed: Vec<Listed> = releases
            .into_iter()
            .filter(|release| !release.upcoming_release)
            .filter_map(|release| {
                let id = ReleaseId::parse(
                    tag.captures(&release.tag_name)?.get(1)?.as_str()
                )?;
                (Some(&id) >= oldest.as_ref()).then(|| Listed {
                    id,
                    files: release
                        .assets
                        .links
                        .into_iter()
                        .map(|link| (link.name, link.url))
                        .collect()
                })
            })
            .collect();
        listed.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(listed)
    }

    /// Fetches the file `name` of `listed` and checks its signature.
    ///
    /// # Errors
    ///
    /// Returns an error if the file or its signatures cannot be fetched, or
    /// a signature is wrong.
    pub(crate) fn signed_file(
        &self,
        listed: &Listed,
        name: &str
    ) -> Result<(Vec<u8>, SignedBy), Error> {
        let fetch = |name: &str| match listed.url(name) {
            Some(url) => self.web.fetch(url, MAX_FILE),
            None => Ok(Answer::Missing)
        };
        let Answer::Found(data) = fetch(name)? else {
            return Err(Self::wrong(name, "the release does not have it"));
        };
        let signed_by = self.trust.check(name, &data, fetch)?;
        Ok((data, signed_by))
    }

    /// The signed checksums of `listed`, with the files' names. The list
    /// must be this release's own: an old one with its good signature would
    /// otherwise pass for it.
    ///
    /// # Errors
    ///
    /// As [`Self::signed_file`], and if it is another release's list.
    pub(crate) fn sums(
        &self,
        listed: &Listed
    ) -> Result<(Vec<(String, String)>, SignedBy), Error> {
        let name = &self.distribution.release.sums;
        let (data, signed_by) = self.signed_file(listed, name)?;
        let sums = read_sums(&String::from_utf8_lossy(&data));
        let images = self
            .distribution
            .image_pattern(listed.id.as_str())
            .map_err(|e| Self::wrong(name, e))?;
        if !sums.iter().any(|(_, file)| images.is_match(file)) {
            return Err(Self::wrong(
                name,
                format!("it has no image of the release {}", listed.id)
            ));
        }
        Ok((sums, signed_by))
    }

    /// Reads and checks a release.
    fn release(&self, listed: &Listed) -> Result<Release, Error> {
        match &self.distribution.release.manifest {
            Some(manifest) => {
                let (data, signed_by) = self.signed_file(listed, manifest)?;
                self.read_manifest(listed, manifest, &data, signed_by)
            }
            None => self.release_from_sums(listed)
        }
    }

    /// A release without a manifest, from the names in its checksum list.
    fn release_from_sums(&self, listed: &Listed) -> Result<Release, Error> {
        let source = &self.distribution.release;
        let (sums, signed_by) = self.sums(listed)?;
        let pattern = self
            .distribution
            .image_pattern(listed.id.as_str())
            .map_err(|e| Self::wrong(&source.sums, e))?;
        let images = sums
            .into_iter()
            .filter_map(|(sha512, file)| {
                let found = pattern.captures(&file)?;
                let profile = found.name("profile")?.as_str().to_string();
                let arch = found.name("arch")?.as_str().to_string();
                let urls = self.urls(&file, listed.url(&file));
                (self.knows_arch(&arch) && !urls.is_empty()).then_some(Image {
                    urls,
                    profile,
                    arch,
                    size: None,
                    sha512,
                    min_drive: self.distribution.min_drive_bytes,
                    file
                })
            })
            .collect();
        Ok(Release {
            version: listed.id.to_string(),
            date: listed.id.date(),
            channel: source.channels.first().cloned().unwrap_or_default(),
            id: listed.id.clone(),
            images,
            signed_by
        })
    }

    /// Reads a manifest whose signature was good.
    fn read_manifest(
        &self,
        listed: &Listed,
        name: &str,
        data: &[u8],
        signed_by: SignedBy
    ) -> Result<Release, Error> {
        let manifest: Manifest = serde_json::from_slice(data)
            .map_err(|e| Self::wrong(name, e.to_string()))?;
        if manifest.schema != 1 {
            return Err(Self::wrong(
                name,
                format!("its format is {}, not 1", manifest.schema)
            ));
        }
        if manifest.id != self.distribution.id {
            return Err(Self::wrong(name, "it is another distribution's"));
        }
        // The signature is good for every release there was, so the server
        // could hand out an old one under a new tag.
        if manifest.release != listed.id.as_str() {
            return Err(Self::wrong(
                name,
                format!("it is of {}, not {}", manifest.release, listed.id)
            ));
        }
        let mut images: Vec<Image> = Vec::new();
        for value in manifest.images {
            if value.get("type").and_then(|t| t.as_str()) != Some("iso") {
                continue;
            }
            let image: ManifestImage = serde_json::from_value(value)
                .map_err(|e| Self::wrong(name, e.to_string()))?;
            if !self.knows_arch(&image.arch) {
                continue;
            }
            if !is_plain_name(&image.file)
                || !is_plain_name(&image.profile)
                || !is_sha512(&image.sha512)
                || image.size == 0
            {
                return Err(Self::wrong(
                    name,
                    format!("{:?} is not described well", image.file)
                ));
            }
            images.push(Image {
                urls: self.urls(&image.file, Some(&image.url)),
                file: image.file,
                profile: image.profile,
                arch: image.arch,
                size: Some(image.size),
                sha512: image.sha512.to_ascii_lowercase(),
                min_drive: image.min_usb_size.max(image.size)
            });
        }
        Ok(Release {
            id: listed.id.clone(),
            version: manifest.version,
            date: manifest.date.parse().ok(),
            channel: manifest.channel,
            images,
            signed_by
        })
    }

    /// Whether the distribution knows the computers `arch`.
    fn knows_arch(&self, arch: &str) -> bool {
        self.distribution.arch.iter().any(|a| a.id == arch)
    }

    /// Where the image `file` is: its own address, then the mirrors.
    fn urls(&self, file: &str, own: Option<&str>) -> Vec<String> {
        own.map(str::to_string)
            .into_iter()
            .chain(
                self.distribution
                    .release
                    .mirrors
                    .iter()
                    .map(|mirror| format!("{mirror}{file}"))
            )
            .collect()
    }

    /// Asks the server which releases there are, checks the newest ones and
    /// says which to offer.
    ///
    /// Releases without a manifest are not offered when the distribution has
    /// manifests. One newer than the best that cannot be read or is signed
    /// wrongly is an error: quietly offering an older one instead would hide
    /// it.
    ///
    /// # Errors
    ///
    /// Returns an error if the server cannot be asked, there is nothing to
    /// offer, or something is wrong with a release that would come first.
    pub fn offers(&self) -> Result<Offers, Error> {
        let source = &self.distribution.release;
        let listed: Vec<Listed> = self
            .list()?
            .into_iter()
            .filter(|release| {
                source
                    .manifest
                    .as_ref()
                    .is_none_or(|name| release.url(name).is_some())
            })
            .take(LOOKED_AT)
            .collect();
        let read: Vec<(ReleaseId, Result<Release, Error>)> =
            std::thread::scope(|scope| {
                let threads: Vec<_> = listed
                    .iter()
                    .map(|release| {
                        scope.spawn(move || {
                            (release.id.clone(), self.release(release))
                        })
                    })
                    .collect();
                threads
                    .into_iter()
                    .filter_map(|thread| thread.join().ok())
                    .collect()
            });
        self.choose(read)
    }

    /// Which of the releases `read`, newest first, to offer.
    fn choose(
        &self,
        read: Vec<(ReleaseId, Result<Release, Error>)>
    ) -> Result<Offers, Error> {
        let channels = &self.distribution.release.channels;
        let mut good = Vec::new();
        let mut bad = Vec::new();
        for (id, result) in read {
            match result {
                Ok(release)
                    if channels.contains(&release.channel)
                        && !release.images.is_empty() =>
                {
                    good.push(release);
                }
                Ok(_) => {}
                Err(error) => bad.push((id, error))
            }
        }
        let best = channels.iter().find_map(|channel| {
            good.iter().position(|release| release.channel == *channel)
        });
        let best = best.map(|at| good.remove(at));
        if let Some((_, error)) = bad
            .into_iter()
            .find(|(id, _)| best.as_ref().is_none_or(|best| *id > best.id))
        {
            return Err(error);
        }
        Ok(Offers {
            best: best.ok_or(Error::NothingOffered)?,
            others: good
        })
    }
}

impl Listed {
    /// The address of the file `name`.
    fn url(&self, name: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(file, _)| file == name)
            .map(|(_, url)| url.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_are_compared_by_their_numbers() {
        let id = |text| ReleaseId::parse(text).expect("a release");
        assert!(id("2026.12.21.1") > id("2026.12.21"));
        assert!(id("2026.12.21.10") > id("2026.12.21.9"));
        assert!(id("2027.01.02") > id("2026.12.21.1"));
        assert_eq!(id("2026.12.21").to_string(), "2026.12.21");
        assert_eq!(
            id("2026.12.21.3").date(),
            Some(jiff::civil::date(2026, 12, 21))
        );
        assert!(ReleaseId::parse("2026.12.").is_none());
        assert!(ReleaseId::parse("").is_none());
    }

    #[test]
    fn a_list_of_checksums_is_read() {
        let sum = "ab".repeat(64);
        let list = format!(
            "{sum}  a.iso\n{sum} *b.iso\n{sum}  ../c.iso\nshort  \
             d.iso\n\n{sum}"
        );
        assert_eq!(
            read_sums(&list),
            [
                (sum.clone(), "a.iso".to_string()),
                (sum.clone(), "b.iso".to_string())
            ]
        );
    }
}
