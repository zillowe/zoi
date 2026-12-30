//! What installing a package changes, written down before it changes it.
//!
//! A [`Journal`] lists the files an install creates and replaces and what
//! happens to the package's directory in the store. It is on the disk before
//! the first change, in `.zoi-journal` in the store, and goes once the
//! package's manifest is written. If the install fails, its changes are undone
//! from it. If Zoi is killed or the power goes, the journal is left, and the
//! next Zoi that installs into this store, or [`recover`], undoes them.
//!
//! Undoing removes and moves files, so a journal must be one Zoi wrote for
//! this user. The store of a project comes with its checkout, and anybody can
//! have put files there: the journals of a project are in the user's state
//! directory instead, by the project's real path, and nothing in the project
//! is read as one. [`recover`] also takes only journals of the user it runs
//! as, and changes only what is in the places of the scope (`Bounds`).
//!
//! While [`keep_files`] is in use, the file of a package that is installed is
//! used again for the next one: making one and syncing its directory takes
//! longer than adding to it. Only the changes after the last [`Line::Done`]
//! count then.
//!
//! The process that places the files writes it, so for a system package
//! installed through sudo that is root's helper. It holds a lock on its
//! journal, which tells one that is in use from one that was left.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zoi_core::types::Scope;
use zoi_core::{project_trust, transaction_log, utils};
use zoi_resolver::local;

/// The directory of the journals in a store.
const DIR: &str = ".zoi-journal";

/// The directory of the journals of projects, in the user's state directory.
const PROJECTS_DIR: &str = "project-journals";

/// The extension of a journal. One that is not complete yet has none.
const EXTENSION: &str = "jsonl";

/// The start of the name of a journal that is not complete yet.
const NEW: &str = ".new-";

/// The directory with the replaced files in [`StoreChange::holder`].
pub(crate) const PREVIOUS: &str = "previous";

/// The start of the name of the directory an install unpacks into, next to
/// the versions of its package.
pub(crate) const STAGING_PREFIX: &str = ".tmp-install-";

/// The start of the name of a [`StoreChange::holder`], also there.
pub(crate) const HOLDER_PREFIX: &str = ".tmp-previous-";

/// The start and the end of the name of a [`Replaced::saved`].
const SAVED: (&str, &str) = (".zoi-old-", ".tmp");

/// One line of a journal.
#[derive(Serialize, Deserialize)]
enum Line {
    /// The install is about to change these.
    Changes(Changes),
    /// The changes so far stay, or were all undone: only the copies are left
    /// to remove. What follows is of another install.
    Done
}

/// A file that is replaced.
#[derive(Serialize, Deserialize)]
struct Replaced {
    /// The file.
    path: PathBuf,
    /// The hard link to what was there. It is made after this is written, and
    /// not at all on a filesystem without hard links.
    saved: PathBuf
}

/// A directory that gets another mode or owner.
#[derive(Serialize, Deserialize)]
struct Chmod {
    /// The directory.
    path: PathBuf,
    /// Its mode before.
    mode: u32,
    /// The user it belonged to.
    uid: u32,
    /// The group it belonged to.
    gid: u32
}

impl Chmod {
    /// Gives the directory its former owner and mode. Nothing is done when
    /// something else is there now.
    ///
    /// # Errors
    ///
    /// Returns an error if they cannot be changed.
    #[cfg_attr(
        not(unix),
        allow(clippy::unnecessary_wraps, clippy::unused_self)
    )]
    fn undo(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            let Ok(meta) = fs::symlink_metadata(&self.path) else {
                return Ok(());
            };
            if !meta.is_dir() {
                return Ok(());
            }
            if (meta.uid(), meta.gid()) != (self.uid, self.gid) {
                std::os::unix::fs::lchown(
                    &self.path,
                    Some(self.uid),
                    Some(self.gid)
                )?;
            }
            fs::set_permissions(
                &self.path,
                fs::Permissions::from_mode(self.mode)
            )?;
        }
        Ok(())
    }
}

/// What an install changes.
#[derive(Default, Serialize, Deserialize)]
struct Changes {
    /// The process that makes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    /// Files and links that did not exist before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    created: Vec<PathBuf>,
    /// Files and links that did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replaced: Vec<Replaced>,
    /// Directories that did not exist before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    created_dirs: Vec<PathBuf>,
    /// Directories that get another mode or owner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    chmods: Vec<Chmod>,
    /// The change to the package's directory in the store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store: Option<Box<StoreChange>>
}

/// The files merged into a version directory that sub-packages share, relative
/// to it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Merged {
    /// Files and links that are put in place, from the staging directory or
    /// (the manifest) by the installer.
    pub(crate) added: Vec<PathBuf>,
    /// Directories that are created, parents first.
    pub(crate) created: Vec<PathBuf>
}

/// How an install changes the package's directory in the store.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoreChange {
    /// The directory of the build that is installed.
    pub(crate) version_dir: PathBuf,
    /// The directory its files are moved from.
    pub(crate) staging: PathBuf,
    /// The version `latest` led to, if it was there.
    pub(crate) latest: Option<String>,
    /// Whether `version_dir` did not exist before.
    pub(crate) fresh: bool,
    /// Where what was in `version_dir` is moved to, in [`PREVIOUS`].
    pub(crate) holder: Option<PathBuf>,
    /// The files merged into `version_dir`. `None` when it is replaced as a
    /// whole.
    pub(crate) merged: Option<Merged>
}

/// The start of the temporary names process `pid` writes files under, before
/// they are renamed into place. If it is killed, [`recover`] knows them by it.
pub(crate) fn temp_prefix(pid: u32) -> String {
    format!(".zoi-{pid}-")
}

/// Whether there is something at `path`, also a link that leads nowhere.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `result`, where it is fine if nothing was there.
fn unless_missing(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        other => other
    }
}

/// Moves the file `from` to `to`, whose directory may be missing.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(from, to)
        .with_context(|| format!("Failed to restore {}", to.display()))
}

/// The version the `latest` link in `package_dir` leads to.
pub(crate) fn latest_version(package_dir: &Path) -> Option<String> {
    let target = fs::read_link(package_dir.join("latest")).ok()?;
    Some(target.file_name()?.to_str()?.to_string())
}

impl StoreChange {
    /// Puts the package's directory back as it was. Doing it again changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be moved or removed.
    fn undo(&self) -> Result<()> {
        let previous = self
            .holder
            .as_ref()
            .map(|holder| holder.join(PREVIOUS))
            .filter(|previous| exists(previous));
        if let Some(merged) = &self.merged {
            self.unmerge(merged, previous.as_deref())?;
        } else if self.fresh {
            // Still staged: it was not moved there yet.
            if !exists(&self.staging) {
                unless_missing(fs::remove_dir_all(&self.version_dir))?;
            }
        } else if let Some(previous) = previous {
            unless_missing(fs::remove_dir_all(&self.version_dir))?;
            move_file(&previous, &self.version_dir)?;
        }

        let Some(package_dir) = self.version_dir.parent() else {
            return Ok(());
        };
        let link = package_dir.join("latest");
        match &self.latest {
            Some(version) => {
                if latest_version(package_dir).as_ref() != Some(version)
                    && package_dir.join(version).is_dir()
                {
                    utils::link_latest(package_dir, version)?;
                }
            }
            None if link.is_symlink() => {
                fs::remove_file(&link).or_else(|_| fs::remove_dir(&link))?;
            }
            None => {}
        }
        local::forget_installed(package_dir);
        Ok(())
    }

    /// Takes the files of `merged` out of the version directory, and puts
    /// those in `previous` back.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be moved.
    fn unmerge(&self, merged: &Merged, previous: Option<&Path>) -> Result<()> {
        for file in &merged.added {
            let placed = self.version_dir.join(file);
            let staged = self.staging.join(file);
            // Still staged: what is in the version directory is not the new
            // file. That is also why it is moved back and not removed.
            if !exists(&staged) && exists(&placed) {
                move_file(&placed, &staged)?;
            }
        }
        if let Some(previous) = previous {
            for entry in WalkDir::new(previous).min_depth(1) {
                let entry = entry?;
                if entry.file_type().is_dir() {
                    continue;
                }
                let file = entry.path().strip_prefix(previous)?;
                move_file(entry.path(), &self.version_dir.join(file))?;
            }
        }
        // One that another sub-package uses is not empty and stays.
        for dir in merged.created.iter().rev() {
            let _ = fs::remove_dir(self.version_dir.join(dir));
        }
        let has_manifest = || {
            fs::read_dir(&self.version_dir).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| local::is_store_manifest(&entry.path()))
            })
        };
        if self.fresh && !has_manifest() {
            unless_missing(fs::remove_dir_all(&self.version_dir))?;
        }
        Ok(())
    }
}

impl Changes {
    /// Adds `more`, made after these.
    fn extend(&mut self, more: Self) {
        self.created.extend(more.created);
        self.replaced.extend(more.replaced);
        self.created_dirs.extend(more.created_dirs);
        self.chmods.extend(more.chmods);
        self.store = more.store.or_else(|| self.store.take());
        self.pid = more.pid.or(self.pid);
    }

    /// Removes the files the install, which was killed, had written but not
    /// yet renamed into place.
    fn remove_temporary(&self) {
        let Some(pid) = self.pid.filter(|pid| *pid != std::process::id())
        else {
            return;
        };
        let prefix = temp_prefix(pid);
        let dirs: HashSet<&Path> = self
            .created
            .iter()
            .chain(self.replaced.iter().map(|replaced| &replaced.path))
            .filter_map(|path| path.parent())
            .collect();
        for entry in dirs
            .into_iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flat_map(Iterator::flatten)
        {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Undoes them all. What cannot be undone does not keep the rest from
    /// being undone.
    ///
    /// # Errors
    ///
    /// Returns the first error.
    fn undo(&self) -> Result<()> {
        let mut result =
            self.store.as_deref().map_or(Ok(()), StoreChange::undo);
        let mut note = |path: &Path, done: std::io::Result<()>| {
            if let Err(e) = done
                && result.is_ok()
            {
                result =
                    Err(anyhow!("Failed to restore {}: {e}", path.display()));
            }
        };
        for path in self.created.iter().rev() {
            note(path, unless_missing(fs::remove_file(path)));
        }
        for Replaced { path, saved } in self.replaced.iter().rev() {
            if exists(saved) {
                note(path, fs::rename(saved, path));
            }
        }
        for chmod in self.chmods.iter().rev() {
            note(&chmod.path, chmod.undo());
        }
        // The deepest first. One that is not empty is used by now.
        let mut dirs: Vec<&PathBuf> = self.created_dirs.iter().collect();
        dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
        for dir in dirs {
            let _ = fs::remove_dir(dir);
        }
        result
    }

    /// Whether something is left to remove once they stay or are undone, and
    /// undoing them after that would go wrong.
    fn keeps_copies(&self) -> bool {
        !self.replaced.is_empty()
            || self.store.as_ref().is_some_and(|store| {
                store.holder.is_some() || store.merged.is_some()
            })
    }

    /// Removes the copies of what was replaced, and what is left staged.
    fn remove_copies(&self) {
        for Replaced { saved, .. } in &self.replaced {
            // Also after an undo: renaming one of two links to the same file
            // over the other leaves both.
            let _ = fs::remove_file(saved);
        }
        let Some(store) = &self.store else {
            return;
        };
        let _ = fs::remove_dir_all(&store.staging);
        if let Some(holder) = &store.holder {
            let _ = fs::remove_dir_all(holder);
        }
        if let Some(package_dir) = store.version_dir.parent() {
            // Only when it is empty.
            let _ = fs::remove_dir(package_dir);
        }
    }

    /// The build they install, for messages.
    fn label(&self) -> String {
        let name = |path: Option<&Path>| {
            path.and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
        };
        let Some(store) = &self.store else {
            return "a package".to_string();
        };
        let version = name(Some(&store.version_dir)).unwrap_or_default();
        let package = name(store.version_dir.parent()).unwrap_or_default();
        // `<id>-<name>`, as the store names it.
        let package = package
            .split_once('-')
            .map_or(package.as_str(), |(_, name)| name);
        format!("{package} {version}")
    }
}

/// Where an install into a scope changes files.
struct Bounds {
    /// The store.
    store: PathBuf,
    /// The directories its other files are below.
    roots: Vec<PathBuf>,
    /// The project, in project scope. Links in it are not followed.
    project: Option<PathBuf>
}

/// Whether `path` is a plain relative path: it stays below where it is put.
fn is_plain(path: &Path) -> bool {
    path.components().next().is_some()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// Whether `path` is in the directory `dir` itself, with a name that starts
/// with `prefix`.
fn is_named(path: &Path, dir: &Path, prefix: &str) -> bool {
    path.parent() == Some(dir)
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
}

impl Bounds {
    /// Those of `scope`.
    ///
    /// # Errors
    ///
    /// Returns an error if the location of the store cannot be determined.
    fn of(scope: Scope) -> Result<Self> {
        let store = local::get_store_base_dir(scope)?;
        let mut roots = Vec::new();
        let mut project = None;
        match scope {
            Scope::System => {
                roots.push(zoi_core::sysroot::apply_sysroot("/"));
                roots.push(utils::get_system_data_dir());
            }
            Scope::User => {
                // With what is next to Zoi's: the shells' completions.
                let data = utils::get_user_data_dir()?;
                roots.extend(data.parent().map(Path::to_path_buf));
                roots.push(utils::get_user_bin_dir()?);
                roots.extend(utils::get_target_user_home());
            }
            Scope::Project => {
                let dir = zoi_core::utils::current_dir()?;
                roots.push(dir.clone());
                roots.extend(utils::get_target_user_home());
                project = Some(dir);
            }
        }
        Ok(Self {
            store,
            roots,
            project
        })
    }

    /// Whether an install can have changed the file or directory `path`.
    fn has(&self, path: &Path) -> bool {
        if !path.has_root()
            || path.components().any(|part| part == Component::ParentDir)
            || !self
                .roots
                .iter()
                .any(|root| path.strip_prefix(root).is_ok_and(is_plain))
        {
            return false;
        }
        self.is_not_linked(path.parent().unwrap_or(path))
    }

    /// Whether the directory `dir`, if it is in the project, is really there.
    fn is_not_linked(&self, dir: &Path) -> bool {
        self.project.as_ref().is_none_or(|project| {
            !dir.starts_with(project) || !utils::has_link_below(project, dir)
        })
    }

    /// Whether `change` is one of a package in the store.
    fn has_store_change(&self, change: &StoreChange) -> bool {
        let Some(package_dir) = change.version_dir.parent() else {
            return false;
        };
        let is_dir_name = |path: &Path| {
            path.file_name().is_some_and(|name| {
                !name.to_string_lossy().starts_with('.') && name != "latest"
            })
        };
        package_dir.parent() == Some(self.store.as_path())
            && is_dir_name(package_dir)
            && is_dir_name(&change.version_dir)
            && self.is_not_linked(&change.version_dir)
            && is_named(&change.staging, package_dir, STAGING_PREFIX)
            && change.holder.as_ref().is_none_or(|holder| {
                is_named(holder, package_dir, HOLDER_PREFIX)
            })
            && change.latest.as_ref().is_none_or(|version| {
                utils::validate_path_component(version).is_ok()
            })
            && change.merged.as_ref().is_none_or(|merged| {
                merged.added.iter().chain(&merged.created).all(|path| {
                    let placed = change.version_dir.join(path);
                    is_plain(path)
                        && self.is_not_linked(
                            placed.parent().unwrap_or(&change.version_dir)
                        )
                })
            })
    }

    /// Takes everything out of `changes` that is somewhere else, and returns
    /// it.
    fn confine(&self, changes: &mut Changes) -> Vec<PathBuf> {
        let mut outside = Vec::new();
        for paths in [&mut changes.created, &mut changes.created_dirs] {
            outside.extend(paths.extract_if(.., |path| !self.has(path)));
        }
        outside.extend(
            changes
                .chmods
                .extract_if(.., |chmod| !self.has(&chmod.path))
                .map(|chmod| chmod.path)
        );
        let (start, end) = SAVED;
        outside.extend(
            changes
                .replaced
                .extract_if(.., |Replaced { path, saved }| {
                    !self.has(path)
                        || path.parent().is_none_or(|dir| {
                            !is_named(saved, dir, start)
                                || !saved.to_string_lossy().ends_with(end)
                        })
                })
                .map(|replaced| replaced.path)
        );
        if let Some(change) = changes
            .store
            .take_if(|change| !self.has_store_change(change))
        {
            outside.push(change.version_dir);
        }
        outside
    }
}

/// The changes of the install of one package. Dropped without
/// [`Journal::commit`], they are undone.
///
/// The default one is not written to the disk.
#[derive(Default)]
pub struct Journal {
    /// Where it is written, from the first change on.
    place: Option<Place>,
    /// Where its file goes afterwards, for the next install.
    pool: Option<&'static KeptFiles>,
    /// Its file, locked, once there is one.
    file: Option<(PathBuf, File)>,
    /// The changes so far.
    changes: Changes,
    /// Every path in them: only the state before the install counts.
    seen: HashSet<PathBuf>,
    /// Whether they stay, or an undo was tried.
    settled: bool,
    /// See [`Self::others_follow`].
    are_others_to_follow: bool
}

impl Journal {
    /// A journal in the store of `scope`. What an install that was killed
    /// left there is undone first.
    ///
    /// # Errors
    ///
    /// Returns an error if the location of the store cannot be determined.
    pub fn open(scope: Scope) -> Result<Self> {
        if let Err(e) = recover(scope) {
            eprintln!("{} {e:#}", "Warning:".yellow());
        }
        let mut journal = Self::written_in(Place::of(scope)?);
        journal.pool = Some(&KEPT);
        Ok(journal)
    }

    /// A journal written in `place`.
    fn written_in(place: Place) -> Self {
        Self {
            place: Some(place),
            pool: None,
            file: None,
            changes: Changes::default(),
            seen: HashSet::new(),
            settled: false,
            are_others_to_follow: false
        }
    }

    /// Notes that other sub-packages may put their files into the same
    /// directory of the store once this one is installed. Undoing this one
    /// after that would remove theirs, so its end has to be on the disk.
    pub(crate) fn others_follow(&mut self) {
        self.are_others_to_follow = true;
    }

    /// Writes that the install is about to write `files` and create `dirs`,
    /// and keeps a hard link to each file that is replaced. All at once is
    /// one write to the disk.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written. Nothing may be
    /// changed then.
    pub(crate) fn plan(
        &mut self,
        files: &[PathBuf],
        dirs: &[PathBuf]
    ) -> Result<()> {
        self.plan_with(files, dirs, None)
    }

    /// [`Self::plan`] and, with `store`, [`Self::store`] in one.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written. Nothing may be
    /// changed then.
    pub(crate) fn plan_with(
        &mut self,
        files: &[PathBuf],
        dirs: &[PathBuf],
        store: Option<StoreChange>
    ) -> Result<()> {
        let mut changes = Changes {
            store: store.map(Box::new),
            ..Changes::default()
        };
        let above = files.iter().filter_map(|file| file.parent());
        for dir in dirs.iter().map(PathBuf::as_path).chain(above) {
            for dir in dir.ancestors() {
                if dir.as_os_str().is_empty()
                    || exists(dir)
                    || !self.seen.insert(dir.to_path_buf())
                {
                    break;
                }
                changes.created_dirs.push(dir.to_path_buf());
            }
        }
        for file in files {
            if !self.seen.insert(file.clone()) {
                continue;
            }
            match fs::symlink_metadata(file) {
                Err(_) => changes.created.push(file.clone()),
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => changes.replaced.push(Replaced {
                    path: file.clone(),
                    saved: file.with_file_name(saved_name())
                })
            }
        }
        if changes.created.is_empty()
            && changes.replaced.is_empty()
            && changes.created_dirs.is_empty()
            && changes.store.is_none()
        {
            return Ok(());
        }
        let first = self.changes.replaced.len();
        self.record(changes)?;
        for Replaced { path, saved } in self.changes.replaced.iter().skip(first)
        {
            // On a filesystem without hard links nothing is kept.
            let _ = fs::hard_link(path, saved);
        }
        Ok(())
    }

    /// [`Self::plan`] for one file.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written.
    pub(crate) fn before_write(&mut self, file: &Path) -> Result<()> {
        if self.seen.contains(file) {
            return Ok(());
        }
        self.plan(&[file.to_path_buf()], &[])
    }

    /// Writes that the directory `dir`, which is as `now` says, is about to
    /// get another mode or owner.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written.
    #[cfg_attr(
        not(unix),
        allow(
            clippy::unnecessary_wraps,
            clippy::unused_self,
            unused_variables
        )
    )]
    pub(crate) fn before_chmod(
        &mut self,
        dir: &Path,
        now: &fs::Metadata
    ) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            self.record(Changes {
                chmods: vec![Chmod {
                    path: dir.to_path_buf(),
                    mode: now.mode() & 0o7777,
                    uid: now.uid(),
                    gid: now.gid()
                }],
                ..Changes::default()
            })?;
        }
        Ok(())
    }

    /// Writes how the package's directory in the store is about to change.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written.
    pub(crate) fn store(&mut self, change: StoreChange) -> Result<()> {
        if self.changes.store.as_deref() == Some(&change) {
            return Ok(());
        }
        self.record(Changes {
            store: Some(Box::new(change)),
            ..Changes::default()
        })
    }

    /// Keeps every change: the package is installed.
    pub fn commit(&mut self) {
        self.settled = true;
        match self.pool.filter(|pool| pool.lock_kept().users > 0) {
            Some(pool) => self.finish_and_keep(pool),
            None => self.finish()
        }
    }

    /// Undoes every change.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be undone. The journal is kept then.
    fn undo(&mut self) -> Result<()> {
        self.settled = true;
        self.changes.undo()?;
        self.finish();
        Ok(())
    }

    /// Adds `changes` to the file, then to the list.
    fn record(&mut self, mut changes: Changes) -> Result<()> {
        changes.pid = Some(std::process::id());
        let line = Line::Changes(changes);
        self.append(&line)
            .context("Failed to write the install journal")?;
        if let Line::Changes(changes) = line {
            self.changes.extend(changes);
        }
        Ok(())
    }

    /// Adds `line` to the file and waits until it is on the disk. The first
    /// one creates the file.
    fn append(&mut self, line: &Line) -> Result<()> {
        if self.place.is_none() && self.file.is_none() {
            return Ok(());
        }
        let mut data = serde_json::to_vec(line)?;
        data.push(b'\n');
        if let Some((_, file)) = &mut self.file {
            file.write_all(&data)?;
            file.sync_data()?;
            return Ok(());
        }
        let Some(place) = &self.place else {
            return Ok(());
        };
        if let Some((path, mut file)) =
            self.pool.and_then(|pool| pool.take(place))
        {
            file.write_all(&data)?;
            file.sync_data()?;
            self.file = Some((path, file));
            return Ok(());
        }
        let Place { dir, prefix } = place;
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::Builder::new().prefix(NEW).tempfile_in(dir)?;
        // Locked before it gets the name `recover` looks for.
        temp.as_file().lock()?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        let name = temp
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.trim_start_matches(NEW).to_string())
            .ok_or_else(|| anyhow!("the temporary file has no name"))?;
        let path = dir.join(format!("{prefix}{name}.{EXTENSION}"));
        let file = temp.persist_noclobber(&path).map_err(|e| e.error)?;
        #[cfg(unix)]
        let _ = File::open(dir).and_then(|dir| dir.sync_all());
        self.file = Some((path, file));
        Ok(())
    }

    /// Removes the copies, and leaves the file for the next install.
    fn finish_and_keep(&mut self, pool: &KeptFiles) {
        let is_marked = if self.changes.keeps_copies()
            || self.are_others_to_follow
        {
            // As in [`Self::finish`].
            self.append(&Line::Done).is_ok()
        } else {
            // If a power loss takes it, this install is undone, as its whole
            // transaction is. What the next one adds brings it to the disk.
            self.note_done().is_ok()
        };
        if !is_marked {
            self.finish();
            return;
        }
        self.changes.remove_copies();
        if let (Some(place), Some((path, file))) =
            (&self.place, self.file.take())
            && let Some((path, file)) = pool.put(place, path, file)
        {
            self.file = Some((path, file));
            self.remove_file();
        }
    }

    /// Adds [`Line::Done`] without waiting for the disk.
    fn note_done(&mut self) -> Result<()> {
        if let Some((_, file)) = &mut self.file {
            let mut data = serde_json::to_vec(&Line::Done)?;
            data.push(b'\n');
            file.write_all(&data)?;
        }
        Ok(())
    }

    /// Removes the copies and the file.
    fn finish(&mut self) {
        // Without this line, a crash in here would undo changes whose copies
        // are gone. (Windows cannot remove a file that is open, so the lock
        // is gone a moment before the file.)
        let marked = if cfg!(windows)
            || self.changes.keeps_copies()
            || self.are_others_to_follow
        {
            self.append(&Line::Done).is_ok()
        } else {
            true
        };
        if !marked {
            self.remove_file();
        }
        self.changes.remove_copies();
        self.remove_file();
    }

    /// Removes the file, then releases its lock.
    fn remove_file(&mut self) {
        if let Some((path, file)) = self.file.take() {
            remove_journal(&path, file);
        }
    }
}

/// Removes the journal `file` at `path`, then releases its lock.
fn remove_journal(path: &Path, file: File) {
    if cfg!(windows) {
        drop(file);
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::remove_file(path);
        drop(file);
    }
}

/// The journals between two installs, whose changes are all settled.
static KEPT: KeptFiles = KeptFiles::new();

/// How long a journal gets before the next install begins a new one: all of it
/// is read after a crash.
const MAX_KEPT: u64 = 1024 * 1024;

/// See [`KEPT`].
struct KeptFiles(Mutex<Kept>);

/// What is kept.
struct Kept {
    /// How many [`KeepFiles`] there are.
    users: usize,
    /// The journals: their path and locked file.
    files: Vec<(PathBuf, File)>
}

impl KeptFiles {
    /// Keeps nothing yet.
    const fn new() -> Self {
        Self(Mutex::new(Kept {
            users: 0,
            files: Vec::new()
        }))
    }

    /// See [`keep_files`].
    fn keep(&'static self) -> KeepFiles {
        self.lock_kept().users += 1;
        KeepFiles(self)
    }

    /// What is kept, for this thread.
    fn lock_kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a journal that is written in `place`.
    fn take(&self, place: &Place) -> Option<(PathBuf, File)> {
        let mut kept = self.lock_kept();
        let index = kept
            .files
            .iter()
            .position(|(path, _)| is_named(path, &place.dir, &place.prefix))?;
        Some(kept.files.swap_remove(index))
    }

    /// Keeps the journal `file` at `path`, written in `place`. Returns it if it
    /// is not to be kept.
    fn put(
        &self,
        place: &Place,
        path: PathBuf,
        file: File
    ) -> Option<(PathBuf, File)> {
        let mut kept = self.lock_kept();
        let is_short = file.metadata().is_ok_and(|meta| meta.len() < MAX_KEPT);
        if kept.users == 0
            || !is_short
            || !is_named(&path, &place.dir, &place.prefix)
        {
            return Some((path, file));
        }
        kept.files.push((path, file));
        None
    }
}

/// While this is there, journals are used for one install after the other (see
/// [`keep_files`]).
#[must_use]
pub struct KeepFiles(&'static KeptFiles);

/// Uses the files of journals for one install after the other, until the last
/// one this returned is dropped. That has to happen before the transaction the
/// installs are in is finished: a journal that is still there is undone after a
/// power loss.
pub fn keep_files() -> KeepFiles {
    KEPT.keep()
}

impl Drop for KeepFiles {
    fn drop(&mut self) {
        let mut kept = self.0.lock_kept();
        kept.users = kept.users.saturating_sub(1);
        if kept.users == 0 {
            for (path, file) in kept.files.drain(..) {
                remove_journal(&path, file);
            }
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if !self.settled
            && let Err(e) = self.undo()
        {
            eprintln!(
                "{} Could not undo a failed install completely: {e:#}",
                "Warning:".yellow()
            );
        }
    }
}

/// A name for the hard link to a file that is replaced. No other install, and
/// none before a crash, uses it too.
fn saved_name() -> String {
    /// Counts the names this process made.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let (start, end) = SAVED;
    format!("{start}{nanos:x}-{}-{number}{end}", std::process::id())
}

/// Where the journals of a scope are.
struct Place {
    /// The directory.
    dir: PathBuf,
    /// The start of their names. Those of all projects are in one directory.
    prefix: String
}

impl Place {
    /// Where those of `scope` are.
    ///
    /// # Errors
    ///
    /// Returns an error if the location cannot be determined.
    fn of(scope: Scope) -> Result<Self> {
        if scope != Scope::Project {
            return Ok(Self {
                dir: local::get_store_base_dir(scope)?.join(DIR),
                prefix: String::new()
            });
        }
        let project = zoi_core::utils::current_dir()?.canonicalize()?;
        let hash =
            project_trust::content_hash(project.as_os_str().as_encoded_bytes());
        // 128 bits of it: the whole hash made the path longer than the 260
        // characters Windows allows.
        let hash = hash.trim_start_matches("sha512-");
        let hash = hash.get(..32).unwrap_or(hash);
        Ok(Self {
            dir: utils::get_user_state_dir()?.join(PROJECTS_DIR),
            prefix: format!("{hash}-")
        })
    }
}

/// The journals of `scope`, also those in use.
///
/// # Errors
///
/// Returns an error if the directory cannot be read.
fn journals(scope: Scope) -> Result<Vec<PathBuf>> {
    let Place { dir, prefix } = Place::of(scope)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read {}", dir.display()));
        }
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == EXTENSION)
                && is_named(path, &dir, &prefix)
        })
        .collect();
    found.sort();
    Ok(found)
}

/// Whether there is a journal of `scope`: of an install that is
/// running, or one [`recover`] has to undo.
#[must_use]
pub fn is_waiting(scope: Scope) -> bool {
    journals(scope).is_ok_and(|found| !found.is_empty())
}

/// Undoes what installs that were killed changed in `scope`. Those still
/// running are left alone. Changes system files, so for system scope it runs
/// as root.
///
/// Only what is in the places of the scope is changed. Anything else a
/// journal lists is left as it is and named in a warning.
///
/// # Errors
///
/// Returns an error if a journal cannot be read or a change cannot be undone.
/// The others are undone, and this one is tried again the next time.
pub fn recover(scope: Scope) -> Result<()> {
    let mut problems = Vec::new();
    let found = journals(scope)?;
    if found.is_empty() {
        return Ok(());
    }
    let bounds = Bounds::of(scope)?;
    for path in found {
        if let Err(e) = recover_one(&path, &bounds) {
            problems.push(format!("{e:#} ({})", path.display()));
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(anyhow!(
        "What an interrupted install changed could not be put back: {}",
        problems.join("; ")
    ))
}

/// Undoes the changes in the journal at `path` that are within `bounds`,
/// unless it is in use.
///
/// # Errors
///
/// Returns an error if it is somebody else's, cannot be read, or a change
/// cannot be undone.
fn recover_one(path: &Path, bounds: &Bounds) -> Result<()> {
    let mut file =
        match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into())
        };
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(fs::TryLockError::Error(e)) => return Err(e.into())
    }
    // Finished between the two.
    if !exists(path) {
        return Ok(());
    }
    // Nobody else may say what is removed.
    if !utils::is_own_file(&file.metadata()?) {
        return Err(anyhow!("the journal belongs to another user"));
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    let Parsed {
        mut settled,
        mut changes,
        done,
        length
    } = parse(&content)?;
    file.set_len(length)?;
    file.seek(SeekFrom::End(0))?;
    let label = changes.label();
    for left in bounds.confine(&mut changes) {
        eprintln!(
            "{} The interrupted install of {label} lists {}, which is not \
             where it installs files. It is left as it is.",
            "Warning:".yellow(),
            left.display()
        );
    }
    // Their copies were removed, but a power loss can bring them back.
    for changes in &mut settled {
        bounds.confine(changes);
        changes.remove_copies();
    }
    changes.remove_temporary();
    let mut journal = Journal {
        place: None,
        pool: None,
        file: Some((path.to_path_buf(), file)),
        changes,
        seen: HashSet::new(),
        settled: false,
        are_others_to_follow: false
    };
    if done {
        journal.commit();
        return Ok(());
    }
    eprintln!(
        "{} The install of {} was interrupted; putting back what it changed.",
        "::".bold().yellow(),
        label.cyan()
    );
    journal.undo()
}

/// What a journal says.
struct Parsed {
    /// The changes of the installs before the last one, which are settled.
    settled: Vec<Changes>,
    /// Those of the last one.
    changes: Changes,
    /// Whether they are settled too.
    done: bool,
    /// The length of its complete lines.
    length: u64
}

/// What the journal `content` says. A last line that was cut short is left
/// out: what it lists was not begun.
///
/// # Errors
///
/// Returns an error if another line is damaged.
fn parse(content: &[u8]) -> Result<Parsed> {
    let content = transaction_log::complete_lines(content);
    let mut parsed = Parsed {
        settled: Vec::new(),
        changes: Changes::default(),
        done: false,
        length: content.len() as u64
    };
    for line in content.split_inclusive(|byte| *byte == b'\n') {
        match serde_json::from_slice(line)? {
            Line::Changes(more) => {
                if std::mem::take(&mut parsed.done) {
                    parsed.settled.push(std::mem::take(&mut parsed.changes));
                }
                parsed.changes.extend(more);
            }
            Line::Done => parsed.done = true
        }
    }
    Ok(parsed)
}

/// Undoing installs that failed or were killed.
#[cfg(test)]
mod tests {
    use super::*;

    /// A journal written to `root/journal`.
    fn journal(root: &Path) -> Journal {
        Journal::written_in(Place {
            dir: root.join("journal"),
            prefix: String::new()
        })
    }

    /// A place for the journals of one test.
    fn pool() -> &'static KeptFiles {
        Box::leak(Box::new(KeptFiles::new()))
    }

    /// [`journal`], whose file goes to `pool`.
    fn kept_journal(root: &Path, pool: &'static KeptFiles) -> Journal {
        let mut journal = journal(root);
        journal.pool = Some(pool);
        journal
    }

    /// Everything below `root`, which is the store, too.
    fn below(root: &Path) -> Bounds {
        Bounds {
            store: root.to_path_buf(),
            roots: vec![root.to_path_buf()],
            project: None
        }
    }

    /// Ends `journal` as a crash does: nothing is undone, its lock is gone.
    /// Returns the path of its file.
    fn crash(mut journal: Journal) -> PathBuf {
        journal.settled = true;
        let (path, file) = journal.file.take().expect("written");
        drop(file);
        path
    }

    /// The content of `path`.
    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("read")
    }

    /// Every name below `dir`.
    fn names(dir: &Path) -> Vec<String> {
        WalkDir::new(dir)
            .min_depth(1)
            .sort_by_file_name()
            .into_iter()
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn files_are_put_back_after_a_crash() {
        let root = tempfile::tempdir().expect("tempdir");
        let etc = root.path().join("etc");
        fs::create_dir(&etc).expect("mkdir");
        let old = etc.join("old");
        let new = etc.join("a/b/new");
        fs::write(&old, "old").expect("write");
        let mut install = journal(root.path());
        install
            .plan(&[old.clone(), new.clone()], &[])
            .expect("written");
        // Replaced by renaming, as an install does.
        fs::write(etc.join("temp"), "replaced").expect("write");
        fs::rename(etc.join("temp"), &old).expect("rename");
        fs::create_dir_all(etc.join("a/b")).expect("mkdir");
        fs::write(&new, "new").expect("write");
        let path = crash(install);
        assert_eq!(read(&old), "replaced");

        recover_one(&path, &below(root.path())).expect("undone");
        assert_eq!(read(&old), "old");
        assert_eq!(names(&etc), ["old"]);
        assert!(!path.exists());
    }

    /// The process that was killed left what it had not renamed yet. Those of
    /// others stay.
    #[test]
    fn temporary_files_of_a_killed_install_go() {
        let root = tempfile::tempdir().expect("tempdir");
        let etc = root.path().join("etc");
        let mut install = journal(root.path());
        install.plan(&[etc.join("a/new")], &[]).expect("written");
        fs::create_dir_all(etc.join("a")).expect("mkdir");
        let path = crash(install);
        // Killed: the process is not this one.
        let pid = std::process::id();
        let other = pid + 1;
        let content = read(&path);
        assert!(content.contains(&format!("\"pid\":{pid}")), "{content}");
        fs::write(
            &path,
            content.replace(
                &format!("\"pid\":{pid}"),
                &format!("\"pid\":{other}")
            )
        )
        .expect("write");
        fs::write(etc.join(format!("a/.zoi-{other}-x.tmp")), "").expect("w");
        fs::write(etc.join(format!(".zoi-{other}9-x.tmp")), "").expect("w");

        recover_one(&path, &below(root.path())).expect("undone");
        assert_eq!(names(&etc), [format!(".zoi-{other}9-x.tmp")]);
    }

    #[test]
    fn a_crash_before_the_change_loses_nothing() {
        let root = tempfile::tempdir().expect("tempdir");
        let etc = root.path().join("etc");
        fs::create_dir(&etc).expect("mkdir");
        fs::write(etc.join("old"), "old").expect("write");
        let mut install = journal(root.path());
        install
            .plan(&[etc.join("old"), etc.join("new")], &[])
            .expect("written");
        recover_one(&crash(install), &below(root.path())).expect("undone");
        assert_eq!(read(&etc.join("old")), "old");
        assert_eq!(names(&etc), ["old"]);
    }

    #[test]
    fn a_running_install_is_left_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let file = root.path().join("file");
        let mut install = journal(root.path());
        install.before_write(&file).expect("written");
        fs::write(&file, "new").expect("write");
        let path = install.file.as_ref().expect("written").0.clone();
        recover_one(&path, &below(root.path())).expect("skipped");
        assert_eq!(read(&file), "new");
        install.commit();
        assert_eq!(read(&file), "new");
        assert!(!path.exists());
    }

    #[test]
    fn a_settled_install_stays() {
        let root = tempfile::tempdir().expect("tempdir");
        let etc = root.path().join("etc");
        fs::create_dir(&etc).expect("mkdir");
        let file = etc.join("file");
        fs::write(&file, "old").expect("write");
        let mut install = journal(root.path());
        install.before_write(&file).expect("written");
        fs::write(etc.join("temp"), "new").expect("write");
        fs::rename(etc.join("temp"), &file).expect("rename");
        install.append(&Line::Done).expect("written");
        recover_one(&crash(install), &below(root.path())).expect("cleaned up");
        assert_eq!(read(&file), "new");
        assert_eq!(names(&etc), ["file"]);
    }

    /// One file is used for several installs. A crash undoes only the one it
    /// interrupted, and removes what a power loss brought back of the others.
    #[test]
    fn a_journal_that_is_used_again_undoes_only_the_last_install() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = |name: &str| root.path().join(name);
        fs::write(path("config"), "old").expect("write");
        let pool = pool();
        let files = pool.keep();
        let mut first = kept_journal(root.path(), pool);
        first
            .plan(&[path("one"), path("config")], &[])
            .expect("written");
        fs::write(path("one"), "1").expect("write");
        fs::write(path("next"), "new").expect("write");
        fs::rename(path("next"), path("config")).expect("replace");
        let saved = first
            .changes
            .replaced
            .first()
            .expect("replaced")
            .saved
            .clone();
        first.commit();
        assert!(!saved.exists());

        let mut second = kept_journal(root.path(), pool);
        second.before_write(&path("two")).expect("written");
        fs::write(path("two"), "2").expect("write");
        assert_eq!(names(&path("journal")).len(), 1, "the same file");
        second.commit();
        let mut third = kept_journal(root.path(), pool);
        third.before_write(&path("three")).expect("written");
        fs::write(path("three"), "3").expect("write");
        fs::write(&saved, "old").expect("brought back");
        let left = crash(third);
        drop(files);

        recover_one(&left, &below(root.path())).expect("undone");
        assert_eq!(read(&path("one")), "1");
        assert_eq!(read(&path("config")), "new");
        assert_eq!(read(&path("two")), "2");
        assert!(!path("three").exists());
        assert!(!saved.exists());
        assert_eq!(names(&path("journal")), Vec::<String>::new());
    }

    /// The files go with the last one that keeps them.
    #[test]
    fn kept_journals_are_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let pool = pool();
        let files = pool.keep();
        let mut install = kept_journal(root.path(), pool);
        install
            .before_write(&root.path().join("one"))
            .expect("written");
        install.commit();
        let dir = root.path().join("journal");
        assert_eq!(names(&dir).len(), 1);
        // Windows lets nobody else read a locked file.
        #[cfg(unix)]
        {
            let left = fs::read(dir.join(names(&dir).first().expect("name")))
                .expect("read");
            assert!(parse(&left).expect("parsed").done);
        }
        drop(files);
        assert_eq!(names(&dir), Vec::<String>::new());
    }

    #[test]
    fn a_line_cut_short_is_ignored_and_damage_is_not() {
        let root = tempfile::tempdir().expect("tempdir");
        let file = root.path().join("file");
        let mut install = journal(root.path());
        install.before_write(&file).expect("written");
        fs::write(&file, "new").expect("write");
        let path = crash(install);
        let whole = fs::read(&path).expect("read");
        let mut torn = whole.clone();
        torn.extend_from_slice(b"{\"Changes\":{\"crea");
        let parsed = parse(&torn).expect("parsed");
        assert_eq!(parsed.changes.created, std::slice::from_ref(&file));
        assert!(!parsed.done);
        assert_eq!(parsed.length, whole.len() as u64);

        let mut damaged = b"garbage\n".to_vec();
        damaged.extend_from_slice(&whole);
        fs::write(&path, damaged).expect("write");
        assert!(recover_one(&path, &below(root.path())).is_err());
        assert!(path.exists(), "it is not thrown away");
        assert_eq!(read(&file), "new");
    }

    /// A build that replaces the same one, killed between the two renames
    /// and after them.
    #[test]
    fn a_replaced_version_directory_comes_back() {
        for placed in [false, true] {
            let root = tempfile::tempdir().expect("tempdir");
            let package = root.path().join("package");
            let version_dir = package.join("1.0-1");
            let staging = package.join(".tmp-install-x");
            let holder = package.join(".tmp-previous-x");
            for dir in [&version_dir, &staging, &holder] {
                fs::create_dir_all(dir).expect("mkdir");
            }
            fs::write(version_dir.join("file"), "old").expect("write");
            fs::write(staging.join("file"), "new").expect("write");
            let mut install = journal(root.path());
            install
                .store(StoreChange {
                    version_dir: version_dir.clone(),
                    staging: staging.clone(),
                    latest: None,
                    fresh: false,
                    holder: Some(holder.clone()),
                    merged: None
                })
                .expect("written");
            fs::rename(&version_dir, holder.join(PREVIOUS)).expect("rename");
            if placed {
                fs::rename(&staging, &version_dir).expect("rename");
            }
            recover_one(&crash(install), &below(root.path())).expect("undone");
            assert_eq!(read(&version_dir.join("file")), "old");
            assert_eq!(names(&package), ["1.0-1", "file"]);
        }
    }

    /// Killed while a sub-package was merged into a shared directory, and
    /// again while that was undone: the file not merged yet is the old one.
    #[test]
    fn a_half_merged_sub_package_is_taken_out() {
        let root = tempfile::tempdir().expect("tempdir");
        let package = root.path().join("package");
        let version_dir = package.join("1.0-1");
        let staging = package.join(".tmp-install-x");
        let holder = package.join(".tmp-previous-x");
        for dir in [&version_dir, &staging, &holder.join(PREVIOUS)] {
            fs::create_dir_all(dir).expect("mkdir");
        }
        for file in ["first", "second", "other"] {
            fs::write(version_dir.join(file), "old").expect("write");
        }
        for file in ["first", "second"] {
            fs::write(staging.join(file), "new").expect("write");
        }
        let mut install = journal(root.path());
        install
            .store(StoreChange {
                version_dir: version_dir.clone(),
                staging: staging.clone(),
                latest: None,
                fresh: false,
                holder: Some(holder.clone()),
                merged: Some(Merged {
                    added: vec!["first".into(), "second".into()],
                    created: Vec::new()
                })
            })
            .expect("written");
        fs::rename(
            version_dir.join("first"),
            holder.join(PREVIOUS).join("first")
        )
        .expect("rename");
        fs::rename(staging.join("first"), version_dir.join("first"))
            .expect("rename");
        install.changes.undo().expect("undone");
        recover_one(&crash(install), &below(root.path()))
            .expect("undone again");
        for file in ["first", "second", "other"] {
            assert_eq!(read(&version_dir.join(file)), "old", "{file}");
        }
        assert_eq!(names(&package), ["1.0-1", "first", "other", "second"]);
    }

    /// Writes `changes` as a journal that was left, and recovers from it
    /// within `bounds`.
    fn recover_from(dir: &Path, changes: Changes, bounds: &Bounds) {
        let mut install = Journal::written_in(Place {
            dir: dir.to_path_buf(),
            prefix: String::new()
        });
        install.record(changes).expect("written");
        let path = crash(install);
        recover_one(&path, bounds).expect("recovered");
        assert!(!path.exists());
    }

    /// Whatever a journal says, files outside of the scope's places are not
    /// touched, and what is in them is still undone.
    #[test]
    fn nothing_outside_the_bounds_is_changed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let root = tmp.path().join("root");
        let store = root.join("store");
        let package = store.join("id-app");
        fs::create_dir_all(home.join("dir/empty")).expect("mkdir");
        fs::create_dir_all(package.join("1.0-1")).expect("mkdir");
        for file in ["key", "rc", ".zoi-old-1.tmp", ".zoi-1-x"] {
            fs::write(home.join(file), file).expect("write");
        }
        fs::write(root.join("mine"), "").expect("write");
        fs::write(root.join("kept"), "").expect("write");
        let before = names(&home);
        let bounds = Bounds {
            store,
            roots: vec![root.clone()],
            project: None
        };
        let journals = tmp.path().join("journal");

        let replaced = |path: PathBuf, saved: PathBuf| Replaced { path, saved };
        recover_from(
            &journals,
            Changes {
                pid: Some(1),
                created: vec![
                    home.join("key"),
                    root.join("../home/rc"),
                    root.join("mine"),
                    root.clone(),
                    PathBuf::from("mine"),
                ],
                replaced: vec![
                    replaced(home.join("rc"), home.join(".zoi-old-1.tmp")),
                    replaced(root.join("kept"), home.join("key")),
                    replaced(root.join("kept"), root.join("mine")),
                ],
                created_dirs: vec![home.join("dir/empty")],
                chmods: vec![Chmod {
                    path: home.clone(),
                    mode: 0o777,
                    uid: 0,
                    gid: 0
                }],
                store: None
            },
            &bounds
        );
        assert_eq!(names(&home), before);
        assert!(!root.join("mine").exists(), "this one is undone");
        assert!(root.join("kept").exists());

        let change = |version_dir: &Path| StoreChange {
            version_dir: version_dir.to_path_buf(),
            staging: package.join(".tmp-install-x"),
            latest: None,
            fresh: true,
            holder: None,
            merged: None
        };
        let good = package.join("1.0-1");
        let merged = |path: &str| {
            Some(Merged {
                added: vec![PathBuf::from(path)],
                created: Vec::new()
            })
        };
        let changes = [
            change(&home),
            change(&home.join("dir/empty")),
            change(&package),
            change(&package.join("../../../home")),
            StoreChange {
                staging: home.join("dir"),
                ..change(&good)
            },
            StoreChange {
                holder: Some(home.join(".tmp-previous-x")),
                ..change(&good)
            },
            StoreChange {
                latest: Some("../..".to_string()),
                ..change(&good)
            },
            StoreChange {
                merged: merged("../../../../home/key"),
                ..change(&good)
            },
            StoreChange {
                merged: merged(&home.join("key").to_string_lossy()),
                ..change(&good)
            }
        ];
        for (index, change) in changes.into_iter().enumerate() {
            recover_from(
                &journals,
                Changes {
                    store: Some(Box::new(change)),
                    ..Changes::default()
                },
                &bounds
            );
            assert_eq!(names(&home), before, "{index}");
            assert!(good.is_dir(), "{index}");
        }
        recover_from(
            &journals,
            Changes {
                store: Some(Box::new(change(&good))),
                ..Changes::default()
            },
            &bounds
        );
        assert!(!good.exists(), "this one is undone");
    }

    /// A link in a project may have come with its checkout.
    #[cfg(unix)]
    #[test]
    fn links_in_a_project_are_not_followed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let project = tmp.path().join("project");
        let store = project.join(".zoi/pkgs/store");
        fs::create_dir_all(home.join("id-app/1.0-1")).expect("mkdir");
        fs::write(home.join("file"), "").expect("write");
        fs::create_dir_all(project.join(".zoi/pkgs")).expect("mkdir");
        std::os::unix::fs::symlink(&home, &store).expect("link");
        let before = names(&home);
        let package = store.join("id-app");
        recover_from(
            &tmp.path().join("journal"),
            Changes {
                created: vec![store.join("file")],
                store: Some(Box::new(StoreChange {
                    version_dir: package.join("1.0-1"),
                    staging: package.join(".tmp-install-x"),
                    latest: None,
                    fresh: true,
                    holder: None,
                    merged: None
                })),
                ..Changes::default()
            },
            &Bounds {
                store,
                roots: vec![project.clone()],
                project: Some(project)
            }
        );
        assert_eq!(names(&home), before);
    }
}
