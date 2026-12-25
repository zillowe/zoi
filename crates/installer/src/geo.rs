//! The time zone a network address is in, asked from a service the
//! distribution names (`geoip_url`), as Calamares and Anaconda do.
//!
//! The service sees the machine's network address, so the installers ask it
//! only when the user says so.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::run::Runner;

/// A service's answer: `{"time_zone": "Europe/Berlin"}` (KDE's service, as
/// Calamares asks it), or the same as `timezone`.
#[derive(Debug, Deserialize)]
struct Answer {
    /// The time zone.
    #[serde(alias = "timezone")]
    time_zone: String
}

/// The time zone in the service's answer `json`, if it is one of `zones`.
///
/// # Errors
///
/// Returns an error if it is not such an answer or names another zone.
pub fn parse(json: &str, zones: &[String]) -> Result<String> {
    let answer: Answer =
        serde_json::from_str(json).context("reading the service's answer")?;
    if zones.contains(&answer.time_zone) {
        Ok(answer.time_zone)
    } else {
        Err(anyhow!("the service named no time zone known here"))
    }
}

/// Asks the service at `url` for this machine's time zone, one of `zones`.
///
/// # Errors
///
/// Returns an error if it does not answer within ten seconds, or with no
/// time zone.
pub fn time_zone(url: &str, zones: &[String]) -> Result<String> {
    time_zone_through(url, zones, None)
}

/// [`time_zone`], through the HTTP proxy `proxy` when there is one.
///
/// # Errors
///
/// Returns an error if it does not answer within ten seconds, or with no
/// time zone.
pub fn time_zone_through(
    url: &str,
    zones: &[String],
    proxy: Option<&str>
) -> Result<String> {
    let mut args = vec![
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--max-time",
        "10",
        "--max-filesize",
        "65536",
    ];
    args.extend(crate::netlink::curl_proxy_args(proxy));
    args.extend(["--", url]);
    let json = Runner::query("curl", &args)
        .context("asking the network for the time zone")?;
    parse(&json, zones)
}

/// The host in `url`, to name who is asked.
#[must_use]
pub fn host(url: &str) -> &str {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?'])
        .next()
        .unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_time_zone_is_taken() {
        let zones = ["Europe/Berlin".to_string(), "UTC".to_string()];
        for json in [
            r#"{"time_zone": "Europe/Berlin"}"#,
            r#"{"timezone": "Europe/Berlin", "country": "DE"}"#
        ] {
            assert_eq!(parse(json, &zones).expect("a zone"), "Europe/Berlin");
        }
        assert!(parse(r#"{"time_zone": "Mars/Olympus"}"#, &zones).is_err());
        assert!(parse("<html>", &zones).is_err());
    }

    #[test]
    fn the_host_is_named() {
        assert_eq!(host("https://geoip.kde.org/v1/calamares"), "geoip.kde.org");
    }
}
