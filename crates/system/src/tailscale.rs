//! A server that is reached through Tailscale, and over SSH only through it:
//! `tailscale({ ssh_only = true })` in `system.lua`.
//!
//! `zoi-tailscale.service` runs [`run`] at every start:
//!
//! 1. It joins the network ([`join`]), with the key the installer left in
//!    [`AUTH_KEY`], which is deleted once used, or with a link shown on the
//!    console.
//! 2. It waits until somebody has logged in over SSH through Tailscale. Until
//!    then SSH stays open for every network and a message says so, so nobody
//!    locks themselves out.
//! 3. It closes SSH in every zone of firewalld but Tailscale's own ([`close`]),
//!    and records what it closed in [`RECORD`].
//!
//! SSH is never opened again by itself: `zoi system tailscale open` does that,
//! and so does applying a `system.lua` without the setting ([`settle`]). The
//! computer's own console is not affected.
//!
//! A login counts when logind has a session of sshd that came from the address
//! of another computer of the network. One whose own access ends by itself
//! (its node key expires) is not closed: nobody could log in any more then.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Deserializer, Serialize};

use crate::config::{SystemConfig, TailscaleConfig};

/// Zoi's unit, which joins the network and closes SSH.
pub const SERVICE: &str = "zoi-tailscale.service";

/// Tailscale's own.
pub const DAEMON: &str = "tailscaled.service";

/// The firewall SSH is closed with.
const FIREWALL: &str = "firewalld.service";

/// Where the installer leaves the key to join with, inside the system: only
/// root can read it, and snapshots of `/` do not have it.
pub const AUTH_KEY: &str = "/var/cache/zoi-tailscale/auth-key";

/// The settings as [`run`] reads them, inside the system.
const SETTINGS: &str = "/etc/zoi/tailscale.json";

/// What was closed, inside the system.
const RECORD: &str = "/var/lib/zoi/tailscale.json";

/// The interface Tailscale makes.
const INTERFACE: &str = "tailscale0";

/// The zone of firewalld that interface is in.
const ZONE: &str = "tailscale";

/// The file of that zone, inside the system.
const ZONE_FILE: &str = "/etc/firewalld/zones/tailscale.xml";

/// Keeps `NetworkManager` from putting the interface in a zone of its choice.
const NETWORKMANAGER_FILE: &str =
    "/etc/NetworkManager/conf.d/50-zoi-tailscale.conf";

/// Shown above the login prompt of the console.
const ISSUE: &str = "/run/issue.d/50-zoi-tailscale.issue";

/// Shown to everybody who logs in.
const MOTD: &str = "/run/motd.d/50-zoi-tailscale";

/// How long [`run`] sleeps before it looks again.
const PAUSE: Duration = Duration::from_secs(5);

/// How long it waits before it tries to join again.
const RETRY: Duration = Duration::from_secs(30);

/// What is wrong with `url` as the address of a control server.
#[must_use]
pub fn login_server_problem(url: &str) -> Option<String> {
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    let valid = host.is_some_and(|host| {
        host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._~:/[]%".contains(c))
    });
    (!valid).then(|| {
        format!(
            "'{url}' is not the address of a control server, as \
             https://headscale.example.org is"
        )
    })
}

/// The files `settings` needs in the system under `root`, with their text.
///
/// # Errors
///
/// Returns an error if the settings of `config` cannot work together.
pub(crate) fn files(
    root: &Path,
    config: &SystemConfig,
    settings: &TailscaleConfig
) -> Result<Vec<(&'static str, String)>> {
    if let Some(problem) =
        settings.control_server().and_then(login_server_problem)
    {
        bail!("tailscale: {problem}");
    }
    let text = serde_json::to_string_pretty(settings)?;
    let mut files = vec![(SETTINGS, format!("{text}\n"))];
    if !settings.ssh_only {
        return Ok(files);
    }
    let ufw = ["ufw", "ufw.service"]
        .iter()
        .any(|name| config.services.get(*name).is_some_and(|s| s.enable));
    if ufw {
        bail!(
            "tailscale({{ ssh_only = true }}) closes SSH with firewalld, \
             which cannot run beside ufw: remove ufw.service from services"
        );
    }
    let path = |file: &str| root.join(file.trim_start_matches('/'));
    // What else was opened in the zone is its administrator's.
    let zone = fs::read_to_string(path(ZONE_FILE)).unwrap_or_default();
    if !(zone.contains(&format!("name=\"{INTERFACE}\""))
        && zone.contains("<service name=\"ssh\"/>"))
    {
        files.push((ZONE_FILE, zone_file()));
    }
    if path("/usr/lib/systemd/system/NetworkManager.service").is_file() {
        files.push((
            NETWORKMANAGER_FILE,
            [
                "# Written by Zoi from system.lua.",
                "[device-zoi-tailscale]",
                &format!("match-device=interface-name:{INTERFACE}"),
                "managed=0",
                ""
            ]
            .join("\n")
        ));
    }
    Ok(files)
}

/// The zone of Tailscale's interface, where SSH stays open.
fn zone_file() -> String {
    [
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
        "<zone>",
        "  <short>Tailscale</short>",
        "  <description>Computers in the same Tailscale network. Made by Zoi \
         from system.lua.</description>",
        &format!("  <interface name=\"{INTERFACE}\"/>"),
        "  <service name=\"ssh\"/>",
        "</zone>",
        ""
    ]
    .join("\n")
}

/// Every file [`files`] may write for `settings`.
pub(crate) fn managed_files(
    settings: &TailscaleConfig
) -> &'static [&'static str] {
    if settings.ssh_only {
        &[SETTINGS, ZONE_FILE, NETWORKMANAGER_FILE]
    } else {
        &[SETTINGS]
    }
}

/// The services `settings` needs.
pub(crate) fn services(settings: &TailscaleConfig) -> Vec<&'static str> {
    let mut services = vec![DAEMON, SERVICE];
    if settings.ssh_only {
        services.push(FIREWALL);
    }
    services
}

/// How far closing SSH is.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// It closes after a login through Tailscale.
    #[default]
    Waiting,
    /// It is closed for other networks.
    Closed,
    /// It stays open, as `zoi system tailscale open` asked.
    Open
}

/// Something that let SSH in, in a zone of firewalld.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The zone.
    pub zone: String,
    /// Whether it also holds after a restart (firewalld keeps both apart).
    pub permanent: bool,
    /// What, as in the options of `firewall-cmd`: `service=ssh` or
    /// `port=2222/tcp`.
    pub allows: String
}

impl Rule {
    /// The arguments of `firewall-cmd` that `verb` (`add` or `remove`) it.
    fn args(&self, verb: &str) -> Vec<String> {
        let mut args = Vec::new();
        if self.permanent {
            args.push("--permanent".to_string());
        }
        args.push(format!("--zone={}", self.zone));
        args.push(format!("--{verb}-{}", self.allows));
        args
    }
}

/// What Zoi did about SSH.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// How far it is.
    pub mode: Mode,
    /// What it closed.
    pub closed: Vec<Rule>
}

/// The record of the system under `root`; the default when there is none.
///
/// # Errors
///
/// Returns an error if there is one that cannot be read.
pub fn read_record(root: &Path) -> Result<Record> {
    let path = root.join(RECORD.trim_start_matches('/'));
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Record::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display()))
    }
}

/// Writes `record` into the system under `root`.
fn write_record(root: &Path, record: &Record) -> Result<()> {
    zoi_core::atomic::write(
        &root.join(RECORD.trim_start_matches('/')),
        serde_json::to_string_pretty(record)?,
        0o600
    )
}

/// The programs the running system is asked and changed with.
pub trait Tools {
    /// What `program` prints with `args`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails, with what it said.
    fn ask(&self, program: &str, args: &[&str]) -> Result<String>;
}

/// The programs of the running system.
#[derive(Debug, Clone, Copy)]
pub struct Installed;

impl Tools for Installed {
    fn ask(&self, program: &str, args: &[&str]) -> Result<String> {
        let output = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("starting {program}"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(anyhow!("{program} failed: {}", said.trim()))
    }
}

/// `firewall-cmd` with `args`, for what is set after a restart with
/// `permanent`.
fn firewall(
    tools: &dyn Tools,
    permanent: bool,
    args: &[&str]
) -> Result<String> {
    let mut all = Vec::new();
    if permanent {
        all.push("--permanent");
    }
    all.extend_from_slice(args);
    tools.ask("firewall-cmd", &all)
}

/// The ports the SSH server listens on; 22 when it does not tell.
fn ssh_ports(tools: &dyn Tools) -> Vec<u16> {
    let ports: Vec<u16> = tools
        .ask("sshd", &["-T"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(' '))
        // Not every version writes the names in small letters.
        .filter(|(name, _)| name.eq_ignore_ascii_case("port"))
        .filter_map(|(_, port)| port.trim().parse::<u16>().ok())
        .collect();
    if ports.is_empty() { vec![22] } else { ports }
}

/// What lets SSH (on `ports`) in through another zone than Tailscale's.
fn open_rules(tools: &dyn Tools, ports: &[u16]) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for permanent in [false, true] {
        let zones = firewall(tools, permanent, &["--get-zones"])?;
        for zone in zones.split_whitespace().filter(|zone| *zone != ZONE) {
            let of = format!("--zone={zone}");
            let list = |what: &str| firewall(tools, permanent, &[&of, what]);
            let mut add = |allows: String| {
                rules.push(Rule {
                    zone: zone.to_string(),
                    permanent,
                    allows
                });
            };
            if list("--list-services")?
                .split_whitespace()
                .any(|service| service == "ssh")
            {
                add("service=ssh".to_string());
            }
            let listed = list("--list-ports")?;
            for port in ports {
                let port = format!("{port}/tcp");
                if listed.split_whitespace().any(|p| p == port) {
                    add(format!("port={port}"));
                }
            }
        }
    }
    Ok(rules)
}

/// Whether `listed` (`22/tcp`, `1025-65535/tcp`) has one of `ports` in a
/// range.
fn in_a_range(listed: &str, ports: &[u16]) -> bool {
    let Some((first, last)) = listed
        .strip_suffix("/tcp")
        .and_then(|range| range.split_once('-'))
    else {
        return false;
    };
    matches!((first.parse::<u16>(), last.parse::<u16>()), (Ok(first), Ok(last))
        if ports.iter().any(|port| (first..=last).contains(port)))
}

/// Why SSH may still be reached from other networks after [`close`], which
/// only takes away what is meant for SSH: for people.
fn still_open(tools: &dyn Tools, ports: &[u16]) -> Vec<String> {
    let ask = |args: &[&str]| firewall(tools, false, args).unwrap_or_default();
    let mut found = Vec::new();
    let active = ask(&["--get-active-zones"]);
    let zones = active
        .lines()
        .filter(|line| !line.starts_with([' ', '\t']))
        .filter_map(|line| line.split_whitespace().next())
        .filter(|zone| *zone != ZONE);
    for zone in zones {
        let of = format!("--zone={zone}");
        let target = firewall(tools, true, &[&of, "--get-target"]);
        if target.is_ok_and(|target| target.trim() == "ACCEPT") {
            found.push(format!("the zone {zone} lets everything in"));
        }
        for range in ask(&[&of, "--list-ports"])
            .split_whitespace()
            .filter(|listed| in_a_range(listed, ports))
        {
            found.push(format!("the zone {zone} has the ports {range} open"));
        }
        let rich = ask(&[&of, "--list-rich-rules"]);
        let about_ssh = |rule: &str| {
            rule.contains("accept")
                && (rule.contains("service name=\"ssh\"")
                    || ports
                        .iter()
                        .any(|p| rule.contains(&format!("port=\"{p}\""))))
        };
        if rich.lines().any(about_ssh) {
            found.push(format!("the zone {zone} has a rich rule for SSH"));
        }
    }
    found
}

/// Sees to it that Tailscale's interface is in its own zone, where SSH (on
/// `ports`) is open: that has to work before it is closed elsewhere.
fn prepare_zone(tools: &dyn Tools, ports: &[u16]) -> Result<()> {
    let known = || -> Result<bool> {
        Ok(firewall(tools, false, &["--get-zones"])?
            .split_whitespace()
            .any(|zone| zone == ZONE))
    };
    if !known()? {
        firewall(tools, false, &["--reload"])?;
        if !known()? {
            bail!("firewalld does not know the zone in {ZONE_FILE}");
        }
    }
    let of = format!("--zone={ZONE}");
    let interface = format!("--get-zone-of-interface={INTERFACE}");
    // It fails for an interface in no zone.
    let zone = firewall(tools, false, &[&interface]).unwrap_or_default();
    if zone.trim() != ZONE {
        let change = format!("--change-interface={INTERFACE}");
        firewall(tools, false, &[&of, &change])?;
    }
    for permanent in [false, true] {
        firewall(tools, permanent, &[&of, "--add-service=ssh"])?;
        for port in ports.iter().filter(|port| **port != 22) {
            let port = format!("--add-port={port}/tcp");
            firewall(tools, permanent, &[&of, &port])?;
        }
    }
    Ok(())
}

/// Closes SSH for every network but Tailscale's in the system under `root`.
/// What it closed is recorded first, so [`open`] also undoes a part.
fn close(tools: &dyn Tools, root: &Path, ports: &[u16]) -> Result<()> {
    let mut record = read_record(root)?;
    let rules = open_rules(tools, ports)?;
    for rule in &rules {
        if !record.closed.contains(rule) {
            record.closed.push(rule.clone());
        }
    }
    write_record(root, &record)?;
    for rule in &rules {
        let args = rule.args("remove");
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        tools.ask("firewall-cmd", &args)?;
    }
    record.mode = Mode::Closed;
    write_record(root, &record)
}

/// Opens SSH again where it was before [`close`], and leaves it open. When
/// nothing is known about that and it is closed, it opens in the zone the
/// firewall uses by default.
///
/// # Errors
///
/// Returns an error if firewalld does not run or refuses.
pub fn open(tools: &dyn Tools, root: &Path) -> Result<()> {
    let mut record = read_record(root).unwrap_or_default();
    let mut failed = Vec::new();
    for rule in &record.closed {
        let args = rule.args("add");
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(e) = tools.ask("firewall-cmd", &args) {
            // The zone may be gone.
            failed.push(format!("{}: {e:#}", rule.zone));
        }
    }
    let ports = ssh_ports(tools);
    let rules = open_rules(tools, &ports)?;
    for permanent in [false, true] {
        if rules.iter().any(|rule| rule.permanent == permanent) {
            continue;
        }
        let zone = firewall(tools, false, &["--get-default-zone"])?;
        let of = format!("--zone={}", zone.trim());
        firewall(tools, permanent, &[&of, "--add-service=ssh"])?;
        for port in ports.iter().filter(|port| **port != 22) {
            let port = format!("--add-port={port}/tcp");
            firewall(tools, permanent, &[&of, &port])?;
        }
    }
    if !failed.is_empty() {
        eprintln!(
            "SSH is open, but not in every zone it was: {}",
            failed.join("; ")
        );
    }
    record.mode = Mode::Open;
    record.closed.clear();
    write_record(root, &record)
}

/// Has SSH closed again after the next login through Tailscale, in the system
/// under `root`.
///
/// # Errors
///
/// Returns an error if `system.lua` does not ask for that, or the service
/// does not start.
pub fn close_after_login(tools: &dyn Tools, root: &Path) -> Result<()> {
    if !read_settings(root)?.is_some_and(|settings| settings.ssh_only) {
        bail!(
            "set tailscale({{ ssh_only = true }}) in system.lua and run `sudo \
             zoi system apply` first"
        );
    }
    let mut record = read_record(root)?;
    record.mode = Mode::Waiting;
    write_record(root, &record)?;
    tools
        .ask("systemctl", &["restart", "--no-block", SERVICE])
        .map(drop)
}

/// Opens SSH again when `config` no longer asks for it to be closed. Returns
/// what to tell. With `dry_run`, only that.
pub(crate) fn settle(
    root: &Path,
    config: &SystemConfig,
    dry_run: bool
) -> Option<String> {
    let record = root.join(RECORD.trim_start_matches('/'));
    let wanted = config.tailscale.as_ref().is_some_and(|t| t.ssh_only);
    if wanted || root != Path::new("/") || !record.exists() {
        return None;
    }
    // One that cannot be read may have closed something.
    let closed = read_record(root)
        .map_or(true, |r| r.mode == Mode::Closed || !r.closed.is_empty());
    let told = closed.then(|| {
        "SSH is open for every network again: tailscale({ ssh_only = true }) \
         is not in system.lua"
            .to_string()
    });
    if dry_run {
        return told;
    }
    if closed && let Err(e) = open(&Installed, root) {
        return Some(format!(
            "SSH is still closed for other networks than Tailscale's ({e:#}): \
             run `sudo zoi system tailscale open`"
        ));
    }
    let _ = fs::remove_file(record);
    told
}

/// The settings [`run`] follows, of the system under `root`.
fn read_settings(root: &Path) -> Result<Option<TailscaleConfig>> {
    match fs::read_to_string(root.join(SETTINGS.trim_start_matches('/'))) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text)
                .with_context(|| format!("reading {SETTINGS}"))?
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {SETTINGS}"))
    }
}

/// What `tailscale status --json` says, as far as it matters here.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Tailnet {
    /// `Running`, `NeedsLogin`, `Stopped`...
    backend_state: String,
    /// The link that lets this computer in.
    #[serde(rename = "AuthURL", deserialize_with = "cleaned")]
    auth_url: String,
    /// This computer.
    #[serde(rename = "Self")]
    own: Option<Node>,
    /// The others.
    peer: Option<BTreeMap<String, Node>>
}

/// A text of the control server, without what would change the terminal it is
/// shown on.
fn cleaned<'de, D: Deserializer<'de>>(
    deserializer: D
) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    Ok(zoi_core::screen::clean(&text))
}

/// A computer of the network.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Node {
    /// Its addresses in the network.
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<String>>,
    /// When it has to be let in again; unset is never.
    key_expiry: Option<String>
}

impl Tailnet {
    /// What the daemon says now.
    fn read(tools: &dyn Tools) -> Result<Self> {
        let text = tools.ask("tailscale", &["status", "--json"])?;
        serde_json::from_str(&text).context("reading the state of Tailscale")
    }

    /// This computer's address, the one of IPv4 first.
    fn address(&self) -> Option<&str> {
        self.own
            .as_ref()?
            .addresses
            .as_ref()?
            .first()
            .map(String::as_str)
    }

    /// Whether `address` is another computer of the network.
    fn has_peer(&self, address: &str) -> bool {
        self.peer
            .iter()
            .flat_map(BTreeMap::values)
            .flat_map(|node| node.addresses.iter().flatten())
            .any(|peer| peer == address)
    }
}

/// Where the open SSH logins come from, as logind knows them.
fn ssh_logins(tools: &dyn Tools) -> Result<Vec<String>> {
    let sessions = tools.ask("loginctl", &["list-sessions", "--no-legend"])?;
    let mut hosts = Vec::new();
    for id in sessions
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        // One that ended in the meantime.
        let Ok(session) = tools.ask("loginctl", &["show-session", id]) else {
            continue;
        };
        let field = |name: &str| {
            session.lines().find_map(|line| {
                line.split_once('=')
                    .filter(|(key, _)| *key == name)
                    .map(|(_, value)| value)
            })
        };
        if field("Service") == Some("sshd")
            // Root's is `user-early`.
            && field("Class").is_some_and(|class| class.starts_with("user"))
            && matches!(field("State"), Some("active" | "online"))
            && let Some(host) = field("RemoteHost")
        {
            hosts.push(host.to_string());
        }
    }
    Ok(hosts)
}

/// Why SSH cannot be closed yet, for people; `None` when it can.
fn reason_to_wait(
    tailnet: &Tailnet,
    logins: &[String],
    login_server: Option<&str>
) -> Option<String> {
    if tailnet
        .own
        .as_ref()
        .is_some_and(|own| own.key_expiry.is_some())
    {
        let place = if login_server.is_some() {
            "on your control server"
        } else {
            "at https://login.tailscale.com/admin/machines"
        };
        return Some(format!(
            "SSH is still open for every network: this computer's access to \
             Tailscale expires by itself, and nobody could log in then. Turn \
             off \"key expiry\" for it {place}."
        ));
    }
    if logins.iter().any(|host| tailnet.has_peer(host)) {
        return None;
    }
    Some(format!(
        "SSH is still open for every network. Log in once through Tailscale \
         (ssh USER@{}) and stay for some seconds: then it closes for the \
         others.",
        tailnet.address().unwrap_or("ADDRESS")
    ))
}

/// What is told on the console and at logins until SSH is closed.
#[derive(Debug, Default)]
struct Notice {
    /// What is shown now.
    shown: Option<String>
}

impl Notice {
    /// Shows `text`, and `link` on the console only: whoever opens it decides
    /// whose network this computer joins.
    fn show(&mut self, text: &str, link: Option<&str>) {
        let mut issue = format!("{text}\n");
        if let Some(link) = link {
            let _ = writeln!(issue, "  {link}");
        }
        if self.shown.as_ref() == Some(&issue) {
            return;
        }
        println!("{text}");
        let mut motd = format!("{text}\n");
        if link.is_some() {
            motd.push_str(
                "The link is on the computer's console, and in `sudo zoi \
                 system tailscale status`.\n"
            );
        }
        // agetty reads a backslash as the start of a code.
        let escaped = issue.replace('\\', "\\\\") + "\n";
        for (path, text, mode) in [(ISSUE, escaped, 0o600), (MOTD, motd, 0o644)]
        {
            if let Err(e) = zoi_core::atomic::replace_until_restart(
                Path::new(path),
                text,
                mode
            ) {
                eprintln!("{e:#}");
            }
        }
        self.shown = Some(issue);
        Self::refresh_console();
    }

    /// Takes it away.
    fn clear(&mut self) {
        for path in [ISSUE, MOTD] {
            let _ = fs::remove_file(path);
        }
        self.shown = None;
        Self::refresh_console();
    }

    /// Has the login prompts of the console read it again.
    fn refresh_console() {
        let _ = Installed.ask("agetty", &["--reload"]);
    }
}

/// Whether the control server will never take the key, by what `tailscale up`
/// said about it: another try is of no use then.
fn is_key_refused(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    ["invalid key", "not valid", "expired", "already used"]
        .iter()
        .any(|text| said.contains(text))
}

/// The arguments of `tailscale up` for `settings`.
fn up_args(settings: &TailscaleConfig, with_key: bool) -> Vec<String> {
    let mut args = vec!["up".to_string()];
    if let Some(server) = settings.control_server() {
        args.push(format!("--login-server={server}"));
    }
    if with_key {
        // Its name only: arguments are seen by everybody.
        args.push(format!("--auth-key=file:{AUTH_KEY}"));
        args.push("--timeout=60s".to_string());
    }
    args
}

/// What is told when Tailscale gave no link to join with. What it said could
/// have the link in it, so it is not shown.
fn no_link(settings: &TailscaleConfig) -> String {
    format!(
        "Tailscale could not ask to join the network. It is tried again; \
         `sudo tailscale {}` shows why it fails.",
        up_args(settings, false).join(" ")
    )
}

/// Deletes the key.
fn forget_key() {
    match fs::remove_file(AUTH_KEY) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            eprintln!("the auth key in {AUTH_KEY} was not deleted: {e}");
        }
        _ => {}
    }
}

/// Ends a `tailscale up` that still waits for its link to be opened.
fn end(asking: &mut Option<Child>) {
    if let Some(mut child) = asking.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Whether the `tailscale up` that was `asking` for a link failed since the
/// last look. One that ended is taken out.
fn has_failed(asking: &mut Option<Child>) -> bool {
    let ended = match asking.as_mut().map(Child::try_wait) {
        None | Some(Ok(None)) => return false,
        Some(ended) => ended
    };
    *asking = None;
    !matches!(ended, Ok(Some(status)) if status.success())
}

/// Waits until this computer is in the network, and does what is needed for
/// it: joins with the key, or shows the link. Stops when the settings are
/// gone.
fn join(notice: &mut Notice) -> Result<()> {
    let mut asking: Option<Child> = None;
    let mut next = Instant::now();
    while let Some(settings) = read_settings(Path::new("/"))? {
        // The daemon may still be starting.
        let tailnet = Tailnet::read(&Installed).unwrap_or_default();
        match tailnet.backend_state.as_str() {
            "Running" => {
                end(&mut asking);
                forget_key();
                return Ok(());
            }
            "NeedsMachineAuth" => notice.show(
                "This computer waits to be approved in the Tailscale network.",
                None
            ),
            "Stopped" => notice.show(
                "Tailscale is turned off on this computer: `sudo tailscale \
                 up` turns it on.",
                None
            ),
            "NeedsLogin" => {
                let key = Path::new(AUTH_KEY).exists();
                let failed = has_failed(&mut asking);
                if !tailnet.auth_url.is_empty() && !key {
                    notice.show(
                        "Open this link to let this computer into your \
                         Tailscale network:",
                        Some(&tailnet.auth_url)
                    );
                } else if failed {
                    notice.show(&no_link(&settings), None);
                }
                if asking.is_none() && Instant::now() >= next {
                    next = Instant::now() + RETRY;
                    asking = start_joining(&settings, key)?;
                }
            }
            _ => {}
        }
        std::thread::sleep(PAUSE);
    }
    end(&mut asking);
    Ok(())
}

/// One try to join with `settings`: with the key, waiting for the answer, or
/// asking for a link, with a process that waits until it is opened.
fn start_joining(
    settings: &TailscaleConfig,
    with_key: bool
) -> Result<Option<Child>> {
    let args = up_args(settings, with_key);
    if !with_key {
        return Command::new("tailscale")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // Without the link: it goes to the journal.
            .stderr(Stdio::null())
            .spawn()
            .map(Some)
            .context("starting tailscale");
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(e) = Installed.ask("tailscale", &args) {
        if is_key_refused(&format!("{e:#}")) {
            println!("The auth key was refused. A link is shown instead.");
            forget_key();
        } else {
            println!(
                "Joining the network did not work yet; it is tried again."
            );
        }
    }
    Ok(None)
}

/// Joins the network and closes SSH after the first login through it, as
/// `zoi-tailscale.service` does: see the module's documentation. Returns once
/// there is nothing left to do.
///
/// # Errors
///
/// Returns an error if the settings or the record cannot be read.
pub fn run() -> Result<()> {
    let root = Path::new("/");
    let mut notice = Notice::default();
    let result = join(&mut notice).and_then(|()| wait_for_login(&mut notice));
    if result.is_ok() || read_record(root)?.mode != Mode::Waiting {
        notice.clear();
    }
    result
}

/// Waits for a login through Tailscale and closes SSH then.
fn wait_for_login(notice: &mut Notice) -> Result<()> {
    let root = Path::new("/");
    let mut told = String::new();
    // The login that counts should already go through the zone.
    let mut prepared = false;
    loop {
        // Both may change in the meantime.
        let Some(settings) = read_settings(root)?.filter(|s| s.ssh_only) else {
            return Ok(());
        };
        if read_record(root)?.mode != Mode::Waiting {
            return Ok(());
        }
        let tried = if prepared {
            Ok(())
        } else {
            prepare_zone(&Installed, &ssh_ports(&Installed))
        };
        prepared = tried.is_ok();
        match tried
            .and_then(|()| close_when_possible(&Installed, root, &settings))
        {
            Ok(None) => {
                println!("SSH only answers through Tailscale now.");
                for reason in still_open(&Installed, &ssh_ports(&Installed)) {
                    println!("Other networks may still reach it: {reason}.");
                }
                return Ok(());
            }
            Ok(Some(reason)) => notice.show(&reason, None),
            Err(e) => {
                let error = format!("{e:#}");
                if error != told {
                    eprintln!("SSH stays open for now: {error}");
                    told = error;
                }
            }
        }
        std::thread::sleep(PAUSE);
    }
}

/// Closes SSH in the system under `root` when somebody is logged in through
/// Tailscale; else returns why not.
fn close_when_possible(
    tools: &dyn Tools,
    root: &Path,
    settings: &TailscaleConfig
) -> Result<Option<String>> {
    let tailnet = Tailnet::read(tools)?;
    if tailnet.backend_state != "Running" {
        bail!("Tailscale is not connected");
    }
    let logins = ssh_logins(tools)?;
    let reason = reason_to_wait(&tailnet, &logins, settings.control_server());
    if reason.is_none() {
        let ports = ssh_ports(tools);
        prepare_zone(tools, &ports)?;
        close(tools, root, &ports)?;
    }
    Ok(reason)
}

/// What `zoi system tailscale status` shows, a line each.
///
/// # Errors
///
/// Returns an error if the settings or the record cannot be read.
pub fn status(tools: &dyn Tools, root: &Path) -> Result<Vec<String>> {
    let settings = read_settings(root)?;
    let record = read_record(root)?;
    let mut lines = Vec::new();
    match Tailnet::read(tools) {
        Err(e) => lines.push(format!("Tailscale: not known ({e:#})")),
        Ok(tailnet) => {
            lines.push(match tailnet.backend_state.as_str() {
                "Running" => format!(
                    "Tailscale: connected, {}",
                    tailnet.address().unwrap_or("without an address")
                ),
                "NeedsLogin" if !tailnet.auth_url.is_empty() => format!(
                    "Tailscale: open this link to join: {}",
                    tailnet.auth_url
                ),
                state => format!("Tailscale: not connected ({state})")
            });
            if let Some(expiry) = tailnet.own.and_then(|own| own.key_expiry) {
                lines.push(format!(
                    "Access: expires on {expiry}, unless \"key expiry\" is \
                     turned off for this computer"
                ));
            }
        }
    }
    let ssh_only = settings.is_some_and(|settings| settings.ssh_only);
    lines.push(match (ssh_only, record.mode) {
        (false, _) => "SSH: not limited to Tailscale".to_string(),
        (true, Mode::Waiting) => "SSH: open for every network until somebody \
                                  has logged in through Tailscale"
            .to_string(),
        (true, Mode::Closed) => "SSH: only through Tailscale".to_string(),
        (true, Mode::Open) => "SSH: open for every network, as `zoi system \
                               tailscale open` asked"
            .to_string()
    });
    if ssh_only && record.mode == Mode::Closed {
        let ports = ssh_ports(tools);
        // Opened by somebody after it was closed.
        for rule in open_rules(tools, &ports).unwrap_or_default() {
            lines.push(format!(
                "Warning: SSH is open in the zone {} again ({})",
                rule.zone, rule.allows
            ));
        }
        for reason in still_open(tools, &ports) {
            lines.push(format!(
                "Warning: other networks may still reach SSH: {reason}"
            ));
        }
    }
    Ok(lines)
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    use super::*;

    /// A computer with firewalld, sshd, logind and Tailscale.
    #[derive(Default)]
    struct Fake {
        /// What is open: `[permanent ]<zone> <service or port>`.
        open: RefCell<BTreeSet<String>>,
        /// The answer of `tailscale status --json`.
        tailnet: String,
        /// Where the only SSH login comes from.
        login: Option<String>,
        /// The port of sshd.
        port: u16
    }

    impl Fake {
        /// Whether `what` is open.
        fn has(&self, what: &str) -> bool {
            self.open.borrow().contains(what)
        }

        /// `firewall-cmd` with `args`.
        fn firewall(&self, args: &[&str]) -> Result<String> {
            let permanent = args.contains(&"--permanent");
            let scope = if permanent { "permanent " } else { "" };
            let zone = args
                .iter()
                .find_map(|arg| arg.strip_prefix("--zone="))
                .unwrap_or_default();
            let last = args.last().copied().unwrap_or_default();
            let listed = |service: bool| {
                let start = format!("{scope}{zone} ");
                self.open
                    .borrow()
                    .iter()
                    .filter_map(|entry| entry.strip_prefix(&start))
                    .filter(|what| what.contains('/') != service)
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let entry = |option: &str| {
                let (_, what) = option.split_once('=').unwrap_or_default();
                format!("{scope}{zone} {what}")
            };
            Ok(match last {
                "--get-zones" => "home public tailscale".to_string(),
                "--get-default-zone" => "public\n".to_string(),
                "--list-services" => listed(true),
                "--list-ports" => listed(false),
                "--get-active-zones" => "public (default)\n  interfaces: \
                                         eth0\ntailscale\n  interfaces: \
                                         tailscale0\n"
                    .to_string(),
                "--get-target" => "default\n".to_string(),
                "--list-rich-rules" => String::new(),
                "--get-zone-of-interface=tailscale0" => {
                    "tailscale\n".to_string()
                }
                add if add.starts_with("--add-") => {
                    self.open.borrow_mut().insert(entry(add));
                    String::new()
                }
                remove if remove.starts_with("--remove-") => {
                    self.open.borrow_mut().remove(&entry(remove));
                    String::new()
                }
                other => bail!("unexpected {other}")
            })
        }
    }

    impl Tools for Fake {
        fn ask(&self, program: &str, args: &[&str]) -> Result<String> {
            Ok(match (program, args) {
                ("firewall-cmd", _) => self.firewall(args)?,
                ("sshd", _) => format!("port {}\nusedns no\n", self.port),
                ("tailscale", _) => self.tailnet.clone(),
                ("loginctl", ["list-sessions", ..]) => {
                    "  1 1000 alex seat0 900 user tty1 no -\n  4 1000 alex - \
                     950 user pts/0 no -\n"
                        .to_string()
                }
                ("loginctl", ["show-session", "4"]) => format!(
                    "Id=4\nRemoteHost={}\nService=sshd\nClass=user\n{ACTIVE}",
                    self.login.as_deref().context("it ended")?
                ),
                ("loginctl", _) => {
                    format!("Id=1\nService=login\nClass=user\n{ACTIVE}")
                }
                _ => bail!("unexpected {program}")
            })
        }
    }

    /// What logind says of a session that is used.
    const ACTIVE: &str = "State=active\n";

    /// A joined network with one other computer.
    const JOINED: &str = r#"{"BackendState": "Running", "AuthURL": "",
        "Self": {"TailscaleIPs": ["100.64.0.1", "fd7a::1"]},
        "Peer": {"nodekey:a": {"TailscaleIPs": ["100.64.0.2", "fd7a::2"]},
                 "nodekey:b": {"TailscaleIPs": null}}}"#;

    /// A server with SSH open in its public zone.
    fn server(login: Option<&str>) -> Fake {
        let open = ["public ssh", "permanent public ssh", "public http"];
        Fake {
            open: RefCell::new(open.map(String::from).into()),
            tailnet: JOINED.to_string(),
            login: login.map(String::from),
            port: 22
        }
    }

    /// Settings that close SSH.
    fn ssh_only() -> TailscaleConfig {
        TailscaleConfig {
            ssh_only: true,
            login_server: None
        }
    }

    #[test]
    fn ssh_closes_only_after_a_login_through_tailscale() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Nobody, somebody on the local network, and this computer itself.
        for login in [None, Some("192.168.1.20"), Some("100.64.0.1")] {
            let server = server(login);
            let reason = close_when_possible(&server, dir.path(), &ssh_only())
                .expect("asks")
                .expect("it stays open");
            assert!(reason.contains("ssh USER@100.64.0.1"), "{reason}");
            assert!(server.has("public ssh"), "{login:?}");
        }
        for login in ["100.64.0.2", "fd7a::2"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let server = server(Some(login));
            let reason = close_when_possible(&server, dir.path(), &ssh_only())
                .expect("closes");
            assert_eq!(reason, None);
            assert!(!server.has("public ssh"));
            assert!(!server.has("permanent public ssh"));
            assert!(server.has("tailscale ssh"));
            assert!(server.has("permanent tailscale ssh"));
            assert!(server.has("public http"), "not SSH's");
            let record = read_record(dir.path()).expect("record");
            assert_eq!(record.mode, Mode::Closed);
            assert_eq!(record.closed.len(), 2);

            // And back, exactly as it was.
            open(&server, dir.path()).expect("opens");
            assert!(server.has("public ssh"));
            assert!(server.has("permanent public ssh"));
            assert!(!server.has("home ssh"));
            let record = read_record(dir.path()).expect("record");
            assert_eq!(record.mode, Mode::Open);
        }
    }

    #[test]
    fn another_port_is_closed_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut server = server(Some("100.64.0.2"));
        server.port = 2222;
        server.open = RefCell::new(
            ["public 2222/tcp", "permanent public 2222/tcp"]
                .map(String::from)
                .into()
        );
        close_when_possible(&server, dir.path(), &ssh_only()).expect("closes");
        assert!(!server.has("public 2222/tcp"));
        assert!(server.has("tailscale 2222/tcp"));
        assert!(server.has("permanent tailscale 2222/tcp"));
    }

    #[test]
    fn a_closed_server_opens_even_without_a_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = Fake {
            port: 22,
            ..Fake::default()
        };
        open(&server, dir.path()).expect("opens");
        assert!(server.has("public ssh"));
        assert!(server.has("permanent public ssh"));
    }

    #[test]
    fn access_that_expires_keeps_ssh_open() {
        let mut tailnet: Tailnet =
            serde_json::from_str(JOINED).expect("parses");
        let logins = ["100.64.0.2".to_string()];
        assert_eq!(reason_to_wait(&tailnet, &logins, None), None);
        if let Some(own) = &mut tailnet.own {
            own.key_expiry = Some("2027-01-01T00:00:00Z".to_string());
        }
        let reason = reason_to_wait(&tailnet, &logins, None).expect("waits");
        assert!(reason.contains("key expiry"), "{reason}");
        assert!(reason.contains("login.tailscale.com"), "{reason}");
        let reason = reason_to_wait(&tailnet, &logins, Some("https://h"))
            .expect("waits");
        assert!(reason.contains("your control server"), "{reason}");
    }

    #[test]
    fn nothing_known_about_this_computer_keeps_ssh_open() {
        let tailnet: Tailnet =
            serde_json::from_str(r#"{"BackendState": "Running"}"#)
                .expect("parses");
        let logins = ["100.64.0.2".to_string()];
        assert!(reason_to_wait(&tailnet, &logins, None).is_some());
    }

    #[test]
    fn a_daemon_that_is_not_logged_in_is_read() {
        let tailnet: Tailnet = serde_json::from_str(
            r#"{"BackendState": "NeedsLogin", "Self": null, "Peer": null,
                "AuthURL": "https://login.tailscale.com/a/0123", "User": null}"#
        )
        .expect("parses");
        assert_eq!(tailnet.backend_state, "NeedsLogin");
        assert!(tailnet.auth_url.ends_with("0123"));
        assert!(!tailnet.has_peer("100.64.0.2"));
        assert_eq!(tailnet.address(), None);
    }

    #[test]
    fn a_link_cannot_change_the_terminal() {
        let tailnet: Tailnet = serde_json::from_str(
            r#"{"AuthURL": "https://a.example/\u001b[2Jx\u0007\ny"}"#
        )
        .expect("parses");
        assert_eq!(tailnet.auth_url, "https://a.example/x y");
    }

    #[test]
    fn a_link_that_cannot_be_asked_for_is_told() {
        let run = |program: &str| {
            let mut child = Command::new(program).spawn().expect("starts");
            child.wait().expect("ends");
            Some(child)
        };
        let mut asking = run("false");
        assert!(has_failed(&mut asking));
        assert!(asking.is_none());
        assert!(!has_failed(&mut asking), "it is told once");
        assert!(!has_failed(&mut run("true")));

        let mut waiting = Command::new("sleep").arg("60").spawn().ok();
        assert!(!has_failed(&mut waiting));
        assert!(waiting.is_some());
        end(&mut waiting);

        assert!(no_link(&ssh_only()).contains("`sudo tailscale up`"));
    }

    #[test]
    fn the_key_is_never_an_argument() {
        let settings = TailscaleConfig {
            ssh_only: true,
            login_server: Some("https://headscale.example.org".to_string())
        };
        assert_eq!(
            up_args(&settings, true),
            [
                "up",
                "--login-server=https://headscale.example.org",
                "--auth-key=file:/var/cache/zoi-tailscale/auth-key",
                "--timeout=60s"
            ]
        );
        assert_eq!(up_args(&ssh_only(), false), ["up"]);
        assert!(is_key_refused("backend error: invalid key: not found"));
        assert!(!is_key_refused("timeout waiting for Tailscale to start"));
    }

    #[test]
    fn control_servers_are_urls() {
        for good in ["https://headscale.example.org", "http://10.0.0.2:8080/x"]
        {
            assert_eq!(login_server_problem(good), None);
        }
        for bad in ["", "headscale.example.org", "https://", "https://a b"] {
            assert!(login_server_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn what_was_opened_in_the_zone_stays() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = SystemConfig::default();
        let names = |settings: &TailscaleConfig| {
            files(dir.path(), &config, settings)
                .expect("files")
                .into_iter()
                .map(|(path, _)| path)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&TailscaleConfig::default()), [SETTINGS]);
        assert_eq!(names(&ssh_only()), [SETTINGS, ZONE_FILE]);
        let unit = "usr/lib/systemd/system/NetworkManager.service";
        zoi_core::atomic::write(&dir.path().join(unit), "", 0o644)
            .expect("write");
        let (path, text) = files(dir.path(), &config, &ssh_only())
            .expect("files")
            .pop()
            .expect("the file for NetworkManager");
        assert_eq!(path, NETWORKMANAGER_FILE);
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "[device-zoi-tailscale]",
                "match-device=interface-name:tailscale0",
                "managed=0"
            ]
        );
        std::fs::remove_file(dir.path().join(unit)).expect("remove");
        let zone = zone_file()
            .replace("</zone>", "  <service name=\"http\"/>\n</zone>");
        let path = dir.path().join(ZONE_FILE.trim_start_matches('/'));
        zoi_core::atomic::write(&path, zone, 0o644).expect("write");
        assert_eq!(names(&ssh_only()), [SETTINGS]);
    }

    #[test]
    fn ufw_and_firewalld_do_not_go_together() {
        let config = crate::config::parse_system_lua(
            r#"
            tailscale({ ssh_only = true })
            services({ ["ufw.service"] = { enable = true } })
            "#
        )
        .expect("parses");
        let settings = config.tailscale.clone().expect("tailscale");
        let error = files(Path::new("/nowhere"), &config, &settings)
            .expect_err("two firewalls");
        assert!(format!("{error}").contains("ufw"), "{error}");
    }

    #[test]
    fn ranges_that_have_the_port_are_told() {
        assert!(in_a_range("1025-65535/tcp", &[22, 2222]));
        assert!(!in_a_range("1025-65535/tcp", &[22]));
        assert!(!in_a_range("1025-65535/udp", &[2222]));
        assert!(!in_a_range("22/tcp", &[22]));
    }
}
