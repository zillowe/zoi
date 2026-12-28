//! The copies that snapd keeps of the settings and files of snaps. It makes
//! one when a snap is removed, and others when it is told to in a terminal.

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use super::answers::{line, some};
use super::is_name;

/// A copy of the settings and files of one snap, for everybody who used it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The number of the set it is in.
    pub set: u64,
    /// The snap's name.
    pub name: String,
    /// The version the snap had.
    pub version: String,
    /// When it was made.
    pub made: Option<Timestamp>,
    /// Its size in bytes.
    pub size: u64,
    /// Whether it was made because the snap was removed.
    pub removed: bool,
    /// Whether it is damaged.
    pub broken: bool
}

/// Copies that were made together, as snapd describes them.
#[derive(Deserialize)]
struct Set {
    /// The copies.
    #[serde(default)]
    snapshots: Value
}

/// A copy as snapd describes it.
#[derive(Deserialize)]
struct Told {
    /// The number of its set.
    set: u64,
    /// When it was begun.
    #[serde(default)]
    time: String,
    /// The snap's name.
    snap: String,
    /// The version the snap had.
    #[serde(default)]
    version: String,
    /// Its size in bytes.
    #[serde(default)]
    size: i64,
    /// Why it cannot be read, if it cannot.
    #[serde(default)]
    broken: String,
    /// Whether it was made because the snap was removed.
    #[serde(default)]
    auto: bool
}

/// The copies in the list `told`, the newest first.
pub(crate) fn saved(told: Value) -> serde_json::Result<Vec<Saved>> {
    let mut all = Vec::new();
    for set in some::<Set>(told)? {
        all.extend(
            some::<Told>(set.snapshots)?
                .into_iter()
                .filter(|one| one.set > 0 && is_name(&one.snap))
                .map(|one| Saved {
                    set: one.set,
                    name: one.snap,
                    version: line(&one.version),
                    made: one.time.parse().ok(),
                    size: u64::try_from(one.size).unwrap_or_default(),
                    removed: one.auto,
                    broken: !one.broken.is_empty()
                })
        );
    }
    all.sort_by_key(|one| std::cmp::Reverse((one.made, one.set)));
    Ok(all)
}
