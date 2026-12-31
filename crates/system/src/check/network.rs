//! Whether the network stays, and a computer used over SSH can be reached.

use super::{Finding, Severity, System, full_name};
use crate::config::SystemConfig;
use crate::settings::RESOLVED_SERVICE;

/// The services that set up a network.
const MANAGERS: &[&str] = &[
    NETWORK_MANAGER,
    NETWORKD,
    "dhcpcd.service",
    IWD,
    "connman.service",
    "wicked.service",
    "networking.service"
];

/// The usual one of a desktop, which does Wi-Fi as well.
const NETWORK_MANAGER: &str = "NetworkManager.service";

/// The one that `network = "networkd"` turns on.
const NETWORKD: &str = "systemd-networkd.service";

/// The Wi-Fi of systems without `NetworkManager`.
const IWD: &str = "iwd.service";

/// The units that let people log in over SSH.
pub(super) const SSH: &[&str] = &[
    "sshd.service",
    "sshd.socket",
    "ssh.service",
    "ssh.socket",
    "dropbear.service"
];

/// What applying the configuration breaks about the network.
pub(super) fn check(system: &System) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(no_network(system));
    findings.extend(no_wifi(system));
    findings.extend(two_managers(system));
    findings.extend(no_ssh(system));
    findings.extend(resolver_conflict(system.config));
    findings
}

/// Nothing sets up the network any more.
fn no_network(system: &System) -> Option<Finding> {
    // One unit for each interface.
    let others = system
        .linked_in("etc/systemd/system")
        .iter()
        .any(|unit| unit.starts_with("dhcpcd@") || unit.starts_with("netctl"));
    if others || !system.loses_all(MANAGERS) {
        return None;
    }
    let applied = system.applied.config.as_ref();
    let was_networkd = applied
        .and_then(|config| config.system.network.as_deref())
        == Some("networkd");
    let setting = if was_networkd
        && system.starts_now(NETWORKD)
        && !system.config.services.contains_key(NETWORKD)
        && system.keeps_unit(NETWORKD)
    {
        "system.network".to_string()
    } else {
        system.cause_of_all(MANAGERS)
    };
    Some(Finding::new(
        &setting,
        system.unless_local(),
        &format!(
            "Nothing sets up the network after this, so the computer has \
             none{}.",
            if system.facts.over_ssh {
                ", and it is used over SSH"
            } else {
                ""
            }
        ),
        "Set network = \"networkd\" in system({...}), or keep the package and \
         the service of what does it now, such as \
         [\"NetworkManager.service\"] = { enable = true }."
    ))
}

/// systemd-networkd takes the place of `NetworkManager` on a computer that is
/// on a Wi-Fi: Zoi sets it up for cables only.
fn no_wifi(system: &System) -> Option<Finding> {
    if !system.starts_now(NETWORK_MANAGER)
        || system.starts_after(NETWORK_MANAGER)
        || !system.starts_after(NETWORKD)
        || system.starts_after(IWD)
    {
        return None;
    }
    let routes = system.text("proc/net/route");
    let interface = routes.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let interface = fields.next()?;
        (fields.next()? == "00000000").then_some(interface)
    })?;
    system
        .root
        .join(format!("sys/class/net/{interface}/wireless"))
        .is_dir()
        .then(|| {
            Finding::new(
                &format!("system.network, {}", system.cause(NETWORK_MANAGER)),
                system.unless_local(),
                &format!(
                    "The computer is on a Wi-Fi ({interface}), which \
                     NetworkManager connects. network = \"networkd\" sets up \
                     cables only."
                ),
                "Keep NetworkManager.service enabled with network = \"none\", \
                 or connect the Wi-Fi with iwd.service."
            )
        })
}

/// Two services set up the same cards.
fn two_managers(system: &System) -> Option<Finding> {
    (system.config.system.network.as_deref() == Some("networkd")
        && system.starts_after(NETWORKD)
        && system.starts_after(NETWORK_MANAGER))
    .then(|| {
        Finding::new(
            &format!("system.network, services[\"{NETWORK_MANAGER}\"]"),
            Severity::Warning,
            "systemd-networkd and NetworkManager both set up the network on \
             every cable, and get in each other's way.",
            "Set network = \"none\" to use NetworkManager, or disable \
             NetworkManager.service."
        )
    })
}

/// A computer used over SSH has no SSH server any more. Without a connection
/// it is what the user wants.
fn no_ssh(system: &System) -> Option<Finding> {
    (system.facts.over_ssh && system.loses_all(SSH)).then(|| {
        Finding::new(
            &system.cause_of_all(SSH),
            Severity::Breaks,
            "This computer is used over SSH, and no SSH server runs on it \
             after this: once you log out, you cannot log in again.",
            "Keep the package openssh, and [\"sshd.service\"] = { enable = \
             true } in services({...})."
        )
    })
}

/// Names are to be looked up by systemd-resolved, which is turned off.
pub(super) fn resolver_conflict(config: &SystemConfig) -> Option<Finding> {
    let off = config.services.iter().any(|(name, service)| {
        full_name(name).as_deref() == Some(RESOLVED_SERVICE) && !service.enable
    });
    if !off {
        return None;
    }
    let needs_it = if config.system.network.as_deref() == Some("networkd") {
        "system.network"
    } else {
        let dns = config.system.dns.clone()?;
        crate::dns::Dns::try_from(dns).ok()?.resolved_conf()?;
        "system.dns"
    };
    Some(Finding::new(
        &format!("{needs_it}, services[\"{RESOLVED_SERVICE}\"]"),
        Severity::Warning,
        "/etc/resolv.conf leads to systemd-resolved, which is disabled: no \
         name of a website or server is found, so Zoi cannot download \
         anything either.",
        &format!(
            "Remove systemd-resolved.service from services({{...}}), or \
             {needs_it} from system({{...}})."
        )
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use super::super::tests::{Machine, NOTHING, breaks, warns};
    use super::*;

    /// The services block turning `unit` on or off.
    fn service(unit: &str, on: bool) -> String {
        format!("services({{ [\"{unit}\"] = {{ enable = {on} }} }})\n")
    }

    #[test]
    fn the_network_is_not_lost_unnoticed() {
        let mut machine = Machine::new("");
        machine.unit(NETWORK_MANAGER, true);
        machine.unit(NETWORKD, false);
        assert_eq!(machine.check(""), NOTHING);
        let off = service("NetworkManager", false);
        let setting = "services[\"NetworkManager.service\"]";
        assert_eq!(machine.check(&off), warns(setting));
        let other = format!("{off}system({{ network = \"networkd\" }})");
        assert_eq!(machine.check(&other), NOTHING);
        machine.facts.over_ssh = true;
        assert_eq!(machine.check(&off), breaks(setting));

        // Its package goes.
        machine
            .facts
            .removed
            .insert(format!("usr/lib/systemd/system/{NETWORK_MANAGER}"));
        assert_eq!(machine.check(""), breaks("packages"));
    }

    #[test]
    fn what_zoi_enabled_and_is_not_asked_for_goes() {
        let machine = Machine::new("");
        machine.unit(NETWORKD, true);
        let lua = "system({ network = \"networkd\" })";
        machine.applied(lua, &[(NETWORKD, true)]);
        assert_eq!(machine.check(lua), NOTHING);
        assert_eq!(machine.check(""), warns("system.network"));
    }

    #[test]
    fn a_wifi_needs_more_than_networkd() {
        let machine = Machine::new("");
        machine.unit(NETWORK_MANAGER, true);
        machine.unit(NETWORKD, false);
        machine.unit(IWD, false);
        machine.put(
            "proc/net/route",
            "Iface Destination Gateway\nwlan0 0001A8C0 0\nwlan0 00000000 1\n"
        );
        let lua = "system({ network = \"networkd\" })\nservices({ \
                   [\"NetworkManager.service\"] = { enable = false } })";
        assert_eq!(machine.check(lua), NOTHING);
        fs::create_dir_all(machine.root().join("sys/class/net/wlan0/wireless"))
            .expect("wireless");
        let setting = "system.network, services[\"NetworkManager.service\"]";
        assert_eq!(machine.check(lua), warns(setting));
        let with_iwd = lua.replace(
            "services({",
            "services({ [\"iwd.service\"] = { enable = true },"
        );
        assert_eq!(machine.check(&with_iwd), NOTHING);
        let both = "system({ network = \"networkd\" })";
        assert_eq!(machine.check(both), warns(setting));
    }

    #[test]
    fn ssh_only_matters_to_who_uses_it() {
        let mut machine = Machine::new("");
        machine.unit("sshd.service", true);
        let off = service("sshd.service", false);
        assert_eq!(machine.check(&off), NOTHING);
        machine.facts.over_ssh = true;
        assert_eq!(machine.check(&off), breaks("services[\"sshd.service\"]"));
        machine.unit("sshd.socket", true);
        assert_eq!(machine.check(&off), NOTHING);
    }

    #[test]
    fn names_need_the_resolver_they_are_sent_to() {
        let machine = Machine::new("");
        let off = service("systemd-resolved", false);
        assert_eq!(machine.check(&off), NOTHING);
        let network = format!("{off}system({{ dns = \"network\" }})");
        assert_eq!(machine.check(&network), NOTHING);
        assert_eq!(
            machine.check(&format!("{off}system({{ dns = \"quad9\" }})")),
            warns("system.dns, services[\"systemd-resolved.service\"]")
        );
    }
}
