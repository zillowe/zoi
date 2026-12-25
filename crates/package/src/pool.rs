use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Result, anyhow};
use walkdir::WalkDir;
use zoi_core::hash::{bytes_digest, file_digest};
use zoi_core::types::{
    MappedDir, MappedFile, MappedSymlink, PoolFileEntry, ScopeMapping
};
use zoi_core::utils::with_forward_slashes;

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

/// `path` as the manifest records it, with `/` between its parts.
///
/// # Errors
///
/// Returns an error if the path is not UTF-8. The manifest is JSON and
/// cannot hold it, and a replaced character would install another name.
fn manifest_path(path: &Path) -> Result<String> {
    let path = path.to_str().ok_or_else(|| {
        anyhow!(
            "'{}' cannot be packaged: its name (or link target) is not valid \
             UTF-8. Rename or remove it in package().",
            path.display()
        )
    })?;
    Ok(with_forward_slashes(path))
}

/// What a recipe records for staged files that an unprivileged builder could
/// not give them, keyed by the path relative to the staging directory
/// (`usrroot/etc/foo.conf`, `/`-separated, without `.` components; see
/// [`staged_key`]).
#[derive(Debug, Clone, Default)]
pub struct StagedAttributes {
    /// The owner and group set with `zchown`.
    pub owners: BTreeMap<String, (String, String)>,
    /// The capabilities set with `zsetcap`, in the form archives record
    /// (see [`zoi_core::capabilities`]).
    pub capabilities: BTreeMap<String, String>
}

/// How [`pool_files_with`] records staged files.
#[derive(Debug, Clone, Copy)]
pub struct PoolOptions<'a> {
    /// Record `root:root` as the owner of every entry `zchown` gave none.
    pub fakeroot: bool,
    /// What the recipe recorded for the files.
    pub attributes: &'a StagedAttributes,
    /// The latest modification time recorded, in seconds since the Unix
    /// epoch: the date of the sources (see [`super::source_date`]), so that
    /// the files a build makes do not carry the time it ran.
    pub latest_mtime: Option<u64>
}

impl PoolOptions<'_> {
    /// The modification time recorded for a file with `metadata`.
    fn mtime(&self, metadata: &fs::Metadata) -> Option<u64> {
        let mtime = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(self.latest_mtime.map_or(mtime, |latest| mtime.min(latest)))
    }
}

/// Normalizes a staging-relative path into a key of [`StagedAttributes`].
#[must_use]
pub fn staged_key(rel_path: &Path) -> String {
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
/// Equivalent to [`pool_files_with`] without anything recorded by the recipe.
///
/// # Errors
///
/// See [`pool_files_with`].
pub fn pool_files(
    virtual_staging_dir: &Path,
    pool_dir: &Path,
    pool: &mut BTreeMap<String, PoolFileEntry>,
    scope_mapping: &mut ScopeMapping,
    fakeroot: bool
) -> Result<()> {
    pool_files_with(
        virtual_staging_dir,
        pool_dir,
        pool,
        scope_mapping,
        &PoolOptions {
            fakeroot,
            attributes: &StagedAttributes::default(),
            latest_mtime: None
        }
    )
}

/// A digest of everything [`pool_files_with`] would record of the staging
/// directory `staging`: names, modes, times, contents, link targets and what
/// the recipe recorded. Equal ones give equal archives.
///
/// # Errors
///
/// Returns an error if the directory or a file in it cannot be read.
pub fn staged_digest(
    staging: &Path,
    options: &PoolOptions<'_>
) -> Result<String> {
    let mut listing = String::new();
    for entry in WalkDir::new(staging).min_depth(1).sort_by_file_name() {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(path)?;
        let name = manifest_path(path.strip_prefix(staging)?)?;
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode()
        };
        #[cfg(not(unix))]
        let mode = 0;
        let content = if metadata.is_dir() {
            "directory".to_string()
        } else if metadata.is_symlink() {
            format!("link {}", manifest_path(&fs::read_link(path)?)?)
        } else {
            format!("{} {:?}", file_digest(path)?, options.mtime(&metadata))
        };
        writeln!(listing, "{name:?} {mode:o} {content:?}")?;
    }
    writeln!(listing, "{:?}", options.attributes)?;
    Ok(bytes_digest(listing.as_bytes()))
}

/// Deduplicates and pools files from a staging directory into a central pool.
///
/// This function walks the `virtual_staging_dir`, calculates hashes for all
/// files, copies unique files to the `pool_dir`, and populates the
/// `scope_mapping` with metadata (permissions, times, ownership, destinations)
/// for files, directories, and symlinks.
///
/// An owner and group are recorded only when the package asked for them:
/// with `zchown`, or for every entry as `root:root` with `fakeroot`. The
/// builder's own account is never recorded, so installing leaves files owned by
/// whoever installs them (root, for the system scope).
///
/// # Errors
///
/// Returns an error if:
/// - The staging directory cannot be walked.
/// - File metadata cannot be retrieved.
/// - A file hash cannot be calculated.
/// - A unique file cannot be copied to the pool.
pub fn pool_files_with(
    virtual_staging_dir: &Path,
    pool_dir: &Path,
    pool: &mut BTreeMap<String, PoolFileEntry>,
    scope_mapping: &mut ScopeMapping,
    options: &PoolOptions<'_>
) -> Result<()> {
    if !virtual_staging_dir.exists() {
        return Ok(());
    }

    for entry in WalkDir::new(virtual_staging_dir)
        .min_depth(1)
        .sort_by_file_name()
    {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(path)?;
        let rel_path = path.strip_prefix(virtual_staging_dir)?;
        let normalized = manifest_path(rel_path)?;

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

        let key = staged_key(rel_path);
        let chowned = options.attributes.owners.get(&key);
        let (owner, group) = if let Some((owner, group)) = chowned {
            (Some(owner.clone()), Some(group.clone()))
        } else if options.fakeroot {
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
            // If target starts with virtual_staging_dir, make it relative to
            // placeholder But usually targets in zln are already
            // relative or use placeholders which we replaced.
            // This needs careful handling.

            scope_mapping.symlinks.push(MappedSymlink {
                link: dest,
                target: manifest_path(&target)?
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

            scope_mapping.files.push(MappedFile {
                dest,
                hash: hash_key,
                mode,
                mtime: options.mtime(&metadata),
                owner,
                group,
                capabilities: options
                    .attributes
                    .capabilities
                    .get(&key)
                    .cloned()
            });
        }
    }

    Ok(())
}
