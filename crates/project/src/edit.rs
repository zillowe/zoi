//! Adding and removing entries of the `packages({...})` call in `zoi.lua`,
//! leaving everything else in the file as the user wrote it.

use std::fs;
use std::ops::Range;
use std::path::Path;

use anyhow::{Result, anyhow};
use zoi_resolver::resolve::{PackageRequest, parse_source_string};

use crate::lua_config::{Token, TokenKind, matching_delimiter, tokenize};

/// One entry of a `packages({...})` table.
struct Entry {
    /// The package it names; `None` for an expression.
    package: Option<String>,
    /// The bytes it takes, with the separator after it.
    span: Range<usize>
}

/// A `packages({...})` call with a literal table.
struct Block {
    /// The bytes between the braces.
    inner: Range<usize>,
    /// Its entries, in order.
    entries: Vec<Entry>
}

/// The value of a string literal in the source, as far as package names
/// need it: only `\\` and escaped quotes are understood.
fn string_value(content: &str, token: &Token) -> String {
    let quoted = content
        .get(token.start..)
        .is_some_and(|rest| rest.starts_with(['"', '\'']));
    if !quoted {
        return token.text.trim().to_string();
    }
    let mut value = String::new();
    let mut chars = token.text.chars();
    while let Some(c) = chars.next() {
        value.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    value.trim().to_string()
}

/// The package an entry made of `tokens` names: `"name"`,
/// `["name"] = ...` or `name = ...`.
fn entry_package(content: &str, tokens: &[Token]) -> Option<String> {
    let name = match tokens {
        [name] if name.kind == TokenKind::String => name,
        [open, name, close, equals, _, ..]
            if open.is_symbol("[")
                && name.kind == TokenKind::String
                && close.is_symbol("]")
                && equals.is_symbol("=") =>
        {
            name
        }
        // `name == ...` is an expression.
        [name, equals, value, ..]
            if name.kind == TokenKind::Identifier
                && equals.is_symbol("=")
                && !value.is_symbol("=") =>
        {
            name
        }
        _ => return None
    };
    Some(string_value(content, name)).filter(|name| !name.is_empty())
}

/// The entries between the braces at the tokens `open` and `close`.
fn table_entries(
    content: &str,
    tokens: &[Token],
    open: usize,
    close: usize
) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut depth = 0i32;
    let mut first = open + 1;
    for index in open + 1..=close {
        let Some(token) = tokens.get(index) else {
            break;
        };
        let separator =
            depth == 0 && (token.is_symbol(",") || token.is_symbol(";"));
        if separator || index == close {
            if let Some(entry) = tokens.get(first..index)
                && let (Some(start), Some(last)) = (entry.first(), entry.last())
            {
                let end = if separator { token.end } else { last.end };
                entries.push(Entry {
                    package: entry_package(content, entry),
                    span: start.start..end
                });
            }
            first = index + 1;
        } else if ["{", "[", "("].iter().any(|s| token.is_symbol(s)) {
            depth += 1;
        } else if ["}", "]", ")"].iter().any(|s| token.is_symbol(s)) {
            depth -= 1;
        }
    }
    entries
}

/// The `packages({...})` calls in `content`.
fn find_blocks(content: &str) -> Vec<Block> {
    let tokens = tokenize(content);
    let mut blocks = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let is_symbol = |at: usize, symbol: &str| {
            tokens.get(at).is_some_and(|token| token.is_symbol(symbol))
        };
        // `x.packages(...)` is another function.
        let is_call = token.kind == TokenKind::Identifier
            && token.text == "packages"
            && !index
                .checked_sub(1)
                .is_some_and(|at| is_symbol(at, ".") || is_symbol(at, ":"));
        if !is_call {
            continue;
        }
        let open = if is_symbol(index + 1, "(") {
            index + 2
        } else {
            index + 1
        };
        if !is_symbol(open, "{") {
            continue;
        }
        let Some(close) = matching_delimiter(&tokens, open, '{', '}') else {
            continue;
        };
        let (Some(open_token), Some(close_token)) =
            (tokens.get(open), tokens.get(close))
        else {
            continue;
        };
        blocks.push(Block {
            inner: open_token.end..close_token.start,
            entries: table_entries(content, &tokens, open, close)
        });
    }
    blocks
}

/// Whether two requests can mean a package of the same repository: they
/// can unless both name one, and not the same.
fn same_origin(a: &PackageRequest, b: &PackageRequest) -> bool {
    /// Whether two optional names do not contradict each other.
    fn agree(a: Option<&String>, b: Option<&String>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true
        }
    }
    agree(a.repo.as_ref(), b.repo.as_ref())
        && agree(a.handle.as_ref(), b.handle.as_ref())
}

/// Compares two package specs for identity.
///
/// Specs are compared on the parsed name and sub-package rather than as raw
/// strings, so `@core/eza@1.0.0` matches `@core/eza`. The sub-package is
/// significant: `eza` and `eza:icons` are different installable things, and
/// the loader keeps them as separate entries.
fn same_package(a: &str, b: &str) -> bool {
    match (parse_source_string(a), parse_source_string(b)) {
        (Ok(a_req), Ok(b_req)) => {
            a_req.name == b_req.name
                && a_req.sub_package == b_req.sub_package
                && same_origin(&a_req, &b_req)
        }
        // Unparseable specs (bare paths, for instance) fall back to an exact
        // match rather than guessing.
        _ => a == b
    }
}

/// Decides whether an entry should be removed given what was uninstalled.
///
/// Uninstalling a base package removes every sub-package belonging to it,
/// matching `zoi uninstall` on disk. Uninstalling `name:sub` removes only that
/// sub-package and leaves both the base entry and its sibling sub-packages
/// alone.
fn entry_matches_removal(entry: &str, removal: &str) -> bool {
    let (Ok(entry_req), Ok(removal_req)) =
        (parse_source_string(entry), parse_source_string(removal))
    else {
        return entry == removal;
    };
    entry_req.name == removal_req.name
        && same_origin(&entry_req, &removal_req)
        // A base-package uninstall cascades to its sub-packages; a targeted
        // one only touches that sub-package.
        && removal_req
            .sub_package
            .is_none_or(|sub| entry_req.sub_package == Some(sub))
}

/// `package` as a line of a `packages({...})` table.
fn entry_line(package: &str) -> String {
    let quoted = package.replace('\\', "\\\\").replace('"', "\\\"");
    format!("    \"{quoted}\",")
}

/// Writes the edited `zoi.lua`, unless it is no longer valid Lua or not the
/// `before` the edit was made from: then the file stays as it is.
///
/// # Errors
///
/// Returns an error if the new content does not compile or cannot be
/// written.
fn write_checked(path: &Path, before: &str, content: &str) -> Result<()> {
    mlua::Lua::new()
        .load(content)
        .set_mode(mlua::chunk::ChunkMode::Text)
        .into_function()
        .map_err(|_| {
            anyhow!(
                "zoi.lua is written in a way Zoi cannot edit safely, so it \
                 was left as it is; change its packages({{...}}) by hand"
            )
        })?;
    crate::trust::replace_manifest(path, before.as_bytes(), content)
}

/// Adds packages to the `packages({...})` block of the `zoi.lua`
/// configuration file, creating the block when missing.
///
/// # Errors
///
/// Returns an error if no `zoi.lua` file exists or if it cannot be read,
/// edited or written.
pub fn add_packages_to_config(packages: &[String]) -> Result<()> {
    let config_path = Path::new("zoi.lua");
    if !config_path.exists() {
        zoi_core::utils::current_dir()?;
        return Err(anyhow!(
            "No 'zoi.lua' file found in the current directory."
        ));
    }
    let before = fs::read_to_string(config_path)?;
    let mut content = before.clone();
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let blocks = find_blocks(&content);
    let declared = |package: &str| {
        blocks
            .iter()
            .flat_map(|block| &block.entries)
            .filter_map(|entry| entry.package.as_deref())
            .any(|entry| same_package(entry, package))
    };
    let new_lines: Vec<String> = packages
        .iter()
        .filter(|package| !declared(package))
        .map(|package| entry_line(package))
        .collect();
    if new_lines.is_empty() {
        return Ok(());
    }
    let new_lines = new_lines.join(eol);

    if let Some(block) = blocks.first() {
        // The new entries go first, each on its own line, and what was on
        // the line of the opening brace moves below them.
        let inner = content.get(block.inner.clone()).unwrap_or_default();
        let rest = inner.trim_start_matches([' ', '\t']);
        let new_inner = if rest.is_empty() {
            format!("{eol}{new_lines}{eol}")
        } else if rest.starts_with(['\r', '\n']) {
            format!("{eol}{new_lines}{rest}")
        } else if rest.contains('\n') {
            format!("{eol}{new_lines}{eol}    {rest}")
        } else {
            format!("{eol}{new_lines}{eol}    {}{eol}", rest.trim_end())
        };
        content.replace_range(block.inner.clone(), &new_inner);
    } else {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push_str(eol);
        }
        if !content.is_empty() {
            content.push_str(eol);
        }
        content.push_str("packages({");
        content.push_str(eol);
        content.push_str(&new_lines);
        content.push_str(eol);
        content.push_str("})");
        content.push_str(eol);
    }
    write_checked(config_path, &before, &content)
}

/// The bytes to cut to remove the entry at `span`: with its line when it is
/// alone there (and the comment after it), else only itself.
fn removal_range(content: &str, span: &Range<usize>) -> Range<usize> {
    let before = content.get(..span.start).unwrap_or_default();
    let after = content.get(span.end..).unwrap_or_default();
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let line_end = after.find('\n').map_or(after.len(), |at| at + 1);
    let line_rest = after.get(..line_end).unwrap_or_default().trim();
    let starts_line = before
        .get(line_start..)
        .is_some_and(|indent| indent.trim().is_empty());
    // A comment in brackets may go on over the next lines.
    let ends_line = line_rest.is_empty()
        || (line_rest.starts_with("--") && !line_rest.starts_with("--["));
    if starts_line && ends_line {
        return line_start..span.end + line_end;
    }
    let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
    span.start..span.end + spaces
}

/// Removes package entries from the `packages({...})` block of the `zoi.lua`
/// configuration file.
///
/// Handles both entry shapes: plain string entries (`"@core/eza",`) and keyed
/// entries (`["@core/fzf"] = { ... }`).
///
/// Uninstalling a base package removes all of its sub-package entries, which
/// mirrors what the uninstall does on disk. Uninstalling `name:sub` removes
/// only that sub-package.
///
/// # Errors
///
/// Returns an error if the `zoi.lua` file cannot be read, edited or written.
/// A missing file is a no-op so uninstalls outside of projects keep working.
pub fn remove_packages_from_config(
    packages_to_remove: &[String]
) -> Result<()> {
    let config_path = Path::new("zoi.lua");
    if !config_path.exists() {
        return Ok(());
    }
    let before = fs::read_to_string(config_path)?;
    let mut content = before.clone();
    let blocks = find_blocks(&content);
    let removed: Vec<&Entry> = blocks
        .iter()
        .flat_map(|block| &block.entries)
        .filter(|entry| {
            entry.package.as_deref().is_some_and(|package| {
                packages_to_remove
                    .iter()
                    .any(|removal| entry_matches_removal(package, removal))
            })
        })
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    // From the end, so the earlier positions stay right.
    for entry in removed.into_iter().rev() {
        let range = removal_range(&content, &entry.span);
        content.replace_range(range, "");
    }
    write_checked(config_path, &before, &content)
}
