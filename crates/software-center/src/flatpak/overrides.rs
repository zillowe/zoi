//! What was changed about what applications may do, for one or for all, by
//! the user for themself or by the administrator for everyone.
//!
//! `flatpak override` can only say the opposite of what holds, or forget
//! everything. So the file it writes is changed here, one entry at a time.
//! What is in it besides stays byte for byte, also what is not known here.
//! What the file will be is known before anything is written, and it is only
//! written over the one that was looked at.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use zoi_core::hash::{HashAlgorithm, calculate_string_hash};

use super::permissions::{Access, Allowed, Permissions, tidy};
use super::{Flatpak, Installation, Installed, is_id};
use crate::process::{Stopper, Way, plain, run_command};

/// The group of the file most lists are in.
const CONTEXT: &str = "Context";

/// The group of the variables.
const ENVIRONMENT: &str = "Environment";

/// The list of the variables that are taken away.
const UNSET: &str = "unset-environment";

/// Where Flatpak keeps what is for everyone. Only what is there is changed
/// as root, whatever the environment says.
const EVERYONES: &str = "/var/lib/flatpak";

/// Replaces a file there.
const REPLACE: &str = include_str!("../../data/flatpak-overrides.sh");

/// Where the program is that asks for the password.
const PKEXEC: [&str; 2] = ["/usr/bin/pkexec", "/run/wrappers/bin/pkexec"];

/// All kinds, in the order they are told of.
const KINDS: [Kind; 9] = [
    Kind::Shared,
    Kind::Socket,
    Kind::Device,
    Kind::Feature,
    Kind::Files,
    Kind::Session,
    Kind::System,
    Kind::Kept,
    Kind::Variable
];

/// The kinds of things an application may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// What it shares with the system, such as the network.
    Shared,
    /// A socket of another program, such as that of the sound server.
    Socket,
    /// Devices.
    Device,
    /// What the sandbox itself allows.
    Feature,
    /// Files and folders.
    Files,
    /// A program of the user's session, by its D-Bus name.
    Session,
    /// A service of the system, by its D-Bus name.
    System,
    /// A folder of the home folder that it keeps for itself.
    Kept,
    /// A variable of its environment.
    Variable
}

impl Kind {
    /// The group and the list it is in. With no list, each entry of the group
    /// is one.
    fn place(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Shared => (CONTEXT, Some("shared")),
            Self::Socket => (CONTEXT, Some("sockets")),
            Self::Device => (CONTEXT, Some("devices")),
            Self::Feature => (CONTEXT, Some("features")),
            Self::Files => (CONTEXT, Some("filesystems")),
            Self::Kept => (CONTEXT, Some("persistent")),
            Self::Session => ("Session Bus Policy", None),
            Self::System => ("System Bus Policy", None),
            Self::Variable => (ENVIRONMENT, None)
        }
    }
}

/// What holds for one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// It is not allowed, or the variable is not there.
    No,
    /// It is allowed. The word says how far, where there is more than one
    /// way: `ro`, `rw` or `create` for files, `see`, `talk` or `own` for
    /// D-Bus names. For a variable it is what that is set to.
    Yes(String),
    /// It is allowed when something holds that only Flatpak can tell, such as
    /// that the desktop has no Wayland.
    Sometimes
}

/// What one file says, or several on top of each other.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rights {
    /// What holds for each thing that is told of.
    all: BTreeMap<(Kind, String), Hold>,
    /// Whether the files that others tell of do not count.
    resets_files: bool
}

/// The items of the list `value` as they are written. A backslash takes the
/// meaning of a semicolon.
fn raw_items(value: &str) -> impl Iterator<Item = &str> {
    let mut is_escaped = false;
    value
        .split(move |c| {
            let ends = c == ';' && !is_escaped;
            is_escaped = c == '\\' && !is_escaped;
            ends
        })
        .filter(|item| !item.is_empty())
}

/// The items of the list `value`.
fn items(value: &str) -> Vec<String> {
    raw_items(value).map(unescaped).collect()
}

/// What `text` in such a file means.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('s') => ' ',
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some(c) => c,
                None => '\\'
            },
            c => c
        });
    }
    out
}

/// `text` as such a file has it; in a list also without a semicolon.
fn escaped(text: &str, in_list: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, c) in text.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            ' ' if at == 0 => out.push_str("\\s"),
            ';' if in_list => out.push_str("\\;"),
            c => out.push(c)
        }
    }
    out
}

/// The place that Flatpak wrote as `path`, where a backslash takes the
/// meaning of a colon or of another one.
fn read_path(path: &str) -> String {
    /// Stands for a real backslash meanwhile.
    const REAL: &str = "\u{1}";
    tidy(&path.replace("\\\\", REAL)).replace(REAL, "\\")
}

/// `path` as Flatpak writes it.
fn written_path(path: &str) -> String {
    path.replace('\\', "\\\\").replace(':', "\\:")
}

/// What the `item` of a list of `kind` is about, and what it says of that.
fn read_item(kind: Kind, item: &str) -> (String, Hold) {
    let (item, not) = match item.strip_prefix('!') {
        Some(rest) => (rest, true),
        None => (item, false)
    };
    if kind == Kind::Files {
        let (path, how) = match item.rsplit_once(':') {
            Some((path, how @ ("ro" | "rw" | "create")))
                if !path.ends_with('\\') =>
            {
                (path, how)
            }
            // Another word takes it away.
            Some((path, "reset")) => (path, ""),
            _ if item == "host-reset" => ("host", ""),
            _ => (item, "rw")
        };
        let hold = if not {
            Hold::No
        } else {
            Hold::Yes(how.to_string())
        };
        return (read_path(path), hold);
    }
    if kind != Kind::Kept
        && let Some((name, _)) = item
            .strip_prefix("if:")
            .and_then(|rest| rest.split_once(':'))
    {
        return (name.to_string(), Hold::Sometimes);
    }
    let hold = if not {
        Hold::No
    } else {
        Hold::Yes(String::new())
    };
    (item.to_string(), hold)
}

impl Rights {
    /// Those in `file`: the metadata of an application, or what the user
    /// changed.
    #[must_use]
    pub fn read(file: &str) -> Self {
        Self::of(&Lines::read(file))
    }

    /// Those in `lines`.
    fn of(lines: &Lines) -> Self {
        /// The kinds that are in a list.
        const LISTS: [Kind; 6] = [
            Kind::Shared,
            Kind::Socket,
            Kind::Device,
            Kind::Feature,
            Kind::Files,
            Kind::Kept
        ];
        let mut rights = Self::default();
        for kind in LISTS {
            let (group, list) = kind.place();
            let value = list.and_then(|list| lines.get(group, list));
            for item in items(value.unwrap_or_default()) {
                rights.resets_files |= kind == Kind::Files
                    && matches!(item.as_str(), "!host:reset" | "!host-reset");
                let (name, hold) = read_item(kind, &item);
                rights.all.insert((kind, name), hold);
            }
        }
        for kind in [Kind::Session, Kind::System, Kind::Variable] {
            for (name, value) in lines.entries(kind.place().0) {
                let hold = match (kind, value) {
                    (Kind::Variable, value) => Hold::Yes(unescaped(value)),
                    (_, "none") => Hold::No,
                    (_, how) => Hold::Yes(how.to_string())
                };
                rights.all.insert((kind, name.to_string()), hold);
            }
        }
        // It counts for more than what the variable is set to.
        let unset = lines.get(CONTEXT, UNSET).unwrap_or_default();
        for name in items(unset) {
            rights.all.insert((Kind::Variable, name), Hold::No);
        }
        rights
    }

    /// Puts `over` on top of them.
    fn put(&mut self, over: Self) {
        if over.resets_files {
            self.all.retain(|(kind, _), _| *kind != Kind::Files);
        }
        self.all.extend(over.all);
    }

    /// What they say of `name`.
    #[must_use]
    pub fn get(&self, kind: Kind, name: &str) -> Option<&Hold> {
        self.all.get(&(kind, name.to_string()))
    }

    /// All of `kind`, by name.
    pub fn of_kind(&self, kind: Kind) -> impl Iterator<Item = (&str, &Hold)> {
        self.all
            .iter()
            .filter(move |((one, _), _)| *one == kind)
            .map(|((_, name), hold)| (name.as_str(), hold))
    }

    /// What they tell of.
    pub fn told(&self) -> impl Iterator<Item = &(Kind, String)> {
        self.all.keys()
    }

    /// Whether they say nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// How many things they tell of.
    #[must_use]
    pub fn len(&self) -> usize {
        self.all.len()
    }
}

/// What allowing `name` as `hold` lets an application do, when that is more
/// than every application may.
#[must_use]
pub fn means(kind: Kind, name: &str, hold: &Hold) -> Option<Allowed> {
    let Hold::Yes(how) = hold else {
        return None;
    };
    let (group, list) = kind.place();
    let line = match (kind, list) {
        (Kind::Variable | Kind::Kept, _) => return None,
        (Kind::Files, _) => {
            format!("filesystems={}:{how}", escaped(name, true))
        }
        (_, Some(list)) => format!("{list}={name}"),
        (_, None) => format!("{name}={how}")
    };
    Permissions::read(&format!("[{group}]\n{line}\n"))
        .in_words()
        .into_iter()
        .next()
}

/// What an application can do when `hold` of `name` leaves nothing of its
/// sandbox; `None` when it leaves something. For files that is [`reaches`].
#[must_use]
pub fn opens(kind: Kind, name: &str, hold: &Hold) -> Option<&'static str> {
    let how = match hold {
        Hold::No => return None,
        Hold::Yes(how) => how.as_str(),
        Hold::Sometimes => ""
    };
    match (kind, name) {
        (Kind::Socket, "session-bus") => {
            Some("Have your other programs do anything for it")
        }
        (Kind::Device, "all") => Some(
            "Use every device without asking, such as cameras and keyboards"
        ),
        (Kind::Session, name) if how != "see" => {
            let helper = "org.freedesktop.Flatpak";
            // This stands for the name itself too.
            let is_it = match name.strip_suffix(".*") {
                Some(start) => helper.strip_prefix(start).is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with('.')
                }),
                None => name == helper
            };
            is_it.then_some("Run any command outside its sandbox")
        }
        _ => None
    }
}

/// What an application reaches with `hold` of `name`, when those are files
/// that lead out of its sandbox once it can change them.
#[must_use]
pub fn reaches(kind: Kind, name: &str, hold: &Hold) -> Option<Access> {
    match (kind, hold) {
        (Kind::Files, Hold::Yes(how)) => Access::of(name, how),
        _ => None
    }
}

/// The lines of such a file, each with its end. Whoever wrote it finds it
/// again as it was, but for what was changed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Lines(Vec<String>);

/// How `line` ends.
fn ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

/// `line` without its end.
fn body(line: &str) -> &str {
    line.strip_suffix(ending(line)).unwrap_or(line)
}

/// The group that `line` begins.
fn group_of(line: &str) -> Option<&str> {
    line.trim().strip_prefix('[')?.strip_suffix(']')
}

/// The key and the value in `line`, unless that is something else.
fn entry(line: &str) -> Option<(&str, &str)> {
    if line.trim_start().starts_with(['#', '[']) {
        return None;
    }
    let (key, value) = body(line).split_once('=')?;
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    Some((key.trim(), value))
}

/// Whether `line` says nothing.
fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

impl Lines {
    /// Reads `text`.
    fn read(text: &str) -> Self {
        Self(
            text.split_inclusive('\n')
                .map(ToString::to_string)
                .collect()
        )
    }

    /// Whether Flatpak can read them. Otherwise it goes by none of them.
    fn are_valid(&self) -> bool {
        self.grouped().all(|(_, group, line)| {
            is_blank(line)
                || line.trim_start().starts_with('#')
                || group_of(line).is_some()
                || group.is_some()
                    && entry(line).is_some_and(|(key, _)| !key.is_empty())
        })
    }

    /// Each line with its place and the group it is in.
    fn grouped(&self) -> impl Iterator<Item = (usize, Option<&str>, &str)> {
        let mut group = None;
        self.0.iter().enumerate().map(move |(at, line)| {
            group = group_of(line).or(group);
            (at, group, line.as_str())
        })
    }

    /// The entries of `group`.
    fn entries<'a>(
        &'a self,
        group: &'a str
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.grouped()
            .filter(move |(_, one, _)| *one == Some(group))
            .filter_map(|(_, _, line)| entry(line))
    }

    /// The value of `key` in `group`: the last one, as for Flatpak.
    fn get<'a>(&'a self, group: &'a str, key: &str) -> Option<&'a str> {
        self.entries(group)
            .filter(|(one, _)| *one == key)
            .last()
            .map(|(_, value)| value)
    }

    /// Sets `key` in `group` to `value`, or takes it out. No other line
    /// changes.
    fn set(&mut self, group: &str, key: &str, value: Option<&str>) {
        let places: Vec<usize> = self
            .grouped()
            .filter(|(_, one, line)| {
                *one == Some(group)
                    && entry(line).is_some_and(|(one, _)| one == key)
            })
            .map(|(at, ..)| at)
            .collect();
        let Some(value) = value else {
            for at in places.into_iter().rev() {
                self.take_out(at);
            }
            return;
        };
        let Some(line) = places.last().and_then(|at| self.0.get_mut(*at))
        else {
            self.add(group, key, value);
            return;
        };
        let end = ending(line);
        let old = entry(line).map_or(0, |(_, value)| value.len());
        line.truncate(body(line).len().saturating_sub(old));
        line.push_str(value);
        line.push_str(end);
    }

    /// Takes out the line `at`, and its group when that says nothing else.
    fn take_out(&mut self, at: usize) {
        self.0.remove(at);
        let is_head = |line: &String| group_of(line).is_some();
        let before = self.0.get(..at).unwrap_or_default();
        let Some(head) = before.iter().rposition(is_head) else {
            return;
        };
        let rest = self.0.get(head + 1..).unwrap_or_default();
        let count = rest.iter().position(is_head).unwrap_or(rest.len());
        if !rest.iter().take(count).all(|line| is_blank(line)) {
            return;
        }
        self.0.drain(head..=head + count);
        // The empty line that parted it from the one before.
        if head == self.0.len() {
            self.0.pop_if(|line| is_blank(line));
        }
    }

    /// Adds a line with `key` to `group`, which can be new.
    fn add(&mut self, group: &str, key: &str, value: &str) {
        let end = match self.0.first().map(|line| ending(line)) {
            Some("\r\n") => "\r\n",
            _ => "\n"
        };
        let last = self
            .grouped()
            .filter(|(_, one, line)| *one == Some(group) && !is_blank(line))
            .last()
            .map(|(at, ..)| at);
        let after = last.or(self.0.len().checked_sub(1));
        if let Some(line) = after.and_then(|at| self.0.get_mut(at))
            && ending(line).is_empty()
        {
            line.push_str(end);
        }
        let line = format!("{key}={value}{end}");
        if let Some(at) = last {
            self.0.insert(at + 1, line);
            return;
        }
        if self.0.last().is_some_and(|line| !is_blank(line)) {
            self.0.push(end.to_string());
        }
        self.0.push(format!("[{group}]{end}"));
        self.0.push(line);
    }

    /// Changes what is said of `name` to `hold`, or says nothing of it.
    fn change(&mut self, kind: Kind, name: &str, hold: Option<&Hold>) {
        let (group, list) = kind.place();
        if let Some(list) = list {
            let new = hold.map(|hold| {
                let name = match kind {
                    Kind::Files => written_path(name),
                    _ => name.to_string()
                };
                match (kind, hold) {
                    (_, Hold::No) => format!("!{name}"),
                    // Reading and changing is what it is without a word.
                    (Kind::Files, Hold::Yes(how)) if how != "rw" => {
                        format!("{name}:{how}")
                    }
                    _ => name
                }
            });
            self.change_list(
                group,
                list,
                |item| read_item(kind, item).0 == name,
                new.as_deref()
            );
            return;
        }
        if kind != Kind::Variable {
            let how = hold.map(|hold| match hold {
                Hold::Yes(how) => how.as_str(),
                Hold::No | Hold::Sometimes => "none"
            });
            self.set(group, name, how);
            return;
        }
        let value = hold.map(|hold| match hold {
            Hold::Yes(text) => escaped(text, false),
            // Flatpak did not know the list once, and took this for it.
            Hold::No | Hold::Sometimes => String::new()
        });
        let is_gone = matches!(hold, Some(Hold::No | Hold::Sometimes));
        self.change_list(
            CONTEXT,
            UNSET,
            |item| item == name,
            is_gone.then_some(name)
        );
        self.set(group, name, value.as_deref());
    }

    /// Takes the items out of the list `key` in `group` that `goes` is true
    /// for, and puts `new` at its end. The others stay as they are written.
    fn change_list(
        &mut self,
        group: &str,
        key: &str,
        goes: impl Fn(&str) -> bool,
        new: Option<&str>
    ) {
        let old = self.get(group, key).unwrap_or_default();
        let mut value = String::new();
        let mut is_other = new.is_some();
        for item in raw_items(old) {
            if goes(&unescaped(item)) {
                is_other = true;
            } else {
                value.push_str(item);
                value.push(';');
            }
        }
        if let Some(new) = new {
            value.push_str(&escaped(new, true));
            value.push(';');
        }
        if is_other {
            let value = (!value.is_empty()).then_some(value.as_str());
            self.set(group, key, value);
        }
    }

    /// Whether they say nothing.
    fn is_empty(&self) -> bool {
        self.0.iter().all(|line| is_blank(line))
    }
}

impl std::fmt::Display for Lines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|line| f.write_str(line))
    }
}

/// What may be changed: one application, or all.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Whose {
    /// All applications.
    All,
    /// That with this ID.
    App(String)
}

impl Whose {
    /// The name of its file.
    fn file(&self) -> &str {
        match self {
            Self::All => "global",
            Self::App(id) => id
        }
    }
}

/// Changes that are not written yet: what holds of each from then on, and
/// `None` for what is as it is without them.
pub type Drafts = BTreeMap<(Kind, String), Option<Hold>>;

/// Something that is another than before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Altered {
    /// Its kind.
    pub kind: Kind,
    /// Which.
    pub name: String,
    /// What held.
    pub before: Option<Hold>,
    /// What holds from then on.
    pub after: Option<Hold>
}

/// What an application may do, or all, and what of that was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    /// Of what.
    pub whose: Whose,
    /// Whether it is what was changed for everyone, not by the user for
    /// themself.
    pub everyone: bool,
    /// What holds without what was changed here.
    pub usual: Rights,
    /// What was changed.
    pub own: Rights,
    /// The file that says so, if there is one.
    text: Option<String>
}

impl Overview {
    /// What `text`, the file with what was changed of `whose`, makes of what
    /// is `usual`.
    #[must_use]
    pub fn new(
        whose: Whose,
        everyone: bool,
        usual: Rights,
        text: Option<String>
    ) -> Self {
        Self {
            whose,
            everyone,
            usual,
            own: Rights::read(text.as_deref().unwrap_or_default()),
            text
        }
    }

    /// The file.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// How it is when `drafts` are written.
    #[must_use]
    pub fn with(&self, drafts: &Drafts) -> Self {
        let mut lines = Lines::read(self.text().unwrap_or_default());
        for ((kind, name), hold) in drafts {
            if self.own.get(*kind, name) != hold.as_ref() {
                lines.change(*kind, name, hold.as_ref());
            }
        }
        if lines == Lines::read(self.text().unwrap_or_default()) {
            return self.clone();
        }
        let text = (!lines.is_empty()).then(|| lines.to_string());
        Self::new(self.whose.clone(), self.everyone, self.usual.clone(), text)
    }

    /// What is another in `after`, also what only goes along with a change.
    #[must_use]
    pub fn altered(&self, after: &Self) -> Vec<Altered> {
        let mut all = Vec::new();
        for kind in KINDS {
            let mut names = self.names(kind);
            names.extend(after.names(kind));
            names.sort_unstable();
            names.dedup();
            for name in names {
                let (was, is) = (self.get(kind, name), after.get(kind, name));
                if was != is {
                    all.push(Altered {
                        kind,
                        name: name.to_string(),
                        before: was.0.cloned(),
                        after: is.0.cloned()
                    });
                }
            }
        }
        all
    }

    /// The lines of the file that go, and those that come in `after`.
    #[must_use]
    pub fn lines(&self, after: &Self) -> (Vec<String>, Vec<String>) {
        let read = |one: &Self| -> Vec<String> {
            one.text()
                .unwrap_or_default()
                .lines()
                .filter(|line| !is_blank(line))
                .map(plain)
                .collect()
        };
        let (mut gone, mut new) = (read(self), read(after));
        gone.retain(|line| {
            let same = new.iter().position(|one| one == line);
            if let Some(at) = same {
                new.remove(at);
            }
            same.is_none()
        });
        (gone, new)
    }

    /// What of all that holds leaves nothing of the sandbox, in words.
    #[must_use]
    pub fn opens(&self) -> Vec<&'static str> {
        let mut all = Vec::new();
        for kind in KINDS {
            for name in self.names(kind) {
                let hold = self.get(kind, name).0;
                all.extend(hold.and_then(|hold| opens(kind, name, hold)));
            }
        }
        all.dedup();
        all
    }

    /// The files it reaches that lead out of the sandbox once it can change
    /// them.
    #[must_use]
    pub fn reaches(&self) -> Vec<Access> {
        self.names(Kind::Files)
            .into_iter()
            .filter_map(|name| {
                reaches(Kind::Files, name, self.get(Kind::Files, name).0?)
            })
            .collect()
    }

    /// What else the file says, which is not known here and stays.
    #[must_use]
    pub fn others(&self) -> Vec<String> {
        let is_known = |group: &str, key: &str| {
            (group, key) == (CONTEXT, UNSET)
                || KINDS.iter().any(|kind| {
                    let (one, list) = kind.place();
                    one == group && list.is_none_or(|list| list == key)
                })
        };
        Lines::read(self.text().unwrap_or_default())
            .grouped()
            .filter_map(|(_, group, line)| {
                let (group, (key, value)) = (group?, entry(line)?);
                (!is_known(group, key))
                    .then(|| plain(&format!("[{group}] {key}={value}")))
            })
            .collect()
    }

    /// What holds for `name`, and whether that is as it was changed here.
    #[must_use]
    pub fn get(&self, kind: Kind, name: &str) -> (Option<&Hold>, bool) {
        match self.own.get(kind, name) {
            Some(hold) => (Some(hold), true),
            // What was reset here is not there any more.
            None if kind == Kind::Files && self.own.resets_files => {
                (None, false)
            }
            None => (self.usual.get(kind, name), false)
        }
    }

    /// The names of `kind` that anything is told of.
    #[must_use]
    pub fn names(&self, kind: Kind) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .usual
            .of_kind(kind)
            .chain(self.own.of_kind(kind))
            .map(|(name, _)| name)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

/// The text of `path`, unless that is missing.
fn read_file(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e)
            .with_context(|| format!("{} could not be read", path.display()))
    }
}

/// Replaces `path` with `text` at once, or deletes it without one.
fn write_file(path: &Path, text: Option<&str>) -> Result<()> {
    let is_link = fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    // A link, such as one to somebody's dotfiles, stays one.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = match text {
        Some(text) => text,
        None if is_link => "",
        None => {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(e.into())
                }
                _ => Ok(())
            };
        }
    };
    let dir = path.parent().context("It has no folder")?;
    fs::create_dir_all(dir)?;
    let mut new = tempfile::NamedTempFile::new_in(dir)?;
    new.write_all(text.as_bytes())?;
    new.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // As Flatpak writes it, or as it is.
        let mode = fs::metadata(&path)
            .map_or(0o644, |old| old.permissions().mode() & 0o777);
        new.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    new.persist(&path)?;
    Ok(())
}

/// The arguments for [`REPLACE`] to have the file `name` in `dir` be `after`
/// if it still is `before`.
fn replacing(
    dir: &str,
    name: &str,
    before: Option<&str>,
    after: Option<&str>
) -> Vec<String> {
    let sum = |text: Option<&str>| match text {
        Some(text) => calculate_string_hash(text, HashAlgorithm::Sha256),
        None => "none".to_string()
    };
    ["/bin/sh", "-c", REPLACE, "zoi-software-center", dir, name]
        .map(ToString::to_string)
        .into_iter()
        .chain([sum(before), sum(after)])
        .collect()
}

impl Flatpak {
    /// The file with what was changed of `whose` for `installation`.
    fn override_file(
        &self,
        whose: &Whose,
        installation: &Installation
    ) -> Result<PathBuf> {
        if let Whose::App(id) = whose {
            ensure!(is_id(id), "This is not the ID of an application.");
        }
        let dir = self.dir(installation).context("There is no home folder")?;
        Ok(dir.join("overrides").join(whose.file()))
    }

    /// Whether what holds for everyone is where it can be changed.
    #[must_use]
    pub fn can_change_everyones(&self) -> bool {
        self.dir(&Installation::System) == Some(Path::new(EVERYONES))
    }

    /// What `copy` may do, or all applications without one, with what the
    /// user changed of that, or what was changed for `everyone`.
    ///
    /// # Errors
    ///
    /// Returns which file could not be read.
    pub fn overview(
        &self,
        copy: Option<&Installed>,
        everyone: bool
    ) -> Result<Overview> {
        let read = |whose: &Whose, installation: &Installation| {
            read_file(&self.override_file(whose, installation)?)
        };
        let mut usual = Rights::default();
        let mut put = |text: Option<String>| {
            usual.put(Rights::read(&text.unwrap_or_default()));
        };
        let (user, system) = (&Installation::User, &Installation::System);
        let place = if everyone { system } else { user };
        let Some(copy) = copy else {
            let text = read(&Whose::All, place)?;
            return Ok(Overview::new(Whose::All, everyone, usual, text));
        };
        let reference = &copy.reference;
        let whose = Whose::App(reference.id.clone());
        let metadata = self
            .dir(&copy.installation)
            .context("Its place is gone")?
            .join("app")
            .join(&reference.id)
            .join(&reference.arch)
            .join(&reference.branch)
            .join("active/metadata");
        put(Some(fs::read_to_string(&metadata).with_context(|| {
            format!("{} could not be read", metadata.display())
        })?));
        // Flatpak looks at the administrator's for what is for everyone. Those
        // are at one place, also for the further installations.
        if copy.installation != Installation::User {
            put(read(&Whose::All, system)?);
            if !everyone {
                put(read(&whose, system)?);
            }
        }
        if !everyone {
            put(read(&Whose::All, user)?);
        }
        let text = read(&whose, place)?;
        Ok(Overview::new(whose, everyone, usual, text))
    }

    /// Has the file that `before` was read from be as in `after`. For
    /// everyone that asks for the password. It holds from the next start of
    /// an application on.
    ///
    /// # Errors
    ///
    /// Returns why the file could not be changed, such as that somebody else
    /// did meanwhile. It is as before then.
    pub fn save_rights(
        &self,
        before: &Overview,
        after: &Overview
    ) -> Result<()> {
        ensure!(
            Lines::read(before.text().unwrap_or_default()).are_valid(),
            "There is something in the file that Flatpak cannot read. Correct \
             or delete it first: {}",
            self.rights_file(before)?.display()
        );
        if before.everyone {
            ensure!(
                self.can_change_everyones(),
                "Flatpak is not in {EVERYONES} here."
            );
            let pkexec = PKEXEC
                .into_iter()
                .find(|path| Path::new(path).is_file())
                .context("pkexec is missing, which asks for the password")?;
            // That it can be one was checked with the path.
            let mut argv = vec![pkexec.to_string()];
            argv.extend(replacing(
                &format!("{EVERYONES}/overrides"),
                before.whose.file(),
                before.text(),
                after.text()
            ));
            let text = after.text().unwrap_or_default();
            let stopper = Stopper::default();
            run_command(&argv, Some(text), Way::Printing, &stopper, &|_| {})?;
            return Ok(());
        }
        let path = self.rights_file(before)?;
        ensure!(
            read_file(&path)?.as_deref() == before.text(),
            "The file was changed in the meantime. Look at your changes again."
        );
        write_file(&path, after.text())
            .with_context(|| format!("{} was not changed", path.display()))
    }

    /// The file that says what `overview` tells was changed.
    ///
    /// # Errors
    ///
    /// Returns an error if there cannot be one.
    pub fn rights_file(&self, overview: &Overview) -> Result<PathBuf> {
        let place = if overview.everyone {
            Installation::System
        } else {
            Installation::User
        };
        self.override_file(&overview.whose, &place)
    }
}

/// What is wrong with what was typed as the `name` of something of `kind`,
/// or the name as Flatpak takes it.
///
/// # Errors
///
/// Returns that in words for the user.
pub fn name_of(kind: Kind, typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Fill in the line.".to_string());
    }
    if typed != plain(typed) || typed.contains('\t') {
        return Err("It has characters that cannot be shown.".to_string());
    }
    match kind {
        Kind::Files => {
            let name = tidy(typed);
            let first = name.split('/').next().unwrap_or_default();
            let is_place = first.is_empty()
                || first == "~"
                || first.starts_with("xdg-")
                || matches!(
                    name.as_str(),
                    "home" | "host" | "host-os" | "host-etc" | "host-root"
                );
            if name == "/" {
                return Err("Flatpak does not take / for everything. That is \
                            called host."
                    .to_string());
            }
            if typed.contains(['\\', ':']) {
                return Err("The path cannot have \\ or : in it.".to_string());
            }
            if !is_place {
                return Err("Give the whole path, from / or from ~, such as \
                            ~/Games."
                    .to_string());
            }
            if name.split('/').any(|part| part == "..") {
                return Err("The path cannot have .. in it.".to_string());
            }
            Ok(name)
        }
        Kind::Kept => {
            let name = typed.trim_start_matches("~/").trim_end_matches('/');
            if name.is_empty()
                || name.starts_with('/')
                || name.split('/').any(|part| part == "..")
            {
                return Err("Give a folder in your home folder, such as \
                            .mygame."
                    .to_string());
            }
            Ok(name.to_string())
        }
        Kind::Session | Kind::System => {
            let bare = typed.strip_suffix(".*").unwrap_or(typed);
            let is_name = bare.split('.').count() > 1
                && typed.len() <= 255
                && bare.split('.').all(|part| {
                    !part.is_empty()
                        && !part.starts_with(|c: char| c.is_ascii_digit())
                        && part.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
                        })
                });
            if is_name {
                Ok(typed.to_string())
            } else {
                Err("A name has words with dots between them, such as \
                     org.example.Player or org.example.*."
                    .to_string())
            }
        }
        Kind::Variable => {
            let is_name = !typed.starts_with(|c: char| c.is_ascii_digit())
                && typed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if is_name {
                Ok(typed.to_string())
            } else {
                Err("A name has only letters, digits and _, such as GTK_THEME."
                    .to_string())
            }
        }
        Kind::Shared | Kind::Socket | Kind::Device | Kind::Feature => {
            Ok(typed.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something allowed, as far as `how`.
    fn yes(how: &str) -> Hold {
        Hold::Yes(how.to_string())
    }

    /// `text` after `change`.
    fn changed(text: &str, change: impl FnOnce(&mut Lines)) -> String {
        let mut lines = Lines::read(text);
        change(&mut lines);
        lines.to_string()
    }

    #[test]
    fn a_file_is_read() {
        let rights = Rights::read(concat!(
            "[Context]\nshared=network;!ipc;\n",
            "sockets=x11;if:x11:!has-wayland;\n",
            "filesystems=home:ro;!~/a\\;b;xdg-music;\n",
            "persistent=.game;\nunset-environment=GONE;\n\n",
            "[Session Bus Policy]\norg.a.B=talk\norg.a.C=none\n\n",
            "[Environment]\nGONE=\nA=\\sb\\\\c\n"
        ));
        for (kind, name, hold) in [
            (Kind::Shared, "network", yes("")),
            (Kind::Shared, "ipc", Hold::No),
            (Kind::Socket, "x11", Hold::Sometimes),
            (Kind::Files, "home", yes("ro")),
            (Kind::Files, "~/a;b", Hold::No),
            (Kind::Files, "xdg-music", yes("rw")),
            (Kind::Kept, ".game", yes("")),
            (Kind::Session, "org.a.B", yes("talk")),
            (Kind::Session, "org.a.C", Hold::No),
            (Kind::Variable, "GONE", Hold::No),
            (Kind::Variable, "A", yes(" b\\c"))
        ] {
            assert_eq!(rights.get(kind, name), Some(&hold), "{name}");
        }
        assert_eq!(rights.len(), 11);
    }

    #[test]
    fn one_change_leaves_the_rest() {
        let text = concat!(
            "# Mine\n[Context]\nshared=!network;\n",
            "new-things=one;\n\n[Policy x]\na=b\n"
        );
        let more = changed(text, |lines| {
            lines.change(Kind::Files, "~/Games", Some(&yes("ro")));
            lines.change(Kind::Shared, "ipc", Some(&Hold::No));
        });
        assert_eq!(
            more,
            concat!(
                "# Mine\n[Context]\nshared=!network;!ipc;\n",
                "new-things=one;\nfilesystems=~/Games:ro;\n\n",
                "[Policy x]\na=b\n"
            )
        );
        let back = changed(&more, |lines| {
            lines.change(Kind::Files, "~/Games", None);
            lines.change(Kind::Shared, "ipc", None);
        });
        assert_eq!(back, text);
    }

    #[test]
    fn everything_can_be_changed_and_changed_back() {
        let all = [
            (Kind::Socket, "x11", Hold::No, "[Context]\nsockets=!x11;\n"),
            (
                Kind::Files,
                "~/a;b",
                yes("create"),
                "[Context]\nfilesystems=~/a\\;b:create;\n"
            ),
            (
                Kind::Files,
                "host",
                yes("rw"),
                "[Context]\nfilesystems=host;\n"
            ),
            (
                Kind::System,
                "org.a.B",
                Hold::No,
                "[System Bus Policy]\norg.a.B=none\n"
            ),
            (
                Kind::Variable,
                "A",
                yes(" b\\"),
                "[Environment]\nA=\\sb\\\\\n"
            ),
            (
                Kind::Variable,
                "A",
                Hold::No,
                "[Context]\nunset-environment=A;\n\n[Environment]\nA=\n"
            )
        ];
        for (kind, name, hold, text) in all {
            let is = changed("", |lines| lines.change(kind, name, Some(&hold)));
            assert_eq!(is, text);
            assert_eq!(Rights::read(&is).get(kind, name), Some(&hold));
            let back = changed(&is, |lines| lines.change(kind, name, None));
            assert_eq!(back, "");
        }
        // One that holds sometimes is told of in two items.
        let sometimes = "[Context]\nsockets=x11;if:x11:!has-wayland;\n";
        let is = changed(sometimes, |lines| {
            lines.change(Kind::Socket, "x11", Some(&Hold::No));
        });
        assert_eq!(is, "[Context]\nsockets=!x11;\n");
    }

    #[test]
    fn what_others_wrote_stays_byte_for_byte() {
        // As people, Flatseal and a newer Flatpak could have left it.
        let text = concat!(
            "# By hand\r\n\n[Context]\n  shared = network ;\n\n\n",
            "new-things=a\\;b;;c\n; not a comment=x\n",
            "sockets=x11;if:x11:!has-wayland;\\!odd\n[Empty]\n\n",
            "[USB Devices]\nenumerable-devices=all\n",
            "[Policy org.a.B]\nx[de]=\tone\n",
            "[Context]\ndevices=!all;dri;\n# The end"
        );
        let same = changed(text, |_| {});
        assert_eq!(same, text);
        let all = [
            (Kind::Device, "input", Hold::No),
            (Kind::Files, "~/Games", yes("ro")),
            (Kind::Session, "org.a.C", yes("talk")),
            (Kind::Variable, "A", Hold::No)
        ];
        let more = changed(text, |lines| {
            for (kind, name, hold) in &all {
                lines.change(*kind, name, Some(hold));
            }
        });
        // All that was there is still there, in its order.
        let mut left = more.lines();
        for line in text.lines().filter(|line| !line.starts_with("devices")) {
            assert!(left.any(|one| one == line), "{line} in {more}");
        }
        assert!(more.contains("\ndevices=!all;dri;!input;\n"), "{more}");
        let back = changed(&more, |lines| {
            for (kind, name, _) in &all {
                lines.change(*kind, name, None);
            }
        });
        // But for the end of the last line, which had none.
        assert_eq!(back, format!("{text}\r\n"));
        // An item goes alone, and the line keeps how it was written.
        let less = changed(text, |lines| {
            lines.change(Kind::Socket, "x11", None);
        });
        let line = "sockets=x11;if:x11:!has-wayland;\\!odd\n";
        assert_eq!(less, text.replace(line, "sockets=\\!odd;\n"));
    }

    #[test]
    fn the_last_of_two_counts() {
        let text = "[Context]\nshared=ipc;\nshared=network;\n";
        let more = changed(text, |lines| {
            lines.change(Kind::Shared, "network", Some(&Hold::No));
        });
        assert_eq!(more, "[Context]\nshared=ipc;\nshared=!network;\n");
        // The other one would count without it.
        let none = changed(&more, |lines| {
            lines.change(Kind::Shared, "network", None);
        });
        assert_eq!(none, "");
    }

    #[test]
    fn what_flatpak_cannot_read_is_noticed() {
        for (text, is_valid) in [
            ("", true),
            ("# a\n\n[Context]\nshared=a;\n", true),
            ("shared=a;\n", false),
            ("[Context]\nshared\n", false),
            ("[Context]\n=a\n", false),
            ("[Context\nshared=a\n", false)
        ] {
            assert_eq!(Lines::read(text).are_valid(), is_valid, "{text}");
        }
    }

    #[test]
    fn a_path_is_written_as_flatpak_does() {
        for (item, name) in [
            ("/srv/a\\:b:ro", "/srv/a:b"),
            ("/srv/a\\\\b", "/srv/a\\b"),
            ("home/x/", "~/x"),
            ("!host:reset", "host"),
            ("!host-reset", "host")
        ] {
            assert_eq!(read_item(Kind::Files, item).0, name);
        }
        for name in ["/srv/a:b", "/srv/a\\b", "/srv/a:ro"] {
            for how in ["ro", "rw", "create"] {
                let text = changed("", |lines| {
                    lines.change(Kind::Files, name, Some(&yes(how)));
                });
                let rights = Rights::read(&text);
                assert_eq!(rights.get(Kind::Files, name), Some(&yes(how)));
                assert_eq!(rights.len(), 1);
            }
        }
    }

    #[test]
    fn a_change_is_told_before_it_is_written() {
        let usual = "[Context]\nshared=network;\nfilesystems=home;/srv;\n";
        let own = concat!(
            "[Context]\nfilesystems=!host:reset;/a;\n",
            "[USB Devices]\nhidden-devices=all\n"
        );
        let now = Overview::new(
            Whose::App("org.a.App".to_string()),
            false,
            Rights::read(usual),
            Some(own.to_string())
        );
        let key = |kind, name: &str| (kind, name.to_string());
        let drafts = Drafts::from([
            (key(Kind::Shared, "network"), Some(Hold::No)),
            (key(Kind::Files, "host"), None),
            // It is so already.
            (key(Kind::Files, "/a"), Some(yes("rw")))
        ]);
        let after = now.with(&drafts);
        assert_eq!(
            after.text(),
            Some(concat!(
                "[Context]\nfilesystems=/a;\nshared=!network;\n",
                "[USB Devices]\nhidden-devices=all\n"
            ))
        );
        // Also what is allowed again when nothing takes all away any more.
        let told: Vec<_> = now
            .altered(&after)
            .into_iter()
            .map(|one| (one.name, one.before, one.after))
            .collect();
        assert_eq!(
            told,
            [
                ("network".to_string(), Some(yes("")), Some(Hold::No)),
                ("/srv".to_string(), None, Some(yes("rw"))),
                ("home".to_string(), None, Some(yes("rw"))),
                ("host".to_string(), Some(Hold::No), None)
            ]
        );
        let (gone, new) = now.lines(&after);
        assert_eq!(gone, ["filesystems=!host:reset;/a;"]);
        assert_eq!(new, ["filesystems=/a;", "shared=!network;"]);
        assert_eq!(after.others(), ["[USB Devices] hidden-devices=all"]);

        // Taking everything back leaves what is not known here.
        let all: Drafts =
            after.own.told().map(|one| (one.clone(), None)).collect();
        assert_eq!(
            after.with(&all).text(),
            Some("[USB Devices]\nhidden-devices=all\n")
        );
        assert_eq!(now.with(&Drafts::new()), now);
    }

    #[test]
    fn what_leaves_no_sandbox_is_told() {
        let is_open = |kind, name: &str, how: &str| {
            opens(kind, name, &yes(how)).is_some()
        };
        for (kind, name, how, open) in [
            (Kind::Socket, "session-bus", "", true),
            (Kind::Socket, "wayland", "", false),
            (Kind::Device, "all", "", true),
            (Kind::Device, "dri", "", false),
            (Kind::Session, "org.freedesktop.Flatpak", "talk", true),
            (Kind::Session, "org.freedesktop.Flatpak.*", "own", true),
            (Kind::Session, "org.freedesktop.*", "talk", true),
            (Kind::Session, "org.freedesktop.Flatpak", "see", false),
            (Kind::Session, "org.freedesktop.Flat.*", "talk", false),
            (Kind::System, "org.freedesktop.Flatpak", "talk", false)
        ] {
            assert_eq!(is_open(kind, name, how), open, "{name} {how}");
        }
        assert_eq!(opens(Kind::Device, "all", &Hold::No), None);
    }

    #[test]
    fn files_that_lead_out_are_told_by_what_holds() {
        let now = Overview::new(
            Whose::App("org.a.App".to_string()),
            false,
            Rights::read("[Context]\nfilesystems=host;xdg-config:ro;/srv;\n"),
            Some("[Context]\nfilesystems=!host;home:ro;\n".to_string())
        );
        let writes = |one: &Overview| -> Vec<bool> {
            one.reaches().iter().map(|access| access.writes).collect()
        };
        // The home folder and the settings, only to be read.
        assert_eq!(writes(&now), [false, false]);
        let home = (Kind::Files, "home".to_string());
        let after = now.with(&Drafts::from([(home, Some(yes("rw")))]));
        assert_eq!(writes(&after), [true, false]);
        let host = (Kind::Files, "host".to_string());
        let after = now.with(&Drafts::from([(host, None)]));
        assert_eq!(writes(&after), [false, true, false]);
    }

    #[test]
    fn what_was_changed_counts_for_more() {
        let mut usual = Rights::read(
            "[Context]\nfilesystems=home;xdg-music;\nshared=network;\n"
        );
        usual.put(Rights::read("[Context]\nshared=!network;\n"));
        let overview = Overview::new(
            Whose::App("org.a.App".to_string()),
            false,
            usual.clone(),
            Some("[Context]\nfilesystems=!home;/srv;\n".to_string())
        );
        assert_eq!(overview.get(Kind::Files, "home"), (Some(&Hold::No), true));
        assert_eq!(
            overview.get(Kind::Shared, "network"),
            (Some(&Hold::No), false)
        );
        assert_eq!(overview.names(Kind::Files), ["/srv", "home", "xdg-music"]);
        usual.put(Rights::read("[Context]\nfilesystems=!host:reset;/a;\n"));
        let left: Vec<_> = usual.of_kind(Kind::Files).collect();
        assert_eq!(left, [("/a", &yes("rw")), ("host", &Hold::No)]);
    }

    #[test]
    fn what_reaches_far_is_told_before() {
        let grave = |kind, name: &str, how: &str| {
            means(kind, name, &yes(how)).map(|allowed| allowed.grave)
        };
        assert_eq!(grave(Kind::Files, "host", "rw"), Some(true));
        assert_eq!(grave(Kind::Files, "~/Games", "ro"), Some(false));
        assert_eq!(grave(Kind::Device, "all", ""), Some(true));
        let flatpak = "org.freedesktop.Flatpak";
        assert_eq!(grave(Kind::Session, flatpak, "talk"), Some(true));
        assert_eq!(grave(Kind::Shared, "ipc", ""), None);
        assert_eq!(grave(Kind::Variable, "A", "b"), None);
        assert_eq!(means(Kind::Files, "host", &Hold::No), None);
    }

    #[test]
    fn a_name_that_was_typed_is_checked() {
        for (kind, typed, name) in [
            (Kind::Files, " ~/Games/ ", Some("~/Games")),
            (Kind::Files, "/mnt/a b", Some("/mnt/a b")),
            (Kind::Files, "Games", None),
            (Kind::Files, "~/../x", None),
            (Kind::Files, "/", None),
            (Kind::Files, "/a\\b", None),
            (Kind::Files, "/a:ro", None),
            (Kind::Kept, "~/.game", Some(".game")),
            (Kind::Kept, "/etc", None),
            (Kind::Session, "org.a.*", Some("org.a.*")),
            (Kind::Session, "org", None),
            (Kind::System, "org.a=b", None),
            (Kind::Variable, "GTK_THEME", Some("GTK_THEME")),
            (Kind::Variable, "A=B", None),
            (Kind::Variable, "", None)
        ] {
            assert_eq!(name_of(kind, typed).ok().as_deref(), name, "{typed}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_users_file_is_changed_and_goes_when_empty() {
        let fake = crate::testing::fake::Fake::new();
        let flatpak = fake.flatpak();
        let id = "org.example.Local".to_string();
        let all = Overview::new(Whose::App(id), false, Rights::default(), None);
        let network = |hold| {
            Drafts::from([((Kind::Shared, "network".to_string()), hold)])
        };
        let path = flatpak.rights_file(&all).expect("a path");
        let not = all.with(&network(Some(Hold::No)));
        flatpak.save_rights(&all, &not).expect("it is changed");
        let read = || fs::read_to_string(&path).expect("a file");
        assert_eq!(read(), "[Context]\nshared=!network;\n");
        // It is not as it was looked at any more.
        let error = flatpak.save_rights(&all, &not).expect_err("it is not");
        assert!(error.to_string().contains("in the meantime"), "{error}");

        // A link stays one, also when there is nothing to say any more.
        let dotfile = path.with_file_name("mine");
        fs::rename(&path, &dotfile).expect("another place");
        std::os::unix::fs::symlink(&dotfile, &path).expect("a link");
        let none = not.with(&network(None));
        assert_eq!(none.text(), None);
        flatpak.save_rights(&not, &none).expect("it is changed");
        assert_eq!(fs::read_to_string(&dotfile).expect("a file"), "");
        fs::remove_file(&path).expect("no link");

        flatpak.save_rights(&all, &not).expect("it is changed");
        flatpak.save_rights(&not, &none).expect("it is changed");
        assert!(!path.exists());

        // Nothing is done to a file that Flatpak cannot read, one that is
        // elsewhere, or as root where Flatpak is not usually.
        fs::write(&path, "shared\n").expect("a file");
        let broken = Overview::new(
            all.whose.clone(),
            false,
            Rights::default(),
            Some("shared\n".to_string())
        );
        let more = broken.with(&network(Some(Hold::No)));
        assert!(flatpak.save_rights(&broken, &more).is_err());
        assert_eq!(read(), "shared\n");
        let mut outside = all.clone();
        outside.whose = Whose::App("../../x".to_string());
        assert!(flatpak.save_rights(&outside, &not).is_err());
        let mut everyones = all.clone();
        everyones.everyone = true;
        assert!(!flatpak.can_change_everyones());
        let error = flatpak.save_rights(&everyones, &not);
        let error = error.expect_err("it is not").to_string();
        assert!(error.contains(EVERYONES), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn everyones_file_is_replaced_as_it_was_looked_at() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("a directory");
        // It is made when it is needed.
        let dir = temp.path().join("two words/overrides");
        let path = dir.join("org.a.App");
        let run = |before: Option<&str>, after: Option<&str>, input: &str| {
            let dir = dir.to_str().expect("a name");
            run_command(
                &replacing(dir, "org.a.App", before, after),
                Some(input),
                Way::Printing,
                &Stopper::default(),
                &|_| {}
            )
        };
        let replace = |before, after: Option<&str>| {
            run(before, after, after.unwrap_or_default())
        };
        let read = || fs::read_to_string(&path).expect("a file");
        let mode = || {
            let about = fs::metadata(&path).expect("a file");
            about.permissions().mode() & 0o777
        };
        let (one, two) = ("[Context]\nshared=ipc;\n", "# $(id) `id`\n");
        replace(None, Some(one)).expect("it is new");
        assert_eq!((read().as_str(), mode()), (one, 0o644));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))
            .expect("a mode");
        replace(Some(one), Some(two)).expect("it is replaced");
        assert_eq!((read().as_str(), mode()), (two, 0o640));

        // Neither over another one, nor with half of it.
        let error = replace(Some(one), Some(one)).expect_err("another");
        assert!(error.to_string().contains("in the meantime"), "{error}");
        let error = replace(None, Some(one)).expect_err("another");
        assert!(error.to_string().contains("in the meantime"), "{error}");
        let error = run(Some(two), Some(one), "[Cont").expect_err("half");
        assert!(error.to_string().contains("in full"), "{error}");
        assert_eq!(read(), two);

        let file = temp.path().join("file");
        fs::rename(&path, &file).expect("another place");
        std::os::unix::fs::symlink(&file, &path).expect("a link");
        replace(Some(two), Some(one)).expect("it is replaced");
        assert_eq!(fs::read_to_string(&file).expect("a file"), one);
        replace(Some(one), None).expect("it is emptied");
        assert_eq!(fs::read_to_string(&file).expect("a file"), "");
        fs::remove_file(&path).expect("no link");
        replace(None, Some(one)).expect("it is new");
        replace(Some(one), None).expect("it goes");
        // Nothing is left of any.
        assert_eq!(fs::read_dir(&dir).expect("a directory").count(), 0);
    }
}
