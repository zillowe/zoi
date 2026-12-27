//! The applies that are kept, to go back to one.
//!
//! Each has what the file declared, its text, and the content of the files
//! it copied from, which may be gone from a repository later. Secrets are
//! still encrypted in all of them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::HomeConfig;
use super::dotfile::Dotfile;
use super::files::hash;
use super::record::Store;
use crate::plan::{Kind, Plan};

/// How many are kept.
const KEPT: usize = 20;

/// The largest source whose content is kept.
const MAX_BLOB: u64 = 1024 * 1024;

/// The file that says what a generation is, which is written last.
const ABOUT: &str = "generation.json";

/// The file with what was declared.
const CONFIG: &str = "home.json";

/// The text of the `home.lua`.
const SOURCE: &str = "home.lua";

/// An apply that is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Generation {
    /// Its number.
    pub id: u32,
    /// When it was.
    pub created_at: Timestamp,
    /// The file that was applied.
    pub file: PathBuf,
    /// What it changed since the one before, in words.
    #[serde(default)]
    pub changes: Vec<String>,
    /// The generation it went back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_to: Option<u32>,
    /// The hash of the content each copied dotfile came from.
    #[serde(default)]
    pub sources: BTreeMap<String, String>
}

/// The path of the file the dotfile `target` is made from, when it is
/// neither a link nor written in `home.lua`.
fn copied_from(
    home: &Path,
    target: &str,
    dotfile: &Dotfile
) -> Option<PathBuf> {
    let Dotfile::Table(table) = dotfile else {
        return None;
    };
    if dotfile.link().is_some() {
        return None;
    }
    let source = crate::secret::decrypt_secret(table.source.as_ref()?).ok()?;
    let target = home.join(target);
    Some(
        target
            .parent()
            .unwrap_or(home)
            .join(zoi_core::utils::expand_tilde(source))
    )
}

/// The generations of this user.
#[derive(Debug, Clone)]
pub struct Generations {
    /// The folder with one folder for each.
    dir: PathBuf,
    /// The folder with the content of copied files, by its hash.
    blobs: PathBuf
}

impl Generations {
    /// Those next to the record in `store`.
    #[must_use]
    pub fn of(store: &Store) -> Self {
        Self {
            dir: store.dir().join("generations"),
            blobs: store.dir().join("blobs")
        }
    }

    /// The numbers of all there are, also of unfinished ones.
    fn ids(&self) -> Result<BTreeSet<u32>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(BTreeSet::new());
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("reading {}", self.dir.display())
                });
            }
        };
        let mut ids = BTreeSet::new();
        for entry in entries {
            ids.extend(
                entry?
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse::<u32>().ok())
            );
        }
        Ok(ids)
    }

    /// Where the file `name` of the generation `id` is.
    fn path(&self, id: u32, name: &str) -> PathBuf {
        self.dir.join(id.to_string()).join(name)
    }

    /// All of them, the oldest first. One that is not whole is left out.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder they are in cannot be read.
    pub fn list(&self) -> Result<Vec<Generation>> {
        let ids = self.ids()?;
        Ok(ids
            .into_iter()
            .filter_map(|id| self.read(id).ok())
            .collect())
    }

    /// The generation `id`.
    ///
    /// # Errors
    ///
    /// Returns an error if there is none, or if it cannot be read.
    pub fn read(&self, id: u32) -> Result<Generation> {
        let path = self.path(id, ABOUT);
        let text = fs::read(&path).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                anyhow!(
                    "There is no generation {id}: `zoi home generations` \
                     lists them"
                )
            } else {
                anyhow!("reading {}: {e}", path.display())
            }
        })?;
        serde_json::from_slice(&text)
            .with_context(|| format!("{} is damaged", path.display()))
    }

    /// What the generation `id` declared.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read.
    pub fn config(&self, id: u32) -> Result<HomeConfig> {
        let path = self.path(id, CONFIG);
        let text = fs::read(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&text)
            .with_context(|| format!("{} is damaged", path.display()))
    }

    /// What the generation `id` declared, to be applied again: a file whose
    /// source is another now comes from what was kept of it.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read.
    pub fn config_to_apply(&self, id: u32, home: &Path) -> Result<HomeConfig> {
        let sources = self.read(id)?.sources;
        let mut config = self.config(id)?;
        for (target, dotfile) in &mut config.dotfiles {
            let Some(kept) = sources.get(target) else {
                continue;
            };
            let blob = self.blob(kept);
            let is_same = copied_from(home, target, dotfile)
                .and_then(|source| fs::read(source).ok())
                .is_some_and(|content| hash(&content) == *kept);
            if let Dotfile::Table(table) = dotfile
                && !is_same
                && blob.exists()
            {
                table.source = Some(blob.to_string_lossy().into_owned());
                table.copy = true;
            }
        }
        Ok(config)
    }

    /// Where the content with this hash is.
    fn blob(&self, hash: &str) -> PathBuf {
        self.blobs.join(hash.replace(':', "-"))
    }

    /// The hash of the content of each file `config` copies, which is kept.
    fn keep_sources(
        &self,
        home: &Path,
        config: &HomeConfig
    ) -> Result<BTreeMap<String, String>> {
        let mut sources = BTreeMap::new();
        for (target, dotfile) in &config.dotfiles {
            let Some(source) = copied_from(home, target, dotfile) else {
                continue;
            };
            let small = fs::metadata(&source)
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_BLOB);
            if !small {
                continue;
            }
            let Ok(content) = fs::read(&source) else {
                continue;
            };
            let hash = hash(&content);
            let blob = self.blob(&hash);
            if !blob.exists() {
                zoi_core::atomic::write(&blob, content, 0o600)?;
            }
            sources.insert(target.clone(), hash);
        }
        Ok(sources)
    }

    /// Keeps the apply of `config`, which `file` with the text `source`
    /// declared, unless it is what the last one was. Returns its number.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be written.
    pub fn add(
        &self,
        home: &Path,
        file: &Path,
        config: &HomeConfig,
        source: &str,
        back_to: Option<u32>
    ) -> Result<Option<u32>> {
        let sources = self.keep_sources(home, config)?;
        let last = self.list()?.pop();
        // Of the same file: another one is no change of this one.
        let before = self
            .last_of(file)?
            .and_then(|generation| self.config(generation.id).ok())
            .unwrap_or_default();
        if let Some(last) = &last
            && last.file == file
            && last.sources == sources
            && before == *config
        {
            return Ok(None);
        }
        let mut changes = Vec::new();
        for section in Plan::between_homes(&before, config).sections {
            changes.extend(
                section
                    .changes
                    .iter()
                    .filter(|change| change.kind != Kind::Note)
                    .map(|change| {
                        format!("{} {}", change.kind.sign(), change.text)
                    })
            );
        }
        if let Some(last) = &last {
            changes.extend(
                sources
                    .iter()
                    .filter(|(target, hash)| {
                        last.file == file
                            && last
                                .sources
                                .get(*target)
                                .is_some_and(|old| old != *hash)
                    })
                    .map(|(target, _)| format!("~ {target}: other content"))
            );
        }
        let id = self.ids()?.last().copied().unwrap_or_default() + 1;
        let generation = Generation {
            id,
            created_at: Timestamp::now(),
            file: file.to_path_buf(),
            changes,
            back_to,
            sources
        };
        let write = |name: &str, text: &str| {
            zoi_core::atomic::write(&self.path(id, name), text, 0o600)
        };
        write(CONFIG, &serde_json::to_string_pretty(config)?)?;
        write(SOURCE, source)?;
        // Last: without it, the others are not a generation.
        write(ABOUT, &serde_json::to_string_pretty(&generation)?)?;
        self.prune()?;
        Ok(Some(id))
    }

    /// The text of the `home.lua` of the generation `id`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read.
    pub fn source(&self, id: u32) -> Result<String> {
        let path = self.path(id, SOURCE);
        fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))
    }

    /// The newest of `file`.
    fn last_of(&self, file: &Path) -> Result<Option<Generation>> {
        Ok(self.list()?.into_iter().rfind(|g| g.file == file))
    }

    /// The one before the newest, of the same file.
    ///
    /// # Errors
    ///
    /// Returns an error if there is none.
    pub fn before_last(&self) -> Result<u32> {
        let mut all = self.list()?;
        let Some(last) = all.pop() else {
            bail!("`home.lua` was not applied yet");
        };
        all.iter()
            .rfind(|generation| generation.file == last.file)
            .map(|generation| generation.id)
            .ok_or_else(|| anyhow!("There is no generation before {}", last.id))
    }

    /// Removes the oldest but [`KEPT`], and the content only they had.
    fn prune(&self) -> Result<()> {
        let ids = self.ids()?;
        for id in ids.iter().rev().skip(KEPT) {
            // What it is goes first: the rest is not a generation then.
            let _ = fs::remove_file(self.path(*id, ABOUT));
            let _ = fs::remove_dir_all(self.dir.join(id.to_string()));
        }
        let used: BTreeSet<PathBuf> = self
            .list()?
            .iter()
            .flat_map(|generation| generation.sources.values())
            .map(|hash| self.blob(hash))
            .collect();
        for blob in fs::read_dir(&self.blobs).into_iter().flatten().flatten() {
            if !used.contains(&blob.path()) {
                let _ = fs::remove_file(blob.path());
            }
        }
        Ok(())
    }
}

/// What is kept, and for how long.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::parse_home_lua_at;

    #[test]
    fn only_changes_are_kept_and_not_for_ever() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path();
        let file = home.join("home.lua");
        let all = Generations::of(&Store::at(home.join("state")));
        assert!(all.before_last().is_err());
        fs::write(home.join("source"), "0").expect("write");
        let source =
            "dotfiles({ a = { source = 'source', copy = true } })".to_string();
        let config = parse_home_lua_at(&source, &file).expect("home.lua");
        let add = || {
            all.add(home, &file, &config, &source, None)
                .expect("written")
        };
        assert_eq!(add(), Some(1));
        assert_eq!(add(), None);
        for n in 1..25 {
            fs::write(home.join("source"), n.to_string()).expect("write");
            assert_eq!(add(), Some(n + 1));
        }
        let list = all.list().expect("list");
        assert_eq!(list.len(), KEPT);
        assert_eq!(list.first().map(|g| g.id), Some(6));
        assert_eq!(fs::read_dir(&all.blobs).expect("blobs").count(), KEPT);
        assert_eq!(all.before_last().expect("one"), 24);
        assert_eq!(list.last().expect("one").changes, ["~ a: other content"]);
        assert_eq!(all.source(24).expect("text"), source);

        // The content of then, although the source has another now.
        let old = all.config_to_apply(10, home).expect("a configuration");
        let Some(Dotfile::Table(table)) = old.dotfiles.get("a") else {
            panic!("{old:?}");
        };
        let kept = table.source.as_ref().expect("a source");
        assert_eq!(fs::read_to_string(kept).expect("kept"), "9");
        assert_eq!(all.config_to_apply(25, home).expect("same"), config);

        // One that is not whole is not one, and its number is not reused.
        fs::remove_file(all.path(25, ABOUT)).expect("rm");
        assert_eq!(all.list().expect("list").len(), KEPT - 1);
        assert!(all.read(25).is_err());
        assert_eq!(add(), Some(26));
    }
}
