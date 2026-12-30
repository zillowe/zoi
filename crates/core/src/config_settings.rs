//! Every setting of Zoi's `config.yaml`: what it is called, what it takes
//! and what it does. `zoi config` and the Software Center read and change
//! the configuration through this list, one setting at a time.
//!
//! The registries are not here: `zoi registry`, `zoi repo` and `zoi sync`
//! manage them, with their keys.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserializer;
use serde::de::{DeserializeOwned, Visitor};
use serde_yaml::{Mapping, Value};

use crate::types::{Config, Policy, SignatureEnforcementPolicy};

/// What a setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `true` or `false`.
    Switch,
    /// A number from 0 to this.
    Number(u64),
    /// One of these, with a line about each.
    Choice(&'static [(&'static str, &'static str)]),
    /// Text.
    Text,
    /// Any number of texts.
    List
}

/// What a setting is about, for grouping them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Fetching packages.
    Downloads,
    /// Installing, updating and removing them.
    Packages,
    /// `ZoiOS`: generations, snapshots, kernels.
    System,
    /// Other package managers.
    Managers,
    /// What Zoi records, and sends.
    Privacy,
    /// What may be installed. Only the system's configuration has these.
    Policy
}

impl Group {
    /// The groups, in the order they are shown.
    pub const ALL: [Self; 6] = [
        Self::Downloads,
        Self::Packages,
        Self::System,
        Self::Managers,
        Self::Privacy,
        Self::Policy
    ];

    /// Its heading.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Downloads => "Downloads",
            Self::Packages => "Packages",
            Self::System => "System",
            Self::Managers => "Other package managers",
            Self::Privacy => "Privacy",
            Self::Policy => "Policy"
        }
    }
}

/// A setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    /// Its key; a dot leads into a table (`policy.denied_licenses`).
    pub key: &'static str,
    /// Its name for people.
    pub title: &'static str,
    /// What it does.
    pub about: &'static str,
    /// What it takes.
    pub kind: Kind,
    /// What it is about.
    pub group: Group,
    /// The policy that stops users from changing it, if there is one.
    pub lock: Option<&'static str>
}

/// The settings that are about the whole system, not a user: only its
/// configuration has them.
const SYSTEM_KEYS: &[&str] = &[
    "unprotected_packages",
    "snapshots",
    "snapshots_keep_important",
    "snapshots_min_free"
];

impl Setting {
    /// The setting `key`.
    #[must_use]
    pub fn find(key: &str) -> Option<&'static Self> {
        SETTINGS.iter().find(|s| s.key == key)
    }

    /// Whether only the system's configuration has it.
    #[must_use]
    pub fn is_system_only(&self) -> bool {
        self.group == Group::Policy || SYSTEM_KEYS.contains(&self.key)
    }

    /// Whether `config`'s policy stops users from changing it.
    #[must_use]
    pub fn is_locked(&self, config: &Config) -> bool {
        self.lock.is_some_and(|lock| {
            serde_yaml::to_value(&config.policy)
                .ok()
                .and_then(|policy| policy.get(lock).and_then(Value::as_bool))
                .unwrap_or(false)
        })
    }

    /// Its value in `config`, `null` when it is not set.
    #[must_use]
    pub fn value(&self, config: &Config) -> Value {
        serde_yaml::to_value(config)
            .ok()
            .and_then(|all| look_up(&all, self.key))
            .unwrap_or_default()
    }

    /// Reads `text` as its value.
    ///
    /// # Errors
    ///
    /// Returns an error if `text` is not what the setting takes.
    pub fn parse(&self, text: &str) -> Result<Value> {
        let text = text.trim();
        Ok(match self.kind {
            Kind::Switch => match text {
                "true" | "on" | "yes" => Value::Bool(true),
                "false" | "off" | "no" => Value::Bool(false),
                _ => bail!("'{}' is true or false, not '{text}'", self.key)
            },
            Kind::Number(most) => {
                let number: u64 = text.parse().map_err(|_| {
                    anyhow!("'{}' is a number, not '{text}'", self.key)
                })?;
                if number > most {
                    bail!("'{}' is at most {most}", self.key);
                }
                number.into()
            }
            Kind::Choice(choices) => {
                if !choices.iter().any(|(name, _)| *name == text) {
                    let names: Vec<_> =
                        choices.iter().map(|(name, _)| *name).collect();
                    bail!("'{}' is one of: {}", self.key, names.join(", "));
                }
                text.into()
            }
            Kind::Text => text.into(),
            Kind::List => Value::Sequence(
                text.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(Into::into)
                    .collect()
            )
        })
    }
}

/// Shorthand for a [`Setting`].
const fn setting(
    group: Group,
    key: &'static str,
    title: &'static str,
    kind: Kind,
    lock: Option<&'static str>,
    about: &'static str
) -> Setting {
    Setting {
        key,
        title,
        about,
        kind,
        group,
        lock
    }
}

/// When `ZoiOS` takes a snapshot by itself.
const SNAPSHOTS: &[(&str, &str)] = &[
    ("auto", "Every change to the system"),
    ("upgrades", "Updates and applying system.lua"),
    ("apply-only", "Applying system.lua"),
    ("off", "Never")
];

/// Every setting.
#[rustfmt::skip]
pub const SETTINGS: &[Setting] = &[
    setting(Group::Downloads, "download_jobs", "Downloads at once", Kind::Number(64), Some("jobs_unoverridable"),
        "How many archives are fetched at once from one server. 6 when not set; 0 is one for each processor."),
    setting(Group::Downloads, "max_delta_steps", "Small updates in a row", Kind::Number(20), Some("max_delta_steps_unoverridable"),
        "How many small updates are applied one after the other before the whole package is fetched instead."),
    setting(Group::Downloads, "clean_old_archives", "Delete old downloads", Kind::Switch, Some("clean_old_archives_unoverridable"),
        "After an update, delete the downloaded packages that newer ones took the place of. What going back to the version before needs is kept."),
    setting(Group::Downloads, "cache_mirrors", "Mirrors", Kind::List, Some("cache_mirrors_unoverridable"),
        "Addresses packages are fetched from when their own server fails."),
    setting(Group::Downloads, "offline_mode", "Work offline", Kind::Switch, Some("offline_mode_unoverridable"),
        "Never connect: only what is already here can be installed."),
    setting(Group::Downloads, "pkg_dirs", "Folders with packages", Kind::List, Some("pkg_dirs_unoverridable"),
        "Folders looked in for archives before anything is fetched."),

    setting(Group::Packages, "clean_requirements_on_remove", "Remove what is no longer needed", Kind::Switch, None,
        "Removing or updating a package also removes what was only installed for it and nothing needs any more."),
    setting(Group::Packages, "protected_packages", "Protected packages", Kind::List, None,
        "Packages of the system that are only removed when you insist, besides Zoi, the running kernel and those whose recipe says so."),
    setting(Group::Packages, "unprotected_packages", "Not protected", Kind::List, Some("protected_packages_unoverridable"),
        "Packages of the system that are removed like any other, although their recipe says that the system needs them."),
    setting(Group::Packages, "rollback_enabled", "Keep the previous version", Kind::Switch, Some("rollback_enabled_unoverridable"),
        "An updated package can be taken back to the version before."),
    setting(Group::Packages, "jobs", "Work done at once", Kind::Number(1024), Some("jobs_unoverridable"),
        "How many packages are unpacked or built at once. One for each processor when not set."),
    setting(Group::Packages, "strict_auto_deps", "Refuse incomplete packages", Kind::Switch, None,
        "Stop when nothing provides a library a package needs, instead of only warning."),
    setting(Group::Packages, "max_resolution_depth", "Depth of dependencies", Kind::Number(255), Some("max_resolution_depth_unoverridable"),
        "How far dependencies of dependencies are followed."),
    setting(Group::Packages, "protect_db", "Protect Zoi's records", Kind::Switch, Some("protect_db_unoverridable"),
        "Make the records of what is installed read-only between changes."),
    setting(Group::Packages, "git_repos", "Git repositories", Kind::List, Some("git_repos_unoverridable"),
        "Repositories of recipes used besides the registries."),

    setting(Group::System, "snapshots", "Snapshots", Kind::Choice(SNAPSHOTS), None,
        "When a snapshot of the system is taken by itself, on btrfs."),
    setting(Group::System, "snapshots_keep_important", "Snapshots kept from before important updates", Kind::Number(1000), None,
        "Those from before a new kernel, systemd or bootloader are counted by themselves. 4 when not set; 0 keeps them all."),
    setting(Group::System, "snapshots_min_free", "Space snapshots leave free", Kind::Number(90), None,
        "Old snapshots are deleted while less than this percentage of the disk is free. 10 when not set; 0 turns it off."),
    setting(Group::System, "system_generations_limit", "Generations and snapshots kept", Kind::Number(1000), Some("system_generations_limit_unoverridable"),
        "How many earlier states of the system can be gone back to."),
    setting(Group::System, "kernel_retention", "Earlier kernels kept", Kind::Number(20), Some("kernel_retention_unoverridable"),
        "How many kernels from before stay in the boot menu."),

    setting(Group::Managers, "native_package_manager", "The system's package manager", Kind::Text, None,
        "What installs a package's dependencies on the system it is not from. Found by itself when not set."),
    setting(Group::Managers, "package_managers", "Package managers used", Kind::List, None,
        "The only package managers Zoi may install dependencies with. All of them when not set."),

    setting(Group::Privacy, "telemetry_enabled", "Send usage and crash reports", Kind::Switch, Some("telemetry_enabled_unoverridable"),
        "Which commands are used and what goes wrong, without who you are."),
    setting(Group::Privacy, "audit_log_enabled", "Keep an audit log", Kind::Switch, Some("audit_log_enabled_unoverridable"),
        "Record every install and removal in a log on this computer."),

    setting(Group::Policy, "policy.signature_enforcement.enable", "Only signed packages", Kind::Switch, None,
        "Refuse packages without a signature from a trusted key."),
    setting(Group::Policy, "policy.signature_enforcement.require_post_quantum", "Only post-quantum signatures", Kind::Switch, None,
        "Refuse signatures a quantum computer could forge."),
    setting(Group::Policy, "policy.signature_enforcement.trusted_keys", "Trusted keys", Kind::List, None,
        "Fingerprints of the keys packages may be signed with."),
    setting(Group::Policy, "policy.allowed_licenses", "Allowed licenses", Kind::List, None,
        "Only packages under these licenses can be installed."),
    setting(Group::Policy, "policy.denied_licenses", "Denied licenses", Kind::List, None,
        "Packages under these licenses cannot be installed."),
    setting(Group::Policy, "policy.allowed_packages", "Allowed packages", Kind::List, None,
        "Only these packages can be installed."),
    setting(Group::Policy, "policy.denied_packages", "Denied packages", Kind::List, None,
        "These packages cannot be installed."),
    setting(Group::Policy, "policy.allowed_repos", "Allowed repositories", Kind::List, None,
        "Only packages from these repositories can be installed."),
    setting(Group::Policy, "policy.denied_repos", "Denied repositories", Kind::List, None,
        "Packages from these repositories cannot be installed.")
];

/// The value `key` leads to.
fn look_up(value: &Value, key: &str) -> Option<Value> {
    key.split('.')
        .try_fold(value, |value, part| value.get(part))
        .filter(|value| !value.is_null())
        .cloned()
}

/// Gives `key` a value, or removes it when `value` is `None`. A table left
/// empty goes too.
fn put(map: &mut Mapping, key: &str, value: Option<Value>) {
    match key.split_once('.') {
        None => {
            let key = Value::from(key);
            match value {
                Some(value) => {
                    map.insert(key, value);
                }
                None => {
                    map.remove(&key);
                }
            }
        }
        Some((first, rest)) => {
            let first = Value::from(first);
            let mut inner = match map.get(&first) {
                Some(Value::Mapping(inner)) => inner.clone(),
                _ => Mapping::new()
            };
            put(&mut inner, rest, value);
            if inner.is_empty() {
                map.remove(&first);
            } else {
                map.insert(first, Value::Mapping(inner));
            }
        }
    }
}

/// The user's configuration file, or with `system` the system's.
///
/// # Errors
///
/// Returns an error if the user has no home directory.
pub fn path(system: bool) -> Result<PathBuf> {
    if system {
        Ok(crate::utils::get_system_config_dir().join("config.yaml"))
    } else {
        Ok(crate::utils::get_user_config_dir()?.join("config.yaml"))
    }
}

/// What the file at `path` says; nothing when there is none.
pub(crate) fn read(path: &Path) -> Result<Mapping> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Mapping::new());
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading {}", path.display()));
        }
    };
    if text.trim().is_empty() {
        return Ok(Mapping::new());
    }
    match serde_yaml::from_str(&text)
        .with_context(|| format!("{} is not valid", path.display()))?
    {
        Value::Mapping(map) => Ok(map),
        Value::Null => Ok(Mapping::new()),
        _ => bail!("{} is not a list of settings", path.display())
    }
}

/// What the file at `path` itself says about `setting`, before anything
/// else is taken into account.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is not valid.
pub fn own_value(path: &Path, setting: &Setting) -> Result<Option<Value>> {
    Ok(look_up(&Value::Mapping(read(path)?), setting.key))
}

/// Gives settings their values in the file at `path`; `None` removes one.
/// Everything else in the file stays, comments and order too.
///
/// # Errors
///
/// Returns an error if the file is not valid, before or after, or cannot
/// be written.
pub fn change(
    path: &Path,
    changes: &[(&Setting, Option<Value>)]
) -> Result<()> {
    let mut map = read(path)?;
    for (setting, value) in changes {
        put(&mut map, setting.key, value.clone());
    }
    write(path, map)
}

/// Writes `map` to the configuration file at `path`, whole or not at all.
/// What did not change stays as it is written there, with the comments. A
/// link (to a file in someone's dotfiles) stays one.
///
/// # Errors
///
/// Returns an error if `map` is not a valid configuration or the file
/// cannot be written.
pub(crate) fn write(path: &Path, map: Mapping) -> Result<()> {
    let value = Value::Mapping(map);
    // As when reading it: a key without a value is not set.
    serde_yaml::from_value::<Config>(crate::config::without_nulls(
        value.clone()
    ))
    .context("the configuration would not be valid")?;
    let Value::Mapping(map) = value else {
        bail!("the configuration is not a list of settings");
    };
    let before = read(path).unwrap_or_default();
    let text = fs::read_to_string(path).unwrap_or_default();
    let text = crate::yaml_edit::update(&text, &before, &map)?;
    crate::atomic::write(path, text, 0o644)?;
    crate::utils::invalidate_run_caches();
    Ok(())
}

/// Something wrong in a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The file.
    pub path: PathBuf,
    /// The setting, unless it is about the whole file.
    pub key: Option<String>,
    /// What is wrong.
    pub message: String
}

/// Which of the configuration files one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    /// The system's.
    System,
    /// The user's.
    User,
    /// The current directory's project's.
    Project
}

/// Looks for mistakes in the system's, the user's and the project's
/// configuration files: files and values that are not valid, settings that
/// do not exist, and settings that have no effect where they are.
///
/// # Errors
///
/// Returns an error if the user has no home directory or the current
/// directory cannot be determined.
pub fn check() -> Result<Vec<Problem>> {
    // When the configuration cannot be read, the reason is in the list.
    let policy = crate::config::read_config()
        .ok()
        .and_then(|config| serde_yaml::to_value(&config.policy).ok())
        .unwrap_or_default();
    let mut problems = Vec::new();
    for (layer, path) in [
        (Layer::System, Some(path(true)?)),
        (Layer::User, Some(path(false)?)),
        (Layer::Project, crate::config::get_project_config_path()?)
    ] {
        if let Some(path) = path {
            check_file(layer, &path, &policy, &mut problems);
        }
    }
    Ok(problems)
}

/// Looks for mistakes in the file at `path`; `policy` is the one in force.
fn check_file(
    layer: Layer,
    path: &Path,
    policy: &Value,
    problems: &mut Vec<Problem>
) {
    let mut add = |key: Option<&str>, message: String| {
        problems.push(Problem {
            path: path.to_path_buf(),
            key: key.map(ToString::to_string),
            message
        });
    };
    let map = match read(path) {
        Ok(map) => map,
        Err(e) => return add(None, format!("{e:#}"))
    };
    let known = field_names::<Config>();
    for (key, value) in &map {
        let Some(name) = key.as_str() else {
            add(
                None,
                format!("'{}' is not the name of a setting", show(key))
            );
            continue;
        };
        if !known.contains(&name) {
            add(Some(name), "there is no such setting".to_string());
            continue;
        }
        if value.is_null() {
            continue;
        }
        let mut alone = Mapping::new();
        alone.insert(key.clone(), value.clone());
        if let Err(e) = serde_yaml::from_value::<Config>(Value::Mapping(alone))
        {
            add(Some(name), format!("not valid: {e}"));
        }
        if name == "policy" {
            for inner in unknown_policies(value) {
                add(Some(&inner), "there is no such setting".to_string());
            }
        }
        if layer == Layer::Project
            && crate::config::PROJECT_IGNORED_KEYS.contains(&name)
        {
            add(
                Some(name),
                "ignored: a project cannot choose registries, package \
                 sources, keys or policy"
                    .to_string()
            );
        } else if layer != Layer::System
            && (name == "remote_policy" || SYSTEM_KEYS.contains(&name))
        {
            add(
                Some(name),
                "ignored: only the system's configuration can set it"
                    .to_string()
            );
        } else if layer != Layer::System && is_locked_by(policy, name) {
            add(
                Some(name),
                "has no effect: the system's policy locks it".to_string()
            );
        }
    }
}

/// Whether `policy` stops users from changing the setting `name`.
fn is_locked_by(policy: &Value, name: &str) -> bool {
    let lock = Setting::find(name)
        .and_then(|setting| setting.lock)
        .map_or_else(|| format!("{name}_unoverridable"), ToString::to_string);
    policy.get(&lock).and_then(Value::as_bool).unwrap_or(false)
}

/// The settings in the `policy` table that do not exist.
fn unknown_policies(policy: &Value) -> Vec<String> {
    let unknown = |table: &Value, known: &[&str], prefix: &str| {
        table
            .as_mapping()
            .into_iter()
            .flat_map(Mapping::keys)
            .filter_map(Value::as_str)
            .filter(|name| !known.contains(name))
            .map(|name| format!("{prefix}.{name}"))
            .collect::<Vec<_>>()
    };
    let mut found = unknown(policy, field_names::<Policy>(), "policy");
    if let Some(signatures) = policy.get("signature_enforcement") {
        found.extend(unknown(
            signatures,
            field_names::<SignatureEnforcementPolicy>(),
            "policy.signature_enforcement"
        ));
    }
    found
}

/// The names of the fields `T` is read from.
fn field_names<T: DeserializeOwned>() -> &'static [&'static str] {
    let mut names: &'static [&'static str] = &[];
    // Always an error: there is no data, only the question.
    let _ = T::deserialize(FieldNames(&mut names));
    names
}

/// A source of data that only notes which fields a struct asks for, so the
/// list of known settings cannot fall behind the settings there are.
struct FieldNames<'a>(&'a mut &'static [&'static str]);

impl<'de> Deserializer<'de> for FieldNames<'_> {
    type Error = serde::de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(
        self,
        _visitor: V
    ) -> std::result::Result<V::Value, Self::Error> {
        Err(serde::de::Error::custom("no data"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        _visitor: V
    ) -> std::result::Result<V::Value, Self::Error> {
        *self.0 = fields;
        Err(serde::de::Error::custom("no data"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map enum identifier ignored_any
    }
}

/// A value on one line.
#[must_use]
pub fn show(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Sequence(items) => {
            items.iter().map(show).collect::<Vec<_>>().join(", ")
        }
        other => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A setting there is.
    fn setting(key: &str) -> &'static Setting {
        Setting::find(key).expect(key)
    }

    #[test]
    fn every_setting_is_one_of_the_configuration() {
        for setting in SETTINGS {
            let example = match setting.kind {
                Kind::Switch => "true",
                Kind::Number(_) => "2",
                Kind::Choice(choices) => choices.first().expect("a choice").0,
                Kind::Text | Kind::List => "text"
            };
            let value = setting.parse(example).expect(setting.key);
            let mut map = Mapping::new();
            put(&mut map, setting.key, Some(value.clone()));
            let config: Config =
                serde_yaml::from_value(Value::Mapping(map)).expect(setting.key);
            // A setting with a wrong name would be ignored.
            assert_eq!(setting.value(&config), value, "{}", setting.key);
            if let Some(lock) = setting.lock {
                let mut map = Mapping::new();
                put(&mut map, &format!("policy.{lock}"), Some(true.into()));
                let config =
                    serde_yaml::from_value(Value::Mapping(map)).expect(lock);
                assert!(setting.is_locked(&config), "{lock}");
            }
        }
    }

    #[test]
    fn a_choice_is_one_the_configuration_knows() {
        for (choice, _) in SNAPSHOTS {
            let value = setting("snapshots").parse(choice).expect(choice);
            serde_yaml::from_value::<crate::types::SnapshotPolicy>(value)
                .expect(choice);
        }
    }

    #[test]
    fn a_change_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("zoi/config.yaml");
        let jobs = setting("jobs");
        change(&path, &[(jobs, Some(4.into()))]).expect("a new file");
        fs::write(
            &path,
            "# Mine.\nfrom_a_newer_zoi: 1\njobs: 4\npolicy:\n  \
             denied_licenses: [X]\n"
        )
        .expect("write");
        let denied = setting("policy.denied_licenses");
        change(&path, &[(jobs, Some(8.into())), (denied, None)])
            .expect("a change");
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "# Mine.\nfrom_a_newer_zoi: 1\njobs: 8\n"
        );
        assert_eq!(own_value(&path, jobs).expect("read"), Some(8.into()));
        assert_eq!(own_value(&path, denied).expect("read"), None);
    }

    /// `jobs:` without a value counts as not set, and does not keep another
    /// setting from being saved.
    #[test]
    fn a_change_accepts_keys_without_a_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.yaml");
        fs::write(&path, "jobs:\n").expect("write");
        change(&path, &[(setting("snapshots"), Some("off".into()))])
            .expect("a change");
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("snapshots: off"), "{text}");
    }

    /// A link to a file kept elsewhere is not replaced by a file.
    #[cfg(unix)]
    #[test]
    fn a_linked_file_stays_linked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("dotfiles.yaml");
        let path = dir.path().join("config.yaml");
        fs::write(&real, "jobs: 4\n").expect("write");
        std::os::unix::fs::symlink(&real, &path).expect("link");
        change(&path, &[(setting("jobs"), Some(8.into()))]).expect("change");
        assert!(path.is_symlink());
        assert_eq!(fs::read_to_string(&real).expect("read"), "jobs: 8\n");
    }

    #[test]
    fn a_check_finds_what_is_wrong_and_what_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.yaml");
        fs::write(
            &path,
            concat!(
                "jobs: four\n",
                "josb: 4\n",
                "download_jobs: 2\n",
                "snapshots: auto\n",
                "snapshots_keep_important: 2\n",
                "max_delta_steps: 2\n",
                "policy:\n",
                "  denied_license: [X]\n",
                "  signature_enforcement: {enable: true, keys: []}\n"
            )
        )
        .expect("write");
        let policy: Value =
            serde_yaml::from_str("jobs_unoverridable: true").expect("policy");
        let found = |layer| {
            let mut problems = Vec::new();
            check_file(layer, &path, &policy, &mut problems);
            problems
                .into_iter()
                .filter_map(|problem| problem.key)
                .collect::<Vec<_>>()
        };
        let wrong = [
            "jobs",
            "josb",
            "policy.denied_license",
            "policy.signature_enforcement.keys"
        ];
        assert_eq!(found(Layer::System), wrong);
        // `jobs` is both wrong and locked, which also locks `download_jobs`.
        assert_eq!(
            found(Layer::User),
            [
                "jobs",
                "jobs",
                "josb",
                "download_jobs",
                "snapshots",
                "snapshots_keep_important",
                "policy.denied_license",
                "policy.signature_enforcement.keys"
            ]
        );
        assert!(found(Layer::Project).contains(&"policy".to_string()));

        fs::write(&path, "jobs: [\n").expect("write");
        let mut problems = Vec::new();
        check_file(Layer::User, &path, &policy, &mut problems);
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn a_wrong_value_changes_nothing() {
        assert!(setting("jobs").parse("many").is_err());
        assert!(setting("snapshots").parse("sometimes").is_err());
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.yaml");
        fs::write(&path, "jobs: 4\n").expect("write");
        assert!(
            change(&path, &[(setting("jobs"), Some("many".into()))]).is_err()
        );
        assert_eq!(fs::read_to_string(&path).expect("read"), "jobs: 4\n");
    }
}
