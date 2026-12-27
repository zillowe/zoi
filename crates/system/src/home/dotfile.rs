//! The entries of `dotfiles({...})`: links, and files Zoi writes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::files::Want;
use super::is_same_place;
use crate::secret::{decrypt_secret, is_secret};

/// One dotfile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Dotfile {
    /// A link to this path.
    Link(String),
    /// What the table says.
    Table(Table)
}

/// A dotfile written as a table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Table {
    /// The file it comes from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Its content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What `{{name}}` in it is replaced with.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Scalar>,
    /// Whether `source` is copied instead of linked to.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub copy: bool,
    /// Its permissions, such as `0755`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>
}

/// A text or a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    /// A whole number.
    Integer(i64),
    /// Another number.
    Number(f64),
    /// A text, which may be a secret.
    Text(String)
}

impl Scalar {
    /// It as text, decrypted.
    fn plain(&self) -> Result<String> {
        match self {
            Self::Integer(number) => Ok(number.to_string()),
            Self::Number(number) => Ok(number.to_string()),
            Self::Text(text) => decrypt_secret(text)
        }
    }

    /// Whether it is an encrypted text.
    fn is_secret(&self) -> bool {
        matches!(self, Self::Text(text) if is_secret(text))
    }
}

impl From<&str> for Dotfile {
    fn from(source: &str) -> Self {
        Self::Link(source.to_string())
    }
}

/// Reads permissions written as in `chmod`: `0755`.
fn parse_mode(mode: &str) -> Result<u32> {
    let is_octal = (3..=4).contains(&mode.len())
        && mode.bytes().all(|digit| (b'0'..=b'7').contains(&digit));
    let bits = u32::from_str_radix(mode, 8).unwrap_or(u32::MAX);
    if !is_octal || bits > 0o777 {
        bail!("mode: '{mode}' is not one, such as \"0644\" or \"0755\"");
    }
    if bits & 0o400 == 0 {
        bail!("mode: with '{mode}' you could not read the file yourself");
    }
    Ok(bits)
}

/// `text` with `{{name}}` replaced for each of `values`, and the names that
/// are nowhere in it. What a value says is not looked through again.
fn fill_in<'a>(
    text: &str,
    values: &'a BTreeMap<String, String>
) -> (String, Vec<&'a str>) {
    let mut filled = String::with_capacity(text.len());
    let mut used = BTreeSet::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        filled.push_str(before);
        let value = after.split_once("}}").and_then(|(name, after)| {
            Some((values.get_key_value(name)?, after))
        });
        if let Some(((name, value), after)) = value {
            used.insert(name);
            filled.push_str(value);
            rest = after;
        } else if let Some(more) = after.strip_prefix('{') {
            // `{{{name}}}`: the last two may be the ones.
            filled.push('{');
            rest = rest.get(rest.len() - more.len() - 2..).unwrap_or(more);
        } else {
            filled.push_str("{{");
            rest = after;
        }
    }
    filled.push_str(rest);
    let unused = values
        .keys()
        .filter(|name| !used.contains(name))
        .map(String::as_str)
        .collect();
    (filled, unused)
}

impl Table {
    /// Whether a secret is in the file.
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.text.as_deref().is_some_and(is_secret)
            || self.values.values().any(Scalar::is_secret)
    }

    /// Whether it is a link.
    fn is_link(&self) -> bool {
        self.source.is_some() && !self.copy && self.values.is_empty()
    }

    /// The permissions of the file.
    fn mode(&self) -> Result<u32> {
        let default = if self.is_private() { 0o600 } else { 0o644 };
        self.mode.as_deref().map_or(Ok(default), parse_mode)
    }

    /// Finds what is wrong with it whatever the computer.
    ///
    /// # Errors
    ///
    /// Returns an error that says what.
    fn check(&self) -> Result<()> {
        match (&self.source, &self.text) {
            (Some(_), Some(_)) => {
                bail!("has both `source` and `text`: it can come from one")
            }
            (None, None) => bail!("needs `source` or `text`"),
            (None, Some(_)) if self.copy => {
                bail!("`copy` is for a `source`, and there is none")
            }
            _ => {}
        }
        if self.is_link() && self.mode.is_some() {
            bail!(
                "`mode` is not for links: the file it leads to has its own. \
                 With `copy = true` it is for the copy"
            );
        }
        if self.mode()? & 0o077 != 0 && self.is_private() {
            bail!(
                "there is a secret in it, and its `mode` lets others read it: \
                 leave `mode` out, or use \"0600\""
            );
        }
        if let Some(text) = &self.text
            && !is_secret(text)
        {
            let names = self.values.keys().map(|k| (k.clone(), String::new()));
            check_used(&fill_in(text, &names.collect()).1)?;
        }
        Ok(())
    }

    /// The file it makes, at `path`.
    fn file(&self, path: &Path) -> Result<Want> {
        let mut values = BTreeMap::new();
        for (name, value) in &self.values {
            let plain = value
                .plain()
                .with_context(|| format!("the value '{name}'"))?;
            values.insert(name.clone(), plain);
        }
        let content = match (&self.text, &self.source) {
            (Some(text), _) => decrypt_secret(text)?.into_bytes(),
            (None, Some(source)) => {
                let source = expand(source)?;
                // As for a link.
                let source = path.parent().unwrap_or(path).join(source);
                if is_same_place(&source, path) {
                    bail!("it cannot be a copy of itself");
                }
                if source.is_dir() {
                    bail!(
                        "'{}' is a folder, and only files can be copied: link \
                         to it",
                        source.display()
                    );
                }
                fs::read(&source)
                    .with_context(|| format!("reading {}", source.display()))?
            }
            (None, None) => bail!("it has no content")
        };
        let content = if values.is_empty() {
            content
        } else {
            let text = String::from_utf8(content).map_err(|_| {
                anyhow!("only text can have `values`, in UTF-8")
            })?;
            let (text, unused) = fill_in(&text, &values);
            check_used(&unused)?;
            text.into_bytes()
        };
        Ok(Want::File {
            content,
            mode: self.mode()?,
            private: self.is_private(),
            header: None
        })
    }
}

/// Refuses values that are used nowhere.
fn check_used(unused: &[&str]) -> Result<()> {
    if let Some(name) = unused.first() {
        bail!("there is no {{{{{name}}}}} in it for the value '{name}'");
    }
    Ok(())
}

/// The path `source`, which may be a secret and start with `~`.
fn expand(source: &str) -> Result<PathBuf> {
    Ok(zoi_core::utils::expand_tilde(decrypt_secret(source)?))
}

impl Dotfile {
    /// Finds what is wrong with it whatever the computer.
    ///
    /// # Errors
    ///
    /// Returns an error that says what.
    pub(super) fn check(&self) -> Result<()> {
        match self {
            Self::Link(_) => Ok(()),
            Self::Table(table) => table.check()
        }
    }

    /// The path it links to, when it is a link.
    #[must_use]
    pub fn link(&self) -> Option<&str> {
        match self {
            Self::Link(source) => Some(source),
            Self::Table(table) if table.is_link() => table.source.as_deref(),
            Self::Table(_) => None
        }
    }

    /// Where the link leads, when it is one.
    pub(super) fn link_target(&self) -> Option<Result<PathBuf>> {
        self.link().map(expand)
    }

    /// What should be at `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if its content is not known on this computer.
    pub(super) fn want(&self, path: &Path) -> Result<Want> {
        match (self.link_target(), self) {
            (Some(to), _) => Ok(Want::Link { to: to? }),
            (None, Self::Table(table)) => table.file(path),
            (None, Self::Link(_)) => bail!("it has no content")
        }
    }

    /// Its content as `home.lua` has it, when it is written there and not a
    /// secret.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Table(table) => {
                table.text.as_deref().filter(|text| !is_secret(text))
            }
            Self::Link(_) => None
        }
    }

    /// Where it comes from, in a few words.
    #[must_use]
    pub fn origin(&self) -> String {
        match self {
            Self::Link(source) => source.clone(),
            Self::Table(table) => match &table.source {
                Some(source) if table.is_link() => source.clone(),
                Some(source) => format!("a copy of {source}"),
                None => "written by Zoi".to_string()
            }
        }
    }
}

/// What tables mean, and what is wrong with them.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::parse_home_lua_at;

    /// The dotfile `a` of a `home.lua`.
    fn read(table: &str) -> Result<Dotfile> {
        let text = format!("dotfiles({{ a = {table} }})");
        let config = parse_home_lua_at(&text, Path::new("/x/home.lua"))?;
        Ok(config.dotfiles.get("a").expect("declared").clone())
    }

    #[test]
    fn mistakes_are_named() {
        for (table, said) in [
            ("{}", "needs `source` or `text`"),
            ("{ source = 'a', text = 'b' }", "both"),
            ("{ text = 'b', copy = true }", "`copy`"),
            ("{ source = 'a', mode = '0600' }", "not for links"),
            ("{ text = 'b', mode = '9' }", "'9'"),
            ("{ text = 'b', mode = '0044' }", "yourself"),
            ("{ text = 'b', contents = 'c' }", "contents"),
            ("{ text = '{{a}}', values = { b = 'c' } }", "'b'"),
            ("{ text = 'ZOISEC:v1:x', mode = '0644' }", "secret"),
            (
                "{ source = 'x', values = { a = 'ZOISEC:v1:x' }, mode = \
                 '0640' }",
                "secret"
            ),
            ("5", "a")
        ] {
            let error = format!("{:#}", read(table).expect_err(table));
            assert!(error.contains(said), "{table}: {error}");
        }
    }

    #[test]
    fn a_table_is_shown_as_it_was_written() {
        for (table, json) in [
            ("'~/a'", serde_json::json!("~/a")),
            ("{ source = '~/a' }", serde_json::json!({"source": "~/a"})),
            (
                "{ text = '{{n}}{{x}}', values = { n = 5, x = 1.5 } }",
                serde_json::json!({
                    "text": "{{n}}{{x}}", "values": {"n": 5, "x": 1.5}
                })
            )
        ] {
            let dotfile = read(table).expect(table);
            let shown = serde_json::to_value(&dotfile).expect("JSON");
            assert_eq!(shown, json, "{table}");
            let back: Dotfile = serde_json::from_value(shown).expect("back");
            assert_eq!(back, dotfile);
        }
    }

    #[test]
    fn only_known_names_are_filled_in() {
        let values = BTreeMap::from([
            ("a".to_string(), "{{b}}".to_string()),
            ("b".to_string(), "B".to_string()),
            ("c".to_string(), "C".to_string())
        ]);
        let (text, unused) =
            fill_in("{{a}} {{b}} {{other}} {{ b }} {{{b}}} {{", &values);
        assert_eq!(text, "{{b}} B {{other}} {{ b }} {B} {{");
        assert_eq!(unused, ["c"]);
    }

    #[test]
    fn a_file_is_made_from_its_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source");
        fs::write(&source, "n = {{n}}\n").expect("write");
        let table = |values: &str| {
            let source = zoi_core::utils::with_forward_slashes(
                &source.to_string_lossy()
            );
            read(&format!("{{ source = '{source}', {values} }}"))
                .expect("a dotfile")
        };
        let want = |dotfile: &Dotfile| dotfile.want(&dir.path().join("a"));
        let content = |dotfile: &Dotfile| match want(dotfile) {
            Ok(Want::File { content, mode, .. }) => {
                assert_eq!(mode, 0o644);
                String::from_utf8(content).expect("text")
            }
            other => panic!("{other:?}")
        };
        assert_eq!(content(&table("values = { n = 5 }")), "n = 5\n");
        assert_eq!(content(&table("copy = true")), "n = {{n}}\n");
        assert!(want(&table("values = { m = 5 }")).is_err());
        assert!(table("copy = true").want(&source).is_err());
        assert!(matches!(want(&table("")), Ok(Want::Link { .. })));
    }
}
