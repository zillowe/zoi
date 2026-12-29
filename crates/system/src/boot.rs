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
use crate::menu_check::{ListedEntry, ListedFile, Problem, Stops};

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

    /// Writes or refreshes boot entries, the default one last in `entries`
    /// ([`crate::kernel::all_bootable_kernels`]). The menu has it first, then
    /// the others, newest first.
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

    /// The tries a new entry (or unified kernel image) gets when this
    /// bootloader counts boots (systemd-boot), `None` when it does not.
    fn boot_tries(&self) -> Option<u32> {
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

    /// Writes what the bootloader's configuration takes from elsewhere
    /// (Limine's theme) again, keeping its entries.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be written.
    fn refresh(&self) -> Result<()> {
        Ok(())
    }

    /// Told which kernels got a new image or initramfs (`changed`), before
    /// the menu that starts `default` is written.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be written.
    fn kernels_changed(
        &self,
        _changed: &[String],
        _default: &str
    ) -> Result<()> {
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

    /// Zoi's entries, as this bootloader will read them.
    ///
    /// # Errors
    ///
    /// Returns an error if the menu cannot be read.
    fn listed(&self) -> Result<Vec<ListedEntry>>;

    /// What is wrong with the bootloader's own files for a menu of
    /// `entries` ([`BootloaderManager::listed`]).
    fn menu_problems(&self, _entries: &[ListedEntry]) -> Vec<Problem> {
        Vec::new()
    }
}

/// Prefix of the `systemd-boot` entry files of snapshots.
const SNAPSHOT_ENTRY_PREFIX: &str = "zoios-snapshot-";

/// The id of the submenu with the snapshots in GRUB's menu.
const GRUB_SNAPSHOT_MENU: &str = "zoios-snapshots";

/// `sort-key` of the kernel entries: sorted before the snapshot entries
/// ([`SNAPSHOT_SORT_KEY`]), so a kernel stays the default.
const KERNEL_SORT_KEY: &str = "zoios";

/// `sort-key` of the kernel entries after the default one, when one of them is
/// newer: systemd-boot and [`grub_script`] list the newest first.
const OTHER_KERNEL_SORT_KEY: &str = "zoios-other";

/// The `sort-key` of the kernel `version` in a menu of `versions`, the default
/// one last.
fn kernel_sort_key(version: &str, versions: &[&str]) -> &'static str {
    match versions.last() {
        Some(default)
            if *default != version && has_newer_than_default(versions) =>
        {
            OTHER_KERNEL_SORT_KEY
        }
        _ => KERNEL_SORT_KEY
    }
}

/// Whether one of the kernels `versions` is newer than the default one, the
/// last: it is kept from before a downgrade.
pub(crate) fn has_newer_than_default(versions: &[&str]) -> bool {
    versions.last().is_some_and(|default| {
        versions.iter().any(|version| {
            crate::kernel::compare_kernel_versions(version, default)
                == std::cmp::Ordering::Greater
        })
    })
}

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
    loader_dir: Option<PathBuf>,
    /// Boot counting: a new or changed kernel entry is named
    /// `zoios-<version>+<tries>.conf` (see [`counted_name`]), `None` when
    /// it is off (GRUB's entries, which GRUB does not count).
    tries: Option<u32>,
    /// Hide the menu (`timeout menu-hidden` in `loader.conf`).
    menu_hidden: bool,
    /// Whether this manager owns `loader.conf` (systemd-boot's, not the
    /// entries GRUB reads): `auto-firmware` and the menu's settings are
    /// written then. A timeout given is always written.
    owns_loader_conf: bool,
    /// Write the kernels' paths inside the system (`/boot/vmlinuz-x`)
    /// rather than from the root of their filesystem: for the entries GRUB's
    /// script reads, which finds each file's filesystem itself.
    system_paths: bool
}

impl SystemdBoot {
    /// Creates a manager writing into `entries_dir` (e.g.
    /// `/boot/loader/entries`) for the running system.
    pub fn new(entries_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: PathBuf::from("/"),
            entries_dir: entries_dir.into(),
            timeout: None,
            loader_dir: None,
            tries: None,
            menu_hidden: false,
            owns_loader_conf: false,
            system_paths: false
        }
    }

    /// The entries GRUB's script ([`grub_script`]) reads, in the system
    /// under `root`: `/boot/loader/entries`, with paths inside the system.
    #[must_use]
    pub fn for_grub(root: &Path) -> Self {
        let mut entries =
            Self::new(in_root(root, SYSTEMD_BOOT_ENTRIES)).with_root(root);
        entries.system_paths = true;
        entries
    }

    /// `path` (a host path) as this manager's entries name it.
    fn entry_path(&self, path: &Path) -> PathBuf {
        if self.system_paths {
            crate::uki::guest_path(&self.root, path)
        } else {
            path_on_its_filesystem_in(&self.root, path)
        }
    }

    /// The same manager, as systemd-boot's own: it keeps `loader.conf`'s
    /// settings (see [`loader_conf`]) and counts boots of new entries with
    /// `config`'s tries.
    #[must_use]
    pub fn as_loader(
        mut self,
        config: Option<&crate::config::BootloaderConfig>
    ) -> Self {
        self.owns_loader_conf = true;
        self.tries = config.map_or(
            Some(crate::config::DEFAULT_BOOT_TRIES),
            crate::config::BootloaderConfig::boot_tries
        );
        self.menu_hidden =
            config.is_some_and(crate::config::BootloaderConfig::menu_hidden);
        self.timeout = config.and_then(|c| c.timeout);
        self
    }

    /// The same manager, counting boots of new entries with `tries` tries
    /// (`None`: no boot counting).
    #[must_use]
    pub fn with_tries(mut self, tries: Option<u32>) -> Self {
        self.tries = tries;
        self
    }

    /// The same manager, hiding the menu when `hidden`.
    #[must_use]
    pub fn with_menu_hidden(mut self, hidden: bool) -> Self {
        self.menu_hidden = hidden;
        self
    }

    /// The entries in the entries directory, with the files they name on
    /// one of `partitions` (host paths of their roots), the first that has
    /// it.
    fn listed_on(&self, partitions: &[PathBuf]) -> Result<Vec<ListedEntry>> {
        let dir = match fs::read_dir(&self.entries_dir) {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to read {}", self.entries_dir.display())
                });
            }
        };
        let locate = |named: &str| {
            let named = named.trim().trim_start_matches('/');
            let mut paths = partitions.iter().map(|root| root.join(named));
            let first = paths.next().unwrap_or_else(|| named.into());
            if first.is_file() {
                return first;
            }
            paths.find(|path| path.is_file()).unwrap_or(first)
        };
        let mut entries = Vec::new();
        for file in dir {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            let Some(version) = name
                .strip_suffix(".conf")
                .and_then(|stem| {
                    strip_boot_counter(stem).strip_prefix(ENTRY_PREFIX)
                })
                .map(str::to_string)
            else {
                continue;
            };
            let text = fs::read_to_string(file.path()).with_context(|| {
                format!("Failed to read {}", file.path().display())
            })?;
            let values = |key: &str| {
                text.lines()
                    .filter_map(|line| line.split_once(' '))
                    .filter(|(name, _)| *name == key)
                    .map(|(_, value)| value.to_string())
                    .collect::<Vec<String>>()
            };
            let files = ["linux", "initrd", "efi"]
                .into_iter()
                .flat_map(values)
                .map(|named| ListedFile {
                    path: locate(&named),
                    hash: None
                })
                .collect();
            entries.push(ListedEntry {
                title: values("title").pop().unwrap_or_else(|| name.clone()),
                version,
                snapshot: name.starts_with(SNAPSHOT_ENTRY_PREFIX),
                files
            });
        }
        entries.sort_by(|a, b| a.version.cmp(&b.version));
        Ok(entries)
    }

    /// Writes `content` as the entry `stem` (`zoios-<version>`): an entry
    /// file of `stem` with that content already (whatever its boot counter
    /// says now) is kept as it is; otherwise the old ones are replaced by
    /// a new file, with a fresh boot counter when boot counting is on.
    fn write_entry(&self, stem: &str, content: &str) -> Result<()> {
        let existing = entry_files(&self.entries_dir, stem);
        let same = existing.iter().find(|path| {
            fs::read_to_string(path).is_ok_and(|current| current == content)
        });
        if let Some(keep) = same {
            for other in existing.iter().filter(|p| p != &keep) {
                remove_file(other)?;
            }
            return Ok(());
        }
        // The old one only goes once the new one is there.
        let path = self
            .entries_dir
            .join(counted_name(stem, self.tries, "conf"));
        write_if_changed(&path, content)?;
        for old in existing.iter().filter(|old| **old != path) {
            remove_file(old)?;
        }
        Ok(())
    }

    /// Removes Zoi's kernel entries (not the snapshots') of versions not in
    /// `keep`.
    fn prune_kernel_entries(&self, keep: &[String]) -> Result<()> {
        let Ok(dir) = fs::read_dir(&self.entries_dir) else {
            return Ok(());
        };
        for file in dir.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".conf") else {
                continue;
            };
            if name.starts_with(SNAPSHOT_ENTRY_PREFIX) {
                continue;
            }
            let Some(version) =
                strip_boot_counter(stem).strip_prefix(ENTRY_PREFIX)
            else {
                continue;
            };
            if !keep.iter().any(|k| k == version) {
                remove_file(&file.path())?;
            }
        }
        Ok(())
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
        let all: Vec<&str> = images.iter().map(|(v, _)| v.as_str()).collect();
        for (version, image) in images {
            let content = format!(
                "title {} {version}\nsort-key {}\nversion {version}\nefi {}\n",
                os_name(&self.root),
                kernel_sort_key(version, &all),
                path_on_its_filesystem_in(&self.root, image).display()
            );
            self.write_entry(&format!("{ENTRY_PREFIX}{version}"), &content)?;
        }
        let versions: Vec<String> =
            images.iter().map(|(v, _)| v.clone()).collect();
        self.prune_kernel_entries(&versions)
    }

    /// Sets Zoi's settings in `loader.conf` (next to the entries
    /// directory, or in the ESP's `loader` directory), keeping the others:
    /// `timeout` (`menu-hidden` when the menu is hidden) and
    /// `auto-firmware yes`, the menu's entry rebooting into the firmware's
    /// setup.
    fn write_loader_conf(&self) -> Result<()> {
        if !self.owns_loader_conf && self.timeout.is_none() {
            return Ok(());
        }
        let Some(loader) = self
            .loader_dir
            .as_deref()
            .or_else(|| self.entries_dir.parent())
        else {
            return Ok(());
        };
        let path = loader.join("loader.conf");
        let existing = read_existing(&path)?.unwrap_or_default();
        let content = loader_conf(&existing, self.timeout, self.menu_hidden);
        write_if_changed(&path, &content)
    }
}

/// The `default` line of `loader.conf`: the kernels' entries, whose names go
/// on with a version, and no snapshot's.
pub const LOADER_DEFAULT: &str = "default zoios-[0-9]*";

/// The `default` line written before [`LOADER_DEFAULT`]. Snapshots' entries
/// match it: with no tries left on any kernel, one of them was started.
const OLD_LOADER_DEFAULT: &str = "default zoios-*";

/// `loader.conf` (`existing`) with Zoi's settings: `timeout` (when given,
/// `menu-hidden` when `hidden`, systemd-boot then showing the menu only on
/// a key press) and `auto-firmware yes`, the entry rebooting into the
/// firmware's setup (systemd-boot's default, written so it stays). A
/// `default` line of an earlier version becomes [`LOADER_DEFAULT`].
#[must_use]
pub fn loader_conf(
    existing: &str,
    timeout: Option<u32>,
    hidden: bool
) -> String {
    let mut content = existing.to_string();
    if existing.lines().any(|l| l.trim() == OLD_LOADER_DEFAULT) {
        content = set_config_line(&content, "default", LOADER_DEFAULT);
    }
    if hidden {
        content = set_config_line(&content, "timeout", "timeout menu-hidden");
    } else if let Some(timeout) = timeout {
        content =
            set_config_line(&content, "timeout", &format!("timeout {timeout}"));
    } else if content
        .lines()
        .any(|l| l.split_whitespace().eq(["timeout", "menu-hidden"]))
    {
        // No longer hidden: the menu shows again, for systemd-boot's
        // default time.
        content = set_config_line(&content, "timeout", "timeout 3");
    }
    set_config_line(&content, "auto-firmware", "auto-firmware yes")
}

/// `name` (a file name without its extension) without its boot counter:
/// `zoios-6.12.1+2-1` and `zoios-6.12.1+3` are `zoios-6.12.1` (the Boot
/// Loader Specification's `+<left>[-<done>]` suffix).
#[must_use]
pub fn strip_boot_counter(name: &str) -> &str {
    let Some((stem, counter)) = name.rsplit_once('+') else {
        return name;
    };
    let digits = |part: &str| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
    };
    let valid = match counter.split_once('-') {
        Some((left, done)) => digits(left) && digits(done),
        None => digits(counter)
    };
    if valid { stem } else { name }
}

/// The file name of `stem` with the extension `extension`, with a boot
/// counter of `tries` tries when boot counting is on
/// (`zoios-6.12.1+3.conf`).
#[must_use]
pub fn counted_name(stem: &str, tries: Option<u32>, extension: &str) -> String {
    match tries {
        Some(tries) => format!("{stem}+{tries}.{extension}"),
        None => format!("{stem}.{extension}")
    }
}

/// The files in `dir` named `stem` with any boot counter and the
/// extension `.conf`, sorted.
fn entry_files(dir: &Path, stem: &str) -> Vec<PathBuf> {
    counted_files(dir, stem, "conf")
}

/// The files in `dir` named `stem` with any boot counter and the
/// extension `extension` (`zoios-6.12.1+2-1.efi`), sorted.
pub(crate) fn counted_files(
    dir: &Path,
    stem: &str,
    extension: &str
) -> Vec<PathBuf> {
    let suffix = format!(".{extension}");
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read
        .flatten()
        .filter(|file| {
            file.file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(suffix.as_str()))
                .is_some_and(|name| strip_boot_counter(name) == stem)
        })
        .map(|file| file.path())
        .collect();
    files.sort();
    files
}

/// Removes the file `path`.
fn remove_file(path: &Path) -> Result<()> {
    fs::remove_file(path)
        .with_context(|| format!("Failed to remove {}", path.display()))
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
        let all: Vec<&str> =
            entries.iter().map(|e| e.version.as_str()).collect();

        for entry in entries {
            // The system's name and the kernel's version, as written
            // (systemd-boot shows a title's spaces).
            let title = entry.label.clone().unwrap_or_else(|| {
                format!("{} {}", os_name(&self.root), entry.version)
            });

            // `version` is required by bootctl and is what
            // `systemctl reboot --boot-loader-entry=zoios-<version>.conf`
            // matches against. `options` is trimmed so an empty cmdline does
            // not leave a dangling space, which bootctl rejects.
            let options = entry.cmdline.trim();
            let content = format!(
                "title {title}\nsort-key {}\nversion {}\nlinux {}\ninitrd \
                 {}\noptions{}\n",
                kernel_sort_key(&entry.version, &all),
                entry.version,
                self.entry_path(&entry.kernel).display(),
                self.entry_path(&entry.initrd).display(),
                if options.is_empty() {
                    String::new()
                } else {
                    format!(" {options}")
                },
            );

            self.write_entry(
                &format!("{ENTRY_PREFIX}{}", entry.version),
                &content
            )?;
            installed.push(entry.version.clone());
        }
        // The entries of kernels no longer there go.
        self.prune_kernel_entries(&installed)?;
        self.write_loader_conf()?;

        Ok(installed)
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        for path in
            entry_files(&self.entries_dir, &format!("{ENTRY_PREFIX}{version}"))
        {
            remove_file(&path)?;
        }
        Ok(())
    }

    fn install_uki_entries(&self, _versions: &[String]) -> Result<()> {
        // systemd-boot finds the images itself. No kernel keeps an entry
        // beside them: those of kernels without an image would list files
        // that may be gone.
        self.prune_kernel_entries(&[])
    }

    fn boot_tries(&self) -> Option<u32> {
        self.tries
    }

    fn listed(&self) -> Result<Vec<ListedEntry>> {
        let Some(partition) = self.entries_dir.parent().and_then(Path::parent)
        else {
            return Ok(Vec::new());
        };
        let mut partitions = vec![partition.to_path_buf()];
        // In a plain directory `/boot` is no partition: the entries name the
        // files from its root.
        if self.root != Path::new("/") {
            partitions.push(self.root.clone());
        }
        let mut entries = self.listed_on(&partitions)?;
        // The unified kernel images it finds by itself.
        let images = partition.join(crate::uki::UKI_DIR);
        for version in crate::uki::image_versions(&images) {
            let stem = format!("{}{version}", crate::uki::UKI_PREFIX);
            for path in counted_files(&images, &stem, "efi") {
                entries.push(ListedEntry {
                    title: format!("{} {version}", os_name(&self.root)),
                    version: version.clone(),
                    snapshot: false,
                    files: vec![ListedFile { path, hash: None }]
                });
            }
        }
        Ok(entries)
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
                entry.label,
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
        self.write_loader_conf()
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
    {
        guest()
    }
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

/// Where Zoi records the GRUB environment file holding the boot state
/// (see [`install_grub_boot_state`]), as shell variables: `ZOI_GRUBENV`
/// (the file) and `ZOI_GRUB_EDITENV` (the tool writing it).
pub const GRUB_BOOT_STATE: &str = "/etc/zoi/grub-boot-state";

/// The unit marking a boot successful in GRUB's boot state.
pub const GRUB_BOOT_SUCCESS_UNIT: &str = "zoi-grub-boot-success.service";

/// The text of [`GRUB_SCRIPT_NAME`]; `@ENTRIES@`, `@SNAPSHOTS@`,
/// `@SNAPSHOT_PREFIX@` and `@STATE@` are filled in by [`grub_script`].
const GRUB_SCRIPT: &str = r#"#!/bin/sh
# Generated by Zoi: a menu entry for each kernel Zoi keeps bootable, from
# its boot entries. GRUB's own 10_linux is disabled, so kernels are not
# listed twice. Changes here are overwritten.
#
# Like 10_linux, each entry finds its kernel's filesystem itself (search
# --fs-uuid, with the partition table, RAID, LVM and filesystem modules)
# and names the kernel as GRUB sees it there: on btrfs, inside the root
# subvolume (/@/boot/vmlinuz-...). The kernel entries get
# GRUB_CMDLINE_LINUX and GRUB_CMDLINE_LINUX_DEFAULT from /etc/default/grub
# (and /etc/default/grub.d/*.cfg), the snapshots' only GRUB_CMDLINE_LINUX.
set -e
name=ZoiOS
if [ -r /etc/os-release ]; then
    name=$(. /etc/os-release && echo "${NAME:-ZoiOS}")
fi

# grub-mkconfig's helpers, as 10_linux uses them; without them (run by
# hand) the paths are written as the entries have them.
zoi_lib=
if [ -n "${pkgdatadir:-}" ] && [ -r "${pkgdatadir}/grub-mkconfig_lib" ]; then
    . "${pkgdatadir}/grub-mkconfig_lib"
    zoi_lib=1
fi

# The file an entry names, on this system: entries name it from the root of
# its filesystem (/vmlinuz-x when /boot is a filesystem of its own) or of
# the system (/boot/vmlinuz-x).
zoi_file() {
    for f in "/boot$1" "$1"; do
        if [ -f "$f" ]; then
            echo "$f"
            return 0
        fi
    done
    return 1
}

# Prints, indented by $2, what GRUB needs to read the file the entry names
# $1 into its variable $3 (root unless given), and sets zoi_path to that
# file as GRUB names it there.
zoi_access() {
    zoi_path="$1"
    zoi_located=
    [ -n "$zoi_lib" ] || return 0
    zoi_found=$(zoi_file "$1") || return 0
    zoi_dev=$("${grub_probe}" --target=device "$zoi_found" 2>/dev/null) || return 0
    [ -n "$zoi_dev" ] || return 0
    # Only Fedora's helpers can set another variable than root themselves.
    prepare_grub_to_access_device $zoi_dev | sed -e "s/--set=root /--set=${3:-root} /" -e "s/^set root=/set ${3:-root}=/" -e "s/^/$2/"
    zoi_path=$(make_system_path_relative_to_its_root "$zoi_found")
    zoi_located=1
}

# Sets zoi_path to the file the entry names $1 as GRUB names it on its
# filesystem (found by the last zoi_access).
zoi_relative() {
    zoi_path="$1"
    [ -n "$zoi_lib" ] || return 0
    zoi_found=$(zoi_file "$1") || return 0
    zoi_path=$(make_system_path_relative_to_its_root "$zoi_found")
}

# Its arguments that are not empty, separated by single spaces.
zoi_join() {
    zoi_out=
    for word in "$@"; do
        [ -z "$word" ] || zoi_out="${zoi_out:+$zoi_out }$word"
    done
    echo "$zoi_out"
}

# Prints the lines loading the kernel ($1), its initramfs ($2) and command
# line ($3), indented by $4.
zoi_linux() {
    echo "$4load_video"
    if [ -n "${GRUB_GFXPAYLOAD_LINUX:-}" ]; then
        echo "$4set gfxpayload=${GRUB_GFXPAYLOAD_LINUX}"
    fi
    echo "$4insmod gzio"
    zoi_access "$1" "$4"
    zoi_kernel=$zoi_path
    echo "$4linux ${zoi_kernel}${3:+ $3}"
    if [ -n "$2" ]; then
        zoi_relative "$2"
        echo "$4initrd $zoi_path"
    fi
}
@STATE@
# Newest first, after the default one when that is older.
zoi_default=
zoi_others=
for entry in $(ls -1 @ENTRIES@ 2>/dev/null | sort -rV); do
    case "$entry" in */@SNAPSHOT_PREFIX@*) continue;; esac
    if grep -q '^sort-key @OTHER_KEY@$' "$entry"; then
        zoi_others="$zoi_others $entry"
    else
        zoi_default="$zoi_default $entry"
    fi
done
for entry in $zoi_default $zoi_others; do
    version=$(sed -n 's/^version //p' "$entry" | head -n 1)
    kernel=$(sed -n 's/^linux //p' "$entry" | head -n 1)
    initrd=$(sed -n 's/^initrd //p' "$entry" | head -n 1)
    options=$(sed -n 's/^options //p' "$entry" | head -n 1)
    efi=$(sed -n 's/^efi //p' "$entry" | head -n 1)
    if [ -n "$efi" ]; then
        # A unified kernel image, chainloaded so the firmware verifies
        # it under Secure Boot.
        echo "menuentry '$name $version' --class gnu-linux --class gnu --class os --class zoios \$menuentry_id_option '@ENTRY_PREFIX@$version' {"
        echo "    search --no-floppy --set=root --file $efi"
        echo "    chainloader $efi"
        echo "}"
        continue
    fi
    [ -n "$kernel" ] || continue
    echo "menuentry '$name $version' --class gnu-linux --class gnu --class os --class zoios \$menuentry_id_option '@ENTRY_PREFIX@$version' {"
    zoi_linux "$kernel" "$initrd" "$(zoi_join "$options" "${GRUB_CMDLINE_LINUX:-}" "${GRUB_CMDLINE_LINUX_DEFAULT:-}")" "    "
    echo "}"
done
# Snapshots of / (zoi system snapshot), newest first, in a submenu.
snapshots=$(ls -1 @SNAPSHOTS@ 2>/dev/null | sort -rV)
if [ -n "$snapshots" ]; then
    echo "submenu '$name snapshots' --class zoios \$menuentry_id_option '@SNAPSHOT_MENU@' {"
    for entry in $snapshots; do
        title=$(sed -n 's/^title //p' "$entry" | head -n 1 | tr '_' ' ')
        id=$(basename "$entry" .conf)
        kernel=$(sed -n 's/^linux //p' "$entry" | head -n 1)
        initrd=$(sed -n 's/^initrd //p' "$entry" | head -n 1)
        options=$(sed -n 's/^options //p' "$entry" | head -n 1)
        [ -n "$kernel" ] || continue
        echo "    menuentry '$title' --class gnu-linux --class zoios \$menuentry_id_option '$id' {"
        zoi_linux "$kernel" "$initrd" "$(zoi_join "$options" "${GRUB_CMDLINE_LINUX:-}")" "        "
        echo "    }"
    done
    echo "}"
fi
"#;

/// The part of [`GRUB_SCRIPT`] tracking whether boots succeed, as Fedora's
/// `menu_auto_hide` does: GRUB reads `boot_success` from the environment
/// file [`GRUB_BOOT_STATE`] names and sets it to 0 for the boot it starts;
/// [`GRUB_BOOT_SUCCESS_UNIT`] sets it to 1 once the system is up. With
/// `menu_auto_hide=1` in that file the menu is hidden (Esc, F4 or Shift
/// show it) while the previous boot succeeded, and shown with its timeout
/// after one that did not. When GRUB cannot write the file, a failed boot
/// cannot be told apart, so the menu shows.
///
/// The same file holds the one-shot entry: `next_entry` there is booted
/// once and cleared, as `00_header` does with GRUB's own `grubenv`, which
/// GRUB cannot clear on btrfs, LVM or RAID (so `grub-reboot` would boot that
/// entry forever there). Set it with `zoi system boot once <version>`, or
/// `grub-editenv "$ZOI_GRUBENV" set next_entry=<id>`. With
/// `GRUB_DEFAULT=saved`, its `saved_entry` (when set) is the default.
const GRUB_STATE_SCRIPT: &str = r#"
# Boot success tracking (Zoi: grub-boot-state).
ZOI_GRUBENV=
if [ -r @STATE_FILE@ ]; then
    . @STATE_FILE@
fi
if [ -n "$ZOI_GRUBENV" ] && [ -f "$ZOI_GRUBENV" ]; then
    zoi_access "$ZOI_GRUBENV" "" zoi_env_device
    if [ -n "$zoi_located" ]; then
        echo "set zoi_grubenv=\"(\${zoi_env_device})$zoi_path\""
    else
        echo "set zoi_grubenv=\"$zoi_path\""
    fi
    cat <<'GRUB'
if [ -f "${zoi_grubenv}" ]; then
  load_env -f "${zoi_grubenv}" boot_success boot_indeterminate menu_auto_hide
fi
if [ "${boot_success}" = "1" -o "${boot_indeterminate}" = "1" ]; then
  set zoi_last_boot_ok=1
else
  set zoi_last_boot_ok=0
fi
if [ "${boot_success}" = "1" ]; then
  set boot_indeterminate=0
elif [ "${boot_indeterminate}" = "1" ]; then
  set boot_indeterminate=2
fi
set boot_success=0
if save_env -f "${zoi_grubenv}" boot_success boot_indeterminate; then
  true
else
  set zoi_last_boot_ok=0
fi
if [ x$feature_timeout_style = xy -a "${menu_auto_hide}" = "1" ]; then
  if [ "${zoi_last_boot_ok}" = "1" ]; then
    set timeout_style=hidden
    set timeout=1
  else
    set timeout_style=menu
    if [ "${timeout}" = "0" ]; then
      set timeout=5
    fi
  fi
fi
set next_entry=
if [ -f "${zoi_grubenv}" ]; then
  load_env -f "${zoi_grubenv}" next_entry
fi
if [ "${next_entry}" ]; then
  set default="${next_entry}"
  set next_entry=
  save_env -f "${zoi_grubenv}" next_entry
  set boot_once=true
  set timeout_style=hidden
  set timeout=0
fi
GRUB
    if [ "x${GRUB_DEFAULT:-}" = xsaved ]; then
        cat <<'GRUB'
if [ -z "${boot_once}" -a -f "${zoi_grubenv}" ]; then
  load_env -f "${zoi_grubenv}" saved_entry
  if [ "${saved_entry}" ]; then
    set default="${saved_entry}"
  fi
fi
GRUB
    fi
fi
"#;

/// The `/etc/grub.d` script that turns Zoi's boot entries
/// (`/boot/loader/entries/zoios-*.conf`) into GRUB menu entries, the default
/// kernel first, titled with the distribution's name from `/etc/os-release`.
/// `grub-mkconfig` runs it and puts its output into `grub.cfg`, after
/// `00_header` (which loads `/etc/default/grub`'s theme, fonts, video modes
/// and timeout), so the boot state it reads ([`GRUB_STATE_SCRIPT`]) decides
/// last whether the menu shows.
#[must_use]
pub fn grub_script() -> String {
    GRUB_SCRIPT
        .replace(
            "@STATE@",
            &GRUB_STATE_SCRIPT.replace("@STATE_FILE@", GRUB_BOOT_STATE)
        )
        .replace(
            "@ENTRIES@",
            &format!("{SYSTEMD_BOOT_ENTRIES}/{ENTRY_PREFIX}*.conf")
        )
        .replace(
            "@SNAPSHOTS@",
            &format!("{SYSTEMD_BOOT_ENTRIES}/{SNAPSHOT_ENTRY_PREFIX}*.conf")
        )
        .replace("@SNAPSHOT_PREFIX@", SNAPSHOT_ENTRY_PREFIX)
        .replace("@OTHER_KEY@", OTHER_KERNEL_SORT_KEY)
        .replace("@SNAPSHOT_MENU@", GRUB_SNAPSHOT_MENU)
        .replace("@ENTRY_PREFIX@", ENTRY_PREFIX)
}

/// Whether GRUB can write a file in `dir` (a host path) at boot: its
/// `save_env` writes the file's blocks in place, which works on ext2/3/4,
/// FAT and XFS, but not on btrfs (checksummed, maybe compressed), nor
/// through LUKS, LVM or software RAID. Asked of `findmnt`; when that cannot
/// tell, GRUB is assumed able to.
fn grub_can_write(dir: &Path) -> bool {
    let Ok(out) = Command::new("findmnt")
        .args(["-nvo", "FSTYPE,SOURCE", "--target"])
        .arg(dir)
        .output()
    else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split_whitespace();
    let fstype = fields.next().unwrap_or_default();
    let source = fields.next().unwrap_or_default();
    grub_writable_filesystem(fstype, source)
}

/// Whether GRUB writes files on a filesystem of type `fstype` from the
/// device `source` (see [`grub_can_write`]).
#[must_use]
pub fn grub_writable_filesystem(fstype: &str, source: &str) -> bool {
    matches!(fstype, "ext2" | "ext3" | "ext4" | "vfat" | "msdos" | "xfs")
        && !["/dev/mapper/", "/dev/md", "/dev/dm-"]
            .iter()
            .any(|p| source.starts_with(p))
}

/// The environment file (a host path) holding GRUB's boot state, with
/// GRUB's directory at `grub_dir` and the ESP at `esp` (host paths):
/// GRUB's own `grubenv` where GRUB can write it, else one on the ESP
/// (`EFI/zoi/grubenv`, FAT), else none. `can_write` tells whether GRUB
/// can write in a directory.
#[must_use]
pub fn grub_state_env(
    grub_dir: &Path,
    esp: Option<&Path>,
    can_write: impl Fn(&Path) -> bool
) -> Option<PathBuf> {
    if can_write(grub_dir) {
        return Some(grub_dir.join("grubenv"));
    }
    esp.filter(|esp| esp.is_dir() && can_write(esp))
        .map(|esp| esp.join("EFI/zoi/grubenv"))
}

/// Size of a GRUB environment block.
const GRUBENV_SIZE: usize = 1024;

/// Header of a GRUB environment block.
const GRUBENV_HEADER: &str = "# GRUB Environment Block\n";

/// The GRUB environment block `existing` with each of `changes` set (or
/// unset when `None`), padded to its 1024 bytes as `grub-editenv` writes
/// it. `None` when the variables do not fit.
#[must_use]
pub fn grubenv_with(
    existing: &str,
    changes: &[(&str, Option<&str>)]
) -> Option<String> {
    use std::fmt::Write as _;

    let mut vars: Vec<(String, String)> = existing
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for (key, value) in changes {
        let at = vars.iter().position(|(k, _)| k == key);
        match (at, value) {
            (Some(i), Some(value)) => {
                if let Some(var) = vars.get_mut(i) {
                    var.1 = (*value).to_string();
                }
            }
            (None, Some(value)) => {
                vars.push(((*key).to_string(), (*value).to_string()));
            }
            (Some(i), None) => {
                vars.remove(i);
            }
            (None, None) => {}
        }
    }
    let mut block = GRUBENV_HEADER.to_string();
    for (key, value) in &vars {
        let _ = writeln!(block, "{key}={value}");
    }
    let padding = GRUBENV_SIZE.checked_sub(block.len())?;
    block.push_str(&"#".repeat(padding));
    Some(block)
}

/// Sets up GRUB's boot state in the system under `root`, GRUB's directory
/// being `grub_dir` and the ESP `esp` (host paths): the environment file
/// ([`grub_state_env`]) is created, with `menu_auto_hide=1` when
/// `menu_hidden` (removed otherwise), [`GRUB_BOOT_STATE`] names it, and
/// [`GRUB_BOOT_SUCCESS_UNIT`] is enabled to set `boot_success=1` once the
/// system has started. Without a file GRUB can write, the state and the
/// unit are removed: the menu then always shows. Returns the file, a path
/// inside the system.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub fn install_grub_boot_state(
    root: &Path,
    grub_dir: &Path,
    esp: Option<&Path>,
    menu_hidden: bool
) -> Result<Option<PathBuf>> {
    let state = in_root(root, GRUB_BOOT_STATE);
    let units = root.join("etc/systemd/system");
    let unit = units.join(GRUB_BOOT_SUCCESS_UNIT);
    let wants = units
        .join("multi-user.target.wants")
        .join(GRUB_BOOT_SUCCESS_UNIT);
    let Some(env) = grub_state_env(grub_dir, esp, grub_can_write) else {
        for path in [&state, &wants, &unit] {
            if path.symlink_metadata().is_ok() {
                remove_file(path)?;
            }
        }
        return Ok(None);
    };

    let existing = fs::read_to_string(&env).unwrap_or_default();
    let block = grubenv_with(
        &existing,
        &[("menu_auto_hide", menu_hidden.then_some("1"))]
    )
    .ok_or_else(|| anyhow!("{} is full", env.display()))?;
    if let Some(parent) = env.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create {}", parent.display())
        })?;
    }
    write_if_changed(&env, &block)?;

    let guest_env = crate::uki::guest_path(root, &env);
    let editenv = ["grub-editenv", "grub2-editenv"]
        .iter()
        .map(|tool| crate::kernel::program_in_root(root, tool))
        .find(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/usr/bin/grub-editenv"));
    if let Some(parent) = state.parent() {
        fs::create_dir_all(parent)?;
    }
    write_if_changed(
        &state,
        &format!(
            "# Written by Zoi: the GRUB environment file holding the boot \
             state\n# (boot_success, boot_indeterminate, menu_auto_hide), and \
             the tool writing it.\nZOI_GRUBENV={}\nZOI_GRUB_EDITENV={}\n",
            guest_env.display(),
            editenv.display()
        )
    )?;
    fs::create_dir_all(units.join("multi-user.target.wants"))?;
    write_if_changed(&unit, &grub_boot_success_unit())?;
    if wants.symlink_metadata().is_err() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            Path::new("/etc/systemd/system").join(GRUB_BOOT_SUCCESS_UNIT),
            &wants
        )
        .with_context(|| {
            format!("Failed to enable {GRUB_BOOT_SUCCESS_UNIT}")
        })?;
    }
    Ok(Some(guest_env))
}

/// The unit [`GRUB_BOOT_SUCCESS_UNIT`]: once the system has reached its
/// default target (and passed `boot-complete.target`'s checks, when
/// anything orders itself before it), it records the boot as successful.
#[must_use]
pub fn grub_boot_success_unit() -> String {
    // One string a line: a formatter that wraps them must not split a "\n".
    [
        "# Written by Zoi: records a successful boot in GRUB's boot state, so",
        "# the next boot's menu stays hidden (bootloader({ menu = \"hidden\" \
         })).",
        "[Unit]",
        "Description=Mark the boot as successful for GRUB",
        "After=multi-user.target graphical.target boot-complete.target",
        &format!("ConditionPathExists={GRUB_BOOT_STATE}"),
        "",
        "[Service]",
        "Type=oneshot",
        &format!("EnvironmentFile={GRUB_BOOT_STATE}"),
        "ExecStart=/usr/bin/env ${ZOI_GRUB_EDITENV} ${ZOI_GRUBENV} set \
         boot_success=1 boot_indeterminate=0",
        "",
        "[Install]",
        "WantedBy=multi-user.target",
        ""
    ]
    .join("\n")
}

/// The unit `zoios-installer` leaves to seal encrypted disks to the TPM2 at
/// the first boot with Secure Boot on.
const TPM2_ENROLL_UNIT: &str = "zoios-tpm2-enroll.service";

/// `text`, a unit Zoi before 1.40.0 wrote with some line ends as a
/// backslash and an `n` on the next line, as it was meant; `None` when it
/// has none of them.
fn mended_unit(text: &str) -> Option<String> {
    let mut parts = text.split("\\\n");
    let mut mended = parts.next()?.to_string();
    let mut changed = false;
    for part in parts {
        if let Some(rest) = part.trim_start_matches(' ').strip_prefix('n') {
            mended.push('\n');
            mended.push_str(rest);
            changed = true;
        } else {
            mended.push_str("\\\n");
            mended.push_str(part);
        }
    }
    changed.then_some(mended)
}

/// Mends the units of the system under `root` which Zoi before 1.40.0 wrote
/// in a way systemd cannot read: the one sealing encrypted disks to the
/// TPM2, and the one telling GRUB that the system started. They work from
/// the next boot on. Returns the names of those mended.
///
/// # Errors
///
/// Returns an error if one cannot be written.
pub fn mend_units(root: &Path) -> Result<Vec<&'static str>> {
    let mut mended = Vec::new();
    for name in [TPM2_ENROLL_UNIT, GRUB_BOOT_SUCCESS_UNIT] {
        let path = root.join("etc/systemd/system").join(name);
        if let Ok(text) = fs::read_to_string(&path)
            && let Some(text) = mended_unit(&text)
        {
            fs::write(&path, text).with_context(|| {
                format!("Failed to write {}", path.display())
            })?;
            mended.push(name);
        }
    }
    Ok(mended)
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

/// Where GRUB's menu can be in a system. The first one that exists is the one
/// in use: it is written, read and has `grubenv` beside it.
const GRUB_CONFIGS: [&str; 2] = ["/boot/grub2/grub.cfg", "/boot/grub/grub.cfg"];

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
    signing: Option<crate::secure_boot::SigningKey>,
    /// Hide the menu while boots succeed (`menu_auto_hide`, see
    /// [`install_grub_boot_state`]).
    menu_hidden: bool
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
            signing: None,
            menu_hidden: false
        }
    }

    /// The same manager, hiding the menu while boots succeed when
    /// `hidden`.
    #[must_use]
    pub fn with_menu_hidden(mut self, hidden: bool) -> Self {
        self.menu_hidden = hidden;
        self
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
    /// of `versions` (in `dir`, a host path), the default one last.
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
        let images = crate::secure_boot::grub_images(&self.root, esp);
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
        let config_path = GRUB_CONFIGS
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
        #[cfg(unix)]
        make_executable(&script_path)?;
        disable_grub_linux_script(&self.grub_d_dir)?;
        let config_host =
            in_root(&self.root, &self.config_path.to_string_lossy());
        if let Some(grub_dir) = config_host.parent() {
            install_grub_boot_state(
                &self.root,
                grub_dir,
                self.efi_dir.as_deref(),
                self.menu_hidden
            )?;
        }

        if let Some(timeout) = self.timeout {
            let defaults = self.root.join("etc/default/grub");
            let existing = read_existing(&defaults)?.unwrap_or_default();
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
        SystemdBoot::for_grub(&self.root)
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

    fn refresh(&self) -> Result<()> {
        // A new GRUB package: its signed image is built from it again.
        let Some(dir) = self.uki_dir().filter(|_| self.signing.is_some())
        else {
            return Ok(());
        };
        let mut versions = crate::uki::image_versions(&dir);
        if versions.is_empty() {
            return Ok(());
        }
        crate::kernel::sort_for_menu(&self.root, &mut versions, |v| v);
        self.build_signed_images(&versions, &dir)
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

    fn listed(&self) -> Result<Vec<ListedEntry>> {
        // Named from the root of the system or of their filesystem; the
        // script finds them the same way.
        let mut partitions = vec![self.root.clone(), self.root.join("boot")];
        partitions.extend(self.efi_dir.clone());
        self.entries().listed_on(&partitions)
    }

    fn menu_problems(&self, entries: &[ListedEntry]) -> Vec<Problem> {
        let mut problems = Vec::new();
        let kernels: Vec<&ListedEntry> =
            entries.iter().filter(|entry| !entry.snapshot).collect();
        let config = in_root(&self.root, &self.config_path.to_string_lossy());
        match fs::read(&config) {
            Ok(text) => {
                let text = String::from_utf8_lossy(&text);
                for entry in &kernels {
                    let id = format!("'{}'", entry_id(&entry.version));
                    if !text.contains(&id) {
                        let text = format!(
                            "{} does not list '{}'",
                            self.config_path.display(),
                            entry.title
                        );
                        problems.push(Problem::new(Stops::Kernel, text));
                    }
                }
            }
            // GRUB is not installed into a system being built yet.
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && self.root != Path::new("/") => {}
            Err(e) => {
                let text = format!(
                    "{} cannot be read: {e}",
                    self.config_path.display()
                );
                problems.push(Problem::new(Stops::Kernel, text));
            }
        }
        // Its signed image has a menu of its own.
        let has_images = self.efi_dir.as_ref().is_some_and(|esp| {
            !crate::secure_boot::grub_images(&self.root, esp).is_empty()
        });
        if self.signing.is_some() && has_images {
            let menu = fs::read_to_string(in_root(
                &self.root,
                crate::secure_boot::GRUB_EMBEDDED_CONFIG
            ))
            .unwrap_or_default();
            for entry in &kernels {
                if !menu.contains(&crate::uki::uki_name(&entry.version)) {
                    let text = format!(
                        "GRUB's signed image does not list '{}'",
                        entry.title
                    );
                    problems.push(Problem::new(Stops::SecureBoot, text));
                }
            }
        }
        problems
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
    signing: Option<crate::secure_boot::SigningKey>,
    /// The menu stays off the screen unless a key is pressed.
    menu_hidden: bool,
    /// The theme's name; unset is the installed one, empty none
    /// ([`crate::limine::theme`]).
    theme: Option<String>,
    /// A new kernel is tried once before it becomes the default
    /// ([`crate::limine::trial`]).
    trials: bool
}

impl Limine {
    /// Where Limine finds its config with the boot partition mounted at
    /// `/boot` (or the ESP at `/boot/efi` or `/efi`), in the order it
    /// searches: next to its EFI executable, then `/limine/limine.conf` and
    /// `/limine.conf` on the partition. That last one is also where the
    /// second copy of the others goes ([`Limine::spare_config`]).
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
            signing: None,
            menu_hidden: false,
            theme: None,
            trials: true
        }
    }

    /// The same manager with the settings of the `bootloader({...})` block
    /// `config`: its timeout, menu, theme and tries.
    #[must_use]
    pub fn as_loader(
        mut self,
        config: Option<&crate::config::BootloaderConfig>
    ) -> Self {
        if let Some(config) = config {
            self.timeout = config.timeout;
            self.menu_hidden = config.menu_hidden();
            self.theme.clone_from(&config.theme);
            self.trials = config.boot_tries().is_some();
        }
        self
    }

    /// The same manager with its menu hidden or not.
    #[must_use]
    pub fn with_menu_hidden(mut self, hidden: bool) -> Self {
        self.menu_hidden = hidden;
        self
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

    /// The file its menu is in: `limine.conf`, or the second copy when that
    /// one is lost ([`Limine::spare_config`]).
    #[must_use]
    pub fn readable_config(&self) -> PathBuf {
        let lost = match fs::read_to_string(&self.config_path) {
            Ok(text) => text.trim().is_empty(),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound
        };
        self.spare_config()
            .filter(|spare| lost && spare.is_file())
            .unwrap_or_else(|| self.config_path.clone())
    }

    /// Where the second copy of `limine.conf` goes: `/limine.conf` on its
    /// partition. FAT cannot replace a file in one step, so a power cut can
    /// lose it. Limine then takes the next one it finds, and this is where it
    /// looks last, with BIOS and UEFI: the copy never wins over the file
    /// itself.
    ///
    /// `None` when `limine.conf` is there itself or in a place of the user's,
    /// or that file is not Zoi's (another system's on the same partition).
    #[must_use]
    pub fn spare_config(&self) -> Option<PathBuf> {
        let (spare, _) = spare_of(&self.config_path)?;
        is_spare(&spare).then_some(spare)
    }

    /// The root (a host path) of the partition holding `limine.conf`,
    /// which Limine's `boot():` paths start from.
    fn partition_root(&self) -> PathBuf {
        self.partition_of(&self.config_path)
    }

    /// The root (a host path) of the partition holding `path`, which may not
    /// exist yet: a new system's `limine.conf` is still to be written.
    fn partition_of(&self, path: &Path) -> PathBuf {
        let path = path.ancestors().find(|p| p.exists()).unwrap_or(path);
        let inside = path_on_its_filesystem_in(&self.root, path);
        let depth = inside
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .count();
        path.ancestors()
            .nth(depth)
            .map_or_else(|| self.root.clone(), Path::to_path_buf)
    }

    /// `path` (a host path) as Limine names it: its partition, `boot()` for
    /// the configuration's own and `guid(<PARTUUID>)` for another (an
    /// XBOOTLDR `/boot` beside the ESP), and the path from its root,
    /// followed by `#<BLAKE2B hash>` when the configuration is signed.
    fn limine_path(&self, path: &Path) -> Result<String> {
        let shown = path_on_its_filesystem_in(&self.root, path);
        self.limine_path_shown(path, &shown)
    }

    /// [`Limine::limine_path`] for the file `path` (a host path) whose path
    /// on its partition is `shown`.
    fn limine_path_shown(&self, path: &Path, shown: &Path) -> Result<String> {
        let resource = match self.other_partition(path) {
            Some(uuid) => format!("guid({}):", uuid?),
            None => "boot():".to_string()
        };
        let named = format!("{resource}{}", shown.display());
        if self.signing.is_none() {
            return Ok(named);
        }
        Ok(format!(
            "{named}#{}",
            crate::secure_boot::blake2b_hex(path)?
        ))
    }

    /// The PARTUUID of the partition `path` is on, unless it is the
    /// configuration's.
    fn other_partition(&self, path: &Path) -> Option<Result<String>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            let own = self
                .config_path
                .ancestors()
                .skip(1)
                .find_map(|dir| fs::metadata(dir).ok())?;
            if fs::metadata(path).ok()?.dev() == own.dev() {
                return None;
            }
            Some(partition_uuid(path))
        }
        #[cfg(not(unix))]
        {
            let _ = (self, path);
            None
        }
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
            .map(|p| original_of(&p).unwrap_or(p))
            .or_else(|| {
                // Only when it is Zoi's.
                ["/boot/efi/limine.conf", "/efi/limine.conf"]
                    .iter()
                    .find_map(|p| original_of(&in_root(root, p)))
            })
            .map(|p| Self::new(p, None).with_root(root))
    }

    /// Reads the existing config so hand-written settings and entries
    /// survive: Limine configs carry settings a user may legitimately have
    /// tuned (`default_entry`, a wallpaper, other systems), which are
    /// preserved verbatim.
    fn read_config(&self) -> Result<LimineConfig> {
        Ok(read_existing(&self.readable_config())?.map_or_else(
            || LimineConfig {
                preamble: String::from(
                    "# Written by Zoi. Entries are regenerated on every \
                     kernel update.\n"
                ),
                ..LimineConfig::default()
            },
            |existing| split_limine_config(&existing)
        ))
    }

    /// The options Zoi sets itself, before the user's: the hidden menu
    /// (`quiet`: Limine waits a second for a key; shown for five while a
    /// changed kernel has not started, see [`Limine::shows_changed`]) and the
    /// theme's, which an option of the user's own replaces.
    fn settings(&self, preamble: &str) -> Result<String> {
        let mut settings = String::new();
        if self.shows_changed(preamble)
            && crate::limine::menu_shown_for(&self.root).is_some()
        {
            // Limine takes the first line of a name: also `quiet: no` is
            // needed, before one of the user's own.
            settings.push_str("timeout: 5\nquiet: no\n");
        } else if self.menu_hidden {
            settings.push_str("timeout: 1\nquiet: yes\n");
        }
        if let Some(theme) =
            crate::limine::theme(&self.root, self.theme.as_deref())?
        {
            let dir = self
                .config_path
                .with_file_name(crate::limine::THEME_COPY_DIR);
            settings.push_str(&theme.install(
                &dir,
                &crate::limine::global_options(preamble),
                |file| self.limine_path(file)
            )?);
        }
        Ok(settings)
    }

    /// Deletes the copied theme files that the configuration `text`, now in
    /// place, does not name.
    fn prune_theme(&self, text: &str) {
        // Without a theme, the directory may be the user's.
        let theme = crate::limine::theme(&self.root, self.theme.as_deref());
        if matches!(theme, Ok(Some(_))) {
            let dir = self
                .config_path
                .with_file_name(crate::limine::THEME_COPY_DIR);
            crate::limine::prune_copies(&dir, text);
        }
    }

    /// Writes `config` with Zoi's settings and the menu timeout.
    fn write_parts(&self, config: &LimineConfig) -> Result<()> {
        let mut preamble = config.preamble.clone();
        // Global options must come before the first entry, which a
        // hand-written one may already be: an existing `timeout:` is replaced
        // in place, and a new one goes first.
        if let Some(timeout) = self.timeout {
            let line = format!("timeout: {timeout}");
            if preamble
                .lines()
                .any(|l| l.trim_start().starts_with("timeout:"))
            {
                preamble = set_config_line(&preamble, "timeout", &line);
            } else {
                preamble = format!("{line}\n{preamble}");
            }
        }
        let settings = self.settings(&preamble)?;
        let mut text = String::new();
        if !settings.is_empty() {
            text =
                format!("{SETTINGS_MARKER}\n{settings}{SETTINGS_END_MARKER}\n");
        }
        text.push_str(&preamble);
        for (marker, block) in [
            (ZOI_MARKER, &config.kernels),
            (SNAPSHOT_MARKER, &config.snapshots),
            (OTHER_MARKER, &config.others)
        ] {
            let Some(block) = block else { continue };
            if !text.ends_with("\n\n") {
                text.push('\n');
            }
            text.push_str(marker);
            text.push('\n');
            text.push_str(block);
        }

        let spare = self.spare_config();
        if spare.is_some()
            && let Some((_, name)) = spare_of(&self.config_path)
        {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(SPARE_COMMENT);
            text.push_str(&name);
            text.push('\n');
        }

        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let Some(key) = &self.signing else {
            // One after the other, each on the disk before the next, and
            // first the one that is not read now: at every moment, one of
            // them is complete.
            let mut files = Vec::from_iter(spare);
            if self.readable_config() == self.config_path {
                files.push(self.config_path.clone());
            } else {
                files.insert(0, self.config_path.clone());
            }
            for file in files {
                write_if_changed(&file, &text)?;
            }
            self.prune_theme(&text);
            return Ok(());
        };
        // Limine refuses a configuration that is not the one enrolled into
        // it: its executables for the new one are made first, so a step that
        // fails leaves the old pair.
        let staged = crate::secure_boot::StagedLimine::prepare(
            &self.root,
            key,
            &text,
            &self.partition_root()
        )?;
        staged.commit(&self.config_path, spare.as_deref(), &text)?;
        self.prune_theme(&text);
        Ok(())
    }

    /// The menu title of `entry`.
    fn title(&self, entry: &BootEntry) -> String {
        entry.label.clone().unwrap_or_else(|| {
            format!("{} {}", os_name(&self.root), entry.version)
        })
    }

    /// The kernel block for `entries`: the first is the default.
    fn kernel_block(&self, entries: &[BootEntry]) -> Result<String> {
        use std::fmt::Write as _;

        let mut block = String::new();
        for entry in entries {
            let _ = write!(
                block,
                "\n/{}\n    {VERSION_COMMENT} {}\n    protocol: linux\n    \
                 path: {}\n    module_path: {}\n",
                self.title(entry),
                entry.version,
                self.limine_path(&entry.kernel)?,
                self.limine_path(&entry.initrd)?
            );
            let cmdline = entry.cmdline.trim();
            if cmdline.is_empty() {
                block.push_str("    cmdline: zoi.generation=current\n");
            } else {
                let _ = writeln!(
                    block,
                    "    cmdline: zoi.generation=current {cmdline}"
                );
            }
        }
        Ok(block)
    }

    /// `entries` with the kernel whose initramfs was replaced also listed with
    /// the previous one ([`crate::kernel::previous_initramfs`]), right after
    /// its own entry. While that still starts the copy, it is the one.
    fn with_previous_initramfs(&self, entries: &[BootEntry]) -> Vec<BootEntry> {
        let mut entries = entries.to_vec();
        let Some(kept) = crate::kernel::previous_initramfs(&self.root) else {
            return entries;
        };
        let Some((at, entry)) = entries
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.version == kept.version)
        else {
            return entries;
        };
        let previous = BootEntry {
            version: kept.version,
            kernel: kept.image,
            initrd: kept.initrd,
            cmdline: format!(
                "{} {}",
                entry.cmdline.trim(),
                crate::kernel::PREVIOUS_OPTION
            ),
            label: Some(format!("{} (previous initramfs)", self.title(entry)))
        };
        if entry.initrd == previous.initrd {
            entries.remove(at);
            entries.insert(at, previous);
        } else {
            entries.insert(at + 1, previous);
        }
        entries
    }

    /// Adds `systems` (a title and an EFI loader on the ESP each) after
    /// everything else in the menu, in place of those listed before.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be written.
    pub fn list_other_systems(
        &self,
        systems: &[(String, String)]
    ) -> Result<()> {
        use std::fmt::Write as _;

        let mut config = self.read_config()?;
        let mut block = String::new();
        for (title, loader) in systems {
            let _ = write!(
                block,
                "\n/{title}\n    protocol: efi\n    path: boot():{loader}\n"
            );
        }
        config.others = (!block.is_empty()).then_some(block);
        self.write_parts(&config)
    }

    /// Whether the menu is one Zoi hides, and shows while a changed kernel
    /// has not started. Not with `tries = 0`, a signed boot chain, or a
    /// `preamble` in which the user decides what starts.
    fn shows_changed(&self, preamble: &str) -> bool {
        self.menu_hidden
            && self.trials
            && self.signing.is_none()
            && !chooses_default(preamble)
    }

    /// Has the menu shown until `newest`, the kernel it starts, has started,
    /// when it is one of the `changed`. Forgets a kernel it was shown for
    /// that is no longer the one it starts.
    fn show_until_started(
        &self,
        changed: &[String],
        newest: &str
    ) -> Result<()> {
        let config = self.read_config()?;
        if self.shows_changed(&config.preamble)
            && changed.iter().any(|version| version == newest)
        {
            return crate::limine::show_menu_until(
                &self.root,
                newest,
                &crate::limine::boot_id()
            );
        }
        if crate::limine::menu_shown_for(&self.root)
            .is_some_and(|version| version != newest)
        {
            crate::limine::hide_menu(&self.root)?;
        }
        Ok(())
    }

    /// Tries the first of `entries`, the default one, once when it is new since
    /// `before` (the versions listed until now), on the running system with
    /// UEFI. A `default_entry` or `remember_last_entry` of the user's own
    /// decides what boots instead.
    fn try_new_kernel(
        &self,
        before: &[String],
        preamble: &str,
        entries: &[BootEntry]
    ) -> Result<()> {
        if !self.trials
            || self.root != Path::new("/")
            || chooses_default(preamble)
        {
            return Ok(());
        }
        let (Some(variables), Some(running)) = (
            crate::limine::LoaderVariables::of_this_machine(),
            crate::limine::running_kernel()
        ) else {
            return Ok(());
        };
        let titles: Vec<(String, String)> = entries
            .iter()
            .map(|e| (e.version.clone(), self.title(e)))
            .collect();
        let Some((title, fallback)) =
            crate::limine::trial(before, &titles, &running)
        else {
            return Ok(());
        };
        let version = titles.first().map_or("", |(v, _)| v.as_str());
        // It failed already: it is only started again when asked for.
        if crate::limine::trial_failed(&self.root, version) {
            return Ok(());
        }
        crate::limine::start_trial(
            &self.root, &variables, version, title, fallback
        )
    }
}

/// Whether the options in `preamble` of a `limine.conf`, the user's, decide
/// which entry starts.
fn chooses_default(preamble: &str) -> bool {
    crate::limine::global_options(preamble)
        .iter()
        .any(|(k, _)| k == "default_entry" || k == "remember_last_entry")
}

/// Where the second copy of the `limine.conf` at `config` goes, and the path
/// of `config` on their partition ([`Limine::spare_config`]). `None` when
/// `config` is not in one of Limine's directories.
fn spare_of(config: &Path) -> Option<(PathBuf, String)> {
    let dir = config.parent()?;
    // A partition mounted at `/efi` is not its directory `EFI`.
    let in_efi = dir.parent().is_some_and(|up| up.ends_with("EFI"));
    let partition = if in_efi {
        dir.parent()?.parent()?
    } else if dir.ends_with("limine") {
        dir.parent()?
    } else {
        return None;
    };
    let name = config.strip_prefix(partition).ok()?;
    Some((
        partition.join("limine.conf"),
        format!("/{}", name.display())
    ))
}

/// Whether `spare` is, or can become, a second copy of Zoi's: it is not there,
/// empty, or one already.
fn is_spare(spare: &Path) -> bool {
    match fs::read_to_string(spare) {
        Ok(text) => text.trim().is_empty() || spare_name(&text).is_some(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound
    }
}

/// The path (from the root of their partition) of the `limine.conf` that
/// `text`, one of the two copies, says it belongs to.
pub(crate) fn spare_name(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix(SPARE_COMMENT))
}

/// The `limine.conf` that the file at `spare` is the second copy of, if it is
/// one.
fn original_of(spare: &Path) -> Option<PathBuf> {
    if spare_of(spare).is_some() {
        // The first one: both have the same content.
        return None;
    }
    let text = fs::read_to_string(spare).ok()?;
    let name = spare_name(&text)?.trim_start_matches('/');
    let original = spare.parent()?.join(name);
    (spare_of(&original)?.0 == spare).then_some(original)
}

/// Deletes the `limine.conf` at `config` and its second copy, for a new
/// system in the place of the old: one that is left would be read as its
/// settings.
///
/// # Errors
///
/// Returns an error if one cannot be deleted.
pub fn remove_limine_config(config: &Path) -> Result<()> {
    let spare = spare_of(config).map(|(spare, _)| spare);
    let mut files = vec![config.to_path_buf()];
    files.extend(spare.filter(|spare| is_spare(spare)));
    for file in files.iter().filter(|file| file.is_file()) {
        fs::remove_file(file)
            .with_context(|| format!("removing {}", file.display()))?;
    }
    Ok(())
}

/// The PARTUUID of the partition holding `path`.
#[cfg(unix)]
fn partition_uuid(path: &Path) -> Result<String> {
    let out = Command::new("findmnt")
        .args(["-n", "-o", "PARTUUID", "-T"])
        .arg(path)
        .output()
        .context("Failed to run findmnt")?;
    let uuid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uuid.is_empty() {
        bail!(
            "cannot tell which partition {} is on, which Limine needs to find \
             it",
            path.display()
        );
    }
    Ok(uuid)
}

/// Marker before the options Zoi sets, at the start of `limine.conf`.
const SETTINGS_MARKER: &str = "# --- Zoi settings (managed) ---";

/// Marker after them: what follows is the user's.
const SETTINGS_END_MARKER: &str = "# --- end of Zoi settings ---";

/// Comment at the end of a `limine.conf` Zoi keeps twice, in both copies,
/// before the path of the first on their partition.
const SPARE_COMMENT: &str = "# /limine.conf is Zoi's second copy of ";

/// Marker of the other systems' entries, at the end. They are written once
/// and then the user's to change.
const OTHER_MARKER: &str = "# --- Other systems (yours to change) ---";

/// Marker delimiting the block Limine entries live in inside `limine.conf`.
const ZOI_MARKER: &str = "# --- Zoi entries (managed) ---";

/// Marker of the block the snapshot entries live in, after the kernels.
const SNAPSHOT_MARKER: &str = "# --- Zoi snapshots (managed) ---";

/// Comment in a kernel's entry before its version, which its file names may
/// not have (`vmlinuz-linux`).
const VERSION_COMMENT: &str = "# zoi-version:";

/// A `limine.conf` in parts. The blocks are without their marker lines, and
/// `None` when the marker is absent. Zoi's settings are left out: they are
/// written anew.
#[derive(Debug, Default)]
struct LimineConfig {
    /// The user's settings and entries, before Zoi's entries.
    preamble: String,
    /// Zoi's kernel entries.
    kernels: Option<String>,
    /// Zoi's snapshot entries.
    snapshots: Option<String>,
    /// Other systems, after them.
    others: Option<String>
}

/// Splits a `limine.conf` at Zoi's markers.
fn split_limine_config(content: &str) -> LimineConfig {
    let mut config = LimineConfig::default();
    let mut settings = String::new();
    let mut part = &mut config.preamble;
    for line in content.lines() {
        match line.trim() {
            SETTINGS_MARKER => part = &mut settings,
            SETTINGS_END_MARKER => part = &mut config.preamble,
            ZOI_MARKER => {
                part = config.kernels.get_or_insert_default();
            }
            SNAPSHOT_MARKER => {
                part = config.snapshots.get_or_insert_default();
            }
            OTHER_MARKER => {
                part = config.others.get_or_insert_default();
            }
            line if line.starts_with(SPARE_COMMENT) => {}
            _ => {
                part.push_str(line);
                part.push('\n');
            }
        }
    }
    config
}

/// The Limine snapshot block for `entries`: a collapsed `<system> snapshots`
/// directory with one sub-entry per snapshot. `name` gives a path (from the
/// root of its partition) as Limine names it.
fn limine_snapshot_block(
    system: &str,
    entries: &[SnapshotBootEntry],
    name: impl Fn(&Path) -> Result<String>
) -> Result<String> {
    use std::fmt::Write as _;

    let mut block = format!("\n/{system} snapshots\n");
    for entry in entries {
        let _ = write!(
            block,
            "//{}\n    protocol: linux\n    path: {}\n    module_path: \
             {}\n    cmdline: {}\n",
            entry.label,
            name(&entry.kernel)?,
            name(&entry.initrd)?,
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
        // Limine starts the first entry.
        let default_first: Vec<BootEntry> =
            entries.iter().rev().cloned().collect();
        let before: Vec<String> = read_limine_entries(&self.readable_config())
            .into_iter()
            .map(|e| e.version)
            .collect();
        let mut config = self.read_config()?;
        config.kernels = Some(
            self.kernel_block(&self.with_previous_initramfs(&default_first))?
        );
        self.write_parts(&config)?;
        if let Err(e) =
            self.try_new_kernel(&before, &config.preamble, &default_first)
        {
            // The menu is written: the new kernel is just the default.
            eprintln!(
                "Warning: the new kernel starts without a way back if it \
                 fails: {e:#}"
            );
        }
        Ok(default_first.into_iter().map(|e| e.version).collect())
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        // The other entries are kept as they are written.
        let mut config = self.read_config()?;
        let Some(kernels) = &config.kernels else {
            return Ok(());
        };
        let entries: Vec<String> = split_limine_entries(kernels);
        let remaining: Vec<String> = entries
            .iter()
            .filter(|text| {
                parse_limine_entries(text)
                    .first()
                    .is_none_or(|e| e.version != version)
            })
            .cloned()
            .collect();

        // Nothing matched, so rewriting would be a no-op. Skipping it keeps
        // mtime stable for a config nobody asked to change.
        if remaining.len() == entries.len() {
            return Ok(());
        }

        config.kernels = Some(remaining.concat());
        self.write_parts(&config)
    }

    fn kernels_changed(&self, changed: &[String], default: &str) -> Result<()> {
        // With UEFI a new kernel is tried once instead.
        if self.root != Path::new("/")
            || Path::new("/sys/firmware/efi").exists()
        {
            return Ok(());
        }
        self.show_until_started(changed, default)
    }

    fn refresh(&self) -> Result<()> {
        if self.readable_config().is_file() {
            self.write_parts(&self.read_config()?)?;
        }
        Ok(())
    }

    fn install_snapshot_entries(
        &self,
        entries: &[SnapshotBootEntry]
    ) -> Result<()> {
        let mut config = self.read_config()?;
        if entries.is_empty() && config.snapshots.is_none() {
            return Ok(());
        }
        config.kernels.get_or_insert_default();
        config.snapshots = None;
        if !entries.is_empty() {
            // The kernels' partition, where `/boot` is another than the
            // configuration's.
            let boot = self.root.join("boot");
            let partition = if boot.is_dir() {
                self.partition_of(&boot)
            } else {
                self.partition_root()
            };
            config.snapshots = Some(limine_snapshot_block(
                &os_name(&self.root),
                entries,
                |path| {
                    let host =
                        partition.join(path.strip_prefix("/").unwrap_or(path));
                    self.limine_path_shown(&host, path)
                }
            )?);
        }
        self.write_parts(&config)
    }

    fn listed(&self) -> Result<Vec<ListedEntry>> {
        let config = self.read_config()?;
        let own = self.partition_root();
        let boot = self.partition_of(&self.root.join("boot"));
        let mut entries = Vec::new();
        for (block, snapshot) in
            [(config.kernels, false), (config.snapshots, true)]
        {
            let block = block.unwrap_or_default();
            entries.extend(listed_in_block(&block, snapshot, &own, &boot));
        }
        Ok(entries)
    }

    fn menu_problems(&self, _entries: &[ListedEntry]) -> Vec<Problem> {
        use crate::secure_boot::{Signature, file_contains, file_signature};

        if self.signing.is_none() {
            return Vec::new();
        }
        let hash =
            match crate::secure_boot::blake2b_hex(&self.readable_config()) {
                Ok(hash) => hash,
                Err(e) => {
                    return vec![Problem::new(Stops::Kernel, format!("{e:#}"))];
                }
            };
        crate::secure_boot::limine_binaries(&self.partition_root())
            .into_iter()
            .filter_map(|binary| {
                let shown = crate::uki::guest_path(&self.root, &binary);
                let shown = shown.display();
                if file_signature(&binary) != Signature::Signed {
                    let text = format!(
                        "Limine does not start with Secure Boot: {shown} is \
                         not signed"
                    );
                    return Some(Problem::new(Stops::SecureBoot, text));
                }
                if file_contains(&binary, hash.as_bytes()) {
                    return None;
                }
                let text = format!(
                    "Limine ({shown}) does not accept its limine.conf, which \
                     is not the one enrolled into it"
                );
                Some(Problem::new(Stops::Kernel, text))
            })
            .collect()
    }
}

/// The entries of `block`, Zoi's kernel or `snapshot` entries in a
/// `limine.conf` on the partition mounted at `own`. Those on another are on
/// `boot`'s.
fn listed_in_block(
    block: &str,
    snapshot: bool,
    own: &Path,
    boot: &Path
) -> Vec<ListedEntry> {
    let mut entries: Vec<ListedEntry> = Vec::new();
    for line in block.lines().map(str::trim) {
        if line.starts_with('/') {
            entries.push(ListedEntry {
                title: line.trim_start_matches('/').trim().to_string(),
                version: String::new(),
                snapshot,
                files: Vec::new()
            });
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        if let Some(version) = line.strip_prefix(VERSION_COMMENT) {
            entry.version = version.trim().to_string();
            continue;
        }
        let Some(("path" | "module_path", value)) = line.split_once(':') else {
            continue;
        };
        let (resource, path) =
            value.trim().split_once("):").unwrap_or(("boot(", value));
        let (path, hash) = match path.split_once('#') {
            Some((path, hash)) => (path, Some(hash.to_string())),
            None => (path, None)
        };
        let partition = if resource.starts_with("guid(") {
            boot
        } else {
            own
        };
        entry.files.push(ListedFile {
            path: partition.join(path.trim().trim_start_matches('/')),
            hash
        });
    }
    // A directory of entries loads nothing.
    entries.retain(|entry| !entry.files.is_empty());
    entries
}

/// The entries of a kernel block, each with the lines before its title that
/// are not part of another.
fn split_limine_entries(block: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for line in block.split_inclusive('\n') {
        if line.starts_with('/') || entries.is_empty() {
            entries.push(String::new());
        }
        if let Some(entry) = entries.last_mut() {
            entry.push_str(line);
        }
    }
    entries
}

/// Writes `content` to `path` only when it differs.
///
/// Skipping identical writes matters here: `systemd-boot` entries are read at
/// every boot, and rewriting them unconditionally would change their mtime on
/// every transaction, which `systemd-boot-check-no-failures` and various
/// integrity monitoring tools treat as drift. The file is replaced in one
/// step: a full partition or a power loss leaves the old one, not half of it.
fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    if let Ok(existing) = fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    zoi_core::atomic::write(path, content, 0o644)
}

/// The configuration file `path`, `None` when there is none. One that cannot
/// be read (or is not UTF-8) is an error: it must not be taken for an empty
/// one and replaced.
fn read_existing(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| {
            format!("Failed to read {}: it is left as it is", path.display())
        })
    }
}

/// Sets a file executable.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .with_context(|| format!("Failed to stat {}", path.display()))?
        .permissions()
        .mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o755))
        .with_context(|| format!("Failed to chmod {}", path.display()))
}

/// Parses the Zoi-managed entries back out of a `limine.conf`.
///
/// Used so a removal can rewrite the file without needing the caller to hold
/// the full entry list in memory.
pub(crate) fn read_limine_entries(config_path: &Path) -> Vec<BootEntry> {
    // A missing or unreadable config is not an error here: it means Limine has
    // not been provisioned yet, which is the state before the first install.
    let Ok(content) = fs::read_to_string(config_path) else {
        return Vec::new();
    };
    split_limine_config(&content)
        .kernels
        .map(|managed| parse_limine_entries(&managed))
        .unwrap_or_default()
}

/// Parses the entries of a kernel block.
fn parse_limine_entries(managed: &str) -> Vec<BootEntry> {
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
        if let Some(version) = line.strip_prefix(VERSION_COMMENT) {
            entry.version = version.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        // `boot():/path` or `guid(...):/path`, and it may end in `#<hash>`
        // (a signed configuration).
        let path = || {
            let path = value.split_once("):").map_or(value, |(_, p)| p);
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

    // Without the comment, the version is in the kernel's file name: a
    // retained kernel's image is `zoi-retained/<version>/vmlinuz`.
    for entry in entries.iter_mut().filter(|e| e.version.is_empty()) {
        let file = |path: &Path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string()
        };
        let mut name = file(&entry.kernel);
        if name == "vmlinuz"
            && let Some(dir) = entry.kernel.parent()
        {
            name = format!("vmlinuz-{}", file(dir));
        }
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
/// of `versions` (the default one last) in `dir` (a host path) of the system
/// under `root`: the default first, titled with the system's name, then those
/// of snapshots there.
#[must_use]
pub fn grub_image_entries(
    root: &Path,
    versions: &[String],
    dir: &Path
) -> Vec<crate::secure_boot::GrubImageEntry> {
    let name = os_name(root);
    let entry =
        |title: String, file: String| crate::secure_boot::GrubImageEntry {
            title,
            path: path_on_its_filesystem_in(root, &dir.join(file))
                .display()
                .to_string()
        };
    let snapshots = crate::snapshot_menu::image_numbers(dir);
    versions
        .iter()
        .rev()
        .map(|version| {
            entry(format!("{name} {version}"), crate::uki::uki_name(version))
        })
        .chain(snapshots.into_iter().map(|number| {
            entry(
                format!("{name} snapshot {number}"),
                crate::snapshot_menu::image_name(number)
            )
        }))
        .collect()
}

/// The name of the system under `root` (`NAME` in its `os-release`), for
/// menu titles.
fn os_name(root: &Path) -> String {
    zoi_core::utils::os_release_in(root)
        .and_then(|mut fields| fields.remove("NAME"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "ZoiOS".to_string())
}

/// Whether systemd-boot itself is on an EFI partition of the system under
/// `root` (looking in `efi_dir` first).
fn has_systemd_boot(root: &Path, efi_dir: Option<&str>) -> bool {
    efi_dir
        .into_iter()
        .chain(["/boot", DEFAULT_EFI_DIR, "/efi"])
        .map(|esp| in_root(root, esp).join("EFI/systemd"))
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(Iterator::flatten)
        .any(|file| {
            file.file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("systemd-boot")
        })
}

/// Whether the boot menu of the system under `root` has kernels of Zoi's
/// with settings that would be lost if it were written without a
/// configuration: entries whose command line names the root filesystem, or
/// unified kernel images (which hold theirs).
pub(crate) fn has_configured_entries(root: &Path) -> bool {
    let names_root = |options: &str| {
        options.split_whitespace().any(|o| o.starts_with("root="))
    };
    let partitions = ["/boot", DEFAULT_EFI_DIR, "/efi"];
    let entries = partitions
        .iter()
        .map(|dir| in_root(root, dir).join("loader/entries"))
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(Iterator::flatten)
        .filter(|file| {
            file.file_name().to_string_lossy().starts_with(ENTRY_PREFIX)
        })
        .filter_map(|file| fs::read_to_string(file.path()).ok())
        .any(|text| {
            text.lines()
                .filter_map(|line| line.strip_prefix("options "))
                .any(names_root)
        });
    entries
        || partitions.iter().any(|dir| {
            let images = in_root(root, dir).join(crate::uki::UKI_DIR);
            !crate::uki::image_versions(&images).is_empty()
        })
        || Limine::detect_in(root, None).is_some_and(|limine| {
            read_limine_entries(&limine.readable_config())
                .iter()
                .any(|entry| names_root(&entry.cmdline))
        })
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

/// The menu entry id of kernel `version` as Zoi writes it: GRUB's
/// `--id` (`zoios-<version>`), systemd-boot's entry file name without the
/// `.conf`/`.efi` suffix.
#[must_use]
pub fn entry_id(version: &str) -> String {
    format!("{ENTRY_PREFIX}{version}")
}

/// Where a one-shot entry for GRUB goes in the system under `root`: the
/// environment file Zoi's boot state uses ([`GRUB_BOOT_STATE`]'s
/// `ZOI_GRUBENV`, which GRUB can write at boot to clear it), else GRUB's
/// own `grubenv`. A host path.
#[must_use]
pub fn grub_oneshot_env(root: &Path) -> PathBuf {
    let recorded = fs::read_to_string(in_root(root, GRUB_BOOT_STATE))
        .ok()
        .and_then(|state| {
            state.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("ZOI_GRUBENV=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .filter(|v| !v.is_empty());
    if let Some(env) = recorded {
        return in_root(root, &env);
    }
    // Next to the menu GRUB reads; an empty directory of the other name does
    // not count.
    let dirs = || {
        GRUB_CONFIGS.into_iter().filter_map(|path| {
            in_root(root, path).parent().map(Path::to_path_buf)
        })
    };
    dirs()
        .find(|dir| dir.join("grub.cfg").exists())
        .or_else(|| dirs().find(|dir| dir.is_dir()))
        .unwrap_or_else(|| root.join("boot/grub"))
        .join("grubenv")
}

/// Whether `name` is a systemd-boot entry file (`.conf`, or a unified
/// kernel image's `.efi`) rather than an id or a kernel version.
fn is_entry_file(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("conf") || ext.eq_ignore_ascii_case("efi")
    })
}

/// The systemd-boot entry file of `id`: a unified kernel image when they are
/// turned on (`uki`), or when there is one in `images`, as signing for Secure
/// Boot makes them without the setting. A snapshot always has a `.conf`, which
/// names its image.
fn systemd_boot_entry(id: &str, uki: bool, images: Option<&Path>) -> String {
    if is_entry_file(id) {
        return id.to_string();
    }
    let version = id.strip_prefix(ENTRY_PREFIX).unwrap_or(id);
    let image = images.is_some_and(|dir| crate::uki::has_image(dir, version));
    let snapshot = id.starts_with(SNAPSHOT_ENTRY_PREFIX);
    let extension = if !snapshot && (uki || image) {
        "efi"
    } else {
        "conf"
    };
    format!("{id}.{extension}")
}

/// What GRUB calls the entry `id` in its menu: a snapshot's is in a submenu.
///
/// # Errors
///
/// Returns an error if the menu does not have it: GRUB would start its
/// default without a word.
fn grub_menu_id(root: &Path, id: &str) -> Result<String> {
    let id = id.strip_suffix(".conf").unwrap_or(id);
    let menu = GRUB_CONFIGS
        .into_iter()
        .map(|path| in_root(root, path))
        .find(|path| path.exists())
        .and_then(|path| fs::read(path).ok());
    if let Some(menu) = menu
        && !String::from_utf8_lossy(&menu).contains(&format!("'{id}'"))
    {
        bail!(
            "the boot menu has no entry '{id}'; 'sudo zoi system boot \
             regenerate' writes it again"
        );
    }
    Ok(if id.starts_with(SNAPSHOT_ENTRY_PREFIX) {
        format!("{GRUB_SNAPSHOT_MENU}>{id}")
    } else {
        id.to_string()
    })
}

/// Makes the next boot of the system under `root` (only) start `entry`: a
/// kernel version Zoi lists (`6.12.1-1`), or a bootloader entry id as is
/// (anything starting with `zoios-`, or a systemd-boot entry file ending in
/// `.conf` or `.efi`). GRUB gets
/// `next_entry` in [`grub_oneshot_env`], cleared by the boot that uses it;
/// systemd-boot gets `bootctl set-oneshot` and Limine `LoaderEntryOneShot`
/// (EFI variables, so only on the running system). Returns what was done.
///
/// # Errors
///
/// Returns an error if no bootloader is found, it has no one-shot boot
/// (Limine on BIOS), or it cannot be set.
pub fn boot_once(
    root: &Path,
    config: Option<&crate::config::BootloaderConfig>,
    entry: &str
) -> Result<String> {
    let entry = entry.trim();
    if entry.is_empty() || entry.contains(['\n', '\0']) {
        bail!("'{entry}' is not a boot entry");
    }
    let is_id = entry.starts_with(ENTRY_PREFIX) || is_entry_file(entry);
    let id = if is_id {
        entry.to_string()
    } else {
        entry_id(entry)
    };
    let bootloader = detect_bootloader_in(root, config)?;
    match bootloader.name() {
        "grub2" => {
            let id = grub_menu_id(root, &id)?;
            let env = grub_oneshot_env(root);
            let existing = fs::read_to_string(&env).unwrap_or_default();
            let block = grubenv_with(&existing, &[("next_entry", Some(&id))])
                .ok_or_else(|| anyhow!("{} is full", env.display()))?;
            if let Some(parent) = env.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&env, block).with_context(|| {
                format!("Failed to write {}", env.display())
            })?;
            Ok(format!(
                "The next boot starts '{id}' (next_entry in {}).",
                crate::uki::guest_path(root, &env).display()
            ))
        }
        "systemd-boot" => {
            if root != Path::new("/") {
                bail!(
                    "systemd-boot's one-shot entry is an EFI variable of the \
                     running machine, not of {}",
                    root.display()
                );
            }
            let id = systemd_boot_entry(
                &id,
                config.is_some_and(|c| c.uki),
                bootloader.uki_dir().as_deref()
            );
            let status = Command::new("bootctl")
                .arg("set-oneshot")
                .arg(&id)
                .status()
                .context("Failed to run bootctl")?;
            if !status.success() {
                bail!("bootctl set-oneshot {id} failed");
            }
            Ok(format!(
                "The next boot starts '{id}' (bootctl set-oneshot)."
            ))
        }
        "limine" => {
            if root != Path::new("/") {
                bail!(
                    "Limine's one-shot entry is an EFI variable of the \
                     running machine, not of {}",
                    root.display()
                );
            }
            let variables = crate::limine::LoaderVariables::of_this_machine()
                .ok_or_else(|| {
                anyhow!("Limine only has a one-shot entry with UEFI")
            })?;
            let version = id.strip_prefix(ENTRY_PREFIX).unwrap_or(&id);
            let efi_dir = config.and_then(|c| c.efi_dir.as_deref());
            let title = Limine::detect_in(root, efi_dir)
                .map(|l| read_limine_entries(&l.readable_config()))
                .unwrap_or_default()
                .into_iter()
                .find(|e| e.version == version)
                .and_then(|e| e.label)
                .ok_or_else(|| {
                    anyhow!("Limine's menu has no kernel '{version}'")
                })?;
            variables.boot_once(&title)?;
            Ok(format!(
                "The next boot starts '{title}' (LoaderEntryOneShot)."
            ))
        }
        other => bail!("{other} has no one-shot boot entry")
    }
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
    let menu_hidden =
        config.is_some_and(crate::config::BootloaderConfig::menu_hidden);
    // An XBOOTLDR partition is only systemd-boot's: its entries go there.
    if let Some(xbootldr) = xbootldr
        && matches!(name, "" | "systemd-boot" | "systemd_boot" | "bootctl")
    {
        return Ok(Box::new(
            SystemdBoot::with_xbootldr(root, xbootldr, efi_dir)
                .as_loader(config)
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
                    .as_loader(config)
            )),
            "grub2" | "grub" => Grub2::installed_in(root)
                .map(|m| {
                    Box::new(
                        m.with_timeout(timeout)
                            .with_menu_hidden(menu_hidden)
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
                    .as_loader(config)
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
    // The entries directory alone does not mean systemd-boot: GRUB reads the
    // same files, through Zoi's script or its own support for them. With
    // GRUB's configuration there, systemd-boot itself has to be, too.
    let grub = Grub2::detect_in(root);
    if let Some(systemd_boot) = SystemdBoot::detect_in(root, efi_dir)
        .filter(|_| grub.is_none() || has_systemd_boot(root, efi_dir))
    {
        return Ok(Box::new(systemd_boot.as_loader(config)));
    }

    if let Some(grub) = grub {
        return Ok(Box::new(
            grub.with_timeout(timeout)
                .with_menu_hidden(menu_hidden)
                .with_efi_dir(crate::secure_boot::esp_dir(root, efi_dir))
                .with_signing(configured_signing(root))
        ));
    }

    if let Some(limine) = Limine::detect_in(root, efi_dir) {
        return Ok(Box::new(
            limine
                .as_loader(config)
                .with_signing(configured_signing(root))
        ));
    }

    bail!(
        "No supported bootloader found in {}. Install systemd-boot, grub2 or \
         limine, or set bootloader.type in system.lua.",
        root.display()
    )
}

#[cfg(all(test, unix))]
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

    /// Titles name the system (its os-release `NAME`) and keep their
    /// spaces, labelled or not.
    #[test]
    fn systemd_boot_titles_name_the_system_with_spaces() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("boot/loader")).expect("esp");
        fs::create_dir_all(root.join("etc")).expect("etc");
        fs::write(root.join("etc/os-release"), "NAME=\"Parlex Linux\"\n")
            .expect("os-release");
        let config = crate::config::BootloaderConfig {
            boot_type: "systemd-boot".to_string(),
            ..Default::default()
        };
        let manager =
            detect_bootloader_in(root, Some(&config)).expect("systemd-boot");
        let mut labelled = entry("6.12.2");
        labelled.label = Some("Parlex Linux 6.12.2".to_string());
        manager
            .install_entries(&[entry("6.12.1"), labelled])
            .expect("written");
        for version in ["6.12.1", "6.12.2"] {
            let text =
                fs::read_to_string(root.join(format!(
                    "boot/loader/entries/zoios-{version}+3.conf"
                )))
                .expect("entry");
            assert!(
                text.starts_with(&format!("title Parlex Linux {version}\n")),
                "{text}"
            );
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
        assert!(
            root.join("boot/loader/entries/zoios-6.12.1+3.conf")
                .is_file()
        );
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
            .install_entries(&[entry("6.10.0"), entry("6.11.1")])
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
    fn an_entry_goes_only_once_its_replacement_is_there() {
        let dir = temp_dir();
        let old = dir.path().join("zoios-6.12.1+2-1.conf");
        fs::write(&old, "title old\n").expect("old entry");
        // The new entry cannot be written: its name is a directory.
        let blocked = dir.path().join("zoios-6.12.1+3.conf");
        fs::create_dir_all(blocked.join("full")).expect("block");
        let mgr = SystemdBoot::new(dir.path()).with_tries(Some(3));
        assert!(mgr.install_entries(&[entry("6.12.1")]).is_err());
        assert_eq!(fs::read_to_string(&old).expect("kept"), "title old\n");

        fs::remove_dir_all(&blocked).expect("unblock");
        mgr.install_entries(&[entry("6.12.1")]).expect("install");
        assert!(blocked.is_file());
        assert!(!old.exists());
    }

    #[test]
    fn images_replace_every_kernel_entry_of_systemd_boot() {
        let dir = temp_dir();
        let mgr = SystemdBoot::new(dir.path());
        mgr.install_entries(&[entry("6.10.0"), entry("6.11.1")])
            .expect("install");
        let foreign = dir.path().join("custom.conf");
        fs::write(&foreign, "foreign\n").expect("foreign");
        mgr.install_uki_entries(&["6.11.1".to_string()])
            .expect("images");
        assert!(!dir.path().join("zoios-6.11.1.conf").exists());
        assert!(!dir.path().join("zoios-6.10.0.conf").exists());
        assert!(foreign.is_file());
    }

    #[test]
    fn grub_is_not_taken_for_systemd_boot_by_its_entries() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("boot/grub")).expect("grub");
        fs::write(root.join("boot/grub/grub.cfg"), "").expect("grub.cfg");
        let name = |root: &Path| {
            detect_bootloader_in(root, None)
                .map(|b| b.name().to_string())
                .expect("a bootloader")
        };
        assert_eq!(name(root), "grub2");
        SystemdBoot::for_grub(root)
            .install_entries(&[entry("6.12.1")])
            .expect("entries for GRUB's script");
        assert_eq!(name(root), "grub2");
        // With systemd-boot itself there, it is the one in use.
        let loader = root.join("boot/EFI/systemd");
        fs::create_dir_all(&loader).expect("esp");
        fs::write(loader.join("systemd-bootx64.efi"), "").expect("loader");
        assert_eq!(name(root), "systemd-boot");
    }

    #[test]
    fn a_configuration_that_cannot_be_read_is_not_replaced() {
        let dir = temp_dir();
        let latin1 = b"# \xe9\nwallpaper: x.png\n";
        let conf = dir.path().join("limine.conf");
        fs::write(&conf, latin1).expect("limine.conf");
        let limine = Limine::new(&conf, Some(5)).with_root(dir.path());
        assert!(limine.install_entries(&[entry("6.12.1")]).is_err());
        assert_eq!(fs::read(&conf).expect("kept"), latin1);

        let entries = dir.path().join("loader/entries");
        fs::create_dir_all(&entries).expect("dir");
        let conf = dir.path().join("loader/loader.conf");
        fs::write(&conf, latin1).expect("loader.conf");
        let systemd = SystemdBoot::new(&entries).with_timeout(Some(5));
        assert!(systemd.install_entries(&[entry("6.12.1")]).is_err());
        assert_eq!(fs::read(&conf).expect("kept"), latin1);
    }

    #[test]
    fn limine_entries_say_their_version() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, None).with_root(dir.path());
        let mut installed = entry("6.18.1-1");
        installed.kernel = PathBuf::from("/boot/vmlinuz-linux");
        installed.initrd = PathBuf::from("/boot/initramfs-linux.img");
        mgr.install_entries(&[installed]).expect("install");
        let versions: Vec<String> = read_limine_entries(&config)
            .into_iter()
            .map(|e| e.version)
            .collect();
        assert_eq!(versions, ["6.18.1-1"]);
        mgr.remove_entry("6.18.1-1").expect("remove");
        assert_eq!(read_limine_entries(&config), Vec::<BootEntry>::new());
    }

    /// The first `limine.conf` of a system: without its partition, Limine is
    /// not found there and stays unsigned.
    #[test]
    #[cfg(target_os = "linux")]
    fn limines_partition_is_known_before_its_configuration_exists() {
        let mgr = Limine::new(Path::new("/proc/none/limine.conf"), None);
        assert_eq!(mgr.partition_root(), Path::new("/proc"));
    }

    #[test]
    fn a_failed_enrollment_keeps_limines_configuration() {
        let dir = temp_dir();
        let root = dir.path();
        let conf = root.join("EFI/limine/limine.conf");
        let share = root.join("usr/share/limine");
        fs::create_dir_all(root.join("EFI/limine")).expect("esp");
        fs::create_dir_all(&share).expect("share");
        fs::write(&conf, "timeout: 5\n").expect("limine.conf");
        let binary = root.join("EFI/limine/BOOTX64.EFI");
        fs::write(&binary, "enrolled").expect("limine");
        fs::write(share.join("BOOTX64.EFI"), "packaged").expect("package");
        let mut kernel = entry("6.12.1");
        fs::create_dir_all(root.join("boot")).expect("boot");
        kernel.kernel = root.join("boot/vmlinuz-6.12.1");
        kernel.initrd = root.join("boot/initramfs-6.12.1.img");
        fs::write(&kernel.kernel, "k").expect("kernel");
        fs::write(&kernel.initrd, "i").expect("initramfs");
        // There is no `limine` program in this system to enroll it with.
        let mgr = Limine::new(&conf, None).with_root(root).with_signing(Some(
            crate::secure_boot::SigningKey {
                key: "/k/db.key".into(),
                cert: "/k/db.pem".into()
            }
        ));
        assert!(mgr.install_entries(&[kernel]).is_err());
        assert_eq!(fs::read_to_string(&conf).expect("kept"), "timeout: 5\n");
        assert_eq!(fs::read_to_string(&binary).expect("kept"), "enrolled");
        let files = fs::read_dir(root.join("EFI/limine")).expect("dir");
        assert_eq!(files.count(), 2, "nothing half-made stays");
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
        let mgr = Limine::new(&config, Some(5)).with_root(dir.path());

        mgr.install_entries(&[entry("6.10.0"), entry("6.11.1")])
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

        let mgr = Limine::new(&config, None).with_root(dir.path());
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
            .with_root(dir.path())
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
        // The default no longer matches the entries of snapshots.
        assert_eq!(
            conf,
            "default zoios-[0-9]*\ntimeout 7\nauto-firmware yes\n"
        );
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
            root.join("efi/loader/entries/zoios-6.11.1+3.conf")
        )
        .expect("entry in the root");
        // Seen from the root, not from the host's `/`.
        assert!(
            written.contains("linux /boot/vmlinuz-6.11.1\n"),
            "{written}"
        );
        let loader = fs::read_to_string(root.join("efi/loader/loader.conf"))
            .expect("loader.conf");
        assert_eq!(loader, "timeout 2\nauto-firmware yes\n");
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
        let mgr = Limine::new(&config, None).with_root(dir.path());

        mgr.install_entries(&[entry("6.10.0"), entry("6.11.1")])
            .expect("install");
        mgr.remove_entry("6.10.0").expect("remove");

        let parsed = read_limine_entries(&config);
        let first = parsed.first().expect("one entry remains");
        assert_eq!(first.version, "6.11.1");
    }

    #[test]
    fn limine_finds_a_retained_kernel_by_its_directory() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, None).with_root(dir.path());
        let mut retained = entry("6.10.0");
        retained.kernel = PathBuf::from("/boot/zoi-retained/6.10.0/vmlinuz");
        retained.initrd =
            PathBuf::from("/boot/zoi-retained/6.10.0/initramfs.img");
        mgr.install_entries(&[entry("6.11.1"), retained])
            .expect("install");
        mgr.remove_entry("6.10.0").expect("remove");
        let parsed = read_limine_entries(&config);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.first().map(|e| e.version.as_str()), Some("6.11.1"));
    }

    #[test]
    fn limine_removal_of_absent_entry_is_a_noop() {
        let dir = temp_dir();
        let config = dir.path().join("limine.conf");
        let mgr = Limine::new(&config, None).with_root(dir.path());
        mgr.install_entries(&[entry("6.11.1")]).expect("install");

        let before = fs::read_to_string(&config).expect("read config");
        mgr.remove_entry("1.0.0").expect("remove");
        assert_eq!(fs::read_to_string(&config).expect("read config"), before);
    }

    /// The newest kernel is first (Limine's default), the hidden menu and
    /// the theme come before the user's settings, and the other systems
    /// after the kernels and snapshots, through every rewrite.
    #[test]
    fn limine_menu_keeps_its_order() {
        let dir = temp_dir();
        let root = dir.path();
        let theme = root.join("usr/share/limine/themes/parlex");
        fs::create_dir_all(&theme).expect("mkdir");
        fs::write(theme.join("theme.conf"), "term_font_scale: 2x2\n")
            .expect("theme");
        let config = root.join("boot/EFI/limine/limine.conf");
        fs::create_dir_all(root.join("boot/EFI/limine")).expect("mkdir");
        fs::write(&config, "editor_enabled: no\n").expect("limine.conf");
        let mgr = Limine::new(&config, Some(3))
            .with_root(root)
            .with_menu_hidden(true);
        mgr.install_entries(&[entry("6.9.0"), entry("6.11.1")])
            .expect("install");
        mgr.list_other_systems(&[(
            "Windows Boot Manager".to_string(),
            "/EFI/Microsoft/Boot/bootmgfw.efi".to_string()
        )])
        .expect("other systems");
        mgr.install_snapshot_entries(&[SnapshotBootEntry {
            number: 1,
            label: "Before the update".to_string(),
            kernel: "/vmlinuz-6.9.0".into(),
            initrd: "/initramfs-6.9.0.img".into(),
            cmdline: "ro".to_string()
        }])
        .expect("snapshots");
        mgr.install_entries(&[entry("6.9.0"), entry("6.12.0")])
            .expect("update");
        mgr.refresh().expect("refresh");

        let content = fs::read_to_string(&config).expect("config");
        let places: Vec<usize> = [
            "quiet: yes\n",
            "term_font_scale: 2x2\n",
            "editor_enabled: no\n",
            "/ZoiOS 6.12.0\n",
            "/ZoiOS 6.9.0\n",
            "//Before the update\n",
            "/Windows Boot Manager\n    protocol: efi\n    path: \
             boot():/EFI/Microsoft/Boot/bootmgfw.efi\n"
        ]
        .iter()
        .map(|part| {
            assert_eq!(content.matches(part).count(), 1, "{part}\n{content}");
            content.find(part).unwrap_or_default()
        })
        .collect();
        assert!(places.is_sorted(), "{places:?}\n{content}");
        assert!(!content.contains("6.11.1"), "{content}");

        // Nothing changes without a reason.
        mgr.refresh().expect("refresh again");
        assert_eq!(fs::read_to_string(&config).expect("config"), content);
    }

    /// The menu is there twice, the same, and either one is enough.
    #[test]
    fn limine_menu_survives_a_lost_file() {
        for name in ["EFI/limine/limine.conf", "limine/limine.conf"] {
            let dir = temp_dir();
            let root = dir.path();
            let boot = root.join("boot");
            let config = boot.join(name);
            fs::create_dir_all(config.parent().expect("parent"))
                .expect("mkdir");
            fs::write(&config, "editor_enabled: no\n").expect("limine.conf");
            let spare = boot.join("limine.conf");
            let read =
                |path: &Path| fs::read_to_string(path).unwrap_or_default();
            let detected = || {
                Limine::detect_in(root, Some("/boot"))
                    .expect("Limine")
                    .with_menu_hidden(true)
            };
            detected()
                .install_entries(&[entry("6.11.1")])
                .expect("install");
            let menu = read(&config);
            assert!(menu.ends_with(&format!("{SPARE_COMMENT}/{name}\n")));
            assert_eq!(read(&spare), menu);
            detected().refresh().expect("refresh");
            assert_eq!(read(&config), menu);

            // Lost, or empty: it comes back with the user's settings.
            for lost in [None, Some("")] {
                match lost {
                    None => fs::remove_file(&config).expect("lost"),
                    Some(text) => fs::write(&config, text).expect("empty")
                }
                assert_eq!(detected().config_path(), config);
                assert_eq!(detected().listed().expect("listed").len(), 1);
                detected().refresh().expect("refresh");
                assert_eq!(read(&config), menu);
            }
            // The first one is what counts: a change of the user's in it
            // reaches the other.
            fs::write(&spare, menu.replace("6.11.1", "6.10.0")).expect("stale");
            fs::write(&config, format!("verbose: yes\n{menu}")).expect("own");
            detected().refresh().expect("refresh");
            assert!(read(&config).contains("verbose: yes\n"));
            assert_eq!(read(&spare), read(&config));

            remove_limine_config(&config).expect("removed");
            assert!(!spare.exists() && !config.exists());
        }
    }

    #[test]
    fn a_limine_menu_of_another_system_stays() {
        let dir = temp_dir();
        let root = dir.path();
        let config = root.join("boot/EFI/limine/limine.conf");
        fs::create_dir_all(config.parent().expect("parent")).expect("mkdir");
        let theirs = root.join("boot/limine.conf");
        fs::write(&theirs, "/Another\n").expect("theirs");
        let manager = Limine::new(&config, None).with_root(root);
        assert_eq!(manager.spare_config(), None);
        manager
            .install_entries(&[entry("6.11.1")])
            .expect("install");
        let menu = fs::read_to_string(&config).expect("menu");
        assert!(!menu.contains(SPARE_COMMENT), "{menu}");
        remove_limine_config(&config).expect("removed");
        assert_eq!(fs::read_to_string(&theirs).expect("kept"), "/Another\n");
        // Its own menu at the root of the partition has no second place.
        assert_eq!(spare_of(&theirs), None);
        assert_eq!(
            spare_of(Path::new("/boot/efi/limine/limine.conf")),
            Some((
                PathBuf::from("/boot/efi/limine.conf"),
                "/limine/limine.conf".to_string()
            ))
        );
    }

    /// Without EFI variables, the hidden menu is shown until the changed
    /// kernel it starts has started.
    #[test]
    fn limine_shows_its_hidden_menu_for_a_changed_kernel() {
        let dir = temp_dir();
        let root = dir.path();
        let config = root.join("boot/limine/limine.conf");
        fs::create_dir_all(root.join("boot/limine")).expect("mkdir");
        let own = "timeout: 9\nquiet: yes\n";
        fs::write(&config, own).expect("limine.conf");
        let manager = || Limine::new(&config, None).with_root(root);
        let hidden = || manager().with_menu_hidden(true);
        let changed = |versions: &[&str]| -> Vec<String> {
            versions.iter().map(|v| (*v).to_string()).collect()
        };
        let read = || fs::read_to_string(&config).expect("config");
        let is_hidden = || {
            read().starts_with(&format!(
                "{SETTINGS_MARKER}\ntimeout: 1\nquiet: \
                 yes\n{SETTINGS_END_MARKER}\n{own}"
            ))
        };
        let entries = [entry("6.9.0"), entry("6.12.0")];

        // An older kernel that changed is not the one that starts.
        hidden()
            .show_until_started(&changed(&["6.9.0"]), "6.12.0")
            .expect("told");
        hidden().install_entries(&entries).expect("install");
        let before = read();
        assert!(is_hidden(), "{before}");

        hidden()
            .show_until_started(&changed(&["6.12.0"]), "6.12.0")
            .expect("told");
        hidden().install_entries(&entries).expect("install");
        let shown = read();
        assert!(
            shown.starts_with(&format!(
                "{SETTINGS_MARKER}\ntimeout: 5\nquiet: \
                 no\n{SETTINGS_END_MARKER}\n{own}"
            )),
            "{shown}"
        );
        // Nothing changed since, and it has not started yet.
        hidden()
            .show_until_started(&[], "6.12.0")
            .expect("told again");
        hidden().refresh().expect("refresh");
        assert_eq!(read(), shown);

        // Once it has, the file is as before.
        crate::limine::hide_menu(root).expect("hide");
        hidden().refresh().expect("refresh");
        assert_eq!(read(), before);

        // Removed before it started: the menu starts another one.
        hidden()
            .show_until_started(&changed(&["6.12.0"]), "6.12.0")
            .expect("told");
        hidden().show_until_started(&[], "6.9.0").expect("told");
        assert_eq!(crate::limine::menu_shown_for(root), None);

        // Not a menu that is shown anyway, with `tries = 0`, or when the
        // user chooses what starts.
        let mut without_tries = hidden();
        without_tries.trials = false;
        for limine in [manager(), without_tries] {
            limine
                .show_until_started(&changed(&["6.12.0"]), "6.12.0")
                .expect("told");
            assert_eq!(crate::limine::menu_shown_for(root), None);
        }
        fs::write(&config, "default_entry: 2\n").expect("limine.conf");
        hidden()
            .show_until_started(&changed(&["6.12.0"]), "6.12.0")
            .expect("told");
        assert_eq!(crate::limine::menu_shown_for(root), None);
    }

    #[test]
    fn limine_reads_paths_on_another_partition() {
        let entries = parse_limine_entries(
            "\n/Parlex 6.11.1\n    protocol: linux\n    path: \
             guid(1b2c):/vmlinuz-6.11.1#ab12\n    module_path: \
             guid(1b2c):/initramfs-6.11.1.img\n    cmdline: rw\n"
        );
        let first = entries.first().expect("an entry");
        assert_eq!(first.kernel, Path::new("/vmlinuz-6.11.1"));
        assert_eq!(first.initrd, Path::new("/initramfs-6.11.1.img"));
        assert_eq!(first.version, "6.11.1");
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
        let mgr = Limine::new(&config, None).with_root(dir.path());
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

    /// The names of the files in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn boot_counters_are_recognised() {
        assert_eq!(strip_boot_counter("zoios-6.12.1+3"), "zoios-6.12.1");
        assert_eq!(strip_boot_counter("zoios-6.12.1+0-3"), "zoios-6.12.1");
        assert_eq!(strip_boot_counter("zoios-6.12.1"), "zoios-6.12.1");
        // A `+` that is no counter stays.
        assert_eq!(strip_boot_counter("zoios-6.1.21-v8+"), "zoios-6.1.21-v8+");
        assert_eq!(strip_boot_counter("zoios-6.1+rc-1"), "zoios-6.1+rc-1");
        assert_eq!(
            counted_name("zoios-6.12.1", Some(3), "conf"),
            "zoios-6.12.1+3.conf"
        );
        assert_eq!(
            counted_name("zoios-6.12.1", None, "efi"),
            "zoios-6.12.1.efi"
        );
    }

    #[test]
    fn systemd_boot_counts_boots_of_new_entries() {
        let dir = temp_dir();
        let entries = dir.path().join("loader/entries");
        let mgr = SystemdBoot::new(&entries).as_loader(None);
        mgr.install_entries(&[entry("6.12.1")]).expect("install");
        assert_eq!(names_in(&entries), ["zoios-6.12.1+3.conf"]);

        // systemd-boot counted a try: the unchanged entry keeps its name.
        fs::rename(
            entries.join("zoios-6.12.1+3.conf"),
            entries.join("zoios-6.12.1+2-1.conf")
        )
        .expect("count a try");
        mgr.install_entries(&[entry("6.12.1")]).expect("again");
        assert_eq!(names_in(&entries), ["zoios-6.12.1+2-1.conf"]);

        // systemd-bless-boot blessed it: it stays blessed.
        fs::rename(
            entries.join("zoios-6.12.1+2-1.conf"),
            entries.join("zoios-6.12.1.conf")
        )
        .expect("bless");
        mgr.install_entries(&[entry("6.12.1"), entry("6.13.0")])
            .expect("a new kernel");
        assert_eq!(
            names_in(&entries),
            ["zoios-6.12.1.conf", "zoios-6.13.0+3.conf"]
        );

        // A changed entry (another command line) is tried afresh.
        let mut changed = entry("6.12.1");
        changed.cmdline = "quiet splash rw".to_string();
        mgr.install_entries(&[changed, entry("6.13.0")])
            .expect("changed");
        assert_eq!(
            names_in(&entries),
            ["zoios-6.12.1+3.conf", "zoios-6.13.0+3.conf"]
        );

        // Removing one finds it whatever its counter.
        mgr.remove_entry("6.13.0").expect("remove");
        assert_eq!(names_in(&entries), ["zoios-6.12.1+3.conf"]);
        let loader = fs::read_to_string(dir.path().join("loader/loader.conf"))
            .expect("loader.conf");
        assert_eq!(loader, "auto-firmware yes\n");
    }

    #[test]
    fn entries_of_kernels_that_are_gone_are_pruned() {
        let dir = temp_dir();
        let mgr = SystemdBoot::new(dir.path()).as_loader(None);
        fs::write(dir.path().join("custom.conf"), "foreign\n").expect("own");
        fs::write(dir.path().join("zoios-snapshot-4.conf"), "s\n")
            .expect("snapshot");
        mgr.install_entries(&[entry("6.11.1"), entry("6.12.1")])
            .expect("two kernels");
        fs::rename(
            dir.path().join("zoios-6.11.1+3.conf"),
            dir.path().join("zoios-6.11.1+0-3.conf")
        )
        .expect("given up");
        mgr.install_entries(&[entry("6.12.1")]).expect("one left");
        assert_eq!(
            names_in(dir.path()),
            [
                "custom.conf",
                "zoios-6.12.1+3.conf",
                "zoios-snapshot-4.conf"
            ]
        );
    }

    #[test]
    fn loader_conf_hides_the_menu_and_keeps_the_firmware_entry() {
        assert_eq!(
            loader_conf("default other\ntimeout 3\neditor no\n", Some(3), true),
            "default other\ntimeout menu-hidden\neditor no\nauto-firmware \
             yes\n"
        );
        // Shown again: back to a timeout.
        assert_eq!(
            loader_conf(
                "timeout menu-hidden\nauto-firmware yes\n",
                None,
                false
            ),
            "timeout 3\nauto-firmware yes\n"
        );
        assert_eq!(
            loader_conf("auto-firmware no\n", Some(5), false),
            "auto-firmware yes\ntimeout 5\n"
        );
        let config = crate::config::BootloaderConfig {
            menu: Some(crate::config::BootMenu::Hidden),
            tries: Some(0),
            ..Default::default()
        };
        let dir = temp_dir();
        SystemdBoot::new(dir.path().join("loader/entries"))
            .as_loader(Some(&config))
            .install_entries(&[entry("6.12.1")])
            .expect("install");
        assert_eq!(
            names_in(&dir.path().join("loader/entries")),
            ["zoios-6.12.1.conf"],
            "tries = 0 turns boot counting off"
        );
        let loader = fs::read_to_string(dir.path().join("loader/loader.conf"))
            .expect("loader.conf");
        assert_eq!(loader, "timeout menu-hidden\nauto-firmware yes\n");
    }

    /// A stand-in for grub-mkconfig's helpers: the root filesystem is
    /// btrfs, / its `@` subvolume.
    const FAKE_MKCONFIG_LIB: &str = r#"grub_probe=zoi_fake_probe
zoi_fake_probe() { echo /dev/vda2; }
prepare_grub_to_access_device() {
    echo "insmod part_gpt"
    echo "insmod btrfs"
    echo "set root='hd0,gpt2'"
    echo "search --no-floppy --fs-uuid --set=root b7d0-$1"
}
make_system_path_relative_to_its_root() { echo "/@$1"; }
"#;

    #[test]
    fn grub_finds_the_kernel_in_its_subvolume_and_honours_the_defaults() {
        let dir = temp_dir();
        let root = dir.path();
        let lib = root.join("lib");
        fs::create_dir_all(&lib).expect("lib");
        fs::write(lib.join("grub-mkconfig_lib"), FAKE_MKCONFIG_LIB)
            .expect("lib");
        let boot = root.join("boot");
        fs::create_dir_all(&boot).expect("boot");
        fs::write(boot.join("vmlinuz-6.12.1"), "k").expect("kernel");
        fs::write(boot.join("initramfs-6.12.1.img"), "i").expect("initrd");
        let entries = root.join("boot/loader/entries");
        let kernel = BootEntry {
            version: "6.12.1".to_string(),
            kernel: boot.join("vmlinuz-6.12.1"),
            initrd: boot.join("initramfs-6.12.1.img"),
            cmdline: "root=UUID=b7d0 rootflags=subvol=@ rw".to_string(),
            label: None
        };
        // Inside the system: under the root `/`, so the paths are the
        // temporary ones (as /boot/vmlinuz-x would be).
        let mgr = SystemdBoot::for_grub(Path::new("/"));
        let mgr = SystemdBoot {
            entries_dir: entries.clone(),
            ..mgr
        };
        mgr.install_entries(&[kernel]).expect("entry");
        let mut snapshot = snapshot_entry(7);
        snapshot.kernel = boot.join("vmlinuz-6.12.1");
        snapshot.initrd = boot.join("initramfs-6.12.1.img");
        mgr.install_snapshot_entries(&[snapshot]).expect("snapshot");

        // The boot state lives on the ESP (GRUB cannot write btrfs).
        let env = root.join("esp/EFI/zoi/grubenv");
        fs::create_dir_all(env.parent().expect("dir")).expect("esp");
        fs::write(&env, grubenv_with("", &[]).expect("block")).expect("env");
        let state = root.join("grub-boot-state");
        fs::write(&state, format!("ZOI_GRUBENV={}\n", env.display()))
            .expect("state");

        let script = grub_script()
            .replace(SYSTEMD_BOOT_ENTRIES, &entries.to_string_lossy())
            .replace(GRUB_BOOT_STATE, &state.to_string_lossy())
            .replace("/etc/os-release", "/nonexistent/os-release");
        let out = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .env("pkgdatadir", &lib)
            .env("GRUB_CMDLINE_LINUX", "rd.luks=0")
            .env("GRUB_CMDLINE_LINUX_DEFAULT", "quiet splash")
            .env("GRUB_GFXPAYLOAD_LINUX", "keep")
            .output()
            .expect("sh runs");
        let menu = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{menu}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let kernel = format!(
            "menuentry 'ZoiOS 6.12.1' --class gnu-linux --class gnu --class \
             os --class zoios $menuentry_id_option 'zoios-6.12.1' {{\n    \
             load_video\n    set gfxpayload=keep\n    insmod gzio\n    insmod \
             part_gpt\n    insmod btrfs\n    set root='hd0,gpt2'\n    search \
             --no-floppy --fs-uuid --set=root b7d0-/dev/vda2\n    linux \
             /@{boot}/vmlinuz-6.12.1 root=UUID=b7d0 rootflags=subvol=@ rw \
             rd.luks=0 quiet splash\n    initrd \
             /@{boot}/initramfs-6.12.1.img\n}}\n",
            boot = boot.display()
        );
        assert!(menu.contains(&kernel), "{menu}");
        // The snapshot gets GRUB_CMDLINE_LINUX, not the _DEFAULT ones.
        assert!(
            menu.contains(&format!(
                "        linux /@{}/vmlinuz-6.12.1 \
                 rootflags=subvol=@snapshots/7/snapshot ro rd.luks=0\n",
                boot.display()
            )),
            "{menu}"
        );
        // The boot state, found on its filesystem, before the entries.
        let state_at = menu
            .find(&format!(
                "set zoi_grubenv=\"(${{zoi_env_device}})/@{}\"",
                env.display()
            ))
            .expect("boot state");
        assert!(menu.contains("--set=zoi_env_device "), "{menu}");
        assert!(menu.contains("\nset zoi_env_device='hd0,gpt2'"), "{menu}");
        assert!(state_at < menu.find("menuentry").expect("entries"));
        for line in [
            "save_env -f \"${zoi_grubenv}\" boot_success boot_indeterminate",
            "set timeout_style=hidden",
            "load_env -f \"${zoi_grubenv}\" boot_success boot_indeterminate \
             menu_auto_hide",
            // The one-shot entry is read from, and cleared in, the same
            // file GRUB can write (not its own grubenv on btrfs).
            "load_env -f \"${zoi_grubenv}\" next_entry",
            "  set default=\"${next_entry}\"\n  set next_entry=\n  save_env \
             -f \"${zoi_grubenv}\" next_entry"
        ] {
            assert!(menu.contains(line), "{line}\n{menu}");
        }
        assert_eq!(menu.matches('{').count(), menu.matches('}').count());
        // The saved default comes from there too, with GRUB_DEFAULT=saved.
        assert!(!menu.contains("saved_entry"), "{menu}");
        let saved = Command::new("sh")
            .arg("-c")
            .arg(&script)
            .env("pkgdatadir", &lib)
            .env("GRUB_DEFAULT", "saved")
            .output()
            .expect("sh runs");
        let menu = String::from_utf8_lossy(&saved.stdout);
        assert!(
            menu.contains("load_env -f \"${zoi_grubenv}\" saved_entry"),
            "{menu}"
        );
    }

    #[test]
    fn kernel_versions_are_not_mistaken_for_entry_files() {
        assert!(!is_entry_file("6.12.1-1"));
        assert!(!is_entry_file("zoios-6.12.1-1"));
        assert!(is_entry_file("zoios-6.12.1-1.conf"));
        assert!(is_entry_file("zoios-6.12.1-1+3.EFI"));
    }

    /// Signing makes unified kernel images without `uki = true`.
    #[test]
    fn a_one_shot_systemd_boot_entry_is_the_one_there_is() {
        let dir = temp_dir();
        let images = Some(dir.path());
        let entry = |uki| systemd_boot_entry("zoios-6.12.1-1", uki, images);
        assert_eq!(entry(false), "zoios-6.12.1-1.conf");
        assert_eq!(entry(true), "zoios-6.12.1-1.efi");
        assert_eq!(
            systemd_boot_entry("zoios-snapshot-7", true, images),
            "zoios-snapshot-7.conf"
        );
        fs::write(dir.path().join("zoios-6.12.1-1+3.efi"), "image")
            .expect("image");
        assert_eq!(entry(false), "zoios-6.12.1-1.efi");
        assert_eq!(
            systemd_boot_entry("zoios-6.12.1-1.conf", true, images),
            "zoios-6.12.1-1.conf"
        );
    }

    #[test]
    fn a_one_shot_grub_entry_goes_where_grub_can_clear_it() {
        let dir = temp_dir();
        let root = dir.path();
        fs::create_dir_all(root.join("boot/grub")).expect("grub dir");
        let menu = "'zoios-6.12.1-1' 'zoios-6.11.0' 'zoios-snapshot-3'";
        fs::write(root.join("boot/grub/grub.cfg"), menu).expect("grub.cfg");
        // Without Zoi's boot state: GRUB's own grubenv.
        assert_eq!(grub_oneshot_env(root), root.join("boot/grub/grubenv"));

        // With it (btrfs /boot): the ESP's.
        let state = in_root(root, GRUB_BOOT_STATE);
        fs::create_dir_all(state.parent().expect("parent")).expect("etc");
        fs::write(
            &state,
            "# Written by Zoi\nZOI_GRUBENV=/boot/efi/EFI/zoi/grubenv\n"
        )
        .expect("state");
        let env = root.join("boot/efi/EFI/zoi/grubenv");
        assert_eq!(grub_oneshot_env(root), env);
        fs::create_dir_all(env.parent().expect("parent")).expect("esp");
        fs::write(
            &env,
            grubenv_with("", &[("boot_success", Some("1"))]).expect("env")
        )
        .expect("env");

        let config = crate::config::BootloaderConfig {
            boot_type: "grub2".to_string(),
            ..Default::default()
        };
        let done = boot_once(root, Some(&config), "6.12.1-1").expect("once");
        assert!(done.contains("'zoios-6.12.1-1'"), "{done}");
        let block = fs::read_to_string(&env).expect("env");
        assert_eq!(block.len(), 1024);
        assert!(block.contains("\nboot_success=1\n"), "{block}");
        assert!(block.contains("\nnext_entry=zoios-6.12.1-1\n"), "{block}");

        // An id is passed as it is.
        boot_once(root, Some(&config), "zoios-6.11.0").expect("id");
        let block = fs::read_to_string(&env).expect("env");
        assert!(block.contains("\nnext_entry=zoios-6.11.0\n"), "{block}");
        assert!(boot_once(root, Some(&config), "").is_err());

        // A snapshot is in its submenu, and one that is not there is an
        // error: GRUB would start the default.
        boot_once(root, Some(&config), "zoios-snapshot-3").expect("snapshot");
        let block = fs::read_to_string(&env).expect("env");
        let entry = "\nnext_entry=zoios-snapshots>zoios-snapshot-3\n";
        assert!(block.contains(entry), "{block}");
        assert!(boot_once(root, Some(&config), "6.13.0").is_err());
    }

    #[test]
    fn a_one_shot_grub_entry_is_looked_up_in_the_menu_in_use() {
        let dir = temp_dir();
        let root = dir.path();
        let config = crate::config::BootloaderConfig {
            boot_type: "grub2".to_string(),
            ..Default::default()
        };
        for (name, menu) in [
            ("boot/grub", "'zoios-6.11.0'"),
            ("boot/grub2", "'zoios-6.12.1-1'")
        ] {
            fs::create_dir_all(root.join(name)).expect("grub dir");
            fs::write(root.join(name).join("grub.cfg"), menu).expect("menu");
        }
        // The old menu in /boot/grub is not in use.
        boot_once(root, Some(&config), "6.12.1-1").expect("listed");
        assert!(root.join("boot/grub2/grubenv").exists());
        assert!(!root.join("boot/grub/grubenv").exists());
        assert!(boot_once(root, Some(&config), "6.11.0").is_err());

        // Without a menu, a directory is not GRUB's in use.
        fs::remove_file(root.join("boot/grub2/grub.cfg")).expect("remove");
        assert_eq!(grub_oneshot_env(root), root.join("boot/grub/grubenv"));
        boot_once(root, Some(&config), "6.11.0").expect("listed");
    }

    #[test]
    fn grub_environment_blocks_are_edited_in_place() {
        let block =
            grubenv_with("", &[("menu_auto_hide", Some("1"))]).expect("fits");
        assert_eq!(block.len(), 1024);
        assert!(
            block
                .starts_with("# GRUB Environment Block\nmenu_auto_hide=1\n###")
        );
        let block = grubenv_with(
            &block.replace(
                "menu_auto_hide=1\n",
                "saved_entry=x\nmenu_auto_hide=1\n"
            ),
            &[("menu_auto_hide", None), ("boot_success", Some("1"))]
        )
        .expect("fits");
        assert!(block.starts_with(
            "# GRUB Environment Block\nsaved_entry=x\nboot_success=1\n#"
        ));
        assert!(grubenv_with("", &[("x", Some(&"y".repeat(1024)))]).is_none());
    }

    #[test]
    fn grub_keeps_its_boot_state_where_it_can_write() {
        assert!(grub_writable_filesystem("ext4", "/dev/vda2"));
        assert!(grub_writable_filesystem("vfat", "/dev/nvme0n1p1"));
        assert!(!grub_writable_filesystem("btrfs", "/dev/vda2"));
        assert!(!grub_writable_filesystem("ext4", "/dev/mapper/root"));
        assert!(!grub_writable_filesystem("xfs", "/dev/md127"));

        let dir = temp_dir();
        let grub = dir.path().join("boot/grub");
        let esp = dir.path().join("boot/efi");
        fs::create_dir_all(&esp).expect("esp");
        assert_eq!(
            grub_state_env(&grub, Some(&esp), |_| true),
            Some(grub.join("grubenv"))
        );
        assert_eq!(
            grub_state_env(&grub, Some(&esp), |d| d == esp.as_path()),
            Some(esp.join("EFI/zoi/grubenv"))
        );
        assert_eq!(grub_state_env(&grub, None, |d| d == esp.as_path()), None);
    }

    #[test]
    fn grub_boot_state_is_set_up_and_marked_by_a_unit() {
        let dir = temp_dir();
        let root = dir.path();
        let grub = root.join("boot/grub");
        fs::create_dir_all(&grub).expect("grub");
        // The temporary directory is a filesystem GRUB writes (tmpfs or a
        // disk), or not; either way the state goes where it can.
        let Some(env) =
            install_grub_boot_state(root, &grub, None, true).expect("set up")
        else {
            return;
        };
        let host_env = root.join(env.strip_prefix("/").expect("absolute"));
        let block = fs::read_to_string(&host_env).expect("grubenv");
        assert!(block.contains("\nmenu_auto_hide=1\n"), "{block}");
        assert_eq!(block.len(), 1024);
        let state =
            fs::read_to_string(in_root(root, GRUB_BOOT_STATE)).expect("state");
        assert!(state.contains(&format!("ZOI_GRUBENV={}\n", env.display())));
        let unit = root.join("etc/systemd/system").join(GRUB_BOOT_SUCCESS_UNIT);
        let text = fs::read_to_string(&unit).expect("unit");
        assert!(text.contains(
            "ExecStart=/usr/bin/env ${ZOI_GRUB_EDITENV} ${ZOI_GRUBENV} set \
             boot_success=1 boot_indeterminate=0\n"
        ));
        // Each setting is on a line of its own.
        assert!(!text.contains('\\'), "{text}");
        for line in ["[Service]", "Type=oneshot", "[Install]"] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        assert!(
            root.join("etc/systemd/system/multi-user.target.wants")
                .join(GRUB_BOOT_SUCCESS_UNIT)
                .is_symlink()
        );
        // Shown again: the variable goes, the rest of the block stays.
        install_grub_boot_state(root, &grub, None, false).expect("visible");
        let block = fs::read_to_string(&host_env).expect("grubenv");
        assert!(!block.contains("menu_auto_hide"), "{block}");
    }

    #[test]
    fn units_older_versions_split_are_mended() {
        let dir = temp_dir();
        let units = dir.path().join("etc/systemd/system");
        fs::create_dir_all(&units).expect("mkdir");
        let tpm2 = units.join(TPM2_ENROLL_UNIT);
        fs::write(
            &tpm2,
            [
                "[Unit]",
                "ConditionSecurity=uefi-secureboot\\",
                "         nConditionPathExists=/key",
                "After=local-fs.target",
                "\\",
                "         n[Service]",
                "Type=oneshot",
                ""
            ]
            .join("\n")
        )
        .expect("unit");
        // A line continued on purpose stays.
        let grub = units.join(GRUB_BOOT_SUCCESS_UNIT);
        let own = ["[Service]", "ExecStart=/bin/a \\", "  b", ""].join("\n");
        fs::write(&grub, &own).expect("unit");

        assert_eq!(mend_units(dir.path()).expect("mend"), [TPM2_ENROLL_UNIT]);
        assert_eq!(
            fs::read_to_string(&tpm2).expect("unit"),
            [
                "[Unit]",
                "ConditionSecurity=uefi-secureboot",
                "ConditionPathExists=/key",
                "After=local-fs.target",
                "",
                "[Service]",
                "Type=oneshot",
                ""
            ]
            .join("\n")
        );
        assert_eq!(fs::read_to_string(&grub).expect("unit"), own);
        let again: [&str; 0] = [];
        assert_eq!(mend_units(dir.path()).expect("again"), again);
    }

    #[test]
    fn grubs_firmware_setup_entry_stays_enabled() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir();
        for script in ["00_header", "10_linux", "30_uefi-firmware", "41_custom"]
        {
            let path = dir.path().join(script);
            fs::write(&path, "#!/bin/sh\n").expect("script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        disable_grub_linux_script(dir.path()).expect("disable");
        for (script, executable) in [
            ("00_header", true),
            ("10_linux", false),
            ("30_uefi-firmware", true),
            ("41_custom", true)
        ] {
            let mode = fs::metadata(dir.path().join(script))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111 != 0, executable, "{script}");
        }
    }
}
