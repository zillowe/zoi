//! Installing offline, from a package set on a USB stick or another volume:
//! a folder made with `zoi sync --output` and `zoi download --deps --db`
//! (see Zoi's `zoi_sync::offline_set`), or a plain folder of archives.
//!
//! The installer finds candidate folders on mounted volumes and on volumes
//! labelled [`LABEL`] (mounted read-only to look), and passes the one
//! chosen to `zoi system distro build --archives`: Zoi then verifies the
//! set's registries, installs only from its archives, and never touches
//! the network. A configuration names the folder by path, or as
//! `LABEL=<label>[/<subdirectory>]`, mounted when installing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use zoi_core::cache;

use crate::run::Runner;

/// The volume label the installer looks for package sets on.
pub const LABEL: &str = "ZOIOS-PKGS";

/// A package set's manifest file.
pub const MANIFEST_FILE: &str = "zoi-offline.json";

/// Where the installer mounts volumes it looks at, read-only.
pub const MOUNT_ROOT: &str = "/run/zoios-installer/pkgs";

/// What the installer reads of a set's manifest.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct ManifestSummary {
    /// The Zoi version that made it.
    #[serde(default)]
    pub zoi_version: String,
    /// The platform its archives are for.
    #[serde(default)]
    pub platform: String,
    /// Its registries.
    #[serde(default)]
    pub registries: Vec<RegistrySummary>,
    /// Its archives.
    #[serde(default)]
    pub archives: Vec<String>
}

/// A registry of a set, by handle.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct RegistrySummary {
    /// Its handle.
    #[serde(default)]
    pub handle: String
}

/// A folder packages can be installed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The folder.
    pub path: PathBuf,
    /// Its manifest, when it is a package set (else a folder of archives).
    pub manifest: Option<ManifestSummary>,
    /// The archives in it.
    pub archive_count: usize
}

impl Candidate {
    /// A one-line description.
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.manifest {
            Some(m) => format!(
                "{}: package set, {} archives, registries {}{}",
                self.path.display(),
                self.archive_count,
                m.registries
                    .iter()
                    .map(|r| r.handle.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                if m.zoi_version.is_empty() {
                    String::new()
                } else {
                    format!(" (Zoi {})", m.zoi_version)
                }
            ),
            None => format!(
                "{}: {} archives (no database: the live system's is used)",
                self.path.display(),
                self.archive_count
            )
        }
    }
}

/// The archives folder of `dir`: `archives/` in a set, else `dir`.
fn archives_of(dir: &Path) -> PathBuf {
    let inside = dir.join("archives");
    if dir.join(MANIFEST_FILE).is_file() || inside.is_dir() {
        inside
    } else {
        dir.to_path_buf()
    }
}

/// How many `.zpa` archives the folder of archives `dir` has: those that lie
/// loose, and those in the folders of repositories
/// ([`cache::archive_folder`]). Nobody made `dir` for archives unless `is_set`:
/// then it only counts as such a folder with loose ones, which are there
/// before any of the others, and nothing below it is read otherwise.
fn count_archives(dir: &Path, is_set: bool) -> usize {
    let is_archive = |name: &str| {
        Path::new(name)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("zpa"))
    };
    let has_loose = || {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| is_archive(&entry.file_name().to_string_lossy()))
    };
    if !is_set && !has_loose() {
        return 0;
    }
    cache::cached_files(dir)
        .iter()
        .filter(|file| {
            is_archive(&file.name)
                && (file.folder.as_os_str().is_empty()
                    || cache::folder_owner(&file.folder).is_some())
        })
        .count()
}

/// What `dir` offers to install from, if anything: a package set, or a
/// folder holding archives.
#[must_use]
pub fn inspect(dir: &Path) -> Option<Candidate> {
    let manifest = fs::read_to_string(dir.join(MANIFEST_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<ManifestSummary>(&text).ok());
    let archives = archives_of(dir);
    let archive_count = count_archives(&archives, archives != dir);
    (manifest.is_some() || archive_count > 0).then(|| Candidate {
        path: dir.to_path_buf(),
        manifest,
        archive_count
    })
}

/// The candidates in `roots` and the folders one and two levels below
/// them, sets first.
#[must_use]
pub fn find_in(roots: &[PathBuf]) -> Vec<Candidate> {
    let mut found = Vec::new();
    let mut seen = Vec::new();
    for root in roots {
        let mut dirs = vec![root.clone()];
        for level in [root.clone()]
            .into_iter()
            .chain(subdirectories(root))
            .collect::<Vec<_>>()
        {
            if level != *root {
                dirs.push(level.clone());
            }
            dirs.extend(subdirectories(&level));
        }
        for dir in dirs {
            // A set's own archives/ folder is not a candidate of its own.
            if dir.file_name().is_some_and(|n| n == "archives")
                && dir
                    .parent()
                    .is_some_and(|p| p.join(MANIFEST_FILE).is_file())
            {
                continue;
            }
            if seen.contains(&dir) {
                continue;
            }
            if let Some(candidate) = inspect(&dir) {
                seen.push(dir);
                found.push(candidate);
            }
        }
    }
    found.sort_by_key(|c| (c.manifest.is_none(), c.path.clone()));
    found
}

/// The directories directly in `dir`.
fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.is_symlink())
        .collect();
    dirs.sort();
    dirs
}

/// `lsblk --json` output, flattened.
#[derive(Debug, Deserialize)]
struct Lsblk {
    /// The devices.
    blockdevices: Vec<Volume>
}

/// A block device as `lsblk -J -l -o PATH,LABEL,FSTYPE,MOUNTPOINTS` gives
/// it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Volume {
    /// Its device.
    pub path: String,
    /// Its filesystem label.
    #[serde(default)]
    pub label: Option<String>,
    /// Its filesystem type.
    #[serde(default)]
    pub fstype: Option<String>,
    /// Where it is mounted.
    #[serde(default)]
    pub mountpoints: Vec<Option<String>>
}

/// Parses `lsblk -J -l -o PATH,LABEL,FSTYPE,MOUNTPOINTS` output.
///
/// # Errors
///
/// Returns an error if it is not lsblk's JSON.
pub fn parse_volumes(json: &str) -> Result<Vec<Volume>> {
    Ok(serde_json::from_str::<Lsblk>(json)
        .context("parsing lsblk")?
        .blockdevices)
}

/// Where packages may be: every mount point of `volumes` but the live
/// system's own and the install target, and the volumes labelled [`LABEL`]
/// that are not mounted (to mount).
#[must_use]
pub fn places(
    volumes: &[Volume],
    target: &Path
) -> (Vec<PathBuf>, Vec<String>) {
    let mut mounted = Vec::new();
    let mut to_mount = Vec::new();
    for volume in volumes {
        let points: Vec<&String> =
            volume.mountpoints.iter().flatten().collect();
        if points.is_empty() {
            if volume.label.as_deref() == Some(LABEL) {
                to_mount.push(volume.path.clone());
            }
            continue;
        }
        for point in points {
            let path = PathBuf::from(point);
            let skip = point == "/"
                || point == "[SWAP]"
                || path.starts_with(target)
                || ["/boot", "/efi", "/proc", "/sys", "/dev", "/run/archiso"]
                    .iter()
                    .any(|p| path.starts_with(p));
            if !skip {
                mounted.push(path);
            }
        }
    }
    (mounted, to_mount)
}

/// Finds the candidates on this machine's volumes, mounting the unmounted
/// ones labelled [`LABEL`] read-only under [`MOUNT_ROOT`] to look. One search
/// at a time does so: they mount at the same places.
#[must_use]
pub fn detect(target: &Path) -> Vec<Candidate> {
    /// Held while looking.
    static LOOKING: Mutex<()> = Mutex::new(());

    let _looking = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(json) = Runner::query(
        "lsblk",
        &["-J", "-l", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINTS"]
    ) else {
        return Vec::new();
    };
    let Ok(volumes) = parse_volumes(&json) else {
        return Vec::new();
    };
    let (mut roots, to_mount) = places(&volumes, target);
    for (i, device) in to_mount.iter().enumerate() {
        let dir = PathBuf::from(MOUNT_ROOT).join(i.to_string());
        if fs::create_dir_all(&dir).is_ok()
            && Runner::query(
                "mount",
                &["-o", "ro", device, &dir.to_string_lossy()]
            )
            .is_ok()
        {
            roots.push(dir);
        }
    }
    find_in(&roots)
}

/// Whether `spec` (a configuration's `offline_packages`) is well formed: an
/// absolute path, or `LABEL=<label>` with an optional `/<subdirectory>`.
#[must_use]
pub fn valid_spec(spec: &str) -> bool {
    match spec.strip_prefix("LABEL=") {
        Some(rest) => {
            let (label, sub) = rest.split_once('/').unwrap_or((rest, ""));
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
                && (sub.is_empty()
                    || crate::config::plain_path(&format!("/{sub}")))
        }
        None => crate::config::plain_path(spec)
    }
}

/// The folder `spec` names, mounting a `LABEL=` volume read-only first.
///
/// # Errors
///
/// Returns an error if the volume cannot be mounted.
pub fn folder(runner: &mut Runner, spec: &str) -> Result<PathBuf> {
    Ok(match spec.strip_prefix("LABEL=") {
        Some(rest) => {
            let (label, sub) = rest.split_once('/').unwrap_or((rest, ""));
            let mount = PathBuf::from(MOUNT_ROOT).join(label);
            if runner.dry_run() {
                runner.note(&format!(
                    "would mount the volume labelled {label} at {}",
                    mount.display()
                ));
            } else {
                fs::create_dir_all(&mount)?;
                let mounted = Runner::query(
                    "findmnt",
                    &["-n", "--mountpoint", &mount.to_string_lossy()]
                )
                .is_ok_and(|o| !o.trim().is_empty());
                if !mounted {
                    runner.run(
                        "mount",
                        &[
                            "-o",
                            "ro",
                            &format!("LABEL={label}"),
                            &mount.to_string_lossy()
                        ]
                    )?;
                }
            }
            if sub.is_empty() {
                mount
            } else {
                mount.join(sub)
            }
        }
        None => PathBuf::from(spec)
    })
}

/// [`folder`], holding packages.
///
/// # Errors
///
/// Returns an error if the volume cannot be mounted or the folder holds
/// nothing to install from.
pub fn resolve(runner: &mut Runner, spec: &str) -> Result<PathBuf> {
    let dir = folder(runner, spec)?;
    if runner.dry_run() {
        return Ok(dir);
    }
    if inspect(&dir).is_none() {
        bail!(
            "{} holds neither an offline package set (zoi-offline.json) nor \
             package archives",
            dir.display()
        );
    }
    Ok(dir)
}

/// What is wrong with installing from `candidate` on a `platform` machine.
///
/// # Errors
///
/// Returns an error saying what, when the set is for another platform.
pub fn check(candidate: &Candidate, platform: &str) -> Result<()> {
    if let Some(m) = &candidate.manifest
        && !m.platform.is_empty()
        && m.platform != platform
    {
        return Err(anyhow!(
            "the package set at {} is for {}, and this machine is {platform}",
            candidate.path.display(),
            m.platform
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a package set with `archives` into `dir`.
    fn make_set(dir: &Path, archives: &[&str]) {
        fs::create_dir_all(dir.join("archives")).expect("archives");
        fs::write(
            dir.join(MANIFEST_FILE),
            r#"{"format": 1, "zoi_version": "1.36.0", "platform": "linux-amd64",
              "registries": [{"handle": "zoidberg", "url": "u",
              "transport": "zrepo"}]}"#
        )
        .expect("manifest");
        for archive in archives {
            fs::write(dir.join("archives").join(archive), "x").expect("zpa");
        }
    }

    #[test]
    fn sets_and_archive_folders_are_found_on_a_volume() {
        let volume = tempfile::tempdir().expect("tempdir");
        make_set(
            &volume.path().join("parlex-set"),
            &["a-1-1.zpa", "b-1-1.zpa"]
        );
        fs::create_dir_all(volume.path().join("loose")).expect("loose");
        fs::write(volume.path().join("loose/c-1-1.zpa"), "x").expect("zpa");
        fs::create_dir_all(volume.path().join("photos")).expect("other");
        let found = find_in(&[volume.path().to_path_buf()]);
        let paths: Vec<PathBuf> =
            found.iter().map(|c| c.path.clone()).collect();
        assert_eq!(
            paths,
            [
                volume.path().join("parlex-set"),
                volume.path().join("loose")
            ],
            "the set first, never its own archives/ folder"
        );
        let set = found.first().expect("set");
        assert_eq!(set.archive_count, 2);
        assert_eq!(
            set.describe(),
            format!(
                "{}: package set, 2 archives, registries zoidberg (Zoi 1.36.0)",
                volume.path().join("parlex-set").display()
            )
        );
        assert!(check(set, "linux-amd64").is_ok());
        assert!(check(set, "linux-arm64").is_err());
    }

    /// Two packages can have archives of the same name: the second is in the
    /// folder of its repository.
    #[test]
    fn archives_in_the_folders_of_repositories_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (set, loose) = (dir.path().join("set"), dir.path().join("loose"));
        make_set(&set, &["a-1-1.zpa"]);
        let folder = cache::archive_folder("zoidberg", "main/python");
        for archives in [set.join("archives"), loose.clone()] {
            let folder = archives.join(&folder);
            fs::create_dir_all(&folder).expect("folder");
            for file in ["a-1-1.zpa", "a-1-1.zpa.sig"] {
                fs::write(folder.join(file), "x").expect("file");
            }
        }
        let count = |dir| inspect(dir).map_or(0, |found| found.archive_count);
        assert_eq!(count(&set), 2);
        // Nothing lies loose: another folder that has archives deep in it.
        assert_eq!(count(&loose), 0);
        fs::write(loose.join("b-1-1.zpa"), "x").expect("zpa");
        assert_eq!(count(&loose), 2);
    }

    #[test]
    fn volumes_are_looked_at_but_the_live_system_and_target() {
        let json = r#"{"blockdevices":[
          {"path":"/dev/sda1","label":"PARLEX","fstype":"iso9660","mountpoints":["/run/initramfs/live"]},
          {"path":"/dev/sdb1","label":"ZOIOS-PKGS","fstype":"exfat","mountpoints":[null]},
          {"path":"/dev/sdc1","label":"DATA","fstype":"ext4","mountpoints":["/run/media/live/DATA"]},
          {"path":"/dev/vda2","label":"root","fstype":"btrfs","mountpoints":["/mnt","/mnt/home"]},
          {"path":"/dev/zram0","label":null,"fstype":"swap","mountpoints":["[SWAP]"]}
        ]}"#;
        let volumes = parse_volumes(json).expect("lsblk");
        let (mounted, to_mount) = places(&volumes, Path::new("/mnt"));
        assert_eq!(
            mounted,
            [
                PathBuf::from("/run/initramfs/live"),
                PathBuf::from("/run/media/live/DATA")
            ]
        );
        assert_eq!(to_mount, ["/dev/sdb1"]);
    }

    #[test]
    fn specs_name_a_path_or_a_labelled_volume() {
        assert!(valid_spec("/run/media/live/USB/parlex-set"));
        assert!(valid_spec("LABEL=ZOIOS-PKGS"));
        assert!(valid_spec("LABEL=ZOIOS-PKGS/sets/2026-12"));
        assert!(!valid_spec("LABEL=bad label"));
        assert!(!valid_spec("relative/path"));
        assert!(!valid_spec("/x/../etc"));
        let mut runner = Runner::new(true, None);
        assert_eq!(
            resolve(&mut runner, "LABEL=ZOIOS-PKGS/set").expect("dry run"),
            PathBuf::from(MOUNT_ROOT).join("ZOIOS-PKGS/set")
        );
    }
}
