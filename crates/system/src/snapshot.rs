//! Btrfs snapshots of the root subvolume, for rolling a `ZoiOS` system back
//! as a whole (like snapper with zypper on openSUSE).
//!
//! Parlex installs put `/` on the btrfs subvolume `@` and mount `@snapshots`
//! at `/.snapshots`. Before `zoi system apply`, a rollback, and (depending
//! on the `snapshots` setting) system-scope installs, updates and removals,
//! Zoi takes a read-only snapshot of `/` into
//! `/.snapshots/<number>/snapshot`, with what it was taken for in
//! `/.snapshots/<number>/info.json`.
//!
//! Every kept snapshot gets a boot entry (kernel parameter
//! `rootflags=subvol=@snapshots/<number>/snapshot`), so a system that no
//! longer boots can be started from a snapshot in the boot menu. Rolling
//! back to a snapshot (`zoi system snapshot rollback`) makes a writable
//! snapshot of the chosen one and exchanges it with the root subvolume
//! (`@`) in one step, so there is a root to boot at every moment. It takes
//! effect at the next boot, and works from a booted snapshot too.
//!
//! Snapshots keep the `SELinux` labels of the system they hold: nothing in
//! them is ever labelled again.
//!
//! Nothing here runs on a root that is not btrfs, without a `/.snapshots`
//! subvolume, or while Zoi works on another root (`--root`, a distro
//! build): see [`SnapshotManager::detect`].
//!
//! Everything that needs root or a btrfs filesystem goes through a
//! [`CommandRunner`], so the flows can be tested without either.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zoi_core::types::SnapshotPolicy;

use crate::boot::SnapshotBootEntry;
use crate::kernel::{BootSettings, KernelImage};
use crate::snapshot_menu::{self, SavedMenu};
pub use crate::snapshot_menu::{MenuKind, SnapshotImage};

/// Where the snapshots subvolume is mounted on a running system.
pub const SNAPSHOTS_DIR: &str = "/.snapshots";

/// A snapshot's record, inside its numbered directory.
const INFO_FILE: &str = "info.json";

/// The snapshot subvolume itself, inside its numbered directory.
const SNAPSHOT_SUBVOLUME: &str = "snapshot";

/// Old root subvolumes a rollback moved aside, deleted once the system no
/// longer runs from them (in [`SNAPSHOTS_DIR`]).
const PENDING_FILE: &str = "zoi-pending-delete.json";

/// The highest number a snapshot ever had (in [`SNAPSHOTS_DIR`]), so that a
/// deleted one's number, which a generation may name, is not used again.
const LAST_NUMBER_FILE: &str = "zoi-last-number";

/// Locked while snapshots are changed (in [`SNAPSHOTS_DIR`], which can be
/// written to when the system runs from a read-only snapshot as well).
const LOCK_FILE: &str = ".zoi-lock";

/// There from a rollback until the restored system wrote its boot files (in
/// [`SNAPSHOTS_DIR`], which the old and the new root share).
const RESYNC_FILE: &str = "zoi-boot-resync";

/// What `systemd-volatile-root` is told to put a layer in memory over `/`,
/// which takes all changes and is gone at the next start.
const OVERLAY_PARAMETER: &str = "systemd.volatile=overlay";

/// The unit that tells of a booted snapshot (`zoi system snapshot notice`),
/// inside a root. The Zoi that runs in a booted snapshot is the snapshot's
/// own: one that has this unit knows its `/` below such a layer.
const NOTICE_UNIT: &str = "usr/lib/systemd/system/zoi-snapshot-notice.service";

/// What the name of a root subvolume that a rollback replaces gets, followed
/// by the number of its snapshot.
const OLD_ROOT: &str = ".zoi-old-";

/// How many snapshots are kept when they are deleted to free space.
const KEPT_FOR_SPACE: usize = 2;

/// The longest wait for btrfs to free the space of a deleted snapshot, in
/// seconds.
const FREE_TIMEOUT: &str = "60";

/// Where the top-level subvolume is mounted while a rollback replaces the
/// root subvolume.
const TOP_LEVEL_MOUNT: &str = "/run/zoi/btrfs-top";

/// What a command printed, and whether it succeeded.
#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    /// Whether it exited successfully.
    pub success: bool,
    /// Its standard output.
    pub stdout: String,
    /// Its standard error.
    pub stderr: String
}

/// What snapshots need the system for: the commands `btrfs`, `mount`,
/// `umount` and `timeout`, and what has none.
pub trait CommandRunner {
    /// Runs `program` with `args` and waits for it.
    ///
    /// # Errors
    ///
    /// Returns an error if the program cannot be started.
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput>;

    /// Gives `a` the name of `b` and `b` that of `a`, in one step.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be exchanged; nothing changed then.
    fn exchange(&self, a: &Path, b: &Path) -> Result<()>;

    /// The bytes free, and all bytes, of the filesystem `path` is on.
    ///
    /// # Errors
    ///
    /// Returns an error if the system cannot tell.
    fn space(&self, path: &Path) -> Result<(u64, u64)>;

    /// Makes `kernels` the boot menu of the system under `root`, the newest
    /// being the default. Returns what is worth telling.
    ///
    /// # Errors
    ///
    /// Returns an error if the menu cannot be written.
    fn write_menu(
        &self,
        root: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage]
    ) -> Result<Vec<String>>;

    /// Where the boot menu of the running system is, with `/boot` on a
    /// partition of its own or not (`separate_boot`).
    ///
    /// # Errors
    ///
    /// Returns an error if Zoi cannot write it.
    fn menu_kind(
        &self,
        separate_boot: bool,
        boot: &BootSettings
    ) -> Result<MenuKind>;

    /// Makes `entries` the snapshots in the boot menu of the system under
    /// `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be written.
    fn write_entries(
        &self,
        root: &Path,
        boot: &BootSettings,
        entries: &[SnapshotBootEntry]
    ) -> Result<()>;

    /// Writes the GRUB menu of the system under `root`: its `kernels` (none
    /// leaves those listed) and the snapshots `entries`. Returns what is
    /// worth telling.
    ///
    /// # Errors
    ///
    /// Returns an error if the menu cannot be written.
    fn write_grub(
        &self,
        root: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage],
        entries: &[SnapshotBootEntry]
    ) -> Result<Vec<String>>;

    /// Builds the unified kernel image that starts a snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be built; none is left then.
    fn write_image(
        &self,
        boot: &BootSettings,
        image: &SnapshotImage
    ) -> Result<()>;

    /// Deletes the unified kernel image of snapshot `number`, if it has one.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be deleted.
    fn remove_image(&self, boot: &BootSettings, number: u32) -> Result<()>;

    /// Builds GRUB's signed image with a menu of `kernels` (none leaves
    /// those listed) and the snapshots' images, for the system under `root`.
    /// The one there is was built by the system under `built_by`. Returns
    /// what is worth telling.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be built.
    fn write_embedded(
        &self,
        root: &Path,
        built_by: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage]
    ) -> Result<Vec<String>>;
}

/// Runs commands on the real system.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .with_context(|| {
                format!(
                    "Failed to run {program}{}",
                    if program == "btrfs" {
                        " (is btrfs-progs installed?)"
                    } else {
                        ""
                    }
                )
            })?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned()
        })
    }

    fn exchange(&self, a: &Path, b: &Path) -> Result<()> {
        exchange(a, b).with_context(|| {
            format!("Failed to exchange {} and {}", a.display(), b.display())
        })
    }

    #[cfg(unix)]
    fn space(&self, path: &Path) -> Result<(u64, u64)> {
        let stat = nix::sys::statvfs::statvfs(path)?;
        // The types differ between the systems.
        #[allow(clippy::useless_conversion)]
        let (free, all, size) = (
            u64::from(stat.blocks_available()),
            u64::from(stat.blocks()),
            u64::from(stat.fragment_size())
        );
        Ok((free.saturating_mul(size), all.saturating_mul(size)))
    }

    #[cfg(not(unix))]
    fn space(&self, path: &Path) -> Result<(u64, u64)> {
        bail!("cannot tell the space of {}", path.display())
    }

    fn write_menu(
        &self,
        root: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage]
    ) -> Result<Vec<String>> {
        snapshot_menu::outcome(crate::kernel::write_menu_of(
            root, boot, kernels
        )?)
    }

    fn menu_kind(
        &self,
        separate_boot: bool,
        boot: &BootSettings
    ) -> Result<MenuKind> {
        snapshot_menu::kind(separate_boot, boot)
    }

    fn write_entries(
        &self,
        root: &Path,
        boot: &BootSettings,
        entries: &[SnapshotBootEntry]
    ) -> Result<()> {
        snapshot_menu::write_entries(root, boot, entries)
    }

    fn write_grub(
        &self,
        root: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage],
        entries: &[SnapshotBootEntry]
    ) -> Result<Vec<String>> {
        snapshot_menu::write_grub(root, boot, kernels, entries)
    }

    fn write_image(
        &self,
        boot: &BootSettings,
        image: &SnapshotImage
    ) -> Result<()> {
        snapshot_menu::write_image(Path::new("/"), boot, image)
    }

    fn remove_image(&self, boot: &BootSettings, number: u32) -> Result<()> {
        snapshot_menu::remove_image(Path::new("/"), boot, number)
    }

    fn write_embedded(
        &self,
        root: &Path,
        built_by: &Path,
        boot: &BootSettings,
        kernels: &[KernelImage]
    ) -> Result<Vec<String>> {
        snapshot_menu::write_embedded(root, built_by, boot, kernels)
    }
}

/// Exchanges the names of `a` and `b` (`renameat2`).
#[cfg(target_os = "linux")]
fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    use nix::libc;

    /// `RENAME_EXCHANGE`, which not every libc names.
    const RENAME_EXCHANGE: libc::c_uint = 2;

    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid C strings that outlive the call, which
    // only reads them.
    let done = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            RENAME_EXCHANGE
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Exchanging two names is only needed with btrfs, on Linux.
#[cfg(not(target_os = "linux"))]
fn exchange(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Runs `program args` and fails with its error output when it fails.
fn run_checked(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[String]
) -> Result<String> {
    let output = runner.run(program, args)?;
    if output.success {
        Ok(output.stdout)
    } else {
        Err(anyhow!(
            "'{program} {}' failed: {}",
            args.join(" "),
            output.stderr.trim()
        ))
    }
}

/// `path` as a command argument.
fn arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What a snapshot was taken for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotKind {
    /// Automatically, before a change to the system.
    Pre,
    /// On request (`zoi system snapshot create`).
    Manual,
    /// Of the root a rollback replaced, so the rollback can be undone.
    PreRollback
}

impl SnapshotKind {
    /// Its name, as `zoi system snapshot list` shows it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pre => "pre",
            Self::Manual => "manual",
            Self::PreRollback => "pre-rollback"
        }
    }
}

/// A snapshot's record (`/.snapshots/<number>/info.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    /// Its number, which is also its directory's name.
    pub number: u32,
    /// When it was taken.
    pub created_at: Timestamp,
    /// What it was taken for.
    pub kind: SnapshotKind,
    /// What was about to happen (`zoi system apply`, `zoi update`, ...).
    pub description: String,
    /// The generation recorded by the change it was taken before, when
    /// that change recorded one (`zoi system apply`). The snapshot is the
    /// system as it was before that generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    /// The package transactions of the change it was taken before, oldest
    /// first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transactions: Vec<String>,
    /// The newest kernel installed when it was taken: its boot entry boots
    /// that kernel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// Whether it is exempt from pruning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Whether the change it was taken before was of what the system starts
    /// with ([`is_important`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub important: bool
}

impl SnapshotInfo {
    /// The limit it counts against.
    fn class(&self) -> Class {
        if self.kind == SnapshotKind::Manual {
            Class::Manual
        } else if self.important {
            Class::Important
        } else {
            Class::Normal
        }
    }
}

/// The snapshots that are counted together, in the order they are deleted
/// in to free space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    /// Taken before any other change.
    Normal,
    /// Taken before a change of what the system starts with.
    Important,
    /// Taken on request: these are not counted.
    Manual
}

/// Whether a change of `packages` and their `files` is one of what the
/// system starts with: a kernel, firmware, what goes into an initramfs, a
/// bootloader, or a package that needs a restart to take effect.
#[must_use]
pub fn is_important(packages: &[String], files: &[String]) -> bool {
    !crate::reboot::RebootNeed::of(packages, files).is_empty()
        || crate::kernel::transaction_touched_initramfs_inputs(files)
        || crate::secure_boot::transaction_touched_boot_binaries(files)
}

/// What changes the system, for deciding whether to snapshot before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `zoi system apply`.
    Apply,
    /// `zoi system rollback`.
    Rollback,
    /// A system-scope install.
    Install,
    /// A system-scope update or upgrade.
    Update,
    /// A system-scope uninstall.
    Uninstall
}

/// Whether `policy` takes a snapshot before `trigger`.
#[must_use]
pub fn policy_allows(policy: SnapshotPolicy, trigger: Trigger) -> bool {
    match policy {
        SnapshotPolicy::Off => false,
        SnapshotPolicy::ApplyOnly => {
            matches!(trigger, Trigger::Apply | Trigger::Rollback)
        }
        SnapshotPolicy::Upgrades => matches!(
            trigger,
            Trigger::Apply | Trigger::Rollback | Trigger::Update
        ),
        SnapshotPolicy::Auto => true
    }
}

/// Where the running system's root and snapshots are on btrfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtrfsLayout {
    /// The block device holding the filesystem (`/dev/mapper/root`).
    pub device: String,
    /// The subvolume mounted at `/`, from the top-level subvolume and
    /// without a leading `/` (`@`, or `@snapshots/3/snapshot` when booted
    /// into a snapshot); empty when `/` is the top-level subvolume.
    pub root_subvolume: String,
    /// The subvolume mounted at `/.snapshots` (`@snapshots`).
    pub snapshots_subvolume: String,
    /// Whether `/boot` is a filesystem of its own (the EFI partition, with
    /// systemd-boot and Limine), and so in no snapshot.
    pub separate_boot: bool,
    /// Where FAT filesystems are mounted: the EFI partition is one.
    pub fat_mounts: Vec<PathBuf>
}

/// One line of `/proc/self/mountinfo`: mount point, subvolume (`root`),
/// filesystem type and source.
struct MountLine {
    /// The mount point.
    mount_point: String,
    /// The path inside the filesystem that is mounted.
    root: String,
    /// The filesystem type.
    fs_type: String,
    /// The mount source (the device).
    source: String
}

/// Undoes mountinfo's octal escapes (`\040` for a space).
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'\\'
            && let Some(code) = bytes.get(i + 1..i + 4)
            && code.iter().all(|c| (b'0'..=b'7').contains(c))
            && let Ok(text) = std::str::from_utf8(code)
            && let Ok(value) = u8::from_str_radix(text, 8)
        {
            out.push(value);
            i += 4;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses one line of `/proc/self/mountinfo`.
fn parse_mount_line(line: &str) -> Option<MountLine> {
    let (left, right) = line.split_once(" - ")?;
    let fields: Vec<&str> = left.split_whitespace().collect();
    let mut rest = right.split_whitespace();
    Some(MountLine {
        root: unescape_mountinfo(fields.get(3)?),
        mount_point: unescape_mountinfo(fields.get(4)?),
        fs_type: rest.next()?.to_string(),
        source: unescape_mountinfo(rest.next()?)
    })
}

impl BtrfsLayout {
    /// The layout `mountinfo` (the text of `/proc/self/mountinfo`)
    /// describes: `None` unless `/` and `/.snapshots` are both btrfs
    /// subvolumes of the same filesystem, or `/` is a throw-away layer over
    /// a snapshot, which only the kernel's command line `cmdline` names.
    #[must_use]
    pub fn from_mountinfo(mountinfo: &str, cmdline: &str) -> Option<Self> {
        Self::mounted_at(mountinfo, cmdline, Path::new("/"))
    }

    /// [`Self::from_mountinfo`] for the system mounted at `target`, a path
    /// without links.
    fn mounted_at(
        mountinfo: &str,
        cmdline: &str,
        target: &Path
    ) -> Option<Self> {
        let mounts: Vec<MountLine> =
            mountinfo.lines().filter_map(parse_mount_line).collect();
        // The last mount on a mount point is the one in effect.
        let find = |point: &str| {
            let point = target.join(point.trim_start_matches('/'));
            mounts
                .iter()
                .rev()
                .find(|m| Path::new(&m.mount_point) == point)
        };
        let root = find("/")?;
        let snapshots = find(SNAPSHOTS_DIR)?;
        if snapshots.fs_type != "btrfs" {
            return None;
        }
        let subvolume = |m: &MountLine| m.root.trim_matches('/').to_string();
        let snapshots_subvolume = subvolume(snapshots);
        if snapshots_subvolume.is_empty() {
            return None;
        }
        let root_subvolume = match root.fs_type.as_str() {
            "btrfs" if root.source == snapshots.source => subvolume(root),
            // A live system has an overlay too, but not over a snapshot.
            "overlay" => overlaid_subvolume(cmdline).filter(|name| {
                name.strip_prefix(&snapshots_subvolume)
                    .is_some_and(|rest| rest.starts_with('/'))
            })?,
            _ => return None
        };
        Some(Self {
            device: snapshots.source.clone(),
            root_subvolume,
            snapshots_subvolume,
            separate_boot: find("/boot").is_some(),
            fat_mounts: mounts
                .iter()
                .filter(|m| m.fs_type == "vfat")
                .map(|m| PathBuf::from(&m.mount_point))
                .collect()
        })
    }

    /// The running system's layout, from `/proc/self/mountinfo` and the
    /// kernel's command line.
    #[must_use]
    pub fn detect() -> Option<Self> {
        Self::from_mountinfo(
            &fs::read_to_string("/proc/self/mountinfo").ok()?,
            &fs::read_to_string("/proc/cmdline").unwrap_or_default()
        )
    }

    /// The subvolume of snapshot `number`, from the top-level subvolume.
    #[must_use]
    pub fn snapshot_subvolume(&self, number: u32) -> String {
        format!("{}/{number}/{SNAPSHOT_SUBVOLUME}", self.snapshots_subvolume)
    }

    /// The snapshot the system was booted into, if it was.
    #[must_use]
    pub fn booted_snapshot(&self) -> Option<u32> {
        let rest = self
            .root_subvolume
            .strip_prefix(&self.snapshots_subvolume)?
            .strip_prefix('/')?;
        let (number, tail) = rest.split_once('/')?;
        (tail == SNAPSHOT_SUBVOLUME)
            .then(|| number.parse().ok())
            .flatten()
    }

    /// Whether the system still runs from a root that a rollback replaced:
    /// it has not been started again since.
    #[must_use]
    pub fn is_replaced(&self) -> bool {
        self.root_subvolume.contains(OLD_ROOT)
    }

    /// The root subvolume a normal boot mounts: the one mounted at `/`
    /// (the one that took its place, after a rollback), or, booted into a
    /// snapshot, the one named by `rootflags=subvol=` in `cmdline` (the
    /// configured kernel parameters), else `@`.
    #[must_use]
    pub fn main_root_subvolume(&self, cmdline: &str) -> String {
        if self.booted_snapshot().is_none() {
            return main_name(&self.root_subvolume).to_string();
        }
        rootflags_subvolume(cmdline)
            .filter(|s| !s.starts_with(&self.snapshots_subvolume))
            .unwrap_or_else(|| "@".to_string())
    }
}

/// The name of the root subvolume that `name` had before a rollback replaced
/// it (`@` for `@.zoi-old-7`); `name` itself when none did.
fn main_name(name: &str) -> &str {
    name.split_once(OLD_ROOT).map_or(name, |(main, _)| main)
}

/// The kernel version an x86 kernel image says it is (`uname -r`), from its
/// boot protocol header; `None` for another format.
pub(crate) fn image_version(image: &Path) -> Option<String> {
    let mut file = fs::File::open(image).ok()?;
    let mut header = [0_u8; 0x210];
    file.read_exact(&mut header).ok()?;
    if header.get(0x202..0x206)? != b"HdrS" {
        return None;
    }
    let offset = u16::from_le_bytes(header.get(0x20e..0x210)?.try_into().ok()?);
    if offset == 0 {
        return None;
    }
    file.seek(SeekFrom::Start(u64::from(offset) + 0x200)).ok()?;
    let mut text = Vec::new();
    file.take(256).read_to_end(&mut text).ok()?;
    let version: Vec<u8> = text
        .into_iter()
        .take_while(|b| *b != 0 && !b.is_ascii_whitespace())
        .collect();
    String::from_utf8(version).ok().filter(|v| !v.is_empty())
}

/// The kernels in the `/boot` of the system under `root`, oldest first, but
/// last the newest it has installed.
///
/// `/boot` may not belong to that root: the system runs from a snapshot, or
/// from a root a rollback just restored, while the EFI partition holds the
/// kernels of another. `/boot/vmlinuz-linux` is then not the version the
/// root's module tree says, so an image that names its version is taken by
/// that.
fn boot_kernels(root: &Path) -> Vec<KernelImage> {
    let mut kernels =
        crate::kernel::all_bootable_kernels(root).unwrap_or_default();
    kernels.retain(|k| image_version(&k.image).is_none_or(|v| v == k.version));
    let mut add = |kernel: KernelImage| {
        if !kernels.iter().any(|k| k.version == kernel.version) {
            kernels.push(kernel);
        }
    };
    let boot = root.join("boot");
    for entry in fs::read_dir(&boot).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(package) = name.strip_prefix("vmlinuz-") else {
            continue;
        };
        if let Some(version) = image_version(&entry.path()) {
            let initrd = boot.join(format!("initramfs-{package}.img"));
            add(KernelImage {
                version,
                image: entry.path(),
                initrd: initrd.is_file().then_some(initrd),
                modules: None
            });
        }
    }
    for retained in crate::kernel::retained_kernels(root) {
        let dir = root
            .join(crate::kernel::RETAINED_BOOT_DIR)
            .join(&retained.version);
        add(KernelImage {
            version: retained.version,
            image: dir.join("vmlinuz"),
            initrd: retained.initrd.map(|_| dir.join("initramfs.img")),
            modules: None
        });
    }
    crate::kernel::sort_for_menu(root, &mut kernels, |k| &k.version);
    kernels
}

/// `kernels` with the initramfs images the kernel pipeline kept for
/// snapshots under `root`, where it did: an update may have made a new one
/// since, and that may be what does not start.
fn with_kept_initrds(
    root: &Path,
    mut kernels: Vec<KernelImage>
) -> Vec<KernelImage> {
    for kernel in &mut kernels {
        if let Some(kept) =
            crate::kernel::snapshot_initramfs(root, &kernel.version)
        {
            kernel.initrd = Some(kept);
        }
    }
    kernels
}

/// Copies `from` to `to`, which is whole when it is there.
fn copy_whole(from: &Path, to: &Path) -> std::io::Result<()> {
    let part = to.with_extension("part");
    let copied = fs::copy(from, &part)
        .and_then(|_| fs::OpenOptions::new().write(true).open(&part))
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(&part, to));
    if copied.is_err() {
        let _ = fs::remove_file(&part);
    } else {
        zoi_core::atomic::sync_renamed(to);
    }
    copied
}

/// The `subvol=` of a `rootflags=` kernel parameter, without a leading `/`.
fn rootflags_subvolume(cmdline: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("rootflags="))
        .flat_map(|flags| flags.split(','))
        .find_map(|flag| flag.strip_prefix("subvol="))
        .map(|s| s.trim_matches('/').to_string())
}

/// The subvolume below the throw-away layer that `cmdline` asks for.
fn overlaid_subvolume(cmdline: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .any(|word| word == OVERLAY_PARAMETER)
        .then(|| rootflags_subvolume(cmdline))
        .flatten()
}

/// `cmdline` booting `subvolume` instead: its `rootflags=` gets
/// `subvol=<subvolume>` (keeping its other flags), or one is added, and
/// `rw` becomes `ro` (a snapshot is read-only). With `overlay`, what changes
/// goes into memory and is lost at the next start.
#[must_use]
pub fn snapshot_cmdline(
    cmdline: &str,
    subvolume: &str,
    overlay: bool
) -> String {
    let mut found = false;
    let mut words: Vec<String> = cmdline
        .split_whitespace()
        .filter(|word| {
            !word.starts_with("zoi.generation=")
                && !word.starts_with("systemd.volatile=")
        })
        .map(|word| {
            if let Some(flags) = word.strip_prefix("rootflags=") {
                found = true;
                let mut flags: Vec<String> = flags
                    .split(',')
                    .filter(|f| {
                        !f.is_empty()
                            && !f.starts_with("subvol=")
                            && !f.starts_with("subvolid=")
                    })
                    .map(str::to_string)
                    .collect();
                flags.insert(0, format!("subvol={subvolume}"));
                format!("rootflags={}", flags.join(","))
            } else if word == "rw" {
                "ro".to_string()
            } else {
                word.to_string()
            }
        })
        .collect();
    if !found {
        words.push(format!("rootflags=subvol={subvolume}"));
    }
    if overlay {
        words.push(OVERLAY_PARAMETER.to_string());
        // It cannot give the layer the mount options fstab has for `/`.
        words.push("systemd.mask=systemd-remount-fs.service".to_string());
    }
    words.join(" ")
}

/// Whether the initramfs `image` can put a throw-away layer over `/`.
fn can_overlay(image: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::initramfs_scan::can_overlay(image)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Snapshots are a matter of ZoiOS.
        let _ = image;
        false
    }
}

/// `text` with only characters every bootloader menu takes as they are.
fn menu_safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " -.,:()+@".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The title of `snapshot` in a boot menu.
fn menu_title(snapshot: &SnapshotInfo) -> String {
    let date = snapshot.created_at.strftime("%Y-%m-%d %H:%M");
    menu_safe(&format!(
        "Snapshot {} ({date}, {})",
        snapshot.number, snapshot.description
    ))
}

/// The boot entries for `snapshots`: each boots the kernel it recorded,
/// when that kernel (with an initramfs) is still among `kernels`, with
/// `cmdline` changed to mount the snapshot as `/`: below a throw-away layer
/// when `overlay` says that the snapshot of this number and this initramfs
/// can do that. Returns the entries and a note for each snapshot that gets
/// none.
#[must_use]
pub fn snapshot_boot_entries(
    layout: &BtrfsLayout,
    snapshots: &[SnapshotInfo],
    kernels: &[crate::kernel::KernelImage],
    cmdline: &str,
    root: &Path,
    overlay: &dyn Fn(u32, &Path) -> bool
) -> (Vec<SnapshotBootEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    for snapshot in snapshots {
        let found = snapshot.kernel.as_ref().and_then(|version| {
            kernels
                .iter()
                .filter(|k| &k.version == version)
                .find_map(|k| k.initrd.as_ref().map(|initrd| (k, initrd)))
        });
        let Some((kernel, initrd)) = found else {
            notes.push(format!(
                "snapshot {} has no boot entry: its kernel ({}) is no longer \
                 installed",
                snapshot.number,
                snapshot.kernel.as_deref().unwrap_or("unknown")
            ));
            continue;
        };
        entries.push(SnapshotBootEntry {
            number: snapshot.number,
            label: menu_title(snapshot),
            kernel: crate::boot::path_on_its_filesystem_in(root, &kernel.image),
            initrd: crate::boot::path_on_its_filesystem_in(root, initrd),
            cmdline: snapshot_cmdline(
                cmdline,
                &layout.snapshot_subvolume(snapshot.number),
                overlay(snapshot.number, initrd)
            )
        });
    }
    // Newest first, as the menus list them.
    entries.sort_by_key(|e| std::cmp::Reverse(e.number));
    (entries, notes)
}

/// Why snapshots cannot be taken here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// Zoi works on another root (`--root`, a distro build).
    Sysroot,
    /// The system is not `ZoiOS`.
    NotZoios,
    /// `/` is not a btrfs subvolume, or no snapshots subvolume is mounted
    /// at `/.snapshots`.
    NoLayout
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Sysroot => {
                "snapshots are only taken of the running system, not of \
                 another root"
            }
            Self::NotZoios => "snapshots are only available on ZoiOS",
            Self::NoLayout => {
                "/ is not a btrfs subvolume with a snapshots subvolume mounted \
                 at /.snapshots"
            }
        })
    }
}

/// What a rollback did.
#[derive(Debug, Clone)]
pub struct RollbackOutcome {
    /// The snapshot rolled back to.
    pub snapshot: u32,
    /// The snapshot of the root that was replaced.
    pub previous: u32,
    /// The root subvolume the next boot mounts (`@`).
    pub root_subvolume: String,
    /// Things the administrator should know (a kernel that is gone, say).
    pub notes: Vec<String>
}

/// The roots a rollback exchanges, and what their boot menus are made of.
struct Exchange<'b> {
    /// Where the boot menu is; `None` when it is left alone.
    kind: Option<MenuKind>,
    /// The snapshot rolled back to.
    source: &'b Path,
    /// The root that is replaced.
    current: &'b Path,
    /// The new root, under the name it has before the exchange.
    staged: &'b Path,
    /// The name of the root subvolume (`@`).
    main: &'b str,
    /// The name of `staged` (`@.zoi-old-<n>`).
    old: &'b str,
    /// The snapshot of the root that is replaced.
    previous: &'b SnapshotInfo,
    /// The boot settings of the new root.
    boot: &'b BootSettings,
    /// Those of the replaced root.
    earlier: &'b BootSettings,
    /// The kernels in `/boot` that can start the new root.
    kernels: &'b [KernelImage],
    /// Those that can start the replaced one.
    before: &'b [KernelImage],
    /// Go on without a menu entry for the replaced root.
    force: bool
}

/// Takes, lists, deletes and rolls back to snapshots of the running
/// system's root.
pub struct SnapshotManager<'a> {
    /// Runs `btrfs`, `mount` and `umount`.
    runner: &'a dyn CommandRunner,
    /// Where the root and snapshots are.
    layout: BtrfsLayout,
    /// The root snapshots are taken of (`/`).
    root: PathBuf,
    /// Where the snapshots subvolume is mounted (`/.snapshots`).
    dir: PathBuf,
    /// Where the top-level subvolume is mounted during a rollback.
    top_mount: PathBuf
}

impl<'a> SnapshotManager<'a> {
    /// A manager for an explicit layout and directories, as tests use.
    #[must_use]
    pub fn new(
        runner: &'a dyn CommandRunner,
        layout: BtrfsLayout,
        root: PathBuf,
        dir: PathBuf,
        top_mount: PathBuf
    ) -> Self {
        Self {
            runner,
            layout,
            root,
            dir,
            top_mount
        }
    }

    /// The manager for the running system, or why there is none: Zoi
    /// works on another root, the system is not `ZoiOS`, or its root is
    /// not laid out for snapshots.
    ///
    /// # Errors
    ///
    /// Returns why snapshots are unavailable.
    pub fn detect(
        runner: &'a dyn CommandRunner
    ) -> std::result::Result<Self, Unavailable> {
        if zoi_core::sysroot::get_sysroot().is_some() {
            return Err(Unavailable::Sysroot);
        }
        if !zoi_core::utils::is_zoios() {
            return Err(Unavailable::NotZoios);
        }
        let layout = BtrfsLayout::detect().ok_or(Unavailable::NoLayout)?;
        Ok(Self::new(
            runner,
            layout,
            PathBuf::from("/"),
            PathBuf::from(SNAPSHOTS_DIR),
            PathBuf::from(TOP_LEVEL_MOUNT)
        ))
    }

    /// The layout this manager works with.
    #[must_use]
    pub fn layout(&self) -> &BtrfsLayout {
        &self.layout
    }

    /// The directory of snapshot `number`.
    fn snapshot_dir(&self, number: u32) -> PathBuf {
        self.dir.join(number.to_string())
    }

    /// Waits until no other Zoi changes snapshots, and keeps others from it
    /// until what this returns is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the lock cannot be taken.
    pub fn lock(&self) -> Result<fs::File> {
        let path = self.dir.join(LOCK_FILE);
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        // Whoever can open it can hold the lock, and stop every snapshot.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(&path)
            .with_context(|| format!("Failed to open {}", path.display()))?;
        file.lock()
            .with_context(|| format!("Failed to lock {}", path.display()))?;
        Ok(file)
    }

    /// Every record in the snapshots directory, oldest first.
    /// Directories without one (another tool's snapshots) are left out.
    fn records(&self) -> Result<Vec<SnapshotInfo>> {
        let mut snapshots = Vec::new();
        for entry in fs::read_dir(&self.dir)
            .with_context(|| format!("Failed to read {}", self.dir.display()))?
        {
            let path = entry?.path();
            let Ok(content) = fs::read_to_string(path.join(INFO_FILE)) else {
                continue;
            };
            if let Ok(info) = serde_json::from_str::<SnapshotInfo>(&content) {
                snapshots.push(info);
            }
        }
        snapshots.sort_by_key(|s| s.number);
        Ok(snapshots)
    }

    /// Whether the subvolume of snapshot `number` is there.
    fn is_complete(&self, number: u32) -> bool {
        self.snapshot_dir(number).join(SNAPSHOT_SUBVOLUME).is_dir()
    }

    /// Every snapshot Zoi took, oldest first.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshots directory cannot be read.
    pub fn list(&self) -> Result<Vec<SnapshotInfo>> {
        let mut snapshots = self.records()?;
        snapshots.retain(|s| self.is_complete(s.number));
        Ok(snapshots)
    }

    /// Snapshot `number`'s record.
    ///
    /// # Errors
    ///
    /// Returns an error if Zoi took no snapshot `number`.
    pub fn read(&self, number: u32) -> Result<SnapshotInfo> {
        let path = self.snapshot_dir(number).join(INFO_FILE);
        let content = fs::read_to_string(&path)
            .map_err(|_| anyhow!("Snapshot {number} does not exist"))?;
        Ok(serde_json::from_str(&content)?)
    }

    /// Where the files of snapshot `number` are.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no such snapshot.
    pub fn files_of(&self, number: u32) -> Result<PathBuf> {
        self.read(number)?;
        if !self.is_complete(number) {
            bail!("Snapshot {number}'s subvolume is missing");
        }
        Ok(self.snapshot_dir(number).join(SNAPSHOT_SUBVOLUME))
    }

    /// Writes a snapshot's record.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be written.
    pub fn write(&self, info: &SnapshotInfo) -> Result<()> {
        let path = self.snapshot_dir(info.number).join(INFO_FILE);
        zoi_core::atomic::write(
            &path,
            serde_json::to_string_pretty(info)?,
            0o644
        )
    }

    /// The number the next snapshot gets: one more than any there is or Zoi
    /// ever gave.
    fn next_number(&self) -> Result<u32> {
        let mut highest = fs::read_to_string(self.dir.join(LAST_NUMBER_FILE))
            .ok()
            .and_then(|n| n.trim().parse::<u32>().ok())
            .unwrap_or(0);
        for entry in fs::read_dir(&self.dir)? {
            if let Some(n) = entry?
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            {
                highest = highest.max(n);
            }
        }
        Ok(highest + 1)
    }

    /// The kernels in `/boot` that can start `source` (a root, or a
    /// snapshot of one): those it has the modules of, oldest first, but last
    /// the newest it has installed.
    fn kernels_for(&self, source: &Path) -> Vec<KernelImage> {
        let mut kernels = if self.layout.separate_boot {
            boot_kernels(&self.root)
        } else {
            boot_kernels(source)
        };
        kernels.retain(|k| crate::kernel::has_modules(source, &k.version));
        crate::kernel::sort_for_menu(source, &mut kernels, |k| &k.version);
        kernels
    }

    /// The kernels that can start the root at `root`, whose `/boot` is
    /// there ([`Self::with_boot_mounts`]), by their paths in it.
    fn kernels_in(&self, root: &Path) -> Vec<KernelImage> {
        let mut kernels = boot_kernels(root);
        kernels.retain(|k| crate::kernel::has_modules(root, &k.version));
        if self.layout.separate_boot {
            kernels = with_kept_initrds(root, kernels);
        }
        kernels
    }

    /// The menu entries of every snapshot, for the system under `root` with
    /// the kernels in its `/boot`, and a note for each that has none.
    fn menu_entries(
        &self,
        root: &Path,
        boot: &BootSettings
    ) -> Result<(Vec<SnapshotBootEntry>, Vec<String>)> {
        // Snapshots share initramfs images, and reading one takes a while.
        let read = RefCell::new(BTreeMap::new());
        let overlay = |number: u32, initrd: &Path| {
            self.knows_overlay(number)
                && *read
                    .borrow_mut()
                    .entry(initrd.to_path_buf())
                    .or_insert_with(|| can_overlay(initrd))
        };
        Ok(snapshot_boot_entries(
            &self.layout,
            &self.list()?,
            &with_kept_initrds(root, boot_kernels(root)),
            &boot.cmdline,
            root,
            &overlay
        ))
    }

    /// Whether the Zoi in snapshot `number` works below a throw-away layer:
    /// an older one could not roll back there.
    fn knows_overlay(&self, number: u32) -> bool {
        self.snapshot_dir(number)
            .join(SNAPSHOT_SUBVOLUME)
            .join(NOTICE_UNIT)
            .exists()
    }

    /// Takes a read-only snapshot of the running root.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot cannot be taken or recorded.
    pub fn create(
        &self,
        kind: SnapshotKind,
        description: &str
    ) -> Result<SnapshotInfo> {
        if let Err(e) = self.cleanup_pending() {
            eprintln!(
                "Warning: could not delete a root subvolume an earlier \
                 rollback replaced: {e:#}"
            );
        }
        self.create_from(&self.root, kind, description)
    }

    /// Takes the first snapshot of a system that has not started yet, with
    /// its boot entry: it is what helps if the system does not start. If
    /// that cannot be written, `zoid` does it later
    /// ([`Self::finish_rollback`]).
    fn create_for_first_start(
        &self,
        description: &str
    ) -> Result<SnapshotInfo> {
        let info =
            self.create_from(&self.root, SnapshotKind::Manual, description)?;
        match self.write_entries_now() {
            Ok(notes) => {
                for note in notes {
                    eprintln!("Warning: {note}");
                }
            }
            Err(e) => {
                eprintln!(
                    "Warning: snapshot {} is in the boot menu after the first \
                     start only: {e:#}",
                    info.number
                );
                self.note_resync(false)?;
            }
        }
        Ok(info)
    }

    /// The boot entries of the snapshots, for a system that is not running,
    /// with the copies of its EFI system partition.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be written, or the newest snapshot has
    /// none.
    fn write_entries_now(&self) -> Result<Vec<String>> {
        let boot = crate::kernel::menu_settings(&self.root)?;
        let (entries, notes) = self.menu_entries(&self.root, &boot)?;
        let Some(newest) = self.list()?.last().map(|s| s.number) else {
            return Ok(notes);
        };
        if !entries.iter().any(|entry| entry.number == newest) {
            bail!("{}", notes.join("; "));
        }
        self.runner.write_entries(&self.root, &boot, &entries)?;
        Ok(crate::kernel::copy_checked_esp(&self.root, &boot))
    }

    /// Has the boot files written again when the system that is started next
    /// runs ([`Self::finish_rollback`]): the menu, and with `kernels` also
    /// what it starts. It is on the disk when this returns. What was noted
    /// before is not made less.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    fn note_resync(&self, kernels: bool) -> Result<()> {
        let path = self.dir.join(RESYNC_FILE);
        let noted = fs::read_to_string(&path).ok();
        if noted.is_some_and(|what| !kernels || what.trim() != "entries") {
            return Ok(());
        }
        let what = if kernels { "kernels\n" } else { "entries\n" };
        zoi_core::atomic::write(&path, what, 0o600)
    }

    /// Puts back what was noted before [`Self::note_resync`].
    fn restore_resync(&self, noted: Option<&str>) {
        let path = self.dir.join(RESYNC_FILE);
        let restored = noted.map_or_else(
            || fs::remove_file(&path).map_err(anyhow::Error::from),
            |what| zoi_core::atomic::write(&path, what, 0o600)
        );
        if let Err(e) = restored {
            eprintln!("Warning: could not restore {}: {e:#}", path.display());
        }
    }

    /// Whether the boot files are still to be written again after a rollback,
    /// finished or interrupted, that the running system is the result of.
    #[must_use]
    pub fn needs_resync(&self) -> bool {
        self.layout.booted_snapshot().is_none()
            && !self.layout.is_replaced()
            && self.dir.join(RESYNC_FILE).exists()
    }

    /// Notes that all boot files were written for the running system, so that
    /// [`Self::finish_rollback`] need not.
    ///
    /// # Errors
    ///
    /// Returns an error if the note cannot be removed.
    pub fn boot_files_written(&self) -> Result<()> {
        if self.needs_resync() {
            fs::remove_file(self.dir.join(RESYNC_FILE))?;
        }
        Ok(())
    }

    /// Takes a read-only snapshot of the root subvolume at `source`.
    ///
    /// The record is written first: whatever goes wrong after that, the
    /// snapshot can be seen and deleted.
    fn create_from(
        &self,
        source: &Path,
        kind: SnapshotKind,
        description: &str
    ) -> Result<SnapshotInfo> {
        let number = self.next_number()?;
        zoi_core::atomic::write(
            &self.dir.join(LAST_NUMBER_FILE),
            format!("{number}\n"),
            0o644
        )?;
        let dir = self.snapshot_dir(number);
        fs::create_dir(&dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
        let info = SnapshotInfo {
            number,
            created_at: Timestamp::now(),
            kind,
            description: description.to_string(),
            generation: None,
            transactions: Vec::new(),
            kernel: self.kernels_for(source).pop().map(|k| k.version),
            pinned: false,
            important: false
        };
        let subvolume = dir.join(SNAPSHOT_SUBVOLUME);
        let taken = self.write(&info).and_then(|()| {
            run_checked(
                self.runner,
                "btrfs",
                &[
                    "subvolume".into(),
                    "snapshot".into(),
                    "-r".into(),
                    arg(source),
                    arg(&subvolume)
                ]
            )
        });
        if let Err(e) = taken {
            if subvolume.exists() {
                let _ = self.delete_subvolume(&subvolume);
            }
            let _ = fs::remove_dir_all(&dir);
            return Err(e.context("Failed to snapshot the root subvolume"));
        }
        // The boot menu, often on another filesystem, is about to name it.
        zoi_core::atomic::sync_filesystems(std::slice::from_ref(&self.dir));
        Ok(info)
    }

    /// Deletes the subvolume at `path`. One with others inside is refused
    /// by btrfs.
    fn delete_subvolume(&self, path: &Path) -> Result<()> {
        run_checked(
            self.runner,
            "btrfs",
            &["subvolume".into(), "delete".into(), arg(path)]
        )
        .map(|_| ())
    }

    /// Pins snapshot `number` (exempt from pruning), or unpins it.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot does not exist or its record
    /// cannot be written.
    pub fn set_pinned(&self, number: u32, pinned: bool) -> Result<()> {
        let mut info = self.read(number)?;
        info.pinned = pinned;
        self.write(&info)
    }

    /// Deletes snapshot `number`.
    ///
    /// # Errors
    ///
    /// Returns an error if it does not exist, the system runs from it, or
    /// it cannot be deleted.
    pub fn delete(&self, number: u32) -> Result<()> {
        self.read(number)?;
        if self.layout.booted_snapshot() == Some(number) {
            bail!("The system is running from snapshot {number}");
        }
        let dir = self.snapshot_dir(number);
        let subvolume = dir.join(SNAPSHOT_SUBVOLUME);
        if subvolume.exists() {
            self.delete_subvolume(&subvolume)?;
        }
        fs::remove_dir_all(&dir)
            .with_context(|| format!("Failed to remove {}", dir.display()))?;
        Ok(())
    }

    /// Deletes snapshot `number` for good reason; whether it is gone. A
    /// failure is only reported.
    fn delete_old(&self, number: u32) -> bool {
        match self.delete(number) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("Warning: failed to delete snapshot {number}: {e:#}");
                false
            }
        }
    }

    /// The snapshots that may be deleted for others, oldest first: not a
    /// pinned one, nor the one the system runs from.
    fn unpinned(&self) -> Result<Vec<(Class, u32)>> {
        let booted = self.layout.booted_snapshot();
        Ok(self
            .list()?
            .into_iter()
            .filter(|s| !s.pinned && Some(s.number) != booted)
            .map(|s| (s.class(), s.number))
            .collect())
    }

    /// Deletes the oldest snapshots until at most `limit` normal ones and
    /// `important` important ones are left (a limit of 0 deletes none), not
    /// counting and never deleting a manual or pinned one, or the one the
    /// system runs from. What an interrupted one left behind goes too.
    /// Returns the numbers deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshots cannot be listed. A snapshot that
    /// cannot be deleted is reported and skipped.
    pub fn prune(&self, limit: u32, important: u32) -> Result<Vec<u32>> {
        for record in self.records()? {
            if !self.is_complete(record.number) {
                self.delete_old(record.number);
            }
        }
        let snapshots = self.unpinned()?;
        let mut deleted = Vec::new();
        for (class, limit) in
            [(Class::Normal, limit), (Class::Important, important)]
        {
            if limit == 0 {
                continue;
            }
            let numbers: Vec<u32> = snapshots
                .iter()
                .filter(|(of, _)| *of == class)
                .map(|(_, number)| *number)
                .collect();
            let excess = numbers.len().saturating_sub(limit as usize);
            deleted.extend(
                numbers
                    .into_iter()
                    .take(excess)
                    .filter(|number| self.delete_old(*number))
            );
        }
        Ok(deleted)
    }

    /// Deletes snapshots while less than `percent` of the filesystem is
    /// free: the oldest normal ones first, then important ones, then manual
    /// ones. The last [`KEPT_FOR_SPACE`], pinned ones and the one the system
    /// runs from stay. Returns the numbers deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the free space cannot be read or the snapshots
    /// cannot be listed.
    pub fn free_space(&self, percent: u32) -> Result<Vec<u32>> {
        let mut deleted = Vec::new();
        let mut snapshots = self.unpinned()?;
        let removable = snapshots.len().saturating_sub(KEPT_FOR_SPACE);
        snapshots.truncate(removable);
        snapshots.sort_unstable();
        for (_, number) in snapshots {
            let (free, all) = self.runner.space(&self.dir)?;
            if u128::from(free) * 100 >= u128::from(all) * u128::from(percent) {
                break;
            }
            if self.delete_old(number) {
                deleted.push(number);
                // btrfs frees the space later: without waiting, the next
                // look at it would cost another snapshot.
                let _ = self.runner.run(
                    "timeout",
                    &[
                        FREE_TIMEOUT.into(),
                        "btrfs".into(),
                        "subvolume".into(),
                        "sync".into(),
                        arg(&self.dir)
                    ]
                );
            }
        }
        Ok(deleted)
    }

    /// Writes a boot entry for every snapshot into the bootloader of the
    /// root, with the root's configured kernel parameters and bootloader.
    /// Returns notes on snapshots that got none.
    ///
    /// GRUB's menu can only be written in the root that boots: in a booted
    /// snapshot, and in a root a rollback replaced, that is left to the next
    /// start of `zoid` in the real one.
    ///
    /// The copies of the EFI system partition follow, when its menu starts.
    ///
    /// # Errors
    ///
    /// Returns an error if no bootloader is found or its configuration
    /// cannot be written.
    pub fn sync_boot_entries(&self) -> Result<Vec<String>> {
        let mut notes = self.write_boot_entries()?;
        notes.extend(crate::kernel::copy_checked_esp(
            &self.root,
            &crate::kernel::menu_settings(&self.root)?
        ));
        Ok(notes)
    }

    /// [`Self::sync_boot_entries`] without the copies of the EFI system
    /// partition: the kernel pipeline makes them at its end, once the menu is
    /// signed and checked.
    ///
    /// # Errors
    ///
    /// Returns an error if no bootloader is found or its configuration
    /// cannot be written.
    pub(crate) fn write_boot_entries(&self) -> Result<Vec<String>> {
        let boot = crate::kernel::menu_settings(&self.root)?;
        let bootloader = crate::boot::detect_bootloader_in(
            &self.root,
            boot.bootloader.as_ref()
        )?;
        let grub = crate::secure_boot::Loader::from_name(bootloader.name())
            == crate::secure_boot::Loader::Grub;
        if grub
            && (self.layout.is_replaced()
                || self.layout.booted_snapshot().is_some())
        {
            self.note_resync(false)?;
            return Ok(vec![
                "the snapshots in the boot menu are updated after the next \
                 normal start"
                    .to_string(),
            ]);
        }
        let (entries, mut notes) = self.menu_entries(&self.root, &boot)?;
        // That an old one lost its kernel is not news each time.
        let newest = self.list()?.last().map(|s| s.number);
        if entries.iter().any(|e| Some(e.number) == newest) {
            notes.clear();
        }
        bootloader.install_snapshot_entries(&entries)?;
        // The way back from the last rollback has an image, where the menu
        // needs one. Earlier ones only take room on the EFI partition.
        if let Some(dir) = bootloader.uki_dir() {
            let newest = snapshot_menu::image_numbers(&dir)
                .into_iter()
                .find(|number| self.is_complete(*number));
            if snapshot_menu::remove_images(&dir, newest.as_slice())? && grub {
                bootloader.refresh()?;
            }
        }
        Ok(notes)
    }

    /// Deletes the snapshots `retention` does not keep and rewrites the
    /// snapshot boot entries. Returns what is worth telling, for printing:
    /// a failure does not stop the change the snapshot was taken for.
    #[must_use]
    pub fn housekeeping(&self, retention: Retention) -> Vec<String> {
        let mut notes = Vec::new();
        for (deleted, why) in [
            (self.prune(retention.limit, retention.important), ""),
            (
                self.free_space(retention.min_free),
                " to free space on the disk"
            )
        ] {
            match deleted {
                Ok(deleted) if !deleted.is_empty() => notes.push(format!(
                    "deleted old snapshot(s){why}: {}",
                    deleted
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                Ok(_) => {}
                Err(e) => notes.push(format!(
                    "could not look for old snapshots to delete: {e:#}"
                ))
            }
        }
        match self.sync_boot_entries() {
            Ok(more) => notes.extend(more),
            Err(e) => notes.push(format!(
                "could not write the snapshots' boot entries: {e:#}"
            ))
        }
        notes
    }

    /// Mounts the top-level subvolume at the rollback mount point.
    fn mount_top_level(&self) -> Result<()> {
        fs::create_dir_all(&self.top_mount).with_context(|| {
            format!("Failed to create {}", self.top_mount.display())
        })?;
        run_checked(
            self.runner,
            "mount",
            &[
                "-t".into(),
                "btrfs".into(),
                "-o".into(),
                "subvolid=5,nosuid,nodev".into(),
                self.layout.device.clone(),
                arg(&self.top_mount)
            ]
        )?;
        Ok(())
    }

    /// Unmounts what [`Self::mount_top_level`] mounted.
    fn unmount_top_level(&self) -> Result<()> {
        run_checked(self.runner, "umount", &[arg(&self.top_mount)])?;
        let _ = fs::remove_dir(&self.top_mount);
        Ok(())
    }

    /// Runs `action` with the top-level subvolume mounted.
    fn with_top_level<T>(
        &self,
        action: impl FnOnce() -> Result<T>
    ) -> Result<T> {
        self.mount_top_level()?;
        let result = action();
        if let Err(e) = self.unmount_top_level() {
            eprintln!("Warning: {e:#}");
        }
        result
    }

    /// The old root subvolumes waiting to be deleted.
    fn pending(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join(PENDING_FILE))
            .ok()
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default()
    }

    /// Records the old root subvolumes waiting to be deleted.
    fn write_pending(&self, pending: &[String]) -> Result<()> {
        let path = self.dir.join(PENDING_FILE);
        if pending.is_empty() {
            let _ = fs::remove_file(&path);
            return Ok(());
        }
        zoi_core::atomic::write(
            &path,
            serde_json::to_string_pretty(pending)?,
            0o644
        )
    }

    /// Deletes the root subvolumes earlier rollbacks replaced, once the
    /// system no longer runs from them (after the reboot). Subvolumes inside
    /// them (`systemd` makes `/var/lib/machines` one) move to the root that
    /// took their place first; one that cannot keeps its old root.
    ///
    /// Booted into a snapshot, nothing is deleted: that is no time to lose
    /// anything.
    ///
    /// # Errors
    ///
    /// Returns an error if the top-level subvolume cannot be mounted.
    pub fn cleanup_pending(&self) -> Result<()> {
        if self.layout.booted_snapshot().is_some() {
            return Ok(());
        }
        // Only what a rollback named: never a root in use.
        let (deletable, mut left): (Vec<String>, Vec<String>) =
            self.pending().into_iter().partition(|name| {
                *name != self.layout.root_subvolume && name.contains(OLD_ROOT)
            });
        if deletable.is_empty() {
            return Ok(());
        }
        self.with_top_level(|| {
            for name in deletable {
                let path = self.top_mount.join(&name);
                if !path.exists() {
                    continue;
                }
                let deleted = self
                    .move_nested(&name, main_name(&name))
                    .and_then(|(_, stuck)| {
                        if stuck.is_empty() {
                            return self.delete_subvolume(&path);
                        }
                        bail!(
                            "the replaced root {name} still holds the \
                             subvolume(s) {}, which the current one has \
                             something else at",
                            stuck.join(", ")
                        )
                    });
                if let Err(e) = deleted {
                    eprintln!("Warning: {e:#}");
                    left.push(name);
                }
            }
            self.write_pending(&left)
        })
    }

    /// Moves the subvolumes inside the root subvolume `from` to the same
    /// place in `to`, as snapshots leave them out: a snapshot has an empty
    /// directory there. Returns those moved, and those that could not be.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be listed.
    fn move_nested(
        &self,
        from: &str,
        to: &str
    ) -> Result<(Vec<String>, Vec<String>)> {
        let old_root = self.top_mount.join(from);
        let new_root = self.top_mount.join(to);
        let listed = run_checked(
            self.runner,
            "btrfs",
            &[
                "subvolume".into(),
                "list".into(),
                "-o".into(),
                arg(&old_root)
            ]
        )?;
        let prefix = format!("{from}/");
        Ok(listed
            .lines()
            .filter_map(|line| line.split_once(" path "))
            .filter_map(|(_, path)| path.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .partition(|path| {
                move_subvolume(&old_root.join(path), &new_root, path)
            }))
    }

    /// Mounts the subvolumes `moved` from the running root, now called `old`,
    /// to the new root `main` where they were: what uses them goes on until
    /// the reboot, and what it writes is in the restored system. Returns what
    /// could not be, in words.
    ///
    /// They are not moved after the reboot instead, as the services of the
    /// restored system would start before that, with empty directories.
    fn mount_moved(
        &self,
        old: &str,
        main: &str,
        moved: &[String]
    ) -> Vec<String> {
        let mut notes = Vec::new();
        for path in moved {
            let mounted = fs::create_dir(self.top_mount.join(old).join(path))
                .map_err(anyhow::Error::from)
                .and_then(|()| {
                    run_checked(
                        self.runner,
                        "mount",
                        &[
                            "-t".into(),
                            "btrfs".into(),
                            "-o".into(),
                            format!("subvol=/{main}/{path}"),
                            self.layout.device.clone(),
                            arg(&self.root.join(path))
                        ]
                    )
                });
            if let Err(e) = mounted {
                notes.push(format!(
                    "/{path} is in the restored root already and could not be \
                     mounted in the running one ({e:#}): it is empty until \
                     the reboot"
                ));
            }
        }
        notes
    }

    /// Whether the filesystem's default subvolume (mounted when no
    /// `subvol=` is given) is the top-level one.
    fn default_is_top_level(&self) -> Result<bool> {
        let out = run_checked(
            self.runner,
            "btrfs",
            &[
                "subvolume".into(),
                "get-default".into(),
                arg(&self.top_mount)
            ]
        )?;
        Ok(out.contains("FS_TREE") || out.trim_start().starts_with("ID 5 "))
    }

    /// Makes snapshot `number` the root at the next boot: the root it
    /// replaces is snapshotted (so this can be undone), and a writable
    /// snapshot of `number` takes its place under the same name. The old one
    /// is deleted once the system has booted from the new one.
    ///
    /// The root that is replaced is the one a normal boot starts, not
    /// necessarily the one running: the system may have been booted into a
    /// snapshot, or have been rolled back before without a reboot.
    ///
    /// Before the two are exchanged, the boot menu is written for the restored
    /// root, with an entry for the snapshot of the replaced one, whose kernels
    /// are kept: that is the way back when the restored root does not start.
    /// When the filesystem's default subvolume is not the
    /// top-level one (the system boots without `subvol=`), the new root
    /// becomes the default too.
    ///
    /// `cmdline` is the configured kernel command line, which names the
    /// root subvolume when the system runs from a snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot does not exist, the root is the
    /// top-level subvolume, or a step fails; unless `force`, also if no kernel
    /// in `/boot` has its modules in the snapshot, or the snapshot of the
    /// replaced root cannot be put in the boot menu. The root and the menu are
    /// then those they were.
    pub fn rollback(
        &self,
        number: u32,
        cmdline: &str,
        force: bool
    ) -> Result<RollbackOutcome> {
        let target = self.read(number)?;
        let main = self.layout.main_root_subvolume(cmdline);
        if main.is_empty() {
            bail!(
                "/ is the filesystem's top-level subvolume, which cannot be \
                 replaced by a snapshot"
            );
        }
        self.with_top_level(|| self.replace_root(&target, &main, force))
    }

    /// [`Self::rollback`] to `target`, replacing the root subvolume `main`,
    /// with the top-level subvolume mounted.
    fn replace_root(
        &self,
        target: &SnapshotInfo,
        main: &str,
        force: bool
    ) -> Result<RollbackOutcome> {
        let number = target.number;
        let top = &self.top_mount;
        let source = top.join(self.layout.snapshot_subvolume(number));
        if !source.is_dir() {
            bail!("Snapshot {number}'s subvolume is missing");
        }
        let current = top.join(main);
        if !current.is_dir() {
            bail!("The root subvolume {main} is missing");
        }
        let mut kernels = self.kernels_for(&source);
        if self.layout.separate_boot {
            kernels = with_kept_initrds(&self.root, kernels);
        }
        if kernels.is_empty() && !force {
            bail!(
                "Snapshot {number} was taken with kernel {}, and /boot has no \
                 kernel it has the modules of: it would start without \
                 drivers. Nothing was changed. 'zoi system snapshot rollback \
                 {number} --force' rolls back to it anyway.",
                target.kernel.as_deref().unwrap_or("(unknown)")
            );
        }
        let own_default = !self.default_is_top_level()?;
        let before = self.kernels_for(&current);
        let boot = self.boot_settings(&source);
        let mut earlier = self.boot_settings(&current);
        if earlier.problem.is_some() {
            earlier = boot.clone();
        }
        let mut notes = Vec::new();
        let separate = self.layout.separate_boot;
        let kind = match self.runner.menu_kind(separate, &boot) {
            Ok(kind) => Some(kind),
            Err(e) if force => {
                notes.push(format!("the boot menu is as it was: {e:#}"));
                None
            }
            Err(e) => {
                return Err(e.context(
                    "The boot menu cannot be written. Nothing was changed; \
                     '--force' rolls back without it"
                ));
            }
        };
        // The one menu there is, shared with the root that is replaced.
        let saved = if kind == Some(MenuKind::Grub) && separate {
            Some(SavedMenu::of(&self.root)?)
        } else {
            None
        };

        let previous = self.create_from(
            &current,
            SnapshotKind::PreRollback,
            &format!("before rollback to snapshot {number}")
        )?;
        let old = format!("{main}{OLD_ROOT}{}", previous.number);
        let staged = top.join(&old);
        let exchange = Exchange {
            kind,
            source: &source,
            current: &current,
            staged: &staged,
            main,
            old: &old,
            previous: &previous,
            boot: &boot,
            earlier: &earlier,
            kernels: &kernels,
            before: &before,
            force
        };
        let earlier_roots = self.pending();
        let mut menu_touched = false;
        let images = boot.bootloader.as_ref().is_some_and(|b| b.uki);
        let kernels_too = separate || images || kind == Some(MenuKind::Shared);
        let resync = fs::read_to_string(self.dir.join(RESYNC_FILE)).ok();
        // The new root is made under the name the old one gets, and that
        // name is recorded first: whenever this is interrupted, what is
        // there under it is deleted later, and `main` is a whole root.
        let replaced = self
            .write_pending(
                &[earlier_roots.as_slice(), std::slice::from_ref(&old)]
                    .concat()
            )
            .and_then(|()| {
                self.stage_root(&source, &staged, own_default)?;
                // Whichever root starts next has its boot files written
                // again: interrupted before the exchange, the menu is that
                // of the root that did not come.
                self.note_resync(kernels_too)?;
                // On the disk before the menu for it is.
                zoi_core::atomic::sync_filesystems(std::slice::from_ref(top));
                menu_touched = true;
                self.write_menus(&exchange, &mut notes)?;
                self.runner.exchange(&staged, &current)
            });
        if let Err(e) = replaced {
            self.discard_staged(&staged, &current, own_default, &earlier_roots);
            let _ = self.delete(previous.number);
            if menu_touched
                && let Err(menu) = self.restore_menu(&exchange, saved.as_ref())
            {
                eprintln!(
                    "Warning: could not restore the boot menu: {menu:#}. Run \
                     'zoi system boot regenerate'."
                );
            } else {
                self.restore_resync(resync.as_deref());
            }
            return Err(e.context("The root was not replaced"));
        }

        // The new root is in place; what fails from here on is told.
        match self.move_nested(&old, main) {
            Ok((moved, stuck)) => {
                if self.layout.root_subvolume == main {
                    notes.extend(self.mount_moved(&old, main, &moved));
                }
                if !stuck.is_empty() {
                    notes.push(format!(
                        "the subvolume(s) {} are not in snapshot {number}; \
                         they stay in {old}",
                        stuck.join(", ")
                    ));
                }
            }
            Err(e) => notes.push(format!(
                "could not look for subvolumes in the replaced root: {e:#}"
            ))
        }
        // Told only once it lasts: btrfs may take half a minute by itself, and
        // the menu is the new root's already.
        zoi_core::atomic::sync_filesystems(std::slice::from_ref(top));
        if let Some(kernel) = &target.kernel
            && !kernels.iter().any(|k| &k.version == kernel)
        {
            notes.push(format!(
                "the kernel snapshot {number} was taken with ({kernel}) is no \
                 longer in /boot: {}",
                kernels.last().map_or_else(
                    || "reinstall it, as no other one has its modules in the \
                        snapshot"
                        .to_string(),
                    |k| format!("{} starts instead", k.version)
                )
            ));
        }
        Ok(RollbackOutcome {
            snapshot: number,
            previous: previous.number,
            root_subvolume: main.to_string(),
            notes
        })
    }

    /// Writes the boot menu for the new root of `exchange`, before it takes
    /// its place: its kernels, and the snapshot of the replaced root. What is
    /// worth telling goes into `notes`.
    ///
    /// # Errors
    ///
    /// Returns an error if a menu cannot be written, or would not start the
    /// snapshot (unless forced).
    fn write_menus(
        &self,
        exchange: &Exchange<'_>,
        notes: &mut Vec<String>
    ) -> Result<()> {
        let Some(kind) = exchange.kind else {
            return Ok(());
        };
        let Exchange {
            source,
            staged,
            boot,
            earlier,
            kernels,
            ..
        } = *exchange;
        let number = exchange.previous.number;
        // The kernel its record names.
        let undo = exchange.before.last().filter(|k| k.initrd.is_some());
        if undo.is_none() {
            notes.push(format!(
                "the replaced root had no kernel to start with, so snapshot \
                 {number} is not in the boot menu"
            ));
        }
        if self.layout.separate_boot {
            notes.extend(keep_kernels(&self.root, &self.root, source));
        }
        match kind {
            MenuKind::Shared => {
                if !kernels.is_empty() {
                    notes.extend(
                        self.runner.write_menu(&self.root, boot, kernels)?
                    );
                }
                let (entries, more) = self.menu_entries(&self.root, earlier)?;
                notes.extend(more);
                let written = self
                    .runner
                    .write_entries(&self.root, boot, &entries)
                    .and_then(|()| {
                        if undo.is_some() {
                            has_entry(&entries, number)?;
                        }
                        Ok(())
                    });
                exchange.without_undo(written, notes)
            }
            MenuKind::Grub => self.with_boot_mounts(staged, boot, || {
                if !self.layout.separate_boot {
                    notes.extend(keep_kernels(
                        exchange.current,
                        staged,
                        source
                    ));
                }
                let (entries, more) = self.menu_entries(staged, earlier)?;
                notes.extend(more);
                notes.extend(self.runner.write_grub(
                    staged,
                    boot,
                    &self.kernels_in(staged),
                    &entries
                )?);
                if undo.is_some() {
                    let listed = has_entry(&entries, number).and_then(|()| {
                        exchange.settle_grub_menu(Some(
                            &self.layout.snapshot_subvolume(number)
                        ))
                    });
                    if listed.is_ok() {
                        return Ok(());
                    }
                    exchange.without_undo(listed, notes)?;
                }
                exchange.settle_grub_menu(None)
            }),
            MenuKind::Images | MenuKind::Embedded => {
                if let Some(kernel) = undo {
                    let written = self.runner.write_image(
                        earlier,
                        &SnapshotImage {
                            number,
                            label: menu_title(exchange.previous),
                            kernel: kernel.clone(),
                            cmdline: snapshot_cmdline(
                                &earlier.cmdline,
                                &self.layout.snapshot_subvolume(number),
                                self.knows_overlay(number)
                                    && kernel
                                        .initrd
                                        .as_deref()
                                        .is_some_and(can_overlay)
                            )
                        }
                    );
                    exchange.without_undo(written, notes)?;
                }
                if kind == MenuKind::Images {
                    if !kernels.is_empty() {
                        notes.extend(
                            self.runner
                                .write_menu(&self.root, boot, kernels)?
                        );
                    }
                    return Ok(());
                }
                self.with_boot_mounts(staged, boot, || {
                    notes.extend(self.runner.write_embedded(
                        staged,
                        exchange.current,
                        boot,
                        &self.kernels_in(staged)
                    )?);
                    exchange.settle_grub_menu(None)
                })
            }
        }
    }

    /// Makes the boot menu the one it was before [`Self::write_menus`], for
    /// the root that stays, once the new one and the snapshot are deleted.
    /// `saved` is GRUB's, when both roots share it.
    fn restore_menu(
        &self,
        exchange: &Exchange<'_>,
        saved: Option<&SavedMenu>
    ) -> Result<()> {
        let Exchange {
            kind,
            current,
            earlier,
            before,
            ..
        } = *exchange;
        let number = exchange.previous.number;
        match kind {
            // The menu written went with the new root.
            None => Ok(()),
            Some(MenuKind::Grub) => saved.map_or(Ok(()), SavedMenu::restore),
            Some(MenuKind::Shared) => {
                if !before.is_empty() {
                    self.runner.write_menu(&self.root, earlier, before)?;
                }
                let (entries, _) = self.menu_entries(&self.root, earlier)?;
                self.runner.write_entries(&self.root, earlier, &entries)
            }
            Some(MenuKind::Images) => {
                self.runner.remove_image(earlier, number)?;
                if !before.is_empty() {
                    self.runner.write_menu(&self.root, earlier, before)?;
                }
                Ok(())
            }
            Some(MenuKind::Embedded) => {
                self.runner.remove_image(earlier, number)?;
                self.with_boot_mounts(current, earlier, || {
                    self.runner
                        .write_embedded(
                            current,
                            current,
                            earlier,
                            &self.kernels_in(current)
                        )
                        .map(|_| ())
                })
            }
        }
    }

    /// Runs `action` with the partitions of the boot files (`/boot`, when it
    /// is one, and the EFI partition) mounted in the root at `root` as well,
    /// so that tools running in it find them.
    fn with_boot_mounts<T>(
        &self,
        root: &Path,
        boot: &BootSettings,
        action: impl FnOnce() -> Result<T>
    ) -> Result<T> {
        let mut places = Vec::new();
        if self.layout.separate_boot {
            places.push(PathBuf::from("boot"));
        }
        let efi_dir =
            boot.bootloader.as_ref().and_then(|b| b.efi_dir.as_deref());
        // One that is a directory of the root is there already.
        if let Some(esp) = crate::secure_boot::esp_dir(&self.root, efi_dir)
            && let Ok(place) = esp.strip_prefix(&self.root)
            && place != Path::new("boot")
            && self.layout.fat_mounts.contains(&Path::new("/").join(place))
        {
            places.push(place.to_path_buf());
        }
        let mut mounted = Vec::new();
        let mut result = Ok(());
        for place in &places {
            let target = root.join(place);
            result = self.bind(&self.root.join(place), root, &target);
            if result.is_err() {
                break;
            }
            mounted.push(target);
        }
        let result = result.and_then(|()| action());
        let mut unmounted = Ok(());
        for target in mounted.iter().rev() {
            let done = run_checked(self.runner, "umount", &[arg(target)])
                .or_else(|_| {
                    run_checked(
                        self.runner,
                        "umount",
                        &["--lazy".into(), arg(target)]
                    )
                });
            if let Err(e) = done {
                unmounted = Err(e);
            }
        }
        let value = result?;
        unmounted?;
        Ok(value)
    }

    /// Mounts what is at `source` at `target`, inside the root `root`, too.
    fn bind(&self, source: &Path, root: &Path, target: &Path) -> Result<()> {
        fs::create_dir_all(target).with_context(|| {
            format!("Failed to create {}", target.display())
        })?;
        // A link would lead into the running system.
        if !fs::canonicalize(target)?.starts_with(fs::canonicalize(root)?) {
            bail!("{} leads out of its root", target.display());
        }
        run_checked(
            self.runner,
            "mount",
            &["--bind".into(), arg(source), arg(target)]
        )
        .map(|_| ())
    }

    /// Makes the writable snapshot `staged` of `source`, and the default
    /// subvolume if one is used (`own_default`).
    fn stage_root(
        &self,
        source: &Path,
        staged: &Path,
        own_default: bool
    ) -> Result<()> {
        run_checked(
            self.runner,
            "btrfs",
            &[
                "subvolume".into(),
                "snapshot".into(),
                arg(source),
                arg(staged)
            ]
        )?;
        if own_default {
            self.set_default(staged)?;
        }
        Ok(())
    }

    /// Makes the subvolume at `path` the filesystem's default. It stays so
    /// when it is renamed.
    fn set_default(&self, path: &Path) -> Result<()> {
        run_checked(
            self.runner,
            "btrfs",
            &["subvolume".into(), "set-default".into(), arg(path)]
        )
        .map(|_| ())
    }

    /// Removes what a failed rollback made: the new root at `staged`, with
    /// `current` the default subvolume again if one is used
    /// (`own_default`), and the `earlier` list of old roots.
    fn discard_staged(
        &self,
        staged: &Path,
        current: &Path,
        own_default: bool,
        earlier: &[String]
    ) {
        let result = if own_default {
            self.set_default(current)
        } else {
            Ok(())
        }
        .and_then(|()| {
            if staged.exists() {
                self.delete_subvolume(staged)?;
            }
            self.write_pending(earlier)
        });
        if let Err(e) = result {
            eprintln!("Warning: could not clean up: {e:#}");
        }
    }

    /// The boot settings for the root at `source`: its kernel parameters,
    /// with the bootloader of the running system (unless only those of
    /// `source` can be read).
    fn boot_settings(&self, source: &Path) -> BootSettings {
        let own = crate::kernel::configured_boot(source);
        let mut boot = crate::kernel::configured_boot(&self.root);
        if !own.cmdline.is_empty() {
            if boot.problem.is_some() && own.problem.is_none() {
                return own;
            }
            boot.cmdline = own.cmdline;
        }
        boot
    }

    /// What is left to do once the system runs from the root a rollback
    /// restored: deleting the old one, and writing the boot files with
    /// `regenerate`, which is told whether the kernels need it too (else
    /// only the menu does). Does nothing before that boot, or in a
    /// snapshot. Returns whether the boot files were written.
    ///
    /// # Errors
    ///
    /// Returns an error if the boot files could not be written; it is tried
    /// again the next time.
    pub fn finish_rollback(
        &self,
        regenerate: impl FnOnce(bool) -> Result<()>
    ) -> Result<bool> {
        if self.layout.booted_snapshot().is_some() || self.layout.is_replaced()
        {
            return Ok(false);
        }
        let _lock = self.lock()?;
        if let Err(e) = self.cleanup_pending() {
            eprintln!("Warning: {e:#}");
        }
        let resync = self.dir.join(RESYNC_FILE);
        let Ok(what) = fs::read_to_string(&resync) else {
            return Ok(false);
        };
        regenerate(what.trim() != "entries")?;
        fs::remove_file(&resync).with_context(|| {
            format!("Failed to remove {}", resync.display())
        })?;
        Ok(true)
    }
}

impl Exchange<'_> {
    /// `result`, of putting the snapshot of the replaced root in the boot
    /// menu; when forced, a failure is only noted.
    fn without_undo(
        &self,
        result: Result<()>,
        notes: &mut Vec<String>
    ) -> Result<()> {
        let number = self.previous.number;
        match result {
            Err(e) if self.force => {
                notes.push(format!(
                    "snapshot {number}, of the replaced root, is not in the \
                     boot menu: {e:#}"
                ));
                Ok(())
            }
            result => result.context(
                "The snapshot of the replaced root cannot be put in the boot \
                 menu, so there would be no way back if the restored system \
                 does not start ('--force' rolls back anyway)"
            )
        }
    }

    /// Makes the GRUB menu in the new root right for its final name, and
    /// checks that it starts the subvolume `undo`.
    fn settle_grub_menu(&self, undo: Option<&str>) -> Result<()> {
        snapshot_menu::settle_grub_menu(self.staged, self.old, self.main, undo)
    }
}

/// Fails when snapshot `number` is not among `entries`.
fn has_entry(entries: &[SnapshotBootEntry], number: u32) -> Result<()> {
    if entries.iter().any(|entry| entry.number == number) {
        Ok(())
    } else {
        Err(anyhow!("its kernel could not be kept in /boot"))
    }
}

/// Copies the kernels in the `/boot` of `from` that the root at `source` has
/// not installed to `/boot/zoi-retained` in `to`: `source`'s own take their
/// place when it boots, and the replaced root's snapshot needs them. So does
/// `source` for one it only kept the modules of, as its fallback. Returns
/// what could not be kept.
fn keep_kernels(from: &Path, to: &Path, source: &Path) -> Vec<String> {
    let retained = to.join(crate::kernel::RETAINED_BOOT_DIR);
    let mut notes = Vec::new();
    for kernel in boot_kernels(from) {
        if kernel.image.starts_with(&retained)
            || (crate::kernel::has_modules(source, &kernel.version)
                && !crate::kernel::only_retains(source, &kernel.version))
        {
            continue;
        }
        let Some(initrd) = &kernel.initrd else {
            continue;
        };
        let dir = retained.join(&kernel.version);
        if dir.join("vmlinuz").is_file() {
            continue;
        }
        // The image last: with it, the kernel counts as there.
        let kept = fs::create_dir_all(&dir)
            .and_then(|()| copy_whole(initrd, &dir.join("initramfs.img")))
            .and_then(|()| copy_whole(&kernel.image, &dir.join("vmlinuz")));
        if let Err(e) = kept {
            let _ = fs::remove_dir_all(&dir);
            notes.push(format!(
                "kernel {} could not be kept in /boot ({e}): undoing this \
                 rollback after the reboot needs '--force', and that kernel \
                 installed again",
                kernel.version
            ));
        }
    }
    notes
}

/// Moves the subvolume at `from` to `path` in `new_root`, where a snapshot
/// has an empty directory; whether it did.
fn move_subvolume(from: &Path, new_root: &Path, path: &str) -> bool {
    let to = new_root.join(path);
    // A link in the restored root could lead anywhere.
    let inside = to
        .parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .zip(fs::canonicalize(new_root).ok())
        .is_some_and(|(parent, root)| parent.starts_with(root));
    if !inside {
        return false;
    }
    let placeholder = match fs::symlink_metadata(&to) {
        // Refused when there is something in it.
        Ok(meta) if meta.is_dir() => fs::remove_dir(&to).is_ok(),
        Ok(_) => return false,
        Err(_) => false
    };
    let moved = fs::rename(from, &to).is_ok();
    if !moved && placeholder {
        let _ = fs::create_dir(&to);
    }
    moved
}

/// [`SnapshotManager::finish_rollback`] for the running system: `zoid` does
/// this at every start. Nothing happens on a system without snapshots, or
/// when no rollback was made.
///
/// # Errors
///
/// Returns an error if the boot files could not be written.
pub fn finish_rollback(runner: &dyn CommandRunner) -> Result<bool> {
    let Ok(manager) = SnapshotManager::detect(runner) else {
        return Ok(false);
    };
    manager.finish_rollback(|kernels| {
        if !kernels {
            return manager.sync_boot_entries().map(|_| ());
        }
        let root = Path::new("/");
        let boot = crate::kernel::configured_boot(root);
        let report = crate::kernel::regenerate_all_in(root, &boot)?;
        report.print();
        if report.errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(report.errors.join("; ")))
        }
    })
}

/// The running system's snapshot manager when `trigger` is to be
/// snapshotted under the configured `snapshots` policy; `None` (silently)
/// otherwise.
#[must_use]
pub fn manager_for(
    runner: &dyn CommandRunner,
    trigger: Trigger
) -> Option<SnapshotManager<'_>> {
    let policy = zoi_core::config::read_config()
        .map(|c| c.snapshots)
        .unwrap_or_default();
    if !policy_allows(policy, trigger) {
        return None;
    }
    SnapshotManager::detect(runner).ok()
}

/// The snapshot this `ZoiOS` system was started from, if it was: its changes
/// do not last, while `/boot` and `/home` are the real ones.
#[must_use]
pub fn running_from() -> Option<u32> {
    // Elsewhere a snapshot can be what the system always runs from, as with
    // openSUSE's snapper.
    if !zoi_core::utils::is_zoios() {
        return None;
    }
    BtrfsLayout::detect()?.booted_snapshot()
}

/// Fails when Zoi is about to change a system that runs from a snapshot:
/// the change would be lost at the next start, but what it writes to `/boot`
/// would stay, without the modules of its kernel.
///
/// # Errors
///
/// Returns an error that says how to keep the snapshot, or to leave it.
pub fn refuse_in_snapshot() -> Result<()> {
    if zoi_core::sysroot::get_sysroot().is_some() {
        return Ok(());
    }
    running_from().map_or(Ok(()), |number| bail!("{}", refusal(number)))
}

/// Why nothing is changed in a system that runs from snapshot `number`.
#[must_use]
pub fn refusal(number: u32) -> String {
    format!(
        "The system runs from snapshot {number}, where packages, kernels and \
         system settings cannot be changed: the change would be lost at the \
         next start. To keep this snapshot, run 'sudo zoi system snapshot \
         rollback' and restart. To go back to the normal system, restart"
    )
}

/// How many snapshots are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// At most this many, not counting important, manual and pinned ones; 0
    /// is no limit.
    pub limit: u32,
    /// At most this many important ones ([`is_important`]); 0 is no limit.
    pub important: u32,
    /// Fewer while less than this percentage of the filesystem is free.
    pub min_free: u32
}

/// The configured [`Retention`]: the generations limit,
/// `snapshots_keep_important` and `snapshots_min_free`.
#[must_use]
pub fn retention() -> Retention {
    let config = zoi_core::config::read_config().unwrap_or_default();
    Retention {
        limit: config.system_generations_limit,
        important: config.snapshots_keep_important,
        min_free: config.snapshots_min_free
    }
}

/// The snapshots of the system under `root`, as paths in it: they are
/// read-only.
pub(crate) fn subvolumes_in(root: &Path) -> Vec<PathBuf> {
    let dir = Path::new(SNAPSHOTS_DIR);
    fs::read_dir(root.join(dir.strip_prefix("/").unwrap_or(dir)))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join(SNAPSHOT_SUBVOLUME).is_dir())
        .map(|entry| dir.join(entry.file_name()).join(SNAPSHOT_SUBVOLUME))
        .collect()
}

/// Takes the snapshot before `trigger` when the configuration asks for
/// one and the system supports it, then prunes and rewrites the boot
/// entries. Returns the snapshot taken; a failure is printed, never
/// fatal: the change goes ahead without a snapshot.
pub fn pre_snapshot(
    runner: &dyn CommandRunner,
    trigger: Trigger,
    description: &str
) -> Option<SnapshotInfo> {
    let manager = manager_for(runner, trigger)?;
    let _lock = manager
        .lock()
        .inspect_err(|e| eprintln!("Warning: {e:#}"))
        .ok();
    match manager.create(SnapshotKind::Pre, description) {
        Ok(info) => {
            println!(
                ":: Snapshot {} of / taken before {description}.",
                info.number
            );
            for note in manager.housekeeping(retention()) {
                eprintln!("Warning: {note}");
            }
            Some(info)
        }
        Err(e) => {
            eprintln!(
                "Warning: could not snapshot / before {description}: {e:#}"
            );
            None
        }
    }
}

/// Snapshots the system that was just installed in `target`, which is not
/// running, so that what changes from then on can be compared and taken
/// back. Its boot entry is written at once, or, when that fails, by `zoid`
/// at the first start.
///
/// # Errors
///
/// Returns an error if `target` is not laid out for snapshots, or the
/// snapshot cannot be taken.
pub fn snapshot_installed(
    runner: &dyn CommandRunner,
    target: &Path,
    description: &str
) -> Result<SnapshotInfo> {
    let target = fs::canonicalize(target)?;
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    let layout = BtrfsLayout::mounted_at(&mountinfo, "", &target)
        .ok_or_else(|| anyhow!("{}", Unavailable::NoLayout))?;
    let dir = target.join(SNAPSHOTS_DIR.trim_start_matches('/'));
    let manager = SnapshotManager::new(
        runner,
        layout,
        target,
        dir,
        PathBuf::from(TOP_LEVEL_MOUNT)
    );
    manager.create_for_first_start(description)
}

/// Records on snapshot `number` the generation and transactions of the
/// change it was taken before, and whether that is `important`
/// ([`is_important`]).
///
/// # Errors
///
/// Returns an error if snapshots are unavailable or the record cannot be
/// written.
pub fn record_change(
    runner: &dyn CommandRunner,
    number: u32,
    generation: Option<u32>,
    transactions: &[String],
    important: bool
) -> Result<()> {
    let manager =
        SnapshotManager::detect(runner).map_err(|e| anyhow!("{e}"))?;
    let _lock = manager.lock()?;
    let mut info = manager.read(number)?;
    if generation.is_some() {
        info.generation = generation;
    }
    for id in transactions {
        if !info.transactions.contains(id) {
            info.transactions.push(id.clone());
        }
    }
    info.important |= important;
    manager.write(&info)
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::fmt::Write as _;

    use super::*;

    /// A runner that records what is asked for and acts it out on plain
    /// directories.
    #[derive(Default)]
    struct FakeRunner {
        /// Everything asked for, as one string each.
        calls: RefCell<Vec<String>>,
        /// What `btrfs subvolume get-default` prints.
        default: String,
        /// What fails: a call starting with this.
        fail: Option<String>,
        /// The directories, inside a root, that act as subvolumes.
        nested: Vec<String>,
        /// The free bytes and all bytes of the filesystem.
        space: Cell<(u64, u64)>,
        /// The bytes a deleted subvolume frees.
        freed: u64,
        /// Where the boot menu is, when not GRUB's in the root, or shared
        /// with a separate `/boot`.
        kind: Option<MenuKind>,
        /// The GRUB menu written lacks the snapshots.
        incomplete: bool,
        /// A file to look for each time the menu is written.
        watched: RefCell<Option<PathBuf>>,
        /// Whether it was there.
        seen: RefCell<Vec<bool>>
    }

    /// The versions of `kernels`, separated by spaces.
    fn versions(kernels: &[KernelImage]) -> String {
        kernels
            .iter()
            .map(|k| k.version.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The numbers of `entries`, separated by spaces.
    fn numbers(entries: &[SnapshotBootEntry]) -> String {
        entries
            .iter()
            .map(|e| e.number.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The name of the subvolume at `root`.
    fn name_of(root: &Path) -> String {
        root.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    impl FakeRunner {
        /// One that fails at the call starting with `call`.
        fn failing(call: &str) -> Self {
            Self {
                fail: Some(call.to_string()),
                default: "ID 5 (FS_TREE)\n".into(),
                ..Default::default()
            }
        }

        /// Records `call`; whether it is to fail.
        fn fails(&self, call: String) -> bool {
            let fails = self.fail.as_ref().is_some_and(|f| call.starts_with(f));
            self.calls.borrow_mut().push(call);
            fails
        }

        /// The position of the first call starting with `start`.
        fn position(&self, start: &str) -> usize {
            self.calls
                .borrow()
                .iter()
                .position(|call| call.starts_with(start))
                .unwrap_or_else(|| {
                    panic!("no '{start}' in {:#?}", self.calls.borrow())
                })
        }

        /// The subvolumes with something in them inside `root`.
        fn nested_in(&self, root: &str) -> Vec<&String> {
            self.nested
                .iter()
                .filter(|path| {
                    fs::read_dir(Path::new(root).join(path))
                        .is_ok_and(|mut dir| dir.next().is_some())
                })
                .collect()
        }
    }

    /// Copies the directory `from` to `to`, leaving the `nested` ones empty
    /// as btrfs does.
    fn copy_tree(from: &Path, to: &Path, nested: &[PathBuf]) {
        fs::create_dir_all(to).expect("mkdir");
        if nested.iter().any(|path| path == from) {
            return;
        }
        for entry in fs::read_dir(from).expect("read") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_tree(&entry.path(), &target, nested);
            } else {
                fs::copy(entry.path(), target).expect("copy");
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput> {
            let failed = CommandOutput {
                success: false,
                stderr: "boom".into(),
                ..Default::default()
            };
            if self.fails(format!("{program} {}", args.join(" "))) {
                return Ok(failed);
            }
            let words: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut stdout = String::new();
            match (program, words.as_slice()) {
                ("btrfs", ["subvolume", "snapshot", .., source, dest]) => {
                    let nested: Vec<PathBuf> = self
                        .nested
                        .iter()
                        .map(|path| Path::new(source).join(path))
                        .collect();
                    copy_tree(Path::new(source), Path::new(dest), &nested);
                }
                ("btrfs", ["subvolume", "delete", path]) => {
                    if !self.nested_in(path).is_empty() {
                        return Ok(failed);
                    }
                    fs::remove_dir_all(path)?;
                    let (free, all) = self.space.get();
                    self.space.set((free + self.freed, all));
                }
                ("btrfs", ["subvolume", "list", "-o", root]) => {
                    let name = Path::new(root)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    for path in self.nested_in(root) {
                        let _ = writeln!(
                            stdout,
                            "ID 300 gen 7 top level 256 path {name}/{path}"
                        );
                    }
                }
                // What is mounted hides what is there.
                ("mount", ["--bind", source, target]) => {
                    let target = Path::new(target);
                    fs::rename(target, target.with_extension("hidden"))?;
                    copy_tree(Path::new(source), target, &[]);
                }
                ("umount", [target]) => {
                    let target = Path::new(target);
                    let hidden = target.with_extension("hidden");
                    if hidden.exists() {
                        fs::remove_dir_all(target)?;
                        fs::rename(hidden, target)?;
                    }
                }
                ("btrfs", ["subvolume", "get-default", _]) => {
                    stdout.clone_from(&self.default);
                }
                _ => {}
            }
            Ok(CommandOutput {
                success: true,
                stdout,
                stderr: String::new()
            })
        }

        fn exchange(&self, a: &Path, b: &Path) -> Result<()> {
            if self.fails(format!("exchange {} {}", a.display(), b.display())) {
                bail!("boom");
            }
            let spare = a.with_extension("spare");
            fs::rename(a, &spare)?;
            fs::rename(b, a)?;
            fs::rename(&spare, b)?;
            Ok(())
        }

        fn space(&self, _: &Path) -> Result<(u64, u64)> {
            Ok(self.space.get())
        }

        fn write_menu(
            &self,
            _: &Path,
            _: &BootSettings,
            kernels: &[KernelImage]
        ) -> Result<Vec<String>> {
            if let Some(file) = &*self.watched.borrow() {
                self.seen.borrow_mut().push(file.exists());
            }
            if self.fails(format!("menu {}", versions(kernels))) {
                bail!("boom");
            }
            Ok(Vec::new())
        }

        fn menu_kind(
            &self,
            separate_boot: bool,
            _: &BootSettings
        ) -> Result<MenuKind> {
            if self.fails("kind".into()) {
                bail!("boom");
            }
            Ok(self.kind.unwrap_or(if separate_boot {
                MenuKind::Shared
            } else {
                MenuKind::Grub
            }))
        }

        fn write_entries(
            &self,
            _: &Path,
            _: &BootSettings,
            entries: &[SnapshotBootEntry]
        ) -> Result<()> {
            if self.fails(format!("entries {}", numbers(entries))) {
                bail!("boom");
            }
            Ok(())
        }

        fn write_grub(
            &self,
            root: &Path,
            _: &BootSettings,
            kernels: &[KernelImage],
            entries: &[SnapshotBootEntry]
        ) -> Result<Vec<String>> {
            let name = name_of(root);
            let (kernels, listed) = (versions(kernels), numbers(entries));
            if self.fails(format!("grub {name}: {kernels}, {listed}")) {
                bail!("boom");
            }
            // GRUB names files from the top of the filesystem.
            let mut menu = String::new();
            for entry in entries.iter().filter(|_| !self.incomplete) {
                let _ = writeln!(
                    menu,
                    "linux /{name}{} {}",
                    entry.kernel.display(),
                    entry.cmdline
                );
            }
            fs::create_dir_all(root.join("boot/grub"))?;
            fs::write(root.join("boot/grub/grub.cfg"), menu)?;
            Ok(Vec::new())
        }

        fn write_image(
            &self,
            _: &BootSettings,
            image: &SnapshotImage
        ) -> Result<()> {
            let (number, kernel) = (image.number, &image.kernel.version);
            if self.fails(format!("image {number} {kernel} {}", image.cmdline))
            {
                bail!("boom");
            }
            Ok(())
        }

        fn remove_image(&self, _: &BootSettings, number: u32) -> Result<()> {
            if self.fails(format!("remove-image {number}")) {
                bail!("boom");
            }
            Ok(())
        }

        fn write_embedded(
            &self,
            root: &Path,
            built_by: &Path,
            _: &BootSettings,
            kernels: &[KernelImage]
        ) -> Result<Vec<String>> {
            let name = name_of(root);
            if self.fails(format!(
                "embedded {name} after {}: {}",
                name_of(built_by),
                versions(kernels)
            )) {
                bail!("boom");
            }
            if name.contains(OLD_ROOT) {
                fs::create_dir_all(root.join("boot/grub"))?;
                fs::write(root.join("boot/grub/grub.cfg"), "")?;
            }
            Ok(Vec::new())
        }
    }

    /// A Parlex-like layout on `/dev/vda2`.
    fn layout(root: &str) -> BtrfsLayout {
        BtrfsLayout {
            device: "/dev/vda2".into(),
            root_subvolume: root.into(),
            snapshots_subvolume: "@snapshots".into(),
            separate_boot: false,
            fat_mounts: Vec::new()
        }
    }

    /// A root with a kernel, a snapshots directory and a top-level mount
    /// point holding `@` and `@snapshots`, under a temporary directory.
    struct Fixture {
        /// The temporary directory.
        dir: tempfile::TempDir
    }

    /// Installs the modules of kernel `version` in `root`.
    fn add_modules(root: &Path, version: &str) {
        let tree = root.join("usr/lib/modules").join(version);
        fs::create_dir_all(&tree).expect("modules");
        fs::write(tree.join("modules.builtin"), "").expect("builtin");
    }

    /// An x86 kernel image that says it is `version`.
    fn image_of(version: &str) -> Vec<u8> {
        let mut image = vec![0_u8; 0x202];
        image.extend(b"HdrS");
        image.resize(0x20e, 0);
        image.extend(0x40_u16.to_le_bytes());
        image.resize(0x240, 0);
        image.extend(format!("{version} (zoi@build) #1\0").as_bytes());
        image
    }

    impl Fixture {
        /// Creates the directories.
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let root = dir.path().join("root");
            add_modules(&root, "6.12.1");
            fs::create_dir_all(root.join("boot")).expect("boot");
            fs::write(root.join("boot/vmlinuz-6.12.1"), "k").expect("kernel");
            fs::write(root.join("boot/initramfs-6.12.1.img"), "i")
                .expect("initrd");
            copy_tree(&root, &dir.path().join("top/@"), &[]);
            // The snapshots directory is `@snapshots` seen through the
            // top-level mount, as on a real system.
            fs::create_dir_all(dir.path().join("top/@snapshots"))
                .expect("@snapshots");
            Self { dir }
        }

        /// A manager over the fixture.
        fn manager<'a>(
            &self,
            runner: &'a FakeRunner,
            root_subvolume: &str
        ) -> SnapshotManager<'a> {
            SnapshotManager::new(
                runner,
                layout(root_subvolume),
                self.dir.path().join("root"),
                self.dir.path().join("top/@snapshots"),
                self.dir.path().join("top")
            )
        }

        /// A manager for a system whose `/boot` is a partition of its own.
        fn with_boot_partition<'a>(
            &self,
            runner: &'a FakeRunner,
            root_subvolume: &str
        ) -> SnapshotManager<'a> {
            let mut manager = self.manager(runner, root_subvolume);
            manager.layout.separate_boot = true;
            manager
        }

        /// `path` seen from the top-level subvolume.
        fn top(&self, path: &str) -> PathBuf {
            self.dir.path().join("top").join(path)
        }

        /// Everything there is in the top-level subvolume but the record of
        /// the last number.
        fn names(&self) -> Vec<String> {
            let mut names = Vec::new();
            for dir in ["", "@snapshots"] {
                for entry in fs::read_dir(self.top(dir)).expect("read") {
                    let name = entry.expect("entry").file_name();
                    names.push(name.to_string_lossy().into_owned());
                }
            }
            // The note has a test of its own.
            names
                .retain(|name| name != LAST_NUMBER_FILE && name != RESYNC_FILE);
            names.sort();
            names
        }

        /// Every file in the root subvolume `@`, with what is in it.
        fn root_files(&self) -> Vec<(PathBuf, Vec<u8>)> {
            let mut files = Vec::new();
            let mut dirs = vec![self.top("@")];
            while let Some(dir) = dirs.pop() {
                for entry in fs::read_dir(dir).expect("read") {
                    let path = entry.expect("entry").path();
                    if path.is_dir() {
                        dirs.push(path);
                    } else {
                        let content = fs::read(&path).expect("read");
                        files.push((path, content));
                    }
                }
            }
            files.sort();
            files
        }

        /// Updates `@`, with its own `/boot`, to kernel 6.13.0.
        fn update_kernel_in_root(&self) {
            let root = self.top("@");
            fs::remove_dir_all(root.join("usr/lib/modules")).expect("rm");
            fs::remove_dir_all(root.join("boot")).expect("rm");
            fs::create_dir_all(root.join("boot")).expect("mkdir");
            add_modules(&root, "6.13.0");
            fs::write(root.join("boot/vmlinuz-6.13.0"), image_of("6.13.0"))
                .expect("image");
            fs::write(root.join("boot/initramfs-6.13.0.img"), "new")
                .expect("initrd");
        }

        /// Updates the system to kernel 6.13.0 as Zoi does, with `/boot` on
        /// a partition of its own: the old kernel is kept beside the new.
        fn update_kernel(&self) {
            let root = self.dir.path().join("root");
            let kept = root.join("boot/zoi-retained/6.12.1");
            fs::create_dir_all(&kept).expect("mkdir");
            fs::write(kept.join("vmlinuz"), image_of("6.12.1")).expect("image");
            fs::write(kept.join("initramfs.img"), "old").expect("initrd");
            for name in ["vmlinuz-6.12.1", "initramfs-6.12.1.img"] {
                fs::remove_file(root.join("boot").join(name)).expect("rm");
            }
            fs::write(root.join("boot/vmlinuz-linux"), image_of("6.13.0"))
                .expect("image");
            fs::write(root.join("boot/initramfs-linux.img"), "new")
                .expect("initrd");
            for root in [root, self.top("@")] {
                add_modules(&root, "6.13.0");
                fs::write(
                    root.join("usr/lib/modules/6.13.0/pkgbase"),
                    "linux\n"
                )
                .expect("pkgbase");
            }
        }
    }

    #[test]
    fn mountinfo_finds_root_and_snapshots_subvolumes() {
        let mountinfo = "\
22 1 0:21 /@ / rw,noatime shared:1 - btrfs /dev/vda2 rw,subvol=/@
23 22 0:21 /@snapshots /.snapshots rw shared:2 - btrfs /dev/vda2 rw
24 22 0:21 /@home /home rw shared:3 - btrfs /dev/vda2 rw
25 22 8:1 / /boot rw shared:4 - vfat /dev/vda1 rw
";
        let with_boot = BtrfsLayout {
            separate_boot: true,
            fat_mounts: vec!["/boot".into()],
            ..layout("@")
        };
        assert_eq!(BtrfsLayout::from_mountinfo(mountinfo, ""), Some(with_boot));
        // ext4 root: nothing.
        let ext4 = "22 1 8:2 / / rw - ext4 /dev/vda2 rw\n";
        assert_eq!(BtrfsLayout::from_mountinfo(ext4, ""), None);
        // btrfs root without /.snapshots: nothing.
        let bare = "22 1 0:21 /@ / rw - btrfs /dev/vda2 rw\n";
        assert_eq!(BtrfsLayout::from_mountinfo(bare, ""), None);
        // Booted into a snapshot.
        let booted = mountinfo
            .replace("/@ / rw,noatime", "/@snapshots/7/snapshot / ro,noatime");
        let found = BtrfsLayout::from_mountinfo(&booted, "").expect("layout");
        assert_eq!(found.booted_snapshot(), Some(7));
        assert_eq!(
            found.main_root_subvolume("rootflags=subvol=@root"),
            "@root"
        );
        assert_eq!(found.main_root_subvolume(""), "@");
        assert_eq!(layout("@").booted_snapshot(), None);
        // Rolled back and not started again since.
        let replaced = layout("@.zoi-old-2.zoi-old-3");
        assert!(replaced.is_replaced());
        assert_eq!(replaced.main_root_subvolume(""), "@");
    }

    /// `/proc/self/mountinfo` of a snapshot booted below a throw-away layer.
    const OVERLAID: &str = "\
50 1 0:41 / / rw,relatime shared:1 - overlay overlay \
                            rw,seclabel,lowerdir=/sysroot,upperdir=/run/\
                            systemd/overlay-sysroot/upper
66 50 0:35 /@snapshots /.snapshots rw shared:160 - btrfs /dev/mapper/root rw
67 50 0:35 /@home /home rw shared:161 - btrfs /dev/mapper/root rw
68 50 8:1 / /boot rw shared:162 - vfat /dev/vda1 rw
";

    #[test]
    fn a_snapshot_below_a_throw_away_layer_is_found() {
        let booted = "root=/dev/mapper/root \
                      rootflags=subvol=@snapshots/7/snapshot,compress=zstd ro \
                      systemd.volatile=overlay";
        let found =
            BtrfsLayout::from_mountinfo(OVERLAID, booted).expect("layout");
        assert_eq!(found.booted_snapshot(), Some(7));
        assert_eq!(found.device, "/dev/mapper/root");
        assert_eq!(found.snapshots_subvolume, "@snapshots");
        assert!(found.separate_boot);
        assert_eq!(found.main_root_subvolume(""), "@");
        // What Zoi writes for a snapshot is what it finds.
        let written = snapshot_cmdline(
            "root=/dev/mapper/root rootflags=subvol=@ rw",
            &found.snapshot_subvolume(7),
            true
        );
        assert_eq!(
            BtrfsLayout::from_mountinfo(OVERLAID, &written),
            Some(found)
        );

        // A live system, and layers over something else.
        for cmdline in [
            "",
            "rootflags=subvol=@snapshots/7/snapshot",
            "systemd.volatile=overlay",
            "rootflags=subvol=@ systemd.volatile=overlay",
            "rootflags=subvol=@snapshots-old/7/snapshot \
             systemd.volatile=overlay",
            "rootflags=subvol=@snapshots/7/snapshot systemd.volatile=state"
        ] {
            assert_eq!(
                BtrfsLayout::from_mountinfo(OVERLAID, cmdline),
                None,
                "{cmdline}"
            );
        }
        let bare = OVERLAID.replace("/.snapshots", "/old");
        assert_eq!(BtrfsLayout::from_mountinfo(&bare, booted), None);
    }

    #[test]
    fn a_refusal_says_how_to_keep_the_snapshot_and_how_to_leave_it() {
        let text = refusal(7);
        assert!(text.contains("from snapshot 7"), "{text}");
        assert!(
            text.contains("'sudo zoi system snapshot rollback'"),
            "{text}"
        );
        assert!(text.contains("go back to the normal system"), "{text}");
    }

    #[test]
    fn mountinfo_escapes_are_undone() {
        assert_eq!(unescape_mountinfo("/a\\040b"), "/a b");
        assert_eq!(unescape_mountinfo("/plain"), "/plain");
    }

    #[test]
    fn snapshot_cmdline_points_rootflags_at_the_snapshot() {
        assert_eq!(
            snapshot_cmdline(
                "root=/dev/mapper/root rootflags=subvol=@,compress=zstd rw \
                 quiet",
                "@snapshots/3/snapshot",
                false
            ),
            "root=/dev/mapper/root \
             rootflags=subvol=@snapshots/3/snapshot,compress=zstd ro quiet"
        );
        assert_eq!(
            snapshot_cmdline("root=UUID=x", "@snapshots/1/snapshot", false),
            "root=UUID=x rootflags=subvol=@snapshots/1/snapshot"
        );
        // Another layer than Zoi's could not be found again.
        assert_eq!(
            snapshot_cmdline(
                "rootflags=subvol=@ systemd.volatile=state rw",
                "@snapshots/1/snapshot",
                true
            ),
            "rootflags=subvol=@snapshots/1/snapshot ro \
             systemd.volatile=overlay systemd.mask=systemd-remount-fs.service"
        );
    }

    #[test]
    fn policy_decides_which_changes_are_snapshotted() {
        use SnapshotPolicy as P;
        assert!(policy_allows(P::Upgrades, Trigger::Apply));
        assert!(policy_allows(P::Upgrades, Trigger::Update));
        assert!(!policy_allows(P::Upgrades, Trigger::Install));
        assert!(policy_allows(P::Auto, Trigger::Uninstall));
        assert!(policy_allows(P::ApplyOnly, Trigger::Rollback));
        assert!(!policy_allows(P::ApplyOnly, Trigger::Update));
        assert!(!policy_allows(P::Off, Trigger::Apply));
    }

    #[test]
    fn create_list_prune_and_delete() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");

        let first = manager
            .create(SnapshotKind::Pre, "zoi system apply")
            .expect("create");
        assert_eq!(first.number, 1);
        assert_eq!(first.kernel.as_deref(), Some("6.12.1"));
        let root = fixture.dir.path().join("root");
        let dest = fixture.dir.path().join("top/@snapshots/1/snapshot");
        assert_eq!(
            runner.calls.borrow().as_slice(),
            [format!(
                "btrfs subvolume snapshot -r {} {}",
                root.display(),
                dest.display()
            )]
        );

        for i in 0..3 {
            manager
                .create(SnapshotKind::Pre, &format!("update {i}"))
                .expect("create");
        }
        manager.set_pinned(1, true).expect("pin");
        let numbers = |m: &SnapshotManager<'_>| -> Vec<u32> {
            m.list().expect("list").iter().map(|s| s.number).collect()
        };
        assert_eq!(numbers(&manager), [1, 2, 3, 4]);

        // The pinned one stays and does not count; the oldest others go.
        assert_eq!(manager.prune(3, 4).expect("prune"), [0_u32; 0]);
        assert_eq!(manager.prune(1, 4).expect("prune"), [2, 3]);
        assert_eq!(numbers(&manager), [1, 4]);
        assert!(!fixture.dir.path().join("top/@snapshots/2").exists());

        // A failed snapshot leaves nothing behind.
        let failing = FakeRunner {
            fail: Some("btrfs subvolume snapshot".into()),
            ..Default::default()
        };
        let broken = fixture.manager(&failing, "@");
        assert!(broken.create(SnapshotKind::Manual, "x").is_err());
        assert_eq!(numbers(&manager), [1, 4]);
        assert!(!fixture.dir.path().join("top/@snapshots/5").exists());

        manager.delete(4).expect("delete");
        assert_eq!(numbers(&manager), [1]);
        assert!(manager.delete(9).is_err());
    }

    #[test]
    fn the_snapshot_the_system_runs_from_is_kept() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        for _ in 0..3 {
            manager.create(SnapshotKind::Pre, "x").expect("create");
        }
        let booted = fixture.manager(&runner, "@snapshots/1/snapshot");
        assert!(booted.delete(1).is_err());
        assert_eq!(booted.prune(1, 4).expect("prune"), [2]);
    }

    #[test]
    fn the_newest_snapshot_is_never_pruned() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        for number in 1..=4 {
            manager.create(SnapshotKind::Pre, "x").expect("create");
            manager.set_pinned(number, true).expect("pin");
        }
        manager.create(SnapshotKind::Pre, "x").expect("create");
        assert_eq!(manager.prune(4, 4).expect("prune"), [] as [u32; 0]);
        assert_eq!(manager.prune(1, 4).expect("prune"), [] as [u32; 0]);
        assert_eq!(manager.list().expect("list").len(), 5);
    }

    #[cfg(unix)]
    #[test]
    fn only_root_can_hold_the_lock() {
        use std::os::unix::fs::PermissionsExt as _;

        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let _lock = fixture.manager(&runner, "@").lock().expect("lock");
        let meta = fs::metadata(fixture.top("@snapshots").join(LOCK_FILE))
            .expect("meta");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_number_is_not_used_again() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        manager.delete(2).expect("delete");
        let next = manager.create(SnapshotKind::Pre, "x").expect("create");
        assert_eq!(next.number, 3);
    }

    #[test]
    fn an_interrupted_snapshot_is_cleaned_up() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        // The record was written, the snapshot was not made.
        fs::remove_dir_all(fixture.top("@snapshots/1/snapshot")).expect("rm");
        let listed = manager.list().expect("list");
        assert_eq!(listed.iter().map(|s| s.number).collect::<Vec<_>>(), [2]);
        manager.prune(4, 4).expect("prune");
        assert!(!fixture.top("@snapshots/1").exists());
        assert!(fixture.top("@snapshots/2").exists());
    }

    #[test]
    fn old_snapshots_make_room() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            space: Cell::new((5, 100)),
            freed: 3,
            ..Default::default()
        };
        let manager = fixture.manager(&runner, "@");
        for _ in 0..6 {
            manager.create(SnapshotKind::Pre, "x").expect("create");
        }
        // 5 % and 8 % are too little, 11 % is enough.
        assert_eq!(manager.free_space(10).expect("free"), [1, 2]);
        assert!(
            runner.position("timeout 60 btrfs subvolume sync")
                > runner.position("btrfs subvolume delete"),
            "the freed space is waited for"
        );
        assert_eq!(manager.free_space(0).expect("free"), [] as [u32; 0]);
        // The last two stay, however full it is.
        assert_eq!(manager.free_space(100).expect("free"), [3, 4]);
        assert_eq!(manager.free_space(100).expect("free"), [] as [u32; 0]);
    }

    /// Marks snapshot `number` as taken before an important change.
    fn mark_important(manager: &SnapshotManager<'_>, number: u32) {
        let mut info = manager.read(number).expect("read");
        info.important = true;
        manager.write(&info).expect("write");
    }

    #[test]
    fn small_changes_do_not_push_out_other_snapshots() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager
            .create(SnapshotKind::Manual, "mine")
            .expect("create");
        for number in 2..=4 {
            manager.create(SnapshotKind::Pre, "kernel").expect("create");
            mark_important(&manager, number);
        }
        for _ in 0..10 {
            manager.create(SnapshotKind::Pre, "small").expect("create");
        }
        // Of 5 to 14 two stay, of 2 to 4 also two, and the manual one.
        let deleted = manager.prune(2, 2).expect("prune");
        assert_eq!(deleted, [5, 6, 7, 8, 9, 10, 11, 12, 2]);
        let left: Vec<u32> = manager
            .list()
            .expect("list")
            .iter()
            .map(|s| s.number)
            .collect();
        assert_eq!(left, [1, 3, 4, 13, 14]);
        assert_eq!(manager.prune(0, 0).expect("prune"), [] as [u32; 0]);
    }

    #[test]
    fn manual_and_important_snapshots_go_last_for_space() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            space: Cell::new((0, 100)),
            freed: 1,
            ..Default::default()
        };
        let manager = fixture.manager(&runner, "@");
        manager
            .create(SnapshotKind::Manual, "mine")
            .expect("create");
        manager.create(SnapshotKind::Pre, "kernel").expect("create");
        mark_important(&manager, 2);
        for _ in 0..4 {
            manager.create(SnapshotKind::Pre, "small").expect("create");
        }
        assert_eq!(manager.free_space(2).expect("free"), [3, 4]);
        assert_eq!(manager.free_space(100).expect("free"), [2, 1]);
        assert_eq!(manager.list().expect("list").len(), 2);
    }

    #[test]
    fn the_snapshots_of_another_root_are_found() {
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(subvolumes_in(root.path()).len(), 0);
        let dir = root.path().join(".snapshots");
        fs::create_dir_all(dir.join("3/snapshot")).expect("mkdir");
        fs::create_dir_all(dir.join("4")).expect("mkdir");
        assert_eq!(
            subvolumes_in(root.path()),
            [PathBuf::from("/.snapshots/3/snapshot")]
        );
    }

    #[test]
    fn records_from_before_have_no_class() {
        let info: SnapshotInfo = serde_json::from_str(
            r#"{"number": 3, "created_at": "2026-01-01T00:00:00Z",
                "kind": "pre", "description": "zoi update"}"#
        )
        .expect("an old record");
        assert!(!info.important);
        assert_eq!(info.class(), Class::Normal);
    }

    #[test]
    fn what_the_system_starts_with_is_important() {
        let important = |package: &str, file: &str| {
            is_important(&[package.to_string()], &[file.to_string()])
        };
        for (package, file) in [
            ("linux-custom", "${usrroot}/usr/lib/modules/6.12.1/vmlinuz"),
            ("dracut", "${usrroot}/usr/lib/dracut/dracut-init.sh"),
            ("glibc", "${usrroot}/usr/lib/libc.so.6"),
            ("systemd", "${usrroot}/usr/lib/systemd/systemd"),
            ("limine", "${usrroot}/usr/share/limine/BOOTX64.EFI")
        ] {
            assert!(important(package, file), "{package}");
        }
        assert!(!important("vim", "${usrroot}/usr/bin/vim"));
    }

    #[test]
    fn a_new_system_is_found_where_it_is_mounted() {
        let mountinfo = [
            "22 1 0:21 / / rw - overlay airootfs rw",
            "30 22 0:30 /@ /mnt rw - btrfs /dev/vda2 rw,subvol=/@",
            "31 30 0:30 /@snapshots /mnt/.snapshots rw - btrfs /dev/vda2 rw",
            "32 30 8:1 / /mnt/boot rw - vfat /dev/vda1 rw"
        ]
        .join("\n");
        let found = BtrfsLayout::mounted_at(&mountinfo, "", Path::new("/mnt"))
            .expect("layout");
        assert_eq!(found.root_subvolume, "@");
        assert_eq!(found.snapshots_subvolume, "@snapshots");
        assert!(found.separate_boot);
        assert_eq!(BtrfsLayout::from_mountinfo(&mountinfo, ""), None);
    }

    #[test]
    fn the_first_snapshot_is_in_the_menu_before_the_first_start() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager
            .create_for_first_start("after installation")
            .expect("create");
        assert!(
            runner.position("btrfs subvolume snapshot")
                < runner.position("entries 1")
        );
        assert!(!manager.needs_resync());
    }

    #[test]
    fn the_first_start_writes_an_entry_that_could_not_be_written() {
        let fixture = Fixture::new();
        let runner = FakeRunner::failing("entries");
        let manager = fixture.manager(&runner, "@");
        let info = manager
            .create_for_first_start("after installation")
            .expect("create");
        assert_eq!((info.number, info.kind), (1, SnapshotKind::Manual));
        assert_eq!(info.kernel.as_deref(), Some("6.12.1"));
        let mut kernels = None;
        let written = manager
            .finish_rollback(|with| {
                kernels = Some(with);
                Ok(())
            })
            .expect("finish");
        assert!(written);
        assert_eq!(kernels, Some(false), "only the entries are written");
        assert!(!manager.finish_rollback(|_| Ok(())).expect("once"));
    }

    /// Puts the unit that tells of a booted snapshot in `root`, as a Zoi that
    /// knows the throw-away layer does.
    fn add_notice(root: &Path) {
        let unit = root.join(NOTICE_UNIT);
        fs::create_dir_all(unit.parent().expect("dir")).expect("mkdir");
        fs::write(unit, "[Unit]").expect("unit");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_layer_needs_the_zoi_in_the_snapshot_and_its_initramfs() {
        use crate::initramfs_scan::samples::{CAPABLE, archive};

        let initrd = "boot/initramfs-6.12.1.img";
        for (knows, able) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            for kind in [MenuKind::Grub, MenuKind::Images] {
                let fixture = Fixture::new();
                let runner = FakeRunner {
                    kind: Some(kind),
                    ..Default::default()
                };
                for root in [fixture.dir.path().join("root"), fixture.top("@")]
                {
                    if knows {
                        add_notice(&root);
                    }
                    if able {
                        fs::write(root.join(initrd), archive(&CAPABLE))
                            .expect("initramfs");
                    }
                }
                let manager = fixture.manager(&runner, "@");
                manager.create(SnapshotKind::Pre, "x").expect("create");
                let (entries, _) = manager
                    .menu_entries(&manager.root, &BootSettings::default())
                    .expect("entries");
                let layered = |line: &str| line.contains(OVERLAY_PARAMETER);
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    entries.iter().all(|entry| layered(&entry.cmdline)),
                    knows && able
                );
                // The way back from a rollback is one as well.
                manager.rollback(1, "", false).expect("rollback");
                let undo = if kind == MenuKind::Images {
                    let image = runner.position("image 2 ");
                    runner.calls.borrow().get(image).cloned()
                } else {
                    let menu = fixture.top("@/boot/grub/grub.cfg");
                    let menu = fs::read_to_string(menu).expect("menu");
                    menu.lines()
                        .find(|line| line.contains("@snapshots/2/"))
                        .map(str::to_string)
                };
                assert_eq!(
                    layered(&undo.expect("the way back")),
                    knows && able,
                    "{kind:?}"
                );
            }
        }
    }

    #[test]
    fn rollback_replaces_the_root_subvolume() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            default: "ID 5 (FS_TREE)\n".into(),
            ..Default::default()
        };
        let manager = fixture.manager(&runner, "@");
        let target = manager.create(SnapshotKind::Pre, "x").expect("create");
        fs::write(fixture.top("@/later"), "x").expect("write");
        runner.calls.borrow_mut().clear();

        let outcome = manager
            .rollback(target.number, "", false)
            .expect("rollback");
        assert_eq!(outcome.previous, 2);
        assert_eq!(outcome.root_subvolume, "@");
        assert!(!fixture.top("@/later").exists(), "a new @ is in place");
        assert!(fixture.top("@.zoi-old-2/later").exists(), "the old is kept");
        assert!(fixture.top("@snapshots/2/snapshot/later").exists());
        let show = |path: &str| fixture.top(path).display().to_string();
        let steps = [
            "mount -t btrfs -o subvolid=5,nosuid,nodev /dev/vda2".to_string(),
            format!("btrfs subvolume snapshot -r {}", show("@")),
            format!(
                "btrfs subvolume snapshot {} {}",
                show("@snapshots/1/snapshot"),
                show("@.zoi-old-2")
            ),
            "grub @.zoi-old-2: 6.12.1, 2 1".to_string(),
            format!("exchange {} {}", show("@.zoi-old-2"), show("@")),
            "umount".to_string()
        ];
        let positions: Vec<usize> =
            steps.iter().map(|step| runner.position(step)).collect();
        assert!(positions.is_sorted(), "{:#?}", runner.calls.borrow());
        // The default subvolume is the top-level one: left alone.
        assert!(
            !runner
                .calls
                .borrow()
                .iter()
                .any(|c| c.contains("set-default"))
        );

        // The old root is deleted once the system no longer runs from it.
        let mut running = fixture.manager(&runner, "@.zoi-old-2");
        running.cleanup_pending().expect("cleanup");
        assert!(fixture.top("@.zoi-old-2").exists());
        running = fixture.manager(&runner, "@");
        running.create(SnapshotKind::Manual, "x").expect("create");
        assert!(!fixture.top("@.zoi-old-2").exists());
        assert!(fixture.top("@").exists());
    }

    #[test]
    fn rollback_sets_the_default_subvolume_when_one_is_used() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            default: "ID 256 gen 10 top level 5 path @\n".into(),
            ..Default::default()
        };
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        manager.rollback(1, "", false).expect("rollback");
        // While it still has its first name: it stays the default.
        let set = runner.position(&format!(
            "btrfs subvolume set-default {}",
            fixture.top("@.zoi-old-2").display()
        ));
        assert!(set < runner.position("exchange"));
    }

    #[test]
    fn a_rollback_that_fails_anywhere_changes_nothing() {
        for step in [
            "mount",
            "btrfs subvolume get-default",
            "btrfs subvolume snapshot -r",
            "btrfs subvolume snapshot /",
            "kind",
            "menu",
            "entries",
            "btrfs subvolume set-default",
            "exchange"
        ] {
            let fixture = Fixture::new();
            let runner = FakeRunner::default();
            fixture
                .manager(&runner, "@")
                .create(SnapshotKind::Pre, "x")
                .expect("create");
            fs::write(fixture.top("@/marker"), "old root").expect("marker");
            let before = fixture.names();

            // The writable snapshot is of another path on each system.
            let step = if step == "btrfs subvolume snapshot /" {
                format!(
                    "btrfs subvolume snapshot {}",
                    fixture.top("@snapshots/1").display()
                )
            } else {
                step.to_string()
            };
            let mut failing = FakeRunner::failing(&step);
            if step.ends_with("set-default") {
                failing.default = "ID 256 gen 10 top level 5 path @\n".into();
                // Setting it back works.
                failing.fail = Some(format!(
                    "{step} {}",
                    fixture.top("@.zoi-old-2").display()
                ));
            }
            let broken = fixture.with_boot_partition(&failing, "@");
            assert!(broken.rollback(1, "", false).is_err(), "{step}");
            assert!(fixture.top("@/marker").is_file(), "{step}");
            assert_eq!(fixture.names(), before, "{step}");
            assert!(broken.pending().is_empty(), "{step}");
            let calls = failing.calls.borrow();
            assert!(
                calls.last().is_some_and(|c| {
                    c.starts_with("umount") || step == "mount"
                }),
                "{step}: {calls:#?}"
            );
        }
    }

    /// The power can go between the new menu and the exchange: the root that
    /// stays then gets its own boot files back when it starts.
    #[test]
    fn a_rollback_notes_the_boot_files_before_it_writes_the_menu() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.with_boot_partition(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        let note = manager.dir.join(RESYNC_FILE);
        *runner.watched.borrow_mut() = Some(note.clone());
        manager.rollback(1, "", false).expect("rollback");
        assert_eq!(*runner.seen.borrow(), [true], "there before the menu");

        // It is for the next start, not for the root that was replaced.
        assert!(manager.needs_resync());
        assert!(
            !fixture
                .with_boot_partition(&runner, "@.zoi-old-2")
                .needs_resync()
        );
        // Only the menu being due does not make it less.
        manager.note_resync(false).expect("note");
        assert_eq!(fs::read_to_string(&note).expect("note"), "kernels\n");
        manager.boot_files_written().expect("written");
        assert!(!manager.needs_resync());

        // One that fails leaves no note, unless the menu could not be
        // restored either.
        for (step, stays) in [("exchange", false), ("entries", true)] {
            let failing = FakeRunner::failing(step);
            fixture
                .with_boot_partition(&failing, "@")
                .rollback(1, "", false)
                .expect_err(step);
            assert_eq!(manager.needs_resync(), stays, "{step}");
        }
    }

    #[test]
    fn a_failed_swap_restores_the_menu_and_the_default() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        fixture
            .with_boot_partition(&runner, "@")
            .create(SnapshotKind::Pre, "x")
            .expect("create");
        fixture.update_kernel();
        let mut failing = FakeRunner::failing("exchange");
        failing.default = "ID 256 gen 10 top level 5 path @\n".into();
        let broken = fixture.with_boot_partition(&failing, "@");
        broken.rollback(1, "", false).expect_err("no exchange");
        let calls = failing.calls.borrow();
        let menus: Vec<&String> =
            calls.iter().filter(|c| c.starts_with("menu")).collect();
        assert_eq!(menus, ["menu 6.12.1", "menu 6.12.1 6.13.0"]);
        // The snapshot of the root that stays is gone, and its entry too.
        let entries: Vec<&String> =
            calls.iter().filter(|c| c.starts_with("entries")).collect();
        assert_eq!(entries, ["entries 2 1", "entries 1"]);
        let default = format!(
            "btrfs subvolume set-default {}",
            fixture.top("@").display()
        );
        assert!(calls.contains(&default), "{calls:#?}");
    }

    #[test]
    fn rollback_from_a_booted_snapshot_saves_the_real_root() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        fixture
            .manager(&runner, "@")
            .create(SnapshotKind::Pre, "x")
            .expect("create");
        fs::write(fixture.top("@/later"), "x").expect("write");
        runner.calls.borrow_mut().clear();

        let booted = fixture.manager(&runner, "@snapshots/1/snapshot");
        booted.rollback(1, "", false).expect("rollback");
        runner.position(&format!(
            "btrfs subvolume snapshot -r {} ",
            fixture.top("@").display()
        ));
        assert!(fixture.top("@snapshots/2/snapshot/later").exists());
        // Another snapshot does not take the old root away.
        booted.create(SnapshotKind::Manual, "x").expect("create");
        assert!(fixture.top("@.zoi-old-2/later").exists());
        assert!(!booted.finish_rollback(|_| Ok(())).expect("finish"));
    }

    #[test]
    fn a_second_rollback_before_the_reboot_counts() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        fs::write(fixture.top("@/later"), "x").expect("write");
        manager.rollback(1, "", false).expect("rollback");
        assert!(!fixture.top("@/later").exists());

        // Undone, with the system still running from the first root.
        let running = fixture.manager(&runner, "@.zoi-old-2");
        let outcome = running.rollback(2, "", false).expect("rollback");
        assert_eq!(outcome.root_subvolume, "@");
        assert!(fixture.top("@/later").exists(), "the undo is what boots");
        running.cleanup_pending().expect("cleanup");
        assert!(fixture.top("@.zoi-old-2").exists(), "it runs from it");
        assert!(!fixture.top("@.zoi-old-3").exists());
    }

    #[test]
    fn subvolumes_in_the_root_move_to_the_new_one() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            nested: vec!["var/lib/machines".into(), "srv/new".into()],
            ..Default::default()
        };
        let machines = fixture.top("@/var/lib/machines");
        fs::create_dir_all(&machines).expect("mkdir");
        fs::write(machines.join("disk"), "x").expect("write");
        let manager = fixture.manager(&runner, "@");
        let root = fixture.dir.path().join("root");
        fs::create_dir_all(root.join("var/lib/machines")).expect("mkdir");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        // One made since, where the snapshot has no directory for it.
        fs::create_dir_all(fixture.top("@/srv/new")).expect("mkdir");
        fs::write(fixture.top("@/srv/new/data"), "x").expect("write");

        let outcome = manager.rollback(1, "", false).expect("rollback");
        assert!(fixture.top("@/var/lib/machines/disk").exists());
        // The running system still has it.
        assert!(fixture.top("@.zoi-old-2/var/lib/machines").is_dir());
        let mount = format!(
            "mount -t btrfs -o subvol=/@/var/lib/machines {} {}",
            manager.layout.device,
            root.join("var/lib/machines").display()
        );
        assert!(runner.position("exchange") < runner.position(&mount));
        assert!(
            outcome.notes.iter().any(|n| n.contains("srv/new")),
            "{:?}",
            outcome.notes
        );
        // Its data is worth more than the space of the old root.
        manager.cleanup_pending().expect("cleanup");
        assert!(fixture.top("@.zoi-old-2/srv/new/data").exists());
        assert_eq!(manager.pending(), ["@.zoi-old-2"]);
        fs::create_dir_all(fixture.top("@/srv")).expect("mkdir");
        manager.cleanup_pending().expect("cleanup");
        assert!(fixture.top("@/srv/new/data").exists());
        assert!(!fixture.top("@.zoi-old-2").exists());
    }

    /// In a booted snapshot, nothing uses those of the replaced root.
    #[test]
    fn moved_subvolumes_are_only_mounted_in_their_running_root() {
        for (root, mounted, notes) in
            [("@", true, 1), ("@snapshots/1/snapshot", false, 0)]
        {
            let fixture = Fixture::new();
            let runner = FakeRunner {
                nested: vec!["var/lib/machines".into()],
                ..FakeRunner::failing("mount -t btrfs -o subvol=/@/")
            };
            let machines = fixture.top("@/var/lib/machines");
            fs::create_dir_all(&machines).expect("mkdir");
            fs::write(machines.join("disk"), "x").expect("write");
            let running = fixture.dir.path().join("root/var/lib/machines");
            fs::create_dir_all(running).expect("mkdir");
            fixture
                .manager(&runner, "@")
                .create(SnapshotKind::Pre, "x")
                .expect("create");
            let outcome = fixture
                .manager(&runner, root)
                .rollback(1, "root=UUID=1 rootflags=subvol=@", false)
                .expect("a mount that fails is only told");
            assert!(fixture.top("@/var/lib/machines/disk").exists());
            let tried = runner
                .calls
                .borrow()
                .iter()
                .any(|call| call.contains("subvol=/@/var/lib/machines"));
            assert_eq!(tried, mounted, "{root}");
            let told = outcome
                .notes
                .iter()
                .filter(|note| note.contains("/var/lib/machines"))
                .count();
            assert_eq!(told, notes, "{:?}", outcome.notes);
        }
    }

    #[test]
    fn the_menu_after_a_rollback_has_kernels_with_modules() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.with_boot_partition(&runner, "@");
        let old = manager.create(SnapshotKind::Pre, "x").expect("create");
        assert_eq!(old.kernel.as_deref(), Some("6.12.1"));
        fixture.update_kernel();

        manager.rollback(1, "", false).expect("rollback");
        assert!(runner.position("menu 6.12.1") < runner.position("exchange"));
        // The new kernel stays for the snapshot of the replaced root.
        let root = fixture.dir.path().join("root");
        let kept = root.join("boot/zoi-retained/6.13.0");
        assert_eq!(
            fs::read(kept.join("vmlinuz")).expect("image"),
            image_of("6.13.0")
        );
        assert!(kept.join("initramfs.img").is_file());
        let previous = manager.read(2).expect("previous");
        assert_eq!(previous.kernel.as_deref(), Some("6.13.0"));

        // The boot files are written once the restored root runs.
        let running = fixture.with_boot_partition(&runner, "@.zoi-old-2");
        assert!(!running.finish_rollback(|_| Ok(())).expect("finish"));
        manager
            .finish_rollback(|_| bail!("boom"))
            .expect_err("it is tried again");
        let mut kernels = false;
        assert!(
            manager
                .finish_rollback(|needed| {
                    kernels = needed;
                    Ok(())
                })
                .expect("finish")
        );
        assert!(kernels);
        assert!(!manager.finish_rollback(|_| Ok(())).expect("finish"));
    }

    /// Undoing a rollback across a kernel update: the restored root has the
    /// newer kernel installed, and of the older one only the modules.
    #[test]
    fn a_kernel_the_restored_root_only_retains_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (running, restored) =
            (dir.path().join("running"), dir.path().join("restored"));
        let boot = running.join("boot");
        fs::create_dir_all(&boot).expect("mkdir");
        fs::write(boot.join("vmlinuz-linux"), image_of("6.12.1"))
            .expect("image");
        fs::write(boot.join("initramfs-linux.img"), "i").expect("initramfs");
        let tree = restored.join("usr/lib/modules/6.12.1");
        fs::create_dir_all(tree.join("kernel")).expect("modules");
        let kept = boot.join("zoi-retained/6.12.1/vmlinuz");

        // Its own package's: written again when it boots.
        assert_eq!(
            keep_kernels(&running, &running, &restored),
            Vec::<String>::new()
        );
        assert!(!kept.exists());

        fs::write(tree.join(crate::kernel::RETAINED_MARKER), "")
            .expect("marker");
        assert_eq!(
            keep_kernels(&running, &running, &restored),
            Vec::<String>::new()
        );
        assert_eq!(fs::read(&kept).expect("image"), image_of("6.12.1"));
    }

    #[cfg(unix)]
    #[test]
    fn the_new_roots_menu_has_the_way_back() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        fixture.update_kernel_in_root();

        manager.rollback(1, "", false).expect("rollback");
        assert!(
            runner.position("grub @.zoi-old-2: 6.12.1, 2 1")
                < runner.position("exchange")
        );
        // The replaced root's kernel is in the new one's `/boot`, and the
        // menu names it as it is called now.
        let kernel = "boot/zoi-retained/6.13.0/vmlinuz";
        assert_eq!(
            fs::read(fixture.top("@").join(kernel)).expect("kernel"),
            image_of("6.13.0")
        );
        let menu = fs::read_to_string(fixture.top("@/boot/grub/grub.cfg"))
            .expect("menu");
        assert!(
            menu.contains(&format!(
                "linux /@/{kernel} rootflags=subvol=@snapshots/2/snapshot"
            )),
            "{menu}"
        );
        assert!(!menu.contains(OLD_ROOT), "{menu}");
        // The replaced root is as it was.
        assert!(!fixture.top("@.zoi-old-2/boot/zoi-retained").exists());
    }

    #[test]
    fn every_kind_of_menu_is_written_before_the_exchange() {
        use MenuKind::{Embedded, Grub, Images, Shared};
        let image = "image 2 6.12.1 rootflags=subvol=@snapshots/2/snapshot";
        for (kind, separate, steps) in [
            (Shared, true, vec!["menu 6.12.1", "entries 2 1"]),
            (Grub, false, vec!["grub @.zoi-old-2: 6.12.1, 2 1"]),
            (
                Grub,
                true,
                vec!["mount --bind", "grub @.zoi-old-2: 6.12.1, 2 1", "umount"]
            ),
            (Images, true, vec![image, "menu 6.12.1"]),
            (Images, false, vec![image, "menu 6.12.1"]),
            (
                Embedded,
                false,
                vec![image, "embedded @.zoi-old-2 after @:"]
            ),
            (
                Embedded,
                true,
                vec![
                    image,
                    "mount --bind",
                    "embedded @.zoi-old-2 after @: 6.12.1",
                    "umount",
                ]
            )
        ] {
            let fixture = Fixture::new();
            let runner = FakeRunner {
                kind: Some(kind),
                ..Default::default()
            };
            let mut manager = fixture.manager(&runner, "@");
            manager.layout.separate_boot = separate;
            manager.create(SnapshotKind::Pre, "x").expect("create");
            manager.rollback(1, "", false).expect("rollback");
            let mut positions = vec![runner.position(&format!(
                "btrfs subvolume snapshot {}",
                fixture.top("@snapshots/1").display()
            ))];
            positions.extend(steps.iter().map(|step| runner.position(step)));
            positions.push(runner.position("exchange"));
            assert!(
                positions.is_sorted(),
                "{kind:?}: {:#?}",
                runner.calls.borrow()
            );
        }
    }

    #[test]
    fn a_menu_that_fails_leaves_everything_as_it_was() {
        use MenuKind::{Embedded, Grub, Images, Shared};
        // What fails, and what then puts the menu back.
        for (kind, separate, step, restored) in [
            (Shared, true, "entries", vec!["menu 6.12.1", "entries 1"]),
            (Grub, false, "grub", vec![]),
            (Grub, true, "grub", vec![]),
            (Grub, true, "mount --bind", vec![]),
            (Images, true, "image", vec!["remove-image 2", "menu 6.12.1"]),
            (Images, false, "menu", vec!["remove-image 2"]),
            (
                Embedded,
                false,
                "embedded @.zoi",
                vec!["remove-image 2", "embedded @ after @: 6.12.1"]
            ),
            (
                Embedded,
                true,
                "exchange",
                vec!["remove-image 2", "embedded @ after @: 6.12.1"]
            )
        ] {
            let what = format!("{kind:?} {separate} {step}");
            let fixture = Fixture::new();
            fixture
                .manager(&FakeRunner::default(), "@")
                .create(SnapshotKind::Pre, "x")
                .expect("create");
            let (names, files) = (fixture.names(), fixture.root_files());

            let mut runner = FakeRunner::failing(step);
            runner.kind = Some(kind);
            let mut manager = fixture.manager(&runner, "@");
            manager.layout.separate_boot = separate;
            let error = manager.rollback(1, "", false).expect_err(&what);
            assert!(
                format!("{error:#}").contains("was not replaced"),
                "{what}: {error:#}"
            );
            assert_eq!(fixture.names(), names, "{what}");
            assert_eq!(fixture.root_files(), files, "{what}");
            assert!(manager.pending().is_empty(), "{what}");
            let calls = runner.calls.borrow();
            // Restored once the new root is gone.
            let deleted = calls
                .iter()
                .position(|c| {
                    c.starts_with("btrfs subvolume delete")
                        && c.contains(OLD_ROOT)
                })
                .expect("the new root is deleted");
            for call in restored {
                assert!(
                    calls.iter().skip(deleted).any(|c| c.starts_with(call)),
                    "{what}: {calls:#?}"
                );
            }
        }
    }

    #[test]
    fn a_menu_without_the_way_back_needs_force() {
        let fixture = Fixture::new();
        let runner = FakeRunner {
            incomplete: true,
            ..Default::default()
        };
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        let names = fixture.names();
        let error = manager.rollback(1, "", false).expect_err("no entry");
        assert!(format!("{error:#}").contains("--force"), "{error:#}");
        assert_eq!(fixture.names(), names);
        let outcome = manager.rollback(1, "", true).expect("forced");
        assert!(
            outcome
                .notes
                .iter()
                .any(|n| n.contains("not in the boot menu")),
            "{:?}",
            outcome.notes
        );

        // Nor may there be no menu at all.
        let fixture = Fixture::new();
        let runner = FakeRunner::failing("kind");
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        assert!(manager.rollback(1, "", false).is_err());
        manager.rollback(1, "", true).expect("forced");
        assert!(!runner.calls.borrow().iter().any(|c| c.starts_with("grub")));
    }

    #[test]
    fn a_root_that_cannot_start_can_be_replaced() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        fs::remove_dir_all(fixture.top("@/boot")).expect("rm");
        let outcome = manager.rollback(1, "", false).expect("rollback");
        assert!(
            outcome.notes.iter().any(|n| n.contains("no kernel")),
            "{:?}",
            outcome.notes
        );
    }

    #[test]
    fn the_efi_partition_is_mounted_for_the_menu() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let mut manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        let esp = fixture.dir.path().join("root/boot/efi");
        fs::create_dir_all(esp.join("EFI")).expect("mkdir");
        manager.layout.fat_mounts = vec!["/boot/efi".into()];
        manager.rollback(1, "", false).expect("rollback");
        let target = fixture.top("@.zoi-old-2/boot/efi");
        let steps = [
            format!("mount --bind {} {}", esp.display(), target.display()),
            "grub".to_string(),
            format!("umount {}", target.display()),
            "exchange".to_string()
        ];
        let positions: Vec<usize> =
            steps.iter().map(|step| runner.position(step)).collect();
        assert!(positions.is_sorted(), "{:#?}", runner.calls.borrow());
        assert!(!fixture.top("@/boot/efi/EFI").exists());
    }

    #[test]
    fn grubs_menu_waits_for_the_root_that_boots() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let menu = fixture.dir.path().join("root/boot/grub/grub.cfg");
        fs::create_dir_all(fixture.dir.path().join("root/boot/grub"))
            .expect("mkdir");
        fs::write(&menu, "menu").expect("write");
        for root in ["@snapshots/1/snapshot", "@.zoi-old-2"] {
            let manager = fixture.manager(&runner, root);
            let notes = manager.sync_boot_entries().expect("sync");
            assert!(notes.iter().any(|n| n.contains("next")), "{notes:?}");
            assert_eq!(fs::read_to_string(&menu).expect("read"), "menu");
            // `zoid` does it there.
            let mut kernels = None;
            let normal = fixture.manager(&runner, "@");
            normal
                .finish_rollback(|needed| {
                    kernels = Some(needed);
                    Ok(())
                })
                .expect("finish");
            assert_eq!(kernels, Some(false), "{root}");
        }
    }

    #[test]
    fn a_snapshot_without_a_kernel_needs_force() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.with_boot_partition(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        fixture.update_kernel();
        fs::remove_dir_all(
            fixture.dir.path().join("root/boot/zoi-retained/6.12.1")
        )
        .expect("rm");
        let before = fixture.names();
        let error = manager.rollback(1, "", false).expect_err("no kernel");
        assert!(format!("{error:#}").contains("6.12.1"), "{error:#}");
        assert_eq!(fixture.names(), before);
        manager.rollback(1, "", true).expect("forced");
        assert!(fixture.top("@.zoi-old-2").exists());
    }

    #[test]
    fn a_kernel_is_what_its_image_says() {
        // Booted into a snapshot of 6.12.1, whose module tree says that
        // `/boot/vmlinuz-linux` is its kernel; an update replaced it.
        let dir = tempfile::tempdir().expect("tempdir");
        let boot = dir.path().join("boot");
        add_modules(dir.path(), "6.12.1");
        fs::write(dir.path().join("usr/lib/modules/6.12.1/pkgbase"), "linux\n")
            .expect("pkgbase");
        fs::create_dir_all(boot.join("zoi-retained/6.12.1")).expect("mkdir");
        fs::write(boot.join("zoi-retained/6.12.1/vmlinuz"), image_of("6.12.1"))
            .expect("image");
        fs::write(boot.join("vmlinuz-linux"), image_of("6.13.0"))
            .expect("image");
        fs::write(boot.join("initramfs-linux.img"), "i").expect("initrd");
        let found: Vec<(String, PathBuf)> = boot_kernels(dir.path())
            .into_iter()
            .map(|k| (k.version, k.image))
            .collect();
        assert_eq!(
            found,
            [
                ("6.13.0".to_string(), boot.join("vmlinuz-linux")),
                // Its own is what it starts with.
                (
                    "6.12.1".to_string(),
                    boot.join("zoi-retained/6.12.1/vmlinuz")
                )
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn two_directories_are_exchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir(&a).expect("mkdir");
        fs::create_dir(&b).expect("mkdir");
        fs::write(a.join("was-a"), "").expect("write");
        SystemRunner.exchange(&a, &b).expect("exchange");
        assert!(b.join("was-a").exists());
        assert!(!a.join("was-a").exists());
        assert!(SystemRunner.exchange(&a, &dir.path().join("c")).is_err());
    }

    #[test]
    fn boot_entries_need_the_recorded_kernel() {
        let snapshot = |number: u32, kernel: &str| SnapshotInfo {
            number,
            created_at: Timestamp::UNIX_EPOCH,
            kind: SnapshotKind::Pre,
            description: "zoi update 'x'".into(),
            generation: None,
            transactions: Vec::new(),
            kernel: Some(kernel.into()),
            pinned: false,
            important: false
        };
        let kernels = [crate::kernel::KernelImage {
            version: "6.12.1".into(),
            image: PathBuf::from("/nonexistent/boot/vmlinuz-6.12.1"),
            initrd: Some(PathBuf::from(
                "/nonexistent/boot/initramfs-6.12.1.img"
            )),
            modules: None
        }];
        let (entries, notes) = snapshot_boot_entries(
            &layout("@"),
            &[snapshot(1, "6.12.1"), snapshot(2, "6.1.0")],
            &kernels,
            "root=/dev/vda2 rootflags=subvol=@ rw",
            Path::new("/"),
            &|_, _| false
        );
        assert_eq!(entries.len(), 1);
        let entry = entries.first().expect("entry");
        assert_eq!(entry.number, 1);
        assert_eq!(
            entry.cmdline,
            "root=/dev/vda2 rootflags=subvol=@snapshots/1/snapshot ro"
        );
        assert_eq!(
            entry.label,
            "Snapshot 1 (1970-01-01 00:00, zoi update -x-)"
        );
        assert!(notes.first().is_some_and(|n| n.contains("snapshot 2")));
    }
}
