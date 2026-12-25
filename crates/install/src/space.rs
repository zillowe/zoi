//! Checking that what is about to be installed fits, on every file system it
//! goes to.
//!
//! A package's files go to the package store, but a system package also puts
//! files in `/usr`, `/etc` or `/boot`, and its archive goes to the cache.
//! Each of these can be a file system of its own. [`file_system_needs`] adds
//! up what each one has to hold, for one install or for a whole update.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use zoi_core::progress::Code;
use zoi_core::utils::FileSystem;
use zoi_core::{cache, sysroot, types, utils};
use zoi_db as db;
use zoi_resolver::local;

use crate::plan::InstallAction;
use crate::resolver::InstallNode;

/// Directories that are often file systems of their own.
const SYSTEM_DIRS: [&str; 9] = [
    "/",
    "/boot",
    "/boot/efi",
    "/efi",
    "/etc",
    "/home",
    "/opt",
    "/usr",
    "/var"
];

/// What a new kernel and its initramfs take in `/boot` at the very least.
/// They are made after the install, so no package's size covers them.
const BOOT_IMAGES: u64 = 32 * 1024 * 1024;

/// Two file systems that can share a pool do so when their free space
/// differs by less than this: other programs may write between two lookups.
const SAME_SPACE: u64 = 1024 * 1024;

/// One resolved graph and what is done for each of its packages.
#[derive(Clone, Copy)]
pub struct SpacePlan<'a> {
    /// The packages, by graph node ID.
    pub nodes: &'a HashMap<String, InstallNode>,
    /// What is done for each; a node without an action takes no space.
    pub actions: &'a HashMap<String, InstallAction>
}

/// What one directory has to hold.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Need {
    /// Bytes added that stay.
    added: u64,
    /// The largest set of old files kept beside the new ones until their
    /// package is installed.
    largest_replaced: u64
}

/// The [`SYSTEM_DIRS`] entry the absolute path `path` is in.
fn system_dir_of(path: &str) -> &'static str {
    SYSTEM_DIRS
        .iter()
        .copied()
        .filter(|dir| Path::new(path).starts_with(dir))
        .max_by_key(|dir| dir.len())
        .unwrap_or("/")
}

/// How many of a package's files go to each system directory, and how many
/// it has in all, from its published file list: `${usrroot}/...`, or
/// `data/[sub/]usrroot/...` in the list of an old build.
fn system_shares(
    files: &[String],
    sub: Option<&str>
) -> (BTreeMap<&'static str, u64>, u64) {
    let prefix =
        sub.map_or_else(|| "data/".to_string(), |sub| format!("data/{sub}/"));
    let mut shares = BTreeMap::new();
    let mut total = 0;
    for file in files {
        let in_root = if file.starts_with("${") {
            file.strip_prefix("${usrroot}/")
        } else if let Some(rel) = file.strip_prefix(&prefix) {
            rel.strip_prefix("usrroot/")
        } else {
            continue;
        };
        if file.ends_with('/') {
            continue;
        }
        total += 1;
        if let Some(rel) = in_root {
            *shares.entry(system_dir_of(&format!("/{rel}"))).or_insert(0) += 1;
        }
    }
    (shares, total)
}

/// Whether the package with the file list `files` is a kernel.
fn ships_kernel(files: &[String]) -> bool {
    files.iter().any(|file| {
        file.ends_with("/vmlinuz") && file.contains("/lib/modules/")
    })
}

/// `bytes * part / whole`, without overflow.
fn portion(bytes: u64, part: u64, whole: u64) -> u64 {
    if whole == 0 {
        return 0;
    }
    let portion = u128::from(bytes) * u128::from(part) / u128::from(whole);
    u64::try_from(portion).unwrap_or(u64::MAX)
}

/// The closest directory at or above `path` that exists.
fn existing_dir(path: &Path) -> &Path {
    path.ancestors()
        .find(|dir| dir.exists())
        .unwrap_or_else(|| Path::new("/"))
}

/// What a file system has to hold for a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSystemNeed {
    /// The directory on it that has to hold the most.
    pub path: PathBuf,
    /// The bytes needed, also for old files that are kept until their
    /// package is replaced.
    pub required: u64,
    /// The bytes that are free.
    pub available: u64
}

impl std::fmt::Display for FileSystemNeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: required {}, available {}",
            self.path.display(),
            utils::format_bytes(self.required),
            utils::format_bytes(self.available)
        )
    }
}

/// Adds up `needs` for each file system. `look` tells which one a directory
/// is on and how much space is free there. A directory for which that is
/// unknown is left out.
fn by_file_system(
    needs: &BTreeMap<PathBuf, Need>,
    look: impl Fn(&Path) -> Option<(FileSystem, u64)>
) -> Vec<FileSystemNeed> {
    /// Directories sharing their free space.
    struct Group<'a> {
        /// The file system they are on.
        on: FileSystem,
        /// The free space.
        free: u64,
        /// What all of them have to hold.
        need: Need,
        /// The one that has to hold the most.
        main: (&'a Path, u64)
    }
    let mut groups: Vec<Group<'_>> = Vec::new();
    for (path, need) in needs {
        let bytes = need.added.saturating_add(need.largest_replaced);
        if bytes == 0 {
            continue;
        }
        let Some((on, available)) = look(path) else {
            continue;
        };
        if let Some(group) = groups.iter_mut().find(|group| {
            group.on.id == on.id
                || (group.on.pooled
                    && on.pooled
                    && group.free.abs_diff(available) < SAME_SPACE)
        }) {
            group.free = group.free.min(available);
            group.need.added = group.need.added.saturating_add(need.added);
            group.need.largest_replaced =
                group.need.largest_replaced.max(need.largest_replaced);
            if bytes > group.main.1 {
                group.main = (path.as_path(), bytes);
            }
        } else {
            groups.push(Group {
                on,
                free: available,
                need: *need,
                main: (path.as_path(), bytes)
            });
        }
    }
    groups
        .into_iter()
        .map(|group| FileSystemNeed {
            path: group.main.0.to_path_buf(),
            required: group
                .need
                .added
                .saturating_add(group.need.largest_replaced),
            available: group.free
        })
        .collect()
}

/// Checks that each file system has the space it needs.
///
/// # Errors
///
/// Returns an error naming those without enough space.
pub fn check(needs: &[FileSystemNeed]) -> Result<()> {
    let short: Vec<String> = needs
        .iter()
        .filter(|need| need.required > need.available)
        .map(ToString::to_string)
        .collect();
    if short.is_empty() {
        return Ok(());
    }
    Err(Code::NoSpace
        .mark(anyhow!("Not enough disk space.\n  {}", short.join("\n  "))))
}

/// Prints what each file system has to hold, as part of a plan.
pub fn print(needs: &[FileSystemNeed]) {
    if needs.is_empty() {
        return;
    }
    println!("Disk space:");
    for need in needs {
        println!("  {need}");
    }
}

/// Whether a snapshot of `/` is taken before an update: the files it
/// replaces then keep their space.
fn snapshot_keeps_old_files() -> bool {
    use types::SnapshotPolicy::{ApplyOnly, Off};

    sysroot::get_sysroot().is_none()
        && Path::new("/.snapshots").is_dir()
        && utils::is_zoios()
        && zoi_core::config::read_config()
            .is_ok_and(|c| !matches!(c.snapshots, Off | ApplyOnly))
}

/// Adds up what each directory has to hold for `plans` (see
/// [`file_system_needs`]).
fn collect_needs(
    plans: &[SpacePlan<'_>],
    installed: &[types::InstallManifest]
) -> Result<BTreeMap<PathBuf, Need>> {
    let mut needs: BTreeMap<PathBuf, Need> = BTreeMap::new();
    let old_builds: BTreeMap<_, &types::InstallManifest> = installed
        .iter()
        .map(|m| {
            (
                (
                    m.scope,
                    m.repo.as_str(),
                    m.name.as_str(),
                    m.sub_package.as_deref()
                ),
                m
            )
        })
        .collect();
    let cache_dir = cache::get_archive_cache_root()?;
    let kept = snapshot_keeps_old_files();
    let mut seen = BTreeSet::new();
    let mut downloads = HashSet::new();
    for plan in plans {
        for (id, action) in plan.actions {
            let Some(node) = plan.nodes.get(id) else {
                continue;
            };
            // One package can be in several graphs of an update.
            if !seen.insert((
                node.pkg.scope,
                node.registry_handle.as_str(),
                node.pkg.repo.as_str(),
                id.as_str()
            )) {
                continue;
            }
            let recorded = node.pkg.installed_size.unwrap_or(0);
            let size = match action {
                InstallAction::DownloadAndInstall(details) => {
                    let url = details.info.final_url.as_str();
                    let cached = url
                        .rsplit('/')
                        .next()
                        .is_some_and(|name| cache_dir.join(name).exists());
                    if !cached && downloads.insert(url) {
                        let need = needs.entry(cache_dir.clone()).or_default();
                        need.added =
                            need.added.saturating_add(details.download_size);
                    }
                    if details.installed_size > 0 {
                        details.installed_size
                    } else {
                        recorded
                    }
                }
                InstallAction::InstallFromArchive(_)
                | InstallAction::BuildAndInstall => recorded
            };

            let sub = node.sub_package.as_deref();
            let files = if node.pkg.scope == types::Scope::System {
                db::get_package_files_from_db(
                    &node.registry_handle,
                    &node.pkg.name,
                    sub,
                    &node.pkg.repo
                )
                .ok()
                .flatten()
                .unwrap_or_default()
            } else {
                Vec::new()
            };
            let old = old_builds.get(&(
                node.pkg.scope,
                node.pkg.repo.as_str(),
                node.pkg.name.as_str(),
                sub
            ));
            let old_size = old
                .filter(|_| !kept)
                .and_then(|m| m.installed_size)
                .unwrap_or(0);

            let (shares, total) = system_shares(&files, sub);
            let mut in_system = 0;
            for (dir, count) in shares {
                let new_bytes = portion(size, count, total);
                let old_bytes = portion(old_size, count, total);
                in_system += new_bytes;
                let need =
                    needs.entry(sysroot::apply_sysroot(dir)).or_default();
                // These files replace the old ones. In the store the old
                // version stays until the update is done.
                need.added = need
                    .added
                    .saturating_add(new_bytes.saturating_sub(old_bytes));
                need.largest_replaced =
                    need.largest_replaced.max(old_bytes.min(new_bytes));
            }
            let store = needs
                .entry(local::get_store_base_dir(node.pkg.scope)?)
                .or_default();
            store.added =
                store.added.saturating_add(size.saturating_sub(in_system));

            if ships_kernel(&files)
                && utils::is_zoios()
                && old.is_none_or(|m| m.version != node.version)
            {
                let boot =
                    needs.entry(sysroot::apply_sysroot("/boot")).or_default();
                boot.added = boot.added.saturating_add(BOOT_IMAGES);
            }
        }
    }
    Ok(needs)
}

/// What each file system has to hold for everything `plans` downloads and
/// installs: the archives in the cache, and the files in the package store
/// and in the system's directories (`/usr`, `/boot`, ...).
///
/// Pass every graph of an update at once, so that packages installed one
/// after another are added up. `installed` are the installed packages: only
/// what a new build adds to the one it replaces counts in the system's
/// directories.
///
/// How a package's size is spread over directories is estimated from its
/// file list. Sizes and file lists the registry does not have count as
/// nothing, or as files in the store.
///
/// # Errors
///
/// Returns an error if Zoi's own directories cannot be determined.
pub fn file_system_needs(
    plans: &[SpacePlan<'_>],
    installed: &[types::InstallManifest]
) -> Result<Vec<FileSystemNeed>> {
    Ok(by_file_system(&collect_needs(plans, installed)?, |path| {
        let dir = existing_dir(path);
        Some((
            utils::file_system(dir).ok()?,
            utils::available_space(dir).ok()?
        ))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One mebibyte.
    const MIB: u64 = 1024 * 1024;

    /// A map of needs from paths and mebibytes.
    fn needs(entries: &[(&str, u64)]) -> BTreeMap<PathBuf, Need> {
        entries
            .iter()
            .map(|(path, mib)| {
                (
                    PathBuf::from(path),
                    Need {
                        added: mib * MIB,
                        largest_replaced: 0
                    }
                )
            })
            .collect()
    }

    /// The file system `id`, which shares its space with no other one.
    fn disk(id: &str) -> FileSystem {
        FileSystem {
            id: id.to_string(),
            pooled: false
        }
    }

    /// A full `/boot` is found although everything else has room.
    #[test]
    fn each_file_system_is_checked() {
        let free = |path: &Path| {
            Some(if path.starts_with("/boot") {
                (disk("boot"), 40 * MIB)
            } else {
                (disk("root"), 9000 * MIB)
            })
        };
        let check_needs = |entries: &[(&str, u64)]| {
            check(&by_file_system(&needs(entries), free))
        };
        let error = check_needs(&[("/boot", 60), ("/usr", 500)])
            .expect_err("/boot is too small");
        let text = error.to_string();
        assert!(text.contains("/boot"), "{text}");
        assert!(!text.contains("/usr"), "{text}");
        assert!(check_needs(&[("/boot", 30), ("/usr", 500)]).is_ok());
    }

    /// Directories on one file system share its space.
    #[test]
    fn directories_sharing_space_are_added_up() {
        let on_one = |usr: u64, var: u64| {
            by_file_system(&needs(&[("/usr", usr), ("/var", var)]), |_| {
                Some((disk("root"), 1000 * MIB))
            })
        };
        assert!(check(&on_one(600, 600)).is_err());
        assert!(check(&on_one(600, 300)).is_ok());
        // One line in a plan, named after what has to hold the most.
        assert_eq!(
            on_one(300, 600),
            [FileSystemNeed {
                path: PathBuf::from("/var"),
                required: 900 * MIB,
                available: 1000 * MIB
            }]
        );
    }

    /// Two disks with as much free space are still two, and one whose free
    /// space changes between two lookups is still one. Only file systems of
    /// a kind that shares space are told apart by it.
    #[test]
    fn file_systems_are_told_apart_by_what_they_are() {
        let check_on = |look: &dyn Fn(&Path) -> (FileSystem, u64)| {
            check(&by_file_system(
                &needs(&[("/usr", 600), ("/var", 600)]),
                |path| Some(look(path))
            ))
        };
        let name = |path: &Path| path.display().to_string();
        let free = |path: &Path| {
            if path.starts_with("/var") { 700 } else { 1000 }
        };
        assert!(check_on(&|path| (disk(&name(path)), 1000 * MIB)).is_ok());
        assert!(check_on(&|path| (disk("one"), free(path) * MIB)).is_err());

        let pooled = |path: &Path| FileSystem {
            id: name(path),
            pooled: true
        };
        assert!(check_on(&|path| (pooled(path), 1000 * MIB)).is_err());
        assert!(check_on(&|path| (pooled(path), free(path) * MIB)).is_ok());
    }

    /// Unknown free space never refuses an install.
    #[test]
    fn unknown_space_is_not_checked() {
        let unknown = by_file_system(&needs(&[("/usr", 600)]), |_| None);
        assert_eq!(unknown.len(), 0);
    }

    /// A file list is split by the directory each file goes to.
    #[test]
    fn files_are_counted_by_directory() {
        let files: Vec<String> = [
            "data/main/usrroot/usr/bin/a",
            "data/main/usrroot/usr/lib/b",
            "data/main/usrroot/boot/c",
            "data/main/usrroot/usrlocal",
            "data/main/pkgstore/d",
            "data/other/usrroot/usr/e"
        ]
        .iter()
        .map(|file| (*file).to_string())
        .collect();
        let (shares, total) = system_shares(&files, Some("main"));
        assert_eq!(total, 5);
        assert_eq!(shares.get("/usr"), Some(&2));
        assert_eq!(shares.get("/boot"), Some(&1));
        assert_eq!(shares.get("/"), Some(&1));

        // As builds publish it now, for each sub-package on its own.
        let files: Vec<String> = [
            "${pkgstore}/bin/a",
            "${usrhome}/.config/b",
            "${usrroot}/boot/c",
            "${usrroot}/usr/lib/d"
        ]
        .iter()
        .map(|file| (*file).to_string())
        .collect();
        for sub in [None, Some("main")] {
            let (shares, total) = system_shares(&files, sub);
            assert_eq!(total, 4);
            let expected = BTreeMap::from([("/boot", 1), ("/usr", 1)]);
            assert_eq!(shares, expected);
        }

        assert_eq!(portion(100, 2, 5), 40);
        assert_eq!(portion(100, 1, 0), 0);
    }
}
