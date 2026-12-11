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
//! back to a snapshot (`zoi system snapshot rollback`) moves the current
//! root subvolume aside, puts a writable snapshot of the chosen one in its
//! place (`@`), and takes effect at the next boot.
//!
//! Nothing here runs on a root that is not btrfs, without a `/.snapshots`
//! subvolume, or while Zoi works on another root (`--root`, a distro
//! build): see [`SnapshotManager::detect`].
//!
//! The `btrfs` and `mount` commands run through a [`CommandRunner`], so the
//! flows can be tested without root or a btrfs filesystem.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zoi_core::types::SnapshotPolicy;

/// Where the snapshots subvolume is mounted on a running system.
pub const SNAPSHOTS_DIR: &str = "/.snapshots";

/// A snapshot's record, inside its numbered directory.
const INFO_FILE: &str = "info.json";

/// The snapshot subvolume itself, inside its numbered directory.
const SNAPSHOT_SUBVOLUME: &str = "snapshot";

/// Old root subvolumes a rollback moved aside, deleted once the system no
/// longer runs from them (in [`SNAPSHOTS_DIR`]).
const PENDING_FILE: &str = "zoi-pending-delete.json";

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

/// Runs the external commands snapshots need (`btrfs`, `mount`, `umount`).
pub trait CommandRunner {
    /// Runs `program` with `args` and waits for it.
    ///
    /// # Errors
    ///
    /// Returns an error if the program cannot be started.
    fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput>;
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
    pub pinned: bool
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
    pub snapshots_subvolume: String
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
    /// subvolumes of the same filesystem.
    #[must_use]
    pub fn from_mountinfo(mountinfo: &str) -> Option<Self> {
        let mounts: Vec<MountLine> =
            mountinfo.lines().filter_map(parse_mount_line).collect();
        // The last mount on a mount point is the one in effect.
        let find =
            |point: &str| mounts.iter().rev().find(|m| m.mount_point == point);
        let root = find("/")?;
        let snapshots = find(SNAPSHOTS_DIR)?;
        if root.fs_type != "btrfs"
            || snapshots.fs_type != "btrfs"
            || root.source != snapshots.source
        {
            return None;
        }
        let subvolume = |m: &MountLine| m.root.trim_matches('/').to_string();
        let snapshots_subvolume = subvolume(snapshots);
        if snapshots_subvolume.is_empty() {
            return None;
        }
        Some(Self {
            device: root.source.clone(),
            root_subvolume: subvolume(root),
            snapshots_subvolume
        })
    }

    /// The running system's layout, from `/proc/self/mountinfo`.
    #[must_use]
    pub fn detect() -> Option<Self> {
        Self::from_mountinfo(&fs::read_to_string("/proc/self/mountinfo").ok()?)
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

    /// The root subvolume a normal boot mounts: the one mounted at `/`,
    /// or, booted into a snapshot, the one named by `rootflags=subvol=` in
    /// `cmdline` (the configured kernel parameters), else `@`.
    #[must_use]
    pub fn main_root_subvolume(&self, cmdline: &str) -> String {
        if self.booted_snapshot().is_none() {
            return self.root_subvolume.clone();
        }
        rootflags_subvolume(cmdline)
            .filter(|s| !s.starts_with(&self.snapshots_subvolume))
            .unwrap_or_else(|| "@".to_string())
    }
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

/// `cmdline` booting `subvolume` instead: its `rootflags=` gets
/// `subvol=<subvolume>` (keeping its other flags), or one is added, and
/// `rw` becomes `ro` (a snapshot is read-only).
#[must_use]
pub fn snapshot_cmdline(cmdline: &str, subvolume: &str) -> String {
    let mut found = false;
    let mut words: Vec<String> = cmdline
        .split_whitespace()
        .filter(|word| !word.starts_with("zoi.generation="))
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
    words.join(" ")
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

/// The boot entries for `snapshots`: each boots the kernel it recorded,
/// when that kernel (with an initramfs) is still among `kernels`, with
/// `cmdline` changed to mount the snapshot as `/`. Returns the entries
/// and a note for each snapshot that gets none.
#[must_use]
pub fn snapshot_boot_entries(
    layout: &BtrfsLayout,
    snapshots: &[SnapshotInfo],
    kernels: &[crate::kernel::KernelImage],
    cmdline: &str,
    root: &Path
) -> (Vec<crate::boot::SnapshotBootEntry>, Vec<String>) {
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
        let date = snapshot.created_at.strftime("%Y-%m-%d %H:%M");
        entries.push(crate::boot::SnapshotBootEntry {
            number: snapshot.number,
            label: menu_safe(&format!(
                "Snapshot {} ({date}, {})",
                snapshot.number, snapshot.description
            )),
            kernel: crate::boot::path_on_its_filesystem_in(root, &kernel.image),
            initrd: crate::boot::path_on_its_filesystem_in(root, initrd),
            cmdline: snapshot_cmdline(
                cmdline,
                &layout.snapshot_subvolume(snapshot.number)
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

    /// Every snapshot Zoi took, oldest first. Directories without a Zoi
    /// record (another tool's snapshots) are left out.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshots directory cannot be read.
    pub fn list(&self) -> Result<Vec<SnapshotInfo>> {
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

    /// Writes a snapshot's record.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be written.
    pub fn write(&self, info: &SnapshotInfo) -> Result<()> {
        let path = self.snapshot_dir(info.number).join(INFO_FILE);
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(info)?)
            .with_context(|| format!("Failed to write {}", tmp.display()))?;
        fs::rename(&tmp, &path)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok(())
    }

    /// The number the next snapshot gets: one more than any numbered
    /// directory, Zoi's or not.
    fn next_number(&self) -> Result<u32> {
        let mut highest = 0;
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

    /// Takes a read-only snapshot of the root.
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
        let number = self.next_number()?;
        let dir = self.snapshot_dir(number);
        fs::create_dir(&dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
        let taken = run_checked(
            self.runner,
            "btrfs",
            &[
                "subvolume".into(),
                "snapshot".into(),
                "-r".into(),
                arg(&self.root),
                arg(&dir.join(SNAPSHOT_SUBVOLUME))
            ]
        );
        if let Err(e) = taken {
            let _ = fs::remove_dir_all(&dir);
            return Err(e.context("Failed to snapshot the root subvolume"));
        }
        let info = SnapshotInfo {
            number,
            created_at: Timestamp::now(),
            kind,
            description: description.to_string(),
            generation: None,
            transactions: Vec::new(),
            kernel: crate::kernel::latest_kernel(&self.root)
                .ok()
                .flatten()
                .map(|k| k.version),
            pinned: false
        };
        self.write(&info)?;
        Ok(info)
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
            run_checked(
                self.runner,
                "btrfs",
                &["subvolume".into(), "delete".into(), arg(&subvolume)]
            )?;
        }
        fs::remove_dir_all(&dir)
            .with_context(|| format!("Failed to remove {}", dir.display()))?;
        Ok(())
    }

    /// Deletes the oldest snapshots until at most `limit` are left (none
    /// when `limit` is 0), never a pinned one or the one the system runs
    /// from. Returns the numbers deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshots cannot be listed. A snapshot that
    /// cannot be deleted is reported and skipped.
    pub fn prune(&self, limit: u32) -> Result<Vec<u32>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let snapshots = self.list()?;
        let mut excess = snapshots.len().saturating_sub(limit as usize);
        let booted = self.layout.booted_snapshot();
        let mut deleted = Vec::new();
        for snapshot in snapshots {
            if excess == 0 {
                break;
            }
            if snapshot.pinned || Some(snapshot.number) == booted {
                continue;
            }
            match self.delete(snapshot.number) {
                Ok(()) => {
                    deleted.push(snapshot.number);
                    excess -= 1;
                }
                Err(e) => eprintln!(
                    "Warning: failed to delete snapshot {}: {e:#}",
                    snapshot.number
                )
            }
        }
        Ok(deleted)
    }

    /// Writes a boot entry for every snapshot into the bootloader of the
    /// root, with the root's configured kernel parameters and bootloader.
    /// Returns notes on snapshots that got none.
    ///
    /// # Errors
    ///
    /// Returns an error if no bootloader is found or its configuration
    /// cannot be written.
    pub fn sync_boot_entries(&self) -> Result<Vec<String>> {
        let boot = crate::kernel::configured_boot(&self.root);
        let snapshots = self.list()?;
        let kernels =
            crate::kernel::all_bootable_kernels(&self.root).unwrap_or_default();
        let (entries, notes) = snapshot_boot_entries(
            &self.layout,
            &snapshots,
            &kernels,
            &boot.cmdline,
            &self.root
        );
        let bootloader = crate::boot::detect_bootloader_in(
            &self.root,
            boot.bootloader.as_ref()
        )?;
        bootloader.install_snapshot_entries(&entries)?;
        Ok(notes)
    }

    /// Prunes to `limit` snapshots and rewrites the snapshot boot entries.
    /// Returns what went wrong, for printing: neither stops the change the
    /// snapshot was taken for.
    #[must_use]
    pub fn housekeeping(&self, limit: u32) -> Vec<String> {
        let mut notes = Vec::new();
        match self.prune(limit) {
            Ok(deleted) if !deleted.is_empty() => notes.push(format!(
                "deleted old snapshot(s): {}",
                deleted
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Ok(_) => {}
            Err(e) => notes.push(format!("could not prune snapshots: {e:#}"))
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
                "subvolid=5".into(),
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
        fs::write(&path, serde_json::to_string_pretty(pending)?)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok(())
    }

    /// Deletes the root subvolumes earlier rollbacks moved aside, once the
    /// system no longer runs from them (after the reboot).
    ///
    /// # Errors
    ///
    /// Returns an error if the top-level subvolume cannot be mounted.
    pub fn cleanup_pending(&self) -> Result<()> {
        let pending = self.pending();
        let (deletable, busy): (Vec<String>, Vec<String>) = pending
            .into_iter()
            .partition(|name| *name != self.layout.root_subvolume);
        if deletable.is_empty() {
            return Ok(());
        }
        self.mount_top_level()?;
        let mut left = busy;
        for name in deletable {
            let path = self.top_mount.join(&name);
            if !path.exists() {
                continue;
            }
            if let Err(e) = run_checked(
                self.runner,
                "btrfs",
                &["subvolume".into(), "delete".into(), arg(&path)]
            ) {
                eprintln!("Warning: {e:#}");
                left.push(name);
            }
        }
        let unmounted = self.unmount_top_level();
        self.write_pending(&left)?;
        unmounted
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

    /// Makes snapshot `number` the root at the next boot: the current root
    /// is snapshotted (so this can be undone), moved aside (deleted once
    /// the system has booted from the new one), and a writable snapshot of
    /// `number` takes its place under the same name. When the filesystem's
    /// default subvolume is not the top-level one (the system boots
    /// without `subvol=`), the new root becomes the default too.
    ///
    /// `cmdline` is the configured kernel command line, which names the
    /// root subvolume when the system runs from a snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot does not exist, the root is the
    /// top-level subvolume, or a step fails (a moved root is put back).
    pub fn rollback(
        &self,
        number: u32,
        cmdline: &str
    ) -> Result<RollbackOutcome> {
        let target = self.read(number)?;
        let main = self.layout.main_root_subvolume(cmdline);
        if main.is_empty() {
            bail!(
                "/ is the filesystem's top-level subvolume, which cannot be \
                 replaced by a snapshot"
            );
        }
        let previous = self.create(
            SnapshotKind::PreRollback,
            &format!("before rollback to snapshot {number}")
        )?;

        self.mount_top_level()?;
        let replaced = self.replace_root(number, &main, previous.number);
        let unmounted = self.unmount_top_level();
        let old = replaced?;
        if let Err(e) = unmounted {
            eprintln!("Warning: {e:#}");
        }

        let mut pending = self.pending();
        pending.push(old);
        if let Err(e) = self.write_pending(&pending) {
            eprintln!("Warning: {e:#}");
        }

        let mut notes = Vec::new();
        let kernels =
            crate::kernel::all_bootable_kernels(&self.root).unwrap_or_default();
        if let Some(kernel) = &target.kernel
            && !kernels.iter().any(|k| &k.version == kernel)
        {
            notes.push(format!(
                "snapshot {number} was taken with kernel {kernel}, which is \
                 no longer installed: its modules will not match the kernel \
                 that boots. Reinstall that kernel after the reboot, or \
                 choose a matching kernel in the boot menu."
            ));
        } else if let Some(kernel) = &target.kernel {
            notes.push(format!(
                "snapshot {number} was taken with kernel {kernel}: choose it \
                 in the boot menu if a newer one is the default."
            ));
        }
        Ok(RollbackOutcome {
            snapshot: number,
            previous: previous.number,
            root_subvolume: main,
            notes
        })
    }

    /// With the top-level subvolume mounted: moves `main` aside and puts a
    /// writable snapshot of snapshot `number` in its place. Returns the
    /// name `main` was moved to.
    fn replace_root(
        &self,
        number: u32,
        main: &str,
        previous: u32
    ) -> Result<String> {
        let top = &self.top_mount;
        let source = top.join(self.layout.snapshot_subvolume(number));
        if !source.exists() {
            bail!("Snapshot {number}'s subvolume is missing");
        }
        let current = top.join(main);
        let old = format!("{main}.zoi-old-{previous}");
        let moved = top.join(&old);
        fs::rename(&current, &moved).with_context(|| {
            format!(
                "Failed to move {} aside to {}",
                current.display(),
                moved.display()
            )
        })?;
        let restored = run_checked(
            self.runner,
            "btrfs",
            &[
                "subvolume".into(),
                "snapshot".into(),
                arg(&source),
                arg(&current)
            ]
        )
        .and_then(|_| {
            if self.default_is_top_level()? {
                return Ok(());
            }
            run_checked(
                self.runner,
                "btrfs",
                &["subvolume".into(), "set-default".into(), arg(&current)]
            )
            .map(|_| ())
        });
        if let Err(e) = restored {
            // Whatever was made of the new root goes, and the old one is
            // put back where the boot looks for it.
            if current.exists() {
                let _ = run_checked(
                    self.runner,
                    "btrfs",
                    &["subvolume".into(), "delete".into(), arg(&current)]
                );
            }
            if let Err(back) = fs::rename(&moved, &current) {
                return Err(e.context(format!(
                    "and moving {} back to {} failed too ({back}): move it \
                     back by hand before rebooting",
                    moved.display(),
                    current.display()
                )));
            }
            return Err(e);
        }
        Ok(old)
    }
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

/// The configured number of snapshots to keep: the generations limit.
#[must_use]
pub fn retention_limit() -> u32 {
    zoi_core::config::read_config().map_or(4, |c| c.system_generations_limit)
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
    match manager.create(SnapshotKind::Pre, description) {
        Ok(info) => {
            println!(
                ":: Snapshot {} of / taken before {description}.",
                info.number
            );
            for note in manager.housekeeping(retention_limit()) {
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

/// Records on snapshot `number` the generation and transactions of the
/// change it was taken before.
///
/// # Errors
///
/// Returns an error if snapshots are unavailable or the record cannot be
/// written.
pub fn record_change(
    runner: &dyn CommandRunner,
    number: u32,
    generation: Option<u32>,
    transactions: &[String]
) -> Result<()> {
    let manager =
        SnapshotManager::detect(runner).map_err(|e| anyhow!("{e}"))?;
    let mut info = manager.read(number)?;
    if generation.is_some() {
        info.generation = generation;
    }
    for id in transactions {
        if !info.transactions.contains(id) {
            info.transactions.push(id.clone());
        }
    }
    manager.write(&info)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A runner that records commands and acts out `btrfs subvolume
    /// snapshot` and `delete` on plain directories.
    #[derive(Default)]
    struct FakeRunner {
        /// Every command run, as one string each.
        calls: RefCell<Vec<String>>,
        /// What `btrfs subvolume get-default` prints.
        default: String,
        /// A command (prefix) that fails.
        fail: Option<String>
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<CommandOutput> {
            let line = format!("{program} {}", args.join(" "));
            self.calls.borrow_mut().push(line.clone());
            if self.fail.as_ref().is_some_and(|f| line.starts_with(f)) {
                return Ok(CommandOutput {
                    success: false,
                    stderr: "boom".into(),
                    ..Default::default()
                });
            }
            let words: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut stdout = String::new();
            match (program, words.as_slice()) {
                ("btrfs", ["subvolume", "snapshot", .., dest]) => {
                    fs::create_dir_all(dest)?;
                }
                ("btrfs", ["subvolume", "delete", path]) => {
                    fs::remove_dir_all(path)?;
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
    }

    /// A Parlex-like layout on `/dev/vda2`.
    fn layout(root: &str) -> BtrfsLayout {
        BtrfsLayout {
            device: "/dev/vda2".into(),
            root_subvolume: root.into(),
            snapshots_subvolume: "@snapshots".into()
        }
    }

    /// A root with a kernel, a snapshots directory and a top-level mount
    /// point holding `@` and `@snapshots`, under a temporary directory.
    struct Fixture {
        /// The temporary directory.
        dir: tempfile::TempDir
    }

    impl Fixture {
        /// Creates the directories.
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let root = dir.path().join("root");
            fs::create_dir_all(root.join("usr/lib/modules/6.12.1"))
                .expect("modules");
            fs::create_dir_all(root.join("boot")).expect("boot");
            fs::write(root.join("boot/vmlinuz-6.12.1"), "k").expect("kernel");
            fs::write(root.join("boot/initramfs-6.12.1.img"), "i")
                .expect("initrd");
            fs::create_dir_all(dir.path().join("top/@")).expect("@");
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
    }

    #[test]
    fn mountinfo_finds_root_and_snapshots_subvolumes() {
        let mountinfo = "\
22 1 0:21 /@ / rw,noatime shared:1 - btrfs /dev/vda2 rw,subvol=/@
23 22 0:21 /@snapshots /.snapshots rw shared:2 - btrfs /dev/vda2 rw
24 22 0:21 /@home /home rw shared:3 - btrfs /dev/vda2 rw
25 22 8:1 / /boot rw shared:4 - vfat /dev/vda1 rw
";
        assert_eq!(BtrfsLayout::from_mountinfo(mountinfo), Some(layout("@")));
        // ext4 root: nothing.
        let ext4 = "22 1 8:2 / / rw - ext4 /dev/vda2 rw\n";
        assert_eq!(BtrfsLayout::from_mountinfo(ext4), None);
        // btrfs root without /.snapshots: nothing.
        let bare = "22 1 0:21 /@ / rw - btrfs /dev/vda2 rw\n";
        assert_eq!(BtrfsLayout::from_mountinfo(bare), None);
        // Booted into a snapshot.
        let booted = mountinfo
            .replace("/@ / rw,noatime", "/@snapshots/7/snapshot / ro,noatime");
        let found = BtrfsLayout::from_mountinfo(&booted).expect("layout");
        assert_eq!(found.booted_snapshot(), Some(7));
        assert_eq!(
            found.main_root_subvolume("rootflags=subvol=@root"),
            "@root"
        );
        assert_eq!(found.main_root_subvolume(""), "@");
        assert_eq!(layout("@").booted_snapshot(), None);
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
                "@snapshots/3/snapshot"
            ),
            "root=/dev/mapper/root \
             rootflags=subvol=@snapshots/3/snapshot,compress=zstd ro quiet"
        );
        assert_eq!(
            snapshot_cmdline("root=UUID=x", "@snapshots/1/snapshot"),
            "root=UUID=x rootflags=subvol=@snapshots/1/snapshot"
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

        // The pinned one survives; the oldest unpinned ones go.
        assert_eq!(manager.prune(2).expect("prune"), [2, 3]);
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
        assert_eq!(booted.prune(1).expect("prune"), [2, 3]);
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
        runner.calls.borrow_mut().clear();

        let outcome = manager.rollback(target.number, "").expect("rollback");
        assert_eq!(outcome.previous, 2);
        assert_eq!(outcome.root_subvolume, "@");
        let top = fixture.dir.path().join("top");
        assert!(top.join("@").is_dir(), "a new @ is in place");
        assert!(top.join("@.zoi-old-2").is_dir(), "the old @ is kept");
        let calls = runner.calls.borrow();
        assert!(
            calls.iter().any(
                |c| c.starts_with("mount -t btrfs -o subvolid=5 /dev/vda2")
            )
        );
        assert!(calls.iter().any(|c| c
            == &format!(
                "btrfs subvolume snapshot {} {}",
                top.join("@snapshots/1/snapshot").display(),
                top.join("@").display()
            )));
        // The default subvolume is the top-level one: left alone.
        assert!(!calls.iter().any(|c| c.contains("set-default")));
        assert!(calls.last().is_some_and(|c| c.starts_with("umount")));
        drop(calls);

        // The old root is deleted once the system no longer runs from it.
        manager
            .create(SnapshotKind::Manual, "later")
            .expect("create");
        assert!(!top.join("@.zoi-old-2").exists());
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
        manager.rollback(1, "").expect("rollback");
        let top = fixture.dir.path().join("top");
        assert!(runner.calls.borrow().iter().any(|c| c
            == &format!(
                "btrfs subvolume set-default {}",
                top.join("@").display()
            )));
    }

    #[test]
    fn a_failed_rollback_puts_the_old_root_back() {
        let fixture = Fixture::new();
        let runner = FakeRunner::default();
        let manager = fixture.manager(&runner, "@");
        manager.create(SnapshotKind::Pre, "x").expect("create");
        let top = fixture.dir.path().join("top");
        fs::write(top.join("@/marker"), "old root").expect("marker");

        let failing = FakeRunner {
            fail: Some(format!(
                "btrfs subvolume snapshot {}",
                top.join("@snapshots/1").display()
            )),
            ..Default::default()
        };
        let broken = fixture.manager(&failing, "@");
        assert!(broken.rollback(1, "").is_err());
        assert!(top.join("@/marker").is_file(), "the old root is back");
        assert!(!top.join("@.zoi-old-2").exists());
        assert!(
            failing
                .calls
                .borrow()
                .last()
                .is_some_and(|c| { c.starts_with("umount") })
        );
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
            pinned: false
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
            Path::new("/")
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
