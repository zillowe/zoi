//! The settings in `desktop({...})`: those of GNOME, through `gsettings`,
//! and those of KDE, through `kreadconfig6` and `kwriteconfig6`.
//!
//! The value a setting had is kept, so that it comes back with the entry
//! gone. One that had its default gets the default back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::record::Record;
use crate::plan::Change;

/// The block with the settings of GNOME.
const GNOME: &str = "gnome";

/// The block with the settings of KDE.
const KDE: &str = "kde";

/// What `kreadconfig6` is told to say for a setting that has no value.
const UNSET: &str = "@@zoi-unset@@";

/// The `desktop({...})` block, as it is in `home.lua`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Desktop(Map<String, Value>);

/// Where a setting is: `gnome`, its schema and its key; or `kde`, its file,
/// its groups and its key.
pub type Place = Vec<String>;

/// What the record has about a setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingEntry {
    /// Where it is.
    pub place: Place,
    /// What Zoi set it to.
    pub value: String,
    /// How the desktop writes that; `None` until it was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// What it was before; `None` for its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// The `home.lua` that declared it.
    pub by: PathBuf
}

/// The setting at `place` as a person names it.
#[must_use]
pub fn name_of(place: &[String]) -> String {
    match place {
        [block, file, groups @ .., key] if block == KDE => {
            format!("{file} [{}] {key}", groups.join("]["))
        }
        [_, rest @ ..] => rest.join(" "),
        [] => String::new()
    }
}

/// A number as both desktops write it: whole ones without a point.
fn number(number: &serde_json::Number) -> String {
    number.as_i64().map_or_else(
        || number.as_f64().unwrap_or_default().to_string(),
        |number| number.to_string()
    )
}

/// `text` between quotes, as in a `GVariant`.
fn quoted(text: &str) -> String {
    let text = text
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace('\n', "\\n");
    format!("'{text}'")
}

/// `text`, unless it is a secret, which would be readable for every program.
fn no_secret(text: &str) -> Result<&str> {
    if crate::secret::is_secret(text) {
        bail!("a setting cannot be a secret: every program can read it");
    }
    Ok(text)
}

/// `value` as `gsettings` takes it.
fn gnome_value(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => number(value),
        Value::String(text) => quoted(no_secret(text)?),
        Value::Array(items) => {
            let items: Result<Vec<String>> =
                items.iter().map(gnome_value).collect();
            format!("[{}]", items?.join(", "))
        }
        Value::Object(fields) if fields.is_empty() => "[]".to_string(),
        Value::Object(fields) => match (fields.get("raw"), fields.len()) {
            (Some(Value::String(raw)), 1) => no_secret(raw)?.to_string(),
            _ => bail!(
                "a table is a list, or has only `raw`, a text as `gsettings` \
                 takes it"
            )
        },
        Value::Null => bail!("it has no value")
    })
}

/// `value` as it is in a file of KDE.
fn kde_value(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => number(value),
        Value::String(text) => no_secret(text)?.to_string(),
        _ => bail!("KDE has no lists: write it as text, such as 'a,b'")
    })
}

/// Refuses names that no schema, group or key has.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(char::is_control) {
        bail!("'{}' is not a name", name.escape_debug());
    }
    Ok(())
}

/// Refuses what `gsettings` would not take as a schema or key, but as an
/// option, say.
fn check_gnome_name(name: &str) -> Result<()> {
    let is_fine = !name.starts_with('-')
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:/@".contains(c));
    if !is_fine {
        bail!("'{}' is not a schema or key of GNOME", name.escape_debug());
    }
    Ok(())
}

/// The table `value`, which is at `place`.
fn table<'a>(
    place: &[String],
    value: &'a Value
) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| anyhow!("desktop.{} has to be a table", place.join(".")))
}

/// Collects the settings of KDE below `group`, which is at `place`.
fn kde_settings(
    place: &[String],
    group: &Map<String, Value>,
    found: &mut BTreeMap<Place, String>
) -> Result<()> {
    for (key, value) in group {
        check_name(key)?;
        let place: Place = place.iter().chain([key]).cloned().collect();
        if let Value::Object(group) = value {
            kde_settings(&place, group, found)?;
            continue;
        }
        if place.len() < 4 {
            bail!(
                "'{key}' in desktop.kde.{} has to be in a group: {{ {} = {{ \
                 GROUP = {{ {key} = ... }} }} }}",
                place.get(1).map_or("", String::as_str),
                place.get(1).map_or("", String::as_str)
            );
        }
        let value = kde_value(value).with_context(|| name_of(&place))?;
        found.insert(place, value);
    }
    Ok(())
}

impl Desktop {
    /// The block `value`, checked.
    ///
    /// # Errors
    ///
    /// Returns an error that says what is wrong with it.
    pub(super) fn parse(value: Value) -> Result<Self> {
        let desktop = match value {
            Value::Object(fields) => Self(fields),
            _ => bail!("desktop takes a table with `gnome` and `kde`")
        };
        desktop.read()?;
        Ok(desktop)
    }

    /// The settings in it, with their values as the desktops take them.
    fn read(&self) -> Result<BTreeMap<Place, String>> {
        let mut found = BTreeMap::new();
        for (block, value) in &self.0 {
            let own = [block.clone()];
            match block.as_str() {
                GNOME => {
                    for (schema, keys) in table(&own, value)? {
                        check_gnome_name(schema)?;
                        let place = [block.clone(), schema.clone()];
                        for (key, value) in table(&place, keys)? {
                            check_gnome_name(key)?;
                            let place: Place =
                                place.iter().chain([key]).cloned().collect();
                            let value = gnome_value(value)
                                .with_context(|| name_of(&place))?;
                            found.insert(place, value);
                        }
                    }
                }
                KDE => {
                    for (file, groups) in table(&own, value)? {
                        check_name(file)?;
                        let is_inside = Path::new(file)
                            .components()
                            .all(|part| matches!(part, Component::Normal(_)));
                        if !is_inside {
                            bail!(
                                "'{file}' is not a file of KDE: name one in \
                                 ~/.config, such as kdeglobals"
                            );
                        }
                        let place = [block.clone(), file.clone()];
                        let groups = table(&place, groups)?;
                        kde_settings(&place, groups, &mut found)?;
                    }
                }
                _ => bail!("desktop has no '{block}': it has gnome and kde")
            }
        }
        Ok(found)
    }

    /// The settings in it, with their values as the desktops take them.
    #[must_use]
    pub fn settings(&self) -> BTreeMap<Place, String> {
        // It was checked when it was read.
        self.read().unwrap_or_default()
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.settings().is_empty()
    }

    /// Adds what `other` has, which counts more.
    pub(super) fn extend(&mut self, other: Self) {
        /// Puts the fields of `from` into `to`, and tables into tables.
        fn merge(to: &mut Map<String, Value>, from: Map<String, Value>) {
            for (key, value) in from {
                match (to.get_mut(&key), value) {
                    (Some(Value::Object(old)), Value::Object(new))
                        if !old.contains_key("raw")
                            && !new.contains_key("raw") =>
                    {
                        merge(old, new);
                    }
                    (_, value) => {
                        to.insert(key, value);
                    }
                }
            }
        }
        merge(&mut self.0, other.0);
    }

    /// Gives the setting at `place` the value it has in `other`, or none.
    pub fn take_from(&mut self, other: &Self, place: &[String]) {
        let Some((key, tables)) = place.split_last() else {
            return;
        };
        let mut from = Some(&other.0);
        for name in tables {
            from = from
                .and_then(|fields| fields.get(name))
                .and_then(Value::as_object);
        }
        let value = from.and_then(|fields| fields.get(key)).cloned();
        let mut to = &mut self.0;
        for name in tables {
            if value.is_none() && !to.contains_key(name) {
                return;
            }
            let next = to
                .entry(name.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !next.is_object() {
                *next = Value::Object(Map::new());
            }
            let Some(fields) = next.as_object_mut() else {
                return;
            };
            to = fields;
        }
        match value {
            Some(value) => to.insert(key.clone(), value),
            None => to.remove(key)
        };
    }
}

/// `text`, a value as `gsettings` writes or takes it, without what does not
/// change it: spaces, types, how numbers and quotes are written.
fn canonical(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        if char == '\'' || char == '"' {
            let mut inner = String::new();
            while let Some(next) = chars.next() {
                match next {
                    '\\' => match chars.next() {
                        Some('n') => inner.push('\n'),
                        Some(escaped) => inner.push(escaped),
                        None => {}
                    },
                    _ if next == char => break,
                    _ => inner.push(next)
                }
            }
            plain.push_str(&quoted(&inner));
        } else if "[](){}<>,:".contains(char) {
            plain.push(char);
        } else if !char.is_whitespace() {
            let mut word = String::from(char);
            while let Some(next) = chars.next_if(|next| {
                !next.is_whitespace() && !"[]{}<>,:'\"".contains(*next)
                    // `@a(ss)` is one word, `5)` is not.
                    && (char == '@' || !"()".contains(*next))
            }) {
                word.push(next);
            }
            let is_type = char == '@'
                || matches!(
                    word.as_str(),
                    "boolean"
                        | "byte"
                        | "int16"
                        | "uint16"
                        | "int32"
                        | "uint32"
                        | "handle"
                        | "int64"
                        | "uint64"
                        | "double"
                        | "string"
                        | "objectpath"
                        | "signature"
                );
            match word.parse::<f64>() {
                _ if is_type => {}
                Ok(number) => plain.push_str(&number.to_string()),
                Err(_) => plain.push_str(&word)
            }
        }
    }
    plain
}

/// Whether two values of a setting in `block` are the same.
fn is_same(block: &str, a: &str, b: &str) -> bool {
    a == b || (block == GNOME && canonical(a) == canonical(b))
}

/// Why a setting is not read.
enum Missing {
    /// What it belongs to is not installed, which is no mistake.
    NotHere(String),
    /// Something is wrong.
    Wrong(String)
}

/// The programs that are here.
#[derive(Debug, Clone, Default)]
struct Tools {
    /// Whether there is `gsettings`.
    gnome: bool,
    /// The ones to read and write KDE's files with.
    kde: Option<(&'static str, &'static str)>
}

/// Runs `command`, and returns what it printed, without the last line's end.
fn run(command: &mut Command) -> Result<String> {
    let output = command
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| {
            format!("running {}", command.get_program().to_string_lossy())
        })?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        bail!("{}", said.trim());
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok(text.strip_suffix('\n').map(str::to_string).unwrap_or(text))
}

impl Tools {
    /// Those there are.
    fn find() -> Self {
        let has = zoi_core::utils::command_exists;
        Self {
            gnome: has("gsettings"),
            kde: [
                ("kreadconfig6", "kwriteconfig6"),
                ("kreadconfig5", "kwriteconfig5")
            ]
            .into_iter()
            .find(|(read, write)| has(read) && has(write))
        }
    }

    /// `program` for the setting of KDE at `place`.
    fn kde_command(program: &str, place: &[String]) -> Command {
        let mut command = Command::new(program);
        if let [_, file, groups @ .., key] = place {
            command
                .arg(format!("--file={file}"))
                .args(groups.iter().map(|group| format!("--group={group}")))
                .arg(format!("--key={key}"));
        }
        command
    }

    /// `gsettings VERB` for the setting at `place`.
    fn gnome_command(verb: &str, place: &[String]) -> Command {
        let mut command = Command::new("gsettings");
        command.arg(verb).args(place.iter().skip(1));
        command
    }

    /// The value of the setting at `place`, or its default. `None` when KDE
    /// has none.
    fn read(
        &self,
        place: &[String],
        is_default: bool
    ) -> Result<Option<String>, Missing> {
        if place.first().is_some_and(|block| block == GNOME) {
            if !self.gnome {
                return Err(Missing::NotHere(
                    "Settings of GNOME are skipped: there is no `gsettings` \
                     here"
                        .to_string()
                ));
            }
            let mut command = Self::gnome_command("get", place);
            if is_default {
                command.env("GSETTINGS_BACKEND", "memory");
            }
            return run(&mut command).map(Some).map_err(|e| {
                let said = format!("{e:#}");
                if said.contains("No such schema") {
                    Missing::NotHere(format!(
                        "Settings in {} are skipped: what they belong to is \
                         not installed",
                        place.get(1).map_or("", String::as_str)
                    ))
                } else {
                    Missing::Wrong(said)
                }
            });
        }
        let Some((read, _)) = self.kde else {
            return Err(Missing::NotHere(
                "Settings of KDE are skipped: there is no `kwriteconfig6` here"
                    .to_string()
            ));
        };
        let wrong = |e: anyhow::Error| Missing::Wrong(format!("{e:#}"));
        let mut command = Self::kde_command(read, place);
        command.arg(format!("--default={UNSET}"));
        let empty;
        if is_default {
            empty = tempfile::tempdir().map_err(|e| wrong(e.into()))?;
            command.env("XDG_CONFIG_HOME", empty.path());
        }
        let value = run(&mut command).map_err(wrong)?;
        Ok(Some(value).filter(|value| value != UNSET))
    }

    /// Gives the setting at `place` this value, or its default. Returns how
    /// the desktop writes it.
    fn write(&self, place: &[String], value: Option<&str>) -> Result<String> {
        let read = |is_default| {
            self.read(place, is_default).map_err(|e| match e {
                Missing::NotHere(why) | Missing::Wrong(why) => anyhow!(why)
            })
        };
        if place.first().is_some_and(|block| block == GNOME) {
            run(&mut match value {
                Some(value) => {
                    let mut command = Self::gnome_command("set", place);
                    // A negative number would be an option.
                    command.args(value.starts_with('-').then_some("--"));
                    command.arg(value);
                    command
                }
                None => Self::gnome_command("reset", place)
            })?;
        } else {
            let (_, program) = self
                .kde
                .ok_or_else(|| anyhow!("there is no `kwriteconfig6`"))?;
            // Taking a value away also hides the one the distribution has.
            let default = if value.is_none() { read(true)? } else { None };
            let value = value.or(default.as_deref());
            let command = |notify: bool| {
                let mut command = Self::kde_command(program, place);
                command.args(notify.then_some("--notify"));
                match value {
                    Some(value) => {
                        if matches!(value, "true" | "false") {
                            command.arg("--type=bool");
                        }
                        command.args(["--", value]);
                    }
                    None => {
                        command.arg("--delete");
                    }
                }
                command
            };
            // Older ones cannot tell programs about it.
            if run(&mut command(true)).is_err() {
                run(&mut command(false))?;
            }
        }
        let now = read(false)?.unwrap_or_default();
        let block = place.first().map_or("", String::as_str);
        if value.is_some_and(|value| !is_same(block, &now, value)) {
            bail!(
                "it is still {now} after it was set. Without a session of the \
                 desktop, as over SSH, settings cannot be changed"
            );
        }
        Ok(now)
    }
}

/// What is wanted, and what is known.
pub struct Request<'a> {
    /// What Zoi did.
    pub record: &'a Record,
    /// The `home.lua` this is about.
    pub file: &'a Path,
    /// The settings it declares.
    pub desktop: &'a Desktop,
    /// Which of them this is about.
    pub touches: &'a dyn Fn(&[String]) -> bool,
    /// Whether this file of KDE is one of the dotfiles.
    pub is_dotfile: &'a dyn Fn(&str) -> bool
}

/// What is done with a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Do {
    /// Nothing: it is as declared, and Zoi's from now on.
    Keep,
    /// It gets its value.
    Set,
    /// It gets back what it had before.
    Undo,
    /// It is only taken out of the record.
    Forget
}

/// A setting, and what is done with it.
#[derive(Debug, Clone)]
struct Step {
    /// What the record says once it is done, or for one that goes, now.
    entry: SettingEntry,
    /// What it is now.
    found: Option<String>,
    /// What is done.
    what: Do
}

/// What is done with the settings.
#[derive(Debug, Default)]
pub struct DesktopPlan {
    /// The programs it is done with.
    tools: Tools,
    /// The settings.
    steps: Vec<Step>,
    /// What stays, and why.
    notes: Vec<String>,
    /// What is not installed here.
    pub warnings: BTreeSet<String>,
    /// What cannot be done.
    pub problems: Vec<String>
}

/// Decides what has to be done for `request`. Nothing is changed.
#[must_use]
pub fn plan(request: &Request) -> DesktopPlan {
    let mut plan = DesktopPlan::default();
    let wanted: BTreeMap<Place, String> = request
        .desktop
        .settings()
        .into_iter()
        .filter(|(place, _)| (request.touches)(place))
        .collect();
    let gone: Vec<&SettingEntry> = request
        .record
        .settings
        .iter()
        .filter(|entry| {
            entry.by == request.file
                && (request.touches)(&entry.place)
                && !wanted.contains_key(&entry.place)
        })
        .collect();
    if wanted.is_empty() && gone.is_empty() {
        return plan;
    }
    plan.tools = Tools::find();
    for (place, value) in wanted {
        plan.plan_wanted(request, place, value);
    }
    for entry in gone {
        plan.plan_removal(entry);
    }
    plan
}

/// Whether `entry` is still as Zoi left it, when its setting is `found`.
fn is_ours(entry: &SettingEntry, found: Option<&str>) -> bool {
    let block = entry.place.first().map_or("", String::as_str);
    found.is_some_and(|found| {
        entry.set.as_deref() == Some(found)
            || is_same(block, found, &entry.value)
    })
}

impl DesktopPlan {
    /// The value of the setting at `place`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read, after noting why.
    fn read(
        &mut self,
        place: &[String],
        is_default: bool
    ) -> Result<Option<String>, ()> {
        match self.tools.read(place, is_default) {
            Ok(value) => return Ok(value),
            Err(Missing::NotHere(why)) => {
                self.warnings.insert(why);
            }
            Err(Missing::Wrong(why)) => {
                self.problems.push(format!("{}: {why}", name_of(place)));
            }
        }
        Err(())
    }

    /// Plans the declared setting at `place`.
    fn plan_wanted(&mut self, request: &Request, place: Place, value: String) {
        if let [block, file, ..] = place.as_slice()
            && block == KDE
            && (request.is_dotfile)(file)
        {
            self.problems.push(format!(
                "{}: the file {file} is one of your `dotfiles`, so set it \
                 there",
                name_of(&place)
            ));
            return;
        }
        let Ok(found) = self.read(&place, false) else {
            return;
        };
        let known = request
            .record
            .settings
            .iter()
            .find(|entry| entry.place == place);
        let block = place.first().map_or("", String::as_str);
        let is_so = found.as_deref().is_some_and(|found| {
            is_same(block, found, &value)
                || known.is_some_and(|entry| {
                    entry.value == value && entry.set.as_deref() == Some(found)
                })
        });
        let before = match known {
            Some(entry) => entry.before.clone(),
            None => match self.read(&place, true) {
                Ok(default) => found.clone().filter(|_| found != default),
                Err(()) => return
            }
        };
        self.steps.push(Step {
            entry: SettingEntry {
                set: if is_so {
                    found.clone()
                } else {
                    known.and_then(|entry| entry.set.clone())
                },
                place,
                value,
                before,
                by: request.file.to_path_buf()
            },
            found,
            what: if is_so { Do::Keep } else { Do::Set }
        });
    }

    /// Plans what happens to the setting of `entry`, which nothing declares
    /// any more. It stays in the record while it cannot be read.
    fn plan_removal(&mut self, entry: &SettingEntry) {
        let Ok(found) = self.read(&entry.place, false) else {
            return;
        };
        let what = if is_ours(entry, found.as_deref()) {
            Do::Undo
        } else {
            if found.is_some() {
                self.notes.push(format!(
                    "{} stays: it was changed since Zoi set it",
                    name_of(&entry.place)
                ));
            }
            Do::Forget
        };
        self.steps.push(Step {
            entry: entry.clone(),
            found,
            what
        });
    }

    /// What it does, for a person.
    #[must_use]
    pub fn changes(&self) -> Vec<Change> {
        let changes = self.steps.iter().filter_map(|step| {
            let name = name_of(&step.entry.place);
            let value = &step.entry.value;
            let found = step.found.as_deref().unwrap_or_default();
            match step.what {
                Do::Keep | Do::Forget => None,
                Do::Set if step.found.is_none() => {
                    Some(Change::add(&format!("{name}: {value}")))
                }
                Do::Set => {
                    Some(Change::update(&format!("{name}: {found} -> {value}")))
                }
                Do::Undo => {
                    let before =
                        step.entry.before.as_deref().unwrap_or("the default");
                    (before != found).then(|| {
                        Change::update(&format!(
                            "{name}: {found} -> {before}, as before"
                        ))
                    })
                }
            }
        });
        changes
            .chain(self.notes.iter().map(|note| Change::note(note)))
            .collect()
    }

    /// Puts what may be Zoi's doing once this was carried out, or was
    /// interrupted, into `record`.
    pub fn announce(&self, record: &mut Record) {
        for step in &self.steps {
            if matches!(step.what, Do::Keep | Do::Set) {
                put(record, step.entry.clone());
            }
        }
    }

    /// Changes the settings, and says so in `record`. Returns what failed:
    /// that is tried again by the next apply.
    pub fn carry_out(&self, record: &mut Record) -> Vec<String> {
        let mut problems = Vec::new();
        let mut has_kde = false;
        for step in &self.steps {
            let entry = &step.entry;
            let done = match step.what {
                Do::Keep => continue,
                Do::Forget => Ok(None),
                Do::Set => {
                    self.tools.write(&entry.place, Some(&entry.value)).map(Some)
                }
                Do::Undo => self
                    .tools
                    .write(&entry.place, entry.before.as_deref())
                    .map(|_| None)
            };
            match done {
                Ok(Some(set)) => put(
                    record,
                    SettingEntry {
                        set: Some(set),
                        ..entry.clone()
                    }
                ),
                Ok(None) => {
                    record.settings.retain(|other| other.place != entry.place);
                }
                Err(e) => {
                    problems.push(format!("{}: {e:#}", name_of(&entry.place)));
                    continue;
                }
            }
            has_kde |= step.what != Do::Forget
                && entry.place.first().is_some_and(|block| block == KDE);
        }
        if has_kde {
            println!("Some settings of KDE show after the next login.");
        }
        problems
    }
}

/// Puts `entry` into `record`, in the place of the one before.
fn put(record: &mut Record, entry: SettingEntry) {
    match record
        .settings
        .iter_mut()
        .find(|other| other.place == entry.place)
    {
        Some(other) => *other = entry,
        None => record.settings.push(entry)
    }
}

/// What values and mistakes are taken for.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::parse_home_lua_at;

    /// The settings of `desktop({ BLOCKS })`.
    fn read(blocks: &str) -> Result<Desktop> {
        let text = format!("desktop({{ {blocks} }})");
        Ok(parse_home_lua_at(&text, Path::new("/x/home.lua"))?.desktop)
    }

    /// Its settings by their names.
    fn named(desktop: &Desktop) -> Vec<(String, String)> {
        desktop
            .settings()
            .into_iter()
            .map(|(place, value)| (name_of(&place), value))
            .collect()
    }

    #[test]
    fn values_are_written_as_each_desktop_takes_them() {
        let desktop = read(
            r#"
            gnome = { ["org.x"] = {
                a = "it's", b = 1.25, c = 5, d = true, e = { "x", "y" },
                f = {}, g = { raw = "[('xkb', 'us')]" }
            } },
            kde = { kdeglobals = {
                KDE = { SingleClick = false, Inner = { Deep = 1 } }
            } }
            "#
        )
        .expect("settings");
        let expected = [
            ("org.x a", r"'it\'s'"),
            ("org.x b", "1.25"),
            ("org.x c", "5"),
            ("org.x d", "true"),
            ("org.x e", "['x', 'y']"),
            ("org.x f", "[]"),
            ("org.x g", "[('xkb', 'us')]"),
            ("kdeglobals [KDE][Inner] Deep", "1"),
            ("kdeglobals [KDE] SingleClick", "false")
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()));
        assert_eq!(named(&desktop), expected);
    }

    #[test]
    fn mistakes_are_named() {
        for (blocks, said) in [
            ("xfce = {}", "xfce"),
            ("gnome = { ['org.x'] = 5 }", "table"),
            ("gnome = { ['--x'] = { a = 1 } }", "--x"),
            ("gnome = { ['org.x'] = { a = { b = 1 } } }", "raw"),
            ("gnome = { ['org.x'] = { a = 'ZOISEC:v1:x' } }", "secret"),
            ("kde = { ['../x'] = { A = { b = 1 } } }", "../x"),
            ("kde = { kdeglobals = { b = 1 } }", "group"),
            ("kde = { kdeglobals = { A = { b = { 1, 2 } } } }", "lists")
        ] {
            let error = format!("{:#}", read(blocks).expect_err(blocks));
            assert!(error.contains(said), "{blocks}: {error}");
        }
    }

    #[test]
    fn the_same_value_is_known_again() {
        for (a, b) in [
            ("1", "1.0"),
            ("uint32 5", "5"),
            ("@as []", "[]"),
            ("@a(ss) []", "[]"),
            ("['a', 'b']", "[\"a\",\"b\"]"),
            ("[('xkb', 'us')]", "[ ('xkb','us') ]"),
            ("(1, 2)", "(1.0,2)"),
            (r#""it's""#, r"'it\'s'")
        ] {
            assert!(is_same(GNOME, a, b), "{a} {b}");
        }
        for (a, b) in [("'1'", "1"), ("'a b'", "'ab'"), ("true", "'true'")] {
            assert!(!is_same(GNOME, a, b), "{a} {b}");
        }
        assert!(!is_same(KDE, "1", "1.0"));
    }

    #[test]
    fn one_setting_is_taken_from_another_file() {
        let base = "kde = { a = { G = { x = 1, y = 1 } } }";
        let (mut to, from) = (
            read(base).expect("base"),
            read("kde = { a = { G = { x = 2, z = 2 } } }").expect("other")
        );
        let place =
            |key: &str| ["kde", "a", "G", key].map(str::to_string).to_vec();
        for key in ["x", "z", "none"] {
            to.take_from(&from, &place(key));
        }
        let values = |desktop: &Desktop| {
            desktop.settings().into_values().collect::<Vec<_>>()
        };
        assert_eq!(values(&to), ["2", "1", "2"]);
        to.take_from(&from, &place("y"));
        assert_eq!(to, from);
        // Several calls add up.
        let twice = parse_home_lua_at(
            &format!(
                "desktop({{ {base} }}) desktop({{ kde = {{ a = {{ G = {{ x = \
                 3 }} }} }} }})"
            ),
            Path::new("/x/home.lua")
        )
        .expect("two calls");
        assert_eq!(values(&twice.desktop), ["3", "1"]);
    }
}
