//! Networks made of others: VLANs, bonds and bridges, and the proxy.
//!
//! A link is written as `dracut.cmdline(7)` writes it, so what works on a
//! kernel command line works here: `vlan=vlan10:enp1s0`,
//! `bond=bond0:enp1s0,enp2s0:mode=active-backup`, `bridge=br0:enp1s0`. The
//! installed system gets them as systemd-networkd files, or as
//! `NetworkManager` profiles.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// The bonding modes the kernel has, in the order of their numbers.
const BOND_MODES: &[&str] = &[
    "balance-rr",
    "active-backup",
    "balance-xor",
    "broadcast",
    "802.3ad",
    "balance-tlb",
    "balance-alb"
];

/// What a link is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A VLAN on another interface.
    Vlan {
        /// Its number, 1 to 4094.
        id: u16,
        /// The interface it is on.
        parent: String
    },
    /// Several interfaces used as one.
    Bond {
        /// The interfaces.
        ports: Vec<String>,
        /// One of [`BOND_MODES`].
        mode: String
    },
    /// A switch with these interfaces in it, for virtual machines.
    Bridge {
        /// The interfaces.
        ports: Vec<String>
    }
}

/// An interface made of others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Link {
    /// Its name (`bond0`).
    pub name: String,
    /// What it is.
    pub kind: Kind
}

/// Whether `name` can be an interface's.
#[must_use]
pub fn valid_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && !matches!(name, "." | ".." | "all" | "default")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The number at the end of a VLAN's name, as dracut reads it: `vlan0005`,
/// `vlan5`, `enp1s0.0005` and `enp1s0.5` are all 5.
fn vlan_id(name: &str) -> Option<u16> {
    let digits = name
        .rsplit_once('.')
        .map(|(_, id)| id)
        .or_else(|| name.strip_prefix("vlan"))?;
    digits.parse().ok().filter(|id| (1..=4094).contains(id))
}

impl TryFrom<String> for Link {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let wrong = || {
            format!(
                "'{text}' is not a link: write vlan=vlan10:enp1s0, \
                 bond=bond0:enp1s0,enp2s0:mode=active-backup or \
                 bridge=br0:enp1s0"
            )
        };
        let (kind, rest) = text.trim().split_once('=').ok_or_else(wrong)?;
        let mut fields = rest.split(':');
        let name = fields.next().unwrap_or_default().to_string();
        let ports: Vec<String> = fields
            .next()
            .unwrap_or_default()
            .split(',')
            .map(String::from)
            .collect();
        let options = fields.next();
        if fields.next().is_some()
            || !valid_interface(&name)
            || !ports.iter().all(|p| valid_interface(p) && *p != name)
        {
            return Err(wrong());
        }
        let kind = match (kind, options) {
            ("vlan", None) => {
                let [parent] = ports.as_slice() else {
                    return Err(wrong());
                };
                let id = vlan_id(&name).ok_or_else(|| {
                    format!(
                        "the VLAN's name says its number, 1 to 4094: vlan10 \
                         or {parent}.10, not '{name}'"
                    )
                })?;
                Kind::Vlan {
                    id,
                    parent: parent.clone()
                }
            }
            ("bond", options) => {
                let mode = match options {
                    None => "active-backup",
                    Some(o) => o.strip_prefix("mode=").ok_or_else(wrong)?
                };
                if !BOND_MODES.contains(&mode) {
                    return Err(format!(
                        "'{mode}' is not a bonding mode: {}",
                        BOND_MODES.join(", ")
                    ));
                }
                Kind::Bond {
                    ports,
                    mode: mode.to_string()
                }
            }
            ("bridge", None) => Kind::Bridge { ports },
            _ => return Err(wrong())
        };
        Ok(Self { name, kind })
    }
}

impl From<Link> for String {
    fn from(link: Link) -> Self {
        link.to_string()
    }
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.name;
        match &self.kind {
            Kind::Vlan { parent, .. } => write!(f, "vlan={name}:{parent}"),
            Kind::Bond { ports, mode } => {
                write!(f, "bond={name}:{}:mode={mode}", ports.join(","))
            }
            Kind::Bridge { ports } => {
                write!(f, "bridge={name}:{}", ports.join(","))
            }
        }
    }
}

impl Link {
    /// The interfaces it is made of.
    #[must_use]
    pub fn ports(&self) -> &[String] {
        match &self.kind {
            Kind::Vlan { parent, .. } => std::slice::from_ref(parent),
            Kind::Bond { ports, .. } | Kind::Bridge { ports } => ports
        }
    }
}

/// Reads the links in `text`, separated by spaces.
///
/// # Errors
///
/// Returns what is wrong with the first that is not one, or with them
/// together (see [`problem`]).
pub fn parse(text: &str) -> Result<Vec<Link>, String> {
    let links = text
        .split_whitespace()
        .map(|link| Link::try_from(link.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    problem(&links).map_or(Ok(links), Err)
}

/// How links are written.
pub const HELP: &str = "Separated by spaces: vlan=vlan10:enp1s0, \
                        bond=bond0:enp1s0,enp2s0:mode=active-backup, \
                        bridge=br0:enp1s0. The interfaces they are made of \
                        get no address of their own.";

/// `links` as they are typed.
#[must_use]
pub fn text(links: &[Link]) -> String {
    links
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// What is wrong with `links` together: two of one name, or an interface in
/// two bonds or bridges.
#[must_use]
pub fn problem(links: &[Link]) -> Option<String> {
    let mut names: Vec<&str> = Vec::new();
    let mut taken: Vec<&str> = Vec::new();
    for link in links {
        if names.contains(&link.name.as_str()) {
            return Some(format!("there are two links named {}", link.name));
        }
        names.push(&link.name);
        if matches!(link.kind, Kind::Vlan { .. }) {
            continue;
        }
        for port in link.ports() {
            if taken.contains(&port.as_str()) {
                return Some(format!(
                    "{port} can only be in one bond or bridge"
                ));
            }
            taken.push(port);
        }
    }
    None
}

/// The systemd-networkd files of `links`: name and text. Links nothing else
/// is made of ask for an address (DHCP), but `fixed`, which has its own
/// file. An interface which only carries links gets no address.
#[must_use]
pub fn networkd_files(
    links: &[Link],
    fixed: Option<&str>
) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for link in links {
        let kind = match &link.kind {
            Kind::Vlan { id, .. } => format!("vlan\n\n[VLAN]\nId={id}\n"),
            Kind::Bond { mode, .. } => {
                format!("bond\n\n[Bond]\nMode={mode}\nMIIMonitorSec=100ms\n")
            }
            Kind::Bridge { .. } => "bridge\n".to_string()
        };
        files.push((
            format!("05-{}.netdev", link.name),
            format!("[NetDev]\nName={}\nKind={kind}", link.name)
        ));
    }
    // One .network file an interface: networkd uses the first that matches.
    let mut interfaces: Vec<&str> = Vec::new();
    for link in links {
        for name in link.ports().iter().chain([&link.name]) {
            if !interfaces.contains(&name.as_str()) {
                interfaces.push(name);
            }
        }
    }
    for interface in interfaces {
        let network = links_of(links, interface);
        let used = !network.is_empty();
        if fixed == Some(interface) {
            // Its own file has the address, and what is written here goes
            // in beside it.
            if used {
                files.push((
                    format!("10-static.network.d/{interface}.conf"),
                    format!("[Network]\n{network}")
                ));
            }
            continue;
        }
        let text = if used {
            [
                "[Match]",
                &format!("Name={interface}\n"),
                "[Network]",
                &format!("{network}LinkLocalAddressing=no\n")
            ]
            .join("\n")
        } else {
            format!("[Match]\nName={interface}\n\n[Network]\nDHCP=yes\n")
        };
        files.push((format!("05-{interface}.network"), text));
    }
    files
}

/// The lines tying `interface` to the links made of it.
fn links_of(links: &[Link], interface: &str) -> String {
    let mut keys = String::new();
    for link in links {
        if link.ports().iter().any(|p| p == interface) {
            let key = match link.kind {
                Kind::Vlan { .. } => "VLAN",
                Kind::Bond { .. } => "Bond",
                Kind::Bridge { .. } => "Bridge"
            };
            let _ = writeln!(keys, "{key}={}", link.name);
        }
    }
    keys
}

/// The end of a `NetworkManager` profile without an address.
const NO_ADDRESS: &str =
    "\n[ipv4]\nmethod=disabled\n\n[ipv6]\nmethod=disabled\n";

/// The `NetworkManager` profiles of `links`: file name and text. An
/// interface which only carries links gets no address.
#[must_use]
pub fn networkmanager_files(links: &[Link]) -> Vec<(String, String)> {
    // A bond or bridge another link takes as its port.
    let owner = |name: &str| {
        links.iter().find_map(|l| {
            let kind = match l.kind {
                Kind::Vlan { .. } => return None,
                Kind::Bond { .. } => "bond",
                Kind::Bridge { .. } => "bridge"
            };
            l.ports()
                .iter()
                .any(|p| p == name)
                .then(|| format!("controller={}\nport-type={kind}\n", l.name))
        })
    };
    // One that only carries VLANs gets no address: without this, one is
    // asked for on the network without a VLAN as well.
    let carries_vlan = |name: &str| {
        links.iter().any(
            |l| matches!(&l.kind, Kind::Vlan { parent, .. } if parent == name)
        )
    };
    let addresses = |name: &str, port: bool| {
        if port {
            ""
        } else if carries_vlan(name) {
            NO_ADDRESS
        } else {
            "\n[ipv4]\nmethod=auto\n\n[ipv6]\nmethod=auto\n"
        }
    };
    let mut files = Vec::new();
    for link in links {
        let name = &link.name;
        let port = owner(name);
        let (kind, settings) = match &link.kind {
            Kind::Vlan { id, parent } => {
                ("vlan", format!("[vlan]\nid={id}\nparent={parent}\n"))
            }
            Kind::Bond { mode, .. } => {
                ("bond", format!("[bond]\nmode={mode}\nmiimon=100\n"))
            }
            Kind::Bridge { .. } => ("bridge", "[bridge]\n".to_string())
        };
        files.push((
            format!("{name}.nmconnection"),
            [
                "[connection]",
                &format!("id={name}"),
                &format!("type={kind}"),
                &format!("interface-name={name}"),
                "autoconnect-ports=1",
                port.as_deref().unwrap_or_default(),
                &format!("{settings}{}", addresses(name, port.is_some()))
            ]
            .join("\n")
        ));
        if let Kind::Vlan { parent, .. } = &link.kind {
            let file = format!("{parent}.nmconnection");
            // A link or a port of one has a profile already, and so has the
            // parent of an earlier VLAN.
            if !links.iter().any(|l| l.name == *parent)
                && owner(parent).is_none()
                && !files.iter().any(|(name, _)| *name == file)
            {
                files.push((
                    file,
                    [
                        "[connection]",
                        &format!("id={parent}"),
                        "type=ethernet",
                        &format!("interface-name={parent}"),
                        NO_ADDRESS
                    ]
                    .join("\n")
                ));
            }
            continue;
        }
        for interface in link.ports() {
            // A link that is a port says so itself.
            if links.iter().any(|l| l.name == *interface) {
                continue;
            }
            files.push((
                format!("{name}-{interface}.nmconnection"),
                [
                    "[connection]",
                    &format!("id={name}-{interface}"),
                    "type=ethernet",
                    &format!("interface-name={interface}"),
                    owner(interface).as_deref().unwrap_or_default()
                ]
                .join("\n")
            ));
        }
    }
    files
}

/// What is wrong with `proxy` as the address of an HTTP proxy.
#[must_use]
pub fn proxy_problem(proxy: &str) -> Option<String> {
    let host = proxy
        .strip_prefix("http://")
        .or_else(|| proxy.strip_prefix("https://"));
    if host.is_some_and(|h| h.contains('@')) {
        return Some(
            "the proxy's address must not hold a password: every user of the \
             system can read it"
                .to_string()
        );
    }
    let ok = host.is_some_and(|h| {
        !h.trim_end_matches('/').is_empty()
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_:[]/".contains(c))
    });
    (!ok).then(|| {
        format!(
            "'{proxy}' is not a proxy's address: write \
             http://proxy.example.org:3128"
        )
    })
}

/// The hosts a proxy is not asked for: this machine.
const NOT_THROUGH_PROXY: &str = "localhost,127.0.0.1,::1";

/// The arguments that have curl go through `proxy`, when there is one.
#[must_use]
pub fn curl_proxy_args(proxy: Option<&str>) -> Vec<&str> {
    proxy.map_or_else(Vec::new, |proxy| {
        vec!["--proxy", proxy, "--noproxy", NOT_THROUGH_PROXY]
    })
}

/// The environment variables programs read a proxy from, with their values.
#[must_use]
pub fn proxy_environment(proxy: &str) -> Vec<(&'static str, String)> {
    let local = NOT_THROUGH_PROXY;
    vec![
        ("http_proxy", proxy.to_string()),
        ("https_proxy", proxy.to_string()),
        ("HTTPS_PROXY", proxy.to_string()),
        ("no_proxy", local.to_string()),
        ("NO_PROXY", local.to_string()),
    ]
}

/// The proxy as `/etc/environment` has it, for logins.
#[must_use]
pub fn proxy_login_file(proxy: &str) -> String {
    let mut text = String::new();
    for (name, value) in proxy_environment(proxy) {
        let _ = writeln!(text, "{name}={value}");
    }
    text
}

/// The proxy as a drop-in of systemd's `system.conf` has it, for services.
#[must_use]
pub fn proxy_service_file(proxy: &str) -> String {
    let mut text = "[Manager]\n".to_string();
    for (name, value) in proxy_environment(proxy) {
        let _ = writeln!(text, "DefaultEnvironment=\"{name}={value}\"");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file named `name`.
    fn file<'a>(files: &'a [(String, String)], name: &str) -> &'a str {
        files
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(|| panic!("{name} in {files:?}"), |(_, t)| t.as_str())
    }

    #[test]
    fn links_are_read_as_dracut_writes_them() {
        for text in [
            "vlan=vlan10:enp1s0",
            "vlan=enp1s0.10:enp1s0",
            "bond=bond0:enp1s0,enp2s0:mode=802.3ad",
            "bridge=br0:enp1s0,enp2s0"
        ] {
            let link = Link::try_from(text.to_string()).expect(text);
            assert_eq!(link.to_string(), text);
        }
        let bond = Link::try_from("bond=b:e1,e2".to_string()).expect("bond");
        assert_eq!(bond.to_string(), "bond=b:e1,e2:mode=active-backup");
        let vlan = Link::try_from("vlan=vlan0005:e1".to_string());
        assert_eq!(
            vlan.map(|l| l.kind),
            Ok(Kind::Vlan {
                id: 5,
                parent: "e1".to_string()
            })
        );
        for wrong in [
            "",
            "br0",
            "vlan=vlan0:e1",
            "vlan=vlan4095:e1",
            "vlan=lan:e1",
            "vlan=vlan1:e1,e2",
            "bond=b:e1:mode=fast",
            "bond=b:e1:miimon=1",
            "bridge=br0:",
            "bridge=br0:br0",
            "bridge=a/b:e1",
            "team=t:e1"
        ] {
            assert!(Link::try_from(wrong.to_string()).is_err(), "{wrong}");
        }
        assert!(parse("bridge=br0:e1 bond=b:e1,e2").is_err());
        assert!(parse("bridge=br0:e1 bridge=br0:e2").is_err());
        assert_eq!(
            parse("vlan=vlan1:e1 vlan=vlan2:e1").map(|l| l.len()),
            Ok(2)
        );
    }

    #[test]
    fn networkd_gives_the_outermost_link_the_address() {
        // A bridge on a VLAN on a bond.
        let links = parse(
            "bond=bond0:e1,e2:mode=802.3ad vlan=vlan10:bond0 bridge=br0:vlan10"
        )
        .expect("links");
        let files = networkd_files(&links, None);
        assert_eq!(
            file(&files, "05-bond0.netdev"),
            [
                "[NetDev]",
                "Name=bond0",
                "Kind=bond\n",
                "[Bond]",
                "Mode=802.3ad",
                "MIIMonitorSec=100ms\n"
            ]
            .join("\n")
        );
        assert_eq!(
            file(&files, "05-vlan10.netdev"),
            "[NetDev]\nName=vlan10\nKind=vlan\n\n[VLAN]\nId=10\n"
        );
        assert!(file(&files, "05-e2.network").contains("\nBond=bond0\n"));
        assert!(file(&files, "05-bond0.network").contains("\nVLAN=vlan10\n"));
        assert!(!file(&files, "05-vlan10.network").contains("DHCP"));
        assert_eq!(
            file(&files, "05-br0.network"),
            "[Match]\nName=br0\n\n[Network]\nDHCP=yes\n"
        );
        // A fixed address has its own file.
        let files = networkd_files(&links, Some("br0"));
        assert!(!files.iter().any(|(n, _)| n == "05-br0.network"));
        let files = networkd_files(&links, Some("bond0"));
        assert_eq!(
            file(&files, "10-static.network.d/bond0.conf"),
            "[Network]\nVLAN=vlan10\n"
        );
    }

    #[test]
    fn networkmanager_gets_a_profile_a_link_and_port() {
        let links =
            parse("bond=bond0:e1,e2 vlan=vlan10:bond0 bridge=br0:vlan10,e3")
                .expect("links");
        let files = networkmanager_files(&links);
        assert_eq!(files.len(), 6);
        assert!(
            file(&files, "bond0.nmconnection")
                .contains("[bond]\nmode=active-backup\nmiimon=100\n")
        );
        assert!(
            file(&files, "bond0-e1.nmconnection")
                .ends_with("controller=bond0\nport-type=bond\n")
        );
        let vlan = file(&files, "vlan10.nmconnection");
        assert!(
            vlan.contains("controller=br0\nport-type=bridge\n"),
            "{vlan}"
        );
        assert!(vlan.contains("[vlan]\nid=10\nparent=bond0\n"), "{vlan}");
        assert!(!vlan.contains("[ipv4]"), "{vlan}");
        assert!(file(&files, "br0.nmconnection").contains("method=auto"));
        assert!(file(&files, "br0-e3.nmconnection").contains("e3\n"));
        assert!(!file(&files, "bond0.nmconnection").contains("method=auto"));
    }

    #[test]
    fn networkmanager_gives_the_parent_of_vlans_no_address() {
        let links =
            parse("vlan=vlan10:e1 vlan=vlan20:e1 vlan=vlan30:e2 bridge=b:e2")
                .expect("links");
        let files = networkmanager_files(&links);
        assert_eq!(files.len(), 6, "{files:?}");
        assert_eq!(
            file(&files, "e1.nmconnection"),
            [
                "[connection]",
                "id=e1",
                "type=ethernet",
                "interface-name=e1\n",
                "[ipv4]",
                "method=disabled\n",
                "[ipv6]",
                "method=disabled\n"
            ]
            .join("\n")
        );
        assert!(
            file(&files, "vlan10.nmconnection").contains("method=auto"),
            "{files:?}"
        );
        // It is a port of the bridge, which its own profile says.
        assert!(file(&files, "b-e2.nmconnection").contains("controller=b"));
    }

    #[test]
    fn curl_goes_through_the_proxy() {
        assert_eq!(curl_proxy_args(None), Vec::<&str>::new());
        assert_eq!(
            curl_proxy_args(Some("http://p:1")),
            [
                "--proxy",
                "http://p:1",
                "--noproxy",
                "localhost,127.0.0.1,::1"
            ]
        );
    }

    #[test]
    fn a_proxy_is_an_address_without_a_password() {
        assert_eq!(proxy_problem("http://proxy.lan:3128"), None);
        assert_eq!(proxy_problem("http://[fd00::1]:3128/"), None);
        for wrong in [
            "proxy.lan:3128",
            "http://",
            "http://a:b@proxy",
            "http://a b"
        ] {
            assert!(proxy_problem(wrong).is_some(), "{wrong}");
        }
        let login = proxy_login_file("http://p:1");
        assert!(login.starts_with("http_proxy=http://p:1\n"), "{login}");
        let service = proxy_service_file("http://p:1");
        assert!(
            service
                .contains("\nDefaultEnvironment=\"https_proxy=http://p:1\"\n"),
            "{service}"
        );
    }
}
