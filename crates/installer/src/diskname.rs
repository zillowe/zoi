//! Names of disks that stay: `/dev/sda` can be another disk at the next
//! start, or on the next computer, while the links in `/dev/disk/by-id` name
//! one by its model and serial number.
//!
//! A configuration may name disks and partitions by any link in `/dev/disk`.
//! [`find`] replaces these with the kernel's names, which everything else in
//! the installer uses, and [`stable`] puts the links into what is saved.

use std::path::Path;

use crate::config::{DiskConfig, InstallConfig};

/// Where udev keeps its links to disks.
const LINKS: &str = "/dev/disk/";

/// Every disk and partition `config` names by a path.
fn names(config: &mut InstallConfig) -> Vec<&mut String> {
    let mut names = Vec::new();
    match &mut config.disk {
        Some(DiskConfig::WholeDisk(disk) | DiskConfig::Beside(disk)) => {
            names.push(&mut disk.device);
            names.extend(&mut disk.raid_disks);
            names.extend(&mut disk.home_disk);
            names.extend(disk.shrink.as_mut().map(|s| &mut s.partition));
        }
        Some(DiskConfig::Manual(manual)) => {
            names.push(&mut manual.device);
            names
                .extend(manual.partitions.iter_mut().map(|p| &mut p.partition));
        }
        Some(DiskConfig::PreMounted) | None => {}
    }
    names.retain(|name| name.starts_with('/'));
    names
}

/// The device the link `name` below `links` leads to.
fn target(name: &str, links: &str) -> Option<String> {
    if !name.starts_with(links) || !crate::config::plain_path(name) {
        return None;
    }
    let device = std::fs::canonicalize(name).ok()?;
    device.to_str().map(str::to_string)
}

/// Whether the link `name` says nothing to people: a number the maker gave.
fn is_number(name: &str) -> bool {
    ["wwn-", "nvme-eui.", "nvme-nvme.", "scsi-2", "scsi-3"]
        .iter()
        .any(|start| name.starts_with(start))
}

/// The link in `by_id` that leads to `device`: the shortest with a model and
/// serial number, or else with only a number.
fn link(device: &str, by_id: &Path) -> Option<String> {
    let mut found: Vec<(bool, usize, String)> = std::fs::read_dir(by_id)
        .ok()?
        .flatten()
        .filter(|entry| {
            std::fs::canonicalize(entry.path())
                .is_ok_and(|to| to == Path::new(device))
        })
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let path = entry.path().to_str()?.to_string();
            crate::config::plain_path(&path).then_some((
                is_number(&name),
                name.len(),
                path
            ))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().next().map(|(_, _, path)| path)
}

/// Replaces the links in `config` with the devices they lead to. One that
/// is not on this machine stays, and is refused when the disks are checked.
pub fn find(config: &mut InstallConfig) {
    for name in names(config) {
        if let Some(device) = target(name, LINKS) {
            *name = device;
        }
    }
}

/// `config` as it is saved: with the disks that have one named by their link
/// in `/dev/disk/by-id`. The others, as those of some virtual machines, keep
/// the kernel's name.
#[must_use]
pub fn stable(config: &InstallConfig) -> InstallConfig {
    let mut config = config.clone();
    for name in names(&mut config) {
        if let Some(link) = link(name, &Path::new(LINKS).join("by-id")) {
            *name = link;
        }
    }
    config
}

// The links are Linux's.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::{Shrink, WholeDisk};

    #[test]
    fn a_disk_is_found_by_its_link_and_saved_by_it() {
        let dir = tempfile::tempdir().expect("dir");
        let top = dir.path().canonicalize().expect("path");
        let by_id = top.join("disk/by-id");
        std::fs::create_dir_all(&by_id).expect("directory");
        for disk in ["sda", "sda2", "sdb"] {
            std::fs::write(top.join(disk), "").expect("disk");
        }
        for (name, disk) in [
            ("wwn-0x5000", "sda"),
            ("ata-Maker_Disk_S1", "sda"),
            ("ata-Maker_Disk_S1_again", "sda"),
            ("ata-Maker_Disk_S1-part2", "sda2"),
            ("usb-Strange\\x20Name", "sdb"),
            ("ata-Gone", "sdc")
        ] {
            std::os::unix::fs::symlink(
                Path::new("../..").join(disk),
                by_id.join(name)
            )
            .expect("link");
        }
        let path = |name: &str| top.join(name).to_string_lossy().into_owned();
        // The temporary directory's name need not be a plain path.
        if !crate::config::plain_path(&path("")) {
            return;
        }
        let disk = path("disk/by-id/ata-Maker_Disk_S1");
        assert_eq!(link(&path("sda"), &by_id), Some(disk.clone()));
        assert_eq!(
            link(&path("sda2"), &by_id),
            Some(path("disk/by-id/ata-Maker_Disk_S1-part2"))
        );
        assert_eq!(link(&path("sdb"), &by_id), None);

        let links = path("disk/");
        assert_eq!(target(&disk, &links), Some(path("sda")));
        assert_eq!(target(&path("disk/by-id/ata-Gone"), &links), None);
        assert_eq!(target(&path("sda"), &links), None);
        let outside = path("disk/by-id/../../sda");
        assert_eq!(target(&outside, &links), None);
    }

    #[test]
    fn every_disk_of_a_configuration_is_looked_at() {
        let distro = crate::distro::Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        assert_eq!(names(&mut config), [] as [&mut std::string::String; 0]);
        let mut disk = WholeDisk::plain("/dev/sda");
        disk.raid_disks = vec!["/dev/sdb".to_string()];
        disk.home_disk = Some("/dev/sdc".to_string());
        disk.shrink = Some(Shrink {
            partition: "PARTUUID=abcd".to_string(),
            size_gib: 100
        });
        config.disk = Some(DiskConfig::WholeDisk(disk));
        assert_eq!(names(&mut config), ["/dev/sda", "/dev/sdb", "/dev/sdc"]);
        // What is not on this machine stays as it is.
        let missing = "/dev/disk/by-id/ata-not-here";
        config.disk = Some(DiskConfig::WholeDisk(WholeDisk::plain(missing)));
        let before = config.clone();
        find(&mut config);
        assert_eq!(config, before);
    }
}
