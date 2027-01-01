//! The installed system's `/etc/zoi/system.lua`.
//!
//! The installer's answers become a `system.lua`, which
//! `zoi system distro build` installs and which stays in the new system as
//! its declarative configuration (`zoi system apply` reads it, and the
//! kernel pipeline takes its `kernel_params`).

use std::fmt::Write as _;

use zoi_system::dns::Dns;

use crate::config::{
    Bootloader, Credentials, Firewall, Firmware, InstallConfig, Network, User
};
use crate::disk::Layout;
use crate::distro::Distro;

/// What else the installed system gets, besides the configuration: found on
/// this machine and in its layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extras {
    /// Firmware detected on this machine (with [`Firmware::Detect`]).
    pub detected_firmware: Vec<String>,
    /// Graphics drivers this machine's display controllers need.
    pub detected_drivers: Vec<String>,
    /// The machine has Wi-Fi.
    pub wifi: bool,
    /// The kernel command line.
    pub kernel_params: String,
    /// What is done about Secure Boot.
    pub secure_boot: crate::secureboot::Plan
}

/// A Lua string literal holding `text`.
#[must_use]
pub fn lua_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\{}", u32::from(c));
            }
            c => out.push(c)
        }
    }
    out.push('"');
    out
}

/// Adds `items` to `list`, skipping ones already there.
fn add_all(list: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for item in items {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

/// The packages of the profiles' firewall, when another one replaces it.
fn replaced_firewall(config: &InstallConfig, distro: &Distro) -> Vec<String> {
    if config.firewall.is_default() {
        Vec::new()
    } else {
        distro.feature(Firewall::default().name())
    }
}

/// Whether the replaced firewall is still installed, because a collection
/// of the profile brings it (a desktop's), and has to be disabled.
fn replaced_firewall_stays(config: &InstallConfig, distro: &Distro) -> bool {
    let replaced = replaced_firewall(config, distro);
    !replaced.is_empty()
        && distro.profile(&config.profile).is_some_and(|p| {
            p.services.iter().any(|s| s == Firewall::default().unit())
                && !p.packages.iter().any(|name| replaced.contains(name))
        })
}

/// The packages the installed system gets.
#[must_use]
pub fn packages(
    config: &InstallConfig,
    distro: &Distro,
    layout: &Layout,
    extras: &Extras
) -> Vec<String> {
    let mut list = Vec::new();
    add_all(&mut list, distro.base_packages.iter().cloned());
    if let Some(kernel) = distro.chosen_kernel(config.kernel.as_deref()) {
        add_all(&mut list, kernel.packages.iter().cloned());
    }
    let not_wanted = replaced_firewall(config, distro);
    if let Some(profile) = distro.profile(&config.profile) {
        add_all(
            &mut list,
            profile
                .packages
                .iter()
                .filter(|p| !not_wanted.contains(p))
                .cloned()
        );
    }
    if !config.firewall.is_default() {
        add_all(&mut list, distro.feature(config.firewall.name()));
    }
    // The filesystems' tools, for fsck at boot and later maintenance.
    for fs in &layout.filesystems {
        add_all(&mut list, distro.feature(&fs.fstype));
    }
    if layout.stratis_pool.is_some() {
        add_all(&mut list, distro.feature("stratis"));
    }
    if !layout.luks.is_empty() {
        add_all(&mut list, distro.feature("luks"));
    }
    if layout.lvm {
        add_all(&mut list, distro.feature("lvm"));
    }
    if layout.lvm_thin {
        add_all(&mut list, distro.feature("lvm-thin"));
    }
    if !layout.md_uuids.is_empty() {
        add_all(&mut list, distro.feature("mdadm"));
    }
    for disk in &config.network_disks {
        add_all(&mut list, distro.feature(disk.protocol.name()));
    }
    if let Some(feature) = layout.unlock.feature() {
        add_all(&mut list, distro.feature(feature));
    }
    let signs = extras.secure_boot.signs();
    if signs {
        add_all(&mut list, distro.feature("secureboot"));
    }
    if extras.secure_boot == crate::secureboot::Plan::Shim {
        add_all(&mut list, distro.feature("shim"));
    }
    add_all(
        &mut list,
        distro.feature(config.access_control(distro).name())
    );
    match config.bootloader.as_ref().map(|b| b.kind) {
        Some(Bootloader::SystemdBoot) => {
            add_all(&mut list, distro.feature("systemd-boot"));
            if signs || config.bootloader.as_ref().is_some_and(|b| b.uki) {
                add_all(&mut list, distro.feature("uki"));
            }
        }
        // GRUB boots signed unified kernel images under Secure Boot.
        Some(Bootloader::Grub) if layout.esp.is_some() && signs => {
            add_all(&mut list, distro.feature("grub-efi"));
            add_all(&mut list, distro.feature("uki"));
        }
        Some(Bootloader::Grub) if layout.esp.is_some() => {
            add_all(&mut list, distro.feature("grub-efi"));
        }
        Some(Bootloader::Grub) => add_all(&mut list, distro.feature("grub")),
        Some(Bootloader::Limine) => {
            add_all(&mut list, distro.feature("limine"));
        }
        None => {}
    }
    if config.swap.has_zram() {
        add_all(&mut list, distro.feature("zram"));
    }
    match &config.network {
        Network::Networkd | Network::Static(_) if extras.wifi => {
            add_all(&mut list, distro.feature("wifi"));
        }
        Network::NetworkManager => {
            add_all(&mut list, distro.feature("networkmanager"));
        }
        _ => {}
    }
    if config.domain.is_some() {
        add_all(&mut list, distro.feature("domain"));
    }
    if let Some(tailscale) = &config.tailscale {
        add_all(&mut list, distro.feature("tailscale"));
        if tailscale.ssh_only {
            add_all(&mut list, distro.feature(Firewall::Firewalld.name()));
        }
    }
    if config.first_boot_user || config.users.iter().any(|u| u.sudo) {
        add_all(&mut list, distro.feature("sudo"));
    }
    match config.firmware {
        Firmware::Detect => {
            add_all(&mut list, extras.detected_firmware.iter().cloned());
        }
        Firmware::All => {
            add_all(&mut list, distro.firmware.all.iter().cloned());
        }
        Firmware::None => {}
    }
    add_all(&mut list, extras.detected_drivers.iter().cloned());
    // The SSH server a profile or the user enables.
    if services(config, distro, layout, extras)
        .iter()
        .any(|unit| matches!(unit.as_str(), "sshd.service" | "sshd"))
    {
        add_all(&mut list, distro.feature("ssh"));
    }
    if let Some(screen) = config.boot_screen(distro) {
        add_all(&mut list, screen.packages.iter().cloned());
    }
    for group in &distro.app_groups {
        if config.app_groups.contains(&group.name) {
            add_all(&mut list, group.packages.iter().cloned());
        }
    }
    for option in config.hardening_chosen(distro) {
        add_all(&mut list, option.packages.iter().cloned());
    }
    // Drivers built with the kernel (ZFS, NVIDIA's) come from the one chosen,
    // and the fallback kernel needs its own as well.
    let mut fallback = Vec::new();
    if let Some(kernel) = config.fallback_kernel(distro) {
        add_all(&mut fallback, kernel.packages.iter().cloned());
        add_all(
            &mut fallback,
            list.iter()
                .map(|p| (p, distro.for_kernel(p, Some(&kernel.name))))
                .filter(|(package, own)| *package != own)
                .map(|(_, own)| own)
        );
    }
    for package in &mut list {
        *package = distro.for_kernel(package, config.kernel.as_deref());
    }
    add_all(&mut list, fallback);
    add_all(&mut list, config.packages.iter().cloned());
    list
}

/// The systemd units the installed system enables.
#[must_use]
pub fn services(
    config: &InstallConfig,
    distro: &Distro,
    layout: &Layout,
    extras: &Extras
) -> Vec<String> {
    let mut list = Vec::new();
    if let Some(profile) = distro.profile(&config.profile) {
        add_all(&mut list, profile.services.iter().cloned());
    }
    // A monthly scrub of a btrfs root (`-` is `/`, escaped), which finds
    // corrupted data while a good copy may still exist. It reads the whole
    // filesystem, so every subvolume.
    if layout.root_fstype == "btrfs" && config.btrfs_scrub != Some(false) {
        add_all(&mut list, ["btrfs-scrub@-.timer".to_string()]);
    }
    // The same for a ZFS pool, and the daemon that reports its errors.
    if layout.root_fstype == "zfs" {
        add_all(
            &mut list,
            [
                "zfs-zed.service".to_string(),
                format!("zfs-scrub-monthly@{}.timer", crate::zfs::POOL)
            ]
        );
    }
    // It takes over the pool that the initramfs started.
    if layout.stratis_pool.is_some() {
        add_all(&mut list, ["stratisd.service".to_string()]);
    }
    match &config.network {
        Network::Networkd | Network::Static(_) if extras.wifi => {
            add_all(&mut list, ["iwd.service".to_string()]);
        }
        Network::NetworkManager => {
            add_all(&mut list, ["NetworkManager.service".to_string()]);
        }
        Network::Static(_) => add_all(
            &mut list,
            [
                "systemd-networkd.service".to_string(),
                "systemd-resolved.service".to_string()
            ]
        ),
        _ => {}
    }
    for group in &distro.app_groups {
        if config.app_groups.contains(&group.name) {
            add_all(&mut list, group.services.iter().cloned());
        }
    }
    for option in config.hardening_chosen(distro) {
        add_all(&mut list, option.services.iter().cloned());
    }
    add_all(&mut list, config.services.iter().cloned());
    // The server it is about, and the firewall that closes it. `system.lua`
    // turns Tailscale itself on.
    if config.tailscale.as_ref().is_some_and(|t| t.ssh_only) {
        if !list.iter().any(|unit| unit == "sshd") {
            add_all(&mut list, ["sshd.service".to_string()]);
        }
        add_all(&mut list, [Firewall::Firewalld.unit().to_string()]);
    }
    // Never two firewalls.
    if !config.firewall.is_default() {
        list.retain(|unit| unit != Firewall::default().unit());
        add_all(&mut list, [config.firewall.unit().to_string()]);
    }
    list
}

/// The services of the new system that only the user asked for: the profile
/// and the other choices do not bring them.
#[must_use]
pub fn added_services(
    config: &InstallConfig,
    distro: &Distro,
    layout: &Layout,
    extras: &Extras
) -> Vec<String> {
    let without = InstallConfig {
        services: Vec::new(),
        ..config.clone()
    };
    let own = services(&without, distro, layout, extras);
    services(config, distro, layout, extras)
        .into_iter()
        .filter(|unit| !own.contains(unit))
        .collect()
}

/// The supplementary groups of `user`: `wheel` when it may use sudo, then
/// its own and those of the privacy and security options.
#[must_use]
pub fn user_groups(
    config: &InstallConfig,
    distro: &Distro,
    user: &User
) -> Vec<String> {
    let mut groups = Vec::new();
    if user.sudo {
        groups.push("wheel".to_string());
    }
    add_all(&mut groups, user.groups.iter().cloned());
    for option in config.hardening_chosen(distro) {
        add_all(&mut groups, option.groups.iter().cloned());
    }
    groups
}

/// Adds an account's `ssh_keys`, if it has any.
fn push_ssh_keys(lua: &mut String, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    lua.push_str("\t\tssh_keys = {\n");
    for key in keys {
        let _ = writeln!(lua, "\t\t\t{},", lua_string(key));
    }
    lua.push_str("\t\t},\n");
}

/// Renders the installed system's `system.lua`.
#[must_use]
pub fn render(
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro,
    layout: &Layout,
    extras: &Extras
) -> String {
    let mut lua = String::new();
    let _ = writeln!(
        lua,
        "-- {}: the system zoios-installer installed. Change it and run\n-- \
         `zoi system apply` to apply the change.\n",
        distro.name
    );

    let network = match config.network {
        Network::Networkd | Network::Static(_) => "networkd",
        Network::NetworkManager | Network::None => "none"
    };
    lua.push_str("system({\n");
    let _ = writeln!(lua, "\thostname = {},", lua_string(&config.hostname));
    let _ = writeln!(lua, "\ttimezone = {},", lua_string(&config.timezone));
    let _ = writeln!(lua, "\tlocale = {},", lua_string(&config.locale));
    let _ = writeln!(lua, "\tkeymap = {},", lua_string(&config.keymap));
    let _ = writeln!(lua, "\tntp = {},", config.ntp);
    let _ = writeln!(lua, "\tnetwork = {},", lua_string(network));
    if config.network != Network::None {
        let value = match config.dns_choice(distro) {
            Dns::Custom(servers) => {
                let servers: Vec<String> =
                    servers.iter().map(|s| lua_string(s)).collect();
                format!("{{ {} }}", servers.join(", "))
            }
            named => lua_string(named.name())
        };
        let _ = writeln!(lua, "\tdns = {value},");
    }
    if !extras.kernel_params.is_empty() {
        let _ = writeln!(
            lua,
            "\tkernel_params = {},",
            lua_string(&extras.kernel_params)
        );
    }
    lua.push_str("})\n\n");

    let fallback = config
        .bootloader
        .as_ref()
        .and_then(|_| config.fallback_kernel(distro))
        .and_then(|kernel| kernel.packages.first().cloned());
    if let Some(boot) = &config.bootloader {
        lua.push_str("bootloader({\n");
        let _ = writeln!(
            lua,
            "\ttype = {},",
            lua_string(boot.kind.system_lua_type())
        );
        if let Some(esp) = &layout.esp {
            let _ = writeln!(lua, "\tefi_dir = {},", lua_string(esp));
        }
        if let Some(xbootldr) = &layout.xbootldr {
            let _ = writeln!(lua, "\txbootldr_dir = {},", lua_string(xbootldr));
        }
        if !layout.esp_copies.is_empty() {
            let copies: Vec<String> = layout
                .esp_copies
                .iter()
                .map(|copy| lua_string(&copy.reference))
                .collect();
            let _ =
                writeln!(lua, "\tesp_copies = {{ {} }},", copies.join(", "));
        }
        if let Some(timeout) = boot.timeout {
            let _ = writeln!(lua, "\ttimeout = {timeout},");
        }
        // A desktop profile's menu shows on a key press, or after a boot
        // that failed.
        if distro
            .profile(&config.profile)
            .is_some_and(crate::distro::Profile::hides_boot_menu)
        {
            lua.push_str("\tmenu = \"hidden\",\n");
        }
        // Signed for Secure Boot, systemd-boot and GRUB boot the images.
        let secure_uki = extras.secure_boot.signs()
            && matches!(boot.kind, Bootloader::SystemdBoot | Bootloader::Grub)
            && layout.esp.is_some();
        if boot.uki || secure_uki {
            lua.push_str("\tuki = true,\n");
        }
        if let Some(package) = &fallback {
            let _ = writeln!(lua, "\tfallback = {},", lua_string(package));
        }
        lua.push_str("})\n\n");
    }

    if !distro.access_controls().is_empty() || config.access_control.is_some() {
        let _ = writeln!(
            lua,
            "security({{\n\taccess_control = \"{}\",\n\tlockdown = \
             \"auto\",\n}})\n",
            config.access_control(distro).name()
        );
    }
    lua.push_str(&crate::secureboot::system_lua_block(
        extras.secure_boot,
        config.secure_boot.as_ref()
    ));
    if let Some(tailscale) = &config.tailscale {
        lua.push_str("tailscale({\n");
        let _ = writeln!(lua, "\tssh_only = {},", tailscale.ssh_only);
        if let Some(server) = tailscale.control_server() {
            let _ = writeln!(lua, "\tlogin_server = {},", lua_string(server));
        }
        lua.push_str("})\n\n");
    }
    lua.push_str(&crate::machine::system_lua_block(
        &crate::machine::settings(config, credentials, distro)
    ));

    lua.push_str("packages({\n");
    // `fallback` installs that one, as long as it is set.
    for package in packages(config, distro, layout, extras)
        .into_iter()
        .filter(|p| Some(p) != fallback.as_ref() || config.packages.contains(p))
    {
        let _ = writeln!(lua, "\t{},", lua_string(&package));
    }
    lua.push_str("})\n\n");

    if config.users.iter().any(|u| u.sudo) {
        lua.push_str("groups({\n\twheel = {},\n})\n\n");
    }

    let root_hash = credentials.root_password_hash.as_deref();
    let root = root_hash.is_some() || !config.root_ssh_keys.is_empty();
    if root || !config.users.is_empty() {
        lua.push_str("users({\n");
        if root {
            lua.push_str("\troot = {\n");
            if let Some(hash) = root_hash {
                let _ =
                    writeln!(lua, "\t\tpassword_hash = {},", lua_string(hash));
            }
            push_ssh_keys(&mut lua, &config.root_ssh_keys);
            lua.push_str("\t},\n");
        }
        for user in &config.users {
            let _ = writeln!(lua, "\t[{}] = {{", lua_string(&user.name));
            if let Some(hash) = credentials.users.get(&user.name) {
                let _ =
                    writeln!(lua, "\t\tpassword_hash = {},", lua_string(hash));
            }
            if let Some(full_name) = &user.full_name {
                let _ =
                    writeln!(lua, "\t\tfull_name = {},", lua_string(full_name));
            }
            push_ssh_keys(&mut lua, &user.ssh_keys);
            let groups = user_groups(config, distro, user);
            if !groups.is_empty() {
                let quoted: Vec<String> =
                    groups.iter().map(|g| lua_string(g)).collect();
                let _ =
                    writeln!(lua, "\t\tgroups = {{ {} }},", quoted.join(", "));
            }
            let shell = user.shell.as_deref().unwrap_or("/usr/bin/bash");
            let _ = writeln!(lua, "\t\tshell = {},", lua_string(shell));
            lua.push_str("\t},\n");
        }
        lua.push_str("})\n\n");
    }

    let services = services(config, distro, layout, extras);
    if !services.is_empty() {
        lua.push_str("services({\n");
        for unit in services {
            let _ = writeln!(
                lua,
                "\t[{}] = {{ enable = true }},",
                lua_string(&unit)
            );
        }
        if replaced_firewall_stays(config, distro) {
            let _ = writeln!(
                lua,
                "\t[{}] = {{ enable = false }},",
                lua_string(Firewall::default().unit())
            );
        }
        lua.push_str("})\n\n");
    }

    if !layout.filesystems.is_empty() {
        lua.push_str("filesystems({\n");
        for fs in &layout.filesystems {
            let _ = writeln!(
                lua,
                "\t{{ device = {}, mount = {}, type = {}, options = {} }},",
                lua_string(&fs.device),
                lua_string(&fs.mount),
                lua_string(&fs.fstype),
                lua_string(&fs.options)
            );
        }
        lua.push_str("})\n");
    }
    lua
}

#[cfg(test)]
mod tests {
    use zoi_system::config::AccessControl;

    use super::*;
    use crate::config::{BootloaderConfig, DiskConfig, WholeDisk};
    use crate::disk::{LuksVolume, MountedFs};

    /// An encrypted btrfs layout on a UEFI machine.
    fn layout() -> Layout {
        Layout {
            filesystems: vec![
                MountedFs {
                    device: "/dev/mapper/root".to_string(),
                    mount: "/".to_string(),
                    fstype: "btrfs".to_string(),
                    options: "subvol=@,compress=zstd,noatime".to_string()
                },
                MountedFs {
                    device: "UUID=AB-CD".to_string(),
                    mount: "/boot".to_string(),
                    fstype: "vfat".to_string(),
                    options: "umask=0077".to_string()
                },
            ],
            root_device: "/dev/mapper/root".to_string(),
            root_fstype: "btrfs".to_string(),
            root_subvolume: Some("@".to_string()),
            luks: vec![LuksVolume {
                uuid: "1234".to_string(),
                name: "root".to_string()
            }],
            esp: Some("/boot".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn an_xbootldr_partition_reaches_the_bootloader_block() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.bootloader = Some(BootloaderConfig {
            kind: Bootloader::SystemdBoot,
            removable: false,
            timeout: None,
            uki: false
        });
        let mut layout = layout();
        layout.esp = Some("/efi".to_string());
        layout.xbootldr = Some("/boot".to_string());
        layout.esp_copies = vec![crate::disk::EspCopy {
            device: "/dev/vdb1".to_string(),
            reference: "UUID=ABCD-1234".to_string()
        }];
        let lua = render(
            &config,
            &Credentials::default(),
            &distro,
            &layout,
            &Extras::default()
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        std::fs::write(&path, &lua).expect("write");
        let read = zoi_system::config::load_system_lua(&path).expect("parse");
        let boot = read.bootloader.expect("bootloader");
        assert_eq!(boot.efi_dir.as_deref(), Some("/efi"));
        assert_eq!(boot.xbootldr_dir.as_deref(), Some("/boot"));
        assert_eq!(boot.esp_copies, ["UUID=ABCD-1234"]);
    }

    #[test]
    fn tailscale_reaches_system_lua_without_its_key() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "minimal");
        config.tailscale = Some(zoi_system::config::TailscaleConfig {
            ssh_only: true,
            login_server: Some("https://headscale.example.org".to_string())
        });
        let credentials = Credentials {
            tailscale_key: Some("tskey-auth-secret".to_string()),
            ..Credentials::default()
        };
        let (layout, extras) = (layout(), Extras::default());
        let lua = render(&config, &credentials, &distro, &layout, &extras);
        assert!(!lua.contains("tskey"), "{lua}");
        let read = zoi_system::config::parse_system_lua(&lua).expect("parse");
        assert_eq!(read.tailscale, config.tailscale);
        for unit in ["sshd.service", "firewalld.service"] {
            assert!(
                read.services.get(unit).is_some_and(|s| s.enable),
                "{unit}\n{lua}"
            );
        }
        for package in ["@main/tailscale", "@core/openssh", "@main/firewalld"] {
            assert!(read.packages.iter().any(|p| p == package), "{lua}");
        }
    }

    /// The `dns` Zoi reads from the `system.lua` of `config`.
    fn rendered_dns(
        config: &InstallConfig,
        distro: &Distro
    ) -> Option<zoi_system::dns::DnsSetting> {
        let lua = render(
            config,
            &Credentials::default(),
            distro,
            &layout(),
            &Extras::default()
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        std::fs::write(&path, &lua).expect("write");
        let read = zoi_system::config::load_system_lua(&path)
            .unwrap_or_else(|e| panic!("{e}\n{lua}"));
        read.system.dns
    }

    #[test]
    fn the_dns_choice_reaches_system_lua() {
        use zoi_system::dns::DnsSetting;

        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let name = |name: &str| Some(DnsSetting::Name(name.to_string()));
        assert_eq!(rendered_dns(&config, &distro), name("quad9"));
        config.dns = Some(Dns::Cloudflare);
        assert_eq!(rendered_dns(&config, &distro), name("cloudflare"));

        let servers = vec!["194.242.2.2#dns.mullvad.net".to_string()];
        config.dns = Some(Dns::Custom(servers.clone()));
        assert_eq!(
            rendered_dns(&config, &distro),
            Some(DnsSetting::Servers(servers))
        );

        // The servers of a fixed address are not overruled.
        config.network = Network::Static(crate::config::StaticNetwork {
            interface: "eth0".to_string(),
            address: "10.0.0.2/24".to_string(),
            gateway: None,
            dns: vec!["10.0.0.1".to_string()]
        });
        assert_eq!(rendered_dns(&config, &distro), name("network"));
        config.network = Network::None;
        assert_eq!(rendered_dns(&config, &distro), None);
    }

    /// The `system.lua` of `config`, as Zoi reads it.
    fn read_back(
        config: &InstallConfig,
        distro: &Distro
    ) -> zoi_system::config::SystemConfig {
        let lua = render(
            config,
            &Credentials::default(),
            distro,
            &layout(),
            &Extras::default()
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        std::fs::write(&path, &lua).expect("write");
        zoi_system::config::load_system_lua(&path)
            .unwrap_or_else(|e| panic!("{e}\n{lua}"))
    }

    #[test]
    fn ufw_replaces_firewalld_in_every_profile() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        for profile in &distro.profiles {
            config.profile.clone_from(&profile.name);
            config.firewall = Firewall::Firewalld;
            let read = read_back(&config, &distro);
            let enabled = |read: &zoi_system::config::SystemConfig,
                           unit: &str| {
                read.services.get(unit).map(|s| s.enable)
            };
            assert_eq!(enabled(&read, "firewalld.service"), Some(true));
            assert_eq!(enabled(&read, "ufw.service"), None);
            assert!(!read.packages.contains(&"@main/ufw".to_string()));

            config.firewall = Firewall::Ufw;
            let read = read_back(&config, &distro);
            assert_eq!(enabled(&read, "ufw.service"), Some(true));
            assert!(read.packages.contains(&"@main/ufw".to_string()));
            assert!(!read.packages.contains(&"@main/firewalld".to_string()));
            // A desktop's collection still brings firewalld: it is turned
            // off. Elsewhere it is not installed.
            let desktop = matches!(profile.name.as_str(), "plasma" | "gnome");
            assert_eq!(
                enabled(&read, "firewalld.service"),
                desktop.then_some(false),
                "{}",
                profile.name
            );
        }
    }

    /// `SELinux` unless another is chosen, whatever the profile.
    #[test]
    fn every_profile_has_selinux_or_what_is_chosen() {
        let distro = Distro::example();
        assert_eq!(
            distro.access_controls(),
            [
                AccessControl::Selinux,
                AccessControl::Apparmor,
                AccessControl::Off
            ]
        );
        for profile in &distro.profiles {
            let mut config = InstallConfig::defaults(&distro);
            config.choose_profile(&distro, &profile.name);
            for (chosen, expected) in [
                (None, AccessControl::Selinux),
                (Some(AccessControl::Apparmor), AccessControl::Apparmor),
                (Some(AccessControl::Off), AccessControl::Off)
            ] {
                config.access_control = chosen;
                let read = read_back(&config, &distro);
                for (control, package) in [
                    (AccessControl::Selinux, "@core/selinux-policy"),
                    (AccessControl::Apparmor, "@core/apparmor")
                ] {
                    assert_eq!(
                        read.packages.contains(&package.to_string()),
                        control == expected,
                        "{} {chosen:?}: {package}",
                        profile.name
                    );
                }
                let set = read.security.and_then(|s| s.access_control);
                assert_eq!(set, Some(expected), "{}", profile.name);
            }
        }
    }

    #[test]
    fn only_services_nothing_else_brings_are_the_user_s() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "server");
        let added = |config: &InstallConfig| {
            added_services(config, &distro, &layout(), &Extras::default())
        };
        assert_eq!(added(&config), Vec::<String>::new());
        config.services =
            vec!["sshd.service".to_string(), "mine.service".to_string()];
        assert_eq!(added(&config), ["mine.service"], "a server has sshd");
        config.choose_profile(&distro, "minimal");
        assert_eq!(added(&config), ["sshd.service", "mine.service"]);
    }

    /// A unit's name may leave out `.service`.
    #[test]
    fn an_ssh_server_brings_its_package_however_it_is_named() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "minimal");
        let has_it = |config: &InstallConfig| {
            packages(config, &distro, &layout(), &Extras::default())
                .contains(&"@core/openssh".to_string())
        };
        assert!(!has_it(&config));
        for unit in ["sshd", "sshd.service"] {
            config.services = vec![unit.to_string()];
            assert!(has_it(&config), "{unit}");
        }
    }

    #[test]
    fn root_s_ssh_keys_need_no_password() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        assert!(!read_back(&config, &distro).users.contains_key("root"));
        config.root_ssh_keys = vec!["ssh-ed25519 AAAA root@desk".to_string()];
        let read = read_back(&config, &distro);
        let root = read.users.get("root").expect("root");
        assert_eq!(root.password_hash, None);
        assert_eq!(root.ssh_keys, Some(config.root_ssh_keys));
    }

    #[test]
    fn the_fallback_kernel_reaches_system_lua() {
        let distro = Distro::example();
        let lts = "@core/linux/lts".to_string();
        let read = |config: &InstallConfig| {
            let extras = Extras {
                detected_drivers: vec!["@core/linux:nvidia-open".to_string()],
                ..Default::default()
            };
            let lua = render(
                config,
                &Credentials::default(),
                &distro,
                &layout(),
                &extras
            );
            let listed = lua
                .split_once("packages({")
                .is_some_and(|(_, list)| list.contains("\"@core/linux/lts\","));
            // Only the kernel itself is: removing `fallback` removes the
            // other.
            let chosen = config.kernel.as_deref() == Some("linux-lts");
            assert_eq!(listed, chosen, "{lua}");
            let system =
                zoi_system::config::parse_system_lua(&lua).expect("parse");
            let boot = system.bootloader.expect("bootloader");
            (boot.fallback, system.packages)
        };
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "server");
        config.bootloader = Some(config.default_bootloader(&distro, true));
        assert_eq!(read(&config).0, None, "off on servers");

        config.choose_profile(&distro, "plasma");
        let (fallback, packages) = read(&config);
        assert_eq!(fallback.as_ref(), Some(&lts));
        for wanted in [lts.as_str(), "@core/linux/lts:nvidia-open"] {
            assert!(packages.iter().any(|p| p == wanted), "{packages:?}");
        }

        // Turned off, or no different from the kernel itself.
        config.fallback_kernel = Some("none".to_string());
        let (fallback, packages) = read(&config);
        assert_eq!(fallback, None);
        assert!(!packages.contains(&lts), "{packages:?}");
        config.fallback_kernel = None;
        config.kernel = Some("linux-lts".to_string());
        assert_eq!(read(&config).0, None);
        config.fallback_kernel = Some("linux-hardened".to_string());
        assert_eq!(read(&config).0.as_deref(), Some("@core/linux/hardened"));
    }

    #[test]
    fn privacy_and_security_options_reach_system_lua() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "plasma");
        config.kernel = Some("linux-hardened".to_string());
        config.toggle_hardening("usbguard");
        config.packages = vec!["@core/linux:headers".to_string()];
        let extras = Extras {
            detected_drivers: vec!["@core/linux:nvidia-open".to_string()],
            ..Default::default()
        };
        let list = packages(&config, &distro, &layout(), &extras);
        for wanted in [
            "@core/linux/hardened",
            "@core/linux/hardened:nvidia-open",
            "@main/example/hardening:usbguard",
            // Asked for by name: as it is.
            "@core/linux:headers"
        ] {
            assert!(list.contains(&wanted.to_string()), "{wanted}: {list:?}");
        }
        for other in ["@core/linux", "@core/linux:nvidia-open"] {
            assert!(!list.contains(&other.to_string()), "{other}: {list:?}");
        }
        let units = services(&config, &distro, &layout(), &extras);
        assert!(units.contains(&"usbguard.service".to_string()));
        assert!(!units.contains(&"virtqemud.service".to_string()));
        config.toggle_app_group("virtualization");
        config.toggle_hardening("virus-scan");
        let units = services(&config, &distro, &layout(), &extras);
        for unit in ["virtqemud.service", "clamav-desktop-scan.timer"] {
            assert!(units.contains(&unit.to_string()), "{unit}: {units:?}");
        }
    }

    #[test]
    fn lua_strings_are_escaped() {
        assert_eq!(lua_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(lua_string("$y$j9T$x/y"), "\"$y$j9T$x/y\"");
    }

    /// The rendered file is a `system.lua` Zoi reads back as configured.
    #[test]
    fn rendered_system_lua_is_what_zoi_reads() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.hostname = "box".to_string();
        config.profile = "server".to_string();
        config.disk = Some(DiskConfig::WholeDisk(WholeDisk {
            device: "/dev/vda".to_string(),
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
        config.bootloader = Some(BootloaderConfig {
            kind: Bootloader::SystemdBoot,
            removable: false,
            timeout: Some(3),
            uki: true
        });
        config.users.push(User {
            name: "zaid".to_string(),
            sudo: true,
            shell: None,
            groups: vec!["video".to_string(), "wheel".to_string()],
            ..Default::default()
        });
        let mut credentials = Credentials {
            root_password_hash: Some("$y$j9T$root".to_string()),
            ..Default::default()
        };
        credentials
            .users
            .insert("zaid".to_string(), "$y$j9T$zaid".to_string());
        let extras = Extras {
            detected_firmware: vec!["@core/linux/firmware:intel".to_string()],
            detected_drivers: vec!["@extra/nvidia-utils".to_string()],
            wifi: true,
            kernel_params: "rd.luks.name=1234=root root=/dev/mapper/root rw"
                .to_string(),
            secure_boot: crate::secureboot::Plan::CreateAndEnroll
        };
        let lua = render(&config, &credentials, &distro, &layout(), &extras);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("system.lua");
        std::fs::write(&path, &lua).expect("write");
        let read = zoi_system::config::load_system_lua(&path)
            .unwrap_or_else(|e| panic!("{e}\n{lua}"));
        assert_eq!(read.system.hostname.as_deref(), Some("box"));
        assert_eq!(read.system.network.as_deref(), Some("networkd"));
        assert_eq!(
            read.system.kernel_params.as_deref(),
            Some(extras.kernel_params.as_str())
        );
        let boot = read.bootloader.expect("bootloader");
        assert_eq!(boot.boot_type, "systemd-boot");
        assert_eq!(boot.efi_dir.as_deref(), Some("/boot"));
        assert!(boot.uki);
        assert!(!boot.menu_hidden(), "a server's menu shows");
        for wanted in [
            "@core/example",
            "@core/linux",
            "@core/btrfs-progs",
            "@core/cryptsetup",
            "@core/dosfstools",
            "@core/zram-generator",
            "@core/systemd:ukify",
            "@core/iwd",
            "@core/sudo",
            "@core/linux/firmware:intel",
            "@extra/nvidia-utils",
            // The server profile enables sshd.service.
            "@core/openssh",
            "@main/tmux"
        ] {
            assert!(
                read.packages.contains(&wanted.to_string()),
                "{wanted}\n{lua}"
            );
        }
        let zaid = read.users.get("zaid").expect("zaid");
        assert_eq!(zaid.password_hash.as_deref(), Some("$y$j9T$zaid"));
        assert_eq!(
            zaid.groups.as_deref(),
            Some(&["wheel".to_string(), "video".to_string()][..])
        );
        assert!(read.users.contains_key("root"));
        assert!(read.groups.contains_key("wheel"));
        assert!(read.services.get("sshd.service").is_some_and(|s| s.enable));
        assert!(
            read.services
                .get("btrfs-scrub@-.timer")
                .is_some_and(|s| s.enable),
            "a btrfs root is scrubbed\n{lua}"
        );
        config.btrfs_scrub = Some(false);
        let units = services(&config, &distro, &layout(), &extras);
        assert!(!units.iter().any(|u| u.contains("scrub")), "{units:?}");
        config.btrfs_scrub = Some(true);
        let ext4 = Layout {
            root_fstype: "ext4".to_string(),
            ..layout()
        };
        let units = services(&config, &distro, &ext4, &extras);
        assert!(!units.iter().any(|u| u.contains("scrub")), "{units:?}");
        assert!(read.services.get("iwd.service").is_some_and(|s| s.enable));
        assert_eq!(read.filesystems.len(), 2);
        // The distribution has SELinux on, and the keys were enrolled.
        for wanted in
            ["@core/selinux-policy", "@core/sbctl", "@core/sbsigntools"]
        {
            assert!(
                read.packages.contains(&wanted.to_string()),
                "{wanted}\n{lua}"
            );
        }
        let security = read.security.expect("security");
        assert_eq!(security.access_control, Some(AccessControl::Selinux));
        let secure_boot = read.secure_boot.expect("secure_boot");
        assert_eq!(secure_boot.enabled, Some(true));
        assert_eq!(secure_boot.keys.as_deref(), Some("sbctl"));

        // A desktop's menu is hidden.
        config.profile = "plasma".to_string();
        let lua = render(&config, &credentials, &distro, &layout(), &extras);
        std::fs::write(&path, &lua).expect("write");
        let read = zoi_system::config::load_system_lua(&path)
            .unwrap_or_else(|e| panic!("{e}\n{lua}"));
        let boot = read.bootloader.expect("bootloader");
        assert!(boot.menu_hidden(), "{lua}");
    }
}
