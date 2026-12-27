//! What `zoi home` put where, so that it can take it away again.
//!
//! Only what is in the record, and still as Zoi left it, is ever removed.
//! While an apply runs, the record names the old and the new state of
//! everything it touches ([`Entry::earlier`], [`Entry::pending`]), so one
//! that was interrupted can be finished or undone.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::HomeConfig;
use super::desktop::SettingEntry;
use super::flatpak::FlatpakEntry;
use super::services::ServiceEntry;

/// The version of the record this Zoi writes, and the newest it reads.
const VERSION: u32 = 1;

/// What Zoi put in a place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum State {
    /// A link.
    Link {
        /// Where it leads, as written in it.
        to: PathBuf
    },
    /// A file.
    File {
        /// The hash of its content.
        hash: String,
        /// Its permissions, such as `0644`.
        mode: String,
        /// Whether its content is not to be shown.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        private: bool
    }
}

/// What was in a place before Zoi put something there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Before {
    /// A file or folder of the user, moved to this place.
    Backup(PathBuf),
    /// A link of the user, which led here.
    Link(PathBuf)
}

impl Before {
    /// Whether it can still be brought back.
    #[must_use]
    pub fn is_there(&self) -> bool {
        match self {
            Self::Backup(path) => path.symlink_metadata().is_ok(),
            Self::Link(_) => true
        }
    }
}

/// A file or link of Zoi's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// What Zoi put there, or is about to.
    #[serde(flatten)]
    pub state: State,
    /// While an apply runs, what Zoi had put there before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier: Option<State>,
    /// Whether an apply that did not finish may not have come to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// What it took the place of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Before>,
    /// The folder it really is in, once it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    /// The `home.lua` that declared it.
    pub by: PathBuf
}

/// A line Zoi added to a shell's startup file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellLine {
    /// The line, which is below Zoi's mark.
    pub line: String,
    /// Whether Zoi made the file for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created: bool
}

/// Everything `zoi home` put on this computer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The format's version.
    pub version: u32,
    /// The file that was applied last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// What each file declared when it was applied last. Secrets are still
    /// encrypted.
    #[serde(default)]
    pub configs: BTreeMap<PathBuf, HomeConfig>,
    /// The files and links, by their path in the home directory (or their
    /// whole path outside of it).
    #[serde(default)]
    pub files: BTreeMap<String, Entry>,
    /// The folders Zoi made, named like the files.
    #[serde(default)]
    pub dirs: BTreeSet<String>,
    /// The lines in the startup files of shells.
    #[serde(default)]
    pub shell_lines: BTreeMap<PathBuf, ShellLine>,
    /// The services Zoi enabled or disabled, by their names for the manager.
    #[serde(default)]
    pub services: BTreeMap<String, ServiceEntry>,
    /// The settings of the desktop.
    #[serde(default)]
    pub settings: Vec<SettingEntry>,
    /// The Flatpak applications Zoi installed.
    #[serde(default)]
    pub flatpaks: Vec<FlatpakEntry>
}

/// Whether what the file `by` declared belongs to `file` now: it is the same
/// file, or is not there any more, as when a repository was moved.
fn is_taken_over(by: &Path, file: &Path) -> bool {
    match by.canonicalize() {
        Ok(real) => real == file,
        Err(e) => by == file || e.kind() == ErrorKind::NotFound
    }
}

impl Record {
    /// Gives `file` what files declared that are not there any more.
    pub fn take_over(&mut self, file: &Path) {
        for entry in self.files.values_mut() {
            if entry.by != file && is_taken_over(&entry.by, file) {
                entry.by = file.to_path_buf();
            }
        }
        let services = self.services.values_mut().map(|entry| &mut entry.by);
        let settings = self.settings.iter_mut().map(|entry| &mut entry.by);
        let flatpaks = self.flatpaks.iter_mut().map(|entry| &mut entry.by);
        for by in services.chain(settings).chain(flatpaks) {
            if by != file && is_taken_over(by, file) {
                *by = file.to_path_buf();
            }
        }
        let gone: Vec<PathBuf> = self
            .configs
            .keys()
            .filter(|by| *by != file && is_taken_over(by, file))
            .cloned()
            .collect();
        for by in gone {
            let Some(old) = self.configs.remove(&by) else {
                continue;
            };
            match self.configs.get_mut(file) {
                Some(own) => {
                    own.packages = joined(&own.packages, &old.packages);
                }
                None => {
                    self.configs.insert(file.to_path_buf(), old);
                }
            }
        }
    }

    /// What the other files than `file` declare.
    pub fn others<'a>(
        &'a self,
        file: &'a Path
    ) -> impl Iterator<Item = &'a HomeConfig> {
        self.configs
            .iter()
            .filter(move |(by, _)| *by != file)
            .map(|(_, config)| config)
    }
}

/// The items of `first`, and those of `second` it does not have.
#[must_use]
pub fn joined(first: &[String], second: &[String]) -> Vec<String> {
    let mut all = first.to_vec();
    all.extend(second.iter().filter(|item| !first.contains(item)).cloned());
    all
}

/// The folder `zoi home` keeps its records in, for its owner only.
#[derive(Debug, Clone)]
pub struct Store {
    /// The folder.
    dir: PathBuf
}

/// A [`Record`] that was read.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The record; an empty one when there was none.
    pub record: Record,
    /// What to tell about it.
    pub warnings: Vec<String>
}

impl Store {
    /// This user's.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no state directory for the user.
    pub fn open() -> Result<Self> {
        Ok(Self::at(
            zoi_core::utils::get_user_state_dir()?.join("home")
        ))
    }

    /// The one in the folder `dir`.
    #[must_use]
    pub const fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the record is.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join("applied.json")
    }

    /// Reads the record. One that is damaged says nothing about what is
    /// Zoi's, so nothing is removed for it; with `set_aside` it is renamed,
    /// to be looked at.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read, or if a newer Zoi wrote it.
    pub fn load(&self, set_aside: bool) -> Result<Loaded> {
        let path = self.path();
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Loaded::default());
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("reading {}", path.display()));
            }
        };
        let value: Option<serde_json::Value> =
            serde_json::from_slice(&text).ok();
        let version = value
            .as_ref()
            .and_then(|value| value.get("version"))
            .and_then(serde_json::Value::as_u64);
        if version.is_some_and(|version| version > u64::from(VERSION)) {
            bail!(
                "A newer Zoi wrote the record of what `zoi home` did ({}): \
                 update Zoi to go on",
                path.display()
            );
        }
        if let Some(record) = value.and_then(|v| serde_json::from_value(v).ok())
        {
            return Ok(Loaded {
                record,
                warnings: Vec::new()
            });
        }
        let kept = if set_aside {
            zoi_core::atomic::set_aside(&path)
                .with_context(|| format!("renaming {}", path.display()))?
        } else {
            None
        };
        Ok(Loaded {
            record: Record::default(),
            warnings: vec![format!(
                "The record of what `zoi home` did is damaged, so nothing of \
                 it is removed{}.",
                kept.map(|kept| format!("; it is kept as {}", kept.display()))
                    .unwrap_or_default()
            )]
        })
    }

    /// Writes the record, whole or not at all.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be written.
    pub fn save(&self, record: &Record) -> Result<()> {
        self.make_dir()?;
        let record = Record {
            version: VERSION,
            ..record.clone()
        };
        zoi_core::atomic::write(
            &self.path(),
            serde_json::to_string_pretty(&record)?,
            0o600
        )
    }

    /// Makes the folder, for its owner only.
    fn make_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .and_then(|()| zoi_core::utils::set_mode(&self.dir, 0o700))
            .with_context(|| format!("making {}", self.dir.display()))
    }
}

/// Reading what was written, and what cannot be read.
#[cfg(test)]
mod tests {
    use super::*;

    /// An entry `by` a file.
    fn entry(by: &Path) -> Entry {
        Entry {
            state: State::Link {
                to: "/dots/zshrc".into()
            },
            earlier: None,
            pending: false,
            before: Some(Before::Backup("/h/.zshrc.zoi-bak".into())),
            dir: Some("/h".into()),
            by: by.to_path_buf()
        }
    }

    #[test]
    fn a_record_is_read_as_it_was_written() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = Store::at(dir.path().join("home"));
        assert_eq!(store.load(true).expect("none").record, Record::default());
        let record = Record {
            version: VERSION,
            file: Some("/dots/home.lua".into()),
            files: BTreeMap::from([(
                ".zshrc".to_string(),
                entry(Path::new("/dots/home.lua"))
            )]),
            ..Record::default()
        };
        store.save(&record).expect("saved");
        assert_eq!(store.load(true).expect("read").record, record);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| {
                fs::metadata(path).expect("stat").permissions().mode() & 0o777
            };
            assert_eq!(mode(&store.path()), 0o600);
            assert_eq!(mode(&dir.path().join("home")), 0o700);
        }
    }

    #[test]
    fn what_cannot_be_read_is_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = Store::at(dir.path().to_path_buf());
        fs::write(store.path(), "{\"version\": 1, \"files\": 3}")
            .expect("write");
        // A preview changes nothing.
        let loaded = store.load(false).expect("damaged");
        assert_eq!(loaded.warnings.len(), 1);
        assert!(store.path().exists());
        let loaded = store.load(true).expect("damaged");
        assert_eq!(loaded.record, Record::default());
        assert!(!store.path().exists());
        assert!(dir.path().join("applied.json.old").exists());

        fs::write(store.path(), "{\"version\": 2}").expect("write");
        let error = store.load(true).expect_err("newer").to_string();
        assert!(error.contains("update Zoi"), "{error}");
        assert!(store.path().exists());
    }

    #[test]
    fn a_file_takes_over_from_one_that_is_gone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let real = dir.path().canonicalize().expect("real path");
        let (here, there, gone) = (
            real.join("home.lua"),
            real.join("work.lua"),
            real.join("old/home.lua")
        );
        fs::write(&here, "").expect("write");
        fs::write(&there, "").expect("write");
        let listing = |package: &str| HomeConfig {
            packages: vec![package.to_string()],
            ..HomeConfig::default()
        };
        let mut record = Record {
            configs: BTreeMap::from([
                (here.clone(), listing("a")),
                (there.clone(), listing("b")),
                (gone.clone(), listing("c"))
            ]),
            files: BTreeMap::from([
                ("mine".to_string(), entry(&here)),
                ("theirs".to_string(), entry(&there)),
                ("nobodys".to_string(), entry(&gone))
            ]),
            ..Record::default()
        };
        record.take_over(&here);
        let by = |key: &str| record.files.get(key).map(|e| e.by.clone());
        assert_eq!(by("mine"), Some(here.clone()));
        assert_eq!(by("theirs"), Some(there.clone()));
        assert_eq!(by("nobodys"), Some(here.clone()));
        let own = record.configs.get(&here).expect("its configuration");
        assert_eq!(own.packages, ["a", "c"]);
        assert_eq!(record.others(&here).count(), 1);
    }
}
