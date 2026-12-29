//! What a registry's index says about builds besides the newest: the list of
//! those it still keeps, and the deltas that lead from one to the next.
//!
//! The list is a file of its own that is fetched only when an older version
//! is asked for; a sync records where it is ([`set_version_list`]). The
//! deltas that lead to the newest builds are in the index itself, so an
//! ordinary update needs no list ([`set_deltas`]).

use std::collections::BTreeMap;

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize};
use zoi_core::published_file::PublishedFile;

use crate::{PublishedBuild, get_meta, read_connection, set_meta};

/// The `registry_meta` key holding where the list of older builds is, as a
/// [`PublishedFile`] in JSON.
const VERSION_LIST_META_KEY: &str = "index_versions";

/// The `registry_meta` key holding the deltas to the newest builds, as
/// [`Deltas`] in JSON.
const DELTAS_META_KEY: &str = "index_deltas";

/// The version-list format this Zoi reads and writes.
pub const VERSION_LIST_FORMAT: u32 = 1;

/// One of the deltas on the way to a build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaStep {
    /// The full version of the build it is applied to.
    pub from: String,
    /// The full version of the build it makes.
    pub to: String,
    /// Its size in bytes.
    pub size: u64,
    /// The name of its format, when that is not `.zdelta` as Zoi 1.44.0
    /// reads it. One of a format a Zoi does not know is as if it was not
    /// there (see [`DeltaStep::is_known`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>
}

impl DeltaStep {
    /// Whether this Zoi can apply it.
    #[must_use]
    pub fn is_known(&self) -> bool {
        self.format.is_none()
    }
}

/// Reads a list of deltas, without those that are not described as
/// [`DeltaStep`] does: a later format may need something else.
///
/// # Errors
///
/// Returns an error if it is no list.
pub(crate) fn lenient_deltas<'de, D: Deserializer<'de>>(
    deserializer: D
) -> Result<Option<Vec<DeltaStep>>, D::Error> {
    let deltas = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?;
    Ok(deltas.map(|deltas| {
        deltas
            .into_iter()
            .filter_map(|delta| serde_json::from_value(delta).ok())
            .collect()
    }))
}

/// The older builds a registry still keeps of one package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageVersions {
    /// The recipe's path, relative to the registry root.
    pub path: String,
    /// The package's name.
    pub name: String,
    /// The package's repository.
    pub repo: String,
    /// The builds, newest first, without the newest version, which the index
    /// itself has.
    pub builds: Vec<PublishedBuild>
}

/// The older builds a registry still keeps: a zstd-compressed JSON file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionList {
    /// Format version, [`VERSION_LIST_FORMAT`].
    pub format: u32,
    /// The platform of the archives.
    pub platform: String,
    /// The packages that have older builds, by path.
    pub packages: Vec<PackageVersions>
}

/// The deltas to the newest builds: by `repo/name` and sub-package, the full
/// version and the chain (see [`crate::ArchiveInfo::deltas`]).
pub type Deltas = BTreeMap<String, BTreeMap<String, (String, Vec<DeltaStep>)>>;

/// Records where the list of older builds of a registry is; `None` when it
/// has none.
///
/// # Errors
///
/// Returns an error if the database cannot be written.
pub fn set_version_list(
    conn: &Connection,
    list: Option<&PublishedFile>
) -> Result<()> {
    let value =
        list.map_or_else(|| Ok(String::new()), serde_json::to_string)?;
    set_meta(conn, VERSION_LIST_META_KEY, &value)
}

/// Records the deltas to a registry's newest builds, in place of those of the
/// last sync.
///
/// # Errors
///
/// Returns an error if the database cannot be written.
pub fn set_deltas(conn: &Connection, deltas: &Deltas) -> Result<()> {
    set_meta(conn, DELTAS_META_KEY, &serde_json::to_string(deltas)?)
}

/// The metadata `key` of registry `registry_handle`, if it was synced and has
/// it.
fn meta(registry_handle: &str, key: &str) -> Result<Option<String>> {
    // Opening a database that does not exist would create an empty one.
    if !crate::get_db_path(registry_handle)?.is_file() {
        return Ok(None);
    }
    let conn = read_connection(registry_handle)?;
    get_meta(&conn, key)
}

/// Where the list of older builds of registry `registry_handle` is, as its
/// last sync found it.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn version_list(registry_handle: &str) -> Result<Option<PublishedFile>> {
    Ok(meta(registry_handle, VERSION_LIST_META_KEY)?
        .and_then(|json| serde_json::from_str(&json).ok()))
}

/// The deltas that lead to build `version` of a package's archive
/// (`sub_package` is `""` for its own), by what the last sync of registry
/// `registry_handle` found about its newest build. `None` when the index says
/// nothing about it.
///
/// # Errors
///
/// Returns an error if the database cannot be read.
pub fn deltas_to(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub_package: &str,
    version: &str
) -> Result<Option<Vec<DeltaStep>>> {
    Ok(meta(registry_handle, DELTAS_META_KEY)?
        .and_then(|json| serde_json::from_str::<Deltas>(&json).ok())
        .and_then(|mut deltas| {
            deltas
                .remove(&format!("{repo}/{name}"))?
                .remove(sub_package)
        })
        .filter(|(newest, _)| newest == version)
        .map(|(_, deltas)| deltas))
}

#[cfg(test)]
mod tests {
    use crate::ArchiveInfo;

    /// A later Zoi can publish deltas of another format next to those of
    /// today: this one reads the index and does without them.
    #[test]
    fn deltas_of_later_formats_do_no_harm() {
        let archive: ArchiveInfo = serde_json::from_value(serde_json::json!({
            "name": "abc-1.20-1-linux-amd64.zpa",
            "deltas": [
                { "from": "1.19-1", "to": "1.20-1", "size": 9, "format": "x" },
                { "from": ["1.18-1"], "format": { "name": "y" } },
                { "from": "1.19-1", "to": "1.20-1", "size": 10 }
            ]
        }))
        .expect("an archive");
        let deltas = archive.deltas.expect("deltas");
        let known: Vec<(bool, u64)> =
            deltas.iter().map(|d| (d.is_known(), d.size)).collect();
        assert_eq!(known, [(false, 9), (true, 10)]);
        let unknown: ArchiveInfo =
            serde_json::from_value(serde_json::json!({ "name": "a" }))
                .expect("an archive");
        assert_eq!(unknown.deltas, None);
    }
}
