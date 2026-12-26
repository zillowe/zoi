//! The newest releases seen, so that a server that hands out old ones again
//! is noticed: their signatures are still good.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;

use crate::Error;
use crate::release::{Offers, ReleaseId};

/// The newest release seen of every distribution and channel, kept in a
/// file.
#[derive(Debug, Clone)]
pub struct Seen {
    /// The file.
    path: PathBuf,
    /// The releases, by `distribution/channel`.
    newest: BTreeMap<String, String>
}

/// The newest release of every channel in `offers`.
fn newest(offers: &Offers) -> BTreeMap<&str, &ReleaseId> {
    let mut newest: BTreeMap<&str, &ReleaseId> = BTreeMap::new();
    for release in offers.all() {
        let id = newest.entry(&release.channel).or_insert(&release.id);
        if release.id > **id {
            *id = &release.id;
        }
    }
    newest
}

impl Seen {
    /// What the file at `path` says; nothing when there is none.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let newest = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self { path, newest }
    }

    /// The newer release of `distribution` that was offered before, if
    /// `offers` lacks it.
    #[must_use]
    pub fn newer_than(
        &self,
        distribution: &str,
        offers: &Offers
    ) -> Option<ReleaseId> {
        let now = newest(offers);
        let prefix = format!("{distribution}/");
        self.newest
            .iter()
            .filter_map(|(key, id)| {
                let channel = key.strip_prefix(&prefix)?;
                let seen = ReleaseId::parse(id)?;
                // A channel that is gone altogether counts as well.
                now.get(channel)
                    .is_none_or(|now| seen > **now)
                    .then_some(seen)
            })
            .max()
    }

    /// Remembers `offers`. With `accept`, also when they are older than what
    /// was seen: the user was asked and said it is right.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn remember(
        &mut self,
        distribution: &str,
        offers: &Offers,
        accept: bool
    ) -> Result<(), Error> {
        let before = self.newest.clone();
        if accept {
            let prefix = format!("{distribution}/");
            self.newest.retain(|key, _| !key.starts_with(&prefix));
        }
        for (channel, id) in newest(offers) {
            let key = format!("{distribution}/{channel}");
            let seen =
                self.newest.get(&key).and_then(|id| ReleaseId::parse(id));
            if seen.is_none_or(|seen| *id > seen) {
                self.newest.insert(key, id.to_string());
            }
        }
        if self.newest == before {
            return Ok(());
        }
        self.save().map_err(|e| Error::file(&self.path, &e))
    }

    /// Writes the file, whole or not at all.
    fn save(&self) -> std::io::Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or(std::io::ErrorKind::InvalidFilename)?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec_pretty(&self.newest)?)?;
        file.persist(&self.path)?;
        Ok(())
    }
}
