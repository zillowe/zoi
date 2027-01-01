//! Whether somebody can still log in and become root.

use super::network::SSH;
use super::{Finding, Severity, System};
use crate::account::{AccountOptions, Administrator};

/// The programs with which an administrator becomes root. polkit is behind
/// `run0` and `pkexec`.
const TO_ROOT: &[&str] = &[
    "usr/bin/sudo",
    "usr/bin/sudo-rs",
    "usr/bin/doas",
    "usr/lib/polkit-1/polkitd",
    "usr/libexec/polkitd",
    "usr/libexec/polkit-1/polkitd"
];

/// What applying the configuration breaks about logging in.
pub(super) fn check(system: &System) -> Vec<Finding> {
    let mut findings = administrators(system);
    findings.extend(no_ssh_password(system));
    findings.extend(no_dbus(system));
    findings.extend(no_display_manager(system));
    findings.extend(two_display_managers(system));
    findings
}

/// The names of `people`, for a sentence.
fn names(people: &[Administrator]) -> String {
    let names: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
    names.join(", ")
}

/// Nobody can log in and administer the system any more.
fn administrators(system: &System) -> Vec<Finding> {
    let options = AccountOptions {
        dry_run: true,
        // Who is left is looked at here.
        allow_lockout: true,
        previous: system.applied.config.as_ref()
    };
    let mut refused = Vec::new();
    // What is wrong with an entry is said when it is applied, and leaves the
    // accounts as they are.
    let Ok(report) = crate::apply::preview_accounts(
        system.root,
        system.config,
        &system.applied,
        options,
        &mut refused
    ) else {
        return Vec::new();
    };
    let (before, all) =
        (report.administrators.before, report.administrators.after);
    // Where nobody could, there is nothing to lose.
    if before.is_empty() {
        return Vec::new();
    }
    if all.is_empty() {
        return vec![Finding::new(
            "users",
            Severity::Breaks,
            &format!(
                "Nobody could log in and administer the system any more. Now \
                 these can: {}.",
                names(&before)
            ),
            "Leave one of them its password (a whole hash from `zoi system \
             secret hash`) or SSH key, and the group wheel."
        )];
    }
    let shell = |admin: &Administrator| {
        if admin.shell.is_empty() {
            "/bin/sh".to_string()
        } else {
            admin.shell.clone()
        }
    };
    let (after, without_shell): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|a| system.keeps(&shell(a)));
    if after.is_empty() {
        let shells: Vec<String> = without_shell
            .iter()
            .map(|admin| format!("{} of {}", shell(admin), admin.name))
            .collect();
        return vec![Finding::new(
            "users, packages",
            system.unless_installed(),
            &format!(
                "Nobody who can administer the system could log in any more: \
                 their login shells are not installed after this ({}).",
                shells.join(", ")
            ),
            "Set shell = \"/usr/bin/bash\", or add the shell's package to \
             packages({...})."
        )];
    }

    let mut findings = Vec::new();
    let ssh_now = SSH.iter().any(|unit| system.starts_now(unit));
    let ssh_after = SSH.iter().any(|unit| system.starts_after(unit));
    let could = before.iter().any(|a| a.has_password) || ssh_now;
    if could && !ssh_after && after.iter().all(|a| !a.has_password) {
        findings.push(Finding::new(
            "users, services[\"sshd.service\"]",
            Severity::Breaks,
            &format!(
                "Nobody could log in and administer the system any more: {} \
                 can only log in with an SSH key, and no SSH server runs.",
                names(&after)
            ),
            "Give one of them a password_hash (`zoi system secret hash` makes \
             it), or enable [\"sshd.service\"] in services({...})."
        ));
    }
    let can_become_root = TO_ROOT.iter().any(|path| system.keeps(path));
    if after.iter().all(|a| !a.is_root) && !can_become_root {
        findings.push(Finding::new(
            "packages, users",
            system.unless_installed(),
            &format!(
                "Nobody could become root any more: root itself cannot log \
                 in, and {} would need sudo, which is not installed after \
                 this.",
                names(&after)
            ),
            "Add @core/sudo to packages({...}), or give root a password_hash \
             in users({...})."
        ));
    }
    findings
}

/// Passwords no longer work over SSH, on a computer used over SSH by
/// administrators who have no key.
fn no_ssh_password(system: &System) -> Option<Finding> {
    if !system.facts.over_ssh {
        return None;
    }
    let names = crate::machine::locked_out_of_ssh(system.root, system.config);
    (!names.is_empty()).then(|| {
        Finding::new(
            "machine.ssh_passwords",
            Severity::Breaks,
            &format!(
                "This computer is used over SSH, where only keys work after \
                 this. These administrators have no key that works, and can \
                 then only log in at the computer itself: {}.",
                names.join(", ")
            ),
            "Give them one first: with `ssh-copy-id` from their own computer, \
             or as ssh_keys in users({...})."
        )
    })
}

/// Without D-Bus there is no login on a desktop, and the start is not
/// complete.
fn no_dbus(system: &System) -> Option<Finding> {
    // Which one is used is a link; without it, that of the classic one.
    let link = system.root.join("etc/systemd/system/dbus.service");
    let target = std::fs::read_link(link).ok()?;
    let unit = target.file_name()?.to_str()?;
    let off = !system.keeps_unit(unit)
        || [unit, "dbus.service"]
            .iter()
            .any(|unit| system.services.get(*unit) == Some(&false));
    (off && !system.keeps("usr/lib/systemd/system/dbus.service")).then(|| {
        Finding::new(
            &system.cause(unit),
            system.unless_installed(),
            "The system does not start completely without D-Bus: the login \
             needs it.",
            &format!("Leave {unit} installed and enabled.")
        )
    })
}

/// The unit that shows the graphical login now.
fn display_manager(system: &System) -> Option<String> {
    let link = system
        .root
        .join("etc/systemd/system/display-manager.service");
    let target = std::fs::read_link(link).ok()?;
    Some(target.file_name()?.to_str()?.to_string())
}

/// The services turned on that show a graphical login.
fn display_managers<'a>(system: &'a System<'_>) -> Vec<&'a String> {
    system
        .services
        .iter()
        .filter(|(_, on)| **on)
        .map(|(unit, _)| unit)
        .filter(|unit| {
            system
                .text(&format!("usr/lib/systemd/system/{unit}"))
                .lines()
                .filter_map(|line| line.trim().strip_prefix("Alias="))
                .flat_map(str::split_whitespace)
                .any(|alias| alias == "display-manager.service")
        })
        .collect()
}

/// The graphical login goes.
fn no_display_manager(system: &System) -> Option<Finding> {
    let unit = display_manager(system)?;
    let goes =
        !system.keeps_unit(&unit) || system.services.get(&unit) == Some(&false);
    // A new one may be among the packages.
    let replaced =
        system.facts.installs || !display_managers(system).is_empty();
    (goes && !replaced).then(|| {
        Finding::new(
            &system.cause(&unit),
            Severity::Warning,
            &format!(
                "The computer starts without a graphical login, with text \
                 only: {unit} showed it."
            ),
            &format!(
                "If you do not want that, keep its package and [\"{unit}\"] = \
                 {{ enable = true }} in services({{...}})."
            )
        )
    })
}

/// There can be only one graphical login.
fn two_display_managers(system: &System) -> Option<Finding> {
    let units = display_managers(system);
    let (first, others) = units.split_first()?;
    (!others.is_empty()).then(|| {
        let all: Vec<String> = units
            .iter()
            .map(|unit| format!("services[\"{unit}\"]"))
            .collect();
        Finding::new(
            &all.join(", "),
            Severity::Warning,
            "Only one of these can show the graphical login, so enabling the \
             others fails.",
            &format!("Enable one of them only, such as {first}.")
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::super::tests::{Machine, NOTHING, breaks, warns};

    /// A hash that a password can match.
    const HASH: &str = "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$X3DX6M94c7o.\
                        9agCG9G317fhZg9SqC.5i5rd.RhAtQ7";

    /// An SSH key.
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8vVlnZzT0pX5hG3nUu3Xw0m0QnF a@b";

    /// A computer whose only administrator is alice, with a password.
    fn alices() -> Machine {
        let machine = Machine::new("");
        machine.put(
            "etc/passwd",
            "root:x:0:0::/root:/usr/bin/bash\nalice:x:1000:1000::/home/alice:/\
             usr/bin/fish\n"
        );
        machine.put(
            "etc/shadow",
            &format!("root:!:1::::::\nalice:{HASH}:1::::::\n")
        );
        machine
            .put("etc/group", "root:x:0:\nwheel:x:10:alice\nalice:x:1000:\n");
        machine.put("etc/gshadow", "root:!::\nwheel:!::alice\nalice:!::\n");
        for program in ["usr/bin/bash", "usr/bin/fish", "usr/bin/sudo"] {
            machine.program(program);
        }
        machine
    }

    #[test]
    fn an_administrator_stays() {
        let machine = alices();
        assert_eq!(machine.check(""), NOTHING);
        assert_eq!(
            machine.check("users({ alice = { password_hash = \"!\" } })"),
            breaks("users")
        );
    }

    #[test]
    fn the_shell_of_the_administrator_stays() {
        let mut machine = alices();
        machine.facts.removed.insert("usr/bin/fish".to_string());
        assert_eq!(machine.check(""), breaks("users, packages"));
        let bash = "users({ alice = { shell = \"/usr/bin/bash\" } })";
        assert_eq!(machine.check(bash), NOTHING);
        machine.facts.installs = true;
        assert_eq!(machine.check(""), warns("users, packages"));
    }

    #[test]
    fn a_key_needs_a_server() {
        let machine = alices();
        machine.unit("sshd.service", true);
        let lua = format!(
            "users({{ alice = {{ password_hash = \"!\", ssh_keys = {{ \
             \"{KEY}\" }} }} }})\n"
        );
        assert_eq!(machine.check(&lua), NOTHING);
        let off = "services({ [\"sshd.service\"] = { enable = false } })";
        assert_eq!(
            machine.check(&format!("{lua}{off}")),
            breaks("users, services[\"sshd.service\"]")
        );
        assert_eq!(machine.check(off), NOTHING, "there is the password");
    }

    #[test]
    fn who_has_only_a_password_is_not_shut_out_of_ssh() {
        let mut machine = alices();
        machine.put(
            "etc/ssh/sshd_config",
            "Include /etc/ssh/sshd_config.d/*.conf\nUsePAM yes\n"
        );
        machine.put("etc/sudoers", "%wheel ALL=(ALL) ALL\n");
        let lua = "machine({ ssh_passwords = false })\n";
        machine.facts.over_ssh = true;
        // Nobody has a key: passwords stay on.
        assert_eq!(machine.check(lua), NOTHING);

        let with_bob = format!(
            "{lua}users({{ bob = {{ password_hash = \"{HASH}\", groups = {{ \
             \"wheel\" }}, ssh_keys = {{ \"{KEY}\" }} }} }})\n"
        );
        let setting = "machine.ssh_passwords";
        assert_eq!(machine.check(&with_bob), breaks(setting));
        machine.facts.over_ssh = false;
        assert_eq!(machine.check(&with_bob), NOTHING);
        machine.facts.over_ssh = true;
        machine.put("etc/ssh/sshd_config.d/00-zoi-passwords.conf", "");
        assert_eq!(machine.check(&with_bob), NOTHING, "they are off already");
    }

    #[test]
    fn somebody_can_become_root() {
        let mut machine = alices();
        machine.facts.removed.insert("usr/bin/sudo".to_string());
        assert_eq!(machine.check(""), breaks("packages, users"));
        let root =
            format!("users({{ root = {{ password_hash = \"{HASH}\" }} }})");
        assert_eq!(machine.check(&root), NOTHING);
        machine.program("usr/lib/polkit-1/polkitd");
        assert_eq!(machine.check(""), NOTHING);
    }

    #[test]
    fn a_login_needs_dbus() {
        let machine = Machine::new("");
        machine.unit("dbus-broker.service", false);
        let units = machine.root().join("etc/systemd/system");
        fs::create_dir_all(&units).expect("dir");
        symlink(
            "/usr/lib/systemd/system/dbus-broker.service",
            units.join("dbus.service")
        )
        .expect("link");
        assert_eq!(machine.check(""), NOTHING);
        let off = "services({ [\"dbus-broker\"] = { enable = false } })";
        assert_eq!(
            machine.check(off),
            breaks("services[\"dbus-broker.service\"]")
        );
        machine.unit("dbus.service", false);
        assert_eq!(machine.check(off), NOTHING);
    }

    #[test]
    fn there_is_one_graphical_login() {
        let machine = Machine::new("");
        for unit in ["gdm.service", "sddm.service"] {
            machine.put(
                &format!("usr/lib/systemd/system/{unit}"),
                "[Install]\nAlias=display-manager.service\n"
            );
        }
        let units = machine.root().join("etc/systemd/system");
        fs::create_dir_all(&units).expect("dir");
        symlink(
            "/usr/lib/systemd/system/gdm.service",
            units.join("display-manager.service")
        )
        .expect("link");
        assert_eq!(machine.check(""), NOTHING);
        let lua = |gdm: bool, sddm: bool| {
            format!(
                "services({{ [\"gdm.service\"] = {{ enable = {gdm} }}, \
                 [\"sddm.service\"] = {{ enable = {sddm} }} }})"
            )
        };
        assert_eq!(machine.check(&lua(false, true)), NOTHING);
        assert_eq!(
            machine.check(&lua(false, false)),
            warns("services[\"gdm.service\"]")
        );
        assert_eq!(
            machine.check(&lua(true, true)),
            warns("services[\"gdm.service\"], services[\"sddm.service\"]")
        );
    }
}
