//! The older builds a registry still keeps, from the list its index names.
//!
//! The list is fetched the first time an older version is asked for, checked
//! against the digest the synced index gives, and kept in Zoi's cache, so it
//! is there offline too. Everything about a build is in it: the text of its
//! recipe, its archives with their checksums and sizes, and what they were
//! detected to provide and need.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::autodeps::Requirement;
use zoi_core::published_file::Kind;
use zoi_core::version::{FullVersion, display_version, split_revision};
use zoi_db::{OlderPackage, VERSION_LIST_FORMAT, VersionList};
use zoi_resolver::resolve::is_channel_name;

use crate::pubgrub::{SemVersion, requirement_range_for};

/// The files with such lists.
pub const VERSIONS: Kind = Kind {
    what: "list of older versions",
    dir: "versions",
    suffix: ".versions.json.zst",
    max: 256 * 1024 * 1024
};

/// The largest list read, decompressed.
const MAX_JSON_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The lists read by this process, by their digest.
static READ: LazyLock<Mutex<HashMap<String, Arc<VersionList>>>> =
    LazyLock::new(Mutex::default);

/// Whether a list may be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    /// When it is not here.
    IfNeeded,
    /// No: a list that is not here is as if there was none.
    Never
}

/// Decompresses and parses a list of older builds.
///
/// # Errors
///
/// Returns an error if it is not valid.
pub fn decode(bytes: &[u8]) -> Result<VersionList> {
    let mut json = Vec::new();
    zstd::stream::read::Decoder::new(bytes)?
        .take(MAX_JSON_BYTES)
        .read_to_end(&mut json)?;
    let list: VersionList = serde_json::from_slice(&json)?;
    if list.format != VERSION_LIST_FORMAT {
        return Err(anyhow!(
            "version list format {} is not supported",
            list.format
        ));
    }
    Ok(list)
}

/// The list of registry `handle`; `None` when its index names none, or when
/// it is not here and must not be fetched.
///
/// # Errors
///
/// Returns an error if it is neither here nor can be fetched, or is not
/// valid.
pub fn list(handle: &str, fetch: Fetch) -> Result<Option<Arc<VersionList>>> {
    let Some(file) = zoi_db::version_list(handle)? else {
        return Ok(None);
    };
    let read = || READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(list) = read().get(&file.sha512) {
        return Ok(Some(Arc::clone(list)));
    }
    if fetch == Fetch::Never && !VERSIONS.is_here(handle, &file) {
        return Ok(None);
    }
    let list = decode(&VERSIONS.read(handle, &file)?)?;
    if list.platform != zoi_core::utils::get_platform()? {
        return Err(anyhow!("it is for {}", list.platform));
    }
    let list = Arc::new(list);
    read().insert(file.sha512, Arc::clone(&list));
    Ok(Some(list))
}

/// [`list`], where a failure is only a warning, given once per registry.
fn list_or_warn(handle: &str, fetch: Fetch) -> Option<Arc<VersionList>> {
    /// The registries it was given for.
    static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    list(handle, fetch).unwrap_or_else(|e| {
        let mut warned = WARNED.lock().unwrap_or_else(PoisonError::into_inner);
        if !warned.iter().any(|known| known == handle) {
            warned.push(handle.to_string());
            eprintln!(
                "{} Could not load the list of older versions of registry \
                 '{handle}': {e:#}",
                "Warning:".yellow()
            );
        }
        None
    })
}

/// The older builds that registry `handle` still keeps of a package, the
/// newest first. `None` when it is not known which there are.
#[must_use]
pub fn of(
    handle: &str,
    repo: &str,
    name: &str,
    fetch: Fetch
) -> Option<Vec<OlderPackage>> {
    let list = list_or_warn(handle, fetch)?;
    Some(
        list.packages
            .iter()
            .filter(|package| package.name == name && package.repo == repo)
            .flat_map(|package| {
                package.builds.iter().map(|build| OlderPackage {
                    path: package.path.clone(),
                    name: package.name.clone(),
                    repo: package.repo.clone(),
                    build: build.clone()
                })
            })
            .collect()
    )
}

/// The older builds of a package that registry `handle` still keeps for
/// download, the newest first: the full version of each, and the size of its
/// archive `key` (that of a sub-package, or empty). `None` when it is not
/// known which there are.
#[must_use]
pub fn downloads(
    handle: &str,
    repo: &str,
    name: &str,
    key: &str,
    fetch: Fetch
) -> Option<Vec<(String, Option<u64>)>> {
    let builds = of(handle, repo, name, fetch)?;
    Some(
        builds
            .into_iter()
            .filter_map(|package| {
                let archives = package.build.archives;
                // Before a package was split it had one archive.
                let archive = archives.get(key).or_else(|| archives.get(""))?;
                let size = archive.size.map(|(size, _)| size);
                Some((package.build.version, size))
            })
            .collect()
    )
}

/// The newest older build in registry `handle` with an archive that provides
/// all that `need` asks for, and the key of that archive.
pub(crate) fn provider(
    handle: &str,
    need: &Requirement
) -> Option<(OlderPackage, String)> {
    let list = list_or_warn(handle, Fetch::IfNeeded)?;
    let wanted = need.capabilities();
    let provides = |archive: &zoi_db::ArchiveInfo| {
        archive.deps.as_ref().is_some_and(|deps| {
            wanted.iter().all(|cap| deps.provides.contains(cap))
        })
    };
    list.packages.iter().find_map(|package| {
        package.builds.iter().find_map(|build| {
            let (key, _) =
                build.archives.iter().find(|(_, info)| provides(info))?;
            Some((
                OlderPackage {
                    path: package.path.clone(),
                    name: package.name.clone(),
                    repo: package.repo.clone(),
                    build: build.clone()
                },
                key.clone()
            ))
        })
    })
}

/// Whether a request for the version `spec` accepts the build with the full
/// version `full`: `1.19` any build of 1.19, `1.19-2` that build, and a range
/// (`<2`) the builds of the versions in it. Which build a channel is, only
/// its recipe can tell.
#[must_use]
pub fn accepts(spec: &str, full: &str) -> bool {
    let build = FullVersion::parse(full);
    if build.version == spec || full == spec {
        return true;
    }
    if is_channel_name(spec.trim_start_matches('@')) {
        return false;
    }
    let in_range = |spec: &str| {
        SemVersion::parse(build.version).is_ok_and(|version| {
            requirement_range_for(spec, build.epoch)
                .is_ok_and(|range| range.contains(&version))
        })
    };
    if in_range(spec) {
        return true;
    }
    // A range has no revision, and `>=1.19-2` does not name a build.
    match split_revision(spec) {
        (version, Some(revision)) if SemVersion::parse(spec).is_ok() => {
            revision == build.revision && in_range(version)
        }
        _ => false
    }
}

/// Whether `spec` is a range (`>=1.19`, `<2`), not one version or a channel.
#[must_use]
pub fn is_range(spec: &str) -> bool {
    SemVersion::parse(spec).is_err()
        && !is_channel_name(spec.trim_start_matches('@'))
}

/// The full version `full` as it is shown to people.
#[must_use]
pub fn shown(full: &str) -> String {
    let version = FullVersion::parse(full);
    display_version(version.epoch, version.version, version.revision)
}

/// The versions of a package that registry `handle` offers, for messages:
/// those of its recipe, then the older ones it keeps, as far as they are
/// known.
#[must_use]
pub fn offered(handle: &str, repo: &str, name: &str) -> Vec<String> {
    let mut offered =
        zoi_db::get_all_versions(handle, name, repo).unwrap_or_default();
    let older = of(handle, repo, name, Fetch::IfNeeded).unwrap_or_default();
    offered.extend(older.iter().map(|package| shown(&package.build.version)));
    // Each sub-package has its own row in the index.
    let mut said = HashSet::new();
    offered.retain(|version| said.insert(version.clone()));
    offered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_accepts_the_builds_it_names() {
        for (spec, full, accepted) in [
            ("1.19", "1.19-1", true),
            ("1.19", "1.19-3", true),
            ("1.19", "1.19.1-1", false),
            ("1.19-2", "1.19-2", true),
            ("1.19-2", "1.19-1", false),
            ("<1.20", "1.19-1", true),
            (">=1.18, <1.19", "1.19-1", false),
            ("1.19", "1_1.19-1", true),
            ("1_1.19-1", "1_1.19-1", true),
            ("1_1.19-1", "1.19-1", false),
            ("r42", "r42-1", true),
            ("nightly", "1.19-1", false),
            ("@nightly", "1.19-1", false)
        ] {
            assert_eq!(accepts(spec, full), accepted, "{spec} {full}");
        }
        assert!(is_range(">=1.19") && is_range("<2 || >3"));
        assert!(!is_range("1.19") && !is_range("latest"));
    }
}
