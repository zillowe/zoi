//! Closing what an installation opened, so another can be tried without
//! restarting the live system.
//!
//! A [`Runner`] keeps a list ([`Opened`]) of what its commands left open:
//! mounts, LUKS volumes, volume groups, arrays, pools, and the partitions
//! added beside other systems. Closing goes through it backwards. What was
//! open before the installation, as filesystems the user mounted, is not in
//! it and stays.

use std::path::Path;

use anyhow::{Context, Result};

use crate::run::Runner;

/// Something an installation left open.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// A filesystem mounted at this directory.
    Mount(String),
    /// The LUKS volume of this name.
    Luks(String),
    /// The LVM volume group of this name.
    VolumeGroup(String),
    /// An mdadm array, and what it is made of.
    Array(String, Vec<String>),
    /// The ZFS pool of this name.
    Zfs(String),
    /// The Stratis pool of this name.
    Stratis(String),
    /// The filesystem of this name in a Stratis pool.
    StratisFilesystem(String, String),
    /// Partitions added to a disk with others.
    Partitions(String, Vec<String>)
}

impl Item {
    /// What `program` opened, run with `args`.
    fn opened_by(program: &str, args: &[&str]) -> Option<Self> {
        let last = || args.last().map(ToString::to_string);
        match (program, args) {
            ("mount", _) => last().map(Self::Mount),
            ("cryptsetup", ["open", ..]) => last().map(Self::Luks),
            ("vgcreate", _) => args
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(|name| Self::VolumeGroup((*name).to_string())),
            ("mdadm", ["--create", device, rest @ ..]) => Some(Self::Array(
                (*device).to_string(),
                rest.iter()
                    .filter(|a| !a.starts_with('-'))
                    .map(ToString::to_string)
                    .collect()
            )),
            ("zpool", ["create", ..]) => {
                Some(Self::Zfs(crate::zfs::POOL.to_string()))
            }
            ("stratis", ["pool", "create", pool, ..]) => {
                Some(Self::Stratis((*pool).to_string()))
            }
            ("stratis", ["filesystem", "create", pool, name]) => {
                Some(Self::StratisFilesystem(
                    (*pool).to_string(),
                    (*name).to_string()
                ))
            }
            _ => None
        }
    }

    /// Whether `program`, run with `args`, closed this.
    fn closed_by(&self, program: &str, args: &[&str]) -> bool {
        let last = args.last().copied().unwrap_or_default();
        match self {
            Self::Mount(dir) => {
                program == "umount"
                    && (dir == last
                        || (args.contains(&"-R")
                            && Path::new(dir).starts_with(last)))
            }
            Self::Luks(name) => {
                program == "cryptsetup"
                    && args.first() == Some(&"close")
                    && name == last
            }
            _ => false
        }
    }

    /// Whether it is still open, as far as that can be seen: it may have
    /// been closed by hand since.
    fn is_open(&self) -> bool {
        match self {
            Self::Mount(dir) => {
                Runner::query("findmnt", &["-n", "--mountpoint", dir])
                    .is_ok_and(|found| !found.trim().is_empty())
            }
            Self::Luks(name) => Path::new("/dev/mapper")
                .join(name)
                .symlink_metadata()
                .is_ok(),
            Self::Array(device, _) => {
                Path::new(device).symlink_metadata().is_ok()
            }
            Self::Partitions(_, nodes) => {
                nodes.iter().any(|node| Path::new(node).exists())
            }
            Self::VolumeGroup(_)
            | Self::Zfs(_)
            | Self::Stratis(_)
            | Self::StratisFilesystem(..) => true
        }
    }

    /// The commands that close it, in order. What only the stopped
    /// installation made and the next one could stumble over is removed.
    fn commands(&self) -> Vec<Vec<&str>> {
        match self {
            // With what the packages' installation left mounted in it.
            Self::Mount(dir) => vec![vec!["umount", "-R", dir]],
            Self::Luks(name) => vec![vec!["cryptsetup", "close", name]],
            Self::VolumeGroup(name) => vec![vec!["vgchange", "-an", name]],
            Self::Array(device, parts) => {
                let mut zero = vec!["mdadm", "--zero-superblock"];
                zero.extend(parts.iter().map(String::as_str));
                vec![vec!["mdadm", "--stop", device], zero]
            }
            Self::Zfs(name) => vec![vec!["zpool", "export", name]],
            Self::Stratis(name) => {
                vec![vec!["stratis", "pool", "destroy", name]]
            }
            Self::StratisFilesystem(pool, name) => {
                vec![vec!["stratis", "filesystem", "destroy", pool, name]]
            }
            Self::Partitions(disk, nodes) => {
                let mut delete = vec!["sfdisk", "--delete", disk];
                delete.extend(nodes.iter().filter_map(|node| {
                    let stem =
                        node.trim_end_matches(|c: char| c.is_ascii_digit());
                    node.get(stem.len()..)
                }));
                vec![delete]
            }
        }
    }
}

/// What an installation left open, in the order it was opened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opened(Vec<Item>);

impl Opened {
    /// Whether nothing is left open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Notes what `program`, run with `args`, opened or closed.
    pub(crate) fn note(&mut self, program: &str, args: &[&str]) {
        self.0.retain(|item| !item.closed_by(program, args));
        self.0.extend(Item::opened_by(program, args));
    }

    /// Notes that the partitions `nodes` were added to `disk`, which has
    /// others.
    pub(crate) fn note_partitions(&mut self, disk: &str, nodes: Vec<String>) {
        self.0.push(Item::Partitions(disk.to_string(), nodes));
    }

    /// Closes everything with `runner`, the last opened first. After an
    /// error, what is left is still in here, to be tried again.
    ///
    /// # Errors
    ///
    /// Returns an error if something cannot be closed, because a program
    /// still uses it for example.
    pub fn close(&mut self, runner: &mut Runner) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        runner.stage("Closing what the installation opened");
        while let Some(item) = self.0.last() {
            if item.is_open() {
                if !matches!(item, Item::Mount(_)) {
                    runner.run("udevadm", &["settle"])?;
                }
                for command in item.commands() {
                    let Some((program, args)) = command.split_first() else {
                        continue;
                    };
                    runner.run(program, args).with_context(|| match item {
                        Item::Mount(dir) => format!(
                            "{dir} cannot be unmounted (\"fuser -vm {dir}\" \
                             lists what uses it)"
                        ),
                        _ => "it is still in use".to_string()
                    })?;
                }
            }
            self.0.pop();
        }
        // The disks are listed next.
        runner.run("udevadm", &["settle"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What closes `opened`, a command a line, the first to run first.
    fn closing(opened: &Opened) -> Vec<String> {
        opened
            .0
            .iter()
            .rev()
            .flat_map(Item::commands)
            .map(|command| command.join(" "))
            .collect()
    }

    #[test]
    fn everything_is_closed_backwards() {
        let mut opened = Opened::default();
        let steps: [(&str, &[&str]); 9] = [
            ("wipefs", &["--all", "/dev/vda"]),
            (
                "mdadm",
                &[
                    "--create",
                    "/dev/md/root",
                    "--run",
                    "--level=1",
                    "/dev/vda2",
                    "/dev/vdb2"
                ]
            ),
            (
                "cryptsetup",
                &["luksFormat", "--type", "luks2", "/dev/md/root"]
            ),
            (
                "cryptsetup",
                &["open", "--key-file=-", "/dev/md/root", "cryptlvm"]
            ),
            ("vgcreate", &["--yes", "zoios", "/dev/mapper/cryptlvm"]),
            ("mount", &["-o", "subvolid=5", "/dev/zoios/root", "/mnt"]),
            ("umount", &["/mnt"]),
            ("mount", &["-o", "subvol=@", "/dev/zoios/root", "/mnt"]),
            ("mount", &["/dev/vda1", "/mnt/boot"])
        ];
        for (program, args) in steps {
            opened.note(program, args);
        }
        assert_eq!(
            closing(&opened),
            [
                "umount -R /mnt/boot",
                "umount -R /mnt",
                "vgchange -an zoios",
                "cryptsetup close cryptlvm",
                "mdadm --stop /dev/md/root",
                "mdadm --zero-superblock /dev/vda2 /dev/vdb2"
            ]
        );
        opened.note("umount", &["-R", "/mnt"]);
        opened.note("cryptsetup", &["close", "cryptlvm"]);
        assert_eq!(
            closing(&opened),
            [
                "vgchange -an zoios",
                "mdadm --stop /dev/md/root",
                "mdadm --zero-superblock /dev/vda2 /dev/vdb2"
            ]
        );
    }

    #[test]
    fn pools_and_added_partitions_go() {
        let mut opened = Opened::default();
        opened.note_partitions(
            "/dev/nvme0n1",
            vec!["/dev/nvme0n1p5".to_string(), "/dev/nvme0n1p12".to_string()]
        );
        opened.note("stratis", &["pool", "create", "zoios-2", "/dev/vda2"]);
        opened.note("stratis", &["filesystem", "create", "zoios-2", "root"]);
        opened.note("zpool", &["create", "-f", "zoios", "/dev/vdb2"]);
        assert_eq!(
            closing(&opened),
            [
                "zpool export zoios",
                "stratis filesystem destroy zoios-2 root",
                "stratis pool destroy zoios-2",
                "sfdisk --delete /dev/nvme0n1 5 12"
            ]
        );
    }

    #[test]
    fn a_dry_run_opens_nothing() {
        let mut runner = Runner::new(true, None);
        runner.run("mount", &["/dev/vda2", "/mnt"]).expect("shown");
        runner.added_partitions("/dev/vda", vec!["/dev/vda3".to_string()]);
        let mut opened = runner.opened();
        assert_eq!(opened, Opened::default());
        opened.close(&mut runner).expect("nothing to do");
    }
}
