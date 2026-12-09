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
}

/// `systemd-boot` (formerly systemd-bootctl).
///
/// One `.conf` file per kernel in `/boot/loader/entries`, which is what
/// `bootctl` itself does and what `systemctl reboot --boot-loader-entry=`
/// understands.
pub struct SystemdBoot {
    /// Entries directory.
    entries_dir: PathBuf
}

impl SystemdBoot {
    /// Creates a manager writing into `entries_dir` (e.g.
    /// `/boot/loader/entries`).
    pub fn new(entries_dir: impl Into<PathBuf>) -> Self {
        Self {
            entries_dir: entries_dir.into()
        }
    }

    /// Finds the existing `systemd-boot` installation.
    ///
    /// The ESP is not always mounted at `/boot`. Fedora with a separate `/boot`
    /// partition mounts it at `/boot`, but a layout that keeps the whole ESP
    /// elsewhere mounts it at `/efi`. Probing both means the entries land on
    /// the filesystem the firmware actually reads rather than being
    /// silently written somewhere the bootloader never looks.
    pub fn detect() -> Option<Self> {
        for esp in ["/boot", DEFAULT_EFI_DIR, "/efi"] {
            let entries = Path::new(esp).join("loader/entries");
            if entries.is_dir() {
                return Some(Self::new(entries));
            }
        }
        None
    }
}

impl BootloaderManager for SystemdBoot {
    fn name(&self) -> &'static str {
        "systemd-boot"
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
                "title {title}\nversion {}\nlinux {}\ninitrd {}\noptions{}\n",
                entry.version,
                path_on_its_filesystem(&entry.kernel).display(),
                path_on_its_filesystem(&entry.initrd).display(),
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
}

/// `path` as the bootloader reading its filesystem sees it: from the root of
/// the filesystem the file is on. With the ESP mounted at `/boot`,
/// `/boot/vmlinuz-x` is `/vmlinuz-x` (systemd-boot, or GRUB with a separate
/// `/boot`); with `/boot` on the root filesystem it stays `/boot/vmlinuz-x`;
/// for a system being installed under `/mnt` with its ESP at `/mnt/boot`, it
/// is `/vmlinuz-x` as well. A path that cannot be examined is kept as is.
#[must_use]
pub fn path_on_its_filesystem(path: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;

    let Ok(dev) = fs::metadata(path).map(|m| m.dev()) else {
        return path.to_path_buf();
    };
    // The highest directory above `path` still on the same filesystem is
    // where that filesystem is mounted.
    let mut mount = path;
    while let Some(parent) = mount.parent() {
        match fs::metadata(parent) {
            Ok(meta) if meta.dev() == dev => mount = parent,
            _ => break
        }
    }
    match path.strip_prefix(mount) {
        Ok(rest) => Path::new("/").join(rest),
        Err(_) => path.to_path_buf()
    }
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
        "    version=$(sed -n 's/^version //p' \"$entry\" | head -n 1)",
        "    kernel=$(sed -n 's/^linux //p' \"$entry\" | head -n 1)",
        "    initrd=$(sed -n 's/^initrd //p' \"$entry\" | head -n 1)",
        "    options=$(sed -n 's/^options //p' \"$entry\" | head -n 1)",
        "    [ -n \"$kernel\" ] || continue",
        "    echo \"menuentry '$name $version' --class gnu-linux --class gnu \
         --class os --class zoios {\"",
        "    echo \"    linux $kernel $options\"",
        "    [ -z \"$initrd\" ] || echo \"    initrd $initrd\"",
        "    echo \"}\"",
        "done",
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
    /// Directory holding `grub.d` scripts.
    grub_d_dir: PathBuf,
    /// Path `grub-mkconfig` writes to.
    config_path: PathBuf
}

impl Grub2 {
    /// Creates a manager writing a script into `grub_d_dir`.
    ///
    /// Defaults match Fedora and Arch respectively, and are probed by
    /// [`Grub2::detect`] so the common case needs no configuration.
    pub fn new(
        grub_d_dir: impl Into<PathBuf>,
        config_path: impl Into<PathBuf>
    ) -> Self {
        Self {
            grub_d_dir: grub_d_dir.into(),
            config_path: config_path.into()
        }
    }

    /// Finds an existing GRUB installation.
    ///
    /// `/etc/grub.d` is used as the primary signal because it exists as soon as
    /// the grub2 package is installed, whereas `grub.cfg` only appears after
    /// the first `grub-mkconfig`.
    pub fn detect() -> Option<Self> {
        let config_path = ["/boot/grub2/grub.cfg", "/boot/grub/grub.cfg"]
            .into_iter()
            .find(|p| Path::new(p).exists())?;

        let grub_d_dir = if Path::new("/etc/grub.d").is_dir() {
            "/etc/grub.d"
        } else if Path::new("/etc/default/grub.d").is_dir() {
            "/etc/default/grub.d"
        } else {
            // `/etc/default` is where a distro that split the scripts keeps
            // them; the snippets land in the same directory.
            "/etc/default"
        };

        Some(Self::new(grub_d_dir, config_path))
    }

    /// Writes the enumeration script and regenerates the config.
    fn regenerate(&self) -> Result<()> {
        let script_path = self.grub_d_dir.join(GRUB_SCRIPT_NAME);
        let script = grub_script();

        fs::create_dir_all(&self.grub_d_dir).with_context(|| {
            format!("Failed to create {}", self.grub_d_dir.display())
        })?;
        write_if_changed(&script_path, &script)?;
        make_executable(&script_path)?;
        disable_grub_linux_script(&self.grub_d_dir)?;

        let status = Command::new("grub-mkconfig")
            .arg("-o")
            .arg(&self.config_path)
            .status()
            .with_context(|| {
                "Failed to run grub-mkconfig. Is the grub2 package installed \
                 in this system?"
            })?;

        if !status.success() {
            bail!("grub-mkconfig exited with a failure status");
        }

        Ok(())
    }
}

impl BootloaderManager for Grub2 {
    fn name(&self) -> &'static str {
        "grub2"
    }

    fn install_entries(&self, entries: &[BootEntry]) -> Result<Vec<String>> {
        // GRUB reads the systemd-boot style files, so they become the
        // interchange format between the two backends. That way a machine can
        // switch bootloader and the kernel list is unchanged.
        let manager = SystemdBoot::new(SYSTEMD_BOOT_ENTRIES);
        let installed = manager.install_entries(entries)?;

        self.regenerate()?;

        Ok(installed)
    }

    fn remove_entry(&self, version: &str) -> Result<()> {
        SystemdBoot::new(SYSTEMD_BOOT_ENTRIES).remove_entry(version)?;
        // The script enumerates from disk, so removing the source file is
        // enough. Regenerating keeps an already-written grub.cfg in sync.
        self.regenerate()
    }
}

/// Limine (BIOS and UEFI).
///
/// Its configuration is one `limine.conf`, on a FAT filesystem (the only kind
/// Limine reads besides ISO 9660), with a `/Title` block per entry. Zoi
/// rewrites the entries after its marker and keeps everything before it.
pub struct Limine {
    /// Path to `limine.conf` (see [`Limine::CONFIG_PATHS`]).
    config_path: PathBuf,
    /// Seconds the menu waits, written unless the file already sets it.
    timeout: Option<u32>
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

    /// Creates a manager writing `config_path`.
    pub fn new(config_path: impl Into<PathBuf>, timeout: Option<u32>) -> Self {
        Self {
            config_path: config_path.into(),
            timeout
        }
    }

    /// Finds an existing Limine installation by its config file.
    pub fn detect() -> Option<Self> {
        Self::CONFIG_PATHS
            .iter()
            .find(|p| Path::new(p).is_file())
            .map(|p| Self::new(*p, None))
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
        let mut out = String::new();
        for line in existing.lines() {
            if line.trim() == ZOI_MARKER {
                break;
            }
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    /// Writes the config with `entries` after the marker.
    fn write_config(&self, entries: &[BootEntry]) -> Result<()> {
        use std::fmt::Write as _;

        let mut config = self.preserved_preamble();
        // Global options must come before the first entry.
        if !config
            .lines()
            .any(|l| l.trim_start().starts_with("timeout:"))
            && let Some(timeout) = self.timeout
        {
            let _ = writeln!(config, "timeout: {timeout}");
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
                path_on_its_filesystem(&entry.kernel).display(),
                path_on_its_filesystem(&entry.initrd).display()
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

        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_if_changed(&self.config_path, &config)
    }
}

/// Marker delimiting the block Limine entries live in inside `limine.conf`.
const ZOI_MARKER: &str = "# --- Zoi entries (managed) ---";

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
    let Some((_, managed)) = content.split_once(ZOI_MARKER) else {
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
        let path =
            || PathBuf::from(value.strip_prefix("boot():").unwrap_or(value));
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
    if let Some(name) = preferred
        && !name.is_empty()
    {
        return match name {
            "systemd-boot" | "systemd_boot" | "bootctl" => Ok(Box::new(
                SystemdBoot::detect()
                    .unwrap_or_else(|| SystemdBoot::new(SYSTEMD_BOOT_ENTRIES))
            )),
            "grub2" | "grub" => Grub2::detect()
                .map(|m| Box::new(m) as Box<dyn BootloaderManager>)
                .ok_or_else(|| {
                    anyhow!(
                        "system.lua requests the grub2 bootloader, but no \
                         GRUB installation was found. Is the grub2 package \
                         installed?"
                    )
                }),
            "limine" => Limine::detect()
                .map(|m| Box::new(m) as Box<dyn BootloaderManager>)
                .or_else(|| {
                    // No config yet: a `system.lua` that names limine is a
                    // clear enough statement of intent to start one.
                    Some(
                        Box::new(Limine::new("/boot/limine/limine.conf", None))
                            as Box<dyn BootloaderManager>
                    )
                })
                .ok_or_else(|| {
                    anyhow!(
                        "system.lua requests the limine bootloader, but no \
                         Limine installation was found. Is the limine package \
                         installed?"
                    )
                }),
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
    if let Some(systemd_boot) = SystemdBoot::detect() {
        return Ok(Box::new(systemd_boot));
    }

    if let Some(grub) = Grub2::detect() {
        return Ok(Box::new(grub));
    }

    if let Some(limine) = Limine::detect() {
        return Ok(Box::new(limine));
    }

    bail!(
        "No supported bootloader found. Install systemd-boot, grub2 or \
         limine, or set bootloader.type in system.lua."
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

        let mgr = Limine::new(&config, Some(9));
        mgr.install_entries(&[entry("6.11.1")]).expect("install");

        let content = fs::read_to_string(&config).expect("config");
        assert!(
            content.contains("wallpaper: boot():/bg.png"),
            "user settings must survive: {content}"
        );
        assert!(content.contains("/Windows"), "hand-written entries survive");
        assert!(!content.contains("6.9.0"), "old Zoi entries are replaced");
        // The administrator's timeout wins over the config default.
        assert!(content.contains("timeout: 3"), "{content}");
        assert!(!content.contains("timeout: 9"));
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
