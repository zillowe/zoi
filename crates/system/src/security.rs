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

use std::collections::HashMap;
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

/// Whether the system under `root` is Parlex Linux (`ID` or `ID_LIKE` in its
/// `os-release` name `parlex`).
fn is_parlex(root: &Path) -> bool {
    zoi_core::utils::os_release_in(root)
        .is_some_and(|fields| os_release_is_parlex(&fields))
}

/// Whether the fields of an `os-release` describe Parlex Linux or a
/// derivative.
fn os_release_is_parlex(fields: &HashMap<String, String>) -> bool {
    let field = |key| fields.get(key).map_or("", String::as_str);
    field("ID") == "parlex"
        || field("ID_LIKE").split_whitespace().any(|id| id == "parlex")
}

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
/// `security`. `None` when nothing is asked for and the distribution is not
/// Parlex Linux, whose default is `SELinux` (`AppArmor` on a system that has
/// only that installed).
#[must_use]
pub fn access_control(
    root: &Path,
    security: Option<&SecurityConfig>
) -> Option<AccessControl> {
    let old = |on| {
        if on {
            AccessControl::Apparmor
        } else {
            AccessControl::Off
        }
    };
    security
        .and_then(|s| s.access_control.or_else(|| s.apparmor.map(old)))
        .or_else(|| {
            is_parlex(root).then(|| {
                if selinux::file_contexts(root).is_none() && has_apparmor(root)
                {
                    AccessControl::Apparmor
                } else {
                    AccessControl::Selinux
                }
            })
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
fn in_container() -> bool {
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

/// Gives the records of the snapshots of the system under `root` their
/// labels, as [`label_every_file`] does.
///
/// # Errors
///
/// As [`label_every_file`].
pub fn label_snapshot_records(root: &Path) -> Result<()> {
    label_below(root, crate::snapshot::SNAPSHOTS_DIR)
}

/// Labels the files below `start`, a path inside the system under `root`.
fn label_below(root: &Path, start: &str) -> Result<()> {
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
    command.args(["-F", "-T", "0"]);
    for dir in unlabelled_mounts(root, &mounts)
        .into_iter()
        .chain(crate::snapshot::subvolumes_in(root))
        .chain(listed.lines().map(|line| PathBuf::from(line.trim())))
    {
        // setfiles refuses one that does not exist.
        if dir.is_absolute()
            && dir
                .strip_prefix("/")
                .is_ok_and(|below| root.join(below).is_dir())
        {
            command.arg("-e").arg(dir);
        }
    }
    let output = command
        .arg(contexts)
        .arg(start)
        .output()
        .context("Failed to run setfiles")?;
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

/// The mount points in the system under `root`, as paths in it, whose
/// filesystem keeps no labels (or gets them from the kernel), from a
/// `/proc/mounts`: `setfiles` only tells them apart with `SELinux` running.
fn unlabelled_mounts(root: &Path, mounts: &str) -> Vec<PathBuf> {
    const LABELLED: &[&str] = &[
        "bcachefs", "btrfs", "ext2", "ext3", "ext4", "f2fs", "jfs", "overlay",
        "xfs", "zfs"
    ];
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ').skip(1);
            let (dir, kind) = (fields.next()?, fields.next()?);
            let options = fields.next().unwrap_or_default();
            let writable = options.split(',').any(|option| option == "rw");
            if LABELLED.contains(&kind) && writable {
                return None;
            }
            // As the kernel writes the characters it escapes.
            let dir = dir
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\");
            let below = Path::new(&dir).strip_prefix(root).ok()?;
            (!below.as_os_str().is_empty()).then(|| Path::new("/").join(below))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure_boot::SecureBootState;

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
            "security({ apparmor = false, lockdown = \"confidentiality\" })\n"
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
    fn selinux_is_the_default_on_parlex_only() {
        let is_parlex = |text| {
            os_release_is_parlex(&zoi_core::utils::parse_os_release(text))
        };
        assert!(is_parlex("NAME=\"Parlex Linux\"\nID=parlex\n"));
        assert!(is_parlex("ID=\"parlex-gaming\"\nID_LIKE=parlex"));
        assert!(!is_parlex("ID=arch\nID_LIKE=\"archlinux\"\n"));
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(access_control(root.path(), None), None);
        let units = root.path().join("usr/lib/systemd/system");
        fs::create_dir_all(&units).expect("mkdir");
        fs::write(root.path().join("usr/lib/os-release"), "ID=parlex\n")
            .expect("write");
        assert_eq!(
            access_control(root.path(), None),
            Some(AccessControl::Selinux)
        );
        // A system from before it had SELinux keeps AppArmor.
        fs::write(units.join(APPARMOR_SERVICE), "").expect("unit");
        assert_eq!(
            access_control(root.path(), None),
            Some(AccessControl::Apparmor)
        );
        let mut asked = SecurityConfig {
            apparmor: Some(false),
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

    #[test]
    fn mounts_without_labels_are_left_out() {
        let mounts = "/dev/sda2 /mnt btrfs rw,relatime 0 0\n/dev/sda2 \
                      /mnt/home btrfs rw 0 0\n/dev/sda1 /mnt/boot vfat rw 0 \
                      0\nproc /mnt/proc proc rw 0 0\n/dev/sr0 /mnt/a\\040disc \
                      iso9660 ro 0 0\n/dev/sdb1 /mnt/old ext4 ro 0 0\nproc \
                      /proc proc rw 0 0\n";
        let found = |root: &str| {
            unlabelled_mounts(Path::new(root), mounts)
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(found("/mnt"), ["/boot", "/proc", "/a disc", "/old"]);
        assert!(found("/").contains(&"/mnt/proc".to_string()));
        assert!(found("/").contains(&"/proc".to_string()));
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
