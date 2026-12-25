//! `/` on Stratis: a pool of the installer's own on one device (a
//! partition, a LUKS volume or a RAID array), with an XFS filesystem for
//! `/` and one for `/home` that take room from the pool as they fill.
//!
//! The initramfs starts the pool that `stratis.rootfs.pool_uuid=` names
//! (stratisd's dracut module), and `/etc/fstab` mounts `/dev/stratis/...`.
//! Encryption is LUKS2 below the pool, as for the other filesystems, so what
//! unlocks it stays the same.
//!
//! Live systems do not come with Stratis: choosing it installs it into the
//! live system ([`prepare`]), before any disk is touched.

use std::path::Path;

use anyhow::{Context, Result, anyhow};

use crate::disk::{Layout, MountedFs};
use crate::distro::Distro;
use crate::run::Runner;

/// The pool the installer creates; another name when a disk that stays has
/// one of this name ([`free_name`]).
pub const POOL: &str = "zoios";

/// The filesystems the installer creates in it and where they are mounted,
/// `/` first.
pub const FILESYSTEMS: [(&str, &str); 2] = [("root", "/"), ("home", "/home")];

/// Whether this (live) system has Stratis.
#[must_use]
pub fn usable() -> bool {
    Runner::query("stratis", &["--version"]).is_ok()
}

/// Makes this live system able to create a pool, when it is not yet, with
/// the packages of `distro`'s `stratis` feature, from the registries or,
/// with `offline`, from that package set.
///
/// # Errors
///
/// Returns an error if they cannot be installed. Nothing on the disks was
/// changed then.
pub fn prepare(
    runner: &mut Runner,
    distro: &Distro,
    zoi: &str,
    offline: Option<&str>
) -> Result<()> {
    if !runner.dry_run() && usable() {
        return Ok(());
    }
    runner.stage("Adding Stratis to this live system");
    let failed = "Stratis cannot be added to this live system, so nothing was \
                  changed on the disks. Try again, or choose another \
                  filesystem";
    crate::live_packages::add_feature(runner, distro, "stratis", zoi, offline)
        .context(failed)?;
    if runner.dry_run() || usable() {
        Ok(())
    } else {
        Err(anyhow!(failed))
    }
}

/// The UUID of the pool named `name` in `report`, what `stratis report`
/// prints.
fn pool_uuid(report: &str, name: &str) -> Option<String> {
    let report: serde_json::Value = serde_json::from_str(report).ok()?;
    report
        .get("pools")?
        .as_array()?
        .iter()
        .find(|p| p.get("name").and_then(|n| n.as_str()) == Some(name))?
        .get("uuid")?
        .as_str()
        .map(ToString::to_string)
}

/// Whether anything in `value` is named `name`.
fn is_named(value: &serde_json::Value, name: &str) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.get("name").and_then(serde_json::Value::as_str) == Some(name)
                || map.values().any(|v| is_named(v, name))
        }
        serde_json::Value::Array(list) => {
            list.iter().any(|v| is_named(v, name))
        }
        _ => false
    }
}

/// A pool name nothing in `report` (what `stratis report` prints) has,
/// pools that are stopped included: [`POOL`], or that with a number.
fn free_name(report: &str) -> String {
    let report: serde_json::Value =
        serde_json::from_str(report).unwrap_or_default();
    std::iter::once(POOL.to_string())
        .chain((2..100).map(|n| format!("{POOL}-{n}")))
        .find(|name| !is_named(&report, name))
        .unwrap_or_else(|| POOL.to_string())
}

/// Creates the pool on `device` and its filesystems, mounts them at `target`
/// and adds them to `layout`.
///
/// # Errors
///
/// Returns an error if a step fails.
pub fn create(
    runner: &mut Runner,
    device: &str,
    target: &Path,
    layout: &mut Layout
) -> Result<()> {
    // It may have been installed a moment ago: its D-Bus policy, unit and
    // udev rules are read again. It starts only now that the disks are
    // erased, as it would take a pool found on them.
    runner.run("systemctl", &["reload", "dbus.service"])?;
    runner.run("systemctl", &["daemon-reload"])?;
    runner.run("udevadm", &["control", "--reload"])?;
    // stratisd refuses a device that udev says holds something, such as
    // what a partition was before.
    runner.run("wipefs", &["-a", device])?;
    runner.run("udevadm", &["settle"])?;
    runner.run("systemctl", &["start", "stratisd.service"])?;
    // Another Stratis system may be on a disk that stays.
    let pool = if runner.dry_run() {
        POOL.to_string()
    } else {
        free_name(&Runner::query("stratis", &["report"])?)
    };
    let pool = pool.as_str();
    runner.run("stratis", &["pool", "create", pool, device])?;
    let uuid = if runner.dry_run() {
        format!("<UUID of pool {pool}>")
    } else {
        pool_uuid(&Runner::query("stratis", &["report"])?, pool)
            .ok_or_else(|| anyhow!("stratisd does not list the pool {pool}"))?
    };
    let target = target.to_string_lossy();
    for (name, _) in FILESYSTEMS {
        runner.run("stratis", &["filesystem", "create", pool, name])?;
    }
    // Their names in /dev/stratis come from udev.
    runner.run("udevadm", &["settle"])?;
    for (name, mount) in FILESYSTEMS {
        let device = format!("/dev/stratis/{pool}/{name}");
        let dir = format!("{}{mount}", target.trim_end_matches('/'));
        runner.run("mkdir", &["-p", &dir])?;
        runner.run("mount", &[&device, &dir])?;
        layout.filesystems.push(MountedFs {
            device,
            mount: mount.to_string(),
            fstype: "xfs".to_string(),
            options: "defaults,noatime".to_string()
        });
    }
    layout.root_device = format!("/dev/stratis/{pool}/root");
    layout.root_fstype = "xfs".to_string();
    layout.stratis_pool = Some(uuid);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pool_is_found_in_the_report() {
        let report = r#"{"name_to_pool_uuid_map": {}, "pools": [
          {"name": "data", "uuid": "11111111-0000-4000-8000-000000000001"},
          {"name": "zoios", "uuid": "22222222-0000-4000-8000-000000000002",
           "filesystems": []}]}"#;
        assert_eq!(
            pool_uuid(report, POOL).as_deref(),
            Some("22222222-0000-4000-8000-000000000002")
        );
        assert_eq!(pool_uuid(report, "other"), None);
        assert_eq!(pool_uuid("no JSON", POOL), None);
    }

    #[test]
    fn a_second_pool_gets_another_name() {
        assert_eq!(free_name(r#"{"pools": []}"#), "zoios");
        assert_eq!(free_name(r#"{"pools": [{"name": "zoios"}]}"#), "zoios-2");
        let stopped = r#"{"pools": [{"name": "zoios-2"}],
          "stopped_pools": [{"name": "zoios", "devices": []}]}"#;
        assert_eq!(free_name(stopped), "zoios-3");
    }
}
