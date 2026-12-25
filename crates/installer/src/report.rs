//! Saving to a USB drive: the installation's log, when it stopped, or the
//! configuration. The live system forgets everything at the next boot.
//!
//! The report is one text file: the installer's log, what the commands
//! printed (when the installer read it), the kernel's warnings and the
//! disks. None of them hold the passwords the installer knows, nor the
//! configuration's own commands; what those print is in it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::config::{
    CONFIG_FILE, CREDENTIALS_FILE, Credentials, InstallConfig
};
use crate::run::Runner;

/// Where a drive is mounted while something is written to it.
const MOUNT_POINT: &str = "/run/zoios-installer/drive";

/// Filesystems the report can be written to.
const WRITABLE: [&str; 6] = ["vfat", "exfat", "ext4", "ext3", "btrfs", "xfs"];

/// The most the kernel's messages add to a report, in bytes.
const KERNEL_LOG_BYTES: usize = 200_000;

/// A filesystem on a removable drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// Its device (`/dev/sdb1`).
    pub device: String,
    /// Its label, or empty.
    pub label: String,
    /// Its size, for people (`57.7G`).
    pub size: String,
    /// Where it is mounted, when it is.
    pub mounted: Option<PathBuf>
}

impl Drive {
    /// It, in a line.
    #[must_use]
    pub fn describe(&self) -> String {
        if self.label.is_empty() {
            format!("{} ({})", self.device, self.size)
        } else {
            format!("{} ({}, {})", self.label, self.device, self.size)
        }
    }
}

/// `lsblk -J -l` output.
#[derive(Deserialize)]
struct Lsblk {
    /// The disks and partitions.
    blockdevices: Vec<Block>
}

/// A disk or partition in it.
#[derive(Deserialize)]
struct Block {
    /// Its device.
    path: String,
    /// The disk a partition is on (`sdb`).
    pkname: Option<String>,
    /// Its filesystem.
    fstype: Option<String>,
    /// The filesystem's label.
    label: Option<String>,
    /// Its size, for people.
    size: Option<String>,
    /// It can be unplugged.
    #[serde(default)]
    hotplug: bool,
    /// It is read-only.
    #[serde(default)]
    ro: bool,
    /// Where it is mounted.
    mountpoint: Option<String>
}

impl Block {
    /// The disk it is on, or is.
    fn disk(&self) -> &str {
        self.pkname.as_deref().unwrap_or_else(|| {
            self.path.strip_prefix("/dev/").unwrap_or(&self.path)
        })
    }

    /// Whether it is (on) the live medium.
    fn is_live(&self) -> bool {
        self.fstype.as_deref() == Some("iso9660")
            || self
                .mountpoint
                .as_deref()
                .is_some_and(|m| m.starts_with("/run/initramfs"))
    }
}

/// The drives a report can be saved to, in the output of `lsblk -J -l -o
/// PATH,PKNAME,FSTYPE,LABEL,SIZE,HOTPLUG,RO,MOUNTPOINT`: not the live
/// medium, nor what is mounted for the installation at `target`.
///
/// # Errors
///
/// Returns an error if `json` cannot be read.
pub fn parse_drives(json: &str, target: &Path) -> Result<Vec<Drive>> {
    let parsed: Lsblk = serde_json::from_str(json).context("parsing lsblk")?;
    let live: Vec<&str> = parsed
        .blockdevices
        .iter()
        .filter(|b| b.is_live())
        .map(Block::disk)
        .collect();
    Ok(parsed
        .blockdevices
        .iter()
        .filter(|b| {
            b.hotplug
                && !b.ro
                && b.fstype.as_deref().is_some_and(|fs| WRITABLE.contains(&fs))
                && !live.contains(&b.disk())
                && !b
                    .mountpoint
                    .as_ref()
                    .is_some_and(|m| Path::new(m).starts_with(target))
        })
        .map(|b| Drive {
            device: b.path.clone(),
            label: b.label.clone().unwrap_or_default(),
            size: b.size.clone().unwrap_or_default(),
            mounted: b.mountpoint.as_ref().map(PathBuf::from)
        })
        .collect())
}

/// The removable drives attached now, for an installation into `target`.
///
/// # Errors
///
/// Returns an error if `lsblk` fails.
pub fn drives(target: &Path) -> Result<Vec<Drive>> {
    let json = Runner::query(
        "lsblk",
        &[
            "-J",
            "-l",
            "-o",
            "PATH,PKNAME,FSTYPE,LABEL,SIZE,HOTPLUG,RO,MOUNTPOINT"
        ]
    )?;
    parse_drives(&json, target)
}

/// The end of `text`, at most `most` bytes of it, from the start of a line.
fn tail(text: &str, most: usize) -> &str {
    let mut from = text.len().saturating_sub(most);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let end = text.get(from..).unwrap_or_default();
    if from == 0 {
        return end;
    }
    end.split_once('\n').map_or(end, |(_, rest)| rest)
}

/// The report: `error`, the log at `log`, the `output` the commands
/// printed, the kernel's warnings and the disks.
#[must_use]
pub fn text(log: &Path, error: &str, output: &[String]) -> String {
    let mut report = format!(
        "zoios-installer {}\n\nThe installation stopped:\n{error}\n",
        env!("CARGO_PKG_VERSION")
    );
    let mut section = |title: &str, body: &str| {
        let _ = write!(report, "\n===== {title} =====\n{}\n", body.trim_end());
    };
    section(
        "The log",
        &std::fs::read_to_string(log).unwrap_or_else(|e| {
            format!("{} cannot be read: {e}", log.display())
        })
    );
    if !output.is_empty() {
        section("What the commands printed", &output.join("\n"));
    }
    let query = |program: &str, args: &[&str]| {
        Runner::query(program, args).unwrap_or_else(|e| format!("{e:#}"))
    };
    section(
        "The kernel's warnings",
        tail(
            &query(
                "journalctl",
                &["-k", "-b", "-p", "warning", "--no-pager", "-o", "short"]
            ),
            KERNEL_LOG_BYTES
        )
    );
    section(
        "The disks",
        &query("lsblk", &["-o", "NAME,TYPE,FSTYPE,SIZE,MODEL,MOUNTPOINTS"])
    );
    report
}

/// The report's file name, for `seconds` since 1970: a second try does not
/// replace the first one's.
fn file_name(seconds: u64) -> String {
    format!("zoios-installer-{seconds}.log")
}

/// Writes `report` to a new file in `dir`, all of it on the drive before it
/// returns the file's name.
///
/// # Errors
///
/// Returns an error if it cannot be written.
pub fn write(dir: &Path, report: &str) -> Result<String> {
    use std::io::Write as _;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let name = file_name(seconds);
    let path = dir.join(&name);
    let mut file = std::fs::File::create_new(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(report.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(name)
}

/// Saves `report` on `drive`. Returns the name of the file at the top of the
/// drive.
///
/// # Errors
///
/// As [`on_drive`].
pub fn save(drive: &Drive, report: &str) -> Result<String> {
    on_drive(drive, |dir| write(dir, report))
}

/// Has `write` write to the top of `drive`, mounting it for that unless it is
/// mounted. All of it is on the drive afterwards, which can be unplugged.
///
/// # Errors
///
/// Returns an error if the drive cannot be mounted or written, or not be
/// unmounted again (then it is not safe to unplug).
pub fn on_drive<T>(
    drive: &Drive,
    write: impl FnOnce(&Path) -> Result<T>
) -> Result<T> {
    if let Some(dir) = &drive.mounted {
        let written = write(dir)?;
        Runner::query("sync", &["-f", &dir.to_string_lossy()])?;
        return Ok(written);
    }
    std::fs::create_dir_all(MOUNT_POINT)
        .with_context(|| format!("creating {MOUNT_POINT}"))?;
    Runner::query(
        "mount",
        &["-o", "nosuid,nodev,noexec", &drive.device, MOUNT_POINT]
    )?;
    let written = write(Path::new(MOUNT_POINT));
    let unmounted = Runner::query("umount", &[MOUNT_POINT]);
    let written = written?;
    unmounted.map_err(|e| {
        anyhow!("it is written, but the drive is still in use: {e:#}")
    })?;
    Ok(written)
}

/// Where the configuration is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// At the top of a USB drive.
    Drive(Drive),
    /// In a directory.
    Directory(PathBuf)
}

/// Saves `config` and `credentials` at `place`, the credentials encrypted
/// with `password` if there is one. Returns what to tell the user.
///
/// # Errors
///
/// Returns an error if they cannot be written.
pub fn save_config(
    place: &Place,
    config: &InstallConfig,
    credentials: &Credentials,
    password: Option<&str>
) -> Result<String> {
    match place {
        Place::Directory(dir) => {
            let (config, creds) = config.save(credentials, dir, password)?;
            Ok(format!(
                "Saved {} and {}.\nInstall the same system with:\n  \
                 zoios-installer --config {} --creds {}",
                config.display(),
                creds.display(),
                config.display(),
                creds.display()
            ))
        }
        Place::Drive(drive) => {
            on_drive(drive, |dir| config.save(credentials, dir, password))?;
            Ok(format!(
                "Saved {CONFIG_FILE} and {CREDENTIALS_FILE} on {}. You can \
                 unplug the drive.\nA drive with the label {} is found by the \
                 installer when it starts. With another one, mount it and \
                 give both files:\n  zoios-installer --config \
                 /mnt/{CONFIG_FILE} --creds /mnt/{CREDENTIALS_FILE}",
                drive.describe(),
                crate::answers::LABEL
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live USB stick, a second one, an internal disk, a stick in use by
    /// the installation, and one with a filesystem that is only read.
    const LSBLK: &str = r#"{"blockdevices": [
      {"path":"/dev/sda","pkname":null,"fstype":"iso9660","label":"PARLEX",
       "size":"28.6G","hotplug":true,"ro":false,"mountpoint":"/run/initramfs/live"},
      {"path":"/dev/sda3","pkname":"sda","fstype":"ext4","label":"persist",
       "size":"20G","hotplug":true,"ro":false,"mountpoint":null},
      {"path":"/dev/sdb","pkname":null,"fstype":null,"label":null,
       "size":"57.7G","hotplug":true,"ro":false,"mountpoint":null},
      {"path":"/dev/sdb1","pkname":"sdb","fstype":"vfat","label":"STICK",
       "size":"57.7G","hotplug":true,"ro":false,"mountpoint":null},
      {"path":"/dev/sdc1","pkname":"sdc","fstype":"exfat","label":null,
       "size":"8G","hotplug":true,"ro":false,"mountpoint":"/run/media/a"},
      {"path":"/dev/sdd1","pkname":"sdd","fstype":"ext4","label":"new",
       "size":"64G","hotplug":true,"ro":false,"mountpoint":"/mnt/home"},
      {"path":"/dev/sde1","pkname":"sde","fstype":"ntfs","label":"w",
       "size":"64G","hotplug":true,"ro":false,"mountpoint":null},
      {"path":"/dev/nvme0n1p1","pkname":"nvme0n1","fstype":"vfat",
       "label":"SYSTEM","size":"300M","hotplug":false,"ro":false,
       "mountpoint":null}
    ]}"#;

    #[test]
    fn only_other_removable_drives_are_offered() {
        let drives = parse_drives(LSBLK, Path::new("/mnt")).expect("drives");
        let names: Vec<String> = drives.iter().map(Drive::describe).collect();
        assert_eq!(
            names,
            ["STICK (/dev/sdb1, 57.7G)", "/dev/sdc1 (8G)"],
            "{drives:?}"
        );
        assert_eq!(
            drives.get(1).and_then(|d| d.mounted.clone()),
            Some(PathBuf::from("/run/media/a"))
        );
        assert!(parse_drives("nonsense", Path::new("/mnt")).is_err());
    }

    #[test]
    fn the_report_has_the_error_the_log_and_the_output() {
        let dir = tempfile::tempdir().expect("dir");
        let log = dir.path().join("install.log");
        std::fs::write(&log, "$ mkfs.ext4 /dev/vda2\n").expect("log");
        let report = text(&log, "mkfs.ext4 failed", &["no space".to_string()]);
        for part in ["mkfs.ext4 failed", "$ mkfs.ext4 /dev/vda2", "no space"] {
            assert!(report.contains(part), "{report}");
        }
        let drive = Drive {
            device: "/dev/sdc1".to_string(),
            label: String::new(),
            size: "8G".to_string(),
            mounted: Some(dir.path().to_path_buf())
        };
        let name = save(&drive, &report).expect("saved");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(name)).expect("report"),
            report
        );
        // Without a log it still says so.
        let none = text(&dir.path().join("none"), "stopped", &[]);
        assert!(none.contains("cannot be read"), "{none}");
        assert!(!none.contains("What the commands printed"), "{none}");
    }

    #[test]
    fn the_configuration_is_saved_on_a_drive() {
        let dir = tempfile::tempdir().expect("dir");
        let drive = Drive {
            device: "/dev/sdc1".to_string(),
            label: "STICK".to_string(),
            size: "8G".to_string(),
            mounted: Some(dir.path().to_path_buf())
        };
        let distro = crate::distro::Distro::builtin().expect("distro");
        let config = InstallConfig::defaults(&distro);
        let credentials = Credentials::default();
        let place = Place::Drive(drive);
        let text = save_config(&place, &config, &credentials, Some("secret"))
            .expect("saved");
        assert!(text.contains("STICK (/dev/sdc1, 8G)"), "{text}");
        let saved: InstallConfig = crate::config::read_json(
            &dir.path().join(CONFIG_FILE).to_string_lossy()
        )
        .expect("read");
        assert_eq!(saved, config);
        let sealed = std::fs::read_to_string(dir.path().join(CREDENTIALS_FILE))
            .expect("credentials");
        assert!(crate::seal::is_sealed(&sealed), "{sealed}");
    }

    #[test]
    fn a_long_text_keeps_whole_lines_of_its_end() {
        assert_eq!(tail("one\ntwo\nthree\n", 100), "one\ntwo\nthree\n");
        assert_eq!(tail("one\ntwo\nthree\n", 8), "three\n");
        assert_eq!(tail("ééé\nend", 6), "end");
    }
}
