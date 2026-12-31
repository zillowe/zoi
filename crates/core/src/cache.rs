use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// The directory of [`offline_sets_dir`] in the cache.
const OFFLINE_SETS: &str = "offline-sets";

/// The directory in the archive cache that keeps the sources of builds.
pub const SOURCES: &str = "sources";

/// Returns the root directory for Zoi's cache.
///
/// # Errors
///
/// Returns an error if the user's home directory cannot be determined.
pub fn get_cache_root() -> Result<PathBuf> {
    crate::utils::get_user_cache_dir()
}

/// Returns the root directory for Zoi's archive cache.
///
/// While installing into a sysroot (`zoi system distro build`, `--root`,
/// `--pure` builds), archives are kept on the host instead of in the target:
/// they are downloads, not state of the system being built, and keeping them
/// lets a failed or repeated build reuse them instead of downloading
/// everything again. Every archive is still verified (hash and signature)
/// each time it is used. As root that is `/var/cache/zoi/archives`, so no
/// root-owned files land in the invoking user's home; otherwise it is the
/// user's own archive cache.
///
/// # Errors
///
/// Returns an error if the cache root directory cannot be determined.
pub fn get_archive_cache_root() -> Result<PathBuf> {
    if crate::sysroot::get_sysroot().is_some() {
        return host_archive_cache_root();
    }
    let cache_root = get_cache_root()?;
    Ok(cache_root.join("archives"))
}

/// The archive cache on the host, used while a sysroot is active.
fn host_archive_cache_root() -> Result<PathBuf> {
    if crate::utils::root_uses_system_dirs() {
        return Ok(system_archive_cache_root());
    }
    Ok(crate::utils::get_host_user_cache_dir()?.join("archives"))
}

/// The host's system-wide archive cache, where root keeps archives
/// downloaded while installing into a sysroot (for example by
/// `zoi system distro build`). Never inside a sysroot.
#[must_use]
pub fn system_archive_cache_root() -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Caches/zoi")
    } else if cfg!(target_os = "windows") {
        crate::utils::program_data_dir().join("cache")
    } else {
        PathBuf::from("/var/cache/zoi")
    };
    base.join("archives")
}

/// Where offline package sets are unpacked, one directory for each process
/// that uses one (see [`crate::work_dir`]).
///
/// # Errors
///
/// Returns an error if the cache root directory cannot be determined.
pub fn offline_sets_dir() -> Result<PathBuf> {
    Ok(get_cache_root()?.join(OFFLINE_SETS))
}

/// The archive caches `zoi cache` manages: the current one and, when running
/// as root, also the system-wide one used for sysroot installs.
fn managed_archive_caches() -> Result<Vec<PathBuf>> {
    let mut dirs = vec![get_archive_cache_root()?];
    let system = system_archive_cache_root();
    if crate::utils::root_uses_system_dirs() && !dirs.contains(&system) {
        dirs.push(system);
    }
    Ok(dirs)
}

/// Removes `dir` (or reports it in a dry run), saying nothing if it is
/// absent.
fn remove_cache_dir(dir: &std::path::Path, dry_run: bool) -> Result<bool> {
    if !dir.exists() {
        return Ok(false);
    }
    if dry_run {
        println!("(Dry-run) Would remove cache directory: {}", dir.display());
    } else {
        println!("Removing cache directory: {}", dir.display());
        fs::remove_dir_all(dir)
            .with_context(|| format!("removing {}", dir.display()))?;
    }
    Ok(true)
}

/// Removes the cache at `root` (or reports it in a dry run) except for the
/// offline package sets other processes install from right now.
fn remove_cache_root(root: &std::path::Path, dry_run: bool) -> Result<bool> {
    if dry_run || !root.exists() {
        return remove_cache_dir(root, dry_run);
    }
    println!("Removing cache directory: {}", root.display());
    for entry in fs::read_dir(root)
        .with_context(|| format!("reading {}", root.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name() == OFFLINE_SETS {
            let used = crate::work_dir::clear_unused(&path)?;
            if used > 0 {
                println!(
                    "Keeping {}: another Zoi is installing from it.",
                    path.display()
                );
            } else {
                // Not when a process has made one since.
                let _ = fs::remove_dir(&path);
            }
            continue;
        }
        let removed = if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.with_context(|| format!("removing {}", path.display()))?;
    }
    // Stays when something is kept.
    let _ = fs::remove_dir(root);
    Ok(true)
}

/// The registry that a package is taken to be from when none is named, such
/// as for the file of a recipe.
pub const UNNAMED_REGISTRY: &str = "zoidberg";

/// The folder that archives of the packages in `repo` of `registry` have for
/// themselves, in the archive cache and in folders of archives:
/// `<registry>/<repository>`. Packages of the same name in two repositories
/// can have archives of the same name.
#[must_use]
pub fn archive_folder(registry: &str, repo: &str) -> PathBuf {
    [registry, repo]
        .iter()
        .flat_map(|names| names.split(['/', '\\']))
        // They are from a registry, and must not lead elsewhere.
        .filter(|name| !matches!(*name, "" | "." | ".."))
        .map(|name| name.replace(':', "_"))
        .collect()
}

/// The registry and the repository that `folder` ([`archive_folder`]) is of,
/// or `None` if it is of none, as for archives that lie loose.
#[must_use]
pub fn folder_owner(folder: &Path) -> Option<(String, String)> {
    let mut names = folder.components().filter_map(|part| match part {
        Component::Normal(name) => name.to_str(),
        _ => None
    });
    let registry = names.next()?.to_string();
    let repo: Vec<&str> = names.collect();
    (!repo.is_empty()).then(|| (registry, repo.join("/")))
}

/// Where the archive `file` of a package with the folder `folder`
/// ([`archive_folder`]) is in `dir`: in that folder, or loose in `dir`, where
/// the user puts archives.
#[must_use]
pub fn archive_in(dir: &Path, folder: &Path, file: &str) -> Option<PathBuf> {
    [dir.join(folder).join(file), dir.join(file)]
        .into_iter()
        .find(|path| path.is_file())
}

/// Where the archive `file` of a package with the folder `folder` is in the
/// archive cache, if it is there.
#[must_use]
pub fn cached_archive(folder: &Path, file: &str) -> Option<PathBuf> {
    archive_in(&get_archive_cache_root().ok()?, folder, file)
}

/// The names of the files in the archive cache that can be of a package with
/// the folder `folder`: those in it, and those that lie loose.
#[must_use]
pub fn cached_names(folder: &Path) -> Vec<String> {
    get_archive_cache_root()
        .map(|root| names_in(&root, folder))
        .unwrap_or_default()
}

/// [`cached_names`] in the archive cache `dir`, which can be another one than
/// this user's.
#[must_use]
pub fn names_in(dir: &Path, folder: &Path) -> Vec<String> {
    [dir.join(folder), dir.to_path_buf()]
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// A file of an archive cache.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CachedFile {
    /// The folder it is in ([`archive_folder`]), empty if it lies loose.
    pub folder: PathBuf,
    /// Its name.
    pub name: String
}

/// The files of the archive cache `dir`, sorted, without the
/// [sources](SOURCES) of builds.
#[must_use]
pub fn cached_files(dir: &Path) -> Vec<CachedFile> {
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(dir.join(&folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = folder.join(&name);
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && path != Path::new(SOURCES) => {
                    folders.push(path);
                }
                Ok(kind) if kind.is_file() => files.push(CachedFile {
                    folder: folder.clone(),
                    name
                }),
                _ => {}
            }
        }
    }
    files.sort();
    files
}

/// Returns the archive cache directories `zoi cache list` shows.
///
/// # Errors
///
/// Returns an error if the archive cache root cannot be determined.
pub fn archive_cache_dirs() -> Result<Vec<PathBuf>> {
    managed_archive_caches()
}

/// Returns the root directory for Zoi's package definition cache.
///
/// # Errors
///
/// Returns an error if the cache root directory cannot be determined.
pub fn get_pkgdef_cache_root() -> Result<PathBuf> {
    let cache_root = get_cache_root()?;
    Ok(cache_root.join("pkgdefs"))
}

/// Returns a list of candidate URLs for a given URL, including configured
/// mirrors.
pub fn mirror_candidate_urls(url: &str) -> Vec<String> {
    let mut urls = vec![url.to_string()];
    let Ok(config) = crate::config::read_config() else {
        return urls;
    };

    let Some(filename) =
        url.split('/').next_back().filter(|part| !part.is_empty())
    else {
        return urls;
    };

    for mirror in config.cache_mirrors {
        urls.push(format!("{}/{}", mirror.trim_end_matches('/'), filename));
    }

    urls
}

/// Clears the entire Zoi cache.
///
/// As root this also clears the system-wide archive cache that sysroot
/// installs use ([`system_archive_cache_root`]).
///
/// # Errors
///
/// Returns an error if a cache directory cannot be removed.
pub fn clear(dry_run: bool) -> Result<()> {
    let mut removed = remove_cache_root(&get_cache_root()?, dry_run)?;
    for dir in managed_archive_caches()?.iter().skip(1) {
        removed |= remove_cache_dir(dir, dry_run)?;
    }
    if !removed {
        println!("Cache directory does not exist. Nothing to clean.");
    }
    Ok(())
}

/// Clears only the archive cache.
///
/// As root this also clears the system-wide archive cache that sysroot
/// installs use ([`system_archive_cache_root`]).
///
/// # Errors
///
/// Returns an error if an archive cache directory cannot be removed.
pub fn clear_archives(dry_run: bool) -> Result<()> {
    let mut removed = false;
    for dir in managed_archive_caches()? {
        removed |= remove_cache_dir(&dir, dry_run)?;
    }
    if !removed {
        println!("Archive cache directory does not exist. Nothing to clean.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{
        CachedFile, SOURCES, archive_folder, archive_in, cached_files,
        folder_owner, names_in
    };

    #[test]
    fn a_folder_is_of_one_repository_and_leads_nowhere_else() {
        let folder = archive_folder("zoidberg", "main/python");
        assert_eq!(folder, Path::new("zoidberg/main/python"));
        assert_eq!(
            folder_owner(&folder),
            Some(("zoidberg".to_string(), "main/python".to_string()))
        );
        assert_eq!(folder_owner(Path::new("")), None);
        assert_eq!(folder_owner(Path::new("zoidberg")), None);
        for (registry, repo, expected) in [
            ("..", "/etc/../x", "etc/x"),
            ("", "git:https://a/b", "git_https_/a/b"),
            (".", "..\\..", "")
        ] {
            assert_eq!(archive_folder(registry, repo), Path::new(expected));
        }
    }

    #[test]
    fn an_archive_of_its_own_folder_comes_before_a_loose_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let folder = archive_folder("reg", "main");
        fs::create_dir_all(root.join(&folder)).expect("folder");
        fs::create_dir_all(root.join(SOURCES)).expect("sources");
        fs::write(root.join(SOURCES).join("sha256-1"), "").expect("write");

        assert_eq!(archive_in(root, &folder, "a.zpa"), None);
        fs::write(root.join("a.zpa"), "").expect("write");
        assert_eq!(
            archive_in(root, &folder, "a.zpa"),
            Some(root.join("a.zpa"))
        );
        let own = root.join(&folder).join("a.zpa");
        fs::write(&own, "").expect("write");
        assert_eq!(archive_in(root, &folder, "a.zpa"), Some(own));
        let other = archive_folder("reg", "extra");
        assert_eq!(archive_in(root, &other, "a.zpa"), Some(root.join("a.zpa")));

        let expected = [PathBuf::new(), folder].map(|folder| CachedFile {
            folder,
            name: "a.zpa".to_string()
        });
        assert_eq!(cached_files(root), expected);
        fs::write(root.join("b.zpa"), "").expect("write");
        let mut names = names_in(root, &other);
        names.sort();
        assert_eq!(names, ["a.zpa", "b.zpa"]);
        fs::create_dir_all(root.join(&other)).expect("folder");
        fs::write(root.join(&other).join("c.zpa"), "").expect("write");
        assert!(names_in(root, &other).contains(&"c.zpa".to_string()));
    }
}
