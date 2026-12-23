//! Firmware and kernel modules a machine needs that the live system lacks,
//! from a folder on a USB stick (`"drivers"`, or a volume labelled
//! [`LABEL`]):
//!
//! ```text
//! firmware/            files as in /usr/lib/firmware
//! modules/<release>/   kernel modules (.ko, .ko.xz, .ko.zst) for a kernel
//! ```
//!
//! They are loaded into the live system, to see the disks or the network
//! with, and copied into the new one, both to the `updates` folder the
//! kernel looks in first.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::run::Runner;

/// The volume label drivers are looked for on.
pub const LABEL: &str = "ZOIOS-DRV";

/// What the field for the folder says.
pub const HELP: &str = "A folder, or LABEL=<volume label>[/<folder>], with \
                        firmware/ (as in /usr/lib/firmware) and \
                        modules/<kernel release>/";

/// Where files in `sub` of a system at `root` go, for the kernel to prefer
/// them.
fn updates(root: &Path, sub: &str) -> PathBuf {
    root.join("usr/lib").join(sub).join("updates")
}

/// The kernel release the live system runs.
fn release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The labelled volume, as the setting names it, when one is plugged in.
#[must_use]
pub fn detect() -> Option<String> {
    let json = Runner::query(
        "lsblk",
        &["-J", "-l", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINTS"]
    )
    .ok()?;
    crate::offline::parse_volumes(&json)
        .ok()?
        .iter()
        .any(|v| v.label.as_deref() == Some(LABEL))
        .then(|| format!("LABEL={LABEL}"))
}

/// The kernel releases the folder `dir` has modules for.
fn releases(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir.join("modules"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

/// Copies what is in the folder `from` into `to`, owned by root.
fn copy_tree(runner: &mut Runner, from: &Path, to: &Path) -> Result<()> {
    let to = to.to_string_lossy();
    runner.run("mkdir", &["-p", &to])?;
    runner.run(
        "cp",
        &[
            "-rT",
            "--no-preserve=mode,ownership",
            &from.to_string_lossy(),
            &to
        ]
    )
}

/// Copies the drivers in `dir` into the system at `root`, whose kernels are
/// `kernels`. Returns those that got modules.
fn copy_into(
    runner: &mut Runner,
    dir: &Path,
    root: &Path,
    kernels: &[String]
) -> Result<Vec<String>> {
    let firmware = dir.join("firmware");
    if firmware.is_dir() {
        copy_tree(runner, &firmware, &updates(root, "firmware"))?;
    }
    let mut served = Vec::new();
    for release in releases(dir) {
        if !kernels.contains(&release) {
            continue;
        }
        let modules = dir.join("modules").join(&release);
        let to = updates(root, &format!("modules/{release}"));
        copy_tree(runner, &modules, &to)?;
        runner.run("depmod", &["-b", &root.to_string_lossy(), &release])?;
        served.push(release);
    }
    Ok(served)
}

/// Has the kernel look again for drivers of the devices without one: their
/// firmware may be there now.
fn probe_again(sys: &Path) {
    for bus in ["pci", "usb"] {
        let bus = sys.join("bus").join(bus);
        let devices = std::fs::read_dir(bus.join("devices"));
        for device in devices.into_iter().flatten().flatten() {
            if !device.path().join("driver").exists() {
                // Most still have none, which the kernel answers as an
                // error.
                let _ = std::fs::write(
                    bus.join("drivers_probe"),
                    device.file_name().as_encoded_bytes()
                );
            }
        }
    }
}

/// Loads the drivers in the folder `spec` names into the live system.
///
/// # Errors
///
/// Returns an error if the folder cannot be read, or has nothing for this
/// kernel.
pub fn load(runner: &mut Runner, spec: &str) -> Result<()> {
    let dir = crate::offline::folder(runner, spec)?;
    runner.stage(&format!("Loading the drivers in {}", dir.display()));
    if runner.dry_run() {
        return Ok(());
    }
    let running = release();
    let served = copy_into(
        runner,
        &dir,
        Path::new("/"),
        std::slice::from_ref(&running)
    )?;
    if served.is_empty() && !dir.join("firmware").is_dir() {
        bail!(
            "{} has neither firmware/ nor modules/{running}/",
            dir.display()
        );
    }
    // udev loads the modules made for the devices there are.
    runner.run("udevadm", &["trigger", "--type=devices", "--action=add"])?;
    runner.run("udevadm", &["settle"])?;
    probe_again(Path::new("/sys"));
    runner.run("udevadm", &["settle"])
}

/// [`load`], without showing or logging the steps.
///
/// # Errors
///
/// As [`load`].
pub fn load_quietly(spec: &str) -> Result<()> {
    load(&mut Runner::silent(), spec)
}

/// Copies the drivers in the folder `spec` names into the new system at
/// `target`, before its initramfs is made.
///
/// # Errors
///
/// Returns an error if they cannot be read or copied.
pub fn install(runner: &mut Runner, spec: &str, target: &Path) -> Result<()> {
    let dir = crate::offline::folder(runner, spec)?;
    runner.stage("Copying the extra drivers");
    if runner.dry_run() {
        return Ok(());
    }
    let mut kernels: Vec<String> =
        std::fs::read_dir(target.join("usr/lib/modules"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
    kernels.sort();
    let served = copy_into(runner, &dir, target, &kernels)?;
    if served.is_empty() && !releases(&dir).is_empty() {
        runner.note(&format!(
            "the extra modules are for {}, and the new system's kernel is {}: \
             they are not in it",
            releases(&dir).join(" "),
            kernels.join(" ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drivers_go_where_the_kernel_looks_first() {
        let stick = tempfile::tempdir().expect("stick");
        let root = tempfile::tempdir().expect("root");
        let write = |path: &str| {
            let path = stick.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent"))
                .expect("folder");
            std::fs::write(path, "x").expect("file");
        };
        write("firmware/iwlwifi/new.ucode");
        write("modules/6.99.1-parlex/net/card.ko");
        let mut runner = Runner::silent();
        // No kernel of that release: only the firmware.
        let other = ["7.0.0-parlex".to_string()];
        let served = copy_into(&mut runner, stick.path(), root.path(), &other)
            .expect("copied");
        assert_eq!(served, Vec::<String>::new());
        let firmware = root.path().join("usr/lib/firmware/updates");
        assert!(firmware.join("iwlwifi/new.ucode").is_file());
        assert!(!root.path().join("usr/lib/modules").exists());
        assert_eq!(releases(stick.path()), ["6.99.1-parlex"]);
    }
}
