//! How the new system looks after itself: the `machine({...})` block of its
//! `system.lua`.

use std::fmt::Write as _;
use std::path::Path;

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

/// Where charging stops when somebody chooses to have it stopped, in percent.
pub const CHARGE_LIMIT: u8 = 80;

/// What a charge limit is for.
pub const CHARGE_LIMIT_HELP: &str = "A battery that stays plugged in lives \
                                     longer when it is not full. It lasts a \
                                     fifth less time without power. You can \
                                     change this later in system.lua.";

/// Whether the chosen profile is one where the installers offer a charge
/// limit, on a computer with a battery that can have one
/// ([`has_limited_battery`]).
#[must_use]
pub fn offers_charge_limit(config: &InstallConfig, distro: &Distro) -> bool {
    distro.charge_limit_profiles.contains(&config.profile)
}

/// Whether this computer has a battery whose charging can be limited.
#[must_use]
pub fn has_limited_battery() -> bool {
    zoi_system::machine::can_limit(Path::new(zoi_system::machine::BATTERIES))
}

/// Whether charging stops early in the new system.
#[must_use]
pub fn limits_charge(config: &InstallConfig) -> bool {
    config
        .machine
        .as_ref()
        .is_some_and(|machine| machine.charge_limit.is_some())
}

/// Has charging stop early in the new system, or not.
pub fn limit_charge(config: &mut InstallConfig, limit: bool) {
    let mut machine = config.machine.take().unwrap_or_default();
    // A limit from a configuration stays.
    machine.charge_limit =
        limit.then(|| machine.charge_limit.unwrap_or(CHARGE_LIMIT));
    config.machine = (machine != MachineConfig::default()).then_some(machine);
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
    if let Some(percent) = settings.charge_limit {
        lines.push(format!("Battery: charging stops at {percent} %"));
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
    fn the_charge_limit_goes_with_the_profile() {
        let distro = Distro::example();
        let (mut config, credentials) = server(&distro, &[]);
        assert!(offers_charge_limit(&config, &distro));
        assert_eq!(settings(&config, &credentials, &distro).charge_limit, None);
        limit_charge(&mut config, true);
        assert!(limits_charge(&config));
        let settings = settings(&config, &credentials, &distro);
        assert_eq!(settings.charge_limit, Some(CHARGE_LIMIT));
        assert_eq!(settings.sleep, Some(false), "the profile's stay");
        config.choose_profile(&distro, "plasma");
        assert!(limits_charge(&config));

        config.choose_profile(&distro, "minimal");
        assert!(!offers_charge_limit(&config, &distro));
        assert_eq!(config.machine, None);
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
