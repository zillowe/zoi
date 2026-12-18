//! The `security({...})` block of `system.lua`: `AppArmor` and kernel
//! lockdown, which reach the kernel command line and the services.
//!
//! ```lua
//! security({
//!     apparmor = true,       -- unset: on for Parlex Linux, off elsewhere
//!     lockdown = "auto",     -- "off", "integrity", "confidentiality"
//! })
//! ```
//!
//! `AppArmor` on puts `lsm=` with `apparmor` on the command line
//! ([`LSM_WITH_APPARMOR`]) and enables `apparmor.service` (which loads the
//! profiles); off puts `apparmor=0` there and disables the service. The
//! explicit `lsm=` list is used rather than the kernel's built-in
//! `CONFIG_LSM`: it turns `AppArmor` on with any kernel that has it built
//! in (Arch's configuration, for one, leaves it out of `CONFIG_LSM`), and
//! names the kernel does not know are skipped, so it is harmless with a
//! kernel built without one of them. Parameters already in `kernel_params`
//! win: an `lsm=`, `apparmor=` or `lockdown=` there is never doubled.
//!
//! `lockdown = "auto"` is `lockdown=integrity` exactly when Secure Boot is
//! enforced for the system ([`crate::secure_boot::Policy::enforced`]);
//! lockdown without Secure Boot protects nothing an attacker with the disk
//! cannot undo. Lockdown disables hibernation.

use std::fs;
use std::path::Path;

use crate::config::{Lockdown, SecurityConfig, SystemConfig};

/// The LSMs, in order, when `AppArmor` is on: the kernel's usual stack
/// with `AppArmor` as the one major (exclusive) LSM.
pub const LSM_WITH_APPARMOR: &str =
    "landlock,lockdown,yama,integrity,apparmor,bpf";

/// The unit loading the `AppArmor` profiles at boot.
pub const APPARMOR_SERVICE: &str = "apparmor.service";

/// Whether `AppArmor` is on by default in the system under `root`: on
/// Parlex Linux (`ID` or `ID_LIKE` in its `os-release` name `parlex`),
/// where it is the distribution's policy, and off elsewhere.
#[must_use]
pub fn apparmor_default(root: &Path) -> bool {
    ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|path| fs::read_to_string(root.join(path)).ok())
        .is_some_and(|text| os_release_is_parlex(&text))
}

/// Whether an `os-release` text describes Parlex Linux or a derivative.
fn os_release_is_parlex(text: &str) -> bool {
    text.lines().any(|line| {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        match key.trim() {
            "ID" => value == "parlex",
            "ID_LIKE" => value.split_whitespace().any(|id| id == "parlex"),
            _ => false
        }
    })
}

/// Whether `AppArmor` is on for the system under `root` configured with
/// `security`.
#[must_use]
pub fn apparmor_enabled(
    root: &Path,
    security: Option<&SecurityConfig>
) -> bool {
    security
        .and_then(|s| s.apparmor)
        .unwrap_or_else(|| apparmor_default(root))
}

/// The `lockdown=` mode for `setting`, given whether the boot chain is
/// signed for an enforcing Secure Boot; `None` puts none on the command
/// line.
#[must_use]
pub fn lockdown_mode(
    setting: Lockdown,
    secure_boot: bool
) -> Option<&'static str> {
    match setting {
        Lockdown::Auto if secure_boot => Some("integrity"),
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
    apparmor: bool,
    lockdown: Option<&str>
) -> String {
    let mut params: Vec<String> =
        user.split_whitespace().map(str::to_string).collect();
    if apparmor {
        if !has_param(user, "lsm") && !has_param(user, "security") {
            params.push(format!("lsm={LSM_WITH_APPARMOR}"));
        }
    } else if !has_param(user, "apparmor") && !has_param(user, "lsm") {
        params.push("apparmor=0".to_string());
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
    let policy =
        crate::secure_boot::Policy::for_root(root, config.secure_boot.as_ref());
    kernel_cmdline(
        user,
        apparmor_enabled(root, security),
        lockdown_mode(
            security.and_then(|s| s.lockdown).unwrap_or_default(),
            policy.enforced
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apparmor_adds_the_lsm_list_and_lockdown() {
        assert_eq!(
            kernel_cmdline("root=UUID=x rw", true, Some("integrity")),
            "root=UUID=x rw lsm=landlock,lockdown,yama,integrity,apparmor,bpf \
             lockdown=integrity"
        );
        assert_eq!(kernel_cmdline("", false, None), "apparmor=0");
        assert_eq!(
            kernel_cmdline("  quiet  ", true, None),
            format!("quiet lsm={LSM_WITH_APPARMOR}")
        );
    }

    #[test]
    fn parameters_already_given_win() {
        assert_eq!(
            kernel_cmdline(
                "lsm=landlock,apparmor lockdown=none",
                true,
                Some("integrity")
            ),
            "lsm=landlock,apparmor lockdown=none"
        );
        assert_eq!(kernel_cmdline("apparmor=1", false, None), "apparmor=1");
        // `lsmfoo=` is not `lsm=`.
        assert!(kernel_cmdline("lsmfoo=1", true, None).contains(" lsm="));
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

    #[test]
    fn system_lua_blocks_reach_the_command_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        fs::write(
            &path,
            r#"
system({ kernel_params = "root=UUID=x rw" })
security({ apparmor = true, lockdown = "auto" })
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
            "apparmor=0 lockdown=confidentiality"
        );
        fs::write(&path, "security({ lockdown = \"sometimes\" })\n")
            .expect("write");
        assert!(crate::config::load_system_lua(&path).is_err());
    }

    #[test]
    fn apparmor_is_on_by_default_on_parlex_only() {
        assert!(os_release_is_parlex("NAME=\"Parlex Linux\"\nID=parlex\n"));
        assert!(os_release_is_parlex("ID=\"parlex-gaming\"\nID_LIKE=parlex"));
        assert!(!os_release_is_parlex("ID=arch\nID_LIKE=\"archlinux\"\n"));
        let root = tempfile::tempdir().expect("tempdir");
        assert!(!apparmor_default(root.path()));
        fs::create_dir_all(root.path().join("usr/lib")).expect("mkdir");
        fs::write(root.path().join("usr/lib/os-release"), "ID=parlex\n")
            .expect("write");
        assert!(apparmor_default(root.path()));
        let off = SecurityConfig {
            apparmor: Some(false),
            lockdown: None
        };
        assert!(!apparmor_enabled(root.path(), Some(&off)));
        assert!(apparmor_enabled(root.path(), None));
    }
}
