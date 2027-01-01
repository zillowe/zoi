use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::{Deserialize, Serialize};

use crate::dns::DnsSetting;
use crate::machine::MachineConfig;

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
/// The X11/Wayland keyboard layout (`system({ keyboard = {...} })`), written
/// to `/etc/X11/xorg.conf.d/00-keyboard.conf` as `localectl` does.
pub struct KeyboardConfig {
    /// XKB layout(s), e.g. `"us"` or `"us,de"`.
    pub layout: Option<String>,
    /// XKB variant(s), e.g. `"dvorak"`.
    pub variant: Option<String>,
    /// XKB model, e.g. `"pc105"`.
    pub model: Option<String>,
    /// XKB options, e.g. `"ctrl:nocaps"`.
    pub options: Option<String>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// The `system({...})` block: identity and locale settings.
pub struct SystemMetadata {
    /// System hostname (`/etc/hostname`, and `/etc/hosts`).
    pub hostname: Option<String>,
    /// Time zone, e.g. `"Europe/Berlin"` (`/etc/localtime`).
    pub timezone: Option<String>,
    /// Default locale, `LANG` in `/etc/locale.conf` (e.g. `"en_US.UTF-8"`).
    pub locale: Option<String>,
    /// Locales to generate; defaults to `locale` and every locale named in
    /// `locale_settings`.
    pub locales: Option<Vec<String>>,
    /// Other `/etc/locale.conf` variables (`LC_TIME`, `LANGUAGE`, ...).
    pub locale_settings: Option<std::collections::BTreeMap<String, String>>,
    /// Console keymap (`KEYMAP` in `/etc/vconsole.conf`), e.g. `"de"`.
    pub keymap: Option<String>,
    /// Console font (`FONT` in `/etc/vconsole.conf`), e.g. `"ter-v16n"`.
    pub console_font: Option<String>,
    /// Graphical keyboard layout.
    pub keyboard: Option<KeyboardConfig>,
    /// Synchronise the clock over the network with systemd-timesyncd.
    pub ntp: Option<bool>,
    /// Network management: `"networkd"` (systemd-networkd with DHCP on
    /// wired interfaces, and systemd-resolved) or `"none"`.
    pub network: Option<String>,
    /// Who answers DNS queries: `"quad9"` or `"cloudflare"` (over TLS),
    /// `"network"` (the servers the network names), or a list of servers.
    /// See [`crate::dns::Dns`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<DnsSetting>,
    /// Parameters appended to the kernel command line.
    pub kernel_params: Option<String>,
    /// Accepted but not acted on: a desktop is installed
    /// by listing its packages in `packages({...})`. Applying a
    /// configuration that sets it reports a warning.
    pub desktop: Option<String>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
/// The `bootloader({...})` block.
pub struct BootloaderConfig {
    #[serde(rename = "type", default)]
    /// Bootloader implementation to use (`"systemd-boot"`, `"grub2"` or
    /// `"limine"`). Empty when unset: the bootloader is then detected.
    pub boot_type: String,
    /// Where the EFI system partition (or Limine's FAT `/boot`) is mounted,
    /// e.g. `"/boot"` or `"/boot/efi"`. Probed when unset.
    pub efi_dir: Option<String>,
    /// Boot menu timeout in seconds.
    pub timeout: Option<u32>,
    /// Boot unified kernel images (systemd-boot only): see [`crate::uki`].
    #[serde(default)]
    pub uki: bool,
    /// Where an extended boot loader partition (XBOOTLDR, a FAT `/boot`
    /// beside a small or shared ESP) is mounted, e.g. `"/boot"`
    /// (systemd-boot only): its entries, kernels and unified kernel images
    /// go there, `loader.conf` stays on the ESP (`efi_dir`).
    #[serde(default)]
    pub xbootldr_dir: Option<String>,
    /// How the boot menu shows: [`BootMenu::Visible`] (the default) or
    /// [`BootMenu::Hidden`], shown on a key press and after a failed boot.
    #[serde(default)]
    pub menu: Option<BootMenu>,
    /// A second kernel, by its package, which starts when the normal one
    /// does not. Installed as long as it is named here. Unset (or `"none"`)
    /// is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// How often each kernel and snapshot is tried before the next one starts
    /// ([`crate::steps`]). Unset is [`DEFAULT_BOOT_TRIES`]; with 0 nothing is
    /// counted, and the same entry always starts.
    #[serde(default)]
    pub tries: Option<u32>,
    /// How many of the newest snapshots start, one after the other, when no
    /// kernel does. Unset is [`DEFAULT_FALLBACK_SNAPSHOTS`]; 0 is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_snapshots: Option<u32>,
    /// Seconds without progress after which a start counts as failed and the
    /// computer restarts. Unset is [`DEFAULT_START_TIMEOUT`]; 0 never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_timeout: Option<u32>,
    /// Limine's theme, a directory in [`crate::limine::THEMES_DIR`]. Unset
    /// is the installed one, empty none.
    #[serde(default)]
    pub theme: Option<String>,
    /// FAT partitions kept the same as the EFI system partition, on the
    /// other disks of a mirror: `UUID=...`, `PARTUUID=...` or a path in
    /// `/dev`. See [`crate::esp_copies`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub esp_copies: Vec<String>
}

/// How often each kernel and snapshot is tried by default.
pub const DEFAULT_BOOT_TRIES: u32 = 2;

/// The most that can be asked for.
const MOST_BOOT_TRIES: u32 = 9;

/// How many snapshots start by themselves by default.
pub const DEFAULT_FALLBACK_SNAPSHOTS: u32 = 3;

/// Seconds without progress after which a start fails by default.
pub const DEFAULT_START_TIMEOUT: u32 = 180;

impl BootloaderConfig {
    /// Whether the boot menu is hidden.
    #[must_use]
    pub fn menu_hidden(&self) -> bool {
        self.menu == Some(BootMenu::Hidden)
    }

    /// The package of the fallback kernel, if there is one.
    #[must_use]
    pub fn fallback_package(&self) -> Option<&str> {
        self.fallback
            .as_deref()
            .map(str::trim)
            .filter(|package| !matches!(*package, "" | "none"))
    }

    /// How often each kernel and snapshot is tried, `None` when nothing is
    /// counted.
    #[must_use]
    pub fn boot_tries(&self) -> Option<u32> {
        match self.tries.unwrap_or(DEFAULT_BOOT_TRIES) {
            0 => None,
            tries => Some(tries.min(MOST_BOOT_TRIES))
        }
    }
}

/// How the boot menu shows (`bootloader({ menu = ... })`).
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum BootMenu {
    /// Shown for `timeout` seconds at every boot.
    #[default]
    Visible,
    /// Not shown unless a key is pressed (Esc, Shift or Space while the
    /// firmware hands over), or no start is left to try.
    Hidden
}

/// Kernel lockdown (`security({ lockdown = ... })`).
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq,
)]
#[serde(rename_all = "lowercase")]
pub enum Lockdown {
    /// `integrity` when Secure Boot is on, else none.
    #[default]
    Auto,
    /// No `lockdown=` on the command line. A kernel that locks itself down
    /// under Secure Boot still does.
    Off,
    /// `lockdown=integrity`: nothing may modify the running kernel.
    Integrity,
    /// `lockdown=confidentiality`: nor read kernel memory.
    Confidentiality
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
/// What confines programs to what they need, even as root (`access_control`
/// in `security({...})`).
pub enum AccessControl {
    /// `SELinux`.
    Selinux,
    /// `AppArmor`.
    Apparmor,
    /// Neither.
    #[serde(rename = "none")]
    Off
}

impl AccessControl {
    /// Every choice, in the order to offer them.
    pub const ALL: [Self; 3] = [Self::Selinux, Self::Apparmor, Self::Off];

    /// The name `system.lua` has for it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Selinux => "selinux",
            Self::Apparmor => "apparmor",
            Self::Off => "none"
        }
    }

    /// What it is called.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Selinux => "SELinux",
            Self::Apparmor => "AppArmor",
            Self::Off => "None"
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
/// The `security({...})` block.
pub struct SecurityConfig {
    /// `SELinux`, `AppArmor` or neither. Unset: see
    /// [`crate::security::access_control`].
    #[serde(default)]
    pub access_control: Option<AccessControl>,
    /// Kernel lockdown. Unset is [`Lockdown::Auto`].
    #[serde(default)]
    pub lockdown: Option<Lockdown>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
/// The `secure_boot({...})` block: see [`crate::secure_boot`].
pub struct SecureBootConfig {
    /// Sign the boot chain: `true` requires it (a missing key or a failed
    /// signature is an error), `false` never signs. Unset signs when a key
    /// is present, and requires it when the firmware enforces Secure Boot.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Where the db key and certificate are: `"sbctl"` (the default,
    /// `/var/lib/sbctl/keys/db/db.{key,pem}`) or a directory holding
    /// `db.key` and `db.pem` (or `db.crt`).
    #[serde(default)]
    pub keys: Option<String>,
    /// Enroll Microsoft's certificates beside the owner's (for option ROMs
    /// and other systems). Used when the keys are enrolled
    /// (`sbctl enroll-keys --microsoft`); defaults to true.
    #[serde(default)]
    pub microsoft: Option<bool>,
    /// Start the boot loader through shim, for firmware that keeps its
    /// manufacturer's keys: see [`crate::shim`]. Unset keeps shim current
    /// where it is set up.
    #[serde(default)]
    pub shim: Option<bool>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
/// The `tailscale({...})` block: see [`crate::tailscale`].
pub struct TailscaleConfig {
    /// Close SSH for every other network once somebody has logged in through
    /// Tailscale.
    #[serde(default)]
    pub ssh_only: bool,
    /// The address of another control server than Tailscale's own
    /// (Headscale).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_server: Option<String>
}

impl TailscaleConfig {
    /// The control server that is not Tailscale's own; an empty one is none.
    #[must_use]
    pub fn control_server(&self) -> Option<&str> {
        self.login_server.as_deref().filter(|url| !url.is_empty())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// One entry of the `users({...})` block.
pub struct UserConfig {
    /// One-way hash of the account password.
    pub password_hash: Option<String>,
    /// Supplementary groups.
    pub groups: Option<Vec<String>>,
    /// Login shell path.
    pub shell: Option<String>,
    /// Home directory path.
    pub home: Option<String>,
    /// The person's name, shown by login screens (the passwd comment).
    #[serde(default)]
    pub full_name: Option<String>,
    /// SSH public keys that may log in as this user (`authorized_keys`
    /// lines), kept in `/etc/ssh/authorized_keys.d/<user>`.
    #[serde(default)]
    pub ssh_keys: Option<Vec<String>>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// One entry of the `groups({...})` block.
pub struct GroupConfig {
    /// Numeric group id.
    pub gid: Option<u32>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// One entry of the `services({...})` block.
pub struct ServiceConfig {
    /// Whether the unit is enabled.
    pub enable: bool
}

#[derive(Debug, Serialize, Deserialize, Clone)]
/// One entry of the `filesystems({...})` block.
pub struct FilesystemConfig {
    /// Block device or label to mount.
    pub device: String,
    /// Mount point.
    pub mount: String,
    #[serde(rename = "type")]
    /// Filesystem type.
    pub fs_type: String,
    /// Options selected by the administrator.
    pub options: Option<String>
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
/// A fully parsed `system.lua`.
pub struct SystemConfig {
    /// The `system({...})` block.
    pub system: SystemMetadata,
    /// The `bootloader({...})` block.
    pub bootloader: Option<BootloaderConfig>,
    /// Packages this record refers to.
    pub packages: Vec<String>,
    /// Packages v2.
    pub packages_v2: HashMap<String, zoi_project::config::PackageSpec>,
    /// User accounts.
    pub users: HashMap<String, UserConfig>,
    /// Supplementary groups.
    pub groups: HashMap<String, GroupConfig>,
    /// The `services({...})` block.
    pub services: HashMap<String, ServiceConfig>,
    /// The `filesystems({...})` block.
    pub filesystems: Vec<FilesystemConfig>,
    /// The `security({...})` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityConfig>,
    /// The `secure_boot({...})` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_boot: Option<SecureBootConfig>,
    /// The `tailscale({...})` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<TailscaleConfig>,
    /// The `machine({...})` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineConfig>,
    /// The Lua source the configuration was read from, kept with each
    /// system generation. `None` for a configuration built in code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Not from the file: `zoi system apply --anyway`, which goes on even if
    /// it breaks the system ([`crate::check`]). It is for one apply and never
    /// recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anyway: bool,
    /// Not from the file: Zoi's own options for one apply, which the daemon
    /// installs packages with. Never recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunOptions>
}

/// The options of the command that asks the daemon to apply a configuration.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct RunOptions {
    /// `--offline`.
    pub offline: bool,
    /// The patterns of `--overwrite`.
    pub overwrite: Vec<String>,
    /// The IDs of `--accept-advisory`.
    pub accept_advisories: Vec<String>,
    /// The packages of `--choose`.
    pub choose: Vec<String>,
    /// The packages of `--with`.
    pub with: Vec<String>,
    /// `--no-recommends`.
    pub no_recommends: bool
}

/// Parses a `system.lua` file.
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not valid Lua, or does
/// not evaluate to the shape `system.lua` is expected to produce.
pub fn load_system_lua<P: AsRef<Path>>(path: P) -> Result<SystemConfig> {
    parse_system_lua(&fs::read_to_string(path)?)
}

/// Parses the text of a `system.lua` (see [`load_system_lua`]).
///
/// # Errors
///
/// Returns an error if it is not valid Lua, or does not evaluate to the
/// shape `system.lua` is expected to produce.
pub fn parse_system_lua(content: &str) -> Result<SystemConfig> {
    let lua = Lua::new();

    let system_data =
        std::sync::Arc::new(std::sync::Mutex::new(SystemMetadata::default()));
    let bootloader_data = std::sync::Arc::new(std::sync::Mutex::new(None));
    let packages_data = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let packages_v2_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let users_data = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let groups_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let services_data =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let filesystems_data =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

    // Define 'system' function
    let s_clone = system_data.clone();
    let system_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = s_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = lua
                .from_value(Value::Table(table))
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("system", system_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'bootloader' function
    let b_clone = bootloader_data.clone();
    let bootloader_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = b_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = Some(
                lua.from_value(Value::Table(table))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
            );
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("bootloader", bootloader_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'packages' function
    let p_clone = packages_data.clone();
    let pv2_clone = packages_v2_data.clone();
    let packages_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = p_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            let mut data_v2 = pv2_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<Value, Value>() {
                let (k, v) = pair?;
                match k {
                    Value::String(s) => {
                        let key = s.to_str()?.trim().to_string();
                        let spec = lua
                            .from_value::<zoi_project::config::PackageSpec>(
                                v
                            )?;
                        data_v2.insert(key.clone(), spec.clone());
                        let mut ident = key;
                        if let Some(ver) = &spec.version {
                            if ver.starts_with('@') {
                                ident = format!("{ident}{ver}");
                            } else {
                                ident = format!("{ident}@{ver}");
                            }
                        }
                        data.push(ident);
                    }
                    Value::Integer(_) => {
                        if let Value::String(s) = v {
                            data.push(s.to_str()?.trim().to_string());
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("packages", packages_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'users' function
    let u_clone = users_data.clone();
    let users_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = u_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<String, Value>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                let spec = lua
                    .from_value::<UserConfig>(v)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.insert(k, spec);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("users", users_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'groups' function
    let g_clone = groups_data.clone();
    let groups_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = g_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<String, Value>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                let spec = lua
                    .from_value::<GroupConfig>(v)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.insert(k, spec);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("groups", groups_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'services' function
    let svc_clone = services_data.clone();
    let services_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = svc_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for pair in table.pairs::<String, Value>() {
                let (k, v) =
                    pair.map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                let spec = lua
                    .from_value::<ServiceConfig>(v)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.insert(k, spec);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("services", services_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Define 'filesystems' function
    let fs_clone = filesystems_data.clone();
    let filesystems_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = fs_clone.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            for val in table.sequence_values::<Value>() {
                let spec = lua
                    .from_value::<FilesystemConfig>(val.map_err(|e| {
                        mlua::Error::RuntimeError(e.to_string())
                    })?)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                data.push(spec);
            }
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("filesystems", filesystems_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    let security_data = std::sync::Arc::new(std::sync::Mutex::new(None));
    let security_state = security_data.clone();
    let security_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = security_state.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = Some(
                lua.from_value::<SecurityConfig>(Value::Table(table))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
            );
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("security", security_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    let secure_boot_data = std::sync::Arc::new(std::sync::Mutex::new(None));
    let secure_boot_state = secure_boot_data.clone();
    let secure_boot_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = secure_boot_state.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = Some(
                lua.from_value::<SecureBootConfig>(Value::Table(table))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
            );
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("secure_boot", secure_boot_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    let tailscale_data = std::sync::Arc::new(std::sync::Mutex::new(None));
    let tailscale_state = tailscale_data.clone();
    let tailscale_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = tailscale_state.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = Some(
                lua.from_value::<TailscaleConfig>(Value::Table(table))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
            );
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("tailscale", tailscale_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    let machine_data = std::sync::Arc::new(std::sync::Mutex::new(None));
    let machine_state = machine_data.clone();
    let machine_fn = lua
        .create_function(move |lua, table: Table| {
            let mut data = machine_state.lock().map_err(|_| {
                mlua::Error::runtime(
                    "system.lua configuration state is poisoned"
                )
            })?;
            *data = Some(
                lua.from_value::<MachineConfig>(Value::Table(table))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
            );
            Ok(())
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("machine", machine_fn)
        .map_err(|e| anyhow!(e.to_string()))?;

    lua.load(content)
        .exec()
        .map_err(|e| anyhow!("Failed to execute system.lua: {e}"))?;

    let mut config = SystemConfig {
        anyway: false,
        run: None,
        system: system_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        bootloader: bootloader_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        packages: packages_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        packages_v2: packages_v2_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        users: users_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        groups: groups_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        services: services_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        filesystems: filesystems_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        security: security_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        secure_boot: secure_boot_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        tailscale: tailscale_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        machine: machine_data
            .lock()
            .map_err(|_| anyhow!("system.lua configuration state is poisoned"))?
            .clone(),
        source: Some(content.to_string())
    };
    // The fallback kernel is installed as long as it is named.
    let fallback = config
        .bootloader
        .as_ref()
        .and_then(BootloaderConfig::fallback_package)
        .map(str::to_string);
    if let Some(package) = fallback
        && !config.packages.contains(&package)
    {
        config.packages.push(package);
    }
    Ok(config)
}
