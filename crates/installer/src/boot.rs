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
use zoi_system::boot::{
    BootEntry, BootloaderManager, Grub2, Limine, SystemdBoot
};
use zoi_system::secure_boot::{Loader, SigningKey};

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
    if let Some(uuid) = &layout.stratis_pool {
        params.push(format!("stratis.rootfs.pool_uuid={uuid}"));
    }
    params.push(format!("root={}", layout.root_device));
    if let Some(subvolume) = &layout.root_subvolume {
        params.push(format!("rootflags=subvol={subvolume}"));
    }
    params.push("rw".to_string());
    params.join(" ")
}

/// `params` (the kernel command line) followed by the parameters of `config`'s
/// profile, its boot screen and its privacy and security options that it does
/// not have yet.
#[must_use]
pub fn with_chosen_params(
    params: &str,
    config: &crate::config::InstallConfig,
    distro: &Distro
) -> String {
    let mut words: Vec<&str> = params.split_whitespace().collect();
    let profile = distro.profile(&config.profile);
    let screen = config.boot_screen(distro);
    for param in profile
        .iter()
        .flat_map(|p| &p.kernel_params)
        .chain(screen.iter().flat_map(|s| &s.kernel_params))
        .chain(
            config
                .hardening_chosen(distro)
                .flat_map(|h| &h.kernel_params)
        )
    {
        if !words.contains(&param.as_str()) {
            words.push(param);
        }
    }
    words.join(" ")
}

/// `params` (the kernel command line) with what `swap` needs: with zram,
/// zswap off. The kernel turns zswap on by default, and in front of zram it
/// only compresses pages a second time, as zram is compressed RAM already
/// (Fedora's kernel leaves zswap off for its zram swap).
#[must_use]
pub fn with_swap_params(params: &str, swap: crate::config::Swap) -> String {
    let off = "zswap.enabled=0";
    if swap.has_zram() && !params.split_whitespace().any(|word| word == off) {
        format!("{params} {off}").trim_start().to_string()
    } else {
        params.to_string()
    }
}

/// Where a swap file starts on its filesystem, in 4 KiB pages, as
/// `resume_offset=` takes it: the number `btrfs inspect-internal
/// map-swapfile -r` prints, or the first extent `filefrag -b4096` lists.
#[must_use]
pub fn swap_file_offset(output: &str) -> Option<u64> {
    if let Ok(offset) = output.trim().parse() {
        return Some(offset);
    }
    output.lines().find_map(|line| {
        // `   0:        0..   32767:      34816..     67583:  32768:`
        let mut fields = line.split(':').map(str::trim);
        if fields.next()? != "0" {
            return None;
        }
        let physical = fields.nth(1)?;
        physical.split("..").next()?.trim().parse().ok()
    })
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

/// The kernels of the new system in the order of its boot menu, the one that
/// starts last.
fn menu_kernels(target: &Path) -> Result<Vec<zoi_system::kernel::KernelImage>> {
    let mut kernels = zoi_system::kernel::discover_kernels(target)?;
    zoi_system::steps::order_kernels(target, &mut kernels, |k| &k.version);
    Ok(kernels)
}

/// Writes a boot entry for each kernel in the new system with `manager`
/// (whose entries go to `place`, for the log).
fn write_entries(
    runner: &mut Runner,
    target: &Path,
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
    let kernels = menu_kernels(target)?;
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
        .map(|kernel| BootEntry::from_kernel(kernel, kernel_params))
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
/// (`<ESP>/EFI/Linux`), as Zoi's kernel pipeline does on every update, for
/// the bootloader of `manager`.
fn write_ukis(
    runner: &mut Runner,
    target: &Path,
    kernel_params: &str,
    dir: &Path,
    signing: Option<&SigningKey>,
    manager: &dyn BootloaderManager
) -> Result<Vec<String>> {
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
            )
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        runner.note(&format!(
            "would run in the new system, per kernel: {}",
            crate::run::command_line("ukify", &args)
        ));
        if let Some(key) = signing {
            runner.note(&format!(
                "would sign each with {} for Secure Boot",
                key.key.display()
            ));
        }
        return Ok(vec!["<version>".to_string()]);
    }
    let kernels = menu_kernels(target)?;
    if kernels.iter().all(|k| k.initrd.is_none()) {
        anyhow::bail!(
            "found no kernel with an initramfs in {}/boot to build a unified \
             kernel image of",
            target.display()
        );
    }
    let built = zoi_system::uki::build_ukis(
        target,
        &kernels,
        kernel_params,
        dir,
        signing,
        &manager.image_steps(kernel_params)
    )?;
    for version in &built {
        runner.note(&format!(
            "{} in {}",
            zoi_system::uki::uki_name(version),
            dir.display()
        ));
    }
    Ok(built)
}

/// Signs `loader`'s files (and fwupd's) in the new system with `key`; `esp`
/// is the ESP (a host path) when the installed copies there are signed
/// too.
fn sign_boot_files(
    runner: &mut Runner,
    target: &Path,
    key: &SigningKey,
    loader: Loader,
    esp: Option<&Path>
) -> Result<()> {
    runner.stage("Signing the boot files for Secure Boot");
    if runner.dry_run() {
        runner.note(&format!(
            "would sign {loader:?}'s EFI files with {}",
            key.key.display()
        ));
        return Ok(());
    }
    let plan = zoi_system::secure_boot::signing_plan(target, loader, esp);
    let report = zoi_system::secure_boot::sign_targets(target, key, &plan);
    for file in &report.signed {
        runner.note(&format!("signed {file}"));
    }
    for file in &report.kept {
        runner.note(file);
    }
    if !report.errors.is_empty() {
        anyhow::bail!(
            "the boot files could not be signed: {}",
            report.errors.join("; ")
        );
    }
    Ok(())
}

/// Puts shim on the ESP at `esp` (a host path) to start `loader`, signed with
/// `key`, and has fwupd use it ([`zoi_system::shim`]).
fn place_shim(
    runner: &mut Runner,
    target: &Path,
    key: &SigningKey,
    loader: Loader,
    esp: &Path
) -> Result<()> {
    use zoi_system::shim;

    runner.stage("Installing shim, which starts the bootloader");
    if runner.dry_run() {
        runner.note(&format!(
            "would put {} and MokManager on {} to start {loader:?}",
            shim::SHIM,
            esp.display()
        ));
        return Ok(());
    }
    let placed = shim::place(target, loader, esp, key)
        .context("installing shim on the EFI system partition")?;
    for file in &placed.written {
        runner.note(&format!("wrote {file}"));
    }
    for note in &placed.notes {
        runner.note(note);
    }
    shim::set_up_fwupd(target).context("setting up fwupd for shim")?;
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
            .filter(|t| crate::parttype::is(t, crate::parttype::BIOS_BOOT))
            .map(|_| number)
    })
}

/// The numbers of the firmware's boot entries in `listing` (what
/// `efibootmgr -v` prints) named `label` that start from one of the
/// `partitions` (PARTUUIDs).
fn old_boot_entries(
    listing: &str,
    label: &str,
    partitions: &[String]
) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            // `Boot0001* Parlex Linux\tHD(1,GPT,<PARTUUID>,0x800,...)/...`
            let entry = line.strip_prefix("Boot")?;
            let (number, rest) = entry.split_at_checked(4)?;
            let (name, path) = rest.split_once('\t')?;
            let path = path.to_ascii_lowercase();
            (number.chars().all(|c| c.is_ascii_hexdigit())
                && name.trim_start_matches('*').trim() == label
                && partitions.iter().any(|uuid| {
                    !uuid.is_empty()
                        && path.contains(&uuid.to_ascii_lowercase())
                }))
            .then(|| number.to_string())
        })
        .collect()
}

/// Removes the firmware's entries `label` of the installation this one
/// replaces: from the same FAT partition, or from partitions that were
/// erased. One of the same system on another disk stays. What cannot be
/// removed is only noted.
fn remove_old_entries(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    layout: &Layout,
    label: &str
) {
    if runner.dry_run() {
        return;
    }
    let mut partitions = layout.erased_partitions.clone();
    if let Some(part) = &layout.fat_partition
        && let Ok(uuid) = Runner::query("lsblk", &["-ndo", "PARTUUID", part])
    {
        partitions.push(uuid.trim().to_string());
    }
    let target_str = target.to_string_lossy();
    let listing = Runner::query(
        zoi,
        &[
            "system",
            "distro",
            "chroot",
            &target_str,
            "--run",
            "efibootmgr -v"
        ]
    )
    .unwrap_or_default();
    for number in old_boot_entries(&listing, label, &partitions) {
        if let Err(e) = in_target(
            runner,
            zoi,
            target,
            "efibootmgr",
            &["--quiet", "--bootnum", &number, "--delete-bootnum"]
        ) {
            runner.note(&format!("the old boot entry stays: {e:#}"));
        }
    }
}

/// Adds an EFI boot entry `label` starting `loader` (a path on the ESP,
/// with backslashes) from the FAT partition of `layout`, in place of those
/// of an installation it replaces.
fn efi_boot_entry(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    layout: &Layout,
    label: &str,
    loader: &str
) -> Result<()> {
    remove_old_entries(runner, zoi, target, layout, label);
    let (disk, number) = match &layout.fat_partition {
        Some(part) if !runner.dry_run() => {
            disk_and_number(part).ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot tell which disk and partition {part} is"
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
            "--create", "--disk", &disk, "--part", &number, "--label", label,
            "--loader", loader
        ]
    )
}

/// What the firmware starts for GRUB, as a path on the ESP: with `shim`, that.
fn grub_loader(distro: &Distro, shim: bool) -> String {
    let name = if shim {
        zoi_system::shim::SHIM
    } else {
        "grubx64.efi"
    };
    format!("\\EFI\\{}\\{name}", distro.id)
}

/// Adds EFI boot entries for the copies of the EFI system partition on a
/// mirror's other disks. systemd-boot needs none: it is also where firmware
/// looks on a disk by itself. The new system starts from the first disk
/// without them, so what fails is only told.
fn add_copies_entries(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    layout: &Layout,
    distro: &Distro,
    kind: Bootloader,
    shim: bool
) {
    let loader = match kind {
        Bootloader::SystemdBoot => return,
        Bootloader::Grub => grub_loader(distro, shim),
        Bootloader::Limine => "\\EFI\\limine\\BOOTX64.EFI".to_string()
    };
    for (i, copy) in layout.esp_copies.iter().enumerate().rev() {
        let on_copy = Layout {
            fat_partition: Some(copy.device.clone()),
            ..layout.clone()
        };
        let label = format!("{} (disk {})", distro.name, i + 2);
        if let Err(e) =
            efi_boot_entry(runner, zoi, target, &on_copy, &label, &loader)
        {
            runner.warn(&format!(
                "the firmware has no boot entry for {}, the copy of the EFI \
                 system partition: {e:#}",
                copy.device
            ));
        }
    }
}

/// Installs GRUB for Secure Boot: signed unified kernel images on the ESP,
/// and GRUB's own image built standalone with a menu chainloading them
/// inside it (GRUB verifies no configuration read from disk), signed with
/// `key` ([`zoi_system::secure_boot::build_grub`]), at GRUB's place on the
/// ESP mounted at `esp` (or the removable-media path). With `shim`, that
/// starts GRUB.
#[allow(clippy::too_many_arguments)]
fn install_signed_grub(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    boot: &BootloaderConfig,
    layout: &Layout,
    distro: &Distro,
    kernel_params: &str,
    key: &SigningKey,
    esp: &str,
    grub: &Grub2,
    shim: bool
) -> Result<()> {
    let esp_dir = target.join(esp.trim_start_matches('/'));
    let dir = esp_dir.join(zoi_system::uki::UKI_DIR);
    let built =
        write_ukis(runner, target, kernel_params, &dir, Some(key), grub)?;
    let image = if boot.removable && shim {
        // shim is what the firmware finds there.
        esp_dir
            .join("EFI/BOOT")
            .join(zoi_system::shim::SECOND_STAGE)
    } else if boot.removable {
        esp_dir.join("EFI/BOOT/BOOTX64.EFI")
    } else {
        esp_dir.join("EFI").join(&distro.id).join("grubx64.efi")
    };
    runner.stage("Building GRUB's signed EFI image");
    if runner.dry_run() {
        let args = zoi_system::secure_boot::grub_mkstandalone_args(
            Path::new(zoi_system::secure_boot::GRUB_EMBEDDED_CONFIG),
            &zoi_system::uki::guest_path(target, &image)
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        runner.note(&format!(
            "would run in the new system: {}, then sign it with {}",
            crate::run::command_line("grub-mkstandalone", &args),
            key.key.display()
        ));
    } else {
        let images: Vec<(String, std::path::PathBuf)> = built
            .iter()
            .map(|v| (v.clone(), dir.join(zoi_system::uki::uki_name(v))))
            .collect();
        // The entries the menu is made from again on kernel updates.
        SystemdBoot::for_grub(target)
            .install_efi_entries(&images)
            .context("writing the boot entries")?;
        grub.write_scripts().context("writing GRUB's settings")?;
        let config = grub.embedded_config(&built, &dir);
        let done = zoi_system::secure_boot::build_grub(
            target,
            key,
            std::slice::from_ref(&image),
            &config
        )?;
        for file in done {
            runner.note(&format!("built and signed {file}"));
        }
    }
    if !layout.other_systems.is_empty() {
        runner.note(
            "the other systems are started from the firmware's boot menu: \
             GRUB's signed image only lists this system's kernels"
        );
    }
    if shim {
        place_shim(runner, target, key, Loader::Grub, &esp_dir)?;
    }
    if !boot.removable {
        let loader = grub_loader(distro, shim);
        efi_boot_entry(runner, zoi, target, layout, &distro.name, &loader)?;
    }
    // fwupd's EFI application.
    sign_boot_files(runner, target, key, Loader::Grub, Some(&esp_dir))
}

/// Generates an initramfs for each kernel in the new system, installs the
/// bootloader and writes its boot entries. With `signing` (Secure Boot,
/// see [`crate::secureboot`]) the bootloader's files are signed with it
/// before they are installed, systemd-boot and GRUB boot signed unified
/// kernel images (GRUB chainloads them), and Limine's configuration is
/// hashed and enrolled. With `shim` too, the firmware starts that, and it the
/// bootloader ([`zoi_system::shim`]). With `menu_hidden` the menu is hidden
/// while nothing has failed ([`zoi_system::steps`]).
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
    uefi: bool,
    signing: Option<&SigningKey>,
    shim: bool,
    menu_hidden: bool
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
    // Before the first disk's entry, which then comes before them.
    if uefi && !boot.removable {
        add_copies_entries(
            runner, zoi, target, layout, distro, boot.kind, shim
        );
    }
    let timeout = boot.timeout.unwrap_or(3);
    let esp = layout.esp.as_deref();
    let configured = zoi_system::kernel::configured_boot(target).bootloader;
    if !runner.dry_run() {
        zoi_system::steps::record_settings(target, configured.as_ref())
            .context("recording what the computer starts")?;
    }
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
            // `zoi system distro chroot` has its own PID namespace, which
            // bootctl takes for a container. There it does not look which
            // partition the ESP is on, and an entry it is told to make names
            // none: the firmware cannot start it. So it is made below.
            args.push("--variables=no");
            if let Some(key) = signing {
                // Into `systemd-boot<arch>.efi.signed`, which bootctl
                // installs in its place.
                sign_boot_files(
                    runner,
                    target,
                    key,
                    Loader::SystemdBoot,
                    None
                )?;
            }
            in_target(runner, zoi, target, "bootctl", &args)?;
            let esp_dir = target.join(esp.trim_start_matches('/'));
            if let Some(key) = signing.filter(|_| shim) {
                place_shim(runner, target, key, Loader::SystemdBoot, &esp_dir)?;
            }
            let started = if shim {
                zoi_system::shim::SHIM
            } else {
                "systemd-bootx64.efi"
            };
            // Firmware also finds systemd-boot by itself, as BOOTX64.EFI, but
            // starts another system's entry first.
            if !boot.removable
                && let Err(e) = efi_boot_entry(
                    runner,
                    zoi,
                    target,
                    layout,
                    "Linux Boot Manager",
                    &format!("\\EFI\\systemd\\{started}")
                )
            {
                runner.warn(&format!(
                    "the firmware has no boot entry for systemd-boot: {e:#}"
                ));
            }
            let boot_dir = layout.xbootldr.as_ref().map_or_else(
                || esp_dir.clone(),
                |x| target.join(x.trim_start_matches('/'))
            );
            runner.write(
                &esp_dir.join("loader/loader.conf"),
                &zoi_system::boot::loader_conf(
                    &format!(
                        "{}\neditor no\n",
                        zoi_system::boot::LOADER_DEFAULT
                    ),
                    Some(timeout),
                    menu_hidden
                ),
                0o644
            )?;
            let manager = SystemdBoot::new(boot_dir.join("loader/entries"))
                .with_root(target)
                .with_loader_dir(esp_dir.join("loader"))
                .as_loader(configured.as_ref())
                .with_menu_hidden(menu_hidden)
                .with_timeout(Some(timeout));
            if boot.uki || signing.is_some() {
                let built = write_ukis(
                    runner,
                    target,
                    kernel_params,
                    &boot_dir.join(zoi_system::uki::UKI_DIR),
                    signing,
                    &manager
                )?;
                if !runner.dry_run() {
                    manager
                        .install_uki_entries(&built)
                        .context("writing the boot menu")?;
                }
            } else {
                write_entries(
                    runner,
                    target,
                    kernel_params,
                    &manager,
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
            let entries_dir = target.join("boot/loader/entries");
            let grub_d = target.join("etc/grub.d");
            let grub = Grub2::new(&grub_d, "/boot/grub/grub.cfg")
                .with_root(target)
                .with_timeout(Some(timeout))
                .with_menu_hidden(menu_hidden)
                .with_efi_dir(
                    esp.map(|e| target.join(e.trim_start_matches('/')))
                )
                .with_signing(signing.cloned());
            if let (Some(key), Some(esp)) = (signing, esp) {
                install_signed_grub(
                    runner,
                    zoi,
                    target,
                    boot,
                    layout,
                    distro,
                    kernel_params,
                    key,
                    esp,
                    &grub,
                    shim
                )?;
            } else {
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
                            "found neither an EFI system partition nor the \
                             disk to install GRUB to"
                        )
                    }
                };
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                in_target(runner, zoi, target, "grub-install", &args)?;
                // The menu is Zoi's: its entries and the script listing
                // them, which kernel updates keep current; GRUB's own
                // 10_linux would list every kernel a second time.
                write_entries(
                    runner,
                    target,
                    kernel_params,
                    &SystemdBoot::for_grub(target),
                    &entries_dir
                )?;
            }
            // The script listing the entries, and how failed starts are
            // counted, in an environment file GRUB can write.
            runner.note(&format!(
                "write {}, and turn off GRUB's own 10_linux",
                grub_d.join(zoi_system::boot::GRUB_SCRIPT_NAME).display()
            ));
            if !runner.dry_run() {
                grub.write_scripts().context("writing GRUB's settings")?;
                if !target
                    .join(
                        zoi_system::boot::GRUB_BOOT_STATE
                            .trim_start_matches('/')
                    )
                    .exists()
                {
                    runner.note(
                        "GRUB cannot write a file to record a start that \
                         failed here (/boot on btrfs, LVM or RAID without an \
                         EFI system partition), so its menu always shows and \
                         nothing else starts by itself"
                    );
                }
            }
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
                    efi_boot_entry(
                        runner,
                        zoi,
                        target,
                        layout,
                        &distro.name,
                        "\\EFI\\limine\\BOOTX64.EFI"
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
                // A mirror's other disks, divided alike, start too.
                let others: &[String] = if layout.esp_copies.is_empty() {
                    &[]
                } else {
                    &layout.extra_boot_disks
                };
                for disk in others.iter().chain([&disk]) {
                    in_target(
                        runner,
                        zoi,
                        target,
                        "limine",
                        &["bios-install", disk, &number]
                    )?;
                }
                if !runner.dry_run() {
                    // Replaced again when the package changes.
                    zoi_system::limine::record_current(
                        target,
                        &share.join("limine-bios.sys")
                    )?;
                }
                boot_dir.join("limine/limine.conf")
            };
            if let Some(key) = signing {
                runner.note(&format!(
                    "the paths in {} carry their BLAKE2B hash, and the file's \
                     hash is enrolled into Limine (limine enroll-config), \
                     signed with {}",
                    config.display(),
                    key.key.display()
                ));
                if uefi {
                    sign_boot_files(runner, target, key, Loader::Limine, None)?;
                }
            }
            // A reinstallation keeps the ESP: the old system's menu goes.
            if !runner.dry_run() {
                zoi_system::boot::remove_limine_config(&config)?;
                // And what the firmware remembers of it.
                if !boot.removable
                    && let Some(variables) =
                        zoi_system::limine::LoaderVariables::of_this_machine()
                    && let Err(e) = variables.clear_entries()
                {
                    runner.note(&format!("the old default stays: {e:#}"));
                }
            }
            let limine = Limine::new(&config, Some(timeout))
                .with_root(target)
                .with_menu_hidden(menu_hidden)
                .with_signing(signing.cloned());
            write_entries(runner, target, kernel_params, &limine, &config)?;
            // The keys are enrolled next: the firmware then starts nothing
            // unsigned.
            let binary = config.with_file_name("BOOTX64.EFI");
            if uefi
                && signing.is_some()
                && !runner.dry_run()
                && zoi_system::secure_boot::file_signature(&binary)
                    != zoi_system::secure_boot::Signature::Signed
            {
                anyhow::bail!(
                    "{} was not signed: it would not start with Secure Boot",
                    binary.display()
                );
            }
            // The other systems' loaders on the shared ESP, after the
            // kernels.
            let others = crate::beside::limine_systems(&layout.other_systems);
            if uefi && !others.is_empty() {
                for (title, loader) in &others {
                    runner.note(&format!("list {title} ({loader})"));
                }
                if !runner.dry_run() {
                    limine.list_other_systems(&others)?;
                }
            }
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
    fn zram_swap_turns_zswap_off() {
        use crate::config::Swap;
        assert_eq!(
            with_swap_params("root=UUID=abcd rw", Swap::Zram),
            "root=UUID=abcd rw zswap.enabled=0"
        );
        assert_eq!(
            with_swap_params("rw zswap.enabled=0", Swap::Zram),
            "rw zswap.enabled=0"
        );
        assert_eq!(
            with_swap_params("rw", Swap::ZramAndFile),
            "rw zswap.enabled=0"
        );
        // zswap stays on in front of a swap file, where it saves disk I/O.
        assert_eq!(with_swap_params("rw", Swap::File), "rw");
        assert_eq!(with_swap_params("rw", Swap::None), "rw");
    }

    #[test]
    fn a_swap_file_s_start_is_read() {
        assert_eq!(swap_file_offset("198122980\n"), Some(198_122_980));
        let listed =
            "Filesystem type is: ef53\nFile size of /mnt/swapfile is \
             1073741824 (262144 blocks of 4096 bytes)\n ext:     \
             logical_offset:        physical_offset: length:   expected: \
             flags:\n   0:        0..   32767:      34816..     67583:  \
             32768:\n   1:    32768..   65535:      67584..    100351:  \
             32768:\n";
        assert_eq!(swap_file_offset(listed), Some(34816));
        assert_eq!(swap_file_offset("open: Permission denied"), None);
    }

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
    /// entries on XBOOTLDR, Fedora's loader listed; GRUB and Limine
    /// chainload both.
    #[test]
    fn a_shared_esp_lists_the_other_systems() {
        use crate::disk::{MountedFs, OtherLoader};
        let distro = Distro::example();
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
            true,
            None,
            false,
            true
        )
        .expect("systemd-boot");
        let log = std::fs::read_to_string(dir.path().join("sd/install.log"))
            .expect("log");
        for step in [
            "bootctl install --esp-path=/efi --boot-path=/boot --variables=no",
            "--label 'Linux Boot Manager'",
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
            true,
            None,
            false,
            false
        )
        .expect("grub");
        let log = std::fs::read_to_string(dir.path().join("grub/install.log"))
            .expect("log");
        assert!(log.contains("etc/grub.d/30_zoios_other (755)"), "{log}");

        boot.kind = Bootloader::Limine;
        let mut runner = Runner::new(true, Some(&dir.path().join("limine")));
        install(
            &mut runner,
            "zoi",
            &target,
            &boot,
            &layout,
            &distro,
            "rw",
            true,
            None,
            false,
            true
        )
        .expect("limine");
        let log =
            std::fs::read_to_string(dir.path().join("limine/install.log"))
                .expect("log");
        for step in [
            "mnt/efi/EFI/limine/limine.conf",
            "list Windows Boot Manager (/EFI/Microsoft/Boot/bootmgfw.efi)",
            "list fedora (/EFI/fedora/shimx64.efi)"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
    }

    #[test]
    fn only_replaced_boot_entries_are_removed() {
        let listing = concat!(
            "BootCurrent: 0001\nTimeout: 1 seconds\n",
            "BootOrder: 0001,0002,0003,0004,000A\n",
            "Boot0001* Parlex Linux\tHD(1,GPT,AAAA-1,0x800,0x200000)/",
            "File(\\EFI\\limine\\BOOTX64.EFI)\n",
            "Boot0002* Parlex Linux\tHD(1,GPT,bbbb-2,0x800,0x200000)/",
            "File(\\EFI\\limine\\BOOTX64.EFI)\n",
            "Boot0003* Windows Boot Manager\tHD(1,GPT,aaaa-1,0x800,0x32000)\n",
            "Boot0004  Parlex Linux Beta\tHD(1,GPT,aaaa-1,0x800,0x32000)\n",
            "Boot000A  Parlex Linux\tHD(1,GPT,cccc-3,0x800,0x200000)\n"
        );
        let gone = ["aaaa-1", "cccc-3", ""].map(ToString::to_string).to_vec();
        // The one on a disk that stays (bbbb-2) is another installation.
        assert_eq!(
            old_boot_entries(listing, "Parlex Linux", &gone),
            ["0001", "000A"]
        );
        assert_eq!(
            old_boot_entries(listing, "Parlex Linux", &[]),
            Vec::<String>::new()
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
