//! Dependencies detected from what a package build ships, like rpm's
//! `elfdeps` and `pkgconfigdeps`.
//!
//! A build records, per sub-package, the capabilities its files provide and
//! the ones they need:
//!
//! - `so:<soname>` for each shared library it ships (`so:libssl.so.3`), and
//!   `so:<soname>(<version>)` for each symbol version the library defines
//!   (`so:libssl.so.3(OPENSSL_3.0.0)`). A library without a soname that is
//!   directly in a library directory goes by its file name, which is what
//!   programs linked with it load;
//! - `so:<soname>` for each library a program or library loads (`DT_NEEDED`)
//!   that the sub-package does not ship itself, and `so:<soname>(<version>)`
//!   for each symbol version it needs from it;
//! - `pkgconfig:<name> = <version>` for each pkg-config file it ships (or link
//!   to one), and `pkgconfig:<name> [op version]` for each entry of their
//!   `Requires:`.
//!
//! The solver resolves requirements through the packages that provide
//! them; see the install crate.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The prefix of shared-library capabilities.
pub const SO_PREFIX: &str = "so:";

/// The prefix of pkg-config capabilities.
pub const PKGCONFIG_PREFIX: &str = "pkgconfig:";

/// How many files are recorded as needing one capability.
pub const MAX_NEEDED_BY: usize = 3;

/// What a sub-package's files provide and need, as detected when it was
/// built.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedDeps {
    /// The capabilities it provides, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,
    /// The capabilities it needs, each with up to [`MAX_NEEDED_BY`] of the
    /// files (as staged, `pkgstore/bin/foo`) that need it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub requires: BTreeMap<String, Vec<String>>
}

impl DetectedDeps {
    /// Whether nothing was detected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.provides.is_empty() && self.requires.is_empty()
    }

    /// The requirements the solver resolves: one per capability key
    /// (`so:libc.so.6`, `pkgconfig:glib-2.0`), with the symbol versions
    /// (for `so:`) and version constraints (for `pkgconfig:`) that go with
    /// it, sorted by key.
    #[must_use]
    pub fn requirements(&self) -> Vec<Requirement> {
        let mut by_key: BTreeMap<String, Requirement> = BTreeMap::new();
        for (text, by) in &self.requires {
            let Some(cap) = Capability::parse(text) else {
                continue;
            };
            let entry =
                by_key.entry(cap.key()).or_insert_with(|| Requirement {
                    key: cap.key(),
                    symbol_versions: BTreeSet::new(),
                    constraints: Vec::new(),
                    needed_by: Vec::new()
                });
            if let Some(version) = cap.symbol_version {
                entry.symbol_versions.insert(version);
            }
            if let Some(constraint) = cap.constraint {
                entry.constraints.push(constraint);
            }
            for file in by {
                if entry.needed_by.len() < MAX_NEEDED_BY
                    && !entry.needed_by.contains(file)
                {
                    entry.needed_by.push(file.clone());
                }
            }
        }
        by_key.into_values().collect()
    }

    /// The shared object names it provides (`libssl.so.3`).
    #[must_use]
    pub fn provided_sonames(&self) -> BTreeSet<String> {
        self.provides
            .iter()
            .filter_map(|p| Capability::parse(p))
            .filter(|c| c.kind == Kind::So && c.symbol_version.is_none())
            .map(|c| c.name)
            .collect()
    }
}

/// One requirement of a package, gathered from its detected `requires`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// The capability key (`so:libc.so.6`, `pkgconfig:zlib`).
    pub key: String,
    /// The symbol versions needed from a `so:` capability.
    pub symbol_versions: BTreeSet<String>,
    /// Version constraints on a `pkgconfig:` capability (`>=`, `1.2`).
    pub constraints: Vec<(String, String)>,
    /// Files that need it.
    pub needed_by: Vec<String>
}

impl Requirement {
    /// The capabilities a provider must have for this requirement: the
    /// key, and `key(version)` for each symbol version.
    #[must_use]
    pub fn capabilities(&self) -> Vec<String> {
        let mut out = vec![self.key.clone()];
        out.extend(
            self.symbol_versions
                .iter()
                .map(|version| format!("{}({version})", self.key))
        );
        out
    }

    /// The thing needed, for people: `libc.so.6`, `pkg-config package
    /// zlib`.
    #[must_use]
    pub fn describe(&self) -> String {
        if let Some(name) = self.key.strip_prefix(SO_PREFIX) {
            name.to_string()
        } else if let Some(name) = self.key.strip_prefix(PKGCONFIG_PREFIX) {
            format!("pkg-config package {name}")
        } else {
            self.key.clone()
        }
    }

    /// Whether a provider's `pkgconfig:` version meets every constraint.
    /// A provider without a version meets none (unless there are none).
    #[must_use]
    pub fn version_satisfied(&self, provided: Option<&str>) -> bool {
        if self.constraints.is_empty() {
            return true;
        }
        let Some(provided) = provided else {
            return false;
        };
        self.constraints
            .iter()
            .all(|(op, wanted)| compare_holds(provided, op, wanted))
    }
}

/// Whether `found <op> wanted` holds, comparing versions like packages.
#[must_use]
pub fn compare_holds(found: &str, op: &str, wanted: &str) -> bool {
    use std::cmp::Ordering;
    let order = crate::version::vercmp(found, wanted);
    match op {
        ">=" => order != Ordering::Less,
        ">" => order == Ordering::Greater,
        "<=" => order != Ordering::Greater,
        "<" => order == Ordering::Less,
        "!=" => order != Ordering::Equal,
        _ => order == Ordering::Equal
    }
}

/// The kind of a capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A shared library (`so:`).
    So,
    /// A pkg-config package (`pkgconfig:`).
    PkgConfig
}

/// The file name of the staged or installed file `path` when it is directly
/// in a directory the dynamic loader searches (`usr/lib`, `lib` and their
/// 64-bit variants, of the system or of a package's store directory), as
/// `pkgstore/lib/libfoo.so` and `/usr/lib/libfoo.so` are. `None` for one
/// elsewhere, such as a plugin in a directory of its own.
#[must_use]
pub fn loader_file_name(path: &str) -> Option<&str> {
    let (dir, file) = path.rsplit_once('/')?;
    let dir = ["pkgstore/", "usrroot/", "${pkgstore}/", "${usrroot}/", "/"]
        .iter()
        .find_map(|root| dir.strip_prefix(root))
        .unwrap_or(dir);
    (matches!(dir, "usr/lib" | "usr/lib64" | "lib" | "lib64")
        && !file.is_empty())
    .then_some(file)
}

/// The library name to look for when a file loads `needed` (`DT_NEEDED`).
/// Linking with a library that has no soname by its path records that path
/// (`/usr/lib/libmujs.so`): in a directory the loader searches, that is the
/// library's file name. Any other path only means that very file.
#[must_use]
pub fn needed_library(needed: &str) -> &str {
    if needed.starts_with('/') {
        loader_file_name(needed).unwrap_or(needed)
    } else {
        needed
    }
}

/// A parsed capability string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    /// What kind it is.
    pub kind: Kind,
    /// The shared object or pkg-config name.
    pub name: String,
    /// The symbol version, for `so:name(VERSION)`.
    pub symbol_version: Option<String>,
    /// The comparison and version, for `pkgconfig:name >= 1.2`.
    pub constraint: Option<(String, String)>
}

impl Capability {
    /// Parses `so:...` or `pkgconfig:...`; `None` for anything else.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(rest) = text.strip_prefix(SO_PREFIX) {
            let (name, version) = match rest.split_once('(') {
                Some((name, version)) => (
                    name.trim(),
                    Some(version.trim_end_matches(')').trim().to_string())
                ),
                None => (rest.trim(), None)
            };
            if name.is_empty() {
                return None;
            }
            return Some(Self {
                kind: Kind::So,
                name: needed_library(name).to_string(),
                symbol_version: version.filter(|v| !v.is_empty()),
                constraint: None
            });
        }
        let rest = text.strip_prefix(PKGCONFIG_PREFIX)?;
        let mut words = rest.split_whitespace();
        let name = words.next()?.to_string();
        let constraint = match (words.next(), words.next()) {
            (Some(op), Some(version)) if is_operator(op) => {
                Some((normalize_operator(op), version.to_string()))
            }
            _ => None
        };
        Some(Self {
            kind: Kind::PkgConfig,
            name,
            symbol_version: None,
            constraint
        })
    }

    /// The key requirements and providers are matched by: `so:name` or
    /// `pkgconfig:name`, without symbol version or constraint.
    #[must_use]
    pub fn key(&self) -> String {
        match self.kind {
            Kind::So => format!("{SO_PREFIX}{}", self.name),
            Kind::PkgConfig => format!("{PKGCONFIG_PREFIX}{}", self.name)
        }
    }
}

/// Whether `term` names a capability (`so:` or `pkgconfig:`) rather than
/// a package.
#[must_use]
pub fn is_capability(term: &str) -> bool {
    let term = term.trim();
    term.starts_with(SO_PREFIX) || term.starts_with(PKGCONFIG_PREFIX)
}

/// Whether `op` is a version comparison.
fn is_operator(op: &str) -> bool {
    matches!(op, "=" | "==" | ">=" | "<=" | ">" | "<" | "!=")
}

/// `op` with `==` written `=`.
fn normalize_operator(op: &str) -> String {
    if op == "==" {
        "=".to_string()
    } else {
        op.to_string()
    }
}

/// A recipe's `provides_exclude` or `requires_exclude`: patterns that
/// leave detected capabilities out.
///
/// A pattern starting with `^` or ending with `$` is a regular expression;
/// any other is a glob (`*`, `?`, `[...]`, `{a,b}`). A pattern matches a
/// capability when it matches the whole capability (`so:libGL.so.1(LIBGL_1)`),
/// its key (`so:libGL.so.1`) or its name (`libGL.so.1`): excluding a library
/// excludes its symbol versions too.
#[derive(Debug, Clone, Default)]
pub struct DepFilter {
    /// The patterns that are regular expressions.
    regexes: Vec<regex::Regex>,
    /// The others.
    globs: globset::GlobSet
}

impl DepFilter {
    /// Compiles `patterns`.
    ///
    /// # Errors
    ///
    /// Returns the first pattern that is not valid, with why.
    pub fn new(patterns: &[String]) -> Result<Self, String> {
        let mut regexes = Vec::new();
        let mut globs = globset::GlobSetBuilder::new();
        for pattern in patterns {
            let invalid = |e: &dyn std::fmt::Display| {
                format!("invalid pattern '{pattern}': {e}")
            };
            if pattern.starts_with('^') || pattern.ends_with('$') {
                regexes
                    .push(regex::Regex::new(pattern).map_err(|e| invalid(&e))?);
            } else {
                globs.add(
                    globset::GlobBuilder::new(pattern)
                        .backslash_escape(true)
                        .build()
                        .map_err(|e| invalid(&e.kind()))?
                );
            }
        }
        let globs = globs.build().map_err(|e| e.to_string())?;
        Ok(Self { regexes, globs })
    }

    /// Whether `capability` is excluded.
    #[must_use]
    pub fn excludes(&self, capability: &str) -> bool {
        if self.regexes.is_empty() && self.globs.is_empty() {
            return false;
        }
        let mut forms = vec![capability.to_string()];
        if let Some(cap) = Capability::parse(capability) {
            forms.push(cap.key());
            forms.push(cap.name);
        }
        forms.iter().any(|form| {
            self.globs.is_match(form)
                || self.regexes.iter().any(|re| re.is_match(form))
        })
    }
}

/// What a pkg-config (`.pc`) file declares.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcFile {
    /// Its `Version:`, with variables expanded.
    pub version: Option<String>,
    /// Its `Requires:` entries: name and optional (operator, version).
    pub requires: Vec<(String, Option<(String, String)>)>
}

/// Parses the text of a pkg-config file. Variables (`prefix=/usr`) are
/// expanded in `Version:` and `Requires:`; `Requires.private:` is left out
/// (only static linking needs it).
#[must_use]
pub fn parse_pc(text: &str) -> PcFile {
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    let mut pc = PcFile::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let colon = line.find(':');
        let equals = line.find('=');
        let is_variable = match (equals, colon) {
            (Some(e), Some(c)) => e < c,
            (Some(_), None) => true,
            _ => false
        };
        if is_variable {
            if let Some((name, value)) = line.split_once('=') {
                let value = expand_vars(value.trim(), &vars);
                vars.insert(name.trim().to_string(), value);
            }
            continue;
        }
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let value = expand_vars(value.trim(), &vars);
        match field.trim() {
            "Version" if !value.is_empty() => pc.version = Some(value),
            "Requires" => pc.requires.extend(parse_pc_requires(&value)),
            _ => {}
        }
    }
    pc
}

/// Expands `${name}` references to the variables defined so far.
fn expand_vars(value: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(rest.get(..start).unwrap_or_default());
        let after = rest.get(start + 2..).unwrap_or_default();
        let Some(end) = after.find('}') else {
            out.push_str(rest.get(start..).unwrap_or_default());
            return out;
        };
        let name = after.get(..end).unwrap_or_default();
        out.push_str(vars.get(name).map_or("", String::as_str));
        rest = after.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// Reads a `Requires:` value: entries separated by commas or spaces, each a
/// name optionally followed by an operator and a version.
fn parse_pc_requires(value: &str) -> Vec<(String, Option<(String, String)>)> {
    let words: Vec<&str> = value
        .split([',', ' ', '\t'])
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(name) = words.get(i) {
        let op = words.get(i + 1).filter(|op| is_operator(op));
        if let (Some(op), Some(version)) = (op, words.get(i + 2)) {
            out.push((
                (*name).to_string(),
                Some((normalize_operator(op), (*version).to_string()))
            ));
            i += 3;
        } else {
            out.push(((*name).to_string(), None));
            i += 1;
        }
    }
    out
}

/// The `pkgconfig:` provide for a `.pc` file named `name` with `version`.
#[must_use]
pub fn pkgconfig_provide(name: &str, version: Option<&str>) -> String {
    match version {
        Some(version) => format!("{PKGCONFIG_PREFIX}{name} = {version}"),
        None => format!("{PKGCONFIG_PREFIX}{name}")
    }
}

/// The `pkgconfig:` requirement for a `Requires:` entry.
#[must_use]
pub fn pkgconfig_require(
    name: &str,
    constraint: Option<&(String, String)>
) -> String {
    match constraint {
        Some((op, version)) => {
            format!("{PKGCONFIG_PREFIX}{name} {op} {version}")
        }
        None => format!("{PKGCONFIG_PREFIX}{name}")
    }
}

/// The version a `pkgconfig:name = version` provide gives, if any.
#[must_use]
pub fn provided_version(provide: &str) -> Option<String> {
    Capability::parse(provide)
        .and_then(|c| c.constraint)
        .map(|(_, version)| version)
}

#[cfg(test)]
mod tests {
    //! Tests for capability parsing, filters and `.pc` files.

    use super::*;

    #[test]
    fn capabilities_parse() {
        let cap = Capability::parse("so:libc.so.6(GLIBC_2.34)").expect("so");
        assert_eq!(cap.key(), "so:libc.so.6");
        assert_eq!(cap.symbol_version.as_deref(), Some("GLIBC_2.34"));
        let pc = Capability::parse("pkgconfig:glib-2.0 >= 2.50").expect("pc");
        assert_eq!(pc.key(), "pkgconfig:glib-2.0");
        assert_eq!(pc.constraint, Some((">=".into(), "2.50".into())));
        assert!(Capability::parse("@core/foo").is_none());
        // A library loaded by its path in a library directory is that
        // library; one elsewhere is only that file.
        let path = Capability::parse("so:/usr/lib/libfoo.so").expect("path");
        assert_eq!(path.key(), "so:libfoo.so");
        let own = Capability::parse("so:/opt/foo/libfoo.so").expect("path");
        assert_eq!(own.key(), "so:/opt/foo/libfoo.so");
    }

    #[test]
    fn library_directories_are_told_from_others() {
        for path in [
            "pkgstore/lib/libfoo.so",
            "usrroot/usr/lib/libfoo.so",
            "${usrroot}/usr/lib64/libfoo.so",
            "/usr/lib/libfoo.so"
        ] {
            assert_eq!(loader_file_name(path), Some("libfoo.so"), "{path}");
        }
        for path in [
            "usrroot/usr/lib/foo/libfoo.so",
            "usrroot/opt/foo/lib/libfoo.so",
            "usrhome/lib/libfoo.so",
            "libfoo.so"
        ] {
            assert_eq!(loader_file_name(path), None, "{path}");
        }
    }

    #[test]
    fn filters_match_globs_and_regexes() {
        let filter =
            DepFilter::new(&["libGL.so.*".into(), "^pkgconfig:x11$".into()])
                .expect("valid");
        assert!(filter.excludes("so:libGL.so.1"));
        assert!(filter.excludes("so:libGL.so.1(LIBGL_1)"));
        assert!(filter.excludes("pkgconfig:x11"));
        assert!(!filter.excludes("so:libGLX.so.0"));
        assert!(DepFilter::new(&["^(".into()]).is_err());
        assert!(DepFilter::new(&["lib[a".into()]).is_err());
    }

    #[test]
    fn globs_cover_whole_names() {
        let excludes = |pattern: &str, capability: &str| {
            DepFilter::new(&[pattern.to_string()])
                .expect("valid")
                .excludes(capability)
        };
        assert!(excludes("lib{foo,bar}.so.?", "so:libbar.so.2"));
        assert!(!excludes("lib{foo,bar}.so.?", "so:libbaz.so.2"));
        assert!(excludes("lib[!x]*.so", "so:liba.so"));
        assert!(!excludes("lib[!x]*.so", "so:libxa.so"));
        assert!(excludes("so:libGL.so.1(*)", "so:libGL.so.1(LIBGL_1)"));
        assert!(!excludes("foo", "so:libfoo.so"));
        // A `*` also covers a `/`.
        assert!(excludes("cmake*", "pkgconfig:cmake/x"));
    }

    #[test]
    fn pc_files_parse() {
        let pc = parse_pc(
            "prefix=/usr\nmajor=2\nName: foo\nVersion: ${major}.4\nRequires: \
             glib-2.0 >= 2.50, zlib\nRequires.private: libffi\n"
        );
        assert_eq!(pc.version.as_deref(), Some("2.4"));
        assert_eq!(
            pc.requires,
            vec![
                (
                    "glib-2.0".to_string(),
                    Some((">=".to_string(), "2.50".to_string()))
                ),
                ("zlib".to_string(), None),
            ]
        );
    }

    #[test]
    fn requirements_group_by_key() {
        let mut deps = DetectedDeps::default();
        deps.requires
            .insert("so:libc.so.6".into(), vec!["pkgstore/bin/a".into()]);
        deps.requires.insert(
            "so:libc.so.6(GLIBC_2.34)".into(),
            vec!["pkgstore/bin/a".into()]
        );
        let reqs = deps.requirements();
        assert_eq!(reqs.len(), 1);
        let req = reqs.first().expect("one");
        assert_eq!(
            req.capabilities(),
            vec!["so:libc.so.6", "so:libc.so.6(GLIBC_2.34)"]
        );
    }
}
