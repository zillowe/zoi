//! Packages in files (`.zpa`), from anywhere: what Zoi says of one, and
//! having it installed.
//!
//! Zoi reads the file, judges who signed it (`zoi package info`) and installs
//! it (`zoi install --sha256`), so that what is shown here is what Zoi goes
//! by. Nothing of the file is run before somebody agreed to it, and only the
//! file that was looked at is installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use zoi_core::types::Scope;

use crate::model::{Action, Purpose, Task, scope_name};
use crate::process::{last_error, output_up_to};
use crate::snap::answers::line;
use crate::zoi;

/// The most bytes that Zoi says of a file.
const LONGEST: u64 = 1024 * 1024;

/// How long it may take to look into one: all of it is read.
const PATIENCE: Duration = Duration::from_mins(5);

/// The registry that packages from files are recorded under.
const LOCAL: &str = "local";

/// Why nothing proves who made a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Doubt {
    /// It is not signed.
    Unsigned,
    /// It is signed with a key that Zoi does not know.
    UnknownKey,
    /// Zoi knows the key, but no registry signs with it.
    OtherKey,
    /// The signature leaves out what an older Zoi did not write down.
    PartlySigned,
    /// Something a newer Zoi knows of.
    #[serde(other)]
    Other
}

impl Doubt {
    /// It in a sentence, without its full stop.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Unsigned => "The file is not signed",
            Self::UnknownKey => {
                "The file is signed with a key that this computer does not know"
            }
            Self::OtherKey => {
                "The file is signed with a key that none of your sources uses"
            }
            Self::PartlySigned => {
                "An older Zoi made the file, and its signature does not cover \
                 all of it"
            }
            Self::Other => "The signature of the file proves nothing"
        }
    }
}

/// Who a file is from, as Zoi judges it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Trust {
    /// A key that is trusted here signed it.
    Signed {
        /// The registry whose key that is; none when only the rules of this
        /// computer name it.
        #[serde(default)]
        registry: Option<String>
    },
    /// Nothing proves who made it.
    Unproven {
        /// Why not.
        reason: Doubt
    }
}

/// How the version in a file compares to an installed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compared {
    /// The file has a newer one.
    Newer,
    /// The file has an older one.
    Older,
    /// It is the same.
    Same
}

/// A copy of the package that is installed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Copy {
    /// Where.
    pub scope: Scope,
    /// The registry it is from.
    pub registry: String,
    /// The repository there.
    pub repo: String,
    /// Its version.
    pub version: String,
    /// What the file is to it.
    pub file_is: Compared
}

/// What installing a file somewhere does to what is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room<'a> {
    /// Nothing is there.
    Free,
    /// It takes the place of this one, which was installed from a file too.
    Replaces(&'a Copy),
    /// It is there already.
    Same,
    /// This one is in the way. Zoi would keep both on record, and the next
    /// update would bring the old one back.
    Taken(&'a Copy)
}

/// A package in a file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Archive {
    /// The file.
    #[serde(skip)]
    pub path: PathBuf,
    /// The package's name.
    pub name: String,
    /// The repository it says it is of.
    pub repo: String,
    /// Which part of the package it is, if only one.
    #[serde(default)]
    pub sub_package: Option<String>,
    /// Its full version.
    pub version: String,
    /// What it is, in a line.
    #[serde(default)]
    pub description: String,
    /// Where it can be installed; anywhere when there are none.
    #[serde(default)]
    pub scopes: Vec<Scope>,
    /// What it is built for, if the file is named after that.
    #[serde(default)]
    pub platform: Option<String>,
    /// How long the file is.
    pub size: u64,
    /// The digest that tells it from every other file.
    pub sha256: String,
    /// Whether it runs commands of its own when it is installed.
    #[serde(default)]
    pub runs_commands: bool,
    /// Who it is from.
    pub signature: Trust,
    /// The copies that are installed.
    #[serde(default)]
    pub installed: Vec<Copy>
}

/// Whether `path` is named as a package.
#[must_use]
pub fn is_one(path: &Path) -> bool {
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("zpa"))
}

/// Whether `path` is named as the source of a package, which has to be built
/// first.
#[must_use]
pub fn is_source(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_ascii_lowercase();
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("zsa"))
        || name.ends_with(".pkg.lua")
}

/// `version` as people know it: a first build does not say so.
#[must_use]
pub fn shown(version: &str) -> &str {
    version.strip_suffix("-1").unwrap_or(version)
}

/// `text` with a capital at its start.
fn sentence(text: &str) -> String {
    let mut rest = text.chars();
    rest.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(rest).collect()
    })
}

impl Archive {
    /// Has Zoi look into the file at `path`.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be installed here, in Zoi's words.
    pub fn read(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let name = path.to_str().context(
            "The name of this file cannot be passed on. Rename it, then open \
             it again."
        )?;
        let mut command = Command::new(zoi::command());
        command
            .args(["package", "info", "--json", name])
            .env("NO_COLOR", "1");
        let output = output_up_to(&mut command, PATIENCE, LONGEST)
            .context("Zoi could not look into the file")?;
        let said = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.success()
                || !said.contains("unrecognized subcommand"),
            "The Zoi on this computer is too old to look into package files. \
             Update Zoi first."
        );
        if !output.status.success() {
            bail!("{}", sentence(&last_error(&said)));
        }
        Self::parse(&String::from_utf8_lossy(&output.stdout), path)
    }

    /// Reads what Zoi said of the file at `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if that is something else.
    pub fn parse(text: &str, path: PathBuf) -> Result<Self> {
        let mut read: Self = serde_json::from_str(text)
            .context("Zoi did not say what is in the file.")?;
        ensure!(
            read.sha256.len() == 64
                && read.sha256.chars().all(|c| c.is_ascii_hexdigit()),
            "Zoi did not say which file it looked at."
        );
        read.path = path;
        // The file says these, and can say anything.
        for text in [&mut read.name, &mut read.version, &mut read.description] {
            *text = line(text);
        }
        Ok(read)
    }

    /// Whether a key that is trusted here signed it.
    #[must_use]
    pub fn is_signed(&self) -> bool {
        matches!(self.signature, Trust::Signed { .. })
    }

    /// The registry whose key signed it.
    #[must_use]
    pub fn registry(&self) -> Option<&str> {
        match &self.signature {
            Trust::Signed { registry } => registry.as_deref(),
            Trust::Unproven { .. } => None
        }
    }

    /// The package in `registry`.
    fn source_in(&self, registry: &str) -> String {
        let sub = self
            .sub_package
            .as_ref()
            .map_or_else(String::new, |sub| format!(":{sub}"));
        format!("#{registry}@{}/{}{sub}", self.repo, self.name)
    }

    /// The same package where the registry that signed it offers it.
    #[must_use]
    pub fn on_offer(&self) -> Option<String> {
        self.registry().map(|registry| self.source_in(registry))
    }

    /// What it is listed as once it is installed.
    #[must_use]
    pub fn source(&self) -> String {
        self.source_in(LOCAL)
    }

    /// The name of its file.
    #[must_use]
    pub fn file_name(&self) -> String {
        line(&self.path.file_name().unwrap_or_default().to_string_lossy())
    }

    /// Where it can be installed, the user's own first.
    #[must_use]
    pub fn offered(&self) -> Vec<Scope> {
        [Scope::User, Scope::System]
            .into_iter()
            .filter(|scope| {
                self.scopes.is_empty() || self.scopes.contains(scope)
            })
            .collect()
    }

    /// What installing it in `scope` does to what is there.
    #[must_use]
    pub fn room(&self, scope: Scope) -> Room<'_> {
        let mut here = self.installed.iter().filter(|c| c.scope == scope);
        let is_mine =
            |copy: &Copy| copy.registry == LOCAL && copy.repo == self.repo;
        if let Some(other) = here.clone().find(|copy| !is_mine(copy)) {
            return Room::Taken(other);
        }
        match here.next() {
            Some(copy) if copy.file_is == Compared::Same => Room::Same,
            Some(copy) => Room::Replaces(copy),
            None => Room::Free
        }
    }

    /// Whether it may be installed in `scope`, where `trusted` says that the
    /// person trusts where the file is from.
    #[must_use]
    pub fn may_go(&self, scope: Scope, trusted: bool) -> bool {
        (self.is_signed() || trusted)
            && matches!(self.room(scope), Room::Free | Room::Replaces(_))
    }

    /// Installing it in `scope`: this very file, and only as long as Zoi
    /// trusts its signature if that is what was shown. Root's Zoi can know
    /// other keys.
    #[must_use]
    pub fn action(&self, scope: Scope) -> Action {
        let path = self.path.to_string_lossy();
        let mut args = vec![
            "install",
            "--scope",
            scope_name(scope),
            "--sha256",
            &self.sha256,
        ];
        if self.is_signed() {
            args.push("--require-signature");
        }
        args.push(&path);
        Action::Run(Task::new(
            format!("Installing {}", self.name),
            &args,
            scope,
            Purpose::Change
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn a_file_is_told_by_its_name() {
        assert!(is_one(Path::new("/tmp/a b.ZPA")));
        assert!(!is_one(Path::new("/tmp/a.zsa")));
        for name in ["a.zsa", "hello.pkg.lua", "/tmp/HELLO.PKG.LUA"] {
            assert!(is_source(Path::new(name)), "{name}");
        }
        assert!(!is_source(Path::new("zoi.lua")));
    }

    #[test]
    fn what_a_file_says_cannot_look_like_something_else() {
        let archive = testing::archive(&serde_json::json!({
            "description": "Good\n\n\u{1b}[1mSigned\u{202e} by  Zoidberg"
        }));
        assert_eq!(archive.description, "Good Signed by Zoidberg");
        assert!(Archive::parse("{}", PathBuf::new()).is_err());
        assert_eq!(super::sentence("the file"), "The file");
        // Nothing but a state that is known counts as signed.
        let text = testing::archive_json().to_string();
        let said = text.replace("\"unproven\"", "\"perfect\"");
        assert_ne!(said, text);
        assert!(Archive::parse(&said, PathBuf::new()).is_err());
    }

    #[test]
    fn only_the_file_that_was_shown_is_installed() {
        let archive = testing::archive(&serde_json::json!({}));
        let Action::Run(task) = archive.action(Scope::System) else {
            panic!("a command")
        };
        assert_eq!(
            task.args,
            [
                "install",
                "--scope",
                "system",
                "--sha256",
                &archive.sha256,
                "/tmp/it's a \"file\".zpa"
            ]
        );
        assert_eq!(task.archive(), Some(Path::new("/tmp/it's a \"file\".zpa")));
        let signed = testing::archive(&serde_json::json!({
            "signature": {"state": "signed", "registry": "zoidberg"}
        }));
        let Action::Run(task) = signed.action(Scope::User) else {
            panic!("a command")
        };
        assert!(task.args.iter().any(|arg| arg == "--require-signature"));
        assert_eq!(signed.on_offer().as_deref(), Some("#zoidberg@main/hello"));
        assert_eq!(archive.on_offer(), None);
    }

    #[test]
    fn what_is_there_decides_where_it_goes() {
        let copy = |scope: &str, registry: &str, file_is: &str| {
            serde_json::json!({
                "scope": scope, "registry": registry, "repo": "main",
                "version": "1.0.0-1", "file_is": file_is
            })
        };
        let archive = testing::archive(&serde_json::json!({
            "installed": [
                copy("user", "local", "older"),
                copy("system", "zoidberg", "newer")
            ]
        }));
        assert!(matches!(archive.room(Scope::User), Room::Replaces(_)));
        assert!(matches!(archive.room(Scope::System), Room::Taken(_)));
        assert!(archive.may_go(Scope::User, true));
        assert!(!archive.may_go(Scope::User, false), "nobody signed it");
        assert!(!archive.may_go(Scope::System, true));
        let same = testing::archive(&serde_json::json!({
            "scopes": ["user"],
            "installed": [copy("user", "local", "same")]
        }));
        assert_eq!(same.room(Scope::User), Room::Same);
        assert_eq!(same.offered(), [Scope::User]);
        assert!(!same.may_go(Scope::User, true));
    }
}
