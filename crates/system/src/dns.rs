//! `system({ dns = ... })`: the DNS servers systemd-resolved asks.
//!
//! A public resolver is asked over TLS only, for every name, and its answers
//! are checked with DNSSEC, so neither the network nor anybody on the way
//! reads or changes them. A connection's own servers (a VPN's) still answer
//! for the names it claims. Servers of one's own are asked over TLS when
//! each has the name its certificate carries (`ADDRESS#NAME`).

use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The drop-in the choice is written to, after systemd's and a
/// distribution's defaults.
pub const DNS_FILE: &str = "/etc/systemd/resolved.conf.d/60-zoi-dns.conf";

/// The value of `dns` as it is written, checked only by [`Dns::try_from`],
/// so a typo is an error about this setting rather than the whole file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum DnsSetting {
    /// A choice by its name (`"quad9"`).
    Name(String),
    /// Servers (`{ "192.168.1.1", "194.242.2.2#dns.mullvad.net" }`).
    Servers(Vec<String>)
}

/// Who answers DNS queries.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "DnsSetting", into = "DnsSetting")]
pub enum Dns {
    /// Quad9, which also refuses names known to be malicious.
    Quad9,
    /// Cloudflare.
    Cloudflare,
    /// The servers the network names (its DHCP server's, usually).
    #[default]
    Network,
    /// These servers, each `ADDRESS[:PORT][#NAME]`.
    Custom(Vec<String>)
}

impl From<Dns> for DnsSetting {
    fn from(dns: Dns) -> Self {
        match dns {
            Dns::Custom(servers) => Self::Servers(servers),
            other => Self::Name(other.name().to_string())
        }
    }
}

impl TryFrom<DnsSetting> for Dns {
    type Error = anyhow::Error;

    fn try_from(setting: DnsSetting) -> Result<Self> {
        match setting {
            DnsSetting::Name(name) => {
                match Self::NAMED.into_iter().find(|d| d.name() == name) {
                    Some(dns) => Ok(dns),
                    None => bail!(
                        "Unknown dns '{name}': expected \"quad9\", \
                         \"cloudflare\", \"network\" or a list of servers"
                    )
                }
            }
            DnsSetting::Servers(servers) => {
                if servers.is_empty() {
                    bail!("dns names no servers");
                }
                if let Some(bad) = servers.iter().find(|s| !valid_server(s)) {
                    bail!(
                        "'{bad}' is not a dns server: expected an IP address, \
                         with #NAME after it to ask it over TLS \
                         (194.242.2.2#dns.mullvad.net)"
                    );
                }
                Ok(Self::Custom(servers))
            }
        }
    }
}

/// Whether `server` is `ADDRESS[:PORT][#NAME]` (an IPv6 address with a port
/// is in brackets), as `resolved.conf` takes it.
#[must_use]
pub fn valid_server(server: &str) -> bool {
    let (address, name) = match server.split_once('#') {
        Some((address, name)) => (address, Some(name)),
        None => (server, None)
    };
    let name_ok = name.is_none_or(|n| {
        !n.is_empty()
            && n.len() <= 253
            && n.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
    });
    name_ok
        && (address.parse::<IpAddr>().is_ok()
            || address.parse::<SocketAddr>().is_ok())
}

impl Dns {
    /// The choices with a name, in the order they are offered.
    pub const NAMED: [Self; 3] = [Self::Quad9, Self::Cloudflare, Self::Network];

    /// Its name in `system.lua` (servers of one's own are a list there).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Quad9 => "quad9",
            Self::Cloudflare => "cloudflare",
            Self::Network => "network",
            Self::Custom(_) => "custom"
        }
    }

    /// Its name for people.
    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::Quad9 => "Quad9",
            Self::Cloudflare => "Cloudflare",
            Self::Network => "The network's own",
            Self::Custom(_) => "Your own servers"
        }
    }

    /// What it means, in a sentence.
    #[must_use]
    pub const fn description(&self) -> &'static str {
        match self {
            Self::Quad9 => {
                "Encrypted (DNS over TLS), and blocks malicious sites."
            }
            Self::Cloudflare => "Encrypted (DNS over TLS), without filtering.",
            Self::Network => {
                "What the router or company names, usually not encrypted."
            }
            Self::Custom(_) => {
                "Addresses you give, encrypted when each has its name."
            }
        }
    }

    /// The servers, those asked over TLS with the name their certificate
    /// must carry.
    #[must_use]
    pub fn servers(&self) -> Vec<&str> {
        match self {
            Self::Quad9 => vec![
                "9.9.9.9#dns.quad9.net",
                "149.112.112.112#dns.quad9.net",
                "2620:fe::fe#dns.quad9.net",
                "2620:fe::9#dns.quad9.net",
            ],
            Self::Cloudflare => vec![
                "1.1.1.1#cloudflare-dns.com",
                "1.0.0.1#cloudflare-dns.com",
                "2606:4700:4700::1111#cloudflare-dns.com",
                "2606:4700:4700::1001#cloudflare-dns.com",
            ],
            Self::Network => Vec::new(),
            Self::Custom(servers) => {
                servers.iter().map(String::as_str).collect()
            }
        }
    }

    /// Whether it is only asked over TLS: every server has a name to check
    /// its certificate against.
    #[must_use]
    pub fn encrypted(&self) -> bool {
        let servers = self.servers();
        !servers.is_empty() && servers.iter().all(|s| s.contains('#'))
    }

    /// The `resolved.conf` settings for it, or `None` for the network's own
    /// servers, which systemd-resolved uses by itself.
    #[must_use]
    pub fn resolved_conf(&self) -> Option<String> {
        let servers = self.servers();
        if servers.is_empty() {
            return None;
        }
        let servers = servers.join(" ");
        let mut text = String::from("[Resolve]\n");
        let _ = writeln!(text, "DNS={servers}");
        // Never another company's servers when these do not answer.
        let _ = writeln!(text, "FallbackDNS={servers}");
        let tls = if self.encrypted() { "yes" } else { "no" };
        let _ = writeln!(text, "DNSOverTLS={tls}");
        // A router or Pi-hole may not pass DNSSEC on.
        let dnssec = match self {
            Self::Custom(_) => "allow-downgrade",
            _ => "yes"
        };
        let _ = writeln!(text, "DNSSEC={dnssec}");
        // Every name, rather than only those no connection claims.
        text.push_str("Domains=~.\n");
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::{Dns, DnsSetting, valid_server};

    #[test]
    fn public_resolvers_are_asked_over_tls_only() {
        for dns in [Dns::Quad9, Dns::Cloudflare] {
            let text = dns.resolved_conf().expect("settings");
            assert!(text.contains("\nDNSOverTLS=yes\nDNSSEC=yes\n"), "{text}");
            assert!(text.contains("\nDomains=~.\n"), "{text}");
            assert!(dns.servers().iter().all(|s| valid_server(s)));
        }
        assert_eq!(Dns::Network.resolved_conf(), None);
    }

    #[test]
    fn own_servers_are_encrypted_when_all_have_a_name() {
        let conf = |servers: &[&str]| {
            let servers = servers.iter().map(ToString::to_string).collect();
            Dns::try_from(DnsSetting::Servers(servers))
                .expect("servers")
                .resolved_conf()
                .expect("settings")
        };
        let named = conf(&["194.242.2.2#dns.mullvad.net"]);
        assert!(named.contains("\nDNSOverTLS=yes\n"), "{named}");
        // One without a name would never answer over TLS.
        let mixed = conf(&["194.242.2.2#dns.mullvad.net", "192.168.1.1"]);
        assert!(mixed.contains("\nDNSOverTLS=no\n"), "{mixed}");
        assert!(mixed.contains("\nDNSSEC=allow-downgrade\n"), "{mixed}");
    }

    #[test]
    fn a_setting_is_read_back_as_it_was_written() {
        let own = Dns::Custom(vec!["[2620:fe::fe]:853#dns.quad9.net".into()]);
        for dns in Dns::NAMED.into_iter().chain([own]) {
            let setting = DnsSetting::from(dns.clone());
            assert_eq!(Dns::try_from(setting).expect("setting"), dns);
        }
    }

    #[test]
    fn what_is_not_a_server_is_refused() {
        for bad in [
            "",
            "dns.quad9.net",
            "9.9.9.9#",
            "9.9.9.9 1.1.1.1",
            "9.9.9.9\nDNSSEC=no",
            "9.9.9.9#a b"
        ] {
            assert!(!valid_server(bad), "{bad:?}");
        }
        assert!(Dns::try_from(DnsSetting::Servers(Vec::new())).is_err());
        assert!(Dns::try_from(DnsSetting::Name("8.8.8.8".into())).is_err());
    }
}
