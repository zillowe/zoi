//! The boot menu a rollback to a snapshot writes before it replaces the root.
//!
//! Where the menu is decides how: see [`MenuKind`]. In every case it is
//! complete, with an entry for the snapshot of the replaced root, before the
//! roots are exchanged: that entry is the way back when the restored system
//! does not start.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use crate::boot::{
    BootloaderManager, Grub2, SnapshotBootEntry, detect_bootloader_in
};
use crate::kernel::{BootSettings, KernelImage, SyncReport};
use crate::secure_boot::{Loader, Policy, SigningKey};

/// What the names of the snapshots' unified kernel images start with. Not as
/// those of the kernels do (`zoios-`): the kernel pipeline deletes the images
/// of versions it does not know, and systemd-boot starts the first entry that
/// is called `zoios-*`.
const IMAGE_PREFIX: &str = "zoi-snapshot-";

/// Where a system's GRUB menu can be, inside its root.
const GRUB_MENUS: [&str; 2] = ["boot/grub2/grub.cfg", "boot/grub/grub.cfg"];

/// Where the boot menu is, and what it can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// On a partition of its own, starting kernels from there: systemd-boot
    /// and Limine. The same menu serves the old and the new root.
    Shared,
    /// GRUB's, which `grub-mkconfig` writes with the root it runs in: with
    /// `/boot` in the root subvolume the new root has a menu of its own, from
    /// when its snapshot was taken, and in every case the menu may name files
    /// of the root (its fonts and theme).
    Grub,
    /// systemd-boot that can only start unified kernel images: they are
    /// signed, or `/boot` is on a filesystem it cannot read. It lists the
    /// images it finds.
    Images,
    /// Built into GRUB's signed image, starting signed unified kernel images
    /// only. Neither `/boot` nor the root has a say in it.
    Embedded
}

/// What starts a snapshot under [`MenuKind::Images`] and
/// [`MenuKind::Embedded`]: a unified kernel image is made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotImage {
    /// The snapshot's number.
    pub number: u32,
    /// The menu title.
    pub label: String,
    /// The kernel (a host path).
    pub kernel: KernelImage,
    /// The kernel command line, mounting the snapshot as `/`.
    pub cmdline: String
}

/// The file name of the unified kernel image of snapshot `number`.
#[must_use]
pub(crate) fn image_name(number: u32) -> String {
    format!("{IMAGE_PREFIX}{number}.efi")
}

/// The numbers of the snapshots with an image in `dir`, newest first.
pub(crate) fn image_numbers(dir: &Path) -> Vec<u32> {
    let mut numbers: Vec<u32> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix(IMAGE_PREFIX)?
                .strip_suffix(".efi")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable_by(|a, b| b.cmp(a));
    numbers
}

/// The key the running system's boot files are signed with, when they are.
fn signing_key(boot: &BootSettings) -> Result<Option<SigningKey>> {
    // The firmware's state is only asked for the running system, whose place
    // the new root takes.
    Ok(Policy::for_root(Path::new("/"), boot.secure_boot.as_ref())
        .signing_key()?
        .cloned())
}

/// The [`MenuKind`] of the running system.
///
/// # Errors
///
/// Returns an error if the settings `boot` could not be read, there is no
/// bootloader Zoi knows, or its signing key is missing.
pub(crate) fn kind(
    separate_boot: bool,
    boot: &BootSettings
) -> Result<MenuKind> {
    if let Some(problem) = &boot.problem {
        bail!("{problem}");
    }
    let bootloader =
        detect_bootloader_in(Path::new("/"), boot.bootloader.as_ref())?;
    let signed = signing_key(boot)?.is_some();
    let images = crate::kernel::boots_images(bootloader.as_ref(), boot, signed);
    Ok(kind_of(
        Loader::from_name(bootloader.name()),
        separate_boot,
        images,
        signed
    ))
}

/// The [`MenuKind`] of `loader`, which starts unified kernel images when
/// `images`, `signed` ones or not.
fn kind_of(
    loader: Loader,
    separate_boot: bool,
    images: bool,
    signed: bool
) -> MenuKind {
    match loader {
        Loader::Grub if images && signed => MenuKind::Embedded,
        Loader::Grub => MenuKind::Grub,
        Loader::SystemdBoot if images && (signed || !separate_boot) => {
            MenuKind::Images
        }
        _ => MenuKind::Shared
    }
}

/// The warnings of `report`, or its errors as one.
pub(crate) fn outcome(report: SyncReport) -> Result<Vec<String>> {
    if report.errors.is_empty() {
        Ok(report.warnings)
    } else {
        Err(anyhow!(report.errors.join("; ")))
    }
}

/// Lists `entries` as the snapshots in the menu of the system under `root`.
///
/// # Errors
///
/// Returns an error if the menu cannot be written.
pub(crate) fn write_entries(
    root: &Path,
    boot: &BootSettings,
    entries: &[SnapshotBootEntry]
) -> Result<()> {
    detect_bootloader_in(root, boot.bootloader.as_ref())?
        .install_snapshot_entries(entries)
}

/// Writes the GRUB menu of the system under `root`, with its `kernels` (none
/// leaves those listed) and the snapshots `entries`.
///
/// Unified kernel images are not used, whatever `boot` says: they are on the
/// EFI partition, where the replaced root still needs its own.
///
/// # Errors
///
/// Returns an error if the menu cannot be written.
pub(crate) fn write_grub(
    root: &Path,
    boot: &BootSettings,
    kernels: &[KernelImage],
    entries: &[SnapshotBootEntry]
) -> Result<Vec<String>> {
    let mut boot = boot.clone();
    if let Some(config) = &mut boot.bootloader {
        config.uki = false;
    }
    let bootloader = detect_bootloader_in(root, boot.bootloader.as_ref())?;
    let mut report = SyncReport::default();
    if !kernels.is_empty() {
        crate::kernel::write_menu(
            root,
            bootloader.as_ref(),
            kernels,
            &boot,
            None,
            true,
            &mut report
        );
    }
    let warnings = outcome(report)?;
    bootloader.install_snapshot_entries(entries)?;
    Ok(warnings)
}

/// Zoi's boot entries and the GRUB menu in a `/boot`, as they were.
pub(crate) struct SavedMenu {
    /// Where the boot entries are.
    entries: PathBuf,
    /// Each file and what is in it.
    files: Vec<(PathBuf, Vec<u8>)>
}

impl SavedMenu {
    /// Those in the `/boot` of the system under `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be read.
    pub(crate) fn of(root: &Path) -> Result<Self> {
        let entries = root.join("boot/loader/entries");
        let mut files = Vec::new();
        for path in GRUB_MENUS
            .iter()
            .map(|menu| root.join(menu))
            .chain([root.join("boot/loader/zoi-steps")])
            .chain(entry_files(&entries))
        {
            match fs::read(&path) {
                Ok(content) => files.push((path, content)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("Failed to read {}", path.display())
                    });
                }
            }
        }
        Ok(Self { entries, files })
    }

    /// Puts them back, and deletes the boot entries written since.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be written or deleted.
    pub(crate) fn restore(&self) -> Result<()> {
        for path in entry_files(&self.entries) {
            if !self.files.iter().any(|(saved, _)| *saved == path) {
                fs::remove_file(&path).with_context(|| {
                    format!("Failed to remove {}", path.display())
                })?;
            }
        }
        for (path, content) in &self.files {
            zoi_core::atomic::write(path, content, 0o600)?;
        }
        Ok(())
    }
}

/// Zoi's boot entries in the directory `entries`.
fn entry_files(entries: &Path) -> Vec<PathBuf> {
    fs::read_dir(entries)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.file_name().to_string_lossy().starts_with("zoios-")
        })
        .map(|entry| entry.path())
        .collect()
}

/// The `ukify` arguments that make `image`, whose files are `kernel` and
/// `initrd`, into `output` (paths inside the system).
fn image_args(
    image: &SnapshotImage,
    kernel: &Path,
    initrd: &Path,
    output: &Path
) -> Vec<String> {
    let mut args = crate::uki::ukify_args(
        kernel,
        initrd,
        &image.cmdline,
        &image.kernel.version,
        output
    );
    // systemd-boot takes the title and the place in the menu from here: below
    // every kernel, whatever the distribution's name.
    args.push(format!(
        "--os-release=ID=zz-snapshot\nPRETTY_NAME=\"{}\"\nVERSION_ID={}\n",
        image.label, image.number
    ));
    args
}

/// Builds the unified kernel image of a snapshot into the EFI partition of
/// the system under `root`, signed when the boot files are.
///
/// # Errors
///
/// Returns an error if there is nowhere to put it or it cannot be built; no
/// half of it is left.
pub(crate) fn write_image(
    root: &Path,
    boot: &BootSettings,
    image: &SnapshotImage
) -> Result<()> {
    let dir = detect_bootloader_in(root, boot.bootloader.as_ref())?
        .uki_dir()
        .context("there is no EFI system partition")?;
    let initrd =
        image.kernel.initrd.as_deref().with_context(|| {
            format!("no initramfs of {}", image.kernel.version)
        })?;
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    let target = dir.join(image_name(image.number));
    let partial = target.with_extension("efi.new");
    let guest = |path: &Path| crate::uki::guest_path(root, path);
    let mut command = Command::new("ukify");
    command.args(image_args(
        image,
        &guest(&image.kernel.image),
        &guest(initrd),
        &guest(&partial)
    ));
    let signing = signing_key(boot)?;
    let built = crate::kernel::run_in_root(root, &mut command).and_then(|ok| {
        if ok {
            crate::uki::sign_image(root, signing.as_ref(), &partial)?;
            crate::kernel::place_file(&partial, &target)
        } else {
            bail!("ukify failed (is there room on the EFI partition?)")
        }
    });
    if built.is_err() {
        let _ = fs::remove_file(&partial);
    }
    built.with_context(|| {
        format!("Failed to build the image of snapshot {}", image.number)
    })
}

/// Deletes the unified kernel image of snapshot `number` from the EFI
/// partition of the system under `root`, if there is one.
///
/// # Errors
///
/// Returns an error if it cannot be deleted.
pub(crate) fn remove_image(
    root: &Path,
    boot: &BootSettings,
    number: u32
) -> Result<()> {
    let path = detect_bootloader_in(root, boot.bootloader.as_ref())?
        .uki_dir()
        .map(|dir| dir.join(image_name(number)));
    match path {
        Some(path) if path.exists() => fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display())),
        _ => Ok(())
    }
}

/// Deletes the images in `dir` of the snapshots not in `keep`. Returns
/// whether there were any.
///
/// # Errors
///
/// Returns an error if one cannot be deleted.
pub(crate) fn remove_images(dir: &Path, keep: &[u32]) -> Result<bool> {
    let mut removed = false;
    for number in image_numbers(dir) {
        if !keep.contains(&number) {
            let path = dir.join(image_name(number));
            fs::remove_file(&path).with_context(|| {
                format!("Failed to remove {}", path.display())
            })?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Builds the unified kernel images of `kernels` (with none, those there
/// stay) and GRUB's signed image with a menu of them and of the snapshots'
/// images, for the system under `root`, where the EFI partition is mounted
/// too. The system under `built_by` built the image there is.
///
/// The record of what GRUB's image was built from is in the root, so it is
/// written in the one that will run.
///
/// # Errors
///
/// Returns an error if something cannot be built or signed.
pub(crate) fn write_embedded(
    root: &Path,
    built_by: &Path,
    boot: &BootSettings,
    kernels: &[KernelImage]
) -> Result<Vec<String>> {
    let key = signing_key(boot)?.context("there is no signing key")?;
    let config = boot.bootloader.as_ref();
    let esp = crate::secure_boot::esp_dir(
        root,
        config.and_then(|c| c.efi_dir.as_deref())
    );
    crate::secure_boot::share_grub_images(built_by, root)?;
    let grub = Grub2::detect_in(root)
        .context("there is no GRUB menu")?
        .with_timeout(config.and_then(|c| c.timeout))
        .with_menu_hidden(
            config.is_some_and(crate::config::BootloaderConfig::menu_hidden)
        )
        .with_efi_dir(esp)
        .with_signing(Some(key.clone()));
    let mut report = SyncReport::default();
    if kernels.is_empty() {
        grub.refresh()?;
    } else {
        crate::kernel::write_menu(
            root,
            &grub,
            kernels,
            boot,
            Some(&key),
            false,
            &mut report
        );
    }
    let warnings = outcome(report)?;
    let embedded = root
        .join(crate::secure_boot::GRUB_EMBEDDED_CONFIG.trim_start_matches('/'));
    let menu = fs::read_to_string(&embedded)
        .with_context(|| format!("Failed to read {}", embedded.display()))?;
    let listed = grub.uki_dir().is_none_or(|dir| {
        image_numbers(&dir)
            .iter()
            .all(|number| menu.contains(&image_name(*number)))
    });
    if !listed {
        bail!("GRUB's signed image does not list the snapshots");
    }
    Ok(warnings)
}

/// The GRUB menu in `root`: its path, and what it says. One that a link leads
/// out of `root` is not it.
pub(crate) fn grub_menu(root: &Path) -> Result<(PathBuf, String)> {
    let inside = fs::canonicalize(root)?;
    let path = GRUB_MENUS
        .iter()
        .filter_map(|menu| fs::canonicalize(root.join(menu)).ok())
        .find(|path| path.is_file() && path.starts_with(&inside))
        .with_context(|| {
            format!("There is no grub.cfg in {}", root.display())
        })?;
    let text = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    Ok((path, text))
}

/// Makes the GRUB menu written in `root` right for when it has its final
/// name, and checks it.
///
/// GRUB names files from the top of a btrfs filesystem, so the menu names
/// `staged`, the subvolume `root` is now. Once the roots are exchanged that is
/// the replaced one, soon to be deleted, and `root` is `main`.
///
/// # Errors
///
/// Returns an error if there is no menu, or `undo` (the subvolume of a
/// snapshot) is given and no entry starts it with a kernel in `root`.
pub(crate) fn settle_grub_menu(
    root: &Path,
    staged: &str,
    main: &str,
    undo: Option<&str>
) -> Result<()> {
    let (path, text) = grub_menu(root)?;
    let text = text.replace(staged, main);
    if let Some(undo) = undo
        && !starts_snapshot(&text, root, main, undo)
    {
        bail!("{} has no working entry for {undo}", path.display());
    }
    zoi_core::atomic::write(&path, text, 0o600)
}

/// Whether the GRUB menu `text` has an entry that mounts the subvolume `undo`
/// as `/`, with a kernel that is in `root`, which GRUB will find as `main`.
fn starts_snapshot(text: &str, root: &Path, main: &str, undo: &str) -> bool {
    let subvolume = format!("subvol={undo}");
    let mounts_it = |word: &str| {
        word.strip_prefix("rootflags=")
            .is_some_and(|flags| flags.split(',').any(|f| f == subvolume))
    };
    text.lines()
        .filter_map(|line| line.trim_start().strip_prefix("linux "))
        .filter(|line| line.split_whitespace().any(mounts_it))
        .filter_map(|line| line.split_whitespace().next())
        .filter_map(|kernel| kernel.strip_prefix('/'))
        .any(|kernel| {
            let in_root = kernel
                .strip_prefix(main)
                .and_then(|rest| rest.strip_prefix('/'));
            // Else `/boot` is a filesystem of its own.
            in_root
                .map_or_else(
                    || root.join("boot").join(kernel),
                    |kernel| root.join(kernel)
                )
                .is_file()
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_menu_is_looked_for_where_the_bootloader_reads_it() {
        use Loader::{Grub, Limine, SystemdBoot};
        // Loader, separate /boot, unified kernel images, signed.
        for (loader, separate, images, signed, expected) in [
            (Grub, false, false, false, MenuKind::Grub),
            (Grub, false, true, false, MenuKind::Grub),
            (Grub, false, true, true, MenuKind::Embedded),
            (Grub, true, false, false, MenuKind::Grub),
            (Grub, true, true, true, MenuKind::Embedded),
            (SystemdBoot, true, false, false, MenuKind::Shared),
            (SystemdBoot, true, true, false, MenuKind::Shared),
            (SystemdBoot, true, true, true, MenuKind::Images),
            (SystemdBoot, false, true, false, MenuKind::Images),
            (Limine, true, false, false, MenuKind::Shared),
            (Limine, true, false, true, MenuKind::Shared)
        ] {
            assert_eq!(
                kind_of(loader, separate, images, signed),
                expected,
                "{loader:?} {separate} {images} {signed}"
            );
        }
    }

    #[test]
    fn a_grub_menu_is_right_for_the_final_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("@.zoi-old-2");
        fs::create_dir_all(root.join("boot/grub")).expect("mkdir");
        let menu = root.join("boot/grub/grub.cfg");
        let undo = "@snapshots/2/snapshot";
        let text = "font=/@.zoi-old-2/usr/share/grub/unicode.pf2\n    linux \
                    /@.zoi-old-2/boot/vmlinuz-6.13 root=UUID=x \
                    rootflags=subvol=@snapshots/2/snapshot,compress=zstd ro\n";
        fs::write(&menu, text).expect("write");

        // The kernel it names is not there.
        let settle = |undo| settle_grub_menu(&root, "@.zoi-old-2", "@", undo);
        assert!(settle(Some(undo)).is_err());
        assert_eq!(fs::read_to_string(&menu).expect("read"), text);

        fs::write(root.join("boot/vmlinuz-6.13"), "k").expect("write");
        assert!(settle(Some("@snapshots/3/snapshot")).is_err());
        settle(Some(undo)).expect("settle");
        let settled = fs::read_to_string(&menu).expect("read");
        assert!(settled.contains("linux /@/boot/vmlinuz-6.13 "), "{settled}");
        assert!(!settled.contains("zoi-old"), "{settled}");

        fs::remove_file(&menu).expect("rm");
        assert!(settle(None).is_err());
    }

    #[test]
    fn a_menu_on_a_boot_partition_names_kernels_from_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let boot = dir.path().join("boot");
        fs::create_dir_all(boot.join("grub2")).expect("mkdir");
        let menu = boot.join("grub2/grub.cfg");
        let undo = "@snapshots/2/snapshot";
        let entry = |kernel: &str| {
            format!("linux {kernel} rootflags=subvol={undo} ro\n")
        };
        let settle =
            || settle_grub_menu(dir.path(), "@.zoi-old-2", "@", Some(undo));
        fs::write(boot.join("vmlinuz-6.13"), "k").expect("write");
        fs::write(&menu, entry("/vmlinuz-6.13")).expect("write");
        settle().expect("settle");
        // In the root, GRUB needs the subvolume's name before it.
        fs::write(&menu, entry("/boot/vmlinuz-6.13")).expect("write");
        assert!(settle().is_err());
    }

    #[test]
    fn a_saved_menu_is_put_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let entries = dir.path().join("boot/loader/entries");
        let menu = dir.path().join("boot/grub/grub.cfg");
        fs::create_dir_all(&entries).expect("mkdir");
        fs::create_dir_all(dir.path().join("boot/grub")).expect("mkdir");
        fs::write(&menu, "old").expect("write");
        let write = |name: &str, text: &str| {
            fs::write(entries.join(name), text).expect("write");
        };
        write("zoios-6.13.0.conf", "old");
        write("other.conf", "old");
        let saved = SavedMenu::of(dir.path()).expect("save");

        fs::write(&menu, "new").expect("write");
        fs::remove_file(entries.join("zoios-6.13.0.conf")).expect("rm");
        write("zoios-6.12.1.conf", "new");
        write("zoios-snapshot-2.conf", "new");
        write("other.conf", "new");
        saved.restore().expect("restore");
        let read = |name: &str| fs::read_to_string(entries.join(name)).ok();
        assert_eq!(fs::read_to_string(&menu).expect("read"), "old");
        assert_eq!(read("zoios-6.13.0.conf").as_deref(), Some("old"));
        assert_eq!(read("zoios-6.12.1.conf"), None);
        assert_eq!(read("zoios-snapshot-2.conf"), None);
        // Not one of Zoi's.
        assert_eq!(read("other.conf").as_deref(), Some("new"));
    }

    #[test]
    fn a_snapshots_image_is_none_of_the_kernels() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["zoios-6.13.0.efi", &image_name(2), &image_name(10)] {
            fs::write(dir.path().join(name), "x").expect("write");
        }
        assert_eq!(image_numbers(dir.path()), [10, 2]);
        assert_eq!(crate::uki::image_versions(dir.path()), ["6.13.0"]);
        crate::uki::prune_ukis(dir.path(), &[]).expect("prune");
        assert_eq!(image_numbers(dir.path()), [10, 2]);
        assert!(remove_images(dir.path(), &[10]).expect("remove"));
        assert!(!remove_images(dir.path(), &[10]).expect("remove"));
        assert_eq!(image_numbers(dir.path()), [10]);
    }

    #[test]
    fn grubs_signed_menu_lists_the_snapshots_last() {
        let dir = tempfile::tempdir().expect("tempdir");
        let images = dir.path().join("EFI/Linux");
        fs::create_dir_all(&images).expect("mkdir");
        for name in ["zoios-6.13.0.efi", &image_name(2)] {
            fs::write(images.join(name), "x").expect("write");
        }
        let titles: Vec<String> = crate::boot::grub_image_entries(
            dir.path(),
            &["6.12.1".into(), "6.13.0".into()],
            &images
        )
        .into_iter()
        .map(|entry| entry.title)
        .collect();
        assert_eq!(
            titles,
            ["ZoiOS 6.13.0", "ZoiOS 6.12.1", "ZoiOS snapshot 2"]
        );
    }

    #[test]
    fn the_new_root_knows_the_grub_images_but_builds_them_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (old, new) = (dir.path().join("@"), dir.path().join("@new"));
        let record = "var/lib/zoi/secure-boot/grub-images";
        for (root, menu) in [(&old, "b"), (&new, "a")] {
            zoi_core::atomic::write(
                &root.join(record),
                format!("menu {menu}\nimage /efi/EFI/{menu}/grubx64.efi\n"),
                0o644
            )
            .expect("write");
        }
        crate::secure_boot::share_grub_images(&old, &new).expect("share");
        assert_eq!(
            fs::read_to_string(new.join(record)).expect("read"),
            "image /efi/EFI/b/grubx64.efi\n"
        );
    }

    #[test]
    fn a_snapshots_image_has_its_own_title() {
        let image = SnapshotImage {
            number: 2,
            label: "Snapshot 2".into(),
            kernel: KernelImage {
                version: "6.13.0".into(),
                image: "/boot/k".into(),
                initrd: Some("/boot/i".into()),
                modules: None
            },
            cmdline: "rootflags=subvol=@snapshots/2/snapshot ro".into()
        };
        let args = image_args(
            &image,
            Path::new("/boot/k"),
            Path::new("/boot/i"),
            Path::new("/boot/efi/x")
        );
        for expected in [
            "--linux=/boot/k",
            "--cmdline=rootflags=subvol=@snapshots/2/snapshot ro",
            "--os-release=ID=zz-snapshot\nPRETTY_NAME=\"Snapshot \
             2\"\nVERSION_ID=2\n"
        ] {
            assert!(args.iter().any(|a| a == expected), "{args:?}");
        }
    }
}
