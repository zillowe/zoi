//! This computer and this user as `system.lua` and `home.lua` declare them,
//! and Zoi's own configuration: what there is to set, for the pages that
//! show it.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;
use serde_json::{Map, Value, json};
use zoi_core::config_settings::{self as settings, Kind, SETTINGS, Setting};
use zoi_core::types::Config;
use zoi_system::home::desktop::{Desktop, name_of};
use zoi_system::home::dotfile::Dotfile;
use zoi_system::home::files;
use zoi_system::home::generations::{Generation, Generations};
use zoi_system::home::record::Store;
use zoi_system::home::services::HomeService;

use crate::form::{Field, Group, Takes, Target};

/// What is read of the configuration files.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Personal {
    /// Whether this system is described by a `system.lua`.
    pub managed: bool,
    /// The user's `home.lua`; empty when there is none.
    pub home: Value,
    /// What is wrong with it, if anything.
    pub home_error: Option<String>,
    /// Whether there is a `home.lua`.
    pub has_home: bool,
    /// The files it put in place that were changed since, by their paths in
    /// the home folder.
    pub changed: Vec<String>,
    /// The times it was applied, the last one first.
    pub earlier: Vec<Generation>,
    /// What Zoi goes by for this user: each setting's value by its key.
    pub config: Value,
    /// The same as the system's file has it.
    pub system_config: Value,
    /// The settings the user's own file has.
    pub own: HashSet<String>,
    /// The settings the system's file has.
    pub system_own: HashSet<String>,
    /// The settings the user may not change.
    pub locked: HashSet<String>
}

/// A `home.lua` that declares nothing.
#[must_use]
pub fn empty_home() -> Value {
    json!({
        "packages": [], "dotfiles": {}, "env": {}, "services": {},
        "desktop": {}
    })
}

/// Where the user's `home.lua` is, or would be.
#[must_use]
pub fn home_file() -> Option<PathBuf> {
    let home = zoi_core::utils::get_user_home()?;
    Some(home.join(".config/zoi/home.lua"))
}

/// Reads the configuration files. What only the administrator may read is
/// left out.
#[must_use]
pub fn read() -> Personal {
    let mut found = Personal {
        managed: zoi_core::utils::is_zoios()
            && std::path::Path::new("/etc/zoi/system.lua").exists(),
        home: empty_home(),
        ..Personal::default()
    };
    if let Some(path) = home_file() {
        found.has_home = path.exists();
        if found.has_home {
            match read_home(&path) {
                Ok(value) => found.home = value,
                Err(e) => found.home_error = Some(format!("{e:#}"))
            }
        }
        (found.changed, found.earlier) =
            applied(&zoi_system::home::real_path(&path));
    }
    zoi_core::utils::invalidate_run_caches();
    let config = zoi_core::config::read_config().unwrap_or_default();
    let usual = Config::default();
    let user_file = settings::path(false).ok();
    let system_file = settings::path(true).ok();
    let mut mine = Map::new();
    let mut everyones = Map::new();
    for setting in SETTINGS {
        let key = setting.key.to_string();
        let own = |file: &Option<std::path::PathBuf>| {
            file.as_deref()
                .and_then(|f| settings::own_value(f, setting).ok().flatten())
        };
        if own(&user_file).is_some() {
            found.own.insert(key.clone());
        }
        let theirs = own(&system_file);
        if theirs.is_some() {
            found.system_own.insert(key.clone());
        }
        if setting.is_locked(&config) {
            found.locked.insert(key.clone());
        }
        mine.insert(key.clone(), json!(setting.value(&config)));
        everyones.insert(
            key,
            json!(theirs.unwrap_or_else(|| setting.value(&usual)))
        );
    }
    found.config = Value::Object(mine);
    found.system_config = Value::Object(everyones);
    found
}

/// The files the `home.lua` at `file` put in place that were changed since,
/// and the times it was applied, the last one first.
fn applied(file: &std::path::Path) -> (Vec<String>, Vec<Generation>) {
    let (Ok(store), Some(home)) =
        (Store::open(), zoi_core::utils::get_user_home())
    else {
        return Default::default();
    };
    let changed = store
        .load(false)
        .map(|loaded| files::changed(&home, &loaded.record, file))
        .unwrap_or_default();
    let mut earlier = Generations::of(&store).list().unwrap_or_default();
    earlier.retain(|one| one.file == file);
    earlier.reverse();
    (changed, earlier)
}

/// How the dotfile of the file `key` is called in the `home.lua` `now`; there
/// is none for the files with the variables, say.
#[must_use]
pub fn dotfile_named(now: &Value, key: &str) -> Option<String> {
    now.get("dotfiles")?
        .as_object()?
        .keys()
        .find(|name| files::normal_key(name).is_ok_and(|name| name == key))
        .cloned()
}

impl Personal {
    /// Notes that the user's own file has `value` for the setting `key`.
    pub fn note(&mut self, key: &str, value: Option<Value>) {
        if value.is_some() {
            self.own.insert(key.to_string());
        } else {
            self.own.remove(key);
        }
        let value = value
            .or_else(|| self.system_config.get(key).cloned())
            .unwrap_or_default();
        if !self.config.is_object() {
            self.config = json!({});
        }
        if let Some(all) = self.config.as_object_mut() {
            all.insert(key.to_string(), value);
        }
    }
}

/// Changes a setting in the user's own file.
///
/// # Errors
///
/// Returns an error if the file is not valid or cannot be written.
pub fn change_mine(key: &str, value: Option<&Value>) -> Result<()> {
    let setting = Setting::find(key)
        .ok_or_else(|| anyhow::anyhow!("Zoi has no setting {key}"))?;
    let value = value.map(serde_yaml::to_value).transpose()?;
    settings::change(&settings::path(false)?, &[(setting, value)])
}

/// Reads a `home.lua`.
///
/// # Errors
///
/// Returns an error if it cannot be read or has a mistake.
pub fn read_home(path: &std::path::Path) -> Result<Value> {
    Ok(serde_json::to_value(zoi_system::home::load_home_lua(
        path
    )?)?)
}

// MARK: Zoi's configuration

/// What a setting of Zoi takes.
fn takes(setting: &Setting) -> Takes {
    match setting.kind {
        Kind::Switch => Takes::Switch,
        Kind::Number(most) => Takes::Number(most),
        Kind::Choice(choices) => Takes::one_of(choices),
        Kind::Text => Takes::Text,
        Kind::List => Takes::List
    }
}

/// Zoi's settings, for this user or for everyone. `now` has their values;
/// `managed` is whether the settings of a `ZoiOS` system mean anything.
#[must_use]
pub fn config(
    personal: &Personal,
    now: &Value,
    everyone: bool,
    managed: bool
) -> Vec<Group> {
    settings::Group::ALL
        .into_iter()
        .filter(|group| managed || *group != settings::Group::System)
        .map(|group| Group {
            title: group.title().to_string(),
            fields: SETTINGS
                .iter()
                .filter(|s| {
                    s.group == group && (everyone || !s.is_system_only())
                })
                .map(|setting| Field {
                    target: if everyone {
                        Target::SystemConfig
                    } else {
                        Target::MyConfig
                    },
                    path: vec![setting.key.to_string()],
                    title: setting.title.to_string(),
                    about: setting.about.to_string(),
                    takes: takes(setting),
                    value: now.get(setting.key).cloned().unwrap_or_else(|| {
                        json!(setting.value(&Config::default()))
                    }),
                    locked: !everyone && personal.locked.contains(setting.key),
                    own: if everyone {
                        now.get(setting.key).is_some()
                            && personal.system_own.contains(setting.key)
                    } else {
                        personal.own.contains(setting.key)
                    }
                })
                .collect(),
            ..Group::default()
        })
        .filter(|group| !group.fields.is_empty())
        .collect()
}

// MARK: system.lua and home.lua

/// Makes the fields of a file.
struct Maker<'a> {
    /// The file.
    target: Target,
    /// What it says.
    now: &'a Value
}

impl Maker<'_> {
    /// The setting at `path`.
    fn field(
        &self,
        path: &[&str],
        title: &str,
        about: &str,
        takes: Takes
    ) -> Field {
        let path: Vec<String> = path.iter().map(ToString::to_string).collect();
        let value = crate::form::look_up(self.now, &path)
            .cloned()
            .unwrap_or_default();
        Field {
            target: self.target,
            own: !value.is_null() && !matches!(takes, Takes::Choice(_)),
            path,
            title: title.to_string(),
            about: about.to_string(),
            takes,
            value,
            locked: false
        }
    }

    /// `block`'s entry `name`, if it is one of these.
    fn entry<T: serde::de::DeserializeOwned>(
        &self,
        block: &str,
        name: &str
    ) -> Option<T> {
        let value = self.now.get(block)?.get(name)?;
        serde_json::from_value(value.clone()).ok()
    }

    /// The dotfiles of a `home.lua`: where a link leads can be changed, the
    /// rest is in the file.
    fn dotfiles(&self) -> Vec<Field> {
        const BLOCK: &str = "dotfiles";
        self.names(BLOCK)
            .iter()
            .map(|name| match self.entry::<Dotfile>(BLOCK, name) {
                Some(dotfile @ Dotfile::Table(_)) => {
                    if dotfile.link().is_some() {
                        let path = [BLOCK, name, "source"];
                        return self.field(&path, name, "", Takes::Text);
                    }
                    Field {
                        value: dotfile.origin().into(),
                        ..self.field(&[BLOCK, name], name, "", Takes::Open)
                    }
                }
                _ => self.field(&[BLOCK, name], name, "", Takes::Text)
            })
            .collect()
    }

    /// The services of a `home.lua`.
    fn services(&self) -> Vec<Field> {
        const BLOCK: &str = "services";
        self.names(BLOCK)
            .iter()
            .map(|name| {
                let service: HomeService =
                    self.entry(BLOCK, name).unwrap_or_default();
                let about = service.run.clone().unwrap_or_default();
                Field {
                    // It can be on without a word about that.
                    value: service.is_enabled().into(),
                    ..self.field(
                        &[BLOCK, name, "enable"],
                        name,
                        &about,
                        Takes::Switch
                    )
                }
            })
            .collect()
    }

    /// The desktop's settings of a `home.lua`.
    fn desktop(&self) -> Vec<Field> {
        let desktop: Desktop = self
            .now
            .get("desktop")
            .and_then(|block| serde_json::from_value(block.clone()).ok())
            .unwrap_or_default();
        desktop
            .settings()
            .into_iter()
            .map(|(place, written)| {
                let mut path = vec!["desktop"];
                path.extend(place.iter().map(String::as_str));
                let field =
                    self.field(&path, &name_of(&place), "", Takes::Text);
                match field.value {
                    Value::Bool(_) => Field {
                        takes: Takes::Switch,
                        ..field
                    },
                    Value::String(_) => field,
                    _ => Field {
                        takes: Takes::Open,
                        value: written.into(),
                        ..field
                    }
                }
            })
            .collect()
    }

    /// The names in the block `block`, in order.
    fn names(&self, block: &str) -> Vec<String> {
        let mut names: Vec<String> = match self.now.get(block) {
            Some(Value::Object(all)) => all.keys().cloned().collect(),
            Some(Value::Array(all)) => all
                .iter()
                .filter_map(|i| Some(i.get("mount")?.as_str()?.to_string()))
                .collect(),
            _ => Vec::new()
        };
        names.sort();
        names
    }
}

/// What `system.lua` declares, but for its packages.
#[must_use]
#[rustfmt::skip]
pub fn system(now: &Value) -> Vec<Group> {
    let make = Maker { target: Target::Machine, now };
    let text = |path: &[&str], title: &str, about: &str| make.field(path, title, about, Takes::Text);
    let group = |title: &str, about: &str, fields: Vec<Field>| Group {
        title: title.to_string(), about: about.to_string(), fields, ..Group::default()
    };
    let mut groups = vec![
        group("This computer", "", vec![
            text(&["system", "hostname"], "Name", "What this computer is called on the network."),
            text(&["system", "timezone"], "Time zone", "Such as Europe/Berlin."),
            make.field(&["system", "ntp"], "Set the clock by the network", "Keeps the time right by itself.", Takes::maybe()),
            make.field(&["system", "network"], "Network", "Whether the system sets up wired connections itself.",
                Takes::one_of(&[("", "Not managed"), ("networkd", "Automatic"), ("none", "None")])),
            make.field(&["system", "dns"], "DNS", "Who looks up the addresses of websites. Quad9 and Cloudflare are asked over an encrypted connection; Quad9 also blocks malicious sites.",
                // Servers of one's own are a list.
                if now.pointer("/system/dns").is_some_and(Value::is_array) { Takes::List } else {
                    Takes::one_of(&[("", "Not managed"), ("quad9", "Quad9"), ("cloudflare", "Cloudflare"), ("network", "The network's own")])
                }),
        ]),
        group("Language and keyboard", "", vec![
            text(&["system", "locale"], "Language and formats", "Such as en_US.UTF-8."),
            make.field(&["system", "locales"], "Languages available", "Those besides the one in use, for other users.", Takes::List),
            text(&["system", "keyboard", "layout"], "Keyboard layout", "Such as us, or us,de for two."),
            text(&["system", "keyboard", "variant"], "Keyboard variant", "Such as dvorak."),
            text(&["system", "keyboard", "model"], "Keyboard model", "Such as pc105."),
            text(&["system", "keyboard", "options"], "Keyboard options", "Such as ctrl:nocaps."),
            text(&["system", "keymap"], "Keyboard in the text console", "Such as us."),
            text(&["system", "console_font"], "Font of the text console", "Such as ter-v16n."),
        ]),
        group("Starting up", "Changes are used the next time this computer starts.", vec![
            make.field(&["bootloader", "type"], "Boot loader", "What starts the system.",
                Takes::one_of(&[("systemd-boot", "systemd-boot"), ("grub2", "GRUB"), ("limine", "Limine")])),
            make.field(&["bootloader", "menu"], "Boot menu", "Hidden, it shows on a key press or after a failed start.",
                Takes::one_of(&[("", "Automatic"), ("visible", "Shown"), ("hidden", "Hidden")])),
            make.field(&["bootloader", "timeout"], "Seconds the menu waits", "", Takes::Number(3600)),
            make.field(&["bootloader", "tries"], "Tries of a new kernel", "How often it may fail before the one before it is started. 3 when not set; 0 turns this off.", Takes::Number(100)),
            make.field(&["bootloader", "uki"], "One file for each kernel", "Unified kernel images, with systemd-boot only.", Takes::Switch),
            text(&["system", "kernel_params"], "Kernel parameters", "Added to the kernel's command line."),
        ]),
        group("Security", "", vec![
            make.field(&["security", "access_control"], "Access control", "Limits what programs can reach, even when someone breaks into one.",
                Takes::one_of(&[("", "Automatic"), ("selinux", "SELinux"), ("apparmor", "AppArmor"), ("none", "None")])),
            make.field(&["security", "lockdown"], "Kernel lockdown", "Stops even the administrator from changing the running kernel.",
                Takes::one_of(&[("auto", "Automatic"), ("off", "Off"), ("integrity", "Integrity"), ("confidentiality", "Confidentiality")])),
            make.field(&["secure_boot", "enabled"], "Sign for Secure Boot", "On, a file that cannot be signed is an error.", Takes::maybe()),
            text(&["secure_boot", "keys"], "Secure Boot keys", "sbctl, or the folder with db.key and db.pem."),
            make.field(&["secure_boot", "microsoft"], "Keep Microsoft's certificates", "Some graphics cards and other systems need them.", Takes::maybe()),
            make.field(&["secure_boot", "shim"], "Start through shim", "For firmware that keeps its own keys. Your key is confirmed once, at the next start.", Takes::maybe()),
            make.field(&["tailscale", "ssh_only"], "SSH only through Tailscale", "SSH closes for other networks after the first login through Tailscale.", Takes::Switch),
            text(&["tailscale", "login_server"], "Tailscale control server", "The address of your own one (Headscale). Empty is Tailscale's."),
        ]),
        group("Looking after itself", "What keeps a computer going that nobody sits at, such as a server.", vec![
            make.field(&["machine", "ssh_passwords"], "Passwords over SSH", "Off, only keys work. Passwords stay on as long as no administrator can log in with one.", Takes::maybe()),
            make.field(&["machine", "sleep"], "Sleep", "Off, nothing suspends this computer, and closing its lid does nothing.", Takes::maybe()),
            make.field(&["machine", "watchdog"], "Restart when it freezes", "Through the hardware's watchdog. Only with Sleep off.", Takes::Switch),
            make.field(&["machine", "notes"], "Notes at login", "That the kernel crashed, or a network card has no driver.", Takes::Switch),
            make.field(&["machine", "strict_container_ports"], "Close ports of containers", "A port that a container publishes opens once firewalld forwards it too. Podman as root cannot publish ports then.", Takes::maybe()),
            make.field(&["machine", "charge_limit"], "Stop charging at", "In percent, from 50 to 100. A battery that stays plugged in lives longer at 80.", Takes::Number(100)),
        ]),
    ];

    for name in make.names("users") {
        let at = |key: &'static str| ["users".to_string(), name.clone(), key.to_string()];
        let of = |key, title: &str, about: &str, takes| {
            let path = at(key);
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            make.field(&path, title, about, takes)
        };
        groups.push(Group {
            title: format!("User {name}"),
            fields: vec![
                of("full_name", "Full name", "Shown when logging in.", Takes::Text),
                of("password_hash", "Password", "Only a hash of it is kept.", Takes::Password),
                of("groups", "Groups", "wheel may act as the administrator.", Takes::List),
                of("shell", "Shell", "What a terminal starts.", Takes::Text),
                of("home", "Home folder", "", Takes::Text),
                of("ssh_keys", "SSH keys", "Public keys that may log in from elsewhere.", Takes::List)
            ],
            removable: Some(vec!["users".to_string(), name]),
            ..Group::default()
        });
    }
    groups.push(Group {
        title: "Users".to_string(),
        about: "Everyone who can log in.".to_string(),
        adds: Some(("users", "Add a user")),
        ..Group::default()
    });

    let mut services = Group {
        title: "Services".to_string(),
        about: "What runs in the background from the start.".to_string(),
        adds: Some(("services", "Add a service")),
        ..Group::default()
    };
    for name in make.names("services") {
        services.fields.push(make.field(&["services", &name, "enable"], &name, "", Takes::Switch));
    }
    groups.push(services);

    let mut own_groups = Group {
        title: "Groups".to_string(),
        about: "Groups besides those packages bring.".to_string(),
        adds: Some(("groups", "Add a group")),
        ..Group::default()
    };
    for name in make.names("groups") {
        own_groups.fields.push(make.field(&["groups", &name, "gid"], &name, "Its number; chosen by itself when not set.", Takes::Number(65_533)));
    }
    groups.push(own_groups);

    for name in make.names("filesystems") {
        let of = |key: &str, title: &str, about: &str| {
            make.field(&["filesystems", &name, key], title, about, Takes::Text)
        };
        groups.push(Group {
            title: format!("Drive at {name}"),
            fields: vec![
                of("device", "Device", "Such as UUID=…, LABEL=data or /dev/sdb1."),
                of("type", "Kind", "Such as ext4, btrfs or vfat."),
                of("options", "Options", "Such as noatime,compress=zstd.")
            ],
            // The system does not start without it.
            removable: (name != "/").then(|| vec!["filesystems".to_string(), name.clone()]),
            ..Group::default()
        });
    }
    groups.push(Group {
        title: "Drives".to_string(),
        about: "What is mounted when this computer starts.".to_string(),
        adds: Some(("filesystems", "Add a drive")),
        ..Group::default()
    });
    groups
}

/// What `home.lua` declares, but for its packages.
#[must_use]
pub fn home(now: &Value) -> Vec<Group> {
    let make = Maker {
        target: Target::Home,
        now
    };
    let desktop = Group {
        title: "Desktop".to_string(),
        about: "Settings of GNOME and KDE.".to_string(),
        fields: make.desktop(),
        ..Group::default()
    };
    let mut groups = vec![
        Group {
            title: "Dotfiles".to_string(),
            about: "Files in your home folder that lead to where you keep \
                    them, or that Zoi writes."
                .to_string(),
            fields: make.dotfiles(),
            adds: Some(("dotfiles", "Add a dotfile")),
            ..Group::default()
        },
        Group {
            title: "Environment".to_string(),
            about: "Variables for your shell.".to_string(),
            fields: make
                .names("env")
                .iter()
                .map(|name| make.field(&["env", name], name, "", Takes::Text))
                .collect(),
            adds: Some(("env", "Add a variable")),
            ..Group::default()
        },
        Group {
            title: "Background services".to_string(),
            about: "What runs while you are logged in.".to_string(),
            fields: make.services(),
            adds: Some(("services", "Add a service")),
            ..Group::default()
        },
    ];
    // Nothing can be added to it here.
    if !desktop.fields.is_empty() {
        groups.push(desktop);
    }
    groups
}

/// What is asked for to add something to `block`: the first line's name,
/// the second's if there is one, and the change they make.
#[must_use]
pub fn questions(block: &str) -> &'static [(&'static str, &'static str)] {
    match block {
        "users" => &[("Name", "alex")],
        "services" => &[("Service", "sshd.service")],
        "groups" => &[("Name", "video")],
        "filesystems" => &[
            ("Mount point", "/data"),
            ("Device", "UUID=… or /dev/sdb1"),
            ("Kind", "ext4")
        ],
        "dotfiles" => &[
            ("File in your home folder", ".zshrc"),
            ("Where it is kept", "~/dotfiles/zshrc")
        ],
        "env" => &[("Name", "EDITOR"), ("Value", "nvim")],
        _ => &[]
    }
}

/// The setting that `answers` to [`questions`] add to `block`.
///
/// # Errors
///
/// Returns what is wrong with them.
pub fn addition(
    block: &str,
    answers: &[String]
) -> Result<(Vec<String>, Value), String> {
    let answers: Vec<&str> = answers.iter().map(|a| a.trim()).collect();
    if answers.iter().any(|a| a.is_empty()) {
        return Err("Fill in every line.".to_string());
    }
    let name = answers.first().copied().unwrap_or_default();
    let other = |index: usize| answers.get(index).copied().unwrap_or_default();
    let is_name = |text: &str| {
        text.len() <= 32
            && text.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && text.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c)
            })
    };
    let value = match block {
        "users" | "groups" if !is_name(name) => {
            return Err("A name has small letters, digits, - and _, and \
                        starts with a letter."
                .to_string());
        }
        "users" | "groups" => json!({}),
        "services" => json!({"enable": true}),
        "filesystems" if !name.starts_with('/') => {
            return Err("A mount point starts with /.".to_string());
        }
        "filesystems" => json!({"device": other(1), "type": other(2)}),
        _ => other(1).into()
    };
    Ok((vec![block.to_string(), name.to_string()], value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_lua_becomes_a_form() {
        let now = serde_json::to_value(
            zoi_system::config::parse_system_lua(
                "system({ hostname = 'pc' })\nusers({ alex = { groups = \
                 {'wheel'} } })\nservices({ ['sshd.service'] = { enable = \
                 true } })\nfilesystems({ { device = 'a', mount = '/', type = \
                 'ext4' } })"
            )
            .expect("valid")
        )
        .expect("a value");
        let groups = system(&now);
        let shown = |title: &str, field: &str| {
            groups
                .iter()
                .find(|g| g.title == title)
                .and_then(|g| g.fields.iter().find(|f| f.title == field))
                .map(Field::shown)
        };
        assert_eq!(shown("This computer", "Name").as_deref(), Some("pc"));
        assert_eq!(shown("User alex", "Groups").as_deref(), Some("wheel"));
        assert_eq!(shown("Services", "sshd.service").as_deref(), Some("On"));
        assert_eq!(shown("Drive at /", "Kind").as_deref(), Some("ext4"));
    }

    /// Entries that are tables are shown for what they are, and what can be
    /// changed on the page is where the file has it.
    #[test]
    fn a_home_lua_becomes_a_form() {
        let text = "dotfiles({
                a = '~/a', b = { source = '~/b' }, c = { text = 'secret' }
            })
            services({ d = { run = 'x' }, e = { enable = false } })
            desktop({ gnome = { ['org.x'] = { f = true, g = { 1, 2 } } } })";
        let config = zoi_system::home::parse_home_lua_at(
            text,
            std::path::Path::new("/x/home.lua")
        )
        .expect("valid");
        let now = serde_json::to_value(config).expect("a value");
        let shown: Vec<_> = home(&now)
            .iter()
            .flat_map(|group| &group.fields)
            .map(|field| (field.id(), field.shown()))
            .collect();
        let expected = [
            ("dotfiles.a", "~/a"),
            ("dotfiles.b.source", "~/b"),
            ("dotfiles.c", "written by Zoi"),
            ("services.d.enable", "On"),
            ("services.e.enable", "Off"),
            ("desktop.gnome.org.x.f", "On"),
            ("desktop.gnome.org.x.g", "[1, 2]")
        ]
        .map(|(id, value)| (id.to_string(), value.to_string()));
        assert_eq!(shown, expected);
    }

    /// Every setting shown is one `system.lua` takes, with a value of the
    /// kind it takes.
    #[test]
    fn every_setting_can_be_set() {
        use zoi_system::edit::{Change, File, edit};
        let source = "users({ alex = {} })\ngroups({ video = {} \
                      })\nservices({ ['a.service'] = { enable = false } \
                      })\nfilesystems({ { device = 'a', mount = '/d', type = \
                      'ext4' } })\n";
        let now = serde_json::to_value(
            zoi_system::config::parse_system_lua(source).expect("valid")
        )
        .expect("a value");
        for field in system(&now).into_iter().flat_map(|g| g.fields) {
            let value = match &field.takes {
                Takes::Switch => json!(true),
                Takes::Number(_) => json!(7),
                Takes::Choice(all) => {
                    all.last().map(|(v, _)| v.clone()).unwrap_or_default()
                }
                Takes::List => json!(["x"]),
                Takes::Text | Takes::Password | Takes::Open => json!("x")
            };
            edit(
                File::System,
                source,
                &[Change::Set {
                    path: field.path.clone(),
                    value
                }]
            )
            .unwrap_or_else(|e| panic!("{}: {e:#}", field.id()));
        }
    }

    #[test]
    fn additions_are_checked() {
        let answers = |all: &[&str]| {
            all.iter().map(ToString::to_string).collect::<Vec<_>>()
        };
        assert!(addition("users", &answers(&["Alex B"])).is_err());
        assert!(addition("users", &answers(&["alex"])).is_ok());
        assert!(addition("env", &answers(&["EDITOR", ""])).is_err());
        assert!(
            addition("filesystems", &answers(&["data", "a", "ext4"])).is_err()
        );
        for block in ["users", "services", "groups", "filesystems", "env"] {
            assert!(!questions(block).is_empty(), "{block}");
        }
    }

    #[test]
    fn a_user_sees_no_policy() {
        let personal = Personal::default();
        let titles = |everyone, managed| {
            config(&personal, &json!({}), everyone, managed)
                .into_iter()
                .map(|g| g.title)
                .collect::<Vec<_>>()
        };
        assert!(titles(true, true).contains(&"Policy".to_string()));
        assert!(!titles(false, true).contains(&"Policy".to_string()));
        assert!(!titles(false, false).contains(&"System".to_string()));
    }
}
