//! The `security({...})` block of `system.lua`: `SELinux` or `AppArmor`, and
//! kernel lockdown, which reach the kernel command line and the services.
//!
//! ```lua
//! security({
//!     access_control = "selinux", -- "apparmor", "none"
//!     lockdown = "auto",          -- "off", "integrity", "confidentiality"
//! })
//! ```
//!
//! `SELinux` and `AppArmor` are chosen with an explicit `lsm=` list on the
//! command line ([`LSM_WITH_SELINUX`], [`LSM_WITH_APPARMOR`]) rather than
//! the kernel's built-in `CONFIG_LSM`: it turns the one asked for on with
//! any kernel that has it built in, and names the kernel does not know are
//! skipped. `AppArmor` also needs `apparmor.service`, which loads its
//! profiles; `SELinux`'s policy is loaded by systemd, and every file needs a
//! label ([`prepare_selinux`]). `"none"` puts `apparmor=0 selinux=0` there.
//! Parameters already in `kernel_params` win: an `lsm=`, `apparmor=`,
//! `selinux=` or `lockdown=` there is never doubled.
//!
//! `lockdown = "auto"` is lockdown (integrity) exactly when Secure Boot is
//! on; without it, lockdown protects nothing an attacker with the disk
//! cannot undo. Lockdown disables hibernation. A kernel built to lock itself
//! down under Secure Boot ([`LOCKS_ITSELF`]) needs no parameter for it, and
//! none takes it back ([`lockdown_note`]); for others `lockdown=integrity`
//! is put on the command line.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow};
use zoi_core::selinux;

use crate::config::{AccessControl, Lockdown, SecurityConfig, SystemConfig};
use crate::kernel;
use crate::secure_boot::Policy;

/// The LSMs, in order, when `SELinux` is on: the kernel's usual stack with
/// it as the one major (exclusive) LSM.
pub const LSM_WITH_SELINUX: &str =
    "landlock,lockdown,yama,integrity,selinux,bpf";

/// The LSMs, in order, when `AppArmor` is on.
pub const LSM_WITH_APPARMOR: &str =
    "landlock,lockdown,yama,integrity,apparmor,bpf";

/// The option of a kernel that locks itself down under UEFI Secure Boot.
pub(crate) const LOCKS_ITSELF: &str = "CONFIG_LOCK_DOWN_IN_EFI_SECURE_BOOT=y";

/// The unit loading the `AppArmor` profiles at boot.
pub const APPARMOR_SERVICE: &str = "apparmor.service";

/// The file, relative to the system root, that has the next start with
/// `SELinux` label every file.
const AUTORELABEL: &str = ".autorelabel";

/// Whether `apparmor.service` is installed under `root`.
#[must_use]
pub fn has_apparmor(root: &Path) -> bool {
    [
        "usr/lib/systemd/system",
        "etc/systemd/system",
        "lib/systemd/system"
    ]
    .iter()
    .any(|dir| root.join(dir).join(APPARMOR_SERVICE).is_file())
}

/// What confines programs in the system under `root` configured with
/// `security`. When nothing is asked for it is what the system has: `SELinux`
/// with a policy its configuration does not turn off, else `AppArmor`, else
/// `None`.
#[must_use]
pub fn access_control(
    root: &Path,
    security: Option<&SecurityConfig>
) -> Option<AccessControl> {
    security.and_then(|s| s.access_control).or_else(|| {
        if selinux::file_contexts(root).is_some() {
            Some(AccessControl::Selinux)
        } else {
            has_apparmor(root).then_some(AccessControl::Apparmor)
        }
    })
}

/// The `lockdown` of the `security({...})` of `config`.
pub(crate) fn lockdown_setting(config: &SystemConfig) -> Lockdown {
    config
        .security
        .as_ref()
        .and_then(|security| security.lockdown)
        .unwrap_or_default()
}

/// The kernels of the system under `root`, those kept from earlier updates
/// as well, that lock themselves down under Secure Boot, and those that do
/// not. By their module trees: during an installation `/boot` is still
/// empty.
fn kernels_by_lockdown(root: &Path) -> (Vec<String>, Vec<String>) {
    kernel::installed_versions(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|version| {
            kernel::kernel_image_of(root, version).is_some()
                || kernel::only_retains(root, version)
        })
        .partition(|version| kernel::has_option(root, version, LOCKS_ITSELF))
}

/// What to say when `setting` turns lockdown off for the system under
/// `root`, but the Secure Boot of `policy` is on and a kernel locks itself
/// down then.
#[must_use]
pub fn lockdown_note(
    root: &Path,
    setting: Lockdown,
    policy: &Policy
) -> Option<String> {
    if setting != Lockdown::Off || !policy.starts_secured(root) {
        return None;
    }
    let (locking, _) = kernels_by_lockdown(root);
    (!locking.is_empty()).then(|| {
        format!(
            "lockdown = \"off\" has no effect while Secure Boot is on: kernel \
             {} locks itself down then. Turn Secure Boot off in the \
             firmware's settings to run without lockdown",
            locking.join(", ")
        )
    })
}

/// The `lockdown=` mode for `setting`, given whether the kernel has to be
/// told to lock itself down for Secure Boot; `None` puts none on the command
/// line.
#[must_use]
pub fn lockdown_mode(setting: Lockdown, needed: bool) -> Option<&'static str> {
    match setting {
        Lockdown::Auto if needed => Some("integrity"),
        Lockdown::Auto | Lockdown::Off => None,
        Lockdown::Integrity => Some("integrity"),
        Lockdown::Confidentiality => Some("confidentiality")
    }
}

/// Whether the command line `cmdline` already sets `key` (`lsm`,
/// `lockdown`, ...).
fn has_param(cmdline: &str, key: &str) -> bool {
    cmdline
        .split_whitespace()
        .any(|word| word.split_once('=').is_some_and(|(k, _)| k == key))
}

/// The kernel command line: `user` (the `kernel_params`) with the
/// security parameters added, unless `user` sets them itself.
#[must_use]
pub fn kernel_cmdline(
    user: &str,
    access_control: Option<AccessControl>,
    lockdown: Option<&str>
) -> String {
    let mut params: Vec<String> =
        user.split_whitespace().map(str::to_string).collect();
    let lsm_chosen = has_param(user, "lsm");
    let mut lsm = |list: &str| {
        if !lsm_chosen && !has_param(user, "security") {
            params.push(format!("lsm={list}"));
        }
    };
    match access_control {
        Some(AccessControl::Selinux) => lsm(LSM_WITH_SELINUX),
        Some(AccessControl::Apparmor) => lsm(LSM_WITH_APPARMOR),
        off => {
            // Unset leaves SELinux as the distribution has it.
            let keys: &[&str] = if off.is_some() {
                &["apparmor", "selinux"]
            } else {
                &["apparmor"]
            };
            for key in keys {
                if !lsm_chosen && !has_param(user, key) {
                    params.push(format!("{key}=0"));
                }
            }
        }
    }
    if let Some(mode) = lockdown
        && !has_param(user, "lockdown")
    {
        params.push(format!("lockdown={mode}"));
    }
    params.join(" ")
}

/// The kernel command line of the system under `root` configured with
/// `config`: its `kernel_params` with the `security({...})` parameters,
/// the lockdown following the Secure Boot policy of its
/// `secure_boot({...})`.
#[must_use]
pub fn cmdline_for(root: &Path, config: &SystemConfig) -> String {
    let user = config.system.kernel_params.as_deref().unwrap_or_default();
    let security = config.security.as_ref();
    let policy = Policy::for_root(root, config.secure_boot.as_ref());
    // `enabled = true` alone is not enough on the running system: with
    // Secure Boot off in the firmware nothing is to be locked.
    let secured = policy.enforced && policy.starts_secured(root);
    let (locking, others) = kernels_by_lockdown(root);
    let needed = secured && (locking.is_empty() || !others.is_empty());
    kernel_cmdline(
        user,
        access_control(root, security),
        lockdown_mode(lockdown_setting(config), needed)
    )
}

/// Whether [`prepare_selinux`] has something to do: `config` turns `SELinux`
/// on for the system under `root`, whose files have no labels yet.
pub(crate) fn needs_labels(root: &Path, config: &SystemConfig) -> bool {
    let host = root == Path::new("/");
    access_control(root, config.security.as_ref())
        == Some(AccessControl::Selinux)
        && selinux::file_contexts(root).is_some()
        && !(host
            && (selinux::running()
                || in_container()
                || root.join(AUTORELABEL).exists()))
}

/// Gets the system under `root` ready to start with `SELinux`, when `config`
/// has it on and its policy is installed: gives every file its label.
///
/// The running system needs this only when it does not run with `SELinux`
/// yet; what is written until it starts with it is labelled at that start,
/// which then starts it once more. Returns what to tell the user, if
/// anything.
///
/// # Errors
///
/// Returns an error if files could not be labelled. The next start then
/// labels them.
pub fn prepare_selinux(
    root: &Path,
    config: &SystemConfig
) -> Result<Option<String>> {
    if !needs_labels(root, config) {
        return Ok(None);
    }
    let host = root == Path::new("/");
    let marker = root.join(AUTORELABEL);
    if host {
        fs::write(&marker, "")
            .with_context(|| format!("Failed to write {}", marker.display()))?;
    }
    if let Err(error) = label_every_file(root) {
        if !host {
            let _ = fs::write(&marker, "");
        }
        return Err(error);
    }
    Ok(host.then(|| {
        "SELinux is on from the next start, which labels the files written \
         until then and starts the computer once more"
            .to_string()
    }))
}

/// Whether Zoi runs in a container, whose kernel is not the system's own.
pub(crate) fn in_container() -> bool {
    std::env::var_os("container").is_some()
        || [
            "/run/.containerenv",
            "/.dockerenv",
            "/run/systemd/container"
        ]
        .iter()
        .any(|path| Path::new(path).exists())
}

/// Gives every file of the system under `root` the label its policy has for
/// it, with its own `setfiles`.
///
/// # Errors
///
/// Returns an error without a policy, when `setfiles` cannot be run, or when
/// it could not label a file.
pub fn label_every_file(root: &Path) -> Result<()> {
    label_below(root, "/")
}

/// Gives the records of the snapshots of the system under `root`, the boot
/// menu that lists them, and GRUB's settings, which are written with it, their
/// labels, as [`label_every_file`] does.
///
/// # Errors
///
/// As [`label_every_file`].
pub fn label_snapshot_records(root: &Path) -> Result<()> {
    label_below(root, crate::snapshot::SNAPSHOTS_DIR)?;
    // GRUB's menu can be on a filesystem with labels; an EFI partition has
    // none.
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let boot = Path::new("/boot");
    let has_labels = below(root, boot).is_dir()
        && !mounts_in(root, &mounts)
            .unlabelled
            .iter()
            .any(|dir| dir == boot);
    if has_labels {
        label_below(root, "/boot")?;
    }
    for settings in ["/etc/default/grub", "/etc/grub.d"] {
        if below(root, Path::new(settings)).exists() {
            label_below(root, settings)?;
        }
    }
    Ok(())
}

/// Whether every file of the system under `root` should have a label now:
/// `SELinux` is on there, and the next start will not label them all anyway.
#[must_use]
pub fn has_labels(root: &Path) -> bool {
    let config = crate::apply::read_applied_state(root).config.or_else(|| {
        crate::config::load_system_lua(root.join("etc/zoi/system.lua")).ok()
    });
    let security = config.as_ref().and_then(|c| c.security.as_ref());
    access_control(root, security) == Some(AccessControl::Selinux)
        && selinux::file_contexts(root).is_some()
        && !root.join(AUTORELABEL).exists()
        && !(root == Path::new("/") && in_container())
}

/// The files of the system under `root` whose label has another type than its
/// policy has for them, each with both labels. Types the policy lets anybody
/// choose, as those of containers' files, are left out.
///
/// # Errors
///
/// As [`label_every_file`].
pub fn wrong_labels(root: &Path) -> Result<Vec<String>> {
    let output = setfiles(root, "/", &["-n", "-v", "-T", "0"])?;
    let wrong = wrong_labels_in(&String::from_utf8_lossy(&output.stdout));
    if wrong.is_empty() {
        succeeded(&output)?;
    }
    Ok(wrong)
}

/// The files `setfiles -n -v` prints that it would label.
fn wrong_labels_in(printed: &str) -> Vec<String> {
    printed
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Would relabel "))
        .map(str::to_string)
        .collect()
}

/// Gives the files of [`wrong_labels`] the label the policy has for them.
///
/// # Errors
///
/// As [`label_every_file`].
pub fn restore_labels(root: &Path) -> Result<()> {
    succeeded(&setfiles(root, "/", &["-T", "0"])?)
}

/// Labels the files below `start`, a path inside the system under `root`,
/// also those on filesystems mounted there.
fn label_below(root: &Path, start: &str) -> Result<()> {
    succeeded(&setfiles(root, start, &["-F", "-T", "0"])?)
}

/// Fails with the last thing `setfiles` said if it did.
fn succeeded(output: &std::process::Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    Err(anyhow!(
        "Not every file could be labelled for SELinux: {}",
        errors
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or("setfiles failed")
    ))
}

/// Runs `setfiles` with `options` for the files below `start`, a path inside
/// the system under `root`, also those on filesystems mounted there.
fn setfiles(
    root: &Path,
    start: &str,
    options: &[&str]
) -> Result<std::process::Output> {
    let contexts = selinux::file_contexts(root)
        .ok_or_else(|| anyhow!("no SELinux policy is installed"))?;
    let contexts = Path::new("/").join(contexts.strip_prefix(root)?);
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let listed =
        fs::read_to_string(root.join("etc/selinux/fixfiles_exclude_dirs"))
            .unwrap_or_default();

    let mut command = if root == Path::new("/") {
        Command::new("setfiles")
    } else {
        let mut command = Command::new("chroot");
        command.arg(root).arg("setfiles");
        command
    };
    command.args(options);
    let Mounts {
        labelled,
        unlabelled
    } = mounts_in(root, &mounts);
    let mut left_out: HashSet<PathBuf> = unlabelled
        .into_iter()
        .chain(crate::snapshot::subvolumes_in(root))
        .chain(listed_apart(&listed, Path::new(start)))
        // setfiles refuses one that does not exist.
        .filter(|dir| dir.is_absolute() && below(root, dir).is_dir())
        .collect();
    for dir in &left_out {
        command.arg("-e").arg(dir);
    }
    // setfiles stays on the filesystem of each path it is given, and every
    // btrfs subvolume is one of its own.
    let place = |dir: &Path| Place::of(&below(root, dir));
    let start = Path::new(start);
    let mounted: Vec<PathBuf> = labelled
        .into_iter()
        .filter(|dir| dir != start && dir.starts_with(start))
        .collect();
    left_out.extend(mounted.iter().cloned());
    let mut paths = once_each(start, mounted, |dir| Some(place(dir)?.device));
    // Those of a system that runs can be a container's, which labels them.
    if root != Path::new("/") {
        let nested = subvolumes_below(root, start, &paths, &left_out, place);
        paths.extend(nested);
    }
    command
        .arg(contexts)
        .arg(start)
        .args(paths)
        .output()
        .context("Failed to run setfiles")
}

/// The directories `listed` (`fixfiles_exclude_dirs`) says to leave alone when
/// the files below `start` are labelled: not `start` itself, or what it is in.
/// `/.snapshots` can be listed, but Zoi's records there need their labels.
fn listed_apart(listed: &str, start: &Path) -> Vec<PathBuf> {
    listed
        .lines()
        .map(|line| PathBuf::from(line.trim()))
        .filter(|dir| !start.starts_with(dir))
        .collect()
}

/// What is mounted in a system, as paths in it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Mounts {
    /// Where files keep a label each.
    labelled: Vec<PathBuf>,
    /// Where they have none of their own, or cannot be written:
    /// `setfiles` only tells these apart with `SELinux` running.
    unlabelled: Vec<PathBuf>
}

/// What is mounted in the system under `root`, but for its root itself, from
/// a `/proc/mounts`.
fn mounts_in(root: &Path, mounts: &str) -> Mounts {
    const LABELLED: &[&str] = &[
        "bcachefs", "btrfs", "ext2", "ext3", "ext4", "f2fs", "jfs", "xfs",
        "zfs"
    ];
    let mut found = Mounts::default();
    for line in mounts.lines() {
        let mut fields = line.split(' ').skip(1);
        let (Some(dir), Some(kind)) = (fields.next(), fields.next()) else {
            continue;
        };
        let options = fields.next().unwrap_or_default();
        // As the kernel writes the characters it escapes.
        let dir = dir
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        let Ok(below) = Path::new(&dir).strip_prefix(root) else {
            continue;
        };
        if below.as_os_str().is_empty() {
            continue;
        }
        let dir = Path::new("/").join(below);
        // An overlay below the root is a container's, which labels its own.
        let is_labelled = LABELLED.contains(&kind)
            && options.split(',').any(|option| option == "rw")
            && !options.contains("context=");
        if is_labelled {
            found.labelled.push(dir);
        } else {
            found.unlabelled.push(dir);
        }
    }
    found
}

/// Where `dir`, a path in the system under `root`, is from here.
fn below(root: &Path, dir: &Path) -> PathBuf {
    root.join(dir.strip_prefix("/").unwrap_or(dir))
}

/// What has to be known of a directory.
#[derive(Debug, Clone, Copy)]
struct Place {
    /// The number of the filesystem, or btrfs subvolume, it is on.
    device: u64,
    /// Whether it has the inode number that the top of every btrfs subvolume
    /// has.
    is_top: bool,
    /// Whether it can be written to: a subvolume can be read-only.
    writable: bool
}

impl Place {
    /// That of `dir`; `None` if it cannot be told.
    #[cfg(unix)]
    fn of(dir: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        use nix::unistd::{AccessFlags, access};

        let meta = fs::metadata(dir).ok()?;
        Some(Self {
            device: meta.dev(),
            is_top: meta.ino() == 256,
            writable: access(dir, AccessFlags::W_OK).is_ok()
        })
    }

    /// There is no `SELinux` here.
    #[cfg(not(unix))]
    fn of(_: &Path) -> Option<Self> {
        None
    }
}

/// The btrfs subvolumes that are mounted nowhere themselves, but are below
/// `start` or one of `mounted`, as paths in the system under `root`: systemd
/// makes such ones, as `/var/lib/portables`. Those in `left_out`, and what
/// is in them, are not among them, nor are read-only ones.
fn subvolumes_below(
    root: &Path,
    start: &Path,
    mounted: &[PathBuf],
    left_out: &HashSet<PathBuf>,
    place: impl Fn(&Path) -> Option<Place>
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open: Vec<(PathBuf, u64)> = std::iter::once(start)
        .chain(mounted.iter().map(PathBuf::as_path))
        .filter_map(|dir| Some((dir.to_path_buf(), place(dir)?.device)))
        .collect();
    while let Some((dir, device)) = open.pop() {
        let entries = fs::read_dir(below(root, &dir));
        for entry in entries.into_iter().flatten().flatten() {
            // This does not follow links.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let path = dir.join(entry.file_name());
            if left_out.contains(&path) {
                continue;
            }
            let Some(here) = place(&path) else {
                continue;
            };
            if here.device != device {
                if !here.is_top || !here.writable {
                    continue;
                }
                found.push(path.clone());
            }
            open.push((path, here.device));
        }
    }
    found
}

/// Those of `dirs` that are the first on their `device`, which that of
/// `start` is taken from already: a directory mounted at a second place (a
/// bind mount) has the labels of the first.
fn once_each(
    start: &Path,
    dirs: Vec<PathBuf>,
    device: impl Fn(&Path) -> Option<u64>
) -> Vec<PathBuf> {
    let mut seen: HashSet<u64> = device(start).into_iter().collect();
    dirs.into_iter()
        .filter(|dir| device(dir).is_some_and(|device| seen.insert(device)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure_boot::SecureBootState;

    #[test]
    fn files_with_a_wrong_label_are_read_from_setfiles() {
        let printed =
            "Would relabel /etc/shadow from system_u:object_r:etc_t:s0 to \
             system_u:object_r:shadow_t:s0\n/etc/a not reset as customized by \
             admin to system_u:object_r:container_file_t:s0\n";
        assert_eq!(
            wrong_labels_in(printed),
            ["/etc/shadow from system_u:object_r:etc_t:s0 to \
              system_u:object_r:shadow_t:s0"]
        );
        assert_eq!(wrong_labels_in(""), Vec::<String>::new());
    }

    #[test]
    fn apparmor_adds_the_lsm_list_and_lockdown() {
        assert_eq!(
            kernel_cmdline(
                "root=UUID=x rw",
                Some(AccessControl::Apparmor),
                Some("integrity")
            ),
            "root=UUID=x rw lsm=landlock,lockdown,yama,integrity,apparmor,bpf \
             lockdown=integrity"
        );
        assert_eq!(kernel_cmdline("", None, None), "apparmor=0");
        assert_eq!(
            kernel_cmdline("", Some(AccessControl::Off), None),
            "apparmor=0 selinux=0"
        );
        assert_eq!(
            kernel_cmdline("  quiet  ", Some(AccessControl::Selinux), None),
            "quiet lsm=landlock,lockdown,yama,integrity,selinux,bpf"
        );
    }

    #[test]
    fn parameters_already_given_win() {
        assert_eq!(
            kernel_cmdline(
                "lsm=landlock,apparmor lockdown=none",
                Some(AccessControl::Selinux),
                Some("integrity")
            ),
            "lsm=landlock,apparmor lockdown=none"
        );
        assert_eq!(kernel_cmdline("apparmor=1", None, None), "apparmor=1");
        assert_eq!(
            kernel_cmdline("lsm=landlock", Some(AccessControl::Off), None),
            "lsm=landlock"
        );
        // `lsmfoo=` is not `lsm=`.
        assert!(
            kernel_cmdline("lsmfoo=1", Some(AccessControl::Selinux), None)
                .contains(" lsm=")
        );
    }

    #[test]
    fn lockdown_follows_secure_boot_when_automatic() {
        assert_eq!(lockdown_mode(Lockdown::Auto, true), Some("integrity"));
        assert_eq!(lockdown_mode(Lockdown::Auto, false), None);
        assert_eq!(lockdown_mode(Lockdown::Off, true), None);
        assert_eq!(
            lockdown_mode(Lockdown::Confidentiality, false),
            Some("confidentiality")
        );
        assert_eq!(
            lockdown_mode(Lockdown::Integrity, false),
            Some("integrity")
        );
    }

    /// The policy of a machine whose firmware is in `state`.
    fn policy(state: SecureBootState, enforced: bool) -> Policy {
        Policy {
            state,
            source: crate::secure_boot::KeySource::from_config(None),
            key: None,
            sign: false,
            enforced,
            required: false
        }
    }

    #[test]
    fn the_running_system_is_secured_only_by_its_firmware() {
        let live = Path::new("/");
        for state in [
            SecureBootState::Disabled,
            SecureBootState::SetupMode,
            SecureBootState::Unsupported
        ] {
            assert!(!policy(state, true).starts_secured(live), "{state:?}");
        }
        let on = SecureBootState::Enabled;
        assert!(policy(on, false).starts_secured(live));
        // Another system: the firmware says nothing about it.
        let other = Path::new("/mnt");
        assert!(!policy(on, false).starts_secured(other));
        assert!(
            policy(SecureBootState::Unsupported, true).starts_secured(other)
        );
    }

    #[test]
    fn a_kernel_that_locks_itself_needs_no_parameter() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let add = |version: &str, config: &str| {
            let tree = root.join("usr/lib/modules").join(version);
            fs::create_dir_all(tree.join("kernel")).expect("tree");
            fs::write(tree.join("vmlinuz"), "kernel").expect("image");
            fs::write(tree.join("config"), config).expect("config");
        };
        let mut config = SystemConfig {
            secure_boot: Some(crate::config::SecureBootConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let on = policy(SecureBootState::Unsupported, true);
        let off = policy(SecureBootState::Unsupported, false);

        add("7.3.10", &format!("CONFIG_X=y\n{LOCKS_ITSELF}\n"));
        assert!(!cmdline_for(root, &config).contains("lockdown="));
        let note = |setting, policy: &Policy| {
            lockdown_note(root, setting, policy).unwrap_or_default()
        };
        assert!(note(Lockdown::Off, &on).contains("7.3.10"));
        assert_eq!(note(Lockdown::Off, &off), "");
        assert_eq!(note(Lockdown::Auto, &on), "");

        // One that does not needs it, and heeds "off".
        add(
            "7.3.9",
            "# CONFIG_LOCK_DOWN_IN_EFI_SECURE_BOOT is not set\n"
        );
        assert!(cmdline_for(root, &config).contains("lockdown=integrity"));
        assert!(!note(Lockdown::Off, &on).contains("7.3.9"));

        // No Secure Boot, no lockdown.
        config.secure_boot = None;
        assert!(!cmdline_for(root, &config).contains("lockdown="));
    }

    #[test]
    fn system_lua_blocks_reach_the_command_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        fs::write(
            &path,
            r#"
system({ kernel_params = "root=UUID=x rw" })
security({ access_control = "apparmor", lockdown = "auto" })
secure_boot({ enabled = true, keys = "/etc/keys", microsoft = false })
"#
        )
        .expect("write");
        let config = crate::config::load_system_lua(&path).expect("parse");
        let secure_boot = config.secure_boot.clone().expect("secure_boot");
        assert_eq!(secure_boot.enabled, Some(true));
        assert_eq!(secure_boot.keys.as_deref(), Some("/etc/keys"));
        assert_eq!(secure_boot.microsoft, Some(false));
        assert_eq!(
            config.security.as_ref().and_then(|s| s.lockdown),
            Some(Lockdown::Auto)
        );
        // Secure Boot asked for: lockdown follows it.
        assert_eq!(
            cmdline_for(dir.path(), &config),
            format!(
                "root=UUID=x rw lsm={LSM_WITH_APPARMOR} lockdown=integrity"
            )
        );
        fs::write(
            &path,
            "security({ access_control = \"none\", lockdown = \
             \"confidentiality\" })\n"
        )
        .expect("write");
        let config = crate::config::load_system_lua(&path).expect("parse");
        assert_eq!(
            cmdline_for(dir.path(), &config),
            "apparmor=0 selinux=0 lockdown=confidentiality"
        );
        fs::write(&path, "security({ access_control = \"none\" })\n")
            .expect("write");
        let config = crate::config::load_system_lua(&path).expect("parse");
        assert_eq!(cmdline_for(dir.path(), &config), "apparmor=0 selinux=0");
        fs::write(&path, "security({ access_control = \"smack\" })\n")
            .expect("write");
        assert!(crate::config::load_system_lua(&path).is_err());
        fs::write(&path, "security({ lockdown = \"sometimes\" })\n")
            .expect("write");
        assert!(crate::config::load_system_lua(&path).is_err());
    }

    #[test]
    fn what_is_installed_is_the_default() {
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(access_control(root.path(), None), None);
        let units = root.path().join("usr/lib/systemd/system");
        fs::create_dir_all(&units).expect("mkdir");
        fs::write(units.join(APPARMOR_SERVICE), "").expect("unit");
        assert_eq!(
            access_control(root.path(), None),
            Some(AccessControl::Apparmor)
        );
        // SELinux before it, unless its configuration turns it off.
        let labels = root.path().join("etc/selinux/targeted/contexts/files");
        fs::create_dir_all(&labels).expect("mkdir");
        fs::write(labels.join("file_contexts"), "").expect("labels");
        let selinux = |state: &str| {
            fs::write(
                root.path().join("etc/selinux/config"),
                format!("SELINUX={state}\nSELINUXTYPE=targeted\n")
            )
            .expect("config");
            access_control(root.path(), None)
        };
        assert_eq!(selinux("disabled"), Some(AccessControl::Apparmor));
        assert_eq!(selinux("enforcing"), Some(AccessControl::Selinux));
        let mut asked = SecurityConfig {
            access_control: Some(AccessControl::Off),
            ..Default::default()
        };
        assert_eq!(
            access_control(root.path(), Some(&asked)),
            Some(AccessControl::Off)
        );
        asked.access_control = Some(AccessControl::Selinux);
        assert_eq!(
            access_control(root.path(), Some(&asked)),
            Some(AccessControl::Selinux)
        );
    }

    /// `paths` as text, on Windows too as the systems they are in write them.
    fn shown(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn mounts_with_and_without_labels_are_told_apart() {
        let mounts = "/dev/sda2 /mnt btrfs rw,relatime 0 0\n/dev/sda2 \
                      /mnt/home btrfs rw 0 0\n/dev/sda1 /mnt/boot vfat rw 0 \
                      0\nproc /mnt/proc proc rw 0 0\n/dev/sr0 /mnt/a\\040disc \
                      iso9660 ro 0 0\n/dev/sdb1 /mnt/old ext4 ro 0 \
                      0\n/dev/sdc1 /mnt/one xfs rw,context=x:y:z:s0 0 \
                      0\noverlay /mnt/box/merged overlay rw 0 0\n/dev/sda2 \
                      /mnt/var/my\\040log btrfs rw 0 0\n/dev/sdd1 /mnt2 ext4 \
                      rw 0 0\nproc /proc proc rw 0 0\n";
        let found = mounts_in(Path::new("/mnt"), mounts);
        assert_eq!(shown(&found.labelled), ["/home", "/var/my log"]);
        assert_eq!(
            shown(&found.unlabelled),
            ["/boot", "/proc", "/a disc", "/old", "/one", "/box/merged"]
        );
        let host = mounts_in(Path::new("/"), mounts);
        assert_eq!(
            shown(&host.labelled),
            ["/mnt", "/mnt/home", "/mnt/var/my log", "/mnt2"]
        );
        for dir in ["/mnt/proc", "/proc"] {
            assert!(host.unlabelled.contains(&PathBuf::from(dir)), "{dir}");
        }
    }

    #[test]
    fn what_is_mounted_twice_is_labelled_once() {
        let dirs: Vec<PathBuf> = [
            "/home",
            "/srv/same-as-root",
            "/srv/same-as-home",
            "/var",
            "/x"
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let device = |dir: &Path| match dir.to_str()? {
            "/" | "/srv/same-as-root" => Some(1),
            "/home" | "/srv/same-as-home" => Some(2),
            "/var" => Some(3),
            // Gone, or not to be reached.
            _ => None
        };
        let found = once_each(Path::new("/"), dirs, device);
        assert_eq!(shown(&found), ["/home", "/var"]);
    }

    #[test]
    fn what_is_labelled_is_not_left_out() {
        let listed = "/.snapshots\n /home/.snapshots \n\n";
        let apart = |start: &str| listed_apart(listed, Path::new(start));
        assert_eq!(shown(&apart("/")), ["/.snapshots", "/home/.snapshots"]);
        assert_eq!(shown(&apart("/.snapshots")), ["/home/.snapshots"]);
    }

    #[test]
    fn subvolumes_that_are_not_mounted_are_found() {
        let root = tempfile::tempdir().expect("tempdir");
        for dir in [
            "etc",
            "home/me/box/deep/inner",
            "home/me/old/inner",
            "var/lib/portables",
            "var/lib/other-disk",
            ".snapshots/1/snapshot/var"
        ] {
            fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        let place = |dir: &Path| {
            // The filesystem of the nearest of these above it.
            let tops: [(&str, u64, bool, bool); 8] = [
                ("/home/me/box/deep/inner", 5, true, true),
                ("/home/me/box", 4, true, true),
                ("/home/me/old", 6, true, false),
                ("/home", 2, true, true),
                ("/var/lib/portables", 3, true, true),
                ("/var/lib/other-disk", 8, false, true),
                ("/.snapshots/1/snapshot", 7, true, true),
                ("/", 1, true, true)
            ];
            let (top, device, is_subvolume, writable) =
                tops.into_iter().find(|top| dir.starts_with(top.0))?;
            Some(Place {
                device,
                is_top: is_subvolume && dir == Path::new(top),
                writable
            })
        };
        let left_out = ["/home", "/.snapshots/1/snapshot"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let mut found = subvolumes_below(
            root.path(),
            Path::new("/"),
            &[PathBuf::from("/home")],
            &left_out,
            place
        );
        found.sort();
        assert_eq!(
            shown(&found),
            [
                "/home/me/box",
                "/home/me/box/deep/inner",
                "/var/lib/portables"
            ]
        );
    }

    #[test]
    fn a_system_without_the_policy_is_not_labelled() {
        let root = tempfile::tempdir().expect("tempdir");
        let config = SystemConfig {
            security: Some(SecurityConfig {
                access_control: Some(AccessControl::Selinux),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            prepare_selinux(root.path(), &config).expect("nothing to do"),
            None
        );
        assert!(!root.path().join(AUTORELABEL).exists());
        assert!(label_every_file(root.path()).is_err());
    }
}
