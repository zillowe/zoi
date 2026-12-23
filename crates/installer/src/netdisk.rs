//! Disks on the network: iSCSI, and `NVMe` over TCP.
//!
//! They are written as `iscsi://[user@]host[:port]/target` and
//! `nvme://host[:port]/subsystem`. The live system attaches them before the
//! disks are listed; they are then disks as any other. The new system
//! attaches them at every start, in its initramfs when it is on one of
//! them. What the initramfs needs (a password among it) is kept in the
//! initramfs, not on the kernel command line, which every user can read.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::config::{Credentials, DiskConfig, InstallConfig, Network};
use crate::run::{Event, Progress, Runner};

/// How to write them, for the installers' fields.
pub const HELP: &str =
    "Separated by spaces: iscsi://user@10.0.0.5/iqn.2026-01.org.example:disk \
     (without user@ when it needs no password), or \
     nvme://10.0.0.5/nqn.2026-01.org.example:disk for NVMe over TCP.";

/// The initiator's name, which iSCSI servers know a computer by.
const INITIATOR: &str = "/etc/iscsi/initiatorname.iscsi";

/// Settings new iSCSI records are made with.
const ISCSID_CONF: &str = "/etc/iscsi/iscsid.conf";

/// The iSCSI targets known, with how to log in to each.
const ISCSI_RECORDS: &str = "/var/lib/iscsi";

/// What `NVMe` servers know a computer by.
const HOST_NQN: &str = "/etc/nvme/hostnqn";

/// Goes with [`HOST_NQN`].
const HOST_ID: &str = "/etc/nvme/hostid";

/// nvme-cli 3's service attaching disks.
const DISCOVERD: &str = "/usr/lib/systemd/system/nvme-discoverd.service";

/// How a disk is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// iSCSI.
    Iscsi,
    /// `NVMe` over TCP.
    Nvme
}

impl Protocol {
    /// Its scheme, and the distribution feature (packages) it needs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Iscsi => "iscsi",
            Self::Nvme => "nvme"
        }
    }

    /// The port its servers usually listen on.
    fn port(self) -> u16 {
        match self {
            Self::Iscsi => 3260,
            Self::Nvme => 4420
        }
    }
}

/// A disk on the network.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub struct NetworkDisk {
    /// How it is reached.
    pub protocol: Protocol,
    /// The name to log in with (CHAP, iSCSI only). The password is in
    /// [`Credentials`].
    pub user: Option<String>,
    /// The server: a name or an address (IPv6 without brackets).
    pub host: String,
    /// The server's port.
    pub port: u16,
    /// The iSCSI target (`iqn...`) or the `NVMe` subsystem (`nqn...`).
    pub target: String
}

/// Whether `text` can stand in every place a name goes: commands, udev and
/// dracut's parameters.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c))
}

impl TryFrom<String> for NetworkDisk {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let wrong = || {
            format!(
                "'{text}' is not a network disk: write \
                 iscsi://user@host/target or nvme://host/subsystem"
            )
        };
        let (scheme, rest) = text.trim().split_once("://").ok_or_else(wrong)?;
        let protocol = [Protocol::Iscsi, Protocol::Nvme]
            .into_iter()
            .find(|p| p.name() == scheme)
            .ok_or_else(wrong)?;
        let (server, target) = rest.split_once('/').ok_or_else(wrong)?;
        let (user, server) = match server.rsplit_once('@') {
            Some((user, server)) => (Some(user.to_string()), server),
            None => (None, server)
        };
        if user.as_deref().is_some_and(|u| u.contains(':')) {
            return Err("a network disk's address must not hold the \
                        password: it is asked for on its own"
                .to_string());
        }
        let (host, port) = if let Some(rest) = server.strip_prefix('[') {
            let (host, rest) = rest.split_once(']').ok_or_else(wrong)?;
            let port = match rest {
                "" => None,
                _ => Some(rest.strip_prefix(':').ok_or_else(wrong)?)
            };
            if host.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(wrong());
            }
            (host, port)
        } else {
            match server.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (server, None)
            }
        };
        let port = match port {
            Some(port) => port.parse().map_err(|_| wrong())?,
            None => protocol.port()
        };
        if !plain(host)
            || !plain(target)
            || user.as_deref().is_some_and(|u| !plain(u))
            || (user.is_some() && protocol == Protocol::Nvme)
        {
            return Err(wrong());
        }
        Ok(Self {
            protocol,
            user,
            host: host.to_string(),
            port,
            target: target.to_string()
        })
    }
}

impl From<NetworkDisk> for String {
    fn from(disk: NetworkDisk) -> Self {
        disk.to_string()
    }
}

impl std::fmt::Display for NetworkDisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://", self.protocol.name())?;
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        f.write_str(&self.bracketed_host())?;
        if self.port != self.protocol.port() {
            write!(f, ":{}", self.port)?;
        }
        write!(f, "/{}", self.target)
    }
}

impl NetworkDisk {
    /// The server, an IPv6 address in brackets.
    fn bracketed_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// The server and port, as iSCSI writes a portal.
    fn portal(&self) -> String {
        format!("{}:{}", self.bracketed_host(), self.port)
    }

    /// Whether it is attached, as `sys` (`/sys`) says.
    fn attached(&self, sys: &Path) -> bool {
        let (class, file) = match self.protocol {
            Protocol::Iscsi => ("class/iscsi_session", "targetname"),
            Protocol::Nvme => ("class/nvme", "subsysnqn")
        };
        entries(&sys.join(class)).iter().any(|dir| {
            std::fs::read_to_string(dir.join(file))
                .is_ok_and(|name| name.trim() == self.target)
        })
    }

    /// The disks (`/dev/sda`) it brought, as `sys` (`/sys`) says.
    fn devices(&self, sys: &Path) -> Vec<String> {
        let names = |dir: &Path, file: &str| {
            std::fs::read_to_string(dir.join(file))
                .is_ok_and(|name| name.trim() == self.target)
        };
        let mut found = Vec::new();
        match self.protocol {
            Protocol::Iscsi => {
                // device/target0:0:0/0:0:0:1/block/sda
                for session in entries(&sys.join("class/iscsi_session")) {
                    if !names(&session, "targetname") {
                        continue;
                    }
                    found.extend(
                        entries(&session.join("device"))
                            .iter()
                            .filter(|p| base(p).starts_with("target"))
                            .flat_map(|target| entries(target))
                            .flat_map(|unit| entries(&unit.join("block")))
                            .map(|disk| base(&disk))
                    );
                }
            }
            Protocol::Nvme => {
                // With multipath the disk is the subsystem's, otherwise the
                // controller's.
                for class in ["class/nvme-subsystem", "class/nvme"] {
                    for dir in entries(&sys.join(class)) {
                        if names(&dir, "subsysnqn") {
                            found.extend(
                                entries(&dir)
                                    .iter()
                                    .map(|p| base(p))
                                    .filter(|n| is_namespace(n))
                            );
                        }
                    }
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found.iter().map(|name| format!("/dev/{name}")).collect()
    }
}

/// Whether `name` is an `NVMe` disk (`nvme0n1`), not a controller
/// (`nvme0`), a path to one (`nvme0c0n1`) or a partition.
fn is_namespace(name: &str) -> bool {
    name.strip_prefix("nvme")
        .and_then(|rest| rest.split_once('n'))
        .is_some_and(|(controller, number)| {
            controller.parse::<u32>().is_ok() && number.parse::<u32>().is_ok()
        })
}

/// The entries of `dir`; none when it cannot be read.
fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect()
}

/// The last part of `path`.
fn base(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Reads `text`, disks separated by spaces.
///
/// # Errors
///
/// Returns what is wrong with the first that is none.
pub fn parse(text: &str) -> Result<Vec<NetworkDisk>, String> {
    text.split_whitespace()
        .map(|word| NetworkDisk::try_from(word.to_string()))
        .collect()
}

/// `disks` as [`parse`] reads them.
#[must_use]
pub fn text(disks: &[NetworkDisk]) -> String {
    disks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// What is wrong with `disks`, logged in to with `password`.
#[must_use]
pub fn problem(
    disks: &[NetworkDisk],
    password: Option<&str>
) -> Option<String> {
    let user = disks.iter().find_map(|d| d.user.as_ref())?;
    let Some(password) = password.filter(|p| !p.is_empty()) else {
        return Some(format!("the network disk needs the password of {user}"));
    };
    // Dracut separates its parameters with these, or its shell reads them.
    password
        .chars()
        .any(|c| !c.is_ascii_graphic() || ":@\"'\\$`".contains(c))
        .then(|| {
            "the initramfs cannot use a network disk's password with spaces, \
             accents or any of : @ \" ' \\ $ `"
                .to_string()
        })
}

/// Shows nothing, for attaching disks while a screen is open.
struct Silent;

impl Progress for Silent {
    fn event(&mut self, _: Event<'_>, _: bool) {}

    fn captures_output(&self) -> bool {
        true
    }
}

/// Attaches `disks` to the live system without printing anything, for the
/// guided installers.
///
/// # Errors
///
/// Returns an error if one cannot be attached.
pub fn attach_quietly(
    disks: &[NetworkDisk],
    initiator: Option<&str>,
    password: Option<&str>
) -> Result<()> {
    let mut runner = Runner::new(false, None).with_progress(Box::new(Silent));
    attach(&mut runner, disks, initiator, password)
}

/// Attaches `disks` to the live system, those that are not yet. iSCSI
/// servers are told the name `initiator`, or the live system's own.
///
/// # Errors
///
/// Returns an error if one cannot be attached.
pub fn attach(
    runner: &mut Runner,
    disks: &[NetworkDisk],
    initiator: Option<&str>,
    password: Option<&str>
) -> Result<()> {
    let sys = Path::new("/sys");
    let missing: Vec<&NetworkDisk> =
        disks.iter().filter(|d| !d.attached(sys)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    runner.stage("Attaching the network disks");
    if missing.iter().any(|d| d.protocol == Protocol::Iscsi) {
        name_initiator(runner, initiator)?;
        // Without systemd's units, iscsiadm starts it itself.
        if let Err(e) = runner.run("systemctl", &["restart", "iscsid.service"])
        {
            runner.note(&format!("{e:#}"));
        }
    }
    if missing.iter().any(|d| d.protocol == Protocol::Nvme) {
        runner.run("modprobe", &["nvme-tcp"])?;
        if !Path::new(HOST_NQN).exists() {
            let name = Runner::query("nvme", &["show-hostnqn"])
                .or_else(|_| Runner::query("nvme", &["gen-hostnqn"]))?;
            runner.write(
                Path::new(HOST_NQN),
                &format!("{}\n", name.trim()),
                0o644
            )?;
        }
    }
    for disk in missing {
        match disk.protocol {
            Protocol::Iscsi => log_in(runner, disk, password)?,
            Protocol::Nvme => {
                let port = disk.port.to_string();
                runner.run(
                    "nvme",
                    &[
                        "connect",
                        "--transport=tcp",
                        "--traddr",
                        &disk.host,
                        "--trsvcid",
                        &port,
                        "--nqn",
                        &disk.target
                    ]
                )?;
            }
        }
    }
    if runner.dry_run() {
        return Ok(());
    }
    // The server answers before the kernel has found the disks.
    for _ in 0..20 {
        runner.run("udevadm", &["settle"])?;
        if disks.iter().all(|d| !d.devices(sys).is_empty()) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let empty: Vec<String> = disks
        .iter()
        .filter(|d| d.devices(sys).is_empty())
        .map(ToString::to_string)
        .collect();
    bail!(
        "attached, but the server offers no disk to this computer: {}",
        empty.join(", ")
    )
}

/// Gives the live system the iSCSI name `wanted`, or one of its own when it
/// has none.
fn name_initiator(runner: &mut Runner, wanted: Option<&str>) -> Result<()> {
    let file = Path::new(INITIATOR);
    let name = match wanted {
        Some(name) => name.to_string(),
        None if file.exists() => return Ok(()),
        None if runner.dry_run() => "<a new name>".to_string(),
        None => Runner::query("iscsi-iname", &[])?.trim().to_string()
    };
    runner.write(file, &format!("InitiatorName={name}\n"), 0o600)
}

/// Logs in to the iSCSI target `disk`. The password goes to `iscsiadm`
/// through its settings file, which only root reads, not its command line.
fn log_in(
    runner: &mut Runner,
    disk: &NetworkDisk,
    password: Option<&str>
) -> Result<()> {
    let portal = disk.portal();
    let discover = [
        "-m",
        "discovery",
        "-t",
        "sendtargets",
        "-p",
        portal.as_str()
    ];
    if let Some(user) = &disk.user {
        let password = password
            .ok_or_else(|| anyhow!("{} needs a password", disk.target))?;
        let conf = Path::new(ISCSID_CONF);
        let before = std::fs::read_to_string(conf).unwrap_or_default();
        runner.write(conf, &with_login(&before, user, password), 0o600)?;
        let found = runner.run("iscsiadm", &discover);
        runner.write(conf, &before, 0o600)?;
        found?;
    } else {
        runner.run("iscsiadm", &discover)?;
    }
    let node = ["-m", "node", "-T", &disk.target, "-p", &portal];
    runner
        .run("iscsiadm", &[node.as_slice(), &["--login"]].concat())
        .with_context(|| {
            format!(
                "logging in to {} (is this computer, {}, allowed to?)",
                disk.target,
                initiator_name().unwrap_or_default()
            )
        })
}

/// The live system's iSCSI name.
fn initiator_name() -> Option<String> {
    std::fs::read_to_string(INITIATOR)
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("InitiatorName="))
        .map(|name| name.trim().to_string())
}

/// `conf` (an `iscsid.conf`) with the name and password new records get.
fn with_login(conf: &str, user: &str, password: &str) -> String {
    let mut text = conf.trim_end().to_string();
    for (key, value) in [
        ("authmethod", "CHAP"),
        ("username", user),
        ("password", password)
    ] {
        let _ = write!(text, "\nnode.session.auth.{key} = {value}");
    }
    text.push('\n');
    text
}

/// Whether the new system is on a network disk, which its initramfs then
/// has to attach.
#[must_use]
pub fn holds_system(config: &InstallConfig) -> bool {
    if config.network_disks.is_empty() {
        return false;
    }
    let used: Vec<&str> = match &config.disk {
        Some(DiskConfig::WholeDisk(d) | DiskConfig::Beside(d)) => d.disks(),
        Some(DiskConfig::Manual(m)) => vec![m.device.as_str()],
        // Anything may be mounted there: attaching one too many only
        // costs time.
        Some(DiskConfig::PreMounted) | None => return true
    };
    let sys = Path::new("/sys");
    config
        .network_disks
        .iter()
        .flat_map(|d| d.devices(sys))
        .any(|device| used.contains(&device.as_str()))
}

/// Dracut's parameters bringing up the network of `config`.
fn network_params(config: &InstallConfig) -> Vec<String> {
    let mut params = vec!["rd.neednet=1".to_string()];
    params.extend(config.links.iter().map(ToString::to_string));
    if let Network::Static(net) = &config.network {
        let bracketed = |address: &str| {
            if address.contains(':') {
                format!("[{address}]")
            } else {
                address.to_string()
            }
        };
        let (address, prefix) =
            net.address.split_once('/').unwrap_or((&net.address, ""));
        params.push(format!(
            "ip={}::{}:{prefix}:{}:{}:none",
            bracketed(address),
            net.gateway.as_deref().map(bracketed).unwrap_or_default(),
            config.hostname,
            net.interface
        ));
        params.extend(net.dns.iter().map(|d| format!("nameserver={d}")));
        return params;
    }
    // The links nothing else is made of have the addresses.
    let outer: Vec<String> = config
        .links
        .iter()
        .filter(|l| !config.links.iter().any(|o| o.ports().contains(&l.name)))
        .map(|l| format!("ip={}:dhcp", l.name))
        .collect();
    if outer.is_empty() {
        params.push("ip=dhcp".to_string());
    }
    params.extend(outer);
    params
}

/// The dracut configuration attaching `config`'s network disks in the
/// initramfs.
#[must_use]
pub fn dracut_conf(config: &InstallConfig, password: Option<&str>) -> String {
    let mut params = network_params(config);
    let mut modules: Vec<&str> = Vec::new();
    for disk in &config.network_disks {
        let module = match disk.protocol {
            Protocol::Iscsi => {
                let login = disk
                    .user
                    .as_ref()
                    .map(|u| format!("{u}:{}@", password.unwrap_or_default()))
                    .unwrap_or_default();
                params.push(format!(
                    "netroot=iscsi:{login}{}::{}::{}",
                    disk.bracketed_host(),
                    disk.port,
                    disk.target
                ));
                "iscsi"
            }
            Protocol::Nvme => {
                params.push(format!(
                    "rd.nvmf.discover=tcp,{},,{}",
                    disk.host, disk.port
                ));
                "nvmf"
            }
        };
        if !modules.contains(&module) {
            modules.push(module);
        }
    }
    format!(
        "# zoios-installer: attach the network disks the system is \
         on.\nadd_dracutmodules+=\" {} \"\nkernel_cmdline+=\" {} \"\n",
        modules.join(" "),
        params.join(" ")
    )
}

/// The first line of the files written for `NVMe`.
const WRITTEN: &str = "# Written by zoios-installer: the network disks.\n";

/// `disks`' `NVMe` ones as nvme-cli 3 reads them (`nvme-fabrics.conf`).
fn fabrics_conf(disks: &[NetworkDisk]) -> String {
    let mut text = WRITTEN.to_string();
    for disk in disks.iter().filter(|d| d.protocol == Protocol::Nvme) {
        let _ = writeln!(text, "\n[Subsystem]\nnqn = {}", disk.target);
        let _ = writeln!(
            text,
            "controller = transport=tcp;traddr={};trsvcid={}",
            disk.host, disk.port
        );
    }
    text
}

/// `disks`' `NVMe` ones as nvme-cli 2 reads them (`discovery.conf`): their
/// servers, which list the disks.
fn discovery_conf(disks: &[NetworkDisk]) -> String {
    let mut text = WRITTEN.to_string();
    for disk in disks.iter().filter(|d| d.protocol == Protocol::Nvme) {
        let _ = writeln!(
            text,
            "--transport=tcp --traddr={} --trsvcid={}",
            disk.host, disk.port
        );
    }
    text
}

/// Makes the new system under `target` attach `config`'s network disks,
/// with the names and logins the live system used.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub fn set_up(
    runner: &mut Runner,
    config: &InstallConfig,
    credentials: &Credentials,
    target: &Path
) -> Result<()> {
    let has =
        |p: Protocol| config.network_disks.iter().any(|d| d.protocol == p);
    if config.network_disks.is_empty() {
        return Ok(());
    }
    runner.stage("Setting up the network disks");
    let on_them = holds_system(config);
    let inside = |path: &str| target.join(path.trim_start_matches('/'));
    let mut units = Vec::new();
    if has(Protocol::Iscsi) {
        // iscsi.service attaches the automatic ones at every start and
        // detaches them at the end. The disk the system is on is the
        // initramfs's to attach, and stays.
        let startup = if on_them { "onboot" } else { "automatic" };
        for disk in &config.network_disks {
            if disk.protocol == Protocol::Iscsi {
                runner.run(
                    "iscsiadm",
                    &[
                        "-m",
                        "node",
                        "-T",
                        &disk.target,
                        "-p",
                        &disk.portal(),
                        "-o",
                        "update",
                        "-n",
                        "node.startup",
                        "-v",
                        startup
                    ]
                )?;
            }
        }
        let records = inside(ISCSI_RECORDS);
        let records = records.to_string_lossy();
        runner.run("mkdir", &["-p", &records])?;
        runner.run(
            "cp",
            &["-a", &format!("{ISCSI_RECORDS}/."), &format!("{records}/")]
        )?;
        runner.copy(Path::new(INITIATOR), &inside(INITIATOR))?;
        units.extend(["iscsid.socket", "iscsi.service"]);
    }
    if has(Protocol::Nvme) {
        for file in [HOST_NQN, HOST_ID] {
            if runner.dry_run() || Path::new(file).exists() {
                runner.copy(Path::new(file), &inside(file))?;
            }
        }
        // The kernel keeps the disk the system is on attached; a service
        // would detach it at the end.
        if !on_them {
            // nvme-cli 3 has a service of its own, with its own file.
            let daemon = inside(DISCOVERD);
            let (file, text, unit) = if runner.dry_run() || daemon.exists() {
                (
                    "/etc/nvme/nvme-fabrics.conf",
                    fabrics_conf(&config.network_disks),
                    "nvme-discoverd.service"
                )
            } else {
                (
                    "/etc/nvme/discovery.conf",
                    discovery_conf(&config.network_disks),
                    "nvmf-autoconnect.service"
                )
            };
            runner.write(&inside(file), &text, 0o644)?;
            units.push(unit);
        }
    }
    let root = format!("--root={}", target.display());
    for unit in units {
        if let Err(e) = runner.run("systemctl", &[&root, "enable", unit]) {
            runner.note(&format!("{e:#}"));
        }
    }
    if on_them {
        // It may hold a password.
        runner.write(
            &inside("/etc/dracut.conf.d/50-zoios-network-disks.conf"),
            &dracut_conf(config, credentials.network_disk_password.as_deref()),
            0o600
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StaticNetwork;
    use crate::distro::Distro;

    /// An iSCSI disk with a login, and an `NVMe` one.
    const BOTH: &str = "iscsi://bob@10.0.0.5/iqn.2026-01.org.example:disk \
                        nvme://[fd00::5]:4421/nqn.2026-01.org.example:disk";

    #[test]
    fn they_are_read_and_written_the_same() {
        let disks = parse(BOTH).expect("disks");
        assert_eq!(text(&disks), BOTH);
        let first = disks.first().expect("iSCSI");
        assert_eq!(
            (first.port, first.portal().as_str()),
            (3260, "10.0.0.5:3260")
        );
        assert_eq!(disks.get(1).map(|d| d.port), Some(4421));
        for wrong in [
            "iscsi://10.0.0.5",
            "nfs://10.0.0.5/x",
            "iscsi://bob:secret@10.0.0.5/iqn.a",
            "nvme://bob@10.0.0.5/nqn.a",
            "iscsi://10.0.0.5/iqn.a;reboot",
            "iscsi://[10.0.0.5]/iqn.a",
            "nvme://10.0.0.5:port/nqn.a"
        ] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_login_needs_a_password_the_initramfs_can_use() {
        let disks = parse(BOTH).expect("disks");
        assert!(problem(&disks, None).is_some());
        assert!(problem(&disks, Some("with space")).is_some());
        assert!(problem(&disks, Some("a:b")).is_some());
        assert_eq!(problem(&disks, Some("secretsecret1")), None);
        assert_eq!(problem(&[], None), None);
    }

    #[test]
    fn dracut_is_told_the_network_and_the_disks() {
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        config.network_disks = parse(BOTH).expect("disks");
        let conf = dracut_conf(&config, Some("pw"));
        assert!(conf.contains("add_dracutmodules+=\" iscsi nvmf \"\n"));
        assert!(
            conf.contains(
                "kernel_cmdline+=\" rd.neednet=1 ip=dhcp \
                 netroot=iscsi:bob:pw@10.0.0.5::3260::iqn.2026-01.org.example:\
                 disk rd.nvmf.discover=tcp,fd00::5,,4421 \"\n"
            ),
            "{conf}"
        );
        config.hostname = "box".to_string();
        config.network = Network::Static(StaticNetwork {
            interface: "enp1s0".to_string(),
            address: "10.0.0.9/24".to_string(),
            gateway: Some("10.0.0.1".to_string()),
            dns: vec!["10.0.0.1".to_string()]
        });
        let conf = dracut_conf(&config, None);
        assert!(
            conf.contains(
                " ip=10.0.0.9::10.0.0.1:24:box:enp1s0:none \
                 nameserver=10.0.0.1 "
            ),
            "{conf}"
        );
        config.network = Network::Networkd;
        config.links = crate::netlink::parse("vlan=vlan5:e1").expect("links");
        let conf = dracut_conf(&config, None);
        assert!(conf.contains(" vlan=vlan5:e1 ip=vlan5:dhcp "), "{conf}");
    }

    #[test]
    fn their_disks_are_found_in_sysfs() {
        let sys = tempfile::tempdir().expect("temp dir");
        let make = |path: &str| {
            std::fs::create_dir_all(sys.path().join(path)).expect("dir");
        };
        let name = |path: &str, name: &str| {
            std::fs::write(sys.path().join(path), name).expect("file");
        };
        make(
            "class/iscsi_session/session1/device/target2:0:0/2:0:0:0/block/sdb"
        );
        name(
            "class/iscsi_session/session1/targetname",
            "iqn.2026-01.org.example:disk\n"
        );
        make("class/nvme-subsystem/nvme-subsys3/nvme3n1");
        make("class/nvme-subsystem/nvme-subsys3/nvme3");
        name(
            "class/nvme-subsystem/nvme-subsys3/subsysnqn",
            "nqn.2026-01.org.example:disk\n"
        );
        make("class/nvme/nvme3/nvme3c3n1");
        name(
            "class/nvme/nvme3/subsysnqn",
            "nqn.2026-01.org.example:disk\n"
        );
        let found: Vec<String> = parse(BOTH)
            .expect("disks")
            .iter()
            .flat_map(|d| {
                assert!(d.attached(sys.path()));
                d.devices(sys.path())
            })
            .collect();
        assert_eq!(found, ["/dev/sdb", "/dev/nvme3n1"]);
    }

    #[test]
    fn nvme_cli_is_told_the_servers() {
        let disks = parse(BOTH).expect("disks");
        let fabrics = fabrics_conf(&disks);
        assert!(
            fabrics.ends_with(concat!(
                "\n[Subsystem]\nnqn = nqn.2026-01.org.example:disk\n",
                "controller = transport=tcp;traddr=fd00::5;trsvcid=4421\n"
            )),
            "{fabrics}"
        );
        let line = "\n--transport=tcp --traddr=fd00::5 --trsvcid=4421\n";
        assert!(discovery_conf(&disks).ends_with(line));
    }

    #[test]
    fn a_login_is_added_to_iscsid_s_settings() {
        assert_eq!(
            with_login("node.startup = manual\n", "bob", "pw"),
            [
                "node.startup = manual",
                "node.session.auth.authmethod = CHAP",
                "node.session.auth.username = bob",
                "node.session.auth.password = pw\n"
            ]
            .join("\n")
        );
    }
}
