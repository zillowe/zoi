//! What installing a package changes, written down before it changes it.
//!
//! A [`Journal`] lists the files an install creates and replaces and what
//! happens to the package's directory in the store. It is on the disk before
//! the first change, in `.zoi-journal` in the store, and goes once the
//! package's manifest is written. If the install fails, its changes are undone
//! from it. If Zoi is killed or the power goes, the journal is left, and the
//! next Zoi that installs into this store, or [`recover`], undoes them.
//!
//! The process that places the files writes it, so for a system package
//! installed through sudo that is root's helper. It holds a lock on its
//! journal, which tells one that is in use from one that was left.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zoi_core::types::Scope;
use zoi_core::utils;
use zoi_resolver::local;

/// The directory of the journals in a store.
const DIR: &str = ".zoi-journal";

/// The extension of a journal. One that is not complete yet has none.
const EXTENSION: &str = "jsonl";

/// The start of the name of a journal that is not complete yet.
const NEW: &str = ".new-";

/// The directory with the replaced files in [`StoreChange::holder`].
pub(crate) const PREVIOUS: &str = "previous";

/// One line of a journal.
#[derive(Serialize, Deserialize)]
enum Line {
    /// The install is about to change these.
    Changes(Changes),
    /// The changes stay, or were all undone: only the copies are left to
    /// remove.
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
    /// The change to the package's directory in the store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store: Option<Box<StoreChange>>
}

/// The files merged into a version directory that sub-packages share, relative
/// to it.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Merged {
    /// Files and links that are put in place, from the staging directory or
    /// (the manifest) by the installer.
    pub(crate) added: Vec<PathBuf>,
    /// Directories that are created, parents first.
    pub(crate) created: Vec<PathBuf>
}

/// How an install changes the package's directory in the store.
#[derive(Serialize, Deserialize)]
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
                entries.flatten().any(|entry| {
                    crate::pkg_install::is_store_manifest_name(
                        &entry.file_name().to_string_lossy()
                    )
                })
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

/// The changes of the install of one package. Dropped without
/// [`Journal::commit`], they are undone.
///
/// The default one is not written to the disk.
#[derive(Default)]
pub struct Journal {
    /// The directory it is written in, from the first change on.
    dir: Option<PathBuf>,
    /// Its file, locked, once there is one.
    file: Option<(PathBuf, File)>,
    /// The changes so far.
    changes: Changes,
    /// Every path in them: only the state before the install counts.
    seen: HashSet<PathBuf>,
    /// Whether they stay, or an undo was tried.
    settled: bool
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
        Ok(Self::written_in(directory(scope)?))
    }

    /// A journal written in `dir`.
    fn written_in(dir: PathBuf) -> Self {
        Self {
            dir: Some(dir),
            file: None,
            changes: Changes::default(),
            seen: HashSet::new(),
            settled: false
        }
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
        let mut changes = Changes::default();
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

    /// Writes how the package's directory in the store is about to change.
    ///
    /// # Errors
    ///
    /// Returns an error if the journal cannot be written.
    pub(crate) fn store(&mut self, change: StoreChange) -> Result<()> {
        self.record(Changes {
            store: Some(Box::new(change)),
            ..Changes::default()
        })
    }

    /// Keeps every change: the package is installed.
    pub fn commit(&mut self) {
        self.settled = true;
        self.finish();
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
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let mut data = serde_json::to_vec(line)?;
        data.push(b'\n');
        if let Some((_, file)) = &mut self.file {
            file.write_all(&data)?;
            file.sync_data()?;
            return Ok(());
        }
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
        let path = dir.join(format!("{name}.{EXTENSION}"));
        let file = temp.persist_noclobber(&path).map_err(|e| e.error)?;
        #[cfg(unix)]
        let _ = File::open(dir).and_then(|dir| dir.sync_all());
        self.file = Some((path, file));
        Ok(())
    }

    /// Removes the copies and the file.
    fn finish(&mut self) {
        // Without this line, a crash in here would undo changes whose copies
        // are gone. (Windows cannot remove a file that is open, so the lock
        // is gone a moment before the file.)
        let marked = if cfg!(windows) || self.changes.keeps_copies() {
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
        let Some((path, file)) = self.file.take() else {
            return;
        };
        if cfg!(windows) {
            drop(file);
            let _ = fs::remove_file(path);
        } else {
            let _ = fs::remove_file(path);
            drop(file);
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
    format!(".zoi-old-{nanos:x}-{}-{number}.tmp", std::process::id())
}

/// Where the journals of `scope` are.
fn directory(scope: Scope) -> Result<PathBuf> {
    Ok(local::get_store_base_dir(scope)?.join(DIR))
}

/// The journals in the store of `scope`, also those in use.
///
/// # Errors
///
/// Returns an error if the directory cannot be read.
fn journals(scope: Scope) -> Result<Vec<PathBuf>> {
    let dir = directory(scope)?;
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
        .filter(|path| path.extension().is_some_and(|ext| ext == EXTENSION))
        .collect();
    found.sort();
    Ok(found)
}

/// Whether there is a journal in the store of `scope`: of an install that is
/// running, or one [`recover`] has to undo.
#[must_use]
pub fn is_waiting(scope: Scope) -> bool {
    journals(scope).is_ok_and(|found| !found.is_empty())
}

/// Undoes what installs that were killed changed in `scope`. Those still
/// running are left alone. Changes system files, so for system scope it runs
/// as root.
///
/// # Errors
///
/// Returns an error if a journal cannot be read or a change cannot be undone.
/// The others are undone, and this one is tried again the next time.
pub fn recover(scope: Scope) -> Result<()> {
    let mut problems = Vec::new();
    for path in journals(scope)? {
        if let Err(e) = recover_one(&path) {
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

/// Undoes the changes in the journal at `path`, unless it is in use.
fn recover_one(path: &Path) -> Result<()> {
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
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    let (changes, done, length) = parse(&content)?;
    file.set_len(length)?;
    file.seek(SeekFrom::End(0))?;
    changes.remove_temporary();
    let label = changes.label();
    let mut journal = Journal {
        dir: path.parent().map(Path::to_path_buf),
        file: Some((path.to_path_buf(), file)),
        changes,
        seen: HashSet::new(),
        settled: false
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

/// The changes in the journal `content`, whether they are settled, and the
/// length of its complete lines. A last line that was cut short is left out:
/// what it lists was not begun.
///
/// # Errors
///
/// Returns an error if another line is damaged.
fn parse(content: &[u8]) -> Result<(Changes, bool, u64)> {
    let mut changes = Changes::default();
    let mut done = false;
    let mut length = 0;
    for line in content.split_inclusive(|byte| *byte == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        match serde_json::from_slice(line)? {
            Line::Changes(more) => changes.extend(more),
            Line::Done => done = true
        }
        length += line.len() as u64;
    }
    Ok((changes, done, length))
}

/// Undoing installs that failed or were killed.
#[cfg(test)]
mod tests {
    use super::*;

    /// A journal written to `root/journal`.
    fn journal(root: &Path) -> Journal {
        Journal::written_in(root.join("journal"))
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

        recover_one(&path).expect("undone");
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

        recover_one(&path).expect("undone");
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
        recover_one(&crash(install)).expect("undone");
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
        recover_one(&path).expect("skipped");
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
        recover_one(&crash(install)).expect("cleaned up");
        assert_eq!(read(&file), "new");
        assert_eq!(names(&etc), ["file"]);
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
        let (changes, done, length) = parse(&torn).expect("parsed");
        assert_eq!(changes.created, std::slice::from_ref(&file));
        assert!(!done);
        assert_eq!(length, whole.len() as u64);

        let mut damaged = b"garbage\n".to_vec();
        damaged.extend_from_slice(&whole);
        fs::write(&path, damaged).expect("write");
        assert!(recover_one(&path).is_err());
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
            recover_one(&crash(install)).expect("undone");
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
        recover_one(&crash(install)).expect("undone again");
        for file in ["first", "second", "other"] {
            assert_eq!(read(&version_dir.join(file)), "old", "{file}");
        }
        assert_eq!(names(&package), ["1.0-1", "first", "other", "second"]);
    }
}
