//! Changing `system.lua` and `home.lua` from a program, as a person would:
//! only the lines a change is about are touched, so comments, order and
//! everything written by hand stay as they are.
//!
//! The files are Lua programs, so a value may come from a variable, a loop
//! or another file. Only what is written out as a table can be changed;
//! each edit is checked by evaluating the file before and after, and is
//! refused when it did not change exactly what was asked for.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A change to one of the files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// Give a setting a value.
    Set {
        /// The setting: the block, then the keys inside it
        /// (`["users", "alex", "shell"]`). A filesystem is named by its
        /// mount point.
        path: Vec<String>,
        /// Its value; `null` removes the setting.
        value: Value
    },
    /// Remove a setting.
    Unset {
        /// The setting, as for [`Change::Set`].
        path: Vec<String>
    },
    /// Add a package to `packages({...})`, unless it is listed.
    AddPackage {
        /// The package, as `zoi install` takes it.
        package: String
    },
    /// Remove a package from `packages({...})`.
    RemovePackage {
        /// The package; its version, registry and repository may be left
        /// out.
        package: String
    }
}

/// Which of the two files is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    /// `/etc/zoi/system.lua`.
    System,
    /// `~/.config/zoi/home.lua`.
    Home
}

impl File {
    /// Its name, for messages.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system.lua",
            Self::Home => "home.lua"
        }
    }

    /// The blocks it can have.
    fn blocks(self) -> &'static [&'static str] {
        match self {
            Self::System => &[
                "system",
                "bootloader",
                "security",
                "secure_boot",
                "tailscale",
                "machine",
                "packages",
                "users",
                "groups",
                "services",
                "filesystems"
            ],
            Self::Home => {
                &["packages", "dotfiles", "env", "services", "desktop"]
            }
        }
    }

    /// What `source` evaluates to, without its text.
    fn evaluate(self, source: &str) -> Result<Value> {
        let mut value = match self {
            Self::System => {
                serde_json::to_value(crate::config::parse_system_lua(source)?)?
            }
            Self::Home => {
                serde_json::to_value(crate::home::parse_home_lua(source)?)?
            }
        };
        if let Some(fields) = value.as_object_mut() {
            fields.remove("source");
        }
        Ok(value)
    }
}

/// `source` with `changes` made to it, in order.
///
/// # Errors
///
/// Returns an error if `source` is not a valid `file`, or if a change
/// cannot be made: the setting does not exist, has another type, or is not
/// written out as a table.
pub fn edit(file: File, source: &str, changes: &[Change]) -> Result<String> {
    let mut text = source.to_string();
    for change in changes {
        text = edit_one(file, &text, change)?;
    }
    Ok(text)
}

/// `source` with one change made to it, checked.
fn edit_one(file: File, source: &str, change: &Change) -> Result<String> {
    let before = file.evaluate(source)?;
    let by_hand = |what: &str| {
        anyhow!(
            "{what} is not written out in {} (it comes from a variable, a \
             function or another file): change it there by hand",
            file.name()
        )
    };
    match change {
        Change::AddPackage { package } => {
            let package = package.trim();
            if package.is_empty() {
                bail!("no package was given");
            }
            if packages(&before).any(|p| same_package(p, package)) {
                return Ok(source.to_string());
            }
            let text = add_package(source, package)?;
            let after = file.evaluate(&text)?;
            let mut expected: Vec<&str> = packages(&before).collect();
            expected.push(package);
            let mut found: Vec<&str> = packages(&after).collect();
            expected.sort_unstable();
            found.sort_unstable();
            if expected != found || !same_but(&before, &after, &["packages"]) {
                return Err(by_hand("The list of packages"));
            }
            Ok(text)
        }
        Change::RemovePackage { package } => {
            if !packages(&before).any(|p| same_package(p, package)) {
                return Ok(source.to_string());
            }
            let text = remove_package(source, package)?;
            let after = file.evaluate(&text)?;
            let mut expected: Vec<&str> = packages(&before)
                .filter(|p| !same_package(p, package))
                .collect();
            let mut found: Vec<&str> = packages(&after).collect();
            expected.sort_unstable();
            found.sort_unstable();
            let others =
                same_but(&before, &after, &["packages", "packages_v2"]);
            if expected != found || !others {
                return Err(by_hand(&format!("'{package}'")));
            }
            Ok(text)
        }
        Change::Set { path, value } if !value.is_null() => {
            check_path(file, path)?;
            let name = path.join(".");
            let text = set(source, path, value)
                .ok_or_else(|| by_hand(&format!("'{name}'")))?;
            let after = file
                .evaluate(&text)
                .with_context(|| format!("'{name}' cannot be {value}"))?;
            let found = lookup(&after, path);
            if found.is_none_or(Value::is_null) && !is_empty(value) {
                bail!("{} has no setting '{name}'", file.name());
            }
            if found.map(pruned) != Some(pruned(value)) {
                return Err(by_hand(&format!("'{name}'")));
            }
            if !same_without(&before, &after, path) {
                return Err(by_hand(&format!("'{name}'")));
            }
            Ok(text)
        }
        Change::Set { path, .. } | Change::Unset { path } => {
            check_path(file, path)?;
            if lookup(&before, path).is_none_or(Value::is_null) {
                return Ok(source.to_string());
            }
            let name = path.join(".");
            let text = unset(source, path)
                .ok_or_else(|| by_hand(&format!("'{name}'")))?;
            let after = file.evaluate(&text)?;
            // What is left is the setting's default, if it has one.
            let gone = lookup(&after, path).is_none_or(|v| {
                is_empty(v) || Some(v) != lookup(&before, path)
            });
            if !gone || !same_without(&before, &after, path) {
                return Err(by_hand(&format!("'{name}'")));
            }
            Ok(text)
        }
    }
}

/// Refuses paths that name no setting.
fn check_path(file: File, path: &[String]) -> Result<()> {
    let block = path.first().map_or("", String::as_str);
    if !file.blocks().contains(&block) {
        bail!(
            "{} has no '{block}': it has {}",
            file.name(),
            file.blocks().join(", ")
        );
    }
    if block == "packages" {
        bail!("packages are added and removed, not set");
    }
    if path.len() < 2 || path.iter().any(String::is_empty) {
        bail!("name the setting inside '{block}', as in '{block}.name'");
    }
    Ok(())
}

// MARK: comparing

/// The packages of an evaluated file.
fn packages(config: &Value) -> impl Iterator<Item = &str> {
    config
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Whether two packages are the same but for their version, and for a
/// registry or repository only one of them names.
#[must_use]
pub fn same_package(a: &str, b: &str) -> bool {
    /// The registry, repository, name and sub-package of `text`.
    fn parts(text: &str) -> (Option<&str>, Option<&str>, &str, Option<&str>) {
        let text = text.trim();
        let text = text.strip_prefix("zoi:").unwrap_or(text);
        let (registry, rest) = match text.strip_prefix('#') {
            Some(rest) => match rest.split_once('@') {
                Some((registry, rest)) => (Some(registry), rest),
                None => (None, rest)
            },
            None => (None, text.strip_prefix('@').unwrap_or(text))
        };
        let (repo, rest) = match rest.rsplit_once('/') {
            Some((repo, rest)) => (Some(repo), rest),
            None => (None, rest)
        };
        let rest = rest.split('@').next().unwrap_or(rest);
        let (name, sub) = match rest.split_once(':') {
            Some((name, sub)) => (name, Some(sub)),
            None => (rest, None)
        };
        (registry, repo, name, sub)
    }
    let agree = |a: Option<&str>, b: Option<&str>| match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true
    };
    let (a, b) = (parts(a), parts(b));
    a.2 == b.2 && a.3 == b.3 && agree(a.0, b.0) && agree(a.1, b.1)
}

/// Whether `value` says nothing.
fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false
    }
}

/// `value` without what says nothing: a block that was not there and one
/// with nothing set are the same.
fn pruned(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let kept: Map<String, Value> = fields
                .iter()
                .map(|(key, value)| (key.clone(), pruned(value)))
                .filter(|(_, value)| !is_empty(value))
                .collect();
            Value::Object(kept)
        }
        Value::Array(items) => Value::Array(items.iter().map(pruned).collect()),
        other => other.clone()
    }
}

/// Whether two files evaluate to the same, whatever is in `blocks`.
fn same_but(before: &Value, after: &Value, blocks: &[&str]) -> bool {
    let without = |value: &Value| {
        let mut value = value.clone();
        if let Some(fields) = value.as_object_mut() {
            for block in blocks {
                fields.remove(*block);
            }
        }
        pruned(&value)
    };
    without(before) == without(after)
}

/// Whether two files evaluate to the same, whatever the setting at `path`.
fn same_without(before: &Value, after: &Value, path: &[String]) -> bool {
    let without = |value: &Value| {
        let mut value = value.clone();
        remove_at(&mut value, path);
        pruned(&value)
    };
    without(before) == without(after)
}

/// The place of a filesystem in a list of them, by its mount point.
fn mounted_at(items: &[Value], mount: &str) -> Option<usize> {
    items
        .iter()
        .position(|i| i.get("mount").and_then(Value::as_str) == Some(mount))
}

/// The value at `path`.
fn lookup<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| match value {
        Value::Array(items) => items.get(mounted_at(items, key)?),
        other => other.get(key)
    })
}

/// Removes the value at `path`.
fn remove_at(value: &mut Value, path: &[String]) {
    let Some((key, rest)) = path.split_first() else {
        return;
    };
    match value {
        Value::Array(items) => {
            let Some(index) = mounted_at(items, key) else {
                return;
            };
            if rest.is_empty() {
                items.remove(index);
            } else if let Some(item) = items.get_mut(index) {
                remove_at(item, rest);
            }
        }
        Value::Object(fields) if rest.is_empty() => {
            fields.remove(key);
        }
        Value::Object(fields) => {
            if let Some(inner) = fields.get_mut(key) {
                remove_at(inner, rest);
            }
        }
        _ => {}
    }
}

// MARK: reading Lua

/// What a piece of Lua is.
#[derive(Debug, Clone, PartialEq)]
enum Token {
    /// A name or a keyword.
    Name(String),
    /// A string's value.
    Text(String),
    /// A single symbol that matters here: brackets, `=`, `,`, `;`.
    Symbol(char),
    /// Anything else: numbers and operators.
    Other
}

/// A [`Token`] and where it is.
#[derive(Debug, Clone, PartialEq)]
struct Piece {
    /// What it is.
    token: Token,
    /// Its first byte.
    start: usize,
    /// The byte after it.
    end: usize
}

/// The end of a `[[...]]` or `[=[...]=]` at `start`, and its text's bounds.
fn long_bracket(source: &str, start: usize) -> Option<(usize, usize, usize)> {
    let rest = source.get(start..)?.strip_prefix('[')?;
    let level = rest.len() - rest.trim_start_matches('=').len();
    rest.get(level..)?.strip_prefix('[')?;
    let from = start + level + 2;
    let close = format!("]{}]", "=".repeat(level));
    let to = from + source.get(from..)?.find(&close)?;
    Some((from, to, to + close.len()))
}

/// A quoted string at `start`: its value, and the byte after it.
fn quoted(source: &str, start: usize) -> Option<(String, usize)> {
    let mut chars = source.get(start..)?.char_indices().peekable();
    let (_, quote) = chars.next()?;
    let mut text = String::new();
    while let Some((at, c)) = chars.next() {
        if c == quote {
            return Some((text, start + at + 1));
        }
        if c != '\\' {
            text.push(c);
            continue;
        }
        let (_, escaped) = chars.next()?;
        match escaped {
            'n' | '\n' => text.push('\n'),
            't' => text.push('\t'),
            'r' => text.push('\r'),
            'a' => text.push('\u{7}'),
            'b' => text.push('\u{8}'),
            'f' => text.push('\u{c}'),
            'v' => text.push('\u{b}'),
            '0'..='9' => {
                let mut code = escaped.to_digit(10)?;
                for _ in 0..2 {
                    let digit = chars.peek().and_then(|(_, c)| c.to_digit(10));
                    let Some(digit) = digit else {
                        break;
                    };
                    code = code * 10 + digit;
                    chars.next();
                }
                text.push(char::from_u32(code)?);
            }
            // `\x41`, `\u{41}` and `\z` are not worth reading: the string
            // just does not match what is looked for.
            other => text.push(other)
        }
    }
    None
}

/// Splits `source` into pieces, leaving out spaces and comments.
fn pieces(source: &str) -> Option<Vec<Piece>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(c) = source.get(at..)?.chars().next() {
        let start = at;
        let rest = source.get(at..)?;
        if c.is_whitespace() {
            at += c.len_utf8();
            continue;
        }
        if rest.starts_with("--") {
            at = match long_bracket(source, at + 2) {
                Some((_, _, end)) => end,
                None => rest.find('\n').map_or(source.len(), |n| at + n)
            };
            continue;
        }
        let token = if c == '"' || c == '\'' {
            let (text, end) = quoted(source, at)?;
            at = end;
            Token::Text(text)
        } else if let Some((from, to, end)) = long_bracket(source, at) {
            at = end;
            let text = source.get(from..to)?;
            Token::Text(text.strip_prefix('\n').unwrap_or(text).to_string())
        } else if c.is_ascii_alphanumeric() || c == '_' {
            let end = rest
                .find(|c: char| {
                    // `1.5` is one piece, `a.b` is three.
                    !(c.is_ascii_alphanumeric()
                        || c == '_'
                        || (c == '.'
                            && rest.starts_with(|c: char| c.is_ascii_digit())))
                })
                .unwrap_or(rest.len());
            at += end;
            if c.is_ascii_digit() {
                Token::Other
            } else {
                Token::Name(rest.get(..end)?.to_string())
            }
        } else if ["==", "~=", "<=", ">=", ".."]
            .iter()
            .any(|op| rest.starts_with(op))
        {
            at += 2;
            Token::Other
        } else {
            at += c.len_utf8();
            if "(){}[]=,;.:".contains(c) {
                Token::Symbol(c)
            } else {
                Token::Other
            }
        };
        found.push(Piece {
            token,
            start,
            end: at
        });
    }
    Some(found)
}

/// A table written out in the file.
#[derive(Debug, Clone, PartialEq)]
struct Table {
    /// Where its `{` is.
    open: usize,
    /// Where its `}` is.
    close: usize,
    /// What is in it.
    fields: Vec<Field>
}

/// One field of a [`Table`].
#[derive(Debug, Clone, PartialEq)]
struct Field {
    /// Its key, when it has one that is written out.
    key: Option<String>,
    /// Whether it has a key at all.
    keyed: bool,
    /// Its first byte.
    start: usize,
    /// Where its value starts.
    value: usize,
    /// The byte after its value.
    end: usize,
    /// The byte after the `,` or `;` that follows, if one does.
    separator: Option<usize>,
    /// The value, when it is a string.
    text: Option<String>,
    /// The value, when it is a table.
    table: Option<Table>
}

impl Table {
    /// The field `key`; the last one, which is the one Lua keeps.
    fn field(&self, key: &str) -> Option<&Field> {
        self.fields
            .iter()
            .rev()
            .find(|f| f.key.as_deref() == Some(key))
    }

    /// The field of a list that is a filesystem mounted at `mount`.
    fn mounted_at(&self, mount: &str) -> Option<&Field> {
        self.fields.iter().find(|f| {
            f.table
                .as_ref()
                .and_then(|t| t.field("mount"))
                .and_then(|f| f.text.as_deref())
                == Some(mount)
        })
    }
}

/// How much deeper in blocks (`do ... end`) a piece brings what follows.
fn nesting(token: &Token) -> i32 {
    match token {
        Token::Name(name) => match name.as_str() {
            "function" | "if" | "do" | "repeat" => 1,
            "end" | "until" => -1,
            _ => 0
        },
        Token::Symbol('(' | '{' | '[') => 1,
        Token::Symbol(')' | '}' | ']') => -1,
        _ => 0
    }
}

/// Reads the table whose `{` is `pieces[open]`, and says which piece its
/// `}` is.
fn table(pieces: &[Piece], open: usize) -> Option<(Table, usize)> {
    let mut fields = Vec::new();
    let mut at = open + 1;
    loop {
        let first = pieces.get(at)?;
        if first.token == Token::Symbol('}') {
            let table = Table {
                open: pieces.get(open)?.start,
                close: first.start,
                fields
            };
            return Some((table, at));
        }
        // `name = value`, `["name"] = value`, or a value.
        let is = |offset: usize, symbol: char| {
            pieces
                .get(at + offset)
                .is_some_and(|p| p.token == Token::Symbol(symbol))
        };
        let (key, keyed, value) = match (&first.token, pieces.get(at + 1)) {
            (Token::Name(name), Some(_)) if is(1, '=') => {
                (Some(name.clone()), true, at + 2)
            }
            (Token::Symbol('['), Some(next)) => {
                if let Token::Text(text) = &next.token
                    && is(2, ']')
                    && is(3, '=')
                {
                    (Some(text.clone()), true, at + 4)
                } else {
                    (None, true, at)
                }
            }
            _ => (None, false, at)
        };
        // The value reaches to the next separator that is not inside it.
        let mut end = value;
        let mut depth = 0;
        loop {
            let piece = pieces.get(end)?;
            if depth == 0
                && matches!(piece.token, Token::Symbol(',' | ';' | '}'))
            {
                break;
            }
            depth += nesting(&piece.token);
            end += 1;
        }
        let last = pieces.get(end.checked_sub(1)?)?;
        let from = pieces.get(value)?;
        let text = match &from.token {
            Token::Text(text) if end == value + 1 => Some(text.clone()),
            _ => None
        };
        let inner = (from.token == Token::Symbol('{'))
            .then(|| table(pieces, value))
            .flatten()
            .filter(|(_, close)| close + 1 == end)
            .map(|(table, _)| table);
        let after = pieces.get(end)?;
        let separator =
            (after.token != Token::Symbol('}')).then_some(after.end);
        fields.push(Field {
            key,
            keyed,
            start: first.start,
            value: from.start,
            end: last.end,
            separator,
            text,
            table: inner
        });
        at = if separator.is_some() { end + 1 } else { end };
    }
}

/// The tables given to `block` at the top of the file, in order.
fn calls(source: &str, block: &str) -> Vec<Table> {
    let Some(pieces) = pieces(source) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut depth = 0;
    let mut at = 0;
    while let Some(piece) = pieces.get(at) {
        let named = piece.token == Token::Name(block.to_string());
        let member = at
            .checked_sub(1)
            .and_then(|before| pieces.get(before))
            .is_some_and(|p| {
                matches!(&p.token, Token::Symbol('.' | ':'))
                    || matches!(&p.token, Token::Name(n) if n == "function")
            });
        if depth == 0 && named && !member {
            let open = match pieces.get(at + 1).map(|p| &p.token) {
                Some(Token::Symbol('(')) => at + 2,
                _ => at + 1
            };
            if pieces.get(open).is_some_and(|p| p.token == Token::Symbol('{'))
                && let Some((table, close)) = table(&pieces, open)
                // `packages(merge({...}, more))` is not a table alone.
                && (open == at + 1
                    || pieces
                        .get(close + 1)
                        .is_some_and(|p| p.token == Token::Symbol(')')))
            {
                found.push(table);
                at = if open == at + 1 { close + 1 } else { close + 2 };
                continue;
            }
        }
        depth += nesting(&piece.token);
        at += 1;
    }
    found
}

// MARK: writing Lua

/// A Lua string literal holding `text`.
#[must_use]
pub fn lua_string(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Three digits: a digit may follow.
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\{:03}", u32::from(c));
            }
            c => out.push(c)
        }
    }
    out.push('"');
    out
}

/// `key` as it is written before `=`.
fn lua_key(key: &str) -> String {
    /// Lua's own words, which cannot be written bare.
    const WORDS: [&str; 22] = [
        "and", "break", "do", "else", "elseif", "end", "false", "for",
        "function", "goto", "if", "in", "local", "nil", "not", "or", "repeat",
        "return", "then", "true", "until", "while"
    ];
    let bare = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !WORDS.contains(&key);
    if bare {
        key.to_string()
    } else {
        format!("[{}]", lua_string(key))
    }
}

/// The longest table written on one line.
const ONE_LINE: usize = 72;

/// `value` as Lua, its lines after the first indented by `indent`.
fn lua_value(value: &Value, indent: &str, unit: &str) -> String {
    let deeper = format!("{indent}{unit}");
    let items: Vec<String> = match value {
        Value::Null => return "nil".to_string(),
        Value::Bool(b) => return b.to_string(),
        Value::Number(n) => return n.to_string(),
        Value::String(s) => return lua_string(s),
        Value::Array(items) => {
            items.iter().map(|i| lua_value(i, &deeper, unit)).collect()
        }
        Value::Object(fields) => fields
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| {
                format!(
                    "{} = {}",
                    lua_key(key),
                    lua_value(value, &deeper, unit)
                )
            })
            .collect()
    };
    if items.is_empty() {
        return "{}".to_string();
    }
    let line = items.join(", ");
    if line.len() <= ONE_LINE && !line.contains('\n') {
        return format!("{{ {line} }}");
    }
    let lines: Vec<_> = items
        .iter()
        .map(|item| format!("{deeper}{item},"))
        .collect();
    format!("{{\n{}\n{indent}}}", lines.join("\n"))
}

/// What one step of indentation is in `source`.
fn indent_unit(source: &str) -> &str {
    source
        .lines()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| {
            let indent = line
                .get(..line.len() - line.trim_start().len())
                .filter(|i| !i.is_empty())?;
            Some(if indent.starts_with('\t') {
                "\t"
            } else {
                indent
            })
        })
        .unwrap_or("    ")
}

/// The spaces the line of byte `at` starts with, if nothing else is before
/// `at` on it.
fn line_indent(source: &str, at: usize) -> Option<&str> {
    let before = source.get(..at)?;
    let line = before.rfind('\n').map_or(0, |n| n + 1);
    before.get(line..).filter(|s| s.trim().is_empty())
}

/// The end of the line of byte `at` (before its newline), if only spaces
/// and a comment follow `at` on it.
fn line_end(source: &str, at: usize) -> Option<usize> {
    let rest = source.get(at..)?;
    let end = rest.find('\n').unwrap_or(rest.len());
    let rest = rest.get(..end)?.trim();
    (rest.is_empty() || (rest.starts_with("--") && !rest.starts_with("--[")))
        .then_some(at + end)
}

/// `source` with `text` in the place of `from..to`.
fn splice(source: &str, from: usize, to: usize, text: &str) -> Option<String> {
    let mut out = source.get(..from)?.to_string();
    out.push_str(text);
    out.push_str(source.get(to..)?);
    Some(out)
}

/// Adds the field `render` writes (given its indentation) at the end of
/// `table`. A table on one line stays on one line, unless it is one of the
/// file's blocks (`top`).
fn insert(
    source: &str,
    table: &Table,
    top: bool,
    render: impl Fn(&str) -> String
) -> Option<String> {
    let unit = indent_unit(source);
    let Some(last) = table.fields.last() else {
        let inside = source.get(table.open + 1..table.close)?;
        let outer = line_start_indent(source, table.open);
        let inner = format!("{outer}{unit}");
        if inside.trim().is_empty() {
            let text = if top {
                format!("\n{inner}{},\n{outer}", render(&inner))
            } else {
                format!(" {} ", render(&outer))
            };
            return splice(source, table.open + 1, table.close, &text);
        }
        // Only comments, which stay above.
        return if let Some(indent) = line_indent(source, table.close) {
            let at = table.close - indent.len();
            let text = format!("{inner}{},\n", render(&inner));
            splice(source, at, at, &text)
        } else {
            let text = format!(" {} ", render(&outer));
            splice(source, table.close, table.close, &text)
        };
    };
    let Some(indent) = line_indent(source, last.start) else {
        let outer = line_start_indent(source, table.open);
        let text = format!(", {}", render(&outer));
        return splice(source, last.end, last.end, &text);
    };
    let field = render(indent);
    let after = last.separator.unwrap_or(last.end);
    let Some(end) = line_end(source, after) else {
        // `"a" }`: the brace is on the last field's line.
        return splice(
            source,
            last.end,
            last.end,
            &format!(",\n{indent}{field}")
        );
    };
    let text = splice(source, end, end, &format!("\n{indent}{field},"))?;
    if last.separator.is_some() {
        Some(text)
    } else {
        splice(&text, last.end, last.end, ",")
    }
}

/// The spaces the line of byte `at` starts with, whatever follows them.
fn line_start_indent(source: &str, at: usize) -> String {
    let before = source.get(..at).unwrap_or_default();
    let line = before.rfind('\n').map_or(0, |n| n + 1);
    source
        .get(line..)
        .unwrap_or_default()
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// Removes the field at `index` of `table`: its whole lines when nothing
/// else is on them.
fn remove(source: &str, table: &Table, index: usize) -> Option<String> {
    let field = table.fields.get(index)?;
    let after = field.separator.unwrap_or(field.end);
    if let Some(indent) = line_indent(source, field.start)
        && let Some(end) = line_end(source, after)
    {
        let end = (end + 1).min(source.len());
        return splice(source, field.start - indent.len(), end, "");
    }
    // On a line with others: the comma after it goes, or for the last one
    // the comma before it.
    if field.separator.is_some() {
        let rest = source.get(after..)?;
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        return splice(source, field.start, after + spaces, "");
    }
    let Some(previous) = index.checked_sub(1).and_then(|i| table.fields.get(i))
    else {
        return splice(source, field.start, field.end, "");
    };
    let between = source.get(previous.end..field.start)?;
    if between
        .chars()
        .all(|c| c.is_whitespace() || c == ',' || c == ';')
    {
        return splice(source, previous.end, field.end, "");
    }
    // A comment is in between, which may be about the previous field. It
    // stays with the comma, which Lua allows after the last field.
    let start = previous.end + between.trim_end().len();
    let last_line = between.trim_end().rsplit('\n').next().unwrap_or_default();
    let ends_line = line_end(source, field.end).is_some();
    let gap = if last_line.contains("--") && !ends_line {
        "\n"
    } else {
        ""
    };
    splice(source, start, field.end, gap)
}

/// Adds a block to the end of the file.
fn append_block(source: &str, block: &str, field: &str) -> String {
    let unit = indent_unit(source);
    let above = source.trim_end();
    let gap = if above.is_empty() { "" } else { "\n\n" };
    format!("{above}{gap}{block}({{\n{unit}{field},\n}})\n")
}

/// Adds `package` to the last `packages({...})`.
fn add_package(source: &str, package: &str) -> Result<String> {
    let field = lua_string(package);
    match calls(source, "packages").last() {
        Some(table) => insert(source, table, true, |_| field.clone())
            .ok_or_else(|| anyhow!("the list of packages cannot be read")),
        None => Ok(append_block(source, "packages", &field))
    }
}

/// Removes every entry of `package`.
fn remove_package(source: &str, package: &str) -> Result<String> {
    let mut text = source.to_string();
    // One at a time: every removal moves what is after it.
    loop {
        let found = calls(&text, "packages").into_iter().find_map(|table| {
            let index = table.fields.iter().position(|f| {
                let name = if f.keyed { &f.key } else { &f.text };
                name.as_deref().is_some_and(|n| same_package(n, package))
            })?;
            Some((table, index))
        });
        let Some((table, index)) = found else {
            return Ok(text);
        };
        text = remove(&text, &table, index)
            .ok_or_else(|| anyhow!("the list of packages cannot be read"))?;
    }
}

/// The field of `table` that `key` names in `block`.
fn find_field<'a>(
    block: &str,
    table: &'a Table,
    key: &str,
    top: bool
) -> Option<&'a Field> {
    if top && block == "filesystems" {
        table.mounted_at(key)
    } else {
        table.field(key)
    }
}

/// The table of `block` that `key` is in, else its last one: Lua keeps the
/// last call of a block that is one table, and adds up the others.
fn block_table(source: &str, block: &str, key: &str) -> Option<Table> {
    let tables = calls(source, block);
    let adds_up = !matches!(
        block,
        "system"
            | "bootloader"
            | "security"
            | "secure_boot"
            | "tailscale"
            | "machine"
    );
    tables
        .iter()
        .rev()
        .find(|t| adds_up && find_field(block, t, key, true).is_some())
        .or_else(|| tables.last())
        .cloned()
}

/// `value` inside a table for each key of `path`.
fn wrapped(path: &[String], value: &Value) -> Value {
    path.iter().rev().fold(value.clone(), |value, key| {
        Value::Object(Map::from_iter([(key.clone(), value)]))
    })
}

/// Sets the setting at `path`, or `None` when it is not written out.
fn set(source: &str, path: &[String], value: &Value) -> Option<String> {
    let (block, keys) = path.split_first()?;
    let (first, _) = keys.split_first()?;
    let unit = indent_unit(source);
    // A list has no keys: a filesystem is added whole.
    let listed = block == "filesystems";
    let Some(mut table) = block_table(source, block, first) else {
        let field = if listed {
            if keys.len() > 1 {
                return None;
            }
            lua_value(value, unit, unit)
        } else {
            let inner = wrapped(keys.get(1..)?, value);
            format!("{} = {}", lua_key(first), lua_value(&inner, unit, unit))
        };
        return Some(append_block(source, block, &field));
    };
    for (depth, key) in keys.iter().enumerate() {
        let top = depth == 0;
        let rest = keys.get(depth + 1..)?;
        let Some(field) = find_field(block, &table, key, top) else {
            if top && listed {
                if !rest.is_empty() {
                    return None;
                }
                return insert(source, &table, top, |indent| {
                    lua_value(value, indent, unit)
                });
            }
            let inner = wrapped(rest, value);
            return insert(source, &table, top, |indent| {
                format!(
                    "{} = {}",
                    lua_key(key),
                    lua_value(&inner, indent, unit)
                )
            });
        };
        if rest.is_empty() {
            let indent = line_start_indent(source, field.start);
            let text = lua_value(value, &indent, unit);
            return splice(source, field.value, field.end, &text);
        }
        table = field.table.clone()?;
    }
    None
}

/// Removes the setting at `path`, or `None` when it is not written out.
fn unset(source: &str, path: &[String]) -> Option<String> {
    let (block, keys) = path.split_first()?;
    let mut table = block_table(source, block, keys.first()?)?;
    for (depth, key) in keys.iter().enumerate() {
        let field = find_field(block, &table, key, depth == 0)?;
        if depth + 1 == keys.len() {
            let index = table.fields.iter().position(|f| f == field)?;
            return remove(source, &table, index);
        }
        table = field.table.clone()?;
    }
    None
}

// MARK: the files

/// Writes `text` to `path`, whole or not at all, with the permissions the
/// file has (`mode` for a new one). A link stays a link: what it leads to
/// is written.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write(path: &Path, text: &str, mode: u32) -> Result<()> {
    zoi_core::atomic::write(path, text, mode)
}

/// The keys of a setting written as `users.alex.shell`, with quotes around
/// a key that has a dot in it (`services."sshd.service".enable`).
///
/// # Errors
///
/// Returns an error if a quote is not closed.
pub fn parse_path(text: &str) -> Result<Vec<String>> {
    let mut path = vec![String::new()];
    let mut quote = None;
    for c in text.trim().chars() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => path.push(String::new()),
            _ => {
                if let Some(key) = path.last_mut() {
                    key.push(c);
                }
            }
        }
    }
    if quote.is_some() {
        bail!("a quote is not closed in '{text}'");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A `system.lua` as people write them.
    const SYSTEM: &str = r#"-- My machine.
local editor = "neovim"

system({
	hostname = "nova", -- the old one was "zeus"
	locale = "en_US.UTF-8",
	kernel_params = "quiet",
})

packages({
	-- What it needs to boot
	"@core/linux",
	"@core/grub", -- and its menu
	["@main/krita"] = { version = "^5" },
	editor,
})

users({
	alex = {
		groups = { "wheel" },
		shell = "/usr/bin/zsh",
	},
})

services({ ["sshd.service"] = { enable = true } })

filesystems({
	{ device = "UUID=1", mount = "/", type = "btrfs", options = "noatime" },
	{ device = "UUID=2", mount = "/home", type = "ext4" }
})
"#;

    /// `path` as owned keys.
    fn path(keys: &[&str]) -> Vec<String> {
        keys.iter().map(ToString::to_string).collect()
    }

    /// [`SYSTEM`] after one change.
    fn changed(change: Change) -> String {
        edit(File::System, SYSTEM, &[change]).expect("the change")
    }

    /// The lines only in `after`, and only in `before`.
    fn difference(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
        let only = |a: &str, b: &str| {
            a.lines()
                .filter(|l| !b.lines().any(|m| m == *l))
                .map(ToString::to_string)
                .collect()
        };
        (only(after, before), only(before, after))
    }

    #[test]
    fn a_package_is_added_after_the_others() {
        let text = changed(Change::AddPackage {
            package: "@main/okular".into()
        });
        assert_eq!(
            difference(SYSTEM, &text),
            (vec!["\t\"@main/okular\",".to_string()], vec![])
        );
        assert!(
            text.contains("\teditor,\n\t\"@main/okular\",\n})"),
            "{text}"
        );
    }

    #[test]
    fn a_listed_package_is_not_added_twice() {
        for package in ["@core/grub", "grub", "#zoidberg@core/grub", "krita"] {
            let text = changed(Change::AddPackage {
                package: package.into()
            });
            assert_eq!(text, SYSTEM, "{package}");
        }
    }

    #[test]
    fn a_package_is_removed_with_its_line() {
        let text = changed(Change::RemovePackage {
            package: "#zoidberg@core/grub".into()
        });
        assert_eq!(
            difference(SYSTEM, &text),
            (
                vec![],
                vec!["\t\"@core/grub\", -- and its menu".to_string()]
            )
        );
        let text = changed(Change::RemovePackage {
            package: "krita".into()
        });
        assert!(!text.contains("krita"), "{text}");
    }

    #[test]
    fn a_package_from_a_variable_is_left_to_its_writer() {
        let result = edit(
            File::System,
            SYSTEM,
            &[Change::RemovePackage {
                package: "neovim".into()
            }]
        );
        let error = result.expect_err("it is not written out").to_string();
        assert!(error.contains("by hand"), "{error}");
    }

    #[test]
    fn a_setting_is_replaced_and_its_comment_stays() {
        let text = changed(Change::Set {
            path: path(&["system", "hostname"]),
            value: json!("comet \"2\"")
        });
        assert_eq!(
            difference(SYSTEM, &text).0,
            vec![
                "\thostname = \"comet \\\"2\\\"\", -- the old one was \"zeus\""
                    .to_string()
            ]
        );
    }

    #[test]
    fn settings_are_added_where_they_belong() {
        let text = edit(
            File::System,
            SYSTEM,
            &[
                Change::Set {
                    path: path(&["system", "timezone"]),
                    value: json!("Europe/Berlin")
                },
                Change::Set {
                    path: path(&["system", "keyboard", "layout"]),
                    value: json!("de")
                },
                Change::Set {
                    path: path(&["bootloader", "timeout"]),
                    value: json!(3)
                },
                Change::Set {
                    path: path(&["users", "sam", "groups"]),
                    value: json!(["wheel", "video"])
                },
                Change::Set {
                    path: path(&["users", "alex", "full_name"]),
                    value: json!("Alex")
                },
                Change::Set {
                    path: path(&["services", "cups.socket", "enable"]),
                    value: json!(true)
                }
            ]
        )
        .expect("the changes");
        let config = crate::config::parse_system_lua(&text).expect("valid");
        assert_eq!(config.system.timezone.as_deref(), Some("Europe/Berlin"));
        assert_eq!(config.bootloader.and_then(|b| b.timeout), Some(3));
        assert!(config.services.contains_key("cups.socket"));
        assert!(
            text.contains("\tkeyboard = { layout = \"de\" },\n"),
            "{text}"
        );
        assert!(text.contains("\t\tfull_name = \"Alex\",\n\t},\n"), "{text}");
        assert!(
            text.ends_with("\nbootloader({\n\ttimeout = 3,\n})\n"),
            "{text}"
        );
    }

    #[test]
    fn a_setting_is_removed() {
        let text = changed(Change::Unset {
            path: path(&["users", "alex", "shell"])
        });
        assert_eq!(
            difference(SYSTEM, &text),
            (vec![], vec!["\t\tshell = \"/usr/bin/zsh\",".to_string()])
        );
        let text = changed(Change::Unset {
            path: path(&["services", "sshd.service"])
        });
        assert!(text.contains("services({  })"), "{text}");
        // What is not set needs no change.
        let text = changed(Change::Unset {
            path: path(&["system", "keymap"])
        });
        assert_eq!(text, SYSTEM);
    }

    #[test]
    fn a_filesystem_is_named_by_its_mount_point() {
        let text = changed(Change::Set {
            path: path(&["filesystems", "/home", "options"]),
            value: json!("noatime")
        });
        assert!(
            text.contains(
                "mount = \"/home\", type = \"ext4\", options = \"noatime\" }"
            ),
            "{text}"
        );
        let text = changed(Change::Set {
            path: path(&["filesystems", "/data"]),
            value: json!({"device": "UUID=3", "mount": "/data", "type": "xfs"})
        });
        let config = crate::config::parse_system_lua(&text).expect("valid");
        assert_eq!(config.filesystems.len(), 3);
        let text = changed(Change::Unset {
            path: path(&["filesystems", "/home"])
        });
        assert!(!text.contains("/home"), "{text}");
    }

    #[test]
    fn what_does_not_exist_is_refused() {
        for (keys, value) in [
            (vec!["system", "colour"], json!("red")),
            (vec!["system", "hostname"], json!(["a", "b"])),
            (vec!["desktop", "name"], json!("plasma")),
            (vec!["system"], json!("nova")),
            (vec!["packages", "krita"], json!("5"))
        ] {
            let change = Change::Set {
                path: path(&keys),
                value
            };
            assert!(edit(File::System, SYSTEM, &[change]).is_err(), "{keys:?}");
        }
    }

    #[test]
    fn a_new_home_lua_starts_empty() {
        let text = edit(
            File::Home,
            "",
            &[
                Change::AddPackage {
                    package: "@main/btop".into()
                },
                Change::Set {
                    path: path(&["env", "EDITOR"]),
                    value: json!("nvim")
                },
                Change::Set {
                    path: path(&["dotfiles", ".config/nvim"]),
                    value: json!("~/dotfiles/nvim")
                }
            ]
        )
        .expect("the changes");
        assert_eq!(
            text,
            "packages({\n    \"@main/btop\",\n})\n\nenv({\n    EDITOR = \
             \"nvim\",\n})\n\ndotfiles({\n    [\".config/nvim\"] = \
             \"~/dotfiles/nvim\",\n})\n"
        );
    }

    #[test]
    fn unusual_layouts_are_kept() {
        for (source, expected) in [
            ("packages { 'a', 'b' }", "packages { 'a', 'b', \"c\" }"),
            ("packages({'a',})", "packages({'a', \"c\",})"),
            (
                "packages({\n  'a',\n  'b' -- last\n})",
                "packages({\n  'a',\n  'b', -- last\n  \"c\",\n})"
            ),
            (
                "packages({\n  'a',\n  'b' })",
                "packages({\n  'a',\n  'b',\n  \"c\" })"
            ),
            (
                "packages({\n  -- none yet\n})",
                "packages({\n  -- none yet\n  \"c\",\n})"
            ),
            ("packages({})", "packages({\n    \"c\",\n})"),
            (
                "--[[ packages({}) ]]\npackages({[[a]]})",
                "--[[ packages({}) ]]\npackages({[[a]], \"c\"})"
            )
        ] {
            let text = edit(
                File::Home,
                source,
                &[Change::AddPackage {
                    package: "c".into()
                }]
            )
            .expect(source);
            assert_eq!(text, expected);
            let back = edit(
                File::Home,
                &text,
                &[Change::RemovePackage {
                    package: "c".into()
                }]
            )
            .expect(source);
            let config = crate::home::parse_home_lua(&back).expect(source);
            assert!(!config.packages.contains(&"c".to_string()), "{back}");
        }
    }

    #[test]
    fn a_comment_before_the_removed_field_stays() {
        for (source, expected) in [
            (
                "packages({\n  \"a\", -- for the printer\n  \"b\" })",
                "packages({\n  \"a\", -- for the printer\n })"
            ),
            (
                "packages({ \"a\", --[[ keep ]] \"b\"\n})",
                "packages({ \"a\", --[[ keep ]]\n})"
            ),
            ("packages({ \"a\", \"b\" })", "packages({ \"a\" })")
        ] {
            let text = edit(
                File::Home,
                source,
                &[Change::RemovePackage {
                    package: "b".into()
                }]
            )
            .expect(source);
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn code_around_a_block_is_understood() {
        let source = "local function extra()\n  packages({ 'x' })\nend\nif \
                      true then\n  packages({ 'y' })\nend\nextra()\n";
        let text = edit(
            File::Home,
            source,
            &[Change::AddPackage {
                package: "c".into()
            }]
        )
        .expect("the change");
        assert!(text.starts_with(source), "{text}");
        assert!(
            edit(
                File::Home,
                source,
                &[Change::RemovePackage {
                    package: "y".into()
                }]
            )
            .is_err()
        );
    }

    #[test]
    fn versions_do_not_tell_packages_apart() {
        assert!(same_package("#zoidberg@main/krita@5.2", "@main/krita"));
        assert!(same_package("krita", "@main/krita"));
        assert!(!same_package("@core/linux:headers", "@core/linux"));
        assert!(!same_package("@core/krita", "@main/krita"));
        assert!(!same_package("#a@main/krita", "#b@main/krita"));
    }

    #[test]
    fn a_path_can_have_dots_in_a_key() {
        assert_eq!(
            parse_path("services.\"sshd.service\".enable").expect("path"),
            path(&["services", "sshd.service", "enable"])
        );
        assert!(parse_path("services.\"sshd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_keeps_its_permissions_and_its_link() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real.lua");
        let link = dir.path().join("home.lua");
        std::fs::write(&real, "old").expect("write");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640))
            .expect("permissions");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        write(&link, "new", 0o600).expect("write");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&real).expect("read"), "new");
        let mode = std::fs::metadata(&real).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 2);
    }
}
