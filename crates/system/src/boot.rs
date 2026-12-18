//! Bootloader integration for `ZoiOS`.
//!
//! `ZoiOS` installs packages directly into the system root rather than
//! assembling an immutable store, so the bootloader has to be told about new
//! kernels explicitly. Each `BootloaderManager` implementation owns one
//! bootloader and knows how to write, refresh and remove an entry for it.
//!
//! Supported: `systemd-boot`, `grub2` and `limine`. Detection is by inspecting
//! the filesystem, because that is the only reliable signal available before
//! the machine has booted the thing it is trying to boot.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use crate::kernel::KernelImage;

/// Default directory an EFI system partition is mounted at.
const DEFAULT_EFI_DIR: &str = "/boot/efi";

/// Where `systemd-boot` keeps its per-entry files.
const SYSTEMD_BOOT_ENTRIES: &str = "/boot/loader/entries";

/// Prefix of the file names Zoi owns inside that directory.
///
/// The prefix matters: a foreign entry dropped in by the administrator should
/// survive every prune, while anything Zoi generated must be removable.
const ENTRY_PREFIX: &str = "zoios-";

/// A single bootable kernel/initramfs pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootEntry {
    /// Kernel version this entry boots.
    pub version: String,
    /// Absolute path to the kernel image.
    pub kernel: PathBuf,
    /// Absolute path to the initramfs.
    pub initrd: PathBuf,
    /// Kernel command line.
    pub cmdline: String,
    /// Optional human readable label. Falls back to the version.
    pub label: Option<String>
}

impl BootEntry {
    /// Builds an entry from a discovered kernel, defaulting to `cmdline`.
    ///
    /// # Errors
    ///
    /// Returns an error if the kernel has no initramfs, since a boot entry
    /// without one cannot boot.
    pub fn from_kernel(kernel: &KernelImage, cmdline: &str) -> Result<Self> {
        let initrd = kernel.initrd.clone().ok_or_else(|| {
            anyhow!(
                "Kernel {} has no initramfs. Run 'zoi system apply' so one is \
                 generated, or disable the initramfs in this kernel's package.",
                kernel.version
            )
        })?;

        Ok(Self {
            version: kernel.version.clone(),
            kernel: kernel.image.clone(),
            initrd,
            cmdline: cmdline.to_string(),
            label: None
        })
    }
}

/// A boot entry starting the system from a btrfs snapshot of its root (see
/// [`crate::snapshot`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBootEntry {
    /// The snapshot's number.
    pub number: u32,
    /// The menu title, made of characters every bootloader takes as they
    /// are.
    pub label: String,
    /// The kernel image, as the bootloader sees it (from the root of the
    /// filesystem it is on).
    pub kernel: PathBuf,
    /// The initramfs, as the bootloader sees it.
    pub initrd: PathBuf,
    /// The kernel command line, mounting the snapshot as `/`.
    pub cmdline: String
}

/// A bootloader `ZoiOS` can write entries into.
pub trait BootloaderManager {
    /// Short identifier, matching the `type` field in `system.lua`.
    fn name(&self) -> &str;

    /// Writes or refreshes boot entries.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be written.
    fn install_entries(&self, entries: &[BootEntry]) -> Result<Vec<String>>;

    /// Removes the entry Zoi created for `version`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be rewritten.
    fn remove_entry(&self, version: &str) -> Result<()>;

    /// Where this bootloader finds unified kernel images by itself (a host
    /// path), when it does: `EFI/Linux` beside systemd-boot's entries.
    fn uki_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Lists the unified kernel images of `versions` (built into
    /// [`BootloaderManager::uki_dir`]) in the menu in place of their
    /// kernels' entries. By default each kernel's entry is removed: the
    /// bootloader finds the images by itself.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be written.
    fn install_uki_entries(&self, versions: &[String]) -> Result<()> {
        for version in versions {
            self.remove_entry(version)?;
        }
        Ok(())
    }

    /// Replaces the snapshot entries with `entries` (none removes them
    /// all). They are listed after the kernels, never as the default.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be written.
    fn install_snapshot_entries(
        &self,
        entries: &[SnapshotBootEntry]
    ) -> Result<()>;
}

/// Prefix of the `systemd-boot` entry files of snapshots.
const SNAPSHOT_ENTRY_PREFIX: &str = "zoios-snapshot-";

/// `sort-key` of the kernel entries: sorted before the snapshot entries
/// ([`SNAPSHOT_SORT_KEY`]), so a kernel stays the default.
const KERNEL_SORT_KEY: &str = "zoios";

/// `sort-key` of the snapshot entries.
const SNAPSHOT_SORT_KEY: &str = "zoios-snapshot";

/// `guest` (an absolute path inside the system) on the host: under `root`.
fn in_root(root: &Path, guest: &str) -> PathBuf {
    root.join(guest.trim_start_matches('/'))
}

/// `systemd-boot` (formerly systemd-bootctl).
///
/// One `.conf` file per kernel in `/boot/loader/entries`, which is what
/// `bootctl` itself does and what `systemctl reboot --boot-loader-entry=`
/// understands.
pub struct SystemdBoot {
    /// The root of the system the entries belong to (`/` for the running
    /// system). Kernel paths are written as that system's bootloader sees
    /// them, never looking above it.
    root: PathBuf,
    /// Entries directory, as a host path.
    entries_dir: PathBuf,
    /// Menu timeout to write to `loader.conf`, when configured.
    timeout: Option<u32>,
    /// The ESP's `loader` directory (host path), when the entries are on
    /// an XBOOTLDR partition: `loader.conf` is only read from the ESP.
    loader_dir: Option<PathBuf>
}

impl SystemdBoot {
    /// Creates a manager writing into `entries_dir` (e.g.
    /// `/boot/loader/entries`) for the running system.
    pub fn new(entries_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: PathBuf::from("/"),
            entries_dir: entries_dir.into(),
            timeout: None,
            loader_dir: None
        }
    }

    /// The same manager, writing `loader.conf` into `loader_dir` (the
    /// ESP's `loader` directory, a host path) rather than beside the
    /// entries: for entries on an XBOOTLDR partition.
    #[must_use]
    pub fn with_loader_dir(mut self, loader_dir: impl Into<PathBuf>) -> Self {
        self.loader_dir = Some(loader_dir.into());
        self
    }

    /// The manager for the system under `root` whose XBOOTLDR partition is
    /// mounted at `xbootldr` and ESP at `efi_dir` (else `/efi`, then
    /// `/boot/efi`), both paths inside it.
    #[must_use]
    pub fn with_xbootldr(
        root: &Path,
        xbootldr: &str,
        efi_dir: Option<&str>
    ) -> Self {
        let esp = efi_dir.map_or_else(
            || {
                ["/efi", DEFAULT_EFI_DIR]
                    .into_iter()
                    .map(|dir| in_root(root, dir))
                    .find(|dir| dir.join("loader").is_dir())
                    .unwrap_or_else(|| in_root(root, "/efi"))
            },
            |dir| in_root(root, dir)
        );
        Self::new(in_root(root, xbootldr).join("loader/entries"))
            .with_root(root)
            .with_loader_dir(esp.join("loader"))
    }

    /// The same manager for the system under `root` (`entries_dir` is
    /// still a host path, normally inside `root`).
    #[must_use]
    pub fn with_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = root.into();
        self
    }

    /// The same manager, also writing `timeout` to `loader.conf`.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<u32>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Finds the existing `systemd-boot` installation of the running
    /// system.
    pub fn detect() -> Option<Self> {
        Self::detect_in(Path::new("/"), None)
    }

    /// Finds the existing `systemd-boot` installation of the system under
    /// `root`, looking in `efi_dir` (a path inside it) first.
    ///
    /// The ESP is not always mounted at `/boot`. Fedora with a separate `/boot`
    /// partition mounts it at `/boot`, but a layout that keeps the whole ESP
    /// elsewhere mounts it at `/efi`. Probing both means the entries land on
    /// the filesystem the firmware actually reads rather than being
    /// silently written somewhere the bootloader never looks.
    pub fn detect_in(root: &Path, efi_dir: Option<&str>) -> Option<Self> {
        efi_dir
            .into_iter()
            .chain(["/boot", DEFAULT_EFI_DIR, "/efi"])
            .map(|esp| in_root(root, esp).join("loader/entries"))
            .find(|entries| entries.is_dir())
            .map(|entries| Self::new(entries).with_root(root))
    }

    /// Writes an entry per `(version, image)` booting the EFI executable
    /// `image` (a host path: a unified kernel image) rather than a kernel
    /// and initramfs, as GRUB's script reads them ([`grub_script`]).
    ///
    /// # Errors
    ///
    /// Returns an error if an entry cannot be written.
    pub fn install_efi_entries(
        &self,
        images: &[(String, PathBuf)]
    ) -> Result<()> {
        fs::create_dir_all(&self.entries_dir).with_context(|| {
            format!("Failed to create {}", self.entries_dir.display())
        })?;
        for (version, image) in images {
            let content = format!(
                "title ZoiOS_{version}\nsort-key {KERNEL_SORT_KEY}\nversion \
                 {version}\nefi {}\n",
                path_on_its_filesystem_in(&self.root, image).display()
            );
            write_if_changed(
                &self
                    .entries_dir
                    .join(format!("{ENTRY_PREFIX}{version}.conf")),
                &content
            )?;
        }
        Ok(())
    }

    /// Sets `timeout` in `loader.conf` next to the entries directory,
    /// keeping its other settings.
    fn write_timeout(&self) -> Result<()> {
        let Some(timeout) = self.timeout else {
            return Ok(());
        };
        let Some(loader) = self
            .loader_dir
            .as_deref()
            .or_else(|| self.entries_dir.parent())
        else {
            return Ok(());
        };
        let path = loader.join("loader.conf");
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let content = set_config_line(
            &existing,
            "timeout",
            &format!("timeout {timeout}")
        );
        write_if_changed(&path, &content)
    }
}

/// `existing` with the line whose first word is `key` (`key value`,
/// `key=value` or `key: value`) replaced by `line`, or `line` appended when
/// there is none.
#[must_use]
pub fn set_config_line(existing: &str, key: &str, line: &str) -> String {
    let mut out = Vec::new();
    let mut found = false;
    for current in existing.lines() {
        let word = current
            .trim_start()
            .split([' ', '\t', '=', ':'])
            .next()
            .unwrap_or_default();
        if word == key && !found {
            out.push(line.to_string());
            found = true;
        } else {
            out.push(current.to_string());
        }
    }
    if !found {
        out.push(line.to_string());
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

impl BootloaderManager for SystemdBoot {
    fn name(&self) -> &'static str {
        "systemd-boot"
    }

    fn uki_dir(&self) -> Option<PathBuf> {
        // `<partition>/loader/entries` -> `<partition>/EFI/Linux`.
        let partition = self.entries_dir.parent()?.parent()?;
        Some(partition.join(crate::uki::UKI_DIR))
    }

    fn install_entries(&self, entries: &[BootEntry]) -> Result<Vec<String>> {
        fs::create_dir_all(&self.entries_dir).with_context(|| {
            format!(
                "Failed to create {}. Is the ESP mounted?",
                self.entries_dir.display()
            )
        })?;

        let mut installed = Vec::new();

        for entry in entries {
            let label = entry
                .label
                .clone()
                .unwrap_or_else(|| format!("ZoiOS {}", entry.version));
            let title = label.replace(' ', "_");

            // `version` is required by bootctl and is what
            // `systemctl reboot --boot-loader-entry=zoios-<version>.conf`
            // matches against. `options` is trimmed so an empty cmdline does
            // not leave a dangling space, which bootctl rejects.
            let options = entry.cmdline.trim();
            let content = format!(
                "title {title}\nsort-key {KERNEL_SORT_KEY}\nversion {}\nlinux \
                 {}\ninitrd {}\noptions{}\n",
                entry.version,
                path_on_its_filesystem_in(&self.root, &entry.kernel).display(),
                path_on_its_filesystem_in(&self.root, &entry.initrd).display(),
                if options.is_empty() {
                    String::new()
                } else {
                    format!(" {options}")
                },
            );

            let path = self
                .entries_dir
                .join(format!("{ENTRY_PREFIX}{}.conf", entry.version));
            write_if_changed(&path, &content)?;
            installed.push(entry.version.clone());
        }
        self.write_timeout()?;

        Ok(installed)
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        let path = self
            .entries_dir
            .join(format!("{ENTRY_PREFIX}{version}.conf"));
        if path.exists() {
            fs::remove_file(&path).with_context(|| {
                format!("Failed to remove {}", path.display())
            })?;
        }
        Ok(())
    }

    fn install_snapshot_entries(
        &self,
        entries: &[SnapshotBootEntry]
    ) -> Result<()> {
        fs::create_dir_all(&self.entries_dir).with_context(|| {
            format!(
                "Failed to create {}. Is the ESP mounted?",
                self.entries_dir.display()
            )
        })?;
        let mut keep = std::collections::HashSet::new();
        for entry in entries {
            let name = format!("{SNAPSHOT_ENTRY_PREFIX}{}.conf", entry.number);
            let options = entry.cmdline.trim();
            let content = format!(
                "title {}\nsort-key {SNAPSHOT_SORT_KEY}\nversion \
                 snapshot-{}\nlinux {}\ninitrd {}\noptions {options}\n",
                entry.label.replace(' ', "_"),
                entry.number,
                entry.kernel.display(),
                entry.initrd.display()
            );
            write_if_changed(&self.entries_dir.join(&name), &content)?;
            keep.insert(name);
        }
        for file in fs::read_dir(&self.entries_dir)?.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with(SNAPSHOT_ENTRY_PREFIX)
                && file.path().extension().is_some_and(|e| e == "conf")
                && !keep.contains(&name)
            {
                fs::remove_file(file.path()).with_context(|| {
                    format!("Failed to remove {}", file.path().display())
                })?;
            }
        }
        Ok(())
    }
}

/// `path` as the bootloader reading its filesystem sees it: from the root of
/// the filesystem the file is on. With the ESP mounted at `/boot`,
/// `/boot/vmlinuz-x` is `/vmlinuz-x` (systemd-boot, or GRUB with a separate
/// `/boot`); with `/boot` on the root filesystem it stays `/boot/vmlinuz-x`;
/// for a system being installed under `/mnt` with its ESP at `/mnt/boot`, it
/// is `/vmlinuz-x` as well. A path that cannot be examined is kept as is.
#[must_use]
pub fn path_on_its_filesystem(path: &Path) -> PathBuf {
    path_on_its_filesystem_in(Path::new("/"), path)
}

/// [`path_on_its_filesystem`] for a system under `root`: the search for
/// the filesystem's mount point stops at `root`, so a system built in a
/// plain directory (not a mount point) gets paths from its own root, not
/// the host's. A path that cannot be examined becomes its path inside
/// `root`.
#[must_use]
pub fn path_on_its_filesystem_in(root: &Path, path: &Path) -> PathBuf {
    let guest = || {
        path.strip_prefix(root).map_or_else(
            |_| path.to_path_buf(),
            |rest| Path::new("/").join(rest)
        )
    };
    // Boot entries are a Unix (ZoiOS) matter; elsewhere there are no device
    // numbers to find the mount point with.
    #[cfg(not(unix))]
    return guest();
    #[cfg(unix)]
    {
        on_its_filesystem_unix(root, path).unwrap_or_else(guest)
    }
}

/// The Unix half of [`path_on_its_filesystem_in`]; `None` when `path`
/// cannot be examined.
#[cfg(unix)]
fn on_its_filesystem_unix(root: &Path, path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    let Ok(dev) = fs::metadata(path).map(|m| m.dev()) else {
        return None;
    };
    // The highest directory above `path` (and not above `root`) still on
    // the same filesystem is where that filesystem is mounted.
    let mut mount = path;
    while mount != root
        && let Some(parent) = mount.parent()
        && parent.starts_with(root)
    {
        match fs::metadata(parent) {
            Ok(meta) if meta.dev() == dev => mount = parent,
            _ => break
        }
    }
    path.strip_prefix(mount)
        .ok()
        .map(|rest| Path::new("/").join(rest))
}

/// The name of the `/etc/grub.d` script listing Zoi's boot entries.
pub const GRUB_SCRIPT_NAME: &str = "15_zoios";

/// The `/etc/grub.d` script that turns Zoi's boot entries
/// (`/boot/loader/entries/zoios-*.conf`) into GRUB menu entries, newest kernel
/// first, titled with the distribution's name from `/etc/os-release`.
/// `grub-mkconfig` runs it and puts its output into `grub.cfg`.
#[must_use]
pub fn grub_script() -> String {
    let entries = format!("{SYSTEMD_BOOT_ENTRIES}/{ENTRY_PREFIX}*.conf");
    [
        "#!/bin/sh",
        "# Generated by Zoi: a menu entry for each kernel Zoi keeps bootable,",
        "# from its boot entries. GRUB's own 10_linux is disabled, so kernels \
         are",
        "# not listed twice. Changes here are overwritten.",
        "set -e",
        "name=ZoiOS",
        "if [ -r /etc/os-release ]; then",
        "    . /etc/os-release",
        "    name=\"${NAME:-ZoiOS}\"",
        "fi",
        &format!("for entry in $(ls -1 {entries} 2>/dev/null | sort -rV); do"),
        &format!(
            "    case \"$entry\" in */{SNAPSHOT_ENTRY_PREFIX}*) continue;; \
             esac"
        ),
        "    version=$(sed -n 's/^version //p' \"$entry\" | head -n 1)",
        "    kernel=$(sed -n 's/^linux //p' \"$entry\" | head -n 1)",
        "    initrd=$(sed -n 's/^initrd //p' \"$entry\" | head -n 1)",
        "    options=$(sed -n 's/^options //p' \"$entry\" | head -n 1)",
        "    efi=$(sed -n 's/^efi //p' \"$entry\" | head -n 1)",
        "    if [ -n \"$efi\" ]; then",
        "        # A unified kernel image, chainloaded so the firmware \
         verifies",
        "        # it under Secure Boot.",
        "        echo \"menuentry '$name $version' --class gnu-linux --class \
         gnu --class os --class zoios {\"",
        "        echo \"    search --no-floppy --set=root --file $efi\"",
        "        echo \"    chainloader $efi\"",
        "        echo \"}\"",
        "        continue",
        "    fi",
        "    [ -n \"$kernel\" ] || continue",
        "    echo \"menuentry '$name $version' --class gnu-linux --class gnu \
         --class os --class zoios {\"",
        "    echo \"    linux $kernel $options\"",
        "    [ -z \"$initrd\" ] || echo \"    initrd $initrd\"",
        "    echo \"}\"",
        "done",
        "# Snapshots of / (zoi system snapshot), newest first, in a submenu.",
        &format!(
            "snapshots=$(ls -1 \
             {SYSTEMD_BOOT_ENTRIES}/{SNAPSHOT_ENTRY_PREFIX}*.conf 2>/dev/null \
             | sort -rV)"
        ),
        "if [ -n \"$snapshots\" ]; then",
        "    echo \"submenu '$name snapshots' --class zoios {\"",
        "    for entry in $snapshots; do",
        "        title=$(sed -n 's/^title //p' \"$entry\" | head -n 1 | tr \
         '_' ' ')",
        "        kernel=$(sed -n 's/^linux //p' \"$entry\" | head -n 1)",
        "        initrd=$(sed -n 's/^initrd //p' \"$entry\" | head -n 1)",
        "        options=$(sed -n 's/^options //p' \"$entry\" | head -n 1)",
        "        [ -n \"$kernel\" ] || continue",
        "        echo \"    menuentry '$title' --class gnu-linux --class \
         zoios {\"",
        "        echo \"        linux $kernel $options\"",
        "        [ -z \"$initrd\" ] || echo \"        initrd $initrd\"",
        "        echo \"    }\"",
        "    done",
        "    echo \"}\"",
        "fi",
        ""
    ]
    .join("\n")
}

/// Stops GRUB's own `10_linux` from listing the kernels as well (Zoi's
/// script lists them): its executable bit is cleared, which is how
/// `grub-mkconfig` skips a script.
///
/// # Errors
///
/// Returns an error if its permissions cannot be changed.
pub fn disable_grub_linux_script(grub_d_dir: &Path) -> Result<()> {
    // GRUB's scripts are only skipped by their executable bit, which only
    // Unix has.
    #[cfg(not(unix))]
    {
        let _ = grub_d_dir;
        Ok(())
    }
    #[cfg(unix)]
    disable_grub_linux_script_unix(grub_d_dir)
}

/// The Unix body of [`disable_grub_linux_script`].
#[cfg(unix)]
fn disable_grub_linux_script_unix(grub_d_dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let path = grub_d_dir.join("10_linux");
    let Ok(meta) = fs::metadata(&path) else {
        return Ok(());
    };
    let mode = meta.permissions().mode();
    if mode & 0o111 != 0 {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode & !0o111))
            .with_context(|| format!("Failed to chmod {}", path.display()))?;
    }
    Ok(())
}

/// GRUB 2, driven through `grub-mkconfig`.
///
/// GRUB's model is inverted from the other two: rather than per-kernel files it
/// runs a script that enumerates whatever is installed, so a single script is
/// written and the config regenerated. That also means GRUB needs no removal
/// logic: an entry disappears when its kernel does.
pub struct Grub2 {
    /// The root of the system GRUB belongs to (`/` for the running system).
    /// `grub-mkconfig` runs inside it.
    root: PathBuf,
    /// Directory holding `grub.d` scripts, as a host path.
    grub_d_dir: PathBuf,
    /// Path `grub-mkconfig` writes to, inside `root`.
    config_path: PathBuf,
    /// Menu timeout to write as `GRUB_TIMEOUT`, when configured.
    timeout: Option<u32>,
    /// The ESP (a host path), when it is known: unified kernel images go
    /// to its `EFI/Linux`, chainloaded by the menu.
    efi_dir: Option<PathBuf>,
    /// The Secure Boot key, when the boot chain is signed: GRUB's image is
    /// then built with its menu inside it and signed
    /// ([`crate::secure_boot::build_grub`]).
    signing: Option<crate::secure_boot::SigningKey>
}

impl Grub2 {
    /// Creates a manager writing a script into `grub_d_dir` of the running
    /// system.
    ///
    /// Defaults match Fedora and Arch respectively, and are probed by
    /// [`Grub2::detect`] so the common case needs no configuration.
    pub fn new(
        grub_d_dir: impl Into<PathBuf>,
        config_path: impl Into<PathBuf>
    ) -> Self {
        Self {
            root: PathBuf::from("/"),
            grub_d_dir: grub_d_dir.into(),
            config_path: config_path.into(),
            timeout: None,
            efi_dir: None,
            signing: None
        }
    }

    /// The same manager, building and signing GRUB's image with `signing`
    /// (see [`Grub2::signing`]).
    #[must_use]
    pub fn with_signing(
        mut self,
        signing: Option<crate::secure_boot::SigningKey>
    ) -> Self {
        self.signing = signing;
        self
    }

    /// Builds GRUB's signed image(s) on the ESP with a menu of the images
    /// of `versions` (in `dir`, a host path), newest first.
    fn build_signed_images(
        &self,
        versions: &[String],
        dir: &Path
    ) -> Result<()> {
        let (Some(key), Some(esp)) = (&self.signing, &self.efi_dir) else {
            return Ok(());
        };
        let entries = grub_image_entries(&self.root, versions, dir);
        let config = crate::secure_boot::grub_config(
            &entries,
            self.timeout.unwrap_or(3)
        );
        let images = crate::secure_boot::grub_images(esp);
        if images.is_empty() {
            bail!(
                "no GRUB EFI image on {} to build: install GRUB first",
                esp.display()
            );
        }
        crate::secure_boot::build_grub(&self.root, key, &images, &config)?;
        Ok(())
    }

    /// The same manager, with the ESP mounted at `efi_dir` (a host path).
    #[must_use]
    pub fn with_efi_dir(mut self, efi_dir: Option<PathBuf>) -> Self {
        self.efi_dir = efi_dir;
        self
    }

    /// The same manager for the system under `root`.
    #[must_use]
    pub fn with_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = root.into();
        self
    }

    /// The same manager, also setting `GRUB_TIMEOUT`.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<u32>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Finds an existing GRUB installation of the running system.
    pub fn detect() -> Option<Self> {
        Self::detect_in(Path::new("/"))
    }

    /// Finds an existing GRUB installation (a `grub.cfg`) of the system
    /// under `root`.
    pub fn detect_in(root: &Path) -> Option<Self> {
        let config_path = ["/boot/grub2/grub.cfg", "/boot/grub/grub.cfg"]
            .into_iter()
            .find(|p| in_root(root, p).exists())?;
        Some(Self::for_root(root, config_path))
    }

    /// A manager for GRUB in `root` that may not have written its
    /// `grub.cfg` yet: present when GRUB's scripts or `grub-mkconfig` are.
    fn installed_in(root: &Path) -> Option<Self> {
        if let Some(found) = Self::detect_in(root) {
            return Some(found);
        }
        let has_mkconfig = ["usr/bin", "usr/sbin", "bin", "sbin"]
            .iter()
            .any(|dir| root.join(dir).join("grub-mkconfig").is_file());
        if !has_mkconfig && !root.join("etc/grub.d").is_dir() {
            return None;
        }
        let config = if root.join("boot/grub2").is_dir() {
            "/boot/grub2/grub.cfg"
        } else {
            "/boot/grub/grub.cfg"
        };
        Some(Self::for_root(root, config))
    }

    /// The manager for `root` writing `config_path` (inside `root`).
    fn for_root(root: &Path, config_path: &str) -> Self {
        let grub_d_dir = ["etc/grub.d", "etc/default/grub.d"]
            .iter()
            .map(|dir| root.join(dir))
            .find(|dir| dir.is_dir())
            // `/etc/default` is where a distro that split the scripts keeps
            // them; the snippets land in the same directory.
            .unwrap_or_else(|| root.join("etc/default"));
        Self::new(grub_d_dir, config_path).with_root(root)
    }

    /// Writes the enumeration script and regenerates the config.
    ///
    /// `grub-mkconfig` runs inside the system's root. In a root other than
    /// `/` that has no `grub.cfg` yet (GRUB is not installed into it yet),
    /// the run is left to whoever installs GRUB there, which has to run it
    /// after `grub-install` anyway.
    fn regenerate(&self) -> Result<()> {
        let script_path = self.grub_d_dir.join(GRUB_SCRIPT_NAME);
        let script = grub_script();

        fs::create_dir_all(&self.grub_d_dir).with_context(|| {
            format!("Failed to create {}", self.grub_d_dir.display())
        })?;
        write_if_changed(&script_path, &script)?;
        make_executable(&script_path)?;
        disable_grub_linux_script(&self.grub_d_dir)?;

        if let Some(timeout) = self.timeout {
            let defaults = self.root.join("etc/default/grub");
            let existing = fs::read_to_string(&defaults).unwrap_or_default();
            if let Some(parent) = defaults.parent() {
                fs::create_dir_all(parent)?;
            }
            write_if_changed(
                &defaults,
                &set_config_line(
                    &existing,
                    "GRUB_TIMEOUT",
                    &format!("GRUB_TIMEOUT={timeout}")
                )
            )?;
        }

        let live = self.root == Path::new("/");
        let config_host =
            in_root(&self.root, &self.config_path.to_string_lossy());
        if !live && !config_host.exists() {
            println!(
                "GRUB has no {} in {} yet: run grub-mkconfig there after \
                 grub-install.",
                self.config_path.display(),
                self.root.display()
            );
            return Ok(());
        }

        let mut cmd = Command::new("grub-mkconfig");
        cmd.arg("-o").arg(&self.config_path);
        let ok = crate::kernel::run_in_root(&self.root, &mut cmd).context(
            "Failed to run grub-mkconfig. Is the grub2 package installed in \
             this system?"
        )?;
        if !ok {
            bail!("grub-mkconfig exited with a failure status");
        }

        Ok(())
    }

    /// The `systemd-boot` style entries GRUB's script reads.
    fn entries(&self) -> SystemdBoot {
        SystemdBoot::new(in_root(&self.root, SYSTEMD_BOOT_ENTRIES))
            .with_root(&self.root)
    }
}

impl BootloaderManager for Grub2 {
    fn name(&self) -> &'static str {
        "grub2"
    }

    fn uki_dir(&self) -> Option<PathBuf> {
        self.efi_dir
            .as_ref()
            .map(|esp| esp.join(crate::uki::UKI_DIR))
    }

    fn install_uki_entries(&self, versions: &[String]) -> Result<()> {
        // GRUB chainloads the images: the firmware verifies each one, which
        // is what makes GRUB boot a verified chain under Secure Boot.
        let Some(dir) = self.uki_dir() else {
            bail!("GRUB has no EFI system partition to boot images from");
        };
        let images: Vec<(String, PathBuf)> = versions
            .iter()
            .map(|v| (v.clone(), dir.join(crate::uki::uki_name(v))))
            .collect();
        self.entries().install_efi_entries(&images)?;
        self.regenerate()?;
        self.build_signed_images(versions, &dir)
    }

    fn install_entries(&self, entries: &[BootEntry]) -> Result<Vec<String>> {
        // GRUB reads the systemd-boot style files, so they become the
        // interchange format between the two backends. That way a machine can
        // switch bootloader and the kernel list is unchanged.
        let installed = self.entries().install_entries(entries)?;

        self.regenerate()?;

        Ok(installed)
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        self.entries().remove_entry(version)?;
        // The script enumerates from disk, so removing the source file is
        // enough. Regenerating keeps an already-written grub.cfg in sync.
        self.regenerate()
    }

    fn install_snapshot_entries(
        &self,
        entries: &[SnapshotBootEntry]
    ) -> Result<()> {
        // The script lists them in a submenu, after the kernels.
        self.entries().install_snapshot_entries(entries)?;
        self.regenerate()
    }
}

/// Limine (BIOS and UEFI).
///
/// Its configuration is one `limine.conf`, on a FAT filesystem (the only kind
/// Limine reads besides ISO 9660), with a `/Title` block per entry. Zoi
/// rewrites the entries after its marker and keeps everything before it.
pub struct Limine {
    /// The root of the system the entries belong to (`/` for the running
    /// system).
    root: PathBuf,
    /// Path to `limine.conf` (see [`Limine::CONFIG_PATHS`]), as a host path.
    config_path: PathBuf,
    /// Seconds the menu waits. When set it replaces the file's `timeout:`;
    /// when unset the file's own is kept.
    timeout: Option<u32>,
    /// The Secure Boot key, when the boot chain is signed: every path then
    /// carries its file's BLAKE2B hash, and each write enrolls the file's
    /// hash into Limine's executables and signs them
    /// ([`crate::secure_boot::enroll_limine`]).
    signing: Option<crate::secure_boot::SigningKey>
}

impl Limine {
    /// Where Limine finds its config with the boot partition mounted at
    /// `/boot` (or the ESP at `/boot/efi` or `/efi`), in the order it
    /// searches: next to its EFI executable, then `/limine/limine.conf` and
    /// `/limine.conf` on the partition.
    pub const CONFIG_PATHS: &[&str] = &[
        "/boot/EFI/limine/limine.conf",
        "/boot/EFI/BOOT/limine.conf",
        "/boot/limine/limine.conf",
        "/boot/limine.conf",
        "/boot/efi/EFI/limine/limine.conf",
        "/boot/efi/EFI/BOOT/limine.conf",
        "/boot/efi/limine/limine.conf",
        "/efi/EFI/limine/limine.conf",
        "/efi/limine/limine.conf"
    ];

    /// Creates a manager writing `config_path` for the running system.
    pub fn new(config_path: impl Into<PathBuf>, timeout: Option<u32>) -> Self {
        Self {
            root: PathBuf::from("/"),
            config_path: config_path.into(),
            timeout,
            signing: None
        }
    }

    /// The same manager, hashing its paths and enrolling its configuration
    /// with `signing` (see [`Limine::signing`]).
    #[must_use]
    pub fn with_signing(
        mut self,
        signing: Option<crate::secure_boot::SigningKey>
    ) -> Self {
        self.signing = signing;
        self
    }

    /// The `limine.conf` it writes (a host path).
    #[must_use]
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// The root (a host path) of the partition holding `limine.conf`,
    /// which Limine's `boot():` paths start from.
    fn partition_root(&self) -> PathBuf {
        let inside = path_on_its_filesystem_in(&self.root, &self.config_path);
        let depth = inside
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .count();
        self.config_path
            .ancestors()
            .nth(depth)
            .map_or_else(|| self.root.clone(), Path::to_path_buf)
    }

    /// `path` (a host path) as Limine names it: from its partition's root,
    /// followed by `#<BLAKE2B hash>` when the configuration is signed.
    fn limine_path(&self, path: &Path) -> Result<String> {
        let shown = path_on_its_filesystem_in(&self.root, path)
            .display()
            .to_string();
        if self.signing.is_none() {
            return Ok(shown);
        }
        Ok(format!(
            "{shown}#{}",
            crate::secure_boot::blake2b_hex(path)?
        ))
    }

    /// Enrolls the written configuration into Limine's executables and
    /// signs them, when the boot chain is signed.
    fn enroll(&self) -> Result<()> {
        if let Some(key) = &self.signing {
            crate::secure_boot::enroll_limine(
                &self.root,
                key,
                &self.config_path,
                &self.partition_root()
            )?;
        }
        Ok(())
    }

    /// The same manager for the system under `root` (`config_path` is
    /// still a host path, normally inside `root`).
    #[must_use]
    pub fn with_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = root.into();
        self
    }

    /// The same manager with the menu timeout `timeout`.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<u32>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Finds an existing Limine installation of the running system by its
    /// config file.
    pub fn detect() -> Option<Self> {
        Self::detect_in(Path::new("/"), None)
    }

    /// Finds an existing Limine installation of the system under `root`,
    /// looking under `efi_dir` (a path inside it) first.
    pub fn detect_in(root: &Path, efi_dir: Option<&str>) -> Option<Self> {
        let preferred: Vec<String> = efi_dir
            .map(|dir| {
                let dir = dir.trim_end_matches('/');
                [
                    "EFI/limine/limine.conf",
                    "EFI/BOOT/limine.conf",
                    "limine/limine.conf",
                    "limine.conf"
                ]
                .iter()
                .map(|file| format!("{dir}/{file}"))
                .collect()
            })
            .unwrap_or_default();
        preferred
            .iter()
            .map(String::as_str)
            .chain(Self::CONFIG_PATHS.iter().copied())
            .map(|p| in_root(root, p))
            .find(|p| p.is_file())
            .map(|p| Self::new(p, None).with_root(root))
    }

    /// Reads the existing config so hand-written settings survive.
    ///
    /// Limine configs carry settings a user may legitimately have tuned
    /// (`timeout`, `default_entry`, wallpaper, hand-written entries), so
    /// everything before the Zoi marker is preserved verbatim.
    fn preserved_preamble(&self) -> String {
        let Ok(existing) = fs::read_to_string(&self.config_path) else {
            return String::from(
                "# Written by Zoi. Entries are regenerated on every kernel \
                 update.\n"
            );
        };
        split_limine_config(&existing).0
    }

    /// The snapshot block of the existing config, marker included, or an
    /// empty string.
    fn preserved_snapshot_block(&self) -> String {
        fs::read_to_string(&self.config_path)
            .ok()
            .and_then(|existing| split_limine_config(&existing).2)
            .map(|block| format!("\n{SNAPSHOT_MARKER}\n{block}"))
            .unwrap_or_default()
    }

    /// Writes the config with `entries` after the marker.
    fn write_config(&self, entries: &[BootEntry]) -> Result<()> {
        use std::fmt::Write as _;

        let mut config = self.preserved_preamble();
        // Global options must come before the first entry, which a
        // hand-written one may already be: an existing `timeout:` is replaced
        // in place, and a new one goes first.
        if let Some(timeout) = self.timeout {
            let line = format!("timeout: {timeout}");
            if config
                .lines()
                .any(|l| l.trim_start().starts_with("timeout:"))
            {
                config = set_config_line(&config, "timeout", &line);
            } else {
                config = format!("{line}\n{config}");
            }
        }
        if !config.ends_with("\n\n") {
            config.push('\n');
        }
        config.push_str(ZOI_MARKER);
        config.push('\n');

        for entry in entries {
            let label = entry
                .label
                .clone()
                .unwrap_or_else(|| format!("ZoiOS {}", entry.version));
            // `boot():` is the partition holding limine.conf; the kernel is
            // named from the root of the filesystem it is on, which is that
            // partition when /boot is the FAT partition Limine reads.
            let _ = write!(
                config,
                "\n/{label}\n    protocol: linux\n    path: boot():{}\n    \
                 module_path: boot():{}\n",
                self.limine_path(&entry.kernel)?,
                self.limine_path(&entry.initrd)?
            );
            let cmdline = entry.cmdline.trim();
            if cmdline.is_empty() {
                config.push_str("    cmdline: zoi.generation=current\n");
            } else {
                let _ = writeln!(
                    config,
                    "    cmdline: zoi.generation=current {cmdline}"
                );
            }
        }
        config.push_str(&self.preserved_snapshot_block());

        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_if_changed(&self.config_path, &config)?;
        self.enroll()
    }
}

/// Marker delimiting the block Limine entries live in inside `limine.conf`.
const ZOI_MARKER: &str = "# --- Zoi entries (managed) ---";

/// Marker of the block the snapshot entries live in, after the kernels.
const SNAPSHOT_MARKER: &str = "# --- Zoi snapshots (managed) ---";

/// A `limine.conf` split into what comes before Zoi's markers, Zoi's kernel
/// block and Zoi's snapshot block (the blocks without their marker lines;
/// `None` when the marker is absent).
fn split_limine_config(
    content: &str
) -> (String, Option<String>, Option<String>) {
    let mut preamble = String::new();
    let mut kernels: Option<String> = None;
    let mut snapshots: Option<String> = None;
    let mut current = 0u8;
    for line in content.lines() {
        match line.trim() {
            ZOI_MARKER => {
                current = 1;
                kernels.get_or_insert_with(String::new);
                continue;
            }
            SNAPSHOT_MARKER => {
                current = 2;
                snapshots.get_or_insert_with(String::new);
                continue;
            }
            _ => {}
        }
        let part = match current {
            0 => Some(&mut preamble),
            1 => kernels.as_mut(),
            _ => snapshots.as_mut()
        };
        if let Some(part) = part {
            part.push_str(line);
            part.push('\n');
        }
    }
    (preamble, kernels, snapshots)
}

/// The Limine snapshot block for `entries`: a collapsed `ZoiOS snapshots`
/// directory with one sub-entry per snapshot. `hash` gives the suffix of a
/// path (as Limine names it): `#<hash>` when the configuration is signed.
fn limine_snapshot_block(
    entries: &[SnapshotBootEntry],
    hash: impl Fn(&Path) -> Result<String>
) -> Result<String> {
    use std::fmt::Write as _;

    let mut block = String::from("\n/ZoiOS snapshots\n");
    for entry in entries {
        let _ = write!(
            block,
            "//{}\n    protocol: linux\n    path: boot():{}{}\n    \
             module_path: boot():{}{}\n    cmdline: {}\n",
            entry.label,
            entry.kernel.display(),
            hash(&entry.kernel)?,
            entry.initrd.display(),
            hash(&entry.initrd)?,
            entry.cmdline.trim()
        );
    }
    Ok(block)
}

impl BootloaderManager for Limine {
    fn name(&self) -> &'static str {
        "limine"
    }

    fn install_entries(&self, entries: &[BootEntry]) -> Result<Vec<String>> {
        self.write_config(entries)?;
        Ok(entries.iter().map(|e| e.version.clone()).collect())
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        // Read back what is on disk, drop the entry, and rewrite.
        let current = read_limine_entries(&self.config_path);
        let remaining: Vec<BootEntry> = current
            .iter()
            .filter(|e| e.version != version)
            .cloned()
            .collect();

        // Nothing matched, so rewriting would be a no-op. Skipping it keeps
        // mtime stable for a config nobody asked to change.
        if remaining.len() == current.len() {
            return Ok(());
        }

        self.write_config(&remaining)
    }

    fn install_snapshot_entries(
        &self,
        entries: &[SnapshotBootEntry]
    ) -> Result<()> {
        let existing = fs::read_to_string(&self.config_path).ok();
        let (preamble, kernels, snapshots) =
            split_limine_config(existing.as_deref().unwrap_or_default());
        if entries.is_empty() && snapshots.is_none() {
            return Ok(());
        }
        let mut config = if existing.is_some() {
            preamble
        } else {
            self.preserved_preamble()
        };
        if !config.ends_with("\n\n") {
            config.push('\n');
        }
        config.push_str(ZOI_MARKER);
        config.push('\n');
        config.push_str(&kernels.unwrap_or_default());
        if !entries.is_empty() {
            if !config.ends_with("\n\n") {
                config.push('\n');
            }
            config.push_str(SNAPSHOT_MARKER);
            config.push('\n');
            let partition = self.partition_root();
            config.push_str(&limine_snapshot_block(entries, |path| {
                if self.signing.is_none() {
                    return Ok(String::new());
                }
                let host =
                    partition.join(path.strip_prefix("/").unwrap_or(path));
                Ok(format!("#{}", crate::secure_boot::blake2b_hex(&host)?))
            })?);
        }
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_if_changed(&self.config_path, &config)?;
        self.enroll()
    }
}

/// Writes `content` to `path` only when it differs.
///
/// Skipping identical writes matters here: `systemd-boot` entries are read at
/// every boot, and rewriting them unconditionally would change their mtime on
/// every transaction, which `systemd-boot-check-no-failures` and various
/// integrity monitoring tools treat as drift.
fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    if let Ok(existing) = fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    fs::write(path, content)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

/// Sets a file executable.
fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .with_context(|| format!("Failed to stat {}", path.display()))?
            .permissions()
            .mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o755))
            .with_context(|| format!("Failed to chmod {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Parses the Zoi-managed entries back out of a `limine.conf`.
///
/// Used so a removal can rewrite the file without needing the caller to hold
/// the full entry list in memory.
fn read_limine_entries(config_path: &Path) -> Vec<BootEntry> {
    // A missing or unreadable config is not an error here: it means Limine has
    // not been provisioned yet, which is the state before the first install.
    let Ok(content) = fs::read_to_string(config_path) else {
        return Vec::new();
    };
    let Some(managed) = split_limine_config(&content).1 else {
        return Vec::new();
    };

    let mut entries: Vec<BootEntry> = Vec::new();
    for line in managed.lines() {
        let line = line.trim();
        if let Some(title) = line.strip_prefix('/') {
            entries.push(BootEntry {
                version: String::new(),
                kernel: PathBuf::new(),
                initrd: PathBuf::new(),
                cmdline: String::new(),
                label: Some(title.trim().to_string())
            });
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        // A path may end in `#<hash>` (a signed configuration).
        let path = || {
            let path = value.strip_prefix("boot():").unwrap_or(value);
            PathBuf::from(path.split_once('#').map_or(path, |(p, _)| p))
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "path" | "kernel_path" => entry.kernel = path(),
            "module_path" => entry.initrd = path(),
            "cmdline" | "kernel_cmdline" => {
                // Drop the generation selector Zoi injected; it is re-added
                // on write and is not part of the user's own parameters.
                entry.cmdline = value
                    .replace("zoi.generation=current", "")
                    .trim()
                    .to_string();
            }
            _ => {}
        }
    }

    // Recover the version from the kernel filename, which is the only field
    // Limine's schema does not carry.
    for entry in &mut entries {
        let name = entry
            .kernel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        entry.version = KERNEL_PREFIXES
            .iter()
            .find_map(|p| name.strip_prefix(p))
            .unwrap_or(&name)
            .to_string();
    }

    entries
}

/// Filename prefixes identifying a kernel image.
///
/// Kept in sync with the set used by [`crate::kernel`], duplicated here to keep
/// `boot` free of a dependency on the discovery module's internals.
const KERNEL_PREFIXES: &[&str] =
    &["vmlinuz-", "bzImage-", "vmlinux-", "Image-"];

/// The menu entries of GRUB's signed image for the unified kernel images
/// of `versions` in `dir` (a host path) of the system under `root`: newest
/// first, titled with the system's name.
#[must_use]
pub fn grub_image_entries(
    root: &Path,
    versions: &[String],
    dir: &Path
) -> Vec<crate::secure_boot::GrubImageEntry> {
    let name = os_name(root);
    let mut sorted = versions.to_vec();
    sorted.sort_by(|a, b| crate::kernel::compare_kernel_versions(b, a));
    sorted
        .iter()
        .map(|version| crate::secure_boot::GrubImageEntry {
            title: format!("{name} {version}"),
            path: path_on_its_filesystem_in(
                root,
                &dir.join(crate::uki::uki_name(version))
            )
            .display()
            .to_string()
        })
        .collect()
}

/// The name of the system under `root` (`NAME` in its `os-release`), for
/// menu titles.
fn os_name(root: &Path) -> String {
    ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|path| fs::read_to_string(root.join(path)).ok())
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("NAME=")
                    .map(|v| v.trim().trim_matches(['"', '\'']).to_string())
            })
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "ZoiOS".to_string())
}

/// The key the bootloader of the system under `root` signs its own files
/// with (Limine's configuration, GRUB's image): its Secure Boot policy's
/// ([`crate::secure_boot::Policy`]), when it signs.
fn configured_signing(root: &Path) -> Option<crate::secure_boot::SigningKey> {
    let boot = crate::kernel::configured_boot(root);
    crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
        .signing_key()
        .ok()
        .flatten()
        .cloned()
}

/// Detects the bootloader in use, honouring an explicit preference.
///
/// `preferred` is the `bootloader.type` value from `system.lua`. When it names
/// a supported bootloader that manager is returned even if detection would have
/// picked another, because the administrator is explicitly stating what they
/// installed. An unknown value is an error rather than a silent fallback:
/// quietly booting a different bootloader than the one the config names would
/// be very confusing to debug.
///
/// # Errors
///
/// Returns an error if `preferred` names a bootloader `ZoiOS` does not
/// support, or if no supported bootloader can be detected at all.
pub fn detect_bootloader(
    preferred: Option<&str>
) -> Result<Box<dyn BootloaderManager>> {
    let config = preferred.map(|name| crate::config::BootloaderConfig {
        boot_type: name.to_string(),
        ..Default::default()
    });
    detect_bootloader_in(Path::new("/"), config.as_ref())
}

/// [`detect_bootloader`] for the system under `root`, with the whole
/// `bootloader({...})` block: `type` (detected when empty), `efi_dir`
/// (where to look first, and where a new configuration goes) and `timeout`.
///
/// Everything the returned manager reads, writes or runs is inside `root`:
/// building a system into another directory never touches the host's
/// bootloader.
///
/// # Errors
///
/// Returns an error if `type` names a bootloader `ZoiOS` does not support,
/// or if no supported bootloader can be found in `root`.
pub fn detect_bootloader_in(
    root: &Path,
    config: Option<&crate::config::BootloaderConfig>
) -> Result<Box<dyn BootloaderManager>> {
    let name = config.map_or("", |c| c.boot_type.trim());
    let efi_dir = config.and_then(|c| c.efi_dir.as_deref());
    let timeout = config.and_then(|c| c.timeout);
    let xbootldr = config.and_then(|c| c.xbootldr_dir.as_deref());
    // An XBOOTLDR partition is only systemd-boot's: its entries go there.
    if let Some(xbootldr) = xbootldr
        && matches!(name, "" | "systemd-boot" | "systemd_boot" | "bootctl")
    {
        return Ok(Box::new(
            SystemdBoot::with_xbootldr(root, xbootldr, efi_dir)
                .with_timeout(timeout)
        ));
    }

    if !name.is_empty() {
        return match name {
            "systemd-boot" | "systemd_boot" | "bootctl" => Ok(Box::new(
                SystemdBoot::detect_in(root, efi_dir)
                    .unwrap_or_else(|| {
                        SystemdBoot::new(
                            in_root(root, efi_dir.unwrap_or("/boot"))
                                .join("loader/entries")
                        )
                        .with_root(root)
                    })
                    .with_timeout(timeout)
            )),
            "grub2" | "grub" => Grub2::installed_in(root)
                .map(|m| {
                    Box::new(
                        m.with_timeout(timeout)
                            .with_efi_dir(crate::secure_boot::esp_dir(
                                root, efi_dir
                            ))
                            .with_signing(configured_signing(root))
                    ) as Box<dyn BootloaderManager>
                })
                .ok_or_else(|| {
                    anyhow!(
                        "system.lua requests the grub2 bootloader, but no \
                         GRUB installation was found in {}. Is the grub2 \
                         package installed?",
                        root.display()
                    )
                }),
            // No config yet: a `system.lua` that names limine is a clear
            // enough statement of intent to start one.
            "limine" => Ok(Box::new(
                Limine::detect_in(root, efi_dir)
                    .unwrap_or_else(|| {
                        Limine::new(
                            in_root(root, efi_dir.unwrap_or("/boot"))
                                .join("limine/limine.conf"),
                            None
                        )
                        .with_root(root)
                    })
                    .with_timeout(timeout)
                    .with_signing(configured_signing(root))
            )),
            other => bail!(
                "Unsupported bootloader '{other}' in system.lua. Supported: \
                 systemd-boot, grub2, limine."
            )
        };
    }

    // No preference: detect from the filesystem.
    //
    // systemd-boot first because `/boot/loader` existing is a strong signal and
    // systemd-boot is the most likely intent when both are present.
    if let Some(systemd_boot) = SystemdBoot::detect_in(root, efi_dir) {
        return Ok(Box::new(systemd_boot.with_timeout(timeout)));
    }

    if let Some(grub) = Grub2::detect_in(root) {
        return Ok(Box::new(
            grub.with_timeout(timeout)
                .with_efi_dir(crate::secure_boot::esp_dir(root, efi_dir))
                .with_signing(configured_signing(root))
        ));
    }

    if let Some(limine) = Limine::detect_in(root, efi_dir) {
        return Ok(Box::new(
            limine
                .with_timeout(timeout)
                .with_signing(configured_signing(root))
        ));
    }

    bail!(
        "No supported bootloader found in {}. Install systemd-boot, grub2 or \
         limine, or set bootloader.type in system.lua.",
        root.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    fn entry(version: &str) -> BootEntry {
        BootEntry {
            version: version.to_string(),
            kernel: PathBuf::from(format!("/boot/vmlinuz-{version}")),
            initrd: PathBuf::from(format!("/boot/initramfs-{version}.img")),
            cmdline: "quiet rw".to_string(),
            label: None
        }
    }

    #[test]
    fn xbootldr_holds_the_entries_and_the_esp_loader_conf() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("efi/loader")).expect("esp");
        fs::create_dir_all(root.join("boot")).expect("xbootldr");
        fs::write(root.join("boot/vmlinuz-6.12.1"), "k").expect("kernel");
        fs::write(root.join("boot/initramfs-6.12.1.img"), "i").expect("initrd");
        let config = crate::config::BootloaderConfig {
            boot_type: "systemd-boot".to_string(),
            xbootldr_dir: Some("/boot".to_string()),
            timeout: Some(4),
            ..Default::default()
        };
        let manager =
            detect_bootloader_in(root, Some(&config)).expect("systemd-boot");
        assert_eq!(
            manager.uki_dir(),
            Some(root.join("boot/EFI/Linux")),
            "images go beside the kernels, on XBOOTLDR"
        );
        let kernel = KernelImage {
            version: "6.12.1".into(),
            image: root.join("boot/vmlinuz-6.12.1"),
            initrd: Some(root.join("boot/initramfs-6.12.1.img")),
            modules: None
        };
        let entry = BootEntry::from_kernel(&kernel, "rw").expect("entry");
        manager.install_entries(&[entry]).expect("written");
        assert!(root.join("boot/loader/entries/zoios-6.12.1.conf").is_file());
        let loader = fs::read_to_string(root.join("efi/loader/loader.conf"))
            .expect("loader.conf on the ESP");
        assert!(loader.contains("timeout 4"), "{loader}");
        assert!(!root.join("boot/loader/loader.conf").exists());
    }

    #[test]
    fn only_systemd_boot_finds_unified_kernel_images() {
        let esp = SystemdBoot::new("/mnt/boot/loader/entries");
        assert_eq!(esp.uki_dir(), Some(PathBuf::from("/mnt/boot/EFI/Linux")));
        let limine = Limine::new("/boot/limine/limine.conf", None);
        assert_eq!(limine.uki_dir(), None);
    }

    #[test]
    fn systemd_boot_writes_one_file_per_kernel() {
        let dir = temp_dir();
        let mgr = SystemdBoot::new(dir.path().join("entries"));

        let installed = mgr
            .install_entries(&[entry("6.11.1"), entry("6.10.0")])
            .expect("install");

        assert_eq!(installed.len(), 2);
        let written =
            fs::read_to_string(dir.path().join("entries/zoios-6.11.1.conf"))
                .expect("entry file");
        assert!(written.contains("version 6.11.1"));
        assert!(written.contains("linux /boot/vmlinuz-6.11.1"));
        assert!(written.contains("initrd /boot/initramfs-6.11.1.img"));
        assert!(written.contains("quiet rw"));
    }

    #[test]
    fn entry_paths_are_relative_to_their_filesystem() {
        // Not on disk: kept as given.
        assert_eq!(
            path_on_its_filesystem(Path::new("/boot/vmlinuz-6.9")),
            PathBuf::from("/boot/vmlinuz-6.9")
        );
        // /proc is its own filesystem: a file in it is seen from its root.
        if Path::new("/proc/self/status").exists() {
            assert_eq!(
                path_on_its_filesystem(Path::new("/proc/version")),
                PathBuf::from("/version")
            );
        }
    }

    #[test]
    fn systemd_boot_entry_names_are_bootctl_compatible() {
        let dir = temp_dir();
        SystemdBoot::new(dir.path())
            .install_entries(&[entry("6.11.1")])
            .expect("install");

        // `systemctl reboot --boot-loader-entry=` matches on this exact name.
        assert!(dir.path().join("zoios-6.11.1.conf").is_file());
    }

    #[test]
    fn systemd_boot_rewrites_are_skipped_when_unchanged() {
        let dir = temp_dir();
        let mgr = SystemdBoot::new(dir.path());
        let path = dir.path().join("zoios-6.11.1.conf");

        mgr.install_entries(&[entry("6.11.1")]).expect("first");
        let first = fs::metadata(&path)
            .expect("stat")
            .modified()
            .expect("mtime");

        std::thread::sleep(std::time::Duration::from_millis(1100));
        mgr.install_entries(&[entry("6.11.1")]).expect("second");
        let second = fs::metadata(&path)
            .expect("stat")
            .modified()
            .expect("mtime");

        assert_eq!(first, second, "identical content must not be rewritten");
    }

    #[test]
    fn systemd_boot_removal_is_scoped_to_zoi_entries() {
        let dir = temp_dir();
        let foreign = dir.path().join("custom.conf");
        fs::write(&foreign, "foreign\n").expect("write foreign entry");

        let mgr = SystemdBoot::new(dir.path());
        mgr.install_entries(&[entry("6.11.1")]).expect("install");
        mgr.remove_entry("6.11.1").expect("remove");

        assert!(!dir.path().join("zoios-6.11.1.conf").exists());
        assert!(foreign.is_file(), "foreign entries must survive");
    }

    #[test]
    fn systemd_boot_creation_of_missing_entries_dir() {
        let dir = temp_dir();
        let nested = dir.path().join("a/b/entries");
        SystemdBoot::new(&nested)
            .install_entries(&[entry("6.11.1")])
            .expect("install");
        assert!(nested.join("zoios-6.11.1.conf").is_file());
    }

    #[test]
    fn limine_config_round_trips_entries() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, Some(5));

        mgr.install_entries(&[entry("6.11.1"), entry("6.10.0")])
            .expect("install");

        let content = fs::read_to_string(&config).expect("config");
        assert!(content.contains("timeout: 5"));
        assert_eq!(content.matches("protocol: linux").count(), 2);
        assert!(content.contains("\n/ZoiOS 6.11.1\n"), "{content}");
        assert!(content.contains("    path: boot():/boot/vmlinuz-6.11.1\n"));
        assert!(
            content.contains(
                "    module_path: boot():/boot/initramfs-6.11.1.img\n"
            )
        );
        assert!(
            content.contains("    cmdline: zoi.generation=current quiet rw\n")
        );
        // The timeout, a global option, comes before the first entry.
        assert!(content.find("timeout:") < content.find("\n/"));

        let parsed = read_limine_entries(&config);
        assert_eq!(parsed.len(), 2);
        let first = parsed.first().expect("first entry");
        let second = parsed.get(1).expect("second entry");
        assert_eq!(first.version, "6.11.1");
        assert_eq!(second.version, "6.10.0");
        assert_eq!(first.cmdline, "quiet rw");
    }

    #[test]
    fn signed_limine_paths_carry_their_hash() {
        let dir = temp_dir();
        let root = dir.path();
        let boot = root.join("boot");
        fs::create_dir_all(&boot).expect("mkdir");
        fs::write(boot.join("vmlinuz-6.12.1"), "kernel").expect("write");
        fs::write(boot.join("initramfs-6.12.1.img"), "").expect("write");
        let config = boot.join("limine/limine.conf");
        // A BIOS layout: no EFI executable to enroll, the paths are hashed.
        let mgr =
            Limine::new(&config, None)
                .with_root(root)
                .with_signing(Some(crate::secure_boot::SigningKey {
                    key: "/k/db.key".into(),
                    cert: "/k/db.pem".into()
                }));
        let entry = BootEntry {
            version: "6.12.1".to_string(),
            kernel: boot.join("vmlinuz-6.12.1"),
            initrd: boot.join("initramfs-6.12.1.img"),
            cmdline: "rw".to_string(),
            label: None
        };
        mgr.install_entries(&[entry]).expect("install");
        let content = fs::read_to_string(&config).expect("config");
        let empty =
            crate::secure_boot::blake2b_hex(&boot.join("initramfs-6.12.1.img"))
                .expect("hash");
        assert!(
            content.contains(&format!(
                "module_path: boot():/boot/initramfs-6.12.1.img#{empty}\n"
            )),
            "{content}"
        );
        assert!(content.contains("path: boot():/boot/vmlinuz-6.12.1#"));
        // Read back without the hashes, as Zoi wrote the paths.
        let parsed = read_limine_entries(&config);
        let first = parsed.first().expect("entry");
        assert_eq!(first.kernel, Path::new("/boot/vmlinuz-6.12.1"));
        assert_eq!(first.version, "6.12.1");
    }

    #[test]
    fn grub_chainloads_unified_kernel_images() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("etc/grub.d")).expect("mkdir");
        let grub = Grub2::new(root.join("etc/grub.d"), "/boot/grub/grub.cfg")
            .with_root(root)
            .with_efi_dir(Some(root.join("boot/efi")));
        assert_eq!(grub.uki_dir(), Some(root.join("boot/efi/EFI/Linux")));
        grub.install_uki_entries(&["6.12.1".to_string()])
            .expect("entries");
        let entry = fs::read_to_string(
            root.join("boot/loader/entries/zoios-6.12.1.conf")
        )
        .expect("entry");
        assert!(
            entry.contains("efi /boot/efi/EFI/Linux/zoios-6.12.1.efi\n"),
            "{entry}"
        );
        assert!(!entry.contains("linux "), "{entry}");
        let script = grub_script();
        assert!(script.contains("chainloader $efi"), "{script}");
        assert!(script.contains("search --no-floppy --set=root --file $efi"));
        // Without an ESP, GRUB has nowhere to boot images from.
        let bios = Grub2::new(root.join("etc/grub.d"), "/boot/grub/grub.cfg")
            .with_root(root);
        assert!(bios.uki_dir().is_none());
        assert!(bios.install_uki_entries(&["1".to_string()]).is_err());
    }

    #[test]
    fn limine_preserves_hand_written_preamble() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        fs::write(
            &config,
            "timeout: 3\nwallpaper: boot():/bg.png\n\n/Windows\n    protocol: \
             efi\n    path: boot():/EFI/Microsoft/Boot/bootmgfw.efi\n\n# --- \
             Zoi entries (managed) ---\n\n/ZoiOS 6.9.0\n    protocol: \
             linux\n    path: boot():/vmlinuz-6.9.0\n"
        )
        .expect("write limine config");

        let mgr = Limine::new(&config, None);
        mgr.install_entries(&[entry("6.11.1")]).expect("install");

        let content = fs::read_to_string(&config).expect("config");
        assert!(
            content.contains("wallpaper: boot():/bg.png"),
            "user settings must survive: {content}"
        );
        assert!(content.contains("/Windows"), "hand-written entries survive");
        assert!(!content.contains("6.9.0"), "old Zoi entries are replaced");
        // No timeout in system.lua: the file's own is kept.
        assert!(content.contains("timeout: 3"), "{content}");

        // A timeout in system.lua replaces it, in place.
        Limine::new(&config, Some(9))
            .install_entries(&[entry("6.11.1")])
            .expect("install");
        let content = fs::read_to_string(&config).expect("config");
        assert!(content.starts_with("timeout: 9\n"), "{content}");
        assert!(!content.contains("timeout: 3"), "{content}");
        assert!(content.contains("wallpaper: boot():/bg.png"), "{content}");
    }

    #[test]
    fn systemd_boot_writes_the_timeout_to_loader_conf() {
        let dir = temp_dir();
        let loader = dir.path().join("loader");
        fs::create_dir_all(&loader).expect("loader dir");
        fs::write(loader.join("loader.conf"), "default zoios-*\ntimeout 3\n")
            .expect("loader.conf");
        SystemdBoot::new(loader.join("entries"))
            .with_timeout(Some(7))
            .install_entries(&[entry("6.11.1")])
            .expect("install");
        let conf =
            fs::read_to_string(loader.join("loader.conf")).expect("read");
        assert_eq!(conf, "default zoios-*\ntimeout 7\n");
    }

    /// A system under another root gets paths from that root, and nothing
    /// is looked for or written on the host.
    #[test]
    fn bootloaders_are_detected_and_written_inside_the_root() {
        let dir = temp_dir();
        let root = dir.path();
        // No bootloader in the root: not the host's.
        match detect_bootloader_in(root, None) {
            Err(e) => assert!(e.to_string().contains("No supported")),
            Ok(found) => panic!("found {} in an empty root", found.name())
        }

        fs::create_dir_all(root.join("efi/loader/entries")).expect("esp");
        fs::create_dir_all(root.join("boot")).expect("boot");
        fs::write(root.join("boot/vmlinuz-6.11.1"), "k").expect("kernel");
        fs::write(root.join("boot/initramfs-6.11.1.img"), "i").expect("initrd");
        let config = crate::config::BootloaderConfig {
            efi_dir: Some("/efi".to_string()),
            timeout: Some(2),
            ..Default::default()
        };
        let manager =
            detect_bootloader_in(root, Some(&config)).expect("detected");
        assert_eq!(manager.name(), "systemd-boot");
        let kernel = KernelImage {
            version: "6.11.1".into(),
            image: root.join("boot/vmlinuz-6.11.1"),
            initrd: Some(root.join("boot/initramfs-6.11.1.img")),
            modules: None
        };
        manager
            .install_entries(&[
                BootEntry::from_kernel(&kernel, "quiet").expect("entry")
            ])
            .expect("install");
        let written = fs::read_to_string(
            root.join("efi/loader/entries/zoios-6.11.1.conf")
        )
        .expect("entry in the root");
        // Seen from the root, not from the host's `/`.
        assert!(
            written.contains("linux /boot/vmlinuz-6.11.1\n"),
            "{written}"
        );
        let loader = fs::read_to_string(root.join("efi/loader/loader.conf"))
            .expect("loader.conf");
        assert_eq!(loader, "timeout 2\n");
    }

    #[test]
    fn grub_in_another_root_does_not_run_on_the_host() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("etc/grub.d")).expect("grub.d");
        fs::write(root.join("etc/grub.d/10_linux"), "#!/bin/sh\n")
            .expect("10_linux");
        let config = crate::config::BootloaderConfig {
            boot_type: "grub2".to_string(),
            timeout: Some(4),
            ..Default::default()
        };
        let manager = detect_bootloader_in(root, Some(&config)).expect("grub");
        assert_eq!(manager.name(), "grub2");
        // No grub.cfg in the root yet: the script and entries are written
        // there, and grub-mkconfig is not run anywhere.
        manager.install_entries(&[]).expect("install");
        assert!(root.join("etc/grub.d").join(GRUB_SCRIPT_NAME).is_file());
        let defaults = fs::read_to_string(root.join("etc/default/grub"))
            .expect("defaults");
        assert_eq!(defaults, "GRUB_TIMEOUT=4\n");
        assert!(!root.join("boot/grub/grub.cfg").exists());
    }

    #[test]
    fn config_lines_are_replaced_or_added() {
        assert_eq!(
            set_config_line("a 1\ntimeout 3\n", "timeout", "timeout 5"),
            "a 1\ntimeout 5\n"
        );
        assert_eq!(set_config_line("", "timeout", "timeout 5"), "timeout 5\n");
        assert_eq!(
            set_config_line(
                "GRUB_TIMEOUT=5\n",
                "GRUB_TIMEOUT",
                "GRUB_TIMEOUT=1"
            ),
            "GRUB_TIMEOUT=1\n"
        );
    }

    #[test]
    fn limine_removal_rewrites_without_the_entry() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, None);

        mgr.install_entries(&[entry("6.11.1"), entry("6.10.0")])
            .expect("install");
        mgr.remove_entry("6.10.0").expect("remove");

        let parsed = read_limine_entries(&config);
        let first = parsed.first().expect("one entry remains");
        assert_eq!(first.version, "6.11.1");
    }

    #[test]
    fn limine_removal_of_absent_entry_is_a_noop() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, None);
        mgr.install_entries(&[entry("6.11.1")]).expect("install");

        let before = fs::read_to_string(&config).expect("read config");
        mgr.remove_entry("1.0.0").expect("remove");
        assert_eq!(fs::read_to_string(&config).expect("read config"), before);
    }

    /// The script is a program `grub-mkconfig` runs, whose output is the
    /// menu: run with sh against sample entries, it prints them newest first.
    #[test]
    fn grub_script_prints_a_menu_entry_per_kernel() {
        let dir = temp_dir();
        let entries = dir.path().join("entries");
        fs::create_dir_all(&entries).expect("entries dir");
        let script = grub_script()
            .replace(SYSTEMD_BOOT_ENTRIES, &entries.to_string_lossy())
            .replace(
                "/etc/os-release",
                &dir.path().join("os-release").to_string_lossy()
            );
        fs::write(dir.path().join("os-release"), "NAME=\"Parlex Linux\"\n")
            .expect("os-release");
        let mgr = SystemdBoot::new(&entries);
        mgr.install_entries(&[entry("6.9.0"), entry("6.11.1")])
            .expect("entries");
        let out = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .output()
            .expect("sh runs");
        let menu = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{menu}");
        let first = menu.find("Parlex Linux 6.11.1").expect("newest entry");
        let second = menu.find("Parlex Linux 6.9.0").expect("older entry");
        assert!(first < second, "{menu}");
        assert_eq!(menu.matches('{').count(), 2, "{menu}");
        assert_eq!(menu.matches("\n}").count(), 2, "{menu}");
        assert!(
            menu.contains("    linux /boot/vmlinuz-6.11.1 quiet rw\n"),
            "{menu}"
        );
        assert!(
            menu.contains("    initrd /boot/initramfs-6.11.1.img\n"),
            "{menu}"
        );
    }

    #[test]
    fn grubs_own_linux_script_is_disabled() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir();
        let script = dir.path().join("10_linux");
        fs::write(&script, "#!/bin/sh\n").expect("script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
            .expect("chmod");
        disable_grub_linux_script(dir.path()).expect("disable");
        let mode = fs::metadata(&script).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        // Nothing to disable is fine.
        disable_grub_linux_script(&dir.path().join("missing")).expect("no-op");
    }

    /// A snapshot entry for snapshot `number`.
    fn snapshot_entry(number: u32) -> SnapshotBootEntry {
        SnapshotBootEntry {
            number,
            label: format!("Snapshot {number} (2026-01-01 10:00, zoi update)"),
            kernel: PathBuf::from("/vmlinuz-6.11.1"),
            initrd: PathBuf::from("/initramfs-6.11.1.img"),
            cmdline: format!(
                "rootflags=subvol=@snapshots/{number}/snapshot ro"
            )
        }
    }

    #[test]
    fn systemd_boot_snapshot_entries_sort_after_kernels() {
        let dir = temp_dir();
        let mgr = SystemdBoot::new(dir.path());
        mgr.install_entries(&[entry("6.11.1")]).expect("kernels");
        mgr.install_snapshot_entries(&[snapshot_entry(3), snapshot_entry(4)])
            .expect("snapshots");

        let kernel = fs::read_to_string(dir.path().join("zoios-6.11.1.conf"))
            .expect("kernel entry");
        assert!(kernel.contains("\nsort-key zoios\n"), "{kernel}");
        let snapshot =
            fs::read_to_string(dir.path().join("zoios-snapshot-3.conf"))
                .expect("snapshot entry");
        assert!(
            snapshot.contains("\nsort-key zoios-snapshot\n"),
            "{snapshot}"
        );
        assert!(snapshot.contains("version snapshot-3\n"), "{snapshot}");
        assert!(
            snapshot.contains(
                "options rootflags=subvol=@snapshots/3/snapshot ro\n"
            ),
            "{snapshot}"
        );

        // Snapshots no longer kept lose their entries; kernels keep theirs.
        mgr.install_snapshot_entries(&[snapshot_entry(4)])
            .expect("snapshots");
        assert!(!dir.path().join("zoios-snapshot-3.conf").exists());
        assert!(dir.path().join("zoios-snapshot-4.conf").is_file());
        assert!(dir.path().join("zoios-6.11.1.conf").is_file());
    }

    #[test]
    fn limine_keeps_kernel_and_snapshot_blocks_apart() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        fs::write(&config, "timeout: 3\n\n/Windows\n    protocol: efi\n")
            .expect("limine.conf");
        let mgr = Limine::new(&config, None);
        mgr.install_entries(&[entry("6.11.1")]).expect("kernels");
        mgr.install_snapshot_entries(&[snapshot_entry(5)])
            .expect("snapshots");

        let content = fs::read_to_string(&config).expect("config");
        assert!(content.contains("/Windows"), "{content}");
        assert!(content.contains("/ZoiOS 6.11.1"), "{content}");
        assert!(
            content.contains("\n/ZoiOS snapshots\n//Snapshot 5"),
            "{content}"
        );
        assert!(content.find(ZOI_MARKER) < content.find(SNAPSHOT_MARKER));

        // A kernel update keeps the snapshots; the snapshots are not taken
        // for kernels.
        mgr.install_entries(&[entry("6.12.0")]).expect("kernels");
        let content = fs::read_to_string(&config).expect("config");
        assert!(content.contains("//Snapshot 5"), "{content}");
        assert!(content.contains("/ZoiOS 6.12.0"), "{content}");
        assert!(!content.contains("/ZoiOS 6.11.1"), "{content}");
        let kernels = read_limine_entries(&config);
        assert_eq!(kernels.len(), 1, "{kernels:?}");

        // A snapshot update keeps the kernels.
        mgr.install_snapshot_entries(&[]).expect("no snapshots");
        let content = fs::read_to_string(&config).expect("config");
        assert!(!content.contains("Snapshot 5"), "{content}");
        assert!(content.contains("/ZoiOS 6.12.0"), "{content}");
        assert!(content.contains("timeout: 3"), "{content}");
    }

    /// GRUB lists the snapshots in a submenu after the kernels, so a
    /// kernel stays the default entry.
    #[test]
    fn grub_script_lists_snapshots_in_a_submenu_after_the_kernels() {
        let dir = temp_dir();
        let entries = dir.path().join("entries");
        let script = grub_script()
            .replace(SYSTEMD_BOOT_ENTRIES, &entries.to_string_lossy())
            .replace("/etc/os-release", "/nonexistent/os-release");
        let mgr = SystemdBoot::new(&entries);
        mgr.install_entries(&[entry("6.11.1")]).expect("kernels");
        mgr.install_snapshot_entries(&[snapshot_entry(2), snapshot_entry(10)])
            .expect("snapshots");
        let out = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .output()
            .expect("sh runs");
        let menu = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{menu}");
        let kernel = menu.find("menuentry 'ZoiOS 6.11.1'").expect("kernel");
        let submenu = menu.find("submenu 'ZoiOS snapshots'").expect("submenu");
        let newest = menu
            .find("menuentry 'Snapshot 10 (2026-01-01 10:00, zoi update)'")
            .expect("snapshot 10");
        let older = menu.find("menuentry 'Snapshot 2 ").expect("snapshot 2");
        assert!(kernel < submenu && submenu < newest && newest < older);
        assert!(
            menu.contains(
                "        linux /vmlinuz-6.11.1 \
                 rootflags=subvol=@snapshots/10/snapshot ro\n"
            ),
            "{menu}"
        );
        assert_eq!(menu.matches('{').count(), menu.matches('}').count());
    }

    #[test]
    fn detection_rejects_unknown_bootloader_names() {
        // `Box<dyn BootloaderManager>` is not Debug, so match on the Result
        // rather than using expect_err.
        match detect_bootloader(Some("lilo")) {
            Err(e) => assert!(e.to_string().contains("lilo")),
            Ok(_) => panic!("'lilo' must not be accepted as a bootloader")
        }
    }

    #[test]
    fn detection_accepts_systemd_boot_by_preference() {
        let mgr = detect_bootloader(Some("systemd-boot")).expect("detect");
        assert_eq!(mgr.name(), "systemd-boot");
    }

    #[test]
    fn boot_entry_requires_an_initramfs() {
        let kernel = KernelImage {
            version: "6.11.1".into(),
            image: PathBuf::from("/boot/vmlinuz-6.11.1"),
            initrd: None,
            modules: None
        };
        let err = BootEntry::from_kernel(&kernel, "").expect_err("no initrd");
        assert!(err.to_string().contains("initramfs"));
    }

    #[test]
    fn boot_entry_from_kernel_uses_cmdline() {
        let kernel = KernelImage {
            version: "6.11.1".into(),
            image: PathBuf::from("/boot/vmlinuz-6.11.1"),
            initrd: Some(PathBuf::from("/boot/initramfs-6.11.1.img")),
            modules: None
        };
        let entry = BootEntry::from_kernel(&kernel, "quiet").expect("entry");
        assert_eq!(entry.cmdline, "quiet");
        assert_eq!(entry.version, "6.11.1");
    }
}
