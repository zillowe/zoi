//! Making the installed system boot: its kernel command line, initramfs
//! and bootloader.
//!
//! Zoi's kernel pipeline names no root filesystem, so the installer puts
//! `root=` (and what unlocks LUKS volumes) into `system.lua`'s
//! `kernel_params`, where the pipeline reads it for later kernels too. The
//! bootloader is installed from inside the new system
//! (`zoi system distro chroot`), with its own tools: `bootctl` or
//! `grub-install`. systemd-boot entries are written with Zoi's own writer
//! ([`zoi_system::boot::SystemdBoot`]), so kernel updates keep them current.

use std::path::Path;

use anyhow::{Context, Result};
use zoi_system::boot::{BootEntry, BootloaderManager, SystemdBoot};

use crate::config::{Bootloader, BootloaderConfig};
use crate::disk::Layout;
use crate::distro::Distro;
use crate::run::Runner;

/// The kernel command line booting `layout`.
#[must_use]
pub fn kernel_params(layout: &Layout) -> String {
    let mut params: Vec<String> = layout
        .luks
        .iter()
        .map(|v| format!("rd.luks.name={}={}", v.uuid, v.name))
        .collect();
    params.push(format!("root={}", layout.root_device));
    if let Some(subvolume) = &layout.root_subvolume {
        params.push(format!("rootflags=subvol={subvolume}"));
    }
    params.push("rw".to_string());
    params.join(" ")
}

/// Runs `command` (a shell command line) inside the new system at `target`.
fn in_target(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    command: &str
) -> Result<()> {
    let target = target.to_string_lossy();
    runner.run(
        zoi,
        &["system", "distro", "chroot", &target, "--run", command]
    )
}

/// The kernel versions installed in `target` that have a kernel image.
fn kernel_versions(target: &Path) -> Result<Vec<String>> {
    Ok(zoi_system::kernel::discover_kernels(target)?
        .into_iter()
        .map(|k| k.version)
        .collect())
}

/// `/etc/default/grub` with `values` set: existing assignments are
/// replaced, missing ones added at the end.
#[must_use]
pub fn grub_defaults(existing: &str, values: &[(&str, String)]) -> String {
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    for (key, value) in values {
        let line = format!("{key}=\"{}\"", value.replace('"', "\\\""));
        let prefix = format!("{key}=");
        match lines
            .iter_mut()
            .find(|l| l.trim_start().starts_with(&prefix))
        {
            Some(existing) => *existing = line,
            None => lines.push(line)
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Generates an initramfs for each kernel in the new system, installs the
/// bootloader and writes its boot entries.
///
/// # Errors
///
/// Returns an error if a step fails.
#[allow(clippy::too_many_arguments)]
pub fn install(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    boot: &BootloaderConfig,
    layout: &Layout,
    distro: &Distro,
    kernel_params: &str
) -> Result<()> {
    let target_str = target.to_string_lossy().into_owned();
    let versions = if runner.dry_run() {
        Vec::new()
    } else {
        kernel_versions(target)?
    };

    // An initramfs for any machine (not only this one), with what the
    // installed tools support: LUKS, LVM, btrfs, RAID.
    runner.stage("Generating the initramfs");
    if runner.dry_run() {
        runner.note("(one per installed kernel)");
        in_target(
            runner,
            zoi,
            target,
            "dracut --force --no-hostonly --kver <version>"
        )?;
    }
    for version in &versions {
        in_target(
            runner,
            zoi,
            target,
            &format!("dracut --force --no-hostonly --kver {version}")
        )?;
    }

    runner.stage(&format!("Installing {}", boot.kind.label()));
    let timeout = boot.timeout.unwrap_or(3);
    match boot.kind {
        Bootloader::SystemdBoot => {
            let esp = layout.esp.as_deref().unwrap_or("/boot");
            let mut command = format!("bootctl install --esp-path={esp}");
            if boot.removable {
                command.push_str(" --no-variables");
            }
            in_target(runner, zoi, target, &command)?;
            let esp_dir = target.join(esp.trim_start_matches('/'));
            runner.write(
                &esp_dir.join("loader/loader.conf"),
                &format!("default zoios-*\ntimeout {timeout}\neditor no\n"),
                0o644
            )?;
            runner.stage("Writing the boot entries");
            if runner.dry_run() {
                runner.note(&format!(
                    "would write {}/loader/entries/zoios-<version>.conf with \
                     options {kernel_params}",
                    esp_dir.display()
                ));
            } else {
                let kernels = zoi_system::kernel::discover_kernels(target)?;
                let entries = kernels
                    .iter()
                    .map(|kernel| {
                        BootEntry::from_kernel(kernel, kernel_params).map(
                            |mut e| {
                                e.label = Some(format!(
                                    "{} {}",
                                    distro.name, kernel.version
                                ));
                                e
                            }
                        )
                    })
                    .collect::<Result<Vec<_>>>()?;
                let written = SystemdBoot::new(esp_dir.join("loader/entries"))
                    .install_entries(&entries)
                    .context("writing the boot entries")?;
                for version in written {
                    runner.note(&format!("boot entry for {version}"));
                }
            }
        }
        Bootloader::Grub => {
            let defaults = target.join("etc/default/grub");
            let existing =
                std::fs::read_to_string(&defaults).unwrap_or_default();
            runner.write(
                &defaults,
                &grub_defaults(
                    &existing,
                    &[
                        ("GRUB_DISTRIBUTOR", distro.name.clone()),
                        ("GRUB_TIMEOUT", timeout.to_string()),
                        ("GRUB_CMDLINE_LINUX", kernel_params.to_string())
                    ]
                ),
                0o644
            )?;
            let command = match (&layout.esp, &layout.boot_disk) {
                (Some(esp), _) => {
                    let mut command = format!(
                        "grub-install --target=x86_64-efi \
                         --efi-directory={esp} --bootloader-id={}",
                        distro.id
                    );
                    if boot.removable {
                        command.push_str(" --removable");
                    }
                    command
                }
                (None, Some(disk)) => {
                    format!("grub-install --target=i386-pc {disk}")
                }
                (None, None) => {
                    anyhow::bail!(
                        "found neither an EFI system partition nor the disk \
                         to install GRUB to"
                    )
                }
            };
            in_target(runner, zoi, target, &command)?;
            in_target(
                runner,
                zoi,
                target,
                "grub-mkconfig -o /boot/grub/grub.cfg"
            )?;
        }
    }
    runner.log(&format!("bootloader installed in {target_str}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::LuksVolume;

    #[test]
    fn kernel_parameters_name_root_and_luks() {
        let mut layout = Layout {
            root_device: "UUID=abcd".to_string(),
            ..Default::default()
        };
        assert_eq!(kernel_params(&layout), "root=UUID=abcd rw");
        layout.root_device = "/dev/mapper/root".to_string();
        layout.root_subvolume = Some("@".to_string());
        layout.luks = vec![
            LuksVolume {
                uuid: "1111".to_string(),
                name: "root".to_string()
            },
            LuksVolume {
                uuid: "2222".to_string(),
                name: "home".to_string()
            },
        ];
        assert_eq!(
            kernel_params(&layout),
            "rd.luks.name=1111=root rd.luks.name=2222=home \
             root=/dev/mapper/root rootflags=subvol=@ rw"
        );
    }

    #[test]
    fn grub_defaults_replace_or_add() {
        let existing = "GRUB_TIMEOUT=5\n# comment\nGRUB_CMDLINE_LINUX=\"\"\n";
        let text = grub_defaults(
            existing,
            &[
                ("GRUB_TIMEOUT", "3".to_string()),
                ("GRUB_CMDLINE_LINUX", "root=UUID=x rw".to_string()),
                ("GRUB_DISTRIBUTOR", "Parlex Linux".to_string())
            ]
        );
        assert_eq!(
            text,
            "GRUB_TIMEOUT=\"3\"\n# comment\nGRUB_CMDLINE_LINUX=\"root=UUID=x \
             rw\"\nGRUB_DISTRIBUTOR=\"Parlex Linux\"\n"
        );
    }
}
