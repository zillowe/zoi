//! Deleting cached archives that newer ones took the place of.
//!
//! Once a build is installed and its archive is in the cache, the archives of
//! the builds before it are of no more use, except the one that taking the
//! package back to the version before needs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use zoi_core::types::{self, Scope};
use zoi_core::version::FullVersion;
use zoi_core::{cache, config, pkgdir, sysroot, utils};
use zoi_resolver::local;
use zoi_resolver::resolve::PackageRequest;

/// What is deleted with an archive: the files next to it, by what is behind
/// its name.
const BESIDE: [&str; 6] = ["hash", "sig", "files", "size", "deps", "rebuilt"];

/// The files next to an archive that say Zoi downloaded or made it.
const OWN_NOTES: [&str; 2] = ["hash", "rebuilt"];

/// What [`clean`] deleted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Freed {
    /// How many archives.
    pub archives: usize,
    /// How many bytes, with the files next to them.
    pub bytes: u64
}

/// The builds of a package that count when its archives are looked at.
#[derive(Debug, Default)]
struct InUse {
    /// The full versions of those that are installed.
    installed: BTreeSet<String>,
    /// Those that are needed to take it back to the version before.
    before: BTreeSet<String>
}

/// The package, its sub-package and the full version that the archive `file`
/// is of, if it is one for `platform`: `{name}-{version}-{platform}[.sub].zpa`.
///
/// Names and versions can both have dashes in them; a version begins with a
/// digit.
fn parse<'a>(
    file: &'a str,
    platform: &str
) -> Option<(&'a str, Option<&'a str>, &'a str)> {
    let stem = file.strip_suffix(".zpa")?;
    let platform = format!("-{platform}");
    let at = stem.rfind(&platform)?;
    let build = stem.get(..at)?;
    let sub = match stem.get(at + platform.len()..)? {
        "" => None,
        rest => Some(rest.strip_prefix('.').filter(|sub| !sub.is_empty())?)
    };
    let mut end = build.rfind('-')?;
    loop {
        end = build.get(..end)?.rfind('-')?;
        let full = build.get(end + 1..)?;
        let (_, version) = zoi_core::version::split_epoch(full);
        if version
            .trim_start_matches('v')
            .starts_with(|c: char| c.is_ascii_digit())
        {
            let name = build.get(..end).filter(|name| !name.is_empty())?;
            return Some((name, sub, full));
        }
    }
}

/// Which of the archives `files` have been replaced. `in_use` is only asked
/// about packages that have more than one.
fn replaced<'a>(
    files: &'a [String],
    platform: &str,
    in_use: impl Fn(&str, Option<&str>) -> InUse
) -> Vec<&'a str> {
    let mut packages: BTreeMap<_, Vec<(&str, &str)>> = BTreeMap::new();
    for file in files {
        if let Some((name, sub, version)) = parse(file, platform) {
            packages
                .entry((name, sub))
                .or_default()
                .push((version, file));
        }
    }
    let mut found = Vec::new();
    for ((name, sub), archives) in packages {
        if archives.len() < 2 {
            continue;
        }
        let InUse { installed, before } = in_use(name, sub);
        // The oldest: another user, or another registry, can have an older
        // one than the rest.
        let Some(oldest) = installed
            .iter()
            .min_by_key(|version| FullVersion::parse(version))
        else {
            continue;
        };
        if !archives
            .iter()
            .any(|(version, _)| installed.contains(*version))
        {
            continue;
        }
        found.extend(
            archives
                .into_iter()
                .filter(|(version, _)| {
                    FullVersion::parse(version) < FullVersion::parse(oldest)
                        && !before.contains(*version)
                })
                .map(|(_, file)| file)
        );
    }
    found
}

/// The builds of the package `name` that are in use, of the registry and
/// repository `owner` or of any, `rollback` telling whether packages can be
/// taken back to the version before.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn builds_in_use(
    owner: Option<&(String, String)>,
    name: &str,
    sub: Option<&str>,
    rollback: bool
) -> Result<InUse> {
    let request = PackageRequest {
        handle: owner.map(|(registry, _)| registry.clone()),
        repo: owner.map(|(_, repo)| repo.clone()),
        name: name.to_string(),
        sub_package: sub.map(ToString::to_string),
        version_spec: None
    };
    let mut in_use = InUse::default();
    for scope in [Scope::User, Scope::System, Scope::Project] {
        for manifest in
            local::find_installed_manifests_matching(&request, scope)?
        {
            if rollback
                && let Some(before) =
                    crate::rollback::previous_build(&manifest)?
                && !is_in_store(&before)
            {
                in_use.before.insert(before.store_version());
            }
            in_use.installed.insert(manifest.store_version());
        }
    }
    Ok(in_use)
}

/// Whether all files of `manifest` are in the package store. The version kept
/// there is all that taking the package back needs then. Otherwise it is
/// installed again from its archive.
fn is_in_store(manifest: &types::InstallManifest) -> bool {
    manifest
        .installed_files
        .iter()
        .all(|file| file.starts_with("${pkgstore}"))
}

/// The file `<archive>.<extension>`.
fn beside(archive: &Path, extension: &str) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

/// The note next to an archive that was put into the cache with `zoi cache
/// add`. Such an archive is never deleted by [`clean`].
#[must_use]
pub fn added_note(archive: &Path) -> PathBuf {
    beside(archive, "added")
}

/// Deletes the archives in the cache whose packages were updated since (see
/// the module), if `clean_old_archives` is set. Nothing is deleted while
/// installing into another root: that is no reason to change what is kept for
/// this system.
///
/// # Errors
///
/// Returns an error if the configuration, the cache or the installed packages
/// cannot be read. An archive that cannot be deleted is left.
pub fn clean() -> Result<Freed> {
    let config = config::read_config()?;
    let mut freed = Freed::default();
    if !config.clean_old_archives || sysroot::get_sysroot().is_some() {
        return Ok(freed);
    }
    let dir = cache::get_archive_cache_root()?;
    let Ok(real) = fs::canonicalize(&dir) else {
        return Ok(freed);
    };
    // A set of archives that is installed from is not Zoi's to change, and
    // what was interrupted may need what it downloaded.
    if pkgdir::get_pkg_dirs()
        .iter()
        .any(|dir| fs::canonicalize(dir).is_ok_and(|dir| dir == real))
        || !crate::interrupted()?.is_empty()
    {
        return Ok(freed);
    }
    // Archives of the same name in two folders are of two packages.
    let mut folders: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for file in cache::cached_files(&dir) {
        if Path::new(&file.name)
            .extension()
            .is_some_and(|ext| ext == "zpa")
        {
            folders.entry(file.folder).or_default().push(file.name);
        }
    }
    let platform = utils::get_platform()?;
    for (folder, files) in folders {
        let owner = cache::folder_owner(&folder);
        let old = replaced(&files, &platform, |name, sub| {
            // Unknown is not installed: its archives stay.
            builds_in_use(owner.as_ref(), name, sub, config.rollback_enabled)
                .unwrap_or_default()
        });
        for file in old {
            delete(&dir.join(&folder).join(file), &mut freed);
        }
    }
    Ok(freed)
}

/// Deletes `archive` with the files next to it and counts it in `freed`,
/// unless the user put it there.
fn delete(archive: &Path, freed: &mut Freed) {
    if added_note(archive).exists()
        || !OWN_NOTES.iter().any(|note| beside(archive, note).is_file())
    {
        return;
    }
    if let Some(bytes) = remove(archive) {
        freed.archives += 1;
        freed.bytes += bytes;
        for extension in BESIDE {
            freed.bytes +=
                remove(&beside(archive, extension)).unwrap_or_default();
        }
    }
}

/// Deletes the file `path`. Returns how large it was, if that worked.
fn remove(path: &Path) -> Option<u64> {
    let size = fs::symlink_metadata(path).ok()?.len();
    fs::remove_file(path).ok()?;
    Some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_is_known_by_its_name() {
        let of = |file| parse(file, "linux-amd64");
        assert_eq!(
            of("foo-1.0-2-linux-amd64.zpa"),
            Some(("foo", None, "1.0-2"))
        );
        assert_eq!(
            of("foo-bar-2_1.0-1-linux-amd64.libs.zpa"),
            Some(("foo-bar", Some("libs"), "2_1.0-1"))
        );
        assert_eq!(
            of("foo-1.0.0-rc.1-3-linux-amd64.zpa"),
            Some(("foo", None, "1.0.0-rc.1-3"))
        );
        assert_eq!(
            of("gtk-4-4.1-1-linux-amd64.zpa").map(|a| a.0),
            Some("gtk-4")
        );
        for other in [
            "foo-1.0-1-linux-arm64.zpa",
            "foo-1.0-1-linux-amd64.zpa.hash",
            "foo-linux-amd64.zpa",
            "1.0-1-linux-amd64.zpa",
            "foo-1.0-1-linux-amd64..zpa",
            "archive-0123456789abcdef.zpa"
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    /// Which archives of `files` are replaced when `installed` are, and
    /// `before` are needed.
    fn old(
        files: &[&str],
        installed: &[(&str, Option<&str>, &str)],
        before: &[&str]
    ) -> Vec<String> {
        let files: Vec<String> = files
            .iter()
            .map(|file| {
                let (build, sub) = file.split_once(':').unwrap_or((file, ""));
                let dot = if sub.is_empty() { "" } else { "." };
                format!("{build}-linux-amd64{dot}{sub}.zpa")
            })
            .collect();
        replaced(&files, "linux-amd64", |name, sub| InUse {
            installed: installed
                .iter()
                .filter(|(n, s, _)| *n == name && *s == sub)
                .map(|(_, _, version)| (*version).to_string())
                .collect(),
            before: before.iter().map(ToString::to_string).collect()
        })
        .into_iter()
        .map(|file| file.replace("-linux-amd64", "").replace(".zpa", ""))
        .collect()
    }

    #[test]
    fn only_what_is_older_than_the_installed_build_is_replaced() {
        let foo = ["foo-1.9-1", "foo-1.10-1", "foo-1.10-2", "foo-1.11-1"];
        assert_eq!(
            old(&foo, &[("foo", None, "1.10-2")], &[]),
            ["foo-1.9-1", "foo-1.10-1"]
        );
        assert_eq!(
            old(&foo, &[("foo", None, "1.10-2")], &["1.10-1"]),
            ["foo-1.9-1"]
        );
        // After a downgrade, and with an older one in another scope.
        assert_eq!(old(&foo, &[("foo", None, "1.9-1")], &[]).len(), 0);
        let both = [("foo", None, "1.11-1"), ("foo", None, "1.10-1")];
        assert_eq!(old(&foo, &both, &[]), ["foo-1.9-1"]);
        // The installed one is not here, or none is installed.
        assert_eq!(old(&foo, &[("foo", None, "1.12-1")], &[]).len(), 0);
        assert_eq!(old(&foo, &[], &[]).len(), 0);
    }

    #[test]
    fn packages_with_similar_names_are_told_apart() {
        let files = [
            "foo-1-1",
            "foo-2-1",
            "foo-bar-1-1",
            "foo-bar-2-1",
            "foo-1-1:libs",
            "foo-2-1:libs"
        ];
        let installed = [
            ("foo", None, "2-1"),
            ("foo-bar", None, "1-1"),
            ("foo", Some("libs"), "2-1")
        ];
        assert_eq!(old(&files, &installed[..1], &[]), ["foo-1-1"]);
        assert_eq!(old(&files, &installed[1..2], &[]).len(), 0);
        assert_eq!(old(&files, &installed[2..], &[]), ["foo-1-1.libs"]);
    }
}
