//! Whether the network stays, and a computer used over SSH can be reached.

use std::fs;

use super::{Finding, Severity, System, full_name};
use crate::config::SystemConfig;
use crate::settings::RESOLVED_SERVICE;
use crate::tailscale::{DAEMON, Mode};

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

/// The firewall with zones.
const FIREWALLD: &str = "firewalld.service";

/// The one with rules for ports.
const UFW: &str = "ufw.service";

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
    findings.extend(firewall_without_ssh(system));
    findings.extend(only_through_tailscale(system));
    findings.extend(container_ports_without_firewall(system));
    findings.extend(container_ports_of_podman(system));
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

/// The ports that the SSH server listens on.
fn ssh_ports(system: &System) -> Vec<u16> {
    let more = fs::read_dir(system.root.join("etc/ssh/sshd_config.d"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| fs::read_to_string(entry.path()).unwrap_or_default());
    let text: Vec<String> = std::iter::once(system.text("etc/ssh/sshd_config"))
        .chain(more)
        .collect();
    let ports: Vec<u16> = text
        .iter()
        .flat_map(|text| text.lines())
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let is_port = words.next()?.eq_ignore_ascii_case("port");
            is_port.then(|| words.next()?.parse::<u16>().ok()).flatten()
        })
        .collect();
    if ports.is_empty() { vec![22] } else { ports }
}

/// Whether `listed`, such as `22,80` or `1000-2000` (with `:` for ufw), has
/// one of `ports`.
fn has_port(listed: &str, ports: &[u16]) -> bool {
    listed.split(',').any(|part| {
        let (first, last) = part.split_once(['-', ':']).unwrap_or((part, part));
        matches!((first.parse::<u16>(), last.parse::<u16>()),
            (Ok(first), Ok(last))
                if ports.iter().any(|port| (first..=last).contains(port)))
    })
}

/// Whether the zone of firewalld in the text `zone` lets SSH in.
fn zone_allows(system: &System, zone: &str, ports: &[u16]) -> bool {
    // The service can be given other ports.
    let service = ports.contains(&22)
        || system.root.join("etc/firewalld/services/ssh.xml").exists();
    zone.split('<').any(|tag| {
        let value = |name: &str| {
            tag.split_once(&format!(" {name}=\""))
                .and_then(|(_, rest)| rest.split_once('"'))
                .map_or("", |(value, _)| value)
        };
        match tag.split_whitespace().next() {
            Some("zone") => value("target") == "ACCEPT",
            Some("service") => service && value("name") == "ssh",
            Some("port") => has_port(value("port"), ports),
            _ => false
        }
    })
}

/// Whether firewalld lets SSH in, when that can be told: by the zone for what
/// is in no other, or by one that this system has of its own.
fn firewalld_allows(system: &System, ports: &[u16]) -> Option<bool> {
    let settings = system.text("etc/firewalld/firewalld.conf");
    let default = settings
        .lines()
        .filter_map(|line| line.trim().strip_prefix("DefaultZone="))
        .next_back()
        .map_or("public", str::trim);
    let own = "etc/firewalld/zones";
    let text = [own, "usr/lib/firewalld/zones"]
        .iter()
        .map(|dir| system.text(&format!("{dir}/{default}.xml")))
        .find(|text| !text.is_empty())?;
    let others = fs::read_dir(system.root.join(own))
        .into_iter()
        .flatten()
        .flatten()
        // That of Tailscale is only for who comes through it.
        .filter(|entry| entry.file_name() != "tailscale.xml")
        .filter_map(|entry| fs::read_to_string(entry.path()).ok());
    Some(
        std::iter::once(text)
            .chain(others)
            .any(|zone| zone_allows(system, &zone, ports))
    )
}

/// Whether ufw lets SSH in, when it is turned on.
fn ufw_allows(system: &System, ports: &[u16]) -> Option<bool> {
    let has = |path: &str, wanted: &str| {
        system
            .text(path)
            .lines()
            .any(|line| line.trim().replace('"', "") == wanted)
    };
    if !has("etc/ufw/ufw.conf", "ENABLED=yes") {
        return None;
    }
    let rules =
        system.text("etc/ufw/user.rules") + &system.text("etc/ufw/user6.rules");
    let allows = |rule: &str| {
        let mut words = rule.split_whitespace();
        let refuses = rule.contains("-j DROP") || rule.contains("-j REJECT");
        let port = words
            .find(|word| matches!(*word, "--dport" | "--dports"))
            .and_then(|_| words.next());
        !refuses
            && !rule.contains("-p udp")
            && port.is_none_or(|port| has_port(port, ports))
    };
    Some(
        has("etc/default/ufw", "DEFAULT_INPUT_POLICY=ACCEPT")
            || rules
                .lines()
                .filter(|line| line.starts_with("-A ufw-user-input "))
                .any(allows)
    )
}

/// A firewall starts that refuses SSH, on a computer used over SSH.
fn firewall_without_ssh(system: &System) -> Option<Finding> {
    if !system.facts.over_ssh {
        return None;
    }
    let ports = ssh_ports(system);
    let blocks = |unit: &str, allows: Option<bool>| {
        !system.starts_now(unit)
            && system.starts_after(unit)
            && allows == Some(false)
    };
    let (unit, how) = if blocks(FIREWALLD, firewalld_allows(system, &ports)) {
        (FIREWALLD, "`sudo firewall-offline-cmd --add-service=ssh`")
    } else if blocks(UFW, ufw_allows(system, &ports)) {
        (UFW, "`sudo ufw allow ssh`")
    } else {
        return None;
    };
    Some(Finding::new(
        &format!("services[\"{unit}\"]"),
        Severity::Breaks,
        "This computer is used over SSH, and the firewall that is turned on \
         does not let SSH in: once you log out, you cannot log in again.",
        &format!(
            "Let SSH in first, with {how} or the port your SSH server uses, \
             or leave the firewall off."
        )
    ))
}

/// SSH is to be closed for every network but Tailscale's.
fn only_through_tailscale(system: &System) -> Option<Finding> {
    let wants = |config: &SystemConfig| {
        config.tailscale.as_ref().is_some_and(|t| t.ssh_only)
    };
    if !wants(system.config) {
        return None;
    }
    let mode = crate::tailscale::read_record(system.root)
        .map_or(Mode::Closed, |record| record.mode);
    if mode == Mode::Closed && !system.starts_after(DAEMON) {
        return Some(Finding::new(
            &format!("tailscale.ssh_only, {}", system.cause(DAEMON)),
            system.unless_local(),
            "SSH is closed for every network but Tailscale's, and Tailscale \
             does not run after this: nobody can log in over SSH any more.",
            "Keep the package tailscale and its service, or remove ssh_only \
             from tailscale({...}), which opens SSH again."
        ));
    }
    let is_new = !system.applied.config.as_ref().is_some_and(wants);
    (is_new && system.facts.over_ssh && mode == Mode::Waiting).then(|| {
        Finding::new(
            "tailscale.ssh_only",
            Severity::Warning,
            "This computer is used over SSH. Once somebody has logged in \
             through Tailscale, SSH is closed for every other network.",
            "Be sure that you can reach it through Tailscale: `sudo zoi \
             system tailscale status` shows its address there."
        )
    })
}

/// Ports of containers are to wait for a firewall that does not run.
fn container_ports_without_firewall(system: &System) -> Option<Finding> {
    let machine = system.config.machine.as_ref()?;
    // Without the unit, that is said when it is applied.
    (machine.strict_container_ports == Some(true)
        && system.keeps_unit(FIREWALLD)
        && !system.starts_after(FIREWALLD))
    .then(|| {
        Finding::new(
            "machine.strict_container_ports",
            Severity::Warning,
            "The ports that containers publish stay open for every network, \
             as only firewalld closes them and it does not run.",
            "Enable [\"firewalld.service\"] in services({...}), or remove \
             strict_container_ports."
        )
    })
}

/// Ports of containers are to wait for firewalld, with which root's Podman
/// refuses to publish any. Said once: without root it is not affected.
fn container_ports_of_podman(system: &System) -> Option<Finding> {
    let wants = |config: &SystemConfig| {
        config
            .machine
            .as_ref()
            .is_some_and(|m| m.strict_container_ports == Some(true))
    };
    let is_new = !system.applied.config.as_ref().is_some_and(wants);
    (wants(system.config)
        && is_new
        && system.keeps("usr/bin/podman")
        && system.starts_after(FIREWALLD))
    .then(|| {
        Finding::new(
            "machine.strict_container_ports",
            Severity::Warning,
            "Podman is installed. Run as root, it no longer starts a \
             container that publishes a port, also one that exists already.",
            "Run such containers without root, or publish no port and let \
             firewalld forward it to the container's address."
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
    fn a_firewall_that_starts_lets_ssh_in() {
        let mut machine = Machine::new("");
        machine.unit("sshd.service", true);
        machine.unit(FIREWALLD, false);
        let on = service(FIREWALLD, true);
        let setting = "services[\"firewalld.service\"]";
        let zone = |rules: &str| format!("<zone>\n  {rules}\n</zone>");
        let public = "usr/lib/firewalld/zones/public.xml";
        machine.facts.over_ssh = true;
        assert_eq!(machine.check(&on), NOTHING, "it is not known");
        machine.put(public, &zone("<service name=\"mdns\"/>"));
        assert_eq!(machine.check(&on), breaks(setting));
        machine.facts.over_ssh = false;
        assert_eq!(machine.check(&on), NOTHING);
        machine.facts.over_ssh = true;
        machine.put(public, &zone("<service name=\"ssh\"/>"));
        assert_eq!(machine.check(&on), NOTHING);

        // Another zone, and another port.
        machine.put("etc/firewalld/firewalld.conf", "DefaultZone=drop\n");
        machine.put(
            "usr/lib/firewalld/zones/drop.xml",
            "<zone target=\"DROP\">\n</zone>"
        );
        assert_eq!(machine.check(&on), breaks(setting));
        machine.put("etc/ssh/sshd_config.d/port.conf", "Port 2222\n");
        let own = "etc/firewalld/zones/home.xml";
        machine.put(own, &zone("<service name=\"ssh\"/>"));
        assert_eq!(machine.check(&on), breaks(setting));
        machine.put(own, &zone("<port protocol=\"tcp\" port=\"2000-2300\"/>"));
        assert_eq!(machine.check(&on), NOTHING);

        // One that runs already lets this connection in.
        fs::remove_file(machine.root().join(own)).expect("remove");
        let wants = "etc/systemd/system/multi-user.target.wants";
        machine.put(&format!("{wants}/{FIREWALLD}"), "");
        assert_eq!(machine.check(&on), NOTHING);
    }

    #[test]
    fn container_ports_need_firewalld() {
        let machine = Machine::new("");
        let lua = "machine({ strict_container_ports = true })\n";
        assert_eq!(machine.check(lua), NOTHING);
        machine.unit(FIREWALLD, false);
        let setting = "machine.strict_container_ports";
        assert_eq!(machine.check(lua), warns(setting));
        let on = format!("{lua}{}", service(FIREWALLD, true));
        assert_eq!(machine.check(&on), NOTHING);
    }

    #[test]
    fn roots_podman_cannot_publish_ports_then() {
        let machine = Machine::new("");
        machine.unit(FIREWALLD, true);
        machine.program("usr/bin/podman");
        let lua = "machine({ strict_container_ports = true })\n";
        assert_eq!(machine.check(""), NOTHING);
        assert_eq!(machine.check(lua), warns("machine.strict_container_ports"));
        machine.applied(lua, &[]);
        assert_eq!(machine.check(lua), NOTHING, "it was said");
    }

    #[test]
    fn ufw_lets_ssh_in_by_a_rule() {
        let mut machine = Machine::new("");
        machine.unit(UFW, false);
        machine.facts.over_ssh = true;
        let on = service(UFW, true);
        assert_eq!(machine.check(&on), NOTHING);
        machine.put("etc/ufw/ufw.conf", "ENABLED=yes\nLOGLEVEL=low\n");
        let setting = "services[\"ufw.service\"]";
        for (rule, lets_in) in [
            ("-p tcp --dport 80 -j ACCEPT", false),
            ("-p tcp --dport 22 -j DROP", false),
            ("-p udp --dport 22 -j ACCEPT", false),
            ("-p tcp --dport 22 -j ACCEPT", true),
            ("-p tcp -m multiport --dports 80,20:30 -j ACCEPT", true),
            ("-s 192.168.0.0/16 -j ACCEPT", true)
        ] {
            let rules = format!("*filter\n-A ufw-user-input {rule}\nCOMMIT\n");
            machine.put("etc/ufw/user.rules", &rules);
            let expected = if lets_in { NOTHING } else { breaks(setting) };
            assert_eq!(machine.check(&on), expected, "{rule}");
        }
    }

    #[test]
    fn who_comes_only_through_tailscale_needs_it() {
        let mut machine = Machine::new("");
        for unit in [DAEMON, crate::tailscale::SERVICE, FIREWALLD] {
            machine.unit(unit, false);
        }
        let lua = "tailscale({ ssh_only = true })\n";
        let off = format!("{lua}{}", service(DAEMON, false));
        assert_eq!(machine.check(lua), NOTHING);
        // It stays open until somebody has logged in through it.
        assert_eq!(machine.check(&off), NOTHING);
        machine.facts.over_ssh = true;
        assert_eq!(machine.check(lua), warns("tailscale.ssh_only"));
        machine.applied(lua, &[(DAEMON, true)]);
        assert_eq!(machine.check(lua), NOTHING);

        machine.put("var/lib/zoi/tailscale.json", r#"{"mode": "closed"}"#);
        assert_eq!(machine.check(lua), NOTHING);
        let setting = "tailscale.ssh_only, services[\"tailscaled.service\"]";
        assert_eq!(machine.check(&off), breaks(setting));
        machine.facts.over_ssh = false;
        assert_eq!(machine.check(&off), warns(setting));
        assert_eq!(machine.check(&service(DAEMON, false)), NOTHING);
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
