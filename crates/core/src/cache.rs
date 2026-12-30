use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

/// The directory of [`offline_sets_dir`] in the cache.
const OFFLINE_SETS: &str = "offline-sets";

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
