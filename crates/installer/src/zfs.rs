//! `/` on ZFS: a pool of the installer's own, on one disk or mirrored
//! across several, with datasets where btrfs would have subvolumes.
//!
//! The datasets are mounted by `/etc/fstab` (`mountpoint=legacy`), like
//! every other filesystem the installer makes, and dracut finds `/` with
//! `root=ZFS=<dataset>`. Encryption is LUKS2 below the pool, as for the
//! other filesystems, so what unlocks it stays the same.
//!
//! A pool remembers which computer used it last, by `/etc/hostid`, and is
//! not imported by another unless it was exported. The new system gets the
//! live system's, so it starts however the installation ended.
//!
//! Live systems do not come with ZFS: choosing it installs its programs and
//! the modules of the running kernel into the live system ([`prepare`]),
//! before any disk is touched.

use std::path::Path;

use anyhow::{Context, Result, anyhow};

use crate::disk::{Layout, MountedFs};
use crate::distro::Distro;
use crate::run::Runner;

/// The pool the installer creates.
pub const POOL: &str = "zoios";

/// Where the computer's number for ZFS is kept.
const HOST_ID: &str = "/etc/hostid";

/// The datasets the installer creates and where they are mounted, `/`
/// first.
pub const DATASETS: [(&str, &str); 4] = [
    ("root", "/"),
    ("home", "/home"),
    ("log", "/var/log"),
    ("cache", "/var/cache")
];

/// Whether this (live) system can make a pool: it has the programs and its
/// kernel the module.
#[must_use]
pub fn usable() -> bool {
    Runner::query("zpool", &["--help"]).is_ok()
        && (Path::new("/sys/module/zfs").exists()
            || Runner::query("modinfo", &["-F", "version", "zfs"]).is_ok())
}

/// `package` (`@repo/name:sub`) as the build of it that is `installed`
/// (package names and full versions), when one is: modules only load into
/// the kernel they were built with, which the registry may have replaced.
fn pinned(package: &str, installed: &[(String, String)]) -> String {
    let base = package.rsplit_once(':').map_or(package, |(base, _)| base);
    installed.iter().find(|(name, _)| name == base).map_or_else(
        || package.to_string(),
        |(_, version)| format!("{package}@{version}")
    )
}

/// Makes this live system able to create a pool, when it is not yet: with
/// the packages of `distro`'s `zfs` feature, from the registries or, with
/// `offline`, from that package set.
///
/// # Errors
///
/// Returns an error if they cannot be installed, or are not for the kernel
/// that runs. Nothing on the disks was changed then.
pub fn prepare(
    runner: &mut Runner,
    distro: &Distro,
    zoi: &str,
    offline: Option<&str>
) -> Result<()> {
    if !runner.dry_run() && usable() {
        return Ok(());
    }
    runner.stage("Adding ZFS to this live system");
    let installed: Vec<(String, String)> = if runner.dry_run() {
        Vec::new()
    } else {
        zoi_resolver::local::get_installed_packages()?
            .into_iter()
            .map(|p| {
                let version = zoi_core::version::file_version(
                    p.epoch,
                    &p.version,
                    &p.revision
                );
                (format!("@{}/{}", p.repo, p.name), version)
            })
            .collect()
    };
    let packages: Vec<String> = distro
        .feature("zfs")
        .iter()
        .map(|p| pinned(p, &installed))
        .collect();
    let mut args = vec!["install", "--yes"];
    if let Some(dir) = offline {
        args.extend(["--archives", dir]);
    }
    args.extend(packages.iter().map(String::as_str));
    let failed = "ZFS cannot be used from this live system, so nothing was \
                  changed on the disks. Its modules have to be for the kernel \
                  that runs: start from a current image, or choose another \
                  filesystem";
    runner.run(zoi, &args).context(failed)?;
    if runner.dry_run() || usable() {
        Ok(())
    } else {
        Err(anyhow!(failed))
    }
}

/// The `zpool create` arguments for a pool on `devices` (mirrored when
/// there are several), compressed with zstd when `compress`.
#[must_use]
pub fn create_args(devices: &[&str], compress: bool) -> Vec<String> {
    let compression = if compress {
        "compression=zstd"
    } else {
        "compression=off"
    };
    let mut args: Vec<String> = ["create", "-f"].map(String::from).into();
    // 4 KiB sectors, which disks have even when they say 512 bytes. No
    // cache file: the pool is found by looking at the disks.
    for option in ["ashift=12", "autotrim=on", "cachefile=none"] {
        args.extend(["-o".to_string(), option.to_string()]);
    }
    for property in [
        "acltype=posixacl",
        "xattr=sa",
        "dnodesize=auto",
        "atime=off",
        compression,
        "canmount=off",
        "mountpoint=none"
    ] {
        args.extend(["-O".to_string(), property.to_string()]);
    }
    args.push(POOL.to_string());
    if devices.len() > 1 {
        args.push("mirror".to_string());
    }
    args.extend(devices.iter().map(ToString::to_string));
    args
}

/// Creates the pool on `devices` and its datasets, mounts them at `target`
/// and adds them to `layout`.
///
/// # Errors
///
/// Returns an error if a step fails.
pub fn create(
    runner: &mut Runner,
    devices: &[&str],
    compress: bool,
    target: &Path,
    layout: &mut Layout
) -> Result<()> {
    runner.run("modprobe", &["zfs"])?;
    if runner.dry_run() || !Path::new(HOST_ID).exists() {
        runner.run("zgenhostid", &[])?;
    }
    let args = create_args(devices, compress);
    runner.run(
        "zpool",
        &args.iter().map(String::as_str).collect::<Vec<_>>()
    )?;
    let target = target.to_string_lossy();
    for (name, mount) in DATASETS {
        let dataset = format!("{POOL}/{name}");
        runner.run("zfs", &["create", "-o", "mountpoint=legacy", &dataset])?;
        let dir = format!("{}{mount}", target.trim_end_matches('/'));
        runner.run("mkdir", &["-p", &dir])?;
        runner.run("mount", &["-t", "zfs", &dataset, &dir])?;
        layout.filesystems.push(MountedFs {
            device: dataset,
            mount: mount.to_string(),
            fstype: "zfs".to_string(),
            options: "defaults".to_string()
        });
    }
    layout.root_device = format!("ZFS={POOL}/root");
    layout.root_fstype = "zfs".to_string();
    Ok(())
}

/// Gives the new system at `target` this one's `/etc/hostid`, before its
/// initramfs is made. Nothing to do when this one has none, which a pool
/// made and mounted by hand allows.
///
/// # Errors
///
/// Returns an error if it cannot be copied.
pub fn copy_host_id(runner: &mut Runner, target: &Path) -> Result<()> {
    let from = Path::new(HOST_ID);
    if !runner.dry_run() && !from.exists() {
        return Ok(());
    }
    runner.copy(from, &target.join(HOST_ID.trim_start_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_disks_are_mirrored() {
        let one = create_args(&["/dev/vda2"], true).join(" ");
        assert!(one.ends_with(" mountpoint=none zoios /dev/vda2"), "{one}");
        assert!(one.contains("-O compression=zstd"), "{one}");
        let two = create_args(&["/dev/vda2", "/dev/vdb2"], false).join(" ");
        assert!(two.ends_with(" zoios mirror /dev/vda2 /dev/vdb2"), "{two}");
        assert!(two.contains("-O compression=off"), "{two}");
    }

    #[test]
    fn modules_are_asked_for_the_kernel_that_runs() {
        let installed =
            [("@core/linux".to_string(), "7.3.9.parlex.2-7".to_string())];
        assert_eq!(
            pinned("@core/linux:zfs", &installed),
            "@core/linux:zfs@7.3.9.parlex.2-7"
        );
        assert_eq!(pinned("@extra/zfs", &installed), "@extra/zfs");
    }
}
