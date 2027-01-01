//! What a change of configuration does, by section: the output of
//! `zoi system apply --dry-run`, `zoi system distro build --dry-run` and
//! `zoi system diff`, and of the same for `zoi home`.
//!
//! A dry run compares `system.lua` with the system itself
//! ([`crate::apply::apply_configuration`]); a diff compares it with another
//! configuration ([`Plan::between`]). No password hash is ever shown.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;

use colored::Colorize;
use serde::Serialize;
use serde_json::{Map, Value};
use zoi_project::config::PackageSpec;

use crate::config::{SystemConfig, UserConfig};
use crate::home::HomeConfig;
use crate::home::desktop::name_of;
use crate::home::dotfile::Dotfile;
use crate::home::services::HomeService;

/// The title of the section for packages.
pub const PACKAGES: &str = "Packages";
/// The title of the section for accounts.
pub const ACCOUNTS: &str = "Users and groups";
/// The title of the section for settings.
pub const SETTINGS: &str = "Settings";
/// The title of the section for services.
pub const SERVICES: &str = "Services";
/// The title of the section for the files of a home directory.
pub const FILES: &str = "Files";
/// The title of the section for environment variables.
pub const VARIABLES: &str = "Variables";

/// The title of the section about applications from Flathub.
pub const FLATPAK: &str = "Flatpak";

/// The title of the section about settings of the desktop.
pub const DESKTOP: &str = "Desktop";
/// The title of the section for the boot files.
pub const BOOT: &str = "Boot";

/// What happens to the thing a [`Change`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// It is new.
    Add,
    /// It goes.
    Remove,
    /// It becomes another.
    Change,
    /// Nothing: this only explains.
    Note
}

impl Kind {
    /// The sign before the line.
    #[must_use]
    pub fn sign(self) -> char {
        match self {
            Self::Add => '+',
            Self::Remove => '-',
            Self::Change => '~',
            Self::Note => ' '
        }
    }
}

/// One line of a [`Section`], with the lines of a file under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// What happens.
    pub kind: Kind,
    /// To what.
    pub text: String,
    /// The lines a file loses (`- ...`) and gets (`+ ...`).
    pub lines: Vec<String>
}

impl Change {
    /// A change of `kind`. Control characters in `text`, which may come from
    /// a file, do not reach the terminal.
    fn new(kind: Kind, text: &str) -> Self {
        Self {
            kind,
            text: printable(text),
            lines: Vec::new()
        }
    }

    /// Something new.
    #[must_use]
    pub fn add(text: &str) -> Self {
        Self::new(Kind::Add, text)
    }

    /// Something that goes.
    #[must_use]
    pub fn remove(text: &str) -> Self {
        Self::new(Kind::Remove, text)
    }

    /// Something that becomes another.
    #[must_use]
    pub fn update(text: &str) -> Self {
        Self::new(Kind::Change, text)
    }

    /// An explanation.
    #[must_use]
    pub fn note(text: &str) -> Self {
        Self::new(Kind::Note, text)
    }

    /// The file `path` (new when there is no `old` text) becoming `new`.
    #[must_use]
    pub fn file(path: &str, old: Option<&str>, new: &str) -> Self {
        let kind = if old.is_some() {
            Kind::Change
        } else {
            Kind::Add
        };
        Self {
            lines: changed_lines(old.unwrap_or_default(), new),
            ..Self::new(kind, path)
        }
    }
}

/// `text` without control characters.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The lines only `old` has and then those only `new` has, without the empty
/// ones.
fn changed_lines(old: &str, new: &str) -> Vec<String> {
    let only_in = |text: &str, other: &str, sign: char| {
        let mut others: BTreeMap<&str, usize> = BTreeMap::new();
        for line in other.lines() {
            *others.entry(line).or_default() += 1;
        }
        let mut only = Vec::new();
        for line in text.lines() {
            match others.get_mut(line) {
                Some(left) if *left > 0 => *left -= 1,
                _ if line.trim().is_empty() => {}
                _ => only.push(format!("{sign} {}", printable(line)))
            }
        }
        only
    };
    let mut lines = only_in(old, new, '-');
    lines.extend(only_in(new, old, '+'));
    lines
}

/// The changes to one part of the system.
#[derive(Debug, Clone, Serialize)]
pub struct Section {
    /// Its title, such as [`PACKAGES`].
    pub title: &'static str,
    /// Its changes.
    pub changes: Vec<Change>
}

/// What a change of configuration does.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    /// The changes, by section.
    pub sections: Vec<Section>,
    /// What does not stop it, but should be known.
    pub warnings: Vec<String>,
    /// What cannot be done.
    pub problems: Vec<String>
}

impl Plan {
    /// Adds a section after the others.
    pub fn push(&mut self, title: &'static str, changes: Vec<Change>) {
        self.sections.push(Section { title, changes });
    }

    /// Whether nothing changes; notes do not count.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sections
            .iter()
            .flat_map(|section| &section.changes)
            .all(|change| change.kind == Kind::Note)
    }

    /// The changes of the section `title`.
    #[must_use]
    pub fn section(&self, title: &str) -> &[Change] {
        self.sections
            .iter()
            .find(|section| section.title == title)
            .map(|section| section.changes.as_slice())
            .unwrap_or_default()
    }

    /// What declaring `new` instead of `old` changes. This says nothing
    /// about the system itself, which may differ from both.
    #[must_use]
    pub fn between(old: &SystemConfig, new: &SystemConfig) -> Self {
        let mut plan = Self::default();
        plan.push(PACKAGES, declared_packages(old, new));
        plan.push(ACCOUNTS, declared_accounts(old, new));
        plan.push(SETTINGS, declared_settings(old, new));
        plan.push(SERVICES, declared_services(old, new));
        plan.push(BOOT, declared_boot(old, new));
        plan
    }

    /// What the `home.lua` `new` declares instead of `old`. This says nothing
    /// about the computer. The values of secrets are left out.
    #[must_use]
    pub fn between_homes(old: &HomeConfig, new: &HomeConfig) -> Self {
        let mut plan = Self::default();
        plan.push(
            PACKAGES,
            listed_packages(
                (&old.packages, &old.packages_v2),
                (&new.packages, &new.packages_v2)
            )
        );
        plan.push(FILES, declared_dotfiles(&old.dotfiles, &new.dotfiles));
        plan.push(VARIABLES, declared_env(&old.env, &new.env));
        plan.push(
            SERVICES,
            declared_home_services(&old.services, &new.services)
        );
        let desktop = |home: &HomeConfig| {
            let settings: Map<String, Value> = home
                .desktop
                .settings()
                .into_iter()
                .map(|(place, value)| (name_of(&place), Value::String(value)))
                .collect();
            Value::Object(settings)
        };
        plan.push(DESKTOP, value_changes("", &desktop(old), &desktop(new)));
        plan
    }

    /// Prints the sections that have changes, the warnings and the problems.
    pub fn print(&self) {
        for section in &self.sections {
            if section.changes.is_empty() {
                continue;
            }
            println!("\n{}", section.title.bold());
            for change in &section.changes {
                let line = format!("{} {}", change.kind.sign(), change.text);
                println!("  {}", colored_line(&line, change.kind));
                for line in &change.lines {
                    let kind = if line.starts_with('-') {
                        Kind::Remove
                    } else {
                        Kind::Add
                    };
                    println!("      {}", colored_line(line, kind));
                }
            }
        }
        if !self.warnings.is_empty() || !self.problems.is_empty() {
            println!();
        }
        for warning in &self.warnings {
            println!("{} {warning}", "Warning:".yellow());
        }
        for problem in &self.problems {
            eprintln!("{} {problem}", "Error:".red().bold());
        }
    }
}

/// `line` in the color of `kind`.
fn colored_line(line: &str, kind: Kind) -> colored::ColoredString {
    match kind {
        Kind::Add => line.green(),
        Kind::Remove => line.red(),
        Kind::Change => line.yellow(),
        Kind::Note => line.dimmed()
    }
}

/// `value` as JSON. What cannot be is as good as not set.
fn json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// Whether `value` says nothing.
fn is_unset(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.values().all(is_unset),
        _ => false
    }
}

/// A value as a person writes it: text without quotes, lists by their items.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            items.iter().map(shown).collect::<Vec<_>>().join(", ")
        }
        other => other.to_string()
    }
}

/// The settings that differ between `old` and `new`, named by their path
/// from `name`.
fn value_changes(name: &str, old: &Value, new: &Value) -> Vec<Change> {
    if old == new || (is_unset(old) && is_unset(new)) {
        return Vec::new();
    }
    if old.is_object() || new.is_object() {
        let empty = Map::new();
        let old = old.as_object().unwrap_or(&empty);
        let new = new.as_object().unwrap_or(&empty);
        let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        return keys
            .into_iter()
            .flat_map(|key| {
                value_changes(
                    &if name.is_empty() {
                        key.clone()
                    } else {
                        format!("{name}.{key}")
                    },
                    old.get(key).unwrap_or(&Value::Null),
                    new.get(key).unwrap_or(&Value::Null)
                )
            })
            .collect();
    }
    vec![if is_unset(old) {
        Change::add(&format!("{name}: {}", shown(new)))
    } else if is_unset(new) {
        Change::remove(&format!("{name}: {}", shown(old)))
    } else {
        Change::update(&format!("{name}: {} -> {}", shown(old), shown(new)))
    }]
}

/// What only `old` has, removed, and what only `new` has, added.
fn list_changes<'a>(
    old: impl IntoIterator<Item = &'a String>,
    new: impl IntoIterator<Item = &'a String>
) -> Vec<Change> {
    let old: BTreeSet<&String> = old.into_iter().collect();
    let new: BTreeSet<&String> = new.into_iter().collect();
    let removed = old.difference(&new).map(|item| Change::remove(item));
    let added = new.difference(&old).map(|item| Change::add(item));
    removed.chain(added).collect()
}

/// The entries of `dotfiles({...})` that differ. Secrets are not shown.
fn declared_dotfiles(
    old: &HashMap<String, Dotfile>,
    new: &HashMap<String, Dotfile>
) -> Vec<Change> {
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter_map(|key| {
            let (before, after) = (old.get(key), new.get(key));
            if before == after {
                return None;
            }
            let Some(after) = after else {
                return Some(Change::remove(key));
            };
            if let Some(text) = after.text() {
                let old = before.map(|old| old.text().unwrap_or_default());
                return Some(Change::file(key, old, text));
            }
            let origin = after.origin();
            Some(match before.map(Dotfile::origin) {
                None => Change::add(&format!("{key}: {origin}")),
                Some(old) if old == origin => Change::update(&format!(
                    "{key}: {origin}, with other values or another mode"
                )),
                Some(old) => {
                    Change::update(&format!("{key}: {old} -> {origin}"))
                }
            })
        })
        .collect()
}

/// The variables of `env({...})` that differ. Secrets are only named.
#[must_use]
pub fn declared_env<S: BuildHasher>(
    old: &HashMap<String, String, S>,
    new: &HashMap<String, String, S>
) -> Vec<Change> {
    let shown = |env: &HashMap<String, String, S>| {
        let shown = |value: &String| {
            Value::String(if crate::secret::is_secret(value) {
                "(secret)".to_string()
            } else {
                value.clone()
            })
        };
        let env: Map<String, Value> =
            env.iter().map(|(k, v)| (k.clone(), shown(v))).collect();
        Value::Object(env)
    };
    let mut changes = value_changes("", &shown(old), &shown(new));
    let mut other_secrets: Vec<&String> = new
        .iter()
        .filter(|(key, value)| {
            old.get(*key).is_some_and(|before| {
                before != *value
                    && crate::secret::is_secret(before)
                    && crate::secret::is_secret(value)
            })
        })
        .map(|(key, _)| key)
        .collect();
    other_secrets.sort();
    changes.extend(
        other_secrets
            .into_iter()
            .map(|key| Change::update(&format!("{key}: another secret")))
    );
    changes
}

/// The entries of `services({...})` of two `home.lua` that differ. Secrets
/// are only named.
fn declared_home_services(
    old: &HashMap<String, HomeService>,
    new: &HashMap<String, HomeService>
) -> Vec<Change> {
    let settings = |service: &HomeService| {
        let enable = Some(service.is_enabled());
        json(&HomeService {
            enable,
            env: BTreeMap::new(),
            ..service.clone()
        })
    };
    let env = |service: &HomeService| -> HashMap<String, String> {
        service.env.clone().into_iter().collect()
    };
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    names
        .into_iter()
        .flat_map(|name| match (old.get(name), new.get(name)) {
            (Some(before), Some(after)) => {
                let mut changes =
                    value_changes(name, &settings(before), &settings(after));
                changes.extend(
                    declared_env(&env(before), &env(after)).into_iter().map(
                        |change| Change {
                            text: format!("{name}.env.{}", change.text),
                            ..change
                        }
                    )
                );
                changes
            }
            (None, Some(after)) => {
                let what = match (&after.run, after.is_enabled()) {
                    (Some(run), true) => run.clone(),
                    (Some(run), false) => format!("{run} (disabled)"),
                    (None, true) => "enabled".to_string(),
                    (None, false) => "disabled".to_string()
                };
                vec![Change::add(&format!("{name}: {what}"))]
            }
            _ => vec![Change::remove(name)]
        })
        .collect()
}

/// The entries of `packages({...})` that differ.
fn declared_packages(old: &SystemConfig, new: &SystemConfig) -> Vec<Change> {
    listed_packages(
        (&old.packages, &old.packages_v2),
        (&new.packages, &new.packages_v2)
    )
}

/// The entries of `packages({...})`: the list, and the options of those
/// written as tables.
type Packages<'a> = (&'a Vec<String>, &'a HashMap<String, PackageSpec>);

/// The entries that differ between two lists of packages.
fn listed_packages(old: Packages, new: Packages) -> Vec<Change> {
    // Without a table of options a package has the usual ones. `None` when it
    // is not listed: the entries compared first tell that, and the version.
    let options = |(packages, tables): Packages, name: &String| {
        let spec = tables.get(name).cloned().or_else(|| {
            packages
                .iter()
                .any(|entry| {
                    entry.strip_prefix(name.as_str()).is_some_and(|version| {
                        version.is_empty() || version.starts_with('@')
                    })
                })
                .then(PackageSpec::default)
        })?;
        let mut spec = json(&spec);
        if let Some(fields) = spec.as_object_mut() {
            fields.remove("version");
        }
        Some(spec)
    };
    let mut changes = list_changes(old.0, new.0);
    let names: BTreeSet<&String> = old.1.keys().chain(new.1.keys()).collect();
    for name in names {
        if let (Some(before), Some(after)) =
            (options(old, name), options(new, name))
        {
            changes.extend(value_changes(name, &before, &after));
        }
    }
    changes
}

/// How the password of a user differs, never showing it.
fn password_change(
    old: Option<&UserConfig>,
    new: &UserConfig
) -> Option<&'static str> {
    let old = old.and_then(|user| user.password_hash.as_ref());
    match (old, new.password_hash.as_ref()) {
        (None, Some(_)) => Some("password_hash is set"),
        (Some(_), None) => Some("password_hash is no longer set"),
        (Some(old), Some(new)) if old != new => Some("password_hash changes"),
        _ => None
    }
}

/// How the settings of one user differ, in words.
fn user_changes(old: Option<&UserConfig>, new: &UserConfig) -> Vec<String> {
    let groups = |user: Option<&UserConfig>| {
        user.and_then(|u| u.groups.clone()).unwrap_or_default()
    };
    let ssh_keys = |user: Option<&UserConfig>| {
        user.and_then(|u| u.ssh_keys.clone()).unwrap_or_default()
    };
    let mut words = Vec::new();
    for change in list_changes(&groups(old), &groups(Some(new))) {
        words.push(if change.kind == Kind::Add {
            format!("in group {}", change.text)
        } else {
            format!("no longer in group {}", change.text)
        });
    }
    let keys = list_changes(&ssh_keys(old), &ssh_keys(Some(new)));
    for (kind, word) in [(Kind::Add, "added"), (Kind::Remove, "removed")] {
        let count = keys.iter().filter(|change| change.kind == kind).count();
        if count > 0 {
            words.push(format!("SSH keys {word}: {count}"));
        }
    }
    for (name, old, new) in [
        ("shell", old.and_then(|u| u.shell.as_ref()), &new.shell),
        ("home", old.and_then(|u| u.home.as_ref()), &new.home),
        (
            "name",
            old.and_then(|u| u.full_name.as_ref()),
            &new.full_name
        )
    ] {
        match (old, new) {
            (Some(old), Some(new)) if old != new => {
                words.push(format!("{name} {old} -> {new}"));
            }
            (None, Some(new)) => words.push(format!("{name} {new}")),
            (Some(_), None) => words.push(format!("{name} no longer set")),
            _ => {}
        }
    }
    words.extend(password_change(old, new).map(ToString::to_string));
    words
}

/// `what`, with `words` about it if there are any.
pub(crate) fn described(what: &str, words: &[String]) -> String {
    if words.is_empty() {
        what.to_string()
    } else {
        format!("{what}: {}", words.join("; "))
    }
}

/// The users and groups that differ.
fn declared_accounts(old: &SystemConfig, new: &SystemConfig) -> Vec<Change> {
    let mut changes = Vec::new();
    let groups: BTreeSet<&String> =
        old.groups.keys().chain(new.groups.keys()).collect();
    for name in groups {
        let gid = |gid: Option<u32>| {
            gid.map_or_else(|| "any GID".to_string(), |g| format!("GID {g}"))
        };
        match (old.groups.get(name), new.groups.get(name)) {
            (None, Some(_)) => {
                changes.push(Change::add(&format!("group {name}")));
            }
            (Some(_), None) => {
                changes.push(Change::remove(&format!("group {name}")));
            }
            (Some(old), Some(new)) if old.gid != new.gid => {
                changes.push(Change::update(&format!(
                    "group {name}: {} -> {}",
                    gid(old.gid),
                    gid(new.gid)
                )));
            }
            _ => {}
        }
    }
    let users: BTreeSet<&String> =
        old.users.keys().chain(new.users.keys()).collect();
    for name in users {
        let what = format!("user {name}");
        let before = old.users.get(name);
        let Some(after) = new.users.get(name) else {
            changes.push(Change::remove(&what));
            continue;
        };
        let words = user_changes(before, after);
        if before.is_none() {
            changes.push(Change::add(&described(&what, &words)));
        } else if !words.is_empty() {
            changes.push(Change::update(&described(&what, &words)));
        }
    }
    changes
}

/// The `system({...})` settings and file systems that differ.
fn declared_settings(old: &SystemConfig, new: &SystemConfig) -> Vec<Change> {
    let settings = |config: &SystemConfig| {
        let mut settings = json(&config.system);
        if let Some(fields) = settings.as_object_mut() {
            // Part of the boot section.
            fields.remove("kernel_params");
        }
        settings
    };
    let mounts = |config: &SystemConfig| {
        let mounts: Map<String, Value> = config
            .filesystems
            .iter()
            .map(|fs| {
                let text = format!(
                    "{} {} {}",
                    fs.device,
                    fs.fs_type,
                    fs.options.as_deref().unwrap_or("defaults")
                );
                // Several swap areas have the same mount point.
                let name = if fs.mount.starts_with('/') {
                    format!("mount {}", fs.mount)
                } else {
                    format!("mount {} {}", fs.mount, fs.device)
                };
                (name, Value::String(text))
            })
            .collect();
        Value::Object(mounts)
    };
    let mut changes = value_changes("", &settings(old), &settings(new));
    changes.extend(value_changes("", &mounts(old), &mounts(new)));
    changes.extend(value_changes(
        "tailscale",
        &json(&old.tailscale),
        &json(&new.tailscale)
    ));
    changes.extend(value_changes(
        "machine",
        &json(&old.machine),
        &json(&new.machine)
    ));
    changes
}

/// The entries of `services({...})` that differ.
fn declared_services(old: &SystemConfig, new: &SystemConfig) -> Vec<Change> {
    let services = |config: &SystemConfig| {
        let services: Map<String, Value> = config
            .services
            .iter()
            .map(|(name, service)| {
                let state = if service.enable {
                    "enabled"
                } else {
                    "disabled"
                };
                (name.clone(), Value::String(state.to_string()))
            })
            .collect();
        Value::Object(services)
    };
    value_changes("", &services(old), &services(new))
}

/// The kernel parameters and the blocks about booting that differ.
pub(crate) fn declared_boot(
    old: &SystemConfig,
    new: &SystemConfig
) -> Vec<Change> {
    let mut changes = value_changes(
        "kernel_params",
        &json(&old.system.kernel_params),
        &json(&new.system.kernel_params)
    );
    // Against the defaults, which are not worth a line.
    let bootloader = |config: &SystemConfig| {
        json(&config.bootloader.clone().unwrap_or_default())
    };
    for (name, old, new) in [
        ("bootloader", bootloader(old), bootloader(new)),
        ("security", json(&old.security), json(&new.security)),
        (
            "secure_boot",
            json(&old.secure_boot),
            json(&new.secure_boot)
        )
    ] {
        changes.extend(value_changes(name, &old, &new));
    }
    changes
}

/// What the sections say about two configurations.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::{
        FilesystemConfig, GroupConfig, ServiceConfig, parse_system_lua
    };

    /// The lines of the section `title`, with their signs.
    fn lines(plan: &Plan, title: &str) -> Vec<String> {
        plan.section(title)
            .iter()
            .map(|c| format!("{} {}", c.kind.sign(), c.text))
            .collect()
    }

    /// Two configurations that differ in every section.
    fn two() -> (SystemConfig, SystemConfig) {
        let old = parse_system_lua(
            r#"
            system({ hostname = "box", timezone = "UTC", ntp = true })
            packages({ "@core/a", "@core/b@1.0" })
            users({
                alice = { password_hash = "$y$old", groups = { "wheel" } },
                bob = {}
            })
            services({ ["sshd.service"] = { enable = true } })
            "#
        )
        .expect("old");
        let new = parse_system_lua(
            r#"
            system({
                hostname = "tower",
                timezone = "UTC",
                kernel_params = "quiet"
            })
            packages({ "@core/a", "@core/b@2.0" })
            users({
                alice = { password_hash = "$y$new", groups = { "video" } }
            })
            services({ ["sshd.service"] = { enable = false } })
            bootloader({ type = "limine", timeout = 5 })
            "#
        )
        .expect("new");
        (old, new)
    }

    #[test]
    fn every_section_says_what_differs() {
        let (old, new) = two();
        let plan = Plan::between(&old, &new);
        assert_eq!(lines(&plan, PACKAGES), ["- @core/b@1.0", "+ @core/b@2.0"]);
        assert_eq!(
            lines(&plan, ACCOUNTS),
            [
                "~ user alice: no longer in group wheel; in group video; \
                 password_hash changes",
                "- user bob"
            ]
        );
        assert_eq!(
            lines(&plan, SETTINGS),
            ["~ hostname: box -> tower", "- ntp: true"]
        );
        assert_eq!(
            lines(&plan, SERVICES),
            ["~ sshd.service: enabled -> disabled"]
        );
        let boot = lines(&plan, BOOT);
        for line in [
            "+ kernel_params: quiet",
            "+ bootloader.type: limine",
            "+ bootloader.timeout: 5"
        ] {
            assert!(boot.iter().any(|l| l == line), "{line}: {boot:?}");
        }
    }

    #[test]
    fn the_same_configuration_differs_in_nothing() {
        let (old, _) = two();
        let plan = Plan::between(&old, &old);
        assert!(plan.is_empty(), "{plan:?}");
        assert!(plan.sections.iter().all(|s| s.changes.is_empty()));
    }

    #[test]
    fn no_password_hash_is_shown() {
        let (old, new) = two();
        for (from, to) in [
            (&old, &new),
            (&new, &old),
            (&SystemConfig::default(), &new),
            (&new, &SystemConfig::default())
        ] {
            let shown = format!("{:?}", Plan::between(from, to));
            assert!(!shown.contains("$y$"), "{shown}");
        }
    }

    /// `"@core/a"` and `["@core/a"] = {...}` name the same package.
    #[test]
    fn options_differ_from_none() {
        let config = |text: &str| parse_system_lua(text).expect("system.lua");
        let plain = config(r#"packages({ "@core/a", "@core/ab" })"#);
        let table = config(
            r#"packages({
                ["@core/a"] = { optionals = { "extra" } }, "@core/ab"
            })"#
        );
        let between = |old, new| lines(&Plan::between(old, new), PACKAGES);
        assert_eq!(between(&plain, &table), ["+ @core/a.optionals: extra"]);
        assert_eq!(between(&table, &plain), ["- @core/a.optionals: extra"]);
        // Usual options, written out.
        let usual = config(r#"packages({ ["@core/a"] = {}, "@core/ab" })"#);
        assert_eq!(between(&plain, &usual), [] as [&str; 0]);
        // One that comes or goes is a line of its own already.
        let none = SystemConfig::default();
        assert_eq!(between(&none, &table), ["+ @core/a", "+ @core/ab"]);
        assert_eq!(between(&table, &none), ["- @core/a", "- @core/ab"]);
    }

    #[test]
    fn two_homes_differ_without_showing_secrets() {
        let home = |text: &str| {
            crate::home::parse_home_lua_at(text, Path::new("/x/home.lua"))
                .expect("home.lua")
        };
        let old = home(
            "packages({ 'a' }) dotfiles({ a = 'x' })
            env({ A = '1', KEY = 'ZOISEC:v1:one' })
            services({
                a = { run = 'x', env = { K = 'ZOISEC:v1:one' } },
                b = { enable = true }
            })
            desktop({ gnome = { s = { k = 1, l = 1 } } })"
        );
        let new = home(
            "packages({ 'b' }) dotfiles({ a = 'y' })
            env({ B = '1', KEY = 'ZOISEC:v1:two' })
            services({
                a = { run = 'y', env = { K = 'ZOISEC:v1:two' } },
                c = { run = 'z' }
            })
            desktop({ gnome = { s = { k = 2, l = 1 } } })"
        );
        let plan = Plan::between_homes(&old, &new);
        assert_eq!(lines(&plan, PACKAGES), ["- a", "+ b"]);
        assert_eq!(lines(&plan, FILES), ["~ a: x -> y"]);
        assert_eq!(
            lines(&plan, VARIABLES),
            ["- A: 1", "+ B: 1", "~ KEY: another secret"]
        );
        assert_eq!(
            lines(&plan, SERVICES),
            [
                "~ a.run: x -> y",
                "~ a.env.K: another secret",
                "- b",
                "+ c: z"
            ]
        );
        assert_eq!(lines(&plan, DESKTOP), ["~ s k: 1 -> 2"]);
        assert!(Plan::between_homes(&old, &old).is_empty());
        let json = serde_json::to_value(&plan).expect("JSON");
        assert_eq!(
            json.pointer("/sections/0/changes/0"),
            Some(&serde_json::json!({
                "kind": "remove", "text": "a", "lines": []
            }))
        );
    }

    #[test]
    fn mounts_groups_and_options_are_compared() {
        let mut old = SystemConfig::default();
        let mut new = SystemConfig::default();
        let fs = |options: Option<&str>| FilesystemConfig {
            device: "LABEL=data".to_string(),
            mount: "/data".to_string(),
            fs_type: "ext4".to_string(),
            options: options.map(ToString::to_string)
        };
        old.filesystems.push(fs(None));
        new.filesystems.push(fs(Some("noatime")));
        old.groups
            .insert("media".to_string(), GroupConfig { gid: None });
        new.groups
            .insert("media".to_string(), GroupConfig { gid: Some(1500) });
        new.services
            .insert("a.timer".to_string(), ServiceConfig { enable: true });
        let plan = Plan::between(&old, &new);
        assert_eq!(
            lines(&plan, SETTINGS),
            [
                "~ mount /data: LABEL=data ext4 defaults -> LABEL=data ext4 \
                 noatime"
            ]
        );
        assert_eq!(
            lines(&plan, ACCOUNTS),
            ["~ group media: any GID -> GID 1500"]
        );
        assert_eq!(lines(&plan, SERVICES), ["+ a.timer: enabled"]);
    }

    #[test]
    fn a_file_shows_only_its_changed_lines() {
        let file = Change::file(
            "/etc/x",
            Some("same\nold\nsame\n"),
            "same\n\nsame\nnew\u{1b}[31m\n"
        );
        assert_eq!(file.kind, Kind::Change);
        assert_eq!(file.lines, ["- old", "+ new [31m"]);
        assert_eq!(Change::file("/etc/x", None, "a\n").kind, Kind::Add);
    }
}
