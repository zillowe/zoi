//! Settings as a form: what each is, what it takes, and the changes made to
//! them that nothing has carried out yet. Zoi's own configuration,
//! `system.lua` and `home.lua` are all shown and changed this way.

use serde_json::{Map, Value};
use zoi_system::edit::{Change, same_package};

/// What is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// The user's `config.yaml`.
    MyConfig,
    /// The system's `config.yaml`.
    SystemConfig,
    /// `/etc/zoi/system.lua`.
    Machine,
    /// `~/.config/zoi/home.lua`.
    Home
}

impl Target {
    /// Whether changing it needs the administrator.
    #[must_use]
    pub fn is_for_everyone(self) -> bool {
        matches!(self, Self::SystemConfig | Self::Machine)
    }
}

/// What a setting takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Takes {
    /// On or off.
    Switch,
    /// A number from 0 to this.
    Number(u64),
    /// One of these, each with its name; `null` is not to say.
    Choice(Vec<(Value, String)>),
    /// Text.
    Text,
    /// Any number of texts.
    List,
    /// A password, of which only the hash is kept.
    Password,
    /// More than fits on a line: it is changed in the file itself.
    Open
}

impl Takes {
    /// On, off, or not said.
    #[must_use]
    pub fn maybe() -> Self {
        Self::Choice(vec![
            (Value::Null, "Automatic".into()),
            (Value::Bool(true), "On".into()),
            (Value::Bool(false), "Off".into()),
        ])
    }

    /// One of `choices`, by name and title, or not said.
    #[must_use]
    pub fn one_of(choices: &[(&str, &str)]) -> Self {
        Self::Choice(
            choices
                .iter()
                .map(|(name, title)| {
                    let value = if name.is_empty() {
                        Value::Null
                    } else {
                        Value::from(*name)
                    };
                    (value, (*title).to_string())
                })
                .collect()
        )
    }
}

/// One setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Where it is kept.
    pub target: Target,
    /// Its keys, from the outside in.
    pub path: Vec<String>,
    /// Its name.
    pub title: String,
    /// What it does.
    pub about: String,
    /// What it takes.
    pub takes: Takes,
    /// What it is; `null` when nothing says.
    pub value: Value,
    /// Whether the user may not change it.
    pub locked: bool,
    /// Whether it can be taken back to what it is without being set.
    pub own: bool
}

impl Field {
    /// Its element id.
    #[must_use]
    pub fn id(&self) -> String {
        self.path.join(".")
    }

    /// Its value on one line.
    #[must_use]
    pub fn shown(&self) -> String {
        match (&self.takes, &self.value) {
            (Takes::Password, Value::Null) => "None".to_string(),
            (Takes::Password, _) => "Set".to_string(),
            (_, value) => {
                let text = show(value);
                if text.is_empty() {
                    "Not set".to_string()
                } else {
                    text
                }
            }
        }
    }

    /// Its value as it is typed: a list has one entry a line, or one after
    /// each comma.
    #[must_use]
    pub fn typed(&self) -> String {
        if self.takes == Takes::Password {
            String::new()
        } else {
            show(&self.value)
        }
    }

    /// What takes it back: what that is called, and what is removed then.
    /// `None` when nothing is there to take back.
    #[must_use]
    pub fn undo(&self) -> Option<(&'static str, Vec<String>)> {
        let block = match self.target {
            Target::Machine | Target::Home => {
                self.path.first().map(String::as_str)
            }
            Target::MyConfig | Target::SystemConfig => None
        };
        match block {
            Some("dotfiles" | "env" | "services" | "groups") => {
                Some(("Remove", self.path.iter().take(2).cloned().collect()))
            }
            Some("desktop") => Some(("Remove", self.path.clone())),
            _ if self.own && !self.locked => Some(("Reset", self.path.clone())),
            _ => None
        }
    }

    /// Reads what was typed; `None` when it is empty.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with it.
    pub fn read(&self, text: &str) -> Result<Option<Value>, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        Ok(Some(match &self.takes {
            Takes::Number(most) => match text.parse::<u64>() {
                Ok(number) if number <= *most => number.into(),
                Ok(_) => return Err(format!("At most {most}.")),
                Err(_) => return Err("This is a number.".to_string())
            },
            Takes::List => text
                .split([',', '\n'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(Value::from)
                .collect(),
            Takes::Password => zoi_system::secret::hash_password_with(
                text,
                zoi_system::secret::HashAlgorithm::Yescrypt
            )
            .map_err(|e| format!("{e:#}"))?
            .into(),
            Takes::Switch | Takes::Choice(_) | Takes::Text | Takes::Open => {
                text.into()
            }
        }))
    }
}

/// A value on one line.
fn show(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "On".to_string(),
        Value::Bool(false) => "Off".to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            items.iter().map(show).collect::<Vec<_>>().join(", ")
        }
        Value::Object(items) => items
            .iter()
            .map(|(key, value)| format!("{key}={}", show(value)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Number(number) => number.to_string()
    }
}

/// Settings about one thing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Group {
    /// What they are about.
    pub title: String,
    /// A line about it.
    pub about: String,
    /// The settings.
    pub fields: Vec<Field>,
    /// Where it is, when it can be removed as a whole.
    pub removable: Option<Vec<String>>,
    /// What can be added to it: the block, and the button's text.
    pub adds: Option<(&'static str, &'static str)>
}

/// Changes nothing has carried out yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drafts(Vec<(Target, Change)>);

impl Drafts {
    /// How many there are for `target`.
    #[must_use]
    pub fn count(&self, target: Target) -> usize {
        self.0.iter().filter(|(t, _)| *t == target).count()
    }

    /// Those for `target`, in order.
    #[must_use]
    pub fn changes(&self, target: Target) -> Vec<Change> {
        self.0
            .iter()
            .filter(|(t, _)| *t == target)
            .map(|(_, change)| change.clone())
            .collect()
    }

    /// Forgets those for `target`.
    pub fn clear(&mut self, target: Target) {
        self.0.retain(|(t, _)| *t != target);
    }

    /// `base` with the changes for `target` made to it.
    #[must_use]
    pub fn over(&self, target: Target, base: &Value) -> Value {
        let mut value = base.clone();
        for (_, change) in self.0.iter().filter(|(t, _)| *t == target) {
            apply(&mut value, change);
        }
        value
    }

    /// Gives the setting at `path` a value, or takes it away. `base` is
    /// what `target` says without any change: a change back to it is none.
    pub fn set(
        &mut self,
        target: Target,
        base: &Value,
        path: &[String],
        value: Option<Value>
    ) {
        self.0.retain(|(t, change)| {
            *t != target
                || !match change {
                    Change::Set { path: p, .. } | Change::Unset { path: p } => {
                        p.starts_with(path)
                    }
                    Change::AddPackage { .. }
                    | Change::RemovePackage { .. } => false
                }
        });
        let now = self.over(target, base);
        let current = look_up(&now, path).filter(|v| !v.is_null());
        if current == value.as_ref() {
            return;
        }
        self.0.push((
            target,
            match value {
                Some(value) => Change::Set {
                    path: path.to_vec(),
                    value
                },
                None => Change::Unset {
                    path: path.to_vec()
                }
            }
        ));
    }

    /// Adds `package` to the list of `target`, or removes it from there.
    pub fn list(
        &mut self,
        target: Target,
        base: &Value,
        package: &str,
        listed: bool
    ) {
        self.0.retain(|(t, change)| {
            *t != target
                || !match change {
                    Change::AddPackage { package: p }
                    | Change::RemovePackage { package: p } => {
                        same_package(p, package)
                    }
                    Change::Set { .. } | Change::Unset { .. } => false
                }
        });
        if lists(base, package) == listed {
            return;
        }
        let package = package.to_string();
        self.0.push((
            target,
            if listed {
                Change::AddPackage { package }
            } else {
                Change::RemovePackage { package }
            }
        ));
    }
}

/// Changes to Zoi's configuration as `zoi config edit` reads them: each
/// setting's new value, or `null` to remove it.
#[must_use]
pub fn settings_of(changes: &[Change]) -> Value {
    let mut all = Map::new();
    for change in changes {
        let (path, value) = match change {
            Change::Set { path, value } => (path, value.clone()),
            Change::Unset { path } => (path, Value::Null),
            Change::AddPackage { .. } | Change::RemovePackage { .. } => {
                continue;
            }
        };
        if let Some(key) = path.first() {
            all.insert(key.clone(), value);
        }
    }
    Value::Object(all)
}

/// `changes` in lines, for people. A password, or anything else that is kept
/// secret, is not among them.
#[must_use]
pub fn told(changes: &[Change]) -> Vec<String> {
    let place = |path: &[String]| path.join(" > ");
    changes
        .iter()
        .map(|change| match change {
            Change::Set { path, value } => {
                let hidden = path.iter().any(|key| key.contains("password"))
                    || value.as_str().is_some_and(|text| {
                        text.starts_with('$') || text.starts_with("ZOISEC")
                    });
                let shown = match value {
                    Value::Null => "removed".to_string(),
                    _ if hidden => "a new one".to_string(),
                    Value::Object(_) => "added".to_string(),
                    value => show(value)
                };
                format!("{}: {shown}", place(path))
            }
            Change::Unset { path } => format!("{}: removed", place(path)),
            Change::AddPackage { package } => format!("packages: + {package}"),
            Change::RemovePackage { package } => {
                format!("packages: - {package}")
            }
        })
        .collect()
}

/// Whether an evaluated `system.lua` or `home.lua` lists `package`.
#[must_use]
pub fn lists(config: &Value, package: &str) -> bool {
    config
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|p| same_package(p, package))
}

/// The place `key` has in `value`: filesystems are a list, where the mount
/// point is the key.
fn position(items: &[Value], key: &str) -> Option<usize> {
    items
        .iter()
        .position(|i| i.get("mount").and_then(Value::as_str) == Some(key))
}

/// What is at `path`.
#[must_use]
pub fn look_up<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| match value {
        Value::Array(items) => {
            position(items, key).and_then(|index| items.get(index))
        }
        _ => value.get(key)
    })
}

/// Makes `change` to an evaluated file.
pub fn apply(config: &mut Value, change: &Change) {
    match change {
        Change::Set { path, value } => put(config, path, Some(value)),
        Change::Unset { path } => put(config, path, None),
        Change::AddPackage { package } => {
            if !lists(config, package)
                && let Some(all) =
                    config.get_mut("packages").and_then(Value::as_array_mut)
            {
                all.push(package.as_str().into());
            }
        }
        Change::RemovePackage { package } => {
            if let Some(all) =
                config.get_mut("packages").and_then(Value::as_array_mut)
            {
                all.retain(|p| {
                    p.as_str().is_none_or(|p| !same_package(p, package))
                });
            }
        }
    }
}

/// Puts `new` at `path`, or removes what is there.
fn put(value: &mut Value, path: &[String], new: Option<&Value>) {
    let Some((key, rest)) = path.split_first() else {
        return;
    };
    if let Value::Array(items) = value {
        match (position(items, key), rest.is_empty(), new) {
            (Some(index), true, None) => {
                items.remove(index);
            }
            (Some(index), false, _) => {
                if let Some(item) = items.get_mut(index) {
                    put(item, rest, new);
                }
            }
            (found, true, Some(new)) => {
                let mut new = new.clone();
                if let Some(fields) = new.as_object_mut() {
                    fields.insert("mount".into(), key.as_str().into());
                }
                match found.and_then(|index| items.get_mut(index)) {
                    Some(item) => *item = new,
                    None => items.push(new)
                }
            }
            (None, _, _) => {}
        }
        return;
    }
    if !value.is_object() {
        if new.is_none() {
            return;
        }
        *value = Value::Object(Map::new());
    }
    let Some(fields) = value.as_object_mut() else {
        return;
    };
    match (rest.is_empty(), new) {
        (true, Some(new)) => {
            fields.insert(key.clone(), new.clone());
        }
        (true, None) => {
            fields.remove(key);
        }
        (false, _) => {
            if new.is_some() || fields.contains_key(key) {
                put(
                    fields.entry(key.clone()).or_insert(Value::Null),
                    rest,
                    new
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A path.
    fn path(keys: &[&str]) -> Vec<String> {
        keys.iter().map(ToString::to_string).collect()
    }

    /// An evaluated `system.lua`.
    fn base() -> Value {
        json!({
            "system": {"hostname": "pc", "ntp": null},
            "users": {"alex": {"shell": "/bin/bash"}},
            "filesystems": [{"mount": "/", "device": "a", "type": "ext4"}],
            "packages": ["@core/grub", "#zoidberg@main/kate"]
        })
    }

    #[test]
    fn a_change_back_is_no_change() {
        let base = base();
        let mut drafts = Drafts::default();
        let host = path(&["system", "hostname"]);
        drafts.set(Target::Machine, &base, &host, Some(json!("desk")));
        assert_eq!(drafts.count(Target::Machine), 1);
        assert_eq!(drafts.count(Target::Home), 0);
        let now = drafts.over(Target::Machine, &base);
        assert_eq!(look_up(&now, &host), Some(&json!("desk")));
        drafts.set(Target::Machine, &base, &host, Some(json!("pc")));
        assert_eq!(drafts, Drafts::default());

        drafts.list(Target::Machine, &base, "kate", false);
        assert_eq!(drafts.count(Target::Machine), 1);
        drafts.list(Target::Machine, &base, "@main/kate", true);
        assert_eq!(drafts, Drafts::default());
    }

    #[test]
    fn removing_something_new_leaves_nothing() {
        let base = base();
        let mut drafts = Drafts::default();
        let sam = path(&["users", "sam"]);
        drafts.set(Target::Machine, &base, &sam, Some(json!({})));
        drafts.set(
            Target::Machine,
            &base,
            &path(&["users", "sam", "shell"]),
            Some(json!("/bin/zsh"))
        );
        assert_eq!(drafts.count(Target::Machine), 2);
        let now = drafts.over(Target::Machine, &base);
        assert_eq!(look_up(&now, &sam), Some(&json!({"shell": "/bin/zsh"})));
        drafts.set(Target::Machine, &base, &sam, None);
        assert_eq!(drafts, Drafts::default());
    }

    #[test]
    fn a_filesystem_is_found_by_its_mount_point() {
        let mut value = base();
        let root = path(&["filesystems", "/", "options"]);
        put(&mut value, &root, Some(&json!("noatime")));
        assert_eq!(look_up(&value, &root), Some(&json!("noatime")));
        let data = path(&["filesystems", "/data"]);
        put(&mut value, &data, Some(&json!({"device": "b"})));
        assert_eq!(
            look_up(&value, &data),
            Some(&json!({"device": "b", "mount": "/data"}))
        );
        put(&mut value, &data, None);
        assert_eq!(look_up(&value, &data), None);
    }

    #[test]
    fn what_is_typed_is_checked() {
        let field = |takes| Field {
            target: Target::MyConfig,
            path: path(&["x"]),
            title: String::new(),
            about: String::new(),
            takes,
            value: Value::Null,
            locked: false,
            own: false
        };
        assert_eq!(field(Takes::Number(9)).read("7"), Ok(Some(json!(7))));
        assert!(field(Takes::Number(9)).read("10").is_err());
        assert!(field(Takes::Number(9)).read("many").is_err());
        assert_eq!(field(Takes::Text).read("  "), Ok(None));
        assert_eq!(
            field(Takes::List).read("a, b,\nc"),
            Ok(Some(json!(["a", "b", "c"])))
        );
        let hash = field(Takes::Password).read("secret").expect("a hash");
        assert!(
            hash.as_ref()
                .and_then(Value::as_str)
                .is_some_and(|h| h.starts_with("$y$"))
        );
    }
}
