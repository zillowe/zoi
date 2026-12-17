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
use zoi_system::boot::{BootEntry, BootloaderManager, Limine, SystemdBoot};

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
    if let Some(option) = layout.unlock.crypttab_option() {
        params.extend(
            layout
                .luks
                .iter()
                .map(|v| format!("rd.luks.options={}={option}", v.uuid))
        );
    }
    // dracut assembles only the arrays it is told about.
    params.extend(layout.md_uuids.iter().map(|u| format!("rd.md.uuid={u}")));
    // Only the root volume is activated early, as Fedora does; the system
    // activates the others.
    if let Some(lv) = &layout.lvm_root {
        params.push(format!("rd.lvm.lv={lv}"));
    }
    params.push(format!("root={}", layout.root_device));
    if let Some(subvolume) = &layout.root_subvolume {
        params.push(format!("rootflags=subvol={subvolume}"));
    }
    params.push("rw".to_string());
    params.join(" ")
}

/// Runs `program` with `args` inside the new system at `target`. The chroot
/// takes a shell command line, so every word is quoted: a value from a
/// configuration file (a disk, a mount point, a name) stays one argument.
fn in_target(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    program: &str,
    args: &[&str]
) -> Result<()> {
    let target = target.to_string_lossy();
    let command = crate::run::command_line(program, args);
    runner.run(
        zoi,
        &["system", "distro", "chroot", &target, "--run", &command]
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

/// Writes a boot entry for each kernel in the new system with `manager`
/// (whose entries go to `place`, for the log).
fn write_entries(
    runner: &mut Runner,
    target: &Path,
    distro: &Distro,
    kernel_params: &str,
    manager: &dyn BootloaderManager,
    place: &Path
) -> Result<()> {
    runner.stage("Writing the boot entries");
    if runner.dry_run() {
        runner.note(&format!(
            "would write an entry per kernel to {} with options \
             {kernel_params}",
            place.display()
        ));
        return Ok(());
    }
    let kernels = zoi_system::kernel::discover_kernels(target)?;
    // Without an entry the bootloader has nothing to boot: an installation
    // that would leave the disk unbootable fails here instead.
    if kernels.is_empty() {
        anyhow::bail!(
            "found no kernel with an initramfs in {}/boot to write a boot \
             entry for",
            target.display()
        );
    }
    let entries = kernels
        .iter()
        .map(|kernel| {
            BootEntry::from_kernel(kernel, kernel_params).map(|mut e| {
                e.label = Some(format!("{} {}", distro.name, kernel.version));
                e
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let written = manager
        .install_entries(&entries)
        .context("writing the boot entries")?;
    for version in written {
        runner
            .note(&format!("boot entry for {version} in {}", place.display()));
    }
    Ok(())
}

/// Builds a unified kernel image per kernel in the new system into `dir`
/// (`<ESP>/EFI/Linux`), as Zoi's kernel pipeline does on every update.
fn write_ukis(
    runner: &mut Runner,
    target: &Path,
    kernel_params: &str,
    dir: &Path
) -> Result<()> {
    runner.stage("Building the unified kernel images");
    if runner.dry_run() {
        let args = zoi_system::uki::ukify_args(
            Path::new("/boot/<kernel>"),
            Path::new("/boot/<initramfs>"),
            kernel_params,
            "<version>",
            &zoi_system::uki::guest_path(
                target,
                &dir.join(zoi_system::uki::uki_name("<version>"))
            ),
            None
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        runner.note(&format!(
            "would run in the new system, per kernel: {}",
            crate::run::command_line("ukify", &args)
        ));
        return Ok(());
    }
    let kernels = zoi_system::kernel::discover_kernels(target)?;
    if kernels.iter().all(|k| k.initrd.is_none()) {
        anyhow::bail!(
            "found no kernel with an initramfs in {}/boot to build a unified \
             kernel image of",
            target.display()
        );
    }
    let built =
        zoi_system::uki::build_ukis(target, &kernels, kernel_params, dir)?;
    for version in built {
        runner.note(&format!(
            "{} in {}",
            zoi_system::uki::uki_name(&version),
            dir.display()
        ));
    }
    Ok(())
}

/// The disk a partition is on and its number (`/dev/sda1` -> `/dev/sda`,
/// 1).
fn disk_and_number(partition: &str) -> Option<(String, u32)> {
    let out =
        Runner::query("lsblk", &["-ndo", "PKNAME,PARTN", partition]).ok()?;
    let mut fields = out.split_whitespace();
    let disk = fields.next()?;
    let number = fields.next()?.parse().ok()?;
    Some((format!("/dev/{disk}"), number))
}

/// The number of the BIOS boot partition on `disk`, if it has one.
fn bios_boot_partition(disk: &str) -> Option<u32> {
    let out = Runner::query("lsblk", &["-nlo", "PARTN,PARTTYPE", disk]).ok()?;
    out.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let number = fields.next()?.parse().ok()?;
        fields
            .next()
            .filter(|t| t.eq_ignore_ascii_case(crate::disk::BIOS_BOOT_TYPE))
            .map(|_| number)
    })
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
    kernel_params: &str,
    uefi: bool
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
            "dracut",
            &["--force", "--no-hostonly", "--kver", "<version>"]
        )?;
    }
    for version in &versions {
        // Where the boot entries look for it (dracut would otherwise choose
        // a place of its own on the ESP).
        let image = zoi_system::kernel::initramfs_path(target, version);
        in_target(
            runner,
            zoi,
            target,
            "dracut",
            &["--force", "--no-hostonly", "--kver", version, &image]
        )?;
    }

    runner.stage(&format!("Installing {}", boot.kind.label()));
    let timeout = boot.timeout.unwrap_or(3);
    let esp = layout.esp.as_deref();
    match boot.kind {
        Bootloader::SystemdBoot => {
            let esp = esp.unwrap_or("/boot");
            let esp_arg = format!("--esp-path={esp}");
            let mut args = vec!["install", esp_arg.as_str()];
            // Kernels and entries on an XBOOTLDR partition beside the ESP.
            let boot_arg =
                layout.xbootldr.as_ref().map(|x| format!("--boot-path={x}"));
            if let Some(arg) = &boot_arg {
                args.push(arg);
            }
            if boot.removable {
                args.push("--no-variables");
            }
            in_target(runner, zoi, target, "bootctl", &args)?;
            let esp_dir = target.join(esp.trim_start_matches('/'));
            let boot_dir = layout.xbootldr.as_ref().map_or_else(
                || esp_dir.clone(),
                |x| target.join(x.trim_start_matches('/'))
            );
            runner.write(
                &esp_dir.join("loader/loader.conf"),
                &format!("default zoios-*\ntimeout {timeout}\neditor no\n"),
                0o644
            )?;
            if boot.uki {
                write_ukis(
                    runner,
                    target,
                    kernel_params,
                    &boot_dir.join(zoi_system::uki::UKI_DIR)
                )?;
            } else {
                write_entries(
                    runner,
                    target,
                    distro,
                    kernel_params,
                    &SystemdBoot::new(boot_dir.join("loader/entries")),
                    &boot_dir.join("loader/entries")
                )?;
            }
            // Other systems' loaders: systemd-boot lists Windows itself; the
            // others get an entry on the ESP, where their loaders are.
            for other in &layout.other_systems {
                if !other.found_by_systemd_boot {
                    runner.write(
                        &esp_dir.join("loader/entries").join(
                            crate::beside::systemd_boot_entry_name(other)
                        ),
                        &crate::beside::systemd_boot_entry(other),
                        0o644
                    )?;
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
                        ("GRUB_TIMEOUT", timeout.to_string())
                    ]
                ),
                0o644
            )?;
            let args: Vec<String> = match (esp, &layout.boot_disk) {
                (Some(esp), _) => {
                    let mut args = vec![
                        "--target=x86_64-efi".to_string(),
                        format!("--efi-directory={esp}"),
                        format!("--bootloader-id={}", distro.id),
                    ];
                    if boot.removable {
                        args.push("--removable".to_string());
                    }
                    args
                }
                (None, Some(disk)) => {
                    // A RAID set's other disks boot too.
                    for extra in &layout.extra_boot_disks {
                        in_target(
                            runner,
                            zoi,
                            target,
                            "grub-install",
                            &["--target=i386-pc", extra]
                        )?;
                    }
                    vec!["--target=i386-pc".to_string(), disk.clone()]
                }
                (None, None) => {
                    anyhow::bail!(
                        "found neither an EFI system partition nor the disk \
                         to install GRUB to"
                    )
                }
            };
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            in_target(runner, zoi, target, "grub-install", &args)?;
            // The menu is Zoi's: its entries and the script listing them,
            // which kernel updates keep current; GRUB's own 10_linux would
            // list every kernel a second time.
            let entries_dir = target.join("boot/loader/entries");
            write_entries(
                runner,
                target,
                distro,
                kernel_params,
                &SystemdBoot::new(&entries_dir),
                &entries_dir
            )?;
            let grub_d = target.join("etc/grub.d");
            runner.write(
                &grub_d.join(zoi_system::boot::GRUB_SCRIPT_NAME),
                &zoi_system::boot::grub_script(),
                0o755
            )?;
            // Other systems' loaders on the shared ESP, chainloaded.
            if !layout.other_systems.is_empty() {
                let esp_uuid = layout
                    .filesystems
                    .iter()
                    .find(|f| Some(f.mount.as_str()) == esp)
                    .and_then(|f| f.device.strip_prefix("UUID="))
                    .ok_or_else(|| {
                        anyhow::anyhow!("cannot tell the ESP's filesystem UUID")
                    })?;
                runner.write(
                    &grub_d.join("30_zoios_other"),
                    &crate::beside::grub_other_script(
                        &layout.other_systems,
                        esp_uuid
                    ),
                    0o755
                )?;
            }
            runner.note("disable /etc/grub.d/10_linux");
            if !runner.dry_run() {
                zoi_system::boot::disable_grub_linux_script(&grub_d)?;
            }
            in_target(
                runner,
                zoi,
                target,
                "grub-mkconfig",
                &["-o", "/boot/grub/grub.cfg"]
            )?;
        }
        Bootloader::Limine => {
            let esp = esp.ok_or_else(|| {
                anyhow::anyhow!(
                    "Limine needs a FAT /boot partition, and none is mounted"
                )
            })?;
            let boot_dir = target.join(esp.trim_start_matches('/'));
            let share = target.join("usr/share/limine");
            let config = if uefi {
                // Limine looks for its config next to its EFI executable
                // first.
                let dir = if boot.removable {
                    "EFI/BOOT"
                } else {
                    "EFI/limine"
                };
                runner.copy(
                    &share.join("BOOTX64.EFI"),
                    &boot_dir.join(dir).join("BOOTX64.EFI")
                )?;
                if !boot.removable {
                    let (disk, number) = match &layout.fat_partition {
                        Some(part) if !runner.dry_run() => {
                            disk_and_number(part).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "cannot tell which disk and partition \
                                     {part} is"
                                )
                            })?
                        }
                        _ => ("<disk>".to_string(), 1)
                    };
                    let number = number.to_string();
                    in_target(
                        runner,
                        zoi,
                        target,
                        "efibootmgr",
                        &[
                            "--create",
                            "--disk",
                            &disk,
                            "--part",
                            &number,
                            "--label",
                            &distro.name,
                            "--loader",
                            "\\EFI\\limine\\BOOTX64.EFI"
                        ]
                    )?;
                }
                boot_dir.join(dir).join("limine.conf")
            } else {
                let disk = layout.boot_disk.clone().ok_or_else(|| {
                    anyhow::anyhow!(
                        "cannot tell which disk to install Limine to"
                    )
                })?;
                let number = match layout.bios_boot_partition {
                    Some(n) => n,
                    None if runner.dry_run() => 1,
                    None => bios_boot_partition(&disk).ok_or_else(|| {
                        anyhow::anyhow!(
                            "{disk} has no BIOS boot partition, which Limine \
                             needs on a GPT disk"
                        )
                    })?
                };
                runner.copy(
                    &share.join("limine-bios.sys"),
                    &boot_dir.join("limine/limine-bios.sys")
                )?;
                let number = number.to_string();
                in_target(
                    runner,
                    zoi,
                    target,
                    "limine",
                    &["bios-install", &disk, &number]
                )?;
                boot_dir.join("limine/limine.conf")
            };
            write_entries(
                runner,
                target,
                distro,
                kernel_params,
                &Limine::new(&config, Some(timeout)),
                &config
            )?;
        }
    }
    runner.log(&format!("bootloader installed in {target_str}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Bootloader;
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
        layout.luks.truncate(1);
        layout.unlock = crate::config::Unlock::Tpm2;
        layout.root_subvolume = None;
        layout.root_device = "/dev/zoios/root".to_string();
        layout.lvm_root = Some("zoios/root".to_string());
        layout.md_uuids = vec!["aa:bb:cc:dd".to_string()];
        assert_eq!(
            kernel_params(&layout),
            "rd.luks.name=1111=root rd.luks.options=1111=tpm2-device=auto \
             rd.md.uuid=aa:bb:cc:dd rd.lvm.lv=zoios/root root=/dev/zoios/root \
             rw"
        );
    }

    /// Beside Windows and Fedora on a shared ESP: systemd-boot on the ESP,
    /// entries on XBOOTLDR, Fedora's loader listed; GRUB chainloads both.
    #[test]
    fn a_shared_esp_lists_the_other_systems() {
        use crate::disk::{MountedFs, OtherLoader};
        let distro = Distro::builtin().expect("distro");
        let layout = Layout {
            filesystems: vec![MountedFs {
                device: "UUID=ABCD-1234".to_string(),
                mount: "/efi".to_string(),
                fstype: "vfat".to_string(),
                options: "umask=0077".to_string()
            }],
            esp: Some("/efi".to_string()),
            xbootldr: Some("/boot".to_string()),
            other_systems: vec![
                OtherLoader {
                    title: "Windows Boot Manager".to_string(),
                    path: "/EFI/Microsoft/Boot/bootmgfw.efi".to_string(),
                    found_by_systemd_boot: true
                },
                OtherLoader {
                    title: "fedora".to_string(),
                    path: "/EFI/fedora/shimx64.efi".to_string(),
                    found_by_systemd_boot: false
                },
            ],
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("mnt");
        let mut boot = BootloaderConfig {
            kind: Bootloader::SystemdBoot,
            removable: false,
            timeout: None,
            uki: false
        };
        let mut runner = Runner::new(true, Some(&dir.path().join("sd")));
        install(
            &mut runner,
            "zoi",
            &target,
            &boot,
            &layout,
            &distro,
            "rw",
            true
        )
        .expect("systemd-boot");
        let log = std::fs::read_to_string(dir.path().join("sd/install.log"))
            .expect("log");
        for step in [
            "bootctl install --esp-path=/efi --boot-path=/boot",
            "mnt/efi/loader/loader.conf",
            "mnt/boot/loader/entries",
            "mnt/efi/loader/entries/other-fedora.conf"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("other-windows"), "{log}");

        boot.kind = Bootloader::Grub;
        let mut runner = Runner::new(true, Some(&dir.path().join("grub")));
        install(
            &mut runner,
            "zoi",
            &target,
            &boot,
            &layout,
            &distro,
            "rw",
            true
        )
        .expect("grub");
        let log = std::fs::read_to_string(dir.path().join("grub/install.log"))
            .expect("log");
        assert!(log.contains("etc/grub.d/30_zoios_other (755)"), "{log}");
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
