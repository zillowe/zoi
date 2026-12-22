use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::Result;
use walkdir::WalkDir;
use zoi_core::hash::file_digest;
use zoi_core::types::{
    MappedDir, MappedFile, MappedSymlink, PoolFileEntry, ScopeMapping
};

/// The mode recorded for a packaged file: its permission bits, including
/// setuid and setgid, without group or other write permission.
///
/// A package never ships a file others may modify. Files copied from a
/// checkout made with `umask 0000` (as CI runners do) would otherwise be
/// installed world-writable, `/etc/pam.d` included.
#[must_use]
pub fn packaged_file_mode(mode: u32) -> u32 {
    mode & 0o7777 & !0o022
}

/// The mode recorded for a packaged directory: its permission bits,
/// including setgid and sticky, without other write permission unless the
/// directory is sticky (like `/tmp`, `1777`).
#[must_use]
pub fn packaged_dir_mode(mode: u32) -> u32 {
    let mode = mode & 0o7777;
    if mode & 0o1000 == 0 {
        mode & !0o002
    } else {
        mode
    }
}

/// Whether a staged file is an index the target system generates for
/// itself and so must not be packaged.
///
/// `share/info/dir` is the Info directory that `install-info` rebuilds from
/// every installed manual (texinfo ships a hook for it). Packages that
/// install it would each claim the same file and conflict with one another.
fn is_generated_index(normalized: &str, metadata: &fs::Metadata) -> bool {
    !metadata.is_dir()
        && (normalized.ends_with("/share/info/dir")
            || normalized.ends_with("/share/info/dir.old"))
}

/// Owner and group set with `zchown`, keyed by the path relative to the
/// staging directory (`usrroot/etc/foo.conf`, `/`-separated, without `.`
/// components).
pub type StagedOwnership = BTreeMap<String, (String, String)>;

/// Normalizes a staging-relative path into a [`StagedOwnership`] key.
#[must_use]
pub fn ownership_key(rel_path: &Path) -> String {
    rel_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(part) => {
                Some(part.to_string_lossy().into_owned())
            }
            _ => None
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Deduplicates and pools files from a staging directory into a central pool.
///
/// Equivalent to [`pool_files_with_owners`] without any `zchown` ownership.
///
/// # Errors
///
/// See [`pool_files_with_owners`].
pub fn pool_files(
    virtual_staging_dir: &Path,
    pool_dir: &Path,
    pool: &mut BTreeMap<String, PoolFileEntry>,
    scope_mapping: &mut ScopeMapping,
    fakeroot: bool
) -> Result<()> {
    pool_files_with_owners(
        virtual_staging_dir,
        pool_dir,
        pool,
        scope_mapping,
        fakeroot,
        &StagedOwnership::new()
    )
}

/// Deduplicates and pools files from a staging directory into a central pool.
///
/// This function walks the `virtual_staging_dir`, calculates hashes for all
/// files, copies unique files to the `pool_dir`, and populates the
/// `scope_mapping` with metadata (permissions, times, ownership, destinations)
/// for files, directories, and symlinks.
///
/// An owner and group are recorded only when the package asked for them:
/// with `zchown` (`owners`), or for every entry as `root:root` with
/// `fakeroot`. The builder's own account is never recorded, so installing
/// leaves files owned by whoever installs them (root, for the system
/// scope).
///
/// # Errors
///
/// Returns an error if:
/// - The staging directory cannot be walked.
/// - File metadata cannot be retrieved.
/// - A file hash cannot be calculated.
/// - A unique file cannot be copied to the pool.
pub fn pool_files_with_owners(
    virtual_staging_dir: &Path,
    pool_dir: &Path,
    pool: &mut BTreeMap<String, PoolFileEntry>,
    scope_mapping: &mut ScopeMapping,
    fakeroot: bool,
    owners: &StagedOwnership
) -> Result<()> {
    if !virtual_staging_dir.exists() {
        return Ok(());
    }

    for entry in WalkDir::new(virtual_staging_dir).min_depth(1) {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(path)?;
        let rel_path = path.strip_prefix(virtual_staging_dir)?;
        let rel_path_str = rel_path.to_string_lossy().to_string();
        let normalized = rel_path_str.replace('\\', "/");

        if is_generated_index(&normalized, &metadata) {
            continue;
        }

        // The top-level staging directories themselves (pkgstore, usrroot,
        // usrhome, createpkgdir) represent the destination roots and must not
        // be mapped into scope_mapping.dirs as relative paths inside
        // ${pkgstore}.
        if normalized == "pkgstore"
            || normalized == "usrroot"
            || normalized == "usrhome"
            || normalized == "createpkgdir"
        {
            continue;
        }

        // Determine destination placeholder based on top-level directory
        let (dest_prefix, dest_rel) = if let Some(stripped) =
            normalized.strip_prefix("pkgstore/")
        {
            ("${pkgstore}", stripped)
        } else if let Some(stripped) = normalized.strip_prefix("usrroot/") {
            ("${usrroot}", stripped)
        } else if let Some(stripped) = normalized.strip_prefix("usrhome/") {
            ("${usrhome}", stripped)
        } else if let Some(stripped) = normalized.strip_prefix("createpkgdir/")
        {
            ("${createpkgdir}", stripped)
        } else {
            // Fallback for direct writes to staging dir
            ("${pkgstore}", normalized.as_str())
        };

        let dest = format!("{dest_prefix}/{dest_rel}");

        let chowned = owners.get(&ownership_key(rel_path));
        let (owner, group) = if let Some((owner, group)) = chowned {
            (Some(owner.clone()), Some(group.clone()))
        } else if fakeroot {
            (Some("root".to_string()), Some("root".to_string()))
        } else {
            (None, None)
        };

        if metadata.is_dir() {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                Some(packaged_dir_mode(metadata.permissions().mode()))
            };
            #[cfg(not(unix))]
            let mode = None;

            // Outside the package store, a staged directory that merely holds
            // files (`usr`, `usr/bin`, `.config`, ...) is a shared system or
            // home directory, not something the package owns. Recording it
            // would make installation re-apply the builder's mode and owner
            // to it. Only empty directories (created on purpose) and ones
            // given a non-default mode are recorded; installation creates
            // any other parents on demand.
            if dest_prefix != "${pkgstore}"
                && chowned.is_none()
                && fs::read_dir(path)?.next().is_some()
                && mode.is_none_or(|m| m == 0o755)
            {
                continue;
            }

            scope_mapping.dirs.push(MappedDir {
                path: dest,
                mode,
                owner,
                group
            });
        } else if metadata.is_symlink() {
            let target = fs::read_link(path)?;
            let target_str = target.to_string_lossy().to_string();

            // If target starts with virtual_staging_dir, make it relative to
            // placeholder But usually targets in zln are already
            // relative or use placeholders which we replaced.
            // This needs careful handling.

            scope_mapping.symlinks.push(MappedSymlink {
                link: dest,
                target: target_str.replace('\\', "/")
            });
        } else {
            let hash_key = file_digest(path)?;

            if !pool.contains_key(&hash_key) {
                let pool_path = pool_dir.join(&hash_key);
                if !pool_path.exists() {
                    fs::copy(path, pool_path)?;
                }
                pool.insert(
                    hash_key.clone(),
                    PoolFileEntry {
                        size: metadata.len()
                    }
                );
            }

            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                packaged_file_mode(metadata.permissions().mode())
            };
            #[cfg(not(unix))]
            let mode = 0o644;

            let mtime = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());

            scope_mapping.files.push(MappedFile {
                dest,
                hash: hash_key,
                mode,
                mtime,
                owner,
                group
            });
        }
    }

    Ok(())
}
