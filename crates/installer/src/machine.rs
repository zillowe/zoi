//! How the new system looks after itself: the `machine({...})` block of its
//! `system.lua`.

use std::fmt::Write as _;

use zoi_system::machine::MachineConfig;

use crate::config::{Credentials, Firewall, InstallConfig};
use crate::distro::Distro;

/// The settings of the new system: those of `config`, and the profile's
/// where it says nothing and they fit the other answers.
#[must_use]
pub fn settings(
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro
) -> MachineConfig {
    let own = config.machine.clone().unwrap_or_default();
    let mut profile = distro
        .profile(&config.profile)
        .and_then(|p| p.machine.clone())
        .unwrap_or_default();
    if !a_key_is_enough(config, credentials, distro) {
        profile.ssh_passwords = None;
    }
    if config.hibernate {
        profile.sleep = None;
        profile.watchdog = None;
    }
    if config.firewall != Firewall::Firewalld {
        profile.strict_container_ports = None;
    }
    own.or(&profile)
}

/// Whether the new system can be administered over SSH with nothing but the
/// keys given: root has one, or a user with sudo and a password for it.
/// People who are only known later have none.
fn a_key_is_enough(
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro
) -> bool {
    config.runs_ssh(distro)
        && config.domain.is_none()
        && !config.first_boot_user
        && (!config.root_ssh_keys.is_empty()
            || config.users.iter().any(|user| {
                user.sudo
                    && !user.ssh_keys.is_empty()
                    && credentials.has_password(&user.name)
                    && !credentials.is_locked(&user.name)
            }))
}

/// The block with `settings`, or nothing without any.
pub(crate) fn system_lua_block(settings: &MachineConfig) -> String {
    let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(settings)
    else {
        return String::new();
    };
    if fields.is_empty() {
        return String::new();
    }
    let mut lua = "machine({\n".to_string();
    for (name, value) in fields {
        // Switches and numbers are written as in JSON.
        let _ = writeln!(lua, "\t{name} = {value},");
    }
    lua.push_str("})\n\n");
    lua
}

/// What the review says about `settings`.
pub(crate) fn review(settings: &MachineConfig) -> Vec<String> {
    let mut lines = Vec::new();
    if settings.ssh_passwords == Some(false) {
        lines.push("SSH: with a key only, no passwords".to_string());
    }
    if settings.sleep == Some(false) {
        lines.push("Sleep: never, and the lid does nothing".to_string());
    }
    if settings.watchdog == Some(true) {
        lines.push("Watchdog: restarts a computer that froze".to_string());
    }
    if settings.notes == Some(true) {
        lines.push(
            "Notes at login: a kernel crash, a network card without a driver"
                .to_string()
        );
    }
    if settings.strict_container_ports == Some(true) {
        lines.push(
            "Containers: their ports are closed until firewalld opens them"
                .to_string()
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::User;

    /// An installation of the server with the user alex, who may use sudo
    /// and has the SSH keys `keys`.
    fn server(distro: &Distro, keys: &[&str]) -> (InstallConfig, Credentials) {
        let mut config = InstallConfig::defaults(distro);
        config.choose_profile(distro, "server");
        config.users.push(User {
            name: "alex".to_string(),
            sudo: true,
            shell: None,
            groups: Vec::new(),
            full_name: None,
            ssh_keys: keys.iter().map(|key| (*key).to_string()).collect()
        });
        let mut credentials = Credentials::default();
        credentials
            .users
            .insert("alex".to_string(), "$y$hash".to_string());
        (config, credentials)
    }

    #[test]
    fn passwords_go_only_with_a_key_that_is_enough() {
        let distro = Distro::example();
        let passwords =
            |(config, credentials): &(InstallConfig, Credentials)| {
                settings(config, credentials, &distro).ssh_passwords
            };
        let without = server(&distro, &[]);
        assert_eq!(passwords(&without), None);
        let with = server(&distro, &["ssh-ed25519 AAAA a@b"]);
        assert_eq!(passwords(&with), Some(false));

        // Sudo would ask for a password nobody has.
        let (config, _) = with.clone();
        assert_eq!(passwords(&(config, Credentials::default())), None);
        let (mut config, credentials) = with.clone();
        config.first_boot_user = true;
        assert_eq!(passwords(&(config, credentials)), None);

        let (mut config, credentials) = without;
        config
            .root_ssh_keys
            .push("ssh-ed25519 AAAA a@b".to_string());
        assert_eq!(passwords(&(config, credentials)), Some(false));

        // An answer of one's own counts.
        let (mut config, credentials) = with.clone();
        config.machine = Some(MachineConfig {
            ssh_passwords: Some(true),
            ..MachineConfig::default()
        });
        assert_eq!(passwords(&(config, credentials)), Some(true));

        let (mut config, credentials) = with;
        config.choose_profile(&distro, "minimal");
        assert_eq!(
            settings(&config, &credentials, &distro),
            MachineConfig::default()
        );
    }

    #[test]
    fn who_wants_to_hibernate_can() {
        let distro = Distro::example();
        let (mut config, credentials) = server(&distro, &[]);
        let of = |config: &InstallConfig| {
            let settings = settings(config, &credentials, &distro);
            (settings.sleep, settings.watchdog)
        };
        assert_eq!(of(&config), (Some(false), Some(true)));
        config.hibernate = true;
        assert_eq!(of(&config), (None, None));
    }

    #[test]
    fn container_ports_need_firewalld() {
        let distro = Distro::example();
        let (mut config, credentials) = server(&distro, &[]);
        let strict = |config: &InstallConfig| {
            settings(config, &credentials, &distro).strict_container_ports
        };
        assert_eq!(strict(&config), Some(true));
        config.firewall = Firewall::Ufw;
        assert_eq!(strict(&config), None);
    }

    #[test]
    fn the_block_is_what_zoi_reads() {
        assert_eq!(system_lua_block(&MachineConfig::default()), "");
        let distro = Distro::example();
        let (config, credentials) = server(&distro, &["ssh-ed25519 AAAA a@b"]);
        let settings = settings(&config, &credentials, &distro);
        let lua = system_lua_block(&settings);
        let read = zoi_system::config::parse_system_lua(&lua).expect("parse");
        assert_eq!(read.machine, Some(settings), "{lua}");
    }
}
