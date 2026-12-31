//! The installation, from the disks to a bootable system.
//!
//! 1. Check the configuration and the machine.
//! 2. Add the registries and sync them.
//! 3. Set up the disks (or read the layout the user mounted).
//! 4. Write the new system's `/etc/zoi/system.lua` and the files the packages
//!    do not provide (sudoers, zram, network, Wi-Fi networks).
//! 5. `zoi system distro build`: install the packages, accounts, settings and
//!    services from `system.lua`.
//! 6. Secure Boot: make the owner's keys, see [`crate::secureboot`].
//! 7. Generate the initramfs, sign the boot chain and install the bootloader,
//!    then enroll the keys (in setup mode).
//! 8. Seal LUKS to the TPM2, now that what PCR 7 measures is in place.
//! 9. Copy the configuration and the log into the new system.
//! 10. Snapshot the finished system, on btrfs.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use zoi_core::progress::{Code, Event, Line};
use zoi_core::types::SnapshotPolicy;
use zoi_system::config::AccessControl;

use crate::config::{
    CONFIG_FILE, Credentials, DiskConfig, Filesystem, Firewall, InstallConfig,
    NO_FALLBACK, Network
};
use crate::disk::{self, Layout};
use crate::distro::Distro;
use crate::run::Runner;
use crate::system_lua::{self, Extras};
use crate::{boot, hardware};

/// What an installation needs besides the configuration.
#[derive(Debug, Clone)]
pub struct Options {
    /// The mount point the new system is assembled under.
    pub target: PathBuf,
    /// The zoi binary to run.
    pub zoi: String,
    /// Whether the machine started with UEFI.
    pub uefi: bool,
    /// The firmware's Secure Boot state
    /// ([`zoi_system::secure_boot::firmware_state`]).
    pub secure_boot: zoi_system::secure_boot::SecureBootState,
    /// The known security problems the user was shown, for the log.
    pub security: Option<crate::security::SecurityCheck>
}

/// The dracut modules unlocking LUKS with `unlock`, as a dracut.conf.d
/// drop-in; `None` for the passphrase. Asked for by name, so host-only
/// images Zoi's kernel pipeline makes later have them too.
#[must_use]
pub fn dracut_unlock_conf(unlock: crate::config::Unlock) -> Option<String> {
    let module = match unlock {
        crate::config::Unlock::Passphrase => return None,
        crate::config::Unlock::Tpm2 => "tpm2-tss",
        crate::config::Unlock::Fido2 => "fido2"
    };
    Some(format!(
        "# zoios-installer: unlock the LUKS volumes with systemd-cryptsetup's \
         {module} support.\nadd_dracutmodules+=\" systemd-cryptsetup {module} \
         \"\n"
    ))
}

/// The sudoers rule letting `wheel` use sudo.
const SUDOERS_WHEEL: &str = "%wheel ALL=(ALL:ALL) ALL\n";

/// DHCP on Wi-Fi once iwd has connected (wired interfaces get
/// `20-wired.network` from `network = "networkd"`).
const WIRELESS_NETWORK: &str =
    "[Match]\nType=wlan\n\n[Network]\nDHCP=yes\nIgnoreCarrierLoss=3s\n";

/// Where `NetworkManager` keeps its profiles.
const NM_CONNECTIONS: &str = "/etc/NetworkManager/system-connections";

/// The systemd-networkd file for a fixed address.
#[must_use]
pub fn static_network_file(net: &crate::config::StaticNetwork) -> String {
    let mut text = format!(
        "[Match]\nName={}\n\n[Network]\nAddress={}\n",
        net.interface, net.address
    );
    if let Some(gateway) = &net.gateway {
        let _ = writeln!(text, "Gateway={gateway}");
    }
    for dns in &net.dns {
        let _ = writeln!(text, "DNS={dns}");
    }
    text
}

/// `existing` (the text of an `/etc/zoi/config.yaml`, maybe empty) with
/// its `snapshots` setting made `policy`, keeping everything else.
///
/// # Errors
///
/// Returns an error if `existing` is not a YAML mapping.
pub fn with_snapshot_policy(
    existing: &str,
    policy: SnapshotPolicy
) -> Result<String> {
    let mut value: serde_yaml::Value = if existing.trim().is_empty() {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    } else {
        serde_yaml::from_str(existing)?
    };
    let map = value
        .as_mapping_mut()
        .ok_or_else(|| anyhow!("/etc/zoi/config.yaml is not a mapping"))?;
    map.insert("snapshots".into(), serde_yaml::to_value(policy)?);
    Ok(serde_yaml::to_string(&value)?)
}

/// Whether `/` can be snapshotted: btrfs with `/.snapshots`.
fn has_snapshots(layout: &Layout) -> bool {
    layout.root_fstype == "btrfs"
        && layout
            .filesystems
            .iter()
            .any(|f| f.mount == "/.snapshots" && f.fstype == "btrfs")
}

/// Sets when Zoi snapshots `/` in the new system, if the configuration
/// says and `/` can be snapshotted (btrfs with `/.snapshots`).
fn set_snapshot_policy(
    runner: &mut Runner,
    config: &InstallConfig,
    layout: &Layout,
    target: &Path
) -> Result<()> {
    let Some(policy) = config.snapshots else {
        return Ok(());
    };
    if !has_snapshots(layout) {
        runner.note(
            "snapshots: / is not btrfs with a /.snapshots subvolume, so the \
             setting is left out"
        );
        return Ok(());
    }
    let path = in_target(target, "/etc/zoi/config.yaml");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    runner.write(&path, &with_snapshot_policy(&existing, policy)?, 0o644)
}

/// The group names in `group`, the text of an `/etc/group`.
fn group_names(group: &str) -> Vec<&str> {
    group
        .lines()
        .filter_map(|l| l.split(':').next())
        .filter(|n| !n.is_empty())
        .collect()
}

/// The users' groups (beside `wheel`) that `/etc/group` (as text) does not
/// have yet.
#[must_use]
pub fn missing_groups(
    config: &InstallConfig,
    distro: &Distro,
    group: &str
) -> Vec<String> {
    let existing = group_names(group);
    let mut missing: Vec<String> = Vec::new();
    for name in config
        .users
        .iter()
        .flat_map(|user| groups_beside_wheel(config, distro, user))
    {
        if !existing.contains(&name.as_str()) && !missing.contains(&name) {
            missing.push(name);
        }
    }
    missing
}

/// The groups of `user` other than `wheel`, which is there from the start.
fn groups_beside_wheel(
    config: &InstallConfig,
    distro: &Distro,
    user: &crate::config::User
) -> Vec<String> {
    let mut groups = crate::system_lua::user_groups(config, distro, user);
    groups.retain(|group| group != "wheel");
    groups
}

/// Adds the users to their own groups once the packages' hooks (which run
/// at the end of `zoi system distro build`, `systemd-sysusers` among them)
/// created the groups packages declare: the build applies the accounts
/// before that, and skips groups that are not there yet. Groups no package
/// created are created, as `groupadd` would.
fn add_users_to_groups(
    runner: &mut Runner,
    config: &InstallConfig,
    distro: &Distro,
    target: &Path
) -> Result<()> {
    let users: Vec<(&str, Vec<String>)> = config
        .users
        .iter()
        .map(|u| (u.name.as_str(), groups_beside_wheel(config, distro, u)))
        .filter(|(_, groups)| !groups.is_empty())
        .collect();
    if users.is_empty() {
        return Ok(());
    }
    runner.stage("Adding the users to their groups");
    let group = std::fs::read_to_string(in_target(target, "/etc/group"))
        .unwrap_or_default();
    let missing = missing_groups(config, distro, &group);
    for (name, groups) in &users {
        runner.note(&format!("{name}: {}", groups.join(", ")));
    }
    if !missing.is_empty() {
        runner.note(&format!("creating {}", missing.join(", ")));
    }
    if runner.dry_run() {
        return Ok(());
    }
    let system = zoi_system::config::load_system_lua(in_target(
        target,
        "/etc/zoi/system.lua"
    ))?;
    let mut groups = system.groups.clone();
    for name in missing {
        groups.entry(name).or_default();
    }
    let report = zoi_system::account::apply_accounts_in(
        target,
        &groups,
        &system.users,
        false
    )?;
    for warning in &report.warnings {
        runner.note(warning);
    }
    Ok(())
}

/// Runs the configuration's commands for before the installation, in the
/// live system and in order; the first that fails stops it.
fn run_pre_commands(runner: &mut Runner, config: &InstallConfig) -> Result<()> {
    if config.pre_commands.is_empty() {
        return Ok(());
    }
    runner.stage("Running the commands for before the installation");
    let count = config.pre_commands.len();
    for (i, command) in config.pre_commands.iter().enumerate() {
        runner.run_unnamed(
            &format!("pre-installation command {} of {count}", i + 1),
            "/bin/sh",
            &["-c", command]
        )?;
    }
    Ok(())
}

/// Runs the configuration's commands for a failed installation, in the live
/// system and in order, telling them `error` and the log's path. One that
/// fails is only noted: the installation's own error is what counts.
fn run_error_commands(
    runner: &mut Runner,
    config: &InstallConfig,
    error: &str
) {
    if config.error_commands.is_empty() {
        return;
    }
    runner.stage("Running the commands for a failed installation");
    let error = format!("ZOIOS_ERROR={error}");
    let log = format!(
        "ZOIOS_LOG={}",
        runner
            .log_path()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    let count = config.error_commands.len();
    for (i, command) in config.error_commands.iter().enumerate() {
        if let Err(e) = runner.run_unnamed(
            &format!("error command {} of {count}", i + 1),
            "/usr/bin/env",
            &[&error, &log, "/bin/sh", "-c", command]
        ) {
            runner.note(&format!("{e:#}"));
        }
    }
}

/// Runs the configuration's own commands inside the new system, in order;
/// the first that fails stops the installation.
fn run_custom_commands(
    runner: &mut Runner,
    zoi: &str,
    config: &InstallConfig,
    target: &Path
) -> Result<()> {
    if config.custom_commands.is_empty() {
        return Ok(());
    }
    runner.stage("Running the custom commands in the new system");
    let target = target.to_string_lossy();
    let count = config.custom_commands.len();
    for (i, command) in config.custom_commands.iter().enumerate() {
        runner.run_unnamed(
            &format!("custom command {} of {count}", i + 1),
            zoi,
            &["system", "distro", "chroot", &target, "--run", command]
        )?;
    }
    Ok(())
}

/// Turns ufw on from the next start, if it is the firewall: it refuses what
/// comes in, but SSH when its server runs. Its files are changed instead of
/// `ufw enable`, which would load the rules into the live system.
fn set_up_ufw(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    zoi: &str,
    target: &Path
) -> Result<()> {
    if config.firewall != Firewall::Ufw {
        return Ok(());
    }
    runner.stage("Setting the firewall up");
    let target = target.to_string_lossy();
    let mut command = "sed -i 's/^ENABLED=.*/ENABLED=yes/' /etc/ufw/ufw.conf \
                       && grep -qx ENABLED=yes /etc/ufw/ufw.conf"
        .to_string();
    if config.runs_ssh(distro) {
        command.push_str(" && ufw allow 22/tcp");
    }
    runner.run(
        zoi,
        &["system", "distro", "chroot", &target, "--run", &command]
    )?;
    Ok(())
}

/// `path` (absolute, in the new system) under `target`.
fn in_target(target: &Path, path: &str) -> PathBuf {
    target.join(path.trim_start_matches('/'))
}

/// Writes what the packages do not provide into the new system.
fn seed_files(
    runner: &mut Runner,
    config: &InstallConfig,
    target: &Path,
    wifi: bool
) -> Result<()> {
    if config.swap.has_zram() {
        runner.write(
            &in_target(target, "/etc/systemd/zram-generator.conf"),
            &config.zram.unwrap_or_default().generator_conf(),
            0o644
        )?;
    }
    if config.first_boot_user || config.users.iter().any(|u| u.sudo) {
        runner.write(
            &in_target(target, "/etc/sudoers.d/10-wheel"),
            SUDOERS_WHEEL,
            0o440
        )?;
    }
    if let Network::Static(net) = &config.network {
        runner.write(
            &in_target(target, "/etc/systemd/network/10-static.network"),
            &static_network_file(net),
            0o644
        )?;
    }
    let networkd =
        matches!(config.network, Network::Networkd | Network::Static(_));
    let links = if networkd {
        let fixed = match &config.network {
            Network::Static(net) => Some(net.interface.as_str()),
            _ => None
        };
        crate::netlink::networkd_files(&config.links, fixed)
            .into_iter()
            .map(|(name, text)| {
                (format!("/etc/systemd/network/{name}"), text, 0o644)
            })
            .collect()
    } else if config.network == Network::NetworkManager {
        crate::netlink::networkmanager_files(&config.links)
            .into_iter()
            .map(|(name, text)| {
                (format!("{NM_CONNECTIONS}/{name}"), text, 0o600)
            })
            .collect()
    } else {
        Vec::new()
    };
    for (path, text, mode) in links {
        runner.write(&in_target(target, &path), &text, mode)?;
    }
    if let Some(proxy) = &config.proxy {
        let path = in_target(target, "/etc/environment");
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&crate::netlink::proxy_login_file(proxy));
        runner.write(&path, &text, 0o644)?;
        runner.write(
            &in_target(target, "/etc/systemd/system.conf.d/50-proxy.conf"),
            &crate::netlink::proxy_service_file(proxy),
            0o644
        )?;
    }
    if config.network == Network::NetworkManager {
        // The networks joined on the live system, with their passwords.
        for entry in std::fs::read_dir(NM_CONNECTIONS)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "nmconnection")
                && let Some(name) = path.file_name()
            {
                let to = in_target(target, NM_CONNECTIONS).join(name);
                runner.copy(&path, &to)?;
            }
        }
    }
    if networkd && wifi {
        runner.write(
            &in_target(target, "/etc/systemd/network/25-wireless.network"),
            WIRELESS_NETWORK,
            0o644
        )?;
        // Wi-Fi networks iwd already knows on the live system.
        for entry in std::fs::read_dir("/var/lib/iwd")
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let known = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "psk" | "open" | "8021x"));
            if known && let Some(name) = path.file_name() {
                let to = in_target(target, "/var/lib/iwd").join(name);
                runner.copy(&path, &to)?;
            }
        }
    }
    Ok(())
}

/// Creates a swap file of `gib` GiB in the new system and adds it to
/// `layout` (so to `/etc/fstab`): `/swap/swapfile` in the btrfs subvolume
/// mounted at `/swap`, else `/swapfile`.
fn make_swap_file(
    runner: &mut Runner,
    layout: &mut Layout,
    target: &Path,
    gib: u64
) -> Result<()> {
    runner.stage(&format!("Creating a {gib} GiB swap file"));
    let file = if layout.root_fstype == "btrfs" {
        let (_, mount) = disk::BTRFS_SWAP_SUBVOLUME;
        if !layout
            .filesystems
            .iter()
            .any(|f| f.mount == mount && f.fstype == "btrfs")
        {
            return Err(anyhow!(
                "a swap file on btrfs needs its own subvolume: create one \
                 (btrfs subvolume create <top>/@swap) and mount it at \
                 {}{mount}",
                target.display()
            ));
        }
        let file = format!("{mount}/swapfile");
        let path = in_target(target, &file).to_string_lossy().into_owned();
        // mkswapfile makes it NOCOW and uncompressed, as swap needs.
        runner.run(
            "btrfs",
            &[
                "filesystem",
                "mkswapfile",
                "--size",
                &format!("{gib}g"),
                &path
            ]
        )?;
        file
    } else {
        let file = "/swapfile".to_string();
        let path = in_target(target, &file).to_string_lossy().into_owned();
        // Written out rather than fallocated: XFS and F2FS refuse swap
        // files with holes or unwritten extents.
        runner.run(
            "dd",
            &[
                "if=/dev/zero",
                &format!("of={path}"),
                "bs=1M",
                &format!("count={}", gib.saturating_mul(1024)),
                "conv=fsync",
                "status=progress"
            ]
        )?;
        runner.run("chmod", &["600", &path])?;
        runner.run("mkswap", &[&path])?;
        file
    };
    layout.filesystems.push(disk::MountedFs {
        device: file,
        mount: "none".to_string(),
        fstype: "swap".to_string(),
        options: "defaults".to_string()
    });
    Ok(())
}

/// The kernel parameters to resume from the swap file `layout` ends with
/// (the filesystem it is on, and where on it), and the dracut module that
/// does, written into the new system.
fn set_up_hibernation(
    runner: &mut Runner,
    layout: &Layout,
    target: &Path
) -> Result<String> {
    // One mounted by hand is only known now.
    if layout.root_fstype == "f2fs" {
        return Err(anyhow!(crate::config::F2FS_HIBERNATION));
    }
    runner.stage("Setting up hibernation");
    let file = layout
        .filesystems
        .iter()
        .rfind(|f| f.fstype == "swap" && f.device.ends_with("/swapfile"))
        .map(|f| f.device.clone())
        .ok_or_else(|| anyhow!("hibernation needs a swap file"))?;
    let path = in_target(target, &file).to_string_lossy().into_owned();
    let (program, args) = if layout.root_fstype == "btrfs" {
        (
            "btrfs",
            vec!["inspect-internal", "map-swapfile", "-r", &path]
        )
    } else {
        ("filefrag", vec!["-s", "-b4096", "-e", &path])
    };
    let offset = if runner.dry_run() {
        runner.note(&format!(
            "would read where {file} starts with {program}: it follows \
             resume_offset="
        ));
        0
    } else {
        let output = Runner::query(program, &args)?;
        boot::swap_file_offset(&output).ok_or_else(|| {
            anyhow!("{program} did not say where {file} starts")
        })?
    };
    runner.write(
        &in_target(target, "/etc/dracut.conf.d/50-zoios-resume.conf"),
        "# zoios-installer: resume from hibernation.\nadd_dracutmodules+=\" \
         resume \"\n",
        0o644
    )?;
    // The filesystem the file is on: /swap's on btrfs, else the root.
    let device = layout
        .filesystems
        .iter()
        .find(|f| {
            f.fstype == "btrfs" && file.starts_with(&format!("{}/", f.mount))
        })
        .map_or(layout.root_device.as_str(), |f| f.device.as_str());
    Ok(format!("resume={device} resume_offset={offset}"))
}

/// Seals the LUKS volumes to the TPM2 (PCR 7) when the configuration
/// unlocks them with it. Done last, once the bootloader is in place: when
/// Secure Boot keys were enrolled during the installation PCR 7 will
/// measure them only from the next boot on, so the seal is made then, at
/// the first boot with Secure Boot on, by a unit using a one-time key file
/// kept on the encrypted root ([`crate::secureboot::first_boot_tpm2_unit`]).
fn seal_tpm2(
    runner: &mut Runner,
    layout: &Layout,
    credentials: &Credentials,
    target: &Path,
    secure_boot: crate::secureboot::Plan
) -> Result<()> {
    if layout.unlock != crate::config::Unlock::Tpm2 || layout.luks.is_empty() {
        return Ok(());
    }
    let passphrase = credentials
        .encryption_password
        .as_deref()
        .ok_or_else(|| anyhow!("disk encryption needs a passphrase"))?;
    runner.stage("Sealing the encrypted volumes to the TPM2");
    let devices: Vec<String> = layout
        .luks
        .iter()
        .map(|v| format!("/dev/disk/by-uuid/{}", v.uuid))
        .collect();
    if !secure_boot.changes_measurements() {
        for device in &devices {
            let mut args = vec!["--unlock-key-file=/dev/stdin"];
            args.extend_from_slice(crate::config::Unlock::Tpm2.enroll_args());
            args.push(device);
            runner.run_with_secret("systemd-cryptenroll", &args, passphrase)?;
        }
        return Ok(());
    }
    runner.note(
        "the TPM2 only measures the new Secure Boot keys from the next boot \
         on: the volumes are sealed to it at the first boot with Secure Boot \
         on (until then the passphrase unlocks them)"
    );
    let key_file = in_target(target, crate::secureboot::TPM2_ENROLL_KEY);
    let mut key = String::new();
    if !runner.dry_run() {
        let mut bytes = [0_u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))?;
        for byte in bytes {
            let _ = write!(key, "{byte:02x}");
        }
    }
    runner.write(&key_file, &key, 0o600)?;
    let key_file_str = key_file.to_string_lossy().into_owned();
    for device in &devices {
        runner.run_with_secret(
            "cryptsetup",
            &["luksAddKey", "--key-file=-", device, &key_file_str],
            passphrase
        )?;
    }
    let uuids: Vec<String> =
        layout.luks.iter().map(|v| v.uuid.clone()).collect();
    let unit = crate::secureboot::TPM2_ENROLL_UNIT;
    runner.write(
        &in_target(target, "/etc/systemd/system").join(unit),
        &crate::secureboot::first_boot_tpm2_unit(&uuids),
        0o644
    )?;
    runner.run(
        "systemctl",
        &[&format!("--root={}", target.display()), "enable", unit]
    )
}

/// Adds the registries the packages come from, and updates the package lists
/// of the live system.
///
/// # Errors
///
/// Returns an error if they cannot be updated.
pub(crate) fn sync_registries(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    zoi: &str
) -> Result<()> {
    for url in distro.registries.iter().chain(config.registries.iter()) {
        // Already added is fine.
        if let Err(e) = runner.run(zoi, &["sync", "add", url]) {
            runner.note(&format!("{e}"));
        }
    }
    runner.run(zoi, &["sync"])
}

/// What is done about Secure Boot on the machine `options` tells of.
fn secure_boot_plan(
    config: &InstallConfig,
    options: &Options
) -> crate::secureboot::Plan {
    crate::secureboot::Plan::new(
        config.secure_boot.as_ref(),
        if options.uefi {
            options.secure_boot
        } else {
            zoi_system::secure_boot::SecureBootState::Unsupported
        }
    )
}

/// What the packages of the new system depend on besides the configuration
/// and the disks, without the kernel command line.
pub(crate) fn extras(
    distro: &Distro,
    config: &InstallConfig,
    options: &Options
) -> Extras {
    Extras {
        detected_firmware: hardware::detect_firmware(distro),
        detected_drivers: hardware::detect_drivers(distro),
        wifi: hardware::has_wifi(),
        kernel_params: String::new(),
        secure_boot: secure_boot_plan(config, options)
    }
}

/// Sets up the disks as the configuration says.
pub(crate) fn set_up_disks(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    options: &Options
) -> Result<Layout> {
    let boot = config
        .bootloader
        .as_ref()
        .ok_or_else(|| anyhow!("no bootloader chosen"))?;
    match &config.disk {
        Some(DiskConfig::WholeDisk(whole)) => disk::set_up_whole_disk(
            runner,
            whole,
            options.uefi,
            boot.kind,
            credentials.encryption_password.as_deref(),
            config.has_swap_file(),
            &options.target
        ),
        Some(DiskConfig::Beside(beside)) => {
            let details =
                crate::beside::inspect(&beside.device, !runner.dry_run())?;
            crate::beside::set_up(
                runner,
                beside,
                &details,
                boot.kind,
                credentials.encryption_password.as_deref(),
                config.has_swap_file(),
                &distro.id,
                &options.target
            )
        }
        Some(DiskConfig::Manual(manual)) => {
            let details =
                crate::beside::inspect(&manual.device, !runner.dry_run())?;
            crate::manual::set_up(
                runner,
                manual,
                &details,
                credentials.encryption_password.as_deref(),
                config.has_swap_file(),
                &distro.id,
                &options.target
            )
        }
        Some(DiskConfig::PreMounted) => {
            runner.stage(&format!(
                "Using the filesystems mounted at {}",
                options.target.display()
            ));
            let layout = disk::read_mounted(&options.target)?;
            for fs in &layout.filesystems {
                runner.note(&format!(
                    "{} on {} ({})",
                    fs.device, fs.mount, fs.fstype
                ));
            }
            // Secure Boot turns unified kernel images on by itself.
            let uki = boot.uki
                || crate::secureboot::Plan::new(
                    config.secure_boot.as_ref(),
                    options.secure_boot
                )
                .signs();
            if let Some(problem) = disk::mounted_boot_problem(
                &layout,
                options.uefi,
                boot.kind,
                uki
            ) {
                return Err(anyhow!(
                    "{problem} (it is assembled at {})",
                    options.target.display()
                ));
            }
            Ok(layout)
        }
        None => Err(anyhow!("no disk configuration"))
    }
}

/// When `SELinux` (or `AppArmor`) is on only by default, not asked for in the
/// configuration, checks that its packages can be installed: from the synced
/// registries, or the offline package set. If one cannot (a registry that
/// does not carry it yet), returns a copy of `config` with the next choice
/// that can, after a warning; `None` otherwise.
///
/// # Errors
///
/// Returns an error if none of them can: only who asks for it gets a system
/// without access control.
pub(crate) fn defaulted_access_control_checked(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    zoi: &str,
    offline: Option<&str>
) -> Result<Option<InstallConfig>> {
    if config.access_control.is_some() || runner.dry_run() {
        return Ok(None);
    }
    let mut left_off = Vec::new();
    for choice in distro
        .access_controls()
        .into_iter()
        .filter(|choice| *choice != AccessControl::Off)
    {
        let packages = distro.feature(choice.name());
        let missing = packages
            .iter()
            .find(|p| !package_available(zoi, p, offline));
        if let Some(missing) = missing {
            left_off.push((choice, missing.clone()));
            continue;
        }
        for (other, missing) in &left_off {
            runner.warn(&format!(
                "{} is left off, {} is used instead: {missing} is not in the \
                 package registries; turn it on later with security({{ \
                 access_control = \"{}\" }}) in /etc/zoi/system.lua",
                other.label(),
                choice.label(),
                other.name()
            ));
        }
        return Ok((!left_off.is_empty()).then(|| {
            let mut config = config.clone();
            config.access_control = Some(choice);
            config
        }));
    }
    if left_off.is_empty() {
        return Ok(None);
    }
    let missing: Vec<String> = left_off
        .iter()
        .map(|(choice, missing)| format!("{} needs {missing}", choice.label()))
        .collect();
    Err(anyhow!(
        "no access control can be installed: {}, not among the packages to \
         install from. A system without any has to be asked for \
         (access_control: none). {UNCHANGED}",
        missing.join(", ")
    ))
}

/// What the fallback `kernel` is called in a message.
fn fallback_title(kernel: &crate::distro::Kernel) -> String {
    format!("The fallback kernel {}", kernel.name)
}

/// Leaves out the application groups, the privacy and security options, the
/// boot screen and the fallback kernel of `config` whose packages are not
/// `available`: the registries, or an offline package set, may not carry them
/// (yet). Returns the configuration without them, and what to tell about each;
/// `None` when there are none, or when not even the distribution's own packages
/// are found, as nothing is known about the others then.
pub(crate) fn without_unpublished(
    distro: &Distro,
    config: &InstallConfig,
    available: impl Fn(&str) -> bool
) -> Option<(InstallConfig, Vec<String>)> {
    let missing =
        |packages: &[String]| packages.iter().find(|p| !available(p)).cloned();
    let mut fewer = config.clone();
    let mut left_out = Vec::new();
    let mut tell = |title: &str, package: &str| {
        left_out.push(format!(
            "{title} is left out: {package} is not among the packages to \
             install from. It can be installed later, once it is"
        ));
    };
    for group in &distro.app_groups {
        if config.app_groups.contains(&group.name)
            && let Some(package) = missing(&group.packages)
        {
            fewer.app_groups.retain(|name| *name != group.name);
            tell(group.title(), &package);
        }
    }
    for option in config.hardening_chosen(distro) {
        if let Some(package) = missing(&option.packages) {
            fewer.hardening.retain(|name| *name != option.name);
            tell(option.title(), &package);
        }
    }
    if config.boot_screen.is_some()
        && let Some(screen) = config.boot_screen(distro)
        && let Some(package) = missing(&screen.packages)
    {
        fewer.boot_screen = None;
        tell(screen.title(), &package);
    }
    if let Some(kernel) = config.fallback_kernel(distro)
        && let Some(package) = missing(&kernel.packages)
    {
        fewer.fallback_kernel = Some(NO_FALLBACK.to_string());
        tell(&fallback_title(kernel), &package);
    }
    (!left_out.is_empty() && missing(&distro.base_packages).is_none())
        .then_some((fewer, left_out))
}

/// What an error before the disks are set up ends with.
const UNCHANGED: &str = "The disks were not changed";

/// Asks `zoi` whether `packages` can be installed in a new system, with all
/// they need: they resolve, and there is an archive of each, in its registry
/// or in the package set `offline`. Resolves as `zoi system distro build`
/// does, for an empty system. Returns why they cannot, or `None`.
///
/// # Errors
///
/// Returns an error if that could not be found out, which says nothing about
/// the packages: another time they may well be installed.
fn not_installable(
    runner: &mut Runner,
    zoi: &str,
    packages: &[String],
    offline: Option<&str>
) -> Result<Option<String>> {
    // The outcome with its code, on standard output.
    let mut args = vec!["--progress-fd", "1"];
    if let Some(dir) = offline {
        args.extend(["--archives", dir]);
    }
    args.extend(["download", "--deps", "--check", "--for", "zoios", "--"]);
    args.extend(packages.iter().map(String::as_str));
    let output = runner.ask(zoi, &args)?;
    if output.status.success() {
        return Ok(None);
    }
    let code = String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .filter_map(Line::parse)
        .find_map(|line| match line.event {
            Event::End { code, .. } => code,
            _ => None
        });
    let why = crate::security::reason(&String::from_utf8_lossy(&output.stderr));
    match code {
        Some(Code::NotPublished | Code::NotFound | Code::Dependencies) => {
            Ok(Some(why))
        }
        _ => Err(anyhow!(
            "could not check whether the packages can be installed: {why}. \
             {UNCHANGED}"
        ))
    }
}

/// A choice the system can be installed without.
#[derive(Clone, Copy)]
enum Optional {
    /// An application group.
    Group,
    /// A privacy and security option.
    Hardening,
    /// A boot screen other than the profile's.
    Screen,
    /// The fallback kernel.
    Fallback
}

/// Finds out what of `config` can be installed, before anything is erased:
/// `check` tells why the packages of a configuration cannot be, or `None`.
///
/// Returns `None` if all of it can. Else the application groups, the
/// privacy and security options, the boot screen chosen (for the
/// profile's) and the fallback kernel that cannot are left out, and with
/// `defaulted` (nobody asked for its access control) that is replaced by the
/// distribution's next; returned with what to tell about each.
///
/// # Errors
///
/// Returns an error if what is left cannot be installed either, also when
/// only a system without access control could be: that has to be asked for.
/// Also returns the first error of `check`: nothing is left out for what is
/// not known.
fn without_uninstallable(
    distro: &Distro,
    config: &InstallConfig,
    defaulted: bool,
    mut check: impl FnMut(&InstallConfig) -> Result<Option<String>>
) -> Result<Option<(InstallConfig, Vec<String>)>> {
    if check(config)?.is_none() {
        return Ok(None);
    }
    let mut fewer = config.clone();
    fewer.app_groups.clear();
    fewer.hardening.clear();
    // One without packages, the boot's messages, is no reason.
    let screen = config
        .boot_screen(distro)
        .filter(|s| config.boot_screen.is_some() && !s.packages.is_empty());
    if screen.is_some() {
        fewer.boot_screen = None;
    }
    let fallback = config.fallback_kernel(distro);
    if fallback.is_some() {
        fewer.fallback_kernel = Some(NO_FALLBACK.to_string());
    }
    let fallback_title = fallback.map(fallback_title).unwrap_or_default();
    let mut left_out = Vec::new();
    if let Some(first) = check(&fewer)? {
        let current = config.access_control(distro);
        let others = distro
            .access_controls()
            .into_iter()
            .skip_while(|choice| *choice != current)
            .skip(1)
            .filter(|choice| defaulted && *choice != AccessControl::Off);
        let mut next = None;
        for choice in others {
            fewer.access_control = Some(choice);
            if check(&fewer)?.is_none() {
                next = Some(choice);
                break;
            }
        }
        let Some(next) = next else {
            return Err(anyhow!(
                "the packages cannot be installed: {first}. {UNCHANGED}"
            ));
        };
        left_out.push(format!(
            "{} is left off, {} is used instead: {first}. It can be turned on \
             later with security({{ access_control = \"{}\" }}) in \
             /etc/zoi/system.lua",
            current.label(),
            next.label(),
            current.name()
        ));
    }
    // One after the other, each with those before it.
    let groups = distro
        .app_groups
        .iter()
        .filter(|group| config.app_groups.contains(&group.name))
        .map(|group| (Optional::Group, &group.name, group.title()));
    let options = config
        .hardening_chosen(distro)
        .map(|option| (Optional::Hardening, &option.name, option.title()));
    let screen =
        screen.map(|screen| (Optional::Screen, &screen.name, screen.title()));
    let fallback = fallback
        .map(|k| (Optional::Fallback, &k.name, fallback_title.as_str()));
    for (kind, name, title) in fallback
        .into_iter()
        .chain(screen)
        .chain(groups)
        .chain(options)
    {
        let mut more = fewer.clone();
        match kind {
            Optional::Group => more.app_groups.push(name.clone()),
            Optional::Hardening => more.hardening.push(name.clone()),
            Optional::Screen => more.boot_screen = Some(name.clone()),
            Optional::Fallback => more.fallback_kernel = Some(name.clone())
        }
        match check(&more)? {
            None => fewer = more,
            Some(why) => left_out.push(format!(
                "{title} is left out: {why}. It can be installed later, once \
                 that is solved"
            ))
        }
    }
    Ok(Some((fewer, left_out)))
}

/// Warns of the services in `added` that are not `enabled` in the new
/// system.
fn warn_of_services(
    runner: &mut Runner,
    added: &[String],
    enabled: impl Fn(&str) -> bool
) {
    for unit in added.iter().filter(|unit| !enabled(unit)) {
        runner.warn(&format!(
            "the service {unit} could not be enabled: install the package it \
             comes with, or remove it from services in /etc/zoi/system.lua"
        ));
    }
}

/// Makes the EFI system partitions of a mirror's other disks copies of the
/// first, as the new system's Zoi does from then on.
fn copy_esp(runner: &mut Runner, layout: &Layout, target: &Path) {
    if layout.esp_copies.is_empty() {
        return;
    }
    runner.stage("Copying the EFI system partition to the other disks");
    for copy in &layout.esp_copies {
        runner.note(&copy.device);
    }
    if runner.dry_run() {
        return;
    }
    let boot = zoi_system::kernel::configured_boot(target);
    for problem in
        zoi_system::esp_copies::sync(target, boot.bootloader.as_ref())
    {
        runner.warn(&problem);
    }
}

/// Gives every file of the new system its `SELinux` label, when it starts
/// with `SELinux`: also those written after its packages were installed. If
/// that fails, its first start does it.
fn label_files(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    target: &Path
) {
    if config.access_control(distro) != AccessControl::Selinux {
        return;
    }
    runner.stage("Labelling the files for SELinux");
    if runner.dry_run() {
        return;
    }
    if let Err(e) = zoi_system::security::label_every_file(target) {
        runner.note(&format!(
            "{e:#}. The first start of the new system labels them, and starts \
             it once more"
        ));
        if let Err(e) =
            runner.write(&in_target(target, "/.autorelabel"), "", 0o644)
        {
            runner.note(&format!("{e:#}"));
        }
    }
}

/// Takes the first snapshot of the finished system, unless the
/// configuration wants none taken by itself. The system starts without it
/// as well, so a failure is only a warning.
fn take_first_snapshot(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    layout: &Layout,
    target: &Path
) {
    if !has_snapshots(layout) || config.snapshots == Some(SnapshotPolicy::Off) {
        return;
    }
    runner.stage("Taking a snapshot of the new system");
    if runner.dry_run() {
        return;
    }
    let taken = zoi_system::snapshot::snapshot_installed(
        &zoi_system::snapshot::SystemRunner,
        target,
        "after installation"
    );
    match taken {
        Ok(info) => {
            runner.note(&format!("it is snapshot {}", info.number));
            // Written after the files were labelled.
            if config.access_control(distro) == AccessControl::Selinux
                && let Err(e) =
                    zoi_system::security::label_snapshot_records(target)
            {
                runner.note(&format!("{e:#}"));
            }
        }
        Err(e) => {
            runner.warn(&format!("the first snapshot was not taken: {e:#}"));
        }
    }
}

/// Whether `package` (`@repo/name`, or `@repo/name:sub`) can be installed:
/// `zoi show` finds it in the synced registries, or, with `offline` (a
/// package set's directory), the set has an archive of it.
pub(crate) fn package_available(
    zoi: &str,
    package: &str,
    offline: Option<&str>
) -> bool {
    let Some(dir) = offline else {
        return Runner::query(zoi, &["show", package]).is_ok();
    };
    let name = package.rsplit('/').next().unwrap_or(package);
    let prefix = format!("{}-", name.split(':').next().unwrap_or(name));
    ["archives", ""].iter().any(|sub| {
        std::fs::read_dir(Path::new(dir).join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    })
}

/// Installs the system `config` describes. Returns the recovery key it made
/// for the encrypted disks, if `config` asks for one, to be shown once. When
/// it fails, the configuration's `error_commands` run first.
///
/// # Errors
///
/// Returns an error if the configuration has problems or a step fails; the
/// target is left mounted to look at.
pub fn install(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    options: &Options
) -> Result<Option<String>> {
    if let Some(server) = config
        .log_server
        .as_deref()
        .filter(|s| crate::remote_log::valid_server(s))
    {
        runner.log_to(server);
    }
    if let Some(proxy) = &config.proxy {
        runner.set_environment(crate::netlink::proxy_environment(proxy));
    }
    let result = install_steps(runner, distro, config, credentials, options);
    if let Err(e) = &result {
        let error = format!("{e:#}");
        runner.log(&format!("the installation stopped: {error}"));
        run_error_commands(runner, config, &error);
    }
    result
}

/// The steps of [`install`].
fn install_steps(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    options: &Options
) -> Result<Option<String>> {
    let problems = config.problems(credentials, distro, options.uefi);
    if !problems.is_empty() {
        return Err(anyhow!(
            "the configuration is not complete:\n  {}",
            problems.join("\n  ")
        ));
    }
    if !runner.dry_run() && !zoi_core::utils::is_effective_root() {
        return Err(anyhow!("installing needs root"));
    }
    let mut boot = config
        .bootloader
        .clone()
        .ok_or_else(|| anyhow!("no bootloader chosen"))?;
    let secure_boot = secure_boot_plan(config, options);
    // Under Secure Boot systemd-boot boots signed unified kernel images
    // only: an entry with a separate initramfs would boot unverified.
    if secure_boot.signs()
        && boot.kind == crate::config::Bootloader::SystemdBoot
    {
        boot.uki = true;
    }
    let target = options.target.clone();
    let target_str = target.to_string_lossy().into_owned();
    let zoi = options.zoi.as_str();
    runner.log(&format!(
        "zoios-installer {} installing {} into {target_str}",
        env!("CARGO_PKG_VERSION"),
        distro.name
    ));

    if let Some(found) = &options.security {
        for line in found.lines() {
            runner.log(&format!("   {line}"));
        }
    }

    run_pre_commands(runner, config)?;
    // Read before anything is erased.
    let certificate = config
        .recovery_key_certificate
        .as_deref()
        .filter(|_| config.encrypts())
        .map(|source| {
            crate::recovery::certificate_through(
                source,
                config.proxy.as_deref()
            )
        })
        .transpose()?;
    crate::netdisk::attach(
        runner,
        &config.network_disks,
        config.iscsi_initiator.as_deref(),
        credentials.network_disk_password.as_deref()
    )?;

    // Offline, the package set brings the registries (verified by Zoi when
    // the build opens it) and the archives: the network is never used.
    let offline = if let Some(spec) = &config.offline_packages {
        runner.stage("Using the offline package set");
        let dir = crate::offline::resolve(runner, spec)?;
        runner.note(&format!(
            "installing offline from {}; the network is not used",
            dir.display()
        ));
        Some(dir.to_string_lossy().into_owned())
    } else {
        runner.stage("Syncing the package registries");
        sync_registries(runner, distro, config, zoi)?;
        None
    };
    let defaulted = config.access_control.is_none();
    let checked = defaulted_access_control_checked(
        runner,
        distro,
        config,
        zoi,
        offline.as_deref()
    )?;
    let config = checked.as_ref().unwrap_or(config);
    // Nothing was synced in a dry run.
    let fewer = if runner.dry_run() {
        None
    } else {
        without_unpublished(distro, config, |package| {
            package_available(zoi, package, offline.as_deref())
        })
    };
    let config = fewer.as_ref().map_or(config, |(fewer, left_out)| {
        for what in left_out {
            runner.warn(what);
        }
        fewer
    });
    // The registries can offer what has no archive yet: found out now, not
    // by the build once the disks are erased.
    runner.stage("Checking that all packages can be installed");
    let fewer = if runner.dry_run() {
        None
    } else {
        // What setting the disks up would make, without doing it. If that
        // fails, only the disks' tools are not checked.
        let layout = set_up_disks(
            &mut Runner::silent_dry_run(),
            distro,
            config,
            credentials,
            options
        )
        .unwrap_or_default();
        without_uninstallable(distro, config, defaulted, |config| {
            let packages = system_lua::packages(
                config,
                distro,
                &layout,
                &extras(distro, config, options)
            );
            not_installable(runner, zoi, &packages, offline.as_deref())
        })?
    };
    let config = fewer.as_ref().map_or(config, |(fewer, left_out)| {
        for what in left_out {
            runner.warn(what);
        }
        fewer
    });
    match config
        .disk
        .as_ref()
        .and_then(DiskConfig::layout)
        .map(|d| d.filesystem)
    {
        Some(Filesystem::Zfs) => {
            crate::zfs::prepare(runner, distro, zoi, offline.as_deref())?;
        }
        Some(Filesystem::Stratis) => {
            crate::stratis::prepare(runner, distro, zoi, offline.as_deref())?;
        }
        _ => {}
    }

    if !runner.dry_run() {
        std::fs::create_dir_all(&target)?;
    }
    let mut layout =
        set_up_disks(runner, distro, config, credentials, options)?;
    if let Some(gib) = config.swap_file_gib(hardware::memory_kib()) {
        make_swap_file(runner, &mut layout, &target, gib)?;
    }
    let resume = if config.hibernate {
        set_up_hibernation(runner, &layout, &target)?
    } else {
        String::new()
    };

    let extras = Extras {
        // The profile's parameters (a desktop's quiet boot with a splash)
        // after the ones the disks need, then the swap's.
        kernel_params: boot::with_swap_params(
            &boot::with_chosen_params(
                format!("{} {resume}", boot::kernel_params(&layout)).trim_end(),
                config,
                distro
            ),
            config.swap
        ),
        ..extras(distro, config, options)
    };
    runner.stage("Writing the system configuration");
    let lua = system_lua::render(config, credentials, distro, &layout, &extras);
    let system_lua = in_target(&target, "/etc/zoi/system.lua");
    // It holds password hashes.
    runner.write(&system_lua, &lua, 0o600)?;
    let saved = in_target(&target, "/etc/zoios-installer").join(CONFIG_FILE);
    // Its commands may hold a token.
    let kept = crate::diskname::stable(config);
    runner.write(&saved, &serde_json::to_string_pretty(&kept)?, 0o600)?;
    seed_files(runner, config, &target, extras.wifi)?;
    if layout.root_fstype == "zfs" {
        crate::zfs::copy_host_id(runner, &target)?;
    }
    if let Some(conf) = dracut_unlock_conf(layout.unlock) {
        runner.write(
            &in_target(&target, "/etc/dracut.conf.d/50-zoios-luks-unlock.conf"),
            &conf,
            0o644
        )?;
    }

    runner.stage(&format!("Installing {}", distro.name));
    let system_lua_str = system_lua.to_string_lossy();
    // A security problem without a fix yet must not end the installation half
    // way: the first update brings the fix.
    let mut build = vec!["--yes", "--accept-advisory", "all"];
    if let Some(dir) = &offline {
        build.extend(["--archives", dir.as_str()]);
    }
    build.extend([
        "system",
        "distro",
        "build",
        "--target",
        &target_str,
        "--config",
        &system_lua_str
    ]);
    // Those of the distribution have to work; one the user added is not
    // worth losing the installation over.
    let added = system_lua::added_services(config, distro, &layout, &extras);
    for unit in &added {
        build.extend(["--optional-service", unit.as_str()]);
    }
    runner.run(zoi, &build)?;
    if !runner.dry_run() {
        let root = format!("--root={target_str}");
        warn_of_services(runner, &added, |unit| {
            Runner::query("systemctl", &[&root, "is-enabled", unit]).is_ok()
        });
    }

    if let Some(conf) = &layout.md_conf {
        // After the build: mdadm's package brings a commented example.
        runner.write(
            &in_target(&target, "/etc/mdadm.conf"),
            &format!("# zoios-installer: the RAID arrays.\n{conf}"),
            0o644
        )?;
    }
    if let Some(crypttab) = &layout.crypttab {
        runner.write(
            &in_target(&target, "/etc/crypttab"),
            &format!(
                "# zoios-installer: swap gets a new random key at each \
                 start.\n{crypttab}"
            ),
            0o600
        )?;
    }
    if let Some(spec) = &config.drivers {
        crate::drivers::install(runner, spec, &target)?;
    }
    add_users_to_groups(runner, config, distro, &target)?;
    set_snapshot_policy(runner, config, &layout, &target)?;
    crate::autologin::set_up(runner, distro, config, &target)?;
    crate::netdisk::set_up(runner, config, credentials, &target)?;
    set_up_ufw(runner, distro, config, zoi, &target)?;
    crate::domain::join(runner, distro, config, credentials, zoi, &target)?;

    // Keys first, then everything signed with them as the bootloader is
    // installed, then the keys into the firmware, and only then the TPM2
    // seal: PCR 7 measures the keys.
    if config.secure_boot.is_some() {
        runner.note(&format!(
            "Secure Boot ({}): {}",
            options.secure_boot.label(),
            secure_boot.describe(options.secure_boot)
        ));
    }
    let signing =
        crate::secureboot::set_up_keys(runner, zoi, &target, secure_boot)?;
    // The kernel command line as the installed system's pipeline makes it:
    // with the security({...}) parameters (SELinux, lockdown).
    let cmdline = if runner.dry_run() {
        extras.kernel_params.clone()
    } else {
        zoi_system::kernel::configured_boot(&target).cmdline
    };
    boot::install(
        runner,
        zoi,
        &target,
        &boot,
        &layout,
        distro,
        &cmdline,
        options.uefi,
        signing.as_ref(),
        secure_boot == crate::secureboot::Plan::Shim,
        distro
            .profile(&config.profile)
            .is_some_and(crate::distro::Profile::hides_boot_menu)
    )?;
    crate::secureboot::enroll_keys(
        runner,
        zoi,
        &target,
        secure_boot,
        config.secure_boot.as_ref()
    );
    crate::secureboot::import_into_shim(
        runner,
        zoi,
        &target,
        secure_boot,
        credentials.mok_password.as_deref()
    );
    seal_tpm2(runner, &layout, credentials, &target, secure_boot)?;

    // Late: the key exists only in this process until it is shown. Before
    // the custom commands, which can send a company's copy to it.
    let recovery_key = crate::recovery::set_up(
        runner,
        config,
        credentials,
        &layout,
        certificate.as_ref(),
        &target
    )?;

    run_custom_commands(runner, zoi, config, &target)?;
    crate::first_boot::set_up(runner, distro, config, &target)?;

    copy_esp(runner, &layout, &target);
    // After the commands of the configuration, which do not need the key.
    crate::tailscale::set_up(runner, config, credentials, &layout, &target)?;

    if let Some(log) = runner.log_path().map(Path::to_path_buf) {
        let to = in_target(&target, "/var/log/zoios-installer/install.log");
        runner.copy(&log, &to)?;
    }
    label_files(runner, distro, config, &target);
    take_first_snapshot(runner, distro, config, &layout, &target);
    runner.stage(&format!("{} is installed", distro.name));
    Ok(recovery_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{StaticNetwork, Swap};

    #[test]
    fn an_offline_set_has_a_package_when_it_has_its_archive() {
        let set = tempfile::tempdir().expect("temporary directory");
        let archives = set.path().join("archives");
        std::fs::create_dir(&archives).expect("archives directory");
        std::fs::write(archives.join("apparmor-5.0.2-1-linux-amd64.zpa"), b"")
            .expect("archive");
        let dir = set.path().to_string_lossy().into_owned();
        assert!(package_available("zoi", "@core/apparmor", Some(&dir)));
        assert!(package_available(
            "zoi",
            "@core/apparmor:profiles",
            Some(&dir)
        ));
        assert!(!package_available("zoi", "@core/sbctl", Some(&dir)));
    }

    #[test]
    fn what_is_not_published_yet_is_left_out() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.toggle_app_group("graphics");
        config.toggle_app_group("virtualization");
        config.toggle_hardening("devices");
        config.toggle_hardening("virus-scan");
        let new = [
            "@main/example/apps:virtualization",
            "@main/clamav:desktop-scan"
        ];
        let (fewer, left_out) =
            without_unpublished(&distro, &config, |p| !new.contains(&p))
                .expect("two are missing");
        assert_eq!(fewer.app_groups, ["graphics"]);
        // An option without packages needs none.
        assert_eq!(fewer.hardening, ["devices"]);
        assert_eq!(left_out.len(), 2);
        let told = left_out.join("\n");
        assert!(told.contains("Virtual machines is left out"), "{told}");
        assert!(told.contains("@main/clamav:desktop-scan"), "{told}");
        let units = system_lua::services(
            &fewer,
            &distro,
            &Layout::default(),
            &Extras::default()
        );
        assert!(!units.iter().any(|u| u.starts_with("virt")), "{units:?}");

        let screen = "@main/bootvine:boot-screen";
        config.choose_boot_screen(&distro, "bootvine");
        let (fewer, left_out) =
            without_unpublished(&distro, &config, |p| p != screen)
                .expect("the boot screen is missing");
        assert_eq!(fewer.boot_screen, None, "the profile's");
        assert_eq!(fewer.app_groups, config.app_groups);
        assert!(left_out.join("").contains("Bootvine is left out"));

        assert!(without_unpublished(&distro, &config, |_| true).is_none());
        // Without package lists, nothing is known about these either.
        assert!(without_unpublished(&distro, &config, |_| false).is_none());
    }

    /// Whether the packages of `config`, none of which may be in `missing`,
    /// can be installed.
    fn check_without(
        distro: &Distro,
        config: &InstallConfig,
        missing: &[&str]
    ) -> Option<String> {
        system_lua::packages(
            config,
            distro,
            &Layout::default(),
            &Extras::default()
        )
        .iter()
        .find(|p| missing.contains(&p.as_str()))
        .map(|p| format!("There is no archive of {p}"))
    }

    #[test]
    fn only_what_is_optional_is_left_out_without_an_archive() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.toggle_app_group("graphics");
        config.toggle_app_group("virtualization");
        config.toggle_hardening("devices");
        config.toggle_hardening("virus-scan");
        let find = |config: &InstallConfig, defaulted, missing: &[&str]| {
            without_uninstallable(&distro, config, defaulted, |config| {
                Ok(check_without(&distro, config, missing))
            })
        };
        assert!(find(&config, true, &[]).expect("all").is_none());

        let missing = [
            "@main/example/apps:virtualization",
            "@main/clamav:desktop-scan"
        ];
        let (fewer, left_out) = find(&config, true, &missing)
            .expect("the rest")
            .expect("two are missing");
        assert_eq!(fewer.app_groups, ["graphics"]);
        assert_eq!(fewer.hardening, ["devices"]);
        assert_eq!(fewer.access_control, config.access_control);
        assert_eq!(left_out.len(), 2, "{left_out:?}");

        // Another boot screen gives way to the profile's.
        config.choose_boot_screen(&distro, "bootvine");
        let (fewer, left_out) =
            find(&config, true, &["@main/bootvine:boot-screen"])
                .expect("the rest")
                .expect("the boot screen is missing");
        assert_eq!(fewer.boot_screen, None);
        assert_eq!(fewer.app_groups, config.app_groups);
        assert_eq!(left_out.len(), 1, "{left_out:?}");
        let (fewer, _) = find(&config, true, &missing)
            .expect("the rest")
            .expect("two are missing");
        assert_eq!(fewer.boot_screen.as_deref(), Some("bootvine"));
        // The boot's messages need no package, unlike the profile's screen.
        config.choose_boot_screen(&distro, "none");
        let theme = "@main/example/plymouth-theme";
        assert!(find(&config, true, &[theme]).expect("none").is_none());
        config.boot_screen = None;

        // A default gives way, a choice does not.
        let selinux = distro.feature("selinux");
        let selinux: Vec<&str> = selinux.iter().map(String::as_str).collect();
        let (fewer, left_out) = find(&config, true, &selinux)
            .expect("the next")
            .expect("another");
        assert_eq!(fewer.access_control, Some(AccessControl::Apparmor));
        assert_eq!(fewer.app_groups, ["graphics", "virtualization"]);
        assert_eq!(left_out.len(), 1, "{left_out:?}");
        config.access_control = Some(AccessControl::Selinux);
        assert!(find(&config, false, &selinux).is_err());
        config.access_control = None;

        // No system without access control that nobody asked for.
        let apparmor = distro.feature("apparmor");
        let both: Vec<&str> =
            apparmor.iter().map(String::as_str).chain(selinux).collect();
        let error = find(&config, true, &both).expect_err("neither");
        assert!(error.to_string().contains(UNCHANGED), "{error}");
        config.access_control = Some(AccessControl::Off);
        assert!(find(&config, false, &both).expect("chosen").is_none());
        config.access_control = None;

        let base = distro.base_packages.first().expect("a base package");
        let error = find(&config, true, &[base.as_str()])
            .expect_err("needed")
            .to_string();
        assert!(error.contains(base.as_str()), "{error}");
        assert!(error.contains(UNCHANGED), "{error}");
    }

    /// What failed for a passing reason says nothing about the options.
    #[test]
    fn nothing_is_left_out_when_the_check_itself_fails() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.toggle_app_group("graphics");
        // At once, and once options are tried one by one.
        for works in 0..3 {
            let mut asked = 0;
            let error = without_uninstallable(&distro, &config, true, |_| {
                asked += 1;
                if asked > works {
                    return Err(anyhow!("no answer"));
                }
                Ok((asked == 1).then(|| "There is no archive".to_string()))
            })
            .expect_err("not known");
            assert_eq!(error.to_string(), "no answer");
            assert_eq!(asked, works + 1);
        }
    }

    /// The older check, of the packages' recipes.
    #[test]
    fn a_default_never_ends_without_access_control() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let set = tempfile::tempdir().expect("tempdir");
        let dir = set.path().to_string_lossy().into_owned();
        let check = |config: &InstallConfig| {
            let mut runner = Runner::silent();
            let checked = defaulted_access_control_checked(
                &mut runner,
                &distro,
                config,
                "zoi",
                Some(&dir)
            );
            (checked, runner.warnings().len())
        };
        let publish = |feature: &str| {
            for package in distro.feature(feature) {
                let name = package.rsplit('/').next().unwrap_or_default();
                let name = name.split(':').next().unwrap_or_default();
                std::fs::write(set.path().join(format!("{name}-1.zpa")), "")
                    .expect("archive");
            }
        };

        let error = check(&config).0.expect_err("neither").to_string();
        assert!(error.contains(UNCHANGED), "{error}");
        config.access_control = Some(AccessControl::Off);
        assert!(check(&config).0.expect("chosen").is_none());
        config.access_control = None;

        publish("apparmor");
        let (checked, warnings) = check(&config);
        let next = checked.expect("the next").expect("another");
        assert_eq!(next.access_control, Some(AccessControl::Apparmor));
        assert_eq!(warnings, 1);

        publish("selinux");
        let (checked, warnings) = check(&config);
        assert!(checked.expect("the default").is_none());
        assert_eq!(warnings, 0);
    }

    #[cfg(unix)]
    #[test]
    fn zoi_says_why_packages_cannot_be_installed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let zoi = dir.path().join("zoi");
        std::fs::write(
            &zoi,
            r#"#!/bin/sh
fail() {
    echo "{\"event\":\"end\",\"ok\":false,\"changed\":\"no\",\"code\":\"$1\"}"
    echo "Error: $2" >&2
    exit 1
}
case "$*" in
'--progress-fd 1 --archives /set download --deps --check --for zoios -- @a/good') ;;
*@a/new) fail not-published 'There is no archive of new' ;;
*@a/gone) fail not-found 'no gone' ;;
*@a/broken) fail dependencies 'needs gone' ;;
*@a/unsynced) fail failed 'not synced' ;;
*@a/silent) fail download 'no answer. Try again later' ;;
*) echo 'Error: killed' >&2; exit 1 ;;
esac
"#
        )
        .expect("script");
        std::fs::set_permissions(&zoi, PermissionsExt::from_mode(0o755))
            .expect("mode");
        let ask = |zoi: &str, package: &str| {
            not_installable(
                &mut Runner::silent(),
                zoi,
                &[package.to_string()],
                Some("/set")
            )
        };
        let zoi = zoi.to_string_lossy();
        assert_eq!(ask(&zoi, "@a/good").expect("good"), None);
        for (package, why) in [
            ("@a/new", "There is no archive of new"),
            ("@a/gone", "no gone"),
            ("@a/broken", "needs gone")
        ] {
            assert_eq!(
                ask(&zoi, package).expect("known").as_deref(),
                Some(why)
            );
        }
        for (package, why) in [
            ("@a/unsynced", "not synced"),
            ("@a/silent", "Try again later"),
            ("@a/other", "killed")
        ] {
            let error = ask(&zoi, package).expect_err("unknown").to_string();
            assert!(error.contains(why), "{error}");
            assert!(error.contains(UNCHANGED), "{error}");
        }
        assert!(ask("/nonexistent/zoi", "@a/good").is_err());
    }

    #[test]
    fn a_service_that_is_not_enabled_is_told_at_the_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(false, Some(dir.path()));
        let added = ["good.service", "shhd.service"].map(String::from);
        warn_of_services(&mut runner, &added, |unit| unit == "good.service");
        let warnings = runner.warnings().join("\n");
        assert_eq!(runner.warnings().len(), 1, "{warnings}");
        assert!(warnings.contains("shhd.service"), "{warnings}");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(log.contains("Warning: the service shhd.service"), "{log}");
    }

    #[test]
    fn a_fixed_address_becomes_a_networkd_file() {
        let net = StaticNetwork {
            interface: "enp1s0".to_string(),
            address: "192.168.1.15/24".to_string(),
            gateway: Some("192.168.1.1".to_string()),
            dns: vec!["9.9.9.9".to_string()]
        };
        assert_eq!(
            static_network_file(&net),
            concat!(
                "[Match]\nName=enp1s0\n\n[Network]\n",
                "Address=192.168.1.15/24\nGateway=192.168.1.1\n",
                "DNS=9.9.9.9\n"
            )
        );
    }

    #[test]
    fn only_groups_nothing_created_are_missing() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        for (name, groups) in
            [("a", ["video", "devs"]), ("b", ["devs", "audio"])]
        {
            config.users.push(crate::config::User {
                name: name.to_string(),
                sudo: false,
                shell: None,
                groups: groups.map(String::from).to_vec(),
                ..Default::default()
            });
        }
        let group = "root:x:0:\nvideo:x:985:\naudio:x:984:\n";
        assert_eq!(missing_groups(&config, &distro, group), ["devs"]);
        // Those a privacy and security option adds the users to, too.
        config.choose_profile(&distro, "plasma");
        config.toggle_hardening("sandbox");
        assert_eq!(
            missing_groups(&config, &distro, group),
            ["devs", "firejail"]
        );
    }

    #[test]
    fn tpm2_and_fido2_ask_dracut_for_their_modules() {
        use crate::config::Unlock;
        assert_eq!(dracut_unlock_conf(Unlock::Passphrase), None);
        let tpm2 = dracut_unlock_conf(Unlock::Tpm2).expect("tpm2");
        assert!(
            tpm2.contains(
                "add_dracutmodules+=\" systemd-cryptsetup tpm2-tss \""
            ),
            "{tpm2}"
        );
        let fido2 = dracut_unlock_conf(Unlock::Fido2).expect("fido2");
        assert!(fido2.contains(" fido2 "), "{fido2}");
        // The installed system gets the libraries systemd dlopens.
        let distro = Distro::example();
        let config = InstallConfig::defaults(&distro);
        let layout = Layout {
            unlock: Unlock::Tpm2,
            ..Default::default()
        };
        let packages = crate::system_lua::packages(
            &config,
            &distro,
            &layout,
            &crate::system_lua::Extras::default()
        );
        for wanted in ["@core/tpm2-tss", "@core/tpm2-tools"] {
            assert!(packages.contains(&wanted.to_string()), "{packages:?}");
        }
    }

    #[test]
    fn md_uuids_are_read_from_mdadm() {
        let detail =
            "MD_LEVEL=raid1\nMD_DEVICES=2\nMD_UUID=1a2b:3c4d:5e6f:7a8b\n";
        assert_eq!(
            disk::md_uuid(detail).as_deref(),
            Some("1a2b:3c4d:5e6f:7a8b")
        );
        assert_eq!(disk::md_uuid("MD_LEVEL=raid1\n"), None);
    }

    #[test]
    fn the_snapshot_policy_is_merged_into_zois_config() {
        let text = with_snapshot_policy(
            "max_delta_steps: 3\nsnapshots: off\n",
            SnapshotPolicy::Auto
        )
        .expect("merges");
        let read: serde_yaml::Value =
            serde_yaml::from_str(&text).expect("yaml");
        assert_eq!(
            read.get("snapshots").and_then(serde_yaml::Value::as_str),
            Some("auto")
        );
        assert_eq!(
            read.get("max_delta_steps")
                .and_then(serde_yaml::Value::as_u64),
            Some(3)
        );
        let fresh = with_snapshot_policy("", SnapshotPolicy::ApplyOnly)
            .expect("new file");
        assert_eq!(fresh.trim(), "snapshots: apply-only");
        assert!(with_snapshot_policy("- a list", SnapshotPolicy::Off).is_err());
    }

    /// A dry run of a whole installation changes nothing and needs no root.
    #[test]
    fn a_dry_run_shows_the_whole_installation() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Ext4,
            separate_home: false,
            root_size_gib: 40,
            encrypt: false,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::Grub,
            removable: false,
            timeout: None,
            uki: false
        });
        config.swap = Swap::ZramAndFile;
        config.swap_size_gib = Some(2);
        config.hibernate = true;
        config.firewall = Firewall::Ufw;
        config.profile = "server".to_string();
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("mnt");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: target.clone(),
                zoi: "zoi".to_string(),
                uefi: false,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect("dry run");
        assert!(!target.exists(), "a dry run creates nothing");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        for step in [
            "$ wipefs --all /dev/vdz",
            "mkfs.ext4 -F -L root /dev/vdz2",
            "system distro build --target",
            "grub-install --target=i386-pc /dev/vdz",
            "etc/systemd/zram-generator.conf",
            "/mnt/swapfile bs=1M count=2048",
            "mkswap ",
            "etc/zoi/system.lua (600)",
            "etc/zoios-installer/zoios-install.json (600)",
            "etc/dracut.conf.d/50-zoios-resume.conf",
            "/etc/ufw/ufw.conf && ufw allow 22/tcp"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
    }

    /// Offline, nothing is synced and the build installs from the set.
    #[test]
    fn a_dry_run_installs_offline_from_a_package_set() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Ext4,
            separate_home: false,
            root_size_gib: 40,
            encrypt: false,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::Grub,
            removable: false,
            timeout: None,
            uki: false
        });
        config.offline_packages = Some("LABEL=ZOIOS-PKGS/set".to_string());
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: false,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        for step in [
            "Using the offline package set",
            "would mount the volume labelled ZOIOS-PKGS",
            "$ zoi --yes --accept-advisory all --archives \
             /run/zoios-installer/pkgs/ZOIOS-PKGS/set system distro build \
             --target"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("$ zoi sync"), "no network\n{log}");
    }

    /// LVM on LUKS: one physical volume in the LUKS volume, and the root
    /// logical volume activated early. The TPM2 is enrolled too.
    #[test]
    fn a_dry_run_puts_lvm_in_luks() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Xfs,
            separate_home: true,
            root_size_gib: 30,
            encrypt: true,
            compress: true,
            lvm: true,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Tpm2,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::SystemdBoot,
            removable: false,
            timeout: None,
            uki: true
        });
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            encryption_password: Some("secret".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: true,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        for step in [
            "luksFormat --type luks2 --batch-mode --key-file=- /dev/vdz2",
            "open --key-file=- /dev/vdz2 cryptlvm",
            "/dev/vdz2 is sealed to the TPM2 at the end of the installation",
            "systemd-cryptenroll --unlock-key-file=/dev/stdin \
             --tpm2-device=auto --tpm2-pcrs=7 '/dev/disk/by-uuid/<UUID of \
             /dev/vdz2>'",
            "rd.luks.options=<UUID of /dev/vdz2>=tpm2-device=auto",
            "etc/dracut.conf.d/50-zoios-luks-unlock.conf (644)",
            "pvcreate --yes /dev/mapper/cryptlvm",
            "ukify build '--linux=/boot/<kernel>'",
            "EFI/Linux/zoios-<version>.efi",
            "vgcreate --yes zoios /dev/mapper/cryptlvm",
            "lvcreate --yes -L 30G -n root zoios",
            "lvcreate --yes -l 100%FREE -n home zoios",
            "mkfs.xfs -f -L root /dev/zoios/root",
            "mkfs.xfs -f -L home /dev/zoios/home",
            "rd.lvm.lv=zoios/root root=/dev/zoios/root"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        // Sealed once the bootloader is in place.
        assert!(log.find("bootctl") < log.find("systemd-cryptenroll"));
    }

    /// Secure Boot from setup mode: keys made in the new system, systemd-boot
    /// signed before bootctl installs it, signed unified kernel images, the
    /// keys enrolled once all that is there, and the TPM2 seal left to the
    /// first boot.
    #[test]
    fn a_dry_run_signs_then_enrolls_keys_then_seals() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Ext4,
            separate_home: false,
            root_size_gib: 30,
            encrypt: true,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Tpm2,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        // uki is turned on by Secure Boot.
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::SystemdBoot,
            removable: false,
            timeout: None,
            uki: false
        });
        config.secure_boot = Some(crate::config::SecureBootSetup::default());
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            encryption_password: Some("secret".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: true,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::SetupMode,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        let order = [
            "--run 'sbctl create-keys'",
            "would sign SystemdBoot's EFI files with \
             /var/lib/sbctl/keys/db/db.key",
            "bootctl install",
            "would sign each with /var/lib/sbctl/keys/db/db.key",
            "--run 'sbctl enroll-keys --microsoft'",
            "cryptsetup luksAddKey --key-file=- '/dev/disk/by-uuid/<UUID of \
             /dev/vdz2>'",
            "etc/systemd/system/zoios-tpm2-enroll.service (644)",
            "enable zoios-tpm2-enroll.service"
        ];
        let mut at = 0;
        for step in order {
            let found = log
                .get(at..)
                .and_then(|rest| rest.find(step))
                .unwrap_or_else(|| panic!("{step} (in order)\n{log}"));
            at += found + step.len();
        }
        assert!(!log.contains("systemd-cryptenroll"), "{log}");
        assert!(!log.contains("secret"), "the passphrase is not logged");
    }

    /// GRUB under Secure Boot: a standalone image, built with its menu
    /// inside and signed, and an EFI boot entry for it; no grub-install.
    #[test]
    fn a_dry_run_builds_a_signed_standalone_grub() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Ext4,
            separate_home: false,
            root_size_gib: 30,
            encrypt: false,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::Grub,
            removable: false,
            timeout: None,
            uki: false
        });
        config.secure_boot = Some(crate::config::SecureBootSetup {
            enroll: false,
            ..Default::default()
        });
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: true,
                secure_boot: zoi_system::secure_boot::SecureBootState::Disabled,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        for step in [
            "--run 'sbctl create-keys'",
            "the keys are not enrolled into the firmware",
            "EFI/Linux/zoios-<version>.efi",
            "grub-mkstandalone --format=x86_64-efi",
            "--disable-shim-lock",
            "efibootmgr --create",
            r"\\\\EFI\\\\example\\\\grubx64.efi"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("grub-install"), "{log}");
        assert!(!log.contains("--run 'sbctl enroll-keys"), "{log}");

        // With the firmware's own keys, shim is what it starts.
        config.secure_boot = Some(crate::config::SecureBootSetup {
            shim: true,
            ..Default::default()
        });
        let credentials = Credentials {
            mok_password: Some("24681357".to_string()),
            ..credentials
        };
        let mut runner = Runner::new(true, Some(&dir.path().join("shim")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: true,
                secure_boot: zoi_system::secure_boot::SecureBootState::Enabled,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("shim/install.log"))
            .expect("log");
        for step in [
            "mokutil --import /var/lib/zoi/secure-boot/mok.cer",
            "mokutil --timeout 120",
            r"\\\\EFI\\\\example\\\\shimx64.efi"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("24681357"), "{log}");
        assert!(!log.contains("--run 'sbctl enroll-keys"), "{log}");
    }

    /// Runs a dry-run installation of `disk` with `bootloader` and returns
    /// the log.
    fn dry_run_log(
        disk: crate::config::WholeDisk,
        bootloader: crate::config::Bootloader,
        uefi: bool
    ) -> String {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let encrypt = disk.encrypt;
        config.disk = Some(DiskConfig::WholeDisk(disk));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: bootloader,
            removable: false,
            timeout: None,
            uki: false
        });
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            encryption_password: encrypt.then(|| "secret".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect("dry run");
        std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log")
    }

    /// mdadm RAID1 of two disks on BIOS, `/` and `/home` arrays: GRUB on
    /// both disks, and dracut told to assemble the arrays.
    #[test]
    fn a_dry_run_mirrors_two_disks_with_mdadm() {
        let log = dry_run_log(
            crate::config::WholeDisk {
                device: "/dev/vdy".to_string(),
                filesystem: crate::config::Filesystem::Ext4,
                separate_home: true,
                root_size_gib: 30,
                encrypt: false,
                compress: true,
                lvm: false,
                lvm_thin: false,
                opal: None,
                unlock: crate::config::Unlock::Passphrase,
                raid: Some(crate::config::RaidLevel::Raid1),
                raid_disks: vec!["/dev/vdz".to_string()],
                home_disk: None,
                shrink: None
            },
            crate::config::Bootloader::Grub,
            false
        );
        for step in [
            "$ wipefs --all /dev/vdy",
            "$ wipefs --all /dev/vdz",
            "type=A19D880F-05FC-4D3B-A006-743F0F84911E, name=\"root\"",
            "mdadm --create /dev/md/root --run --level=1 --raid-devices=2 \
             --metadata=1.2 --name=root /dev/vdy2 /dev/vdz2",
            "mdadm --create /dev/md/home --run --level=1 --raid-devices=2 \
             --metadata=1.2 --name=home /dev/vdy3 /dev/vdz3",
            "mkfs.ext4 -F -L root /dev/md/root",
            "mkfs.ext4 -F -L home /dev/md/home",
            "grub-install --target=i386-pc /dev/vdz",
            "grub-install --target=i386-pc /dev/vdy",
            "rd.md.uuid=<UUID of /dev/md/root> rd.md.uuid=<UUID of \
             /dev/md/home>"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("Taking a snapshot"), "only on btrfs\n{log}");
    }

    /// btrfs RAID1 of two encrypted disks on UEFI, with /home on a third:
    /// each member is its own LUKS volume, the other ESP is formatted.
    #[test]
    fn a_dry_run_makes_btrfs_raid1_and_a_home_disk() {
        let log = dry_run_log(
            crate::config::WholeDisk {
                device: "/dev/vdx".to_string(),
                filesystem: crate::config::Filesystem::Btrfs,
                separate_home: false,
                root_size_gib: 40,
                encrypt: true,
                compress: true,
                lvm: false,
                lvm_thin: false,
                opal: None,
                unlock: crate::config::Unlock::Passphrase,
                raid: Some(crate::config::RaidLevel::BtrfsRaid1),
                raid_disks: vec!["/dev/vdy".to_string()],
                home_disk: Some("/dev/vdz".to_string()),
                shrink: None
            },
            crate::config::Bootloader::SystemdBoot,
            true
        );
        for step in [
            "open --key-file=- /dev/vdx2 root",
            "open --key-file=- /dev/vdy2 root1",
            "open --key-file=- /dev/vdz1 home",
            "mkfs.btrfs -f -L root -d raid1 -m raid1 /dev/mapper/root \
             /dev/mapper/root1",
            "mkfs.fat -F 32 -n ESP /dev/vdy1",
            ":: Copying the EFI system partition to the other disks",
            ":: Taking a snapshot of the new system",
            "mkfs.btrfs -f -L home /dev/mapper/home",
            "mount -o compress=zstd,noatime /dev/mapper/home",
            "rd.luks.name=<UUID of /dev/vdy2>=root1"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(
            log.find(":: Copying the EFI") < log.find(":: Taking a snapshot"),
            "last, so that everything is in it\n{log}"
        );
        assert!(!log.contains("@home"), "/home is its own filesystem\n{log}");
        assert!(!log.contains("mdadm --create"), "{log}");
    }

    /// A ZFS mirror of two encrypted disks on UEFI: each member is its own
    /// LUKS volume, and the pool holds /home too.
    #[test]
    fn a_dry_run_makes_a_zfs_mirror() {
        let log = dry_run_log(
            crate::config::WholeDisk {
                device: "/dev/vdx".to_string(),
                filesystem: crate::config::Filesystem::Zfs,
                separate_home: false,
                root_size_gib: 40,
                encrypt: true,
                compress: true,
                lvm: false,
                lvm_thin: false,
                opal: None,
                unlock: crate::config::Unlock::Passphrase,
                raid: Some(crate::config::RaidLevel::ZfsMirror),
                raid_disks: vec!["/dev/vdy".to_string()],
                home_disk: None,
                shrink: None
            },
            crate::config::Bootloader::SystemdBoot,
            true
        );
        for step in [
            "zoi install --yes --accept-advisory all @extra/zfs \
             @core/linux:zfs",
            "zoios mirror /dev/mapper/root /dev/mapper/root1",
            "zfs create -o mountpoint=legacy zoios/home",
            "mount -t zfs zoios/root ",
            "copy /etc/hostid -> ",
            "rd.luks.name=<UUID of /dev/vdy2>=root1",
            "root=ZFS=zoios/root rw"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("mkfs.ext4"), "{log}");
        assert!(!log.contains("mdadm --create"), "{log}");
    }

    /// Stratis on an encrypted RAID1: one pool on the array, with /home in
    /// it, started by the initramfs.
    #[test]
    fn a_dry_run_makes_a_stratis_pool() {
        let log = dry_run_log(
            crate::config::WholeDisk {
                device: "/dev/vdx".to_string(),
                filesystem: crate::config::Filesystem::Stratis,
                separate_home: false,
                root_size_gib: 40,
                encrypt: true,
                compress: true,
                lvm: false,
                lvm_thin: false,
                opal: None,
                unlock: crate::config::Unlock::Passphrase,
                raid: Some(crate::config::RaidLevel::Raid1),
                raid_disks: vec!["/dev/vdy".to_string()],
                home_disk: None,
                shrink: None
            },
            crate::config::Bootloader::SystemdBoot,
            true
        );
        for step in [
            "zoi install --yes --accept-advisory all @extra/stratisd \
             @extra/stratis-cli",
            "mdadm --create",
            "stratis pool create zoios /dev/mapper/root",
            "stratis filesystem create zoios home",
            "mount /dev/stratis/zoios/root ",
            "stratis.rootfs.pool_uuid=<UUID of pool zoios> \
             root=/dev/stratis/zoios/root rw",
            "stratisd.service"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("mkfs.xfs"), "{log}");
    }

    /// Limine on a BIOS machine, with an encrypted disk: a BIOS boot
    /// partition for its stage 2, a FAT /boot, and `limine bios-install`.
    #[test]
    fn a_dry_run_installs_limine_on_bios() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(DiskConfig::WholeDisk(crate::config::WholeDisk {
            device: "/dev/vdz".to_string(),
            filesystem: crate::config::Filesystem::Btrfs,
            separate_home: false,
            root_size_gib: 40,
            encrypt: true,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: crate::config::Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        }));
        config.bootloader = Some(crate::config::BootloaderConfig {
            kind: crate::config::Bootloader::Limine,
            removable: false,
            timeout: None,
            uki: false
        });
        config.snapshots = Some(SnapshotPolicy::Auto);
        config.custom_commands =
            vec!["echo 'hi there' > /etc/motd".to_string()];
        config.services = vec!["mine.service".to_string()];
        let credentials = Credentials {
            root_password_hash: Some("$y$x".to_string()),
            encryption_password: Some("secret".to_string()),
            ..Default::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(&dir.path().join("log")));
        install(
            &mut runner,
            &distro,
            &config,
            &credentials,
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: false,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect("dry run");
        let log = std::fs::read_to_string(dir.path().join("log/install.log"))
            .expect("log");
        for step in [
            "mkfs.fat -F 32 -n BOOT /dev/vdz2",
            "cryptsetup luksFormat --type luks2 --batch-mode --key-file=- \
             /dev/vdz3",
            "limine bios-install /dev/vdz 1",
            "mount -o subvol=@snapshots,compress=zstd,noatime",
            "/@roothome",
            "chmod 0700 ",
            "mount -o subvol=@containers,compress=zstd,noatime",
            "etc/zoi/config.yaml (644)",
            "$ custom command 1 of 1",
            "--optional-service mine.service",
            "limine-bios.sys",
            "boot/limine/limine.conf"
        ] {
            assert!(log.contains(step), "{step}\n{log}");
        }
        assert!(!log.contains("secret"), "the passphrase is not logged");
        assert!(!log.contains("hi there"), "a command may hold a token");
        assert_eq!(
            log.matches("--optional-service").count(),
            1,
            "the distribution's services have to work"
        );
    }

    #[test]
    fn a_failed_installation_runs_its_commands() {
        let distro = Distro::example();
        let dir = tempfile::tempdir().expect("temporary directory");
        let told = dir.path().join("told");
        let mut config = InstallConfig::defaults(&distro);
        config.error_commands = vec![
            "exit 3".to_string(),
            format!("echo \"$ZOIOS_ERROR|$ZOIOS_LOG\" > '{}'", told.display()),
        ];
        let log = dir.path().join("log");
        let mut runner = Runner::new(false, Some(&log));
        // Nothing is chosen yet, so it stops before doing anything.
        let error = install(
            &mut runner,
            &distro,
            &config,
            &Credentials::default(),
            &Options {
                target: dir.path().join("mnt"),
                zoi: "zoi".to_string(),
                uefi: false,
                secure_boot:
                    zoi_system::secure_boot::SecureBootState::Unsupported,
                security: None
            }
        )
        .expect_err("incomplete");
        assert!(format!("{error:#}").contains("not complete"));
        let told = std::fs::read_to_string(told).expect("the second ran");
        assert!(told.contains("not complete"), "{told}");
        assert!(told.contains("install.log"), "{told}");
    }
}
