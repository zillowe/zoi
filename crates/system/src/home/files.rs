//! Putting files and links in the home directory, and taking them away.
//!
//! [`plan`] looks at the home directory and decides, changing nothing;
//! [`FilePlan`] carries that out. A file is only replaced or removed when it
//! is still as Zoi left it. What the user has in a place is moved aside.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use blake2::{Blake2b512, Digest as _};

use super::record::{Before, Entry, Record, State};
use super::{backup_path, dotfile_target, is_same_place, real_path};
use crate::plan::Change;

/// What should be in a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// A link.
    Link {
        /// Where it leads.
        to: PathBuf
    },
    /// A file.
    File {
        /// Its content.
        content: Vec<u8>,
        /// Its permissions.
        mode: u32,
        /// Whether its content is not to be shown.
        private: bool,
        /// A file of Zoi's that no record tells of starts with this.
        header: Option<&'static str>
    }
}

impl Want {
    /// What the record says about it.
    fn state(&self) -> State {
        match self {
            Self::Link { to } => State::Link { to: to.clone() },
            Self::File {
                content,
                mode,
                private,
                ..
            } => State::File {
                hash: hash(content),
                mode: format!("{mode:04o}"),
                private: *private
            }
        }
    }
}

/// The hash of a file's content, as the record has it.
pub(super) fn hash(content: &[u8]) -> String {
    format!("blake2b:{}", hex::encode(Blake2b512::digest(content)))
}

/// What is in a place.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    /// Nothing.
    Nothing,
    /// A link that leads there.
    Link(PathBuf),
    /// A file.
    File {
        /// The hash of its content.
        hash: String,
        /// Its permissions; `None` where there are none.
        mode: Option<u32>
    },
    /// A folder, or something else.
    Other
}

/// Looks at what is at `path`.
fn look(path: &Path) -> Result<Found> {
    let reading = || format!("reading {}", path.display());
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Found::Nothing);
        }
        Err(e) => return Err(e).with_context(reading)
    };
    // Also a junction, on Windows.
    if let Ok(to) = fs::read_link(path) {
        return Ok(Found::Link(to));
    }
    if !meta.is_file() {
        return Ok(Found::Other);
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt as _;
        Some(meta.permissions().mode() & 0o7777)
    };
    #[cfg(not(unix))]
    let mode = None;
    Ok(Found::File {
        hash: hash(&fs::read(path).with_context(reading)?),
        mode
    })
}

impl Found {
    /// Whether it is `state`, whatever its permissions.
    fn is(&self, state: &State) -> bool {
        match (self, state) {
            (Self::Link(found), State::Link { to }) => found == to,
            (Self::File { hash: found, .. }, State::File { hash, .. }) => {
                found == hash
            }
            _ => false
        }
    }

    /// Whether it has the permissions `state` asks for.
    fn has_mode(&self, state: &State) -> bool {
        match (self, state) {
            (
                Self::File {
                    mode: Some(found), ..
                },
                State::File { mode, .. }
            ) => u32::from_str_radix(mode, 8).is_ok_and(|mode| mode == *found),
            _ => true
        }
    }
}

impl Entry {
    /// Which of the states Zoi may have left is `found`, which is at `path`.
    /// None is when the folder it is in is another now: one the user moved
    /// into a repository, say, and put a link in its place.
    fn left(&self, found: &Found, path: &Path) -> Option<&State> {
        if self.dir.is_some() && self.dir != real_dir(path) {
            return None;
        }
        [Some(&self.state), self.earlier.as_ref()]
            .into_iter()
            .flatten()
            .find(|state| found.is(state))
    }

    /// Whether what is there, which is not Zoi's, was there before: an apply
    /// that was interrupted never came to it.
    fn never_came(&self) -> bool {
        self.pending && self.earlier.is_none()
    }
}

/// The folder `path` really is in.
fn real_dir(path: &Path) -> Option<PathBuf> {
    path.parent().map(real_path)
}

/// Where the file `key` of the record is.
fn place(home: &Path, key: &str) -> PathBuf {
    // A whole path stays one.
    home.join(key)
}

/// The name of `path` in the record.
#[must_use]
pub fn key_of(home: &Path, path: &Path) -> String {
    let key = path.strip_prefix(home).unwrap_or(path).to_string_lossy();
    if cfg!(windows) {
        zoi_core::utils::with_forward_slashes(&key)
    } else {
        key.into_owned()
    }
}

/// Whether the place `key` is inside the place `folder`.
fn is_inside(key: &str, folder: &str) -> bool {
    key != folder && Path::new(key).starts_with(folder)
}

/// What is done with one place.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    /// Nothing: it is as it should be, and Zoi's from now on.
    Keep,
    /// Something is put there.
    Write {
        /// What.
        want: Want,
        /// What is there of the user's, and where it goes.
        aside: Option<Before>
    },
    /// It is removed, and what was there before comes back.
    Remove,
    /// It is only taken out of the record.
    Forget,
    /// It is taken out of the record, and stays, as the user changed it.
    Leave
}

/// One place, and what is done with it.
#[derive(Debug, Clone)]
struct Step {
    /// Its name in the record.
    key: String,
    /// Where it is.
    path: PathBuf,
    /// What was there when it was looked at.
    found: Found,
    /// What is done.
    action: Action,
    /// What the record says once it is done; for what is removed, what it
    /// says now.
    entry: Entry,
    /// Whether it has to be gone before anything is written.
    first: bool
}

/// Which files the user changed are replaced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Replace {
    /// None.
    #[default]
    None,
    /// These, by their names in the record.
    These(BTreeSet<String>),
    /// All.
    All
}

impl Replace {
    /// Whether the file `key` is.
    fn has(&self, key: &str) -> bool {
        match self {
            Self::None => false,
            Self::These(keys) => keys.contains(key),
            Self::All => true
        }
    }
}

/// What is wanted, and what is known.
pub struct Request<'a> {
    /// The home directory.
    pub home: &'a Path,
    /// What Zoi put there.
    pub record: &'a Record,
    /// The `home.lua` this is about.
    pub file: &'a Path,
    /// What should be there. An entry that has no content on this computer
    /// says why, and what is there stays.
    pub wanted: &'a BTreeMap<String, Result<Want, String>>,
    /// Which places this is about.
    pub touches: &'a dyn Fn(&str) -> bool,
    /// Which files the user changed are replaced.
    pub replace: &'a Replace
}

/// What is done with the files.
#[derive(Debug, Default)]
pub struct FilePlan {
    /// The places.
    steps: Vec<Step>,
    /// The folders that are made.
    dirs: BTreeSet<String>,
    /// The files that stay as the user changed them.
    pub changed: Vec<String>,
    /// What cannot be done.
    pub problems: Vec<String>
}

/// Whether the folder `key` is gone once the places `going` are: Zoi made
/// it, and there is nothing else in it.
fn vanishes(
    request: &Request,
    key: &str,
    going: &BTreeMap<String, Step>
) -> bool {
    let Ok(children) = fs::read_dir(place(request.home, key)) else {
        return false;
    };
    request.record.dirs.contains(key)
        && children.into_iter().all(|child| {
            child.is_ok_and(|child| {
                let key = key_of(request.home, &child.path());
                going.get(&key).map_or_else(
                    || {
                        child.file_type().is_ok_and(|kind| kind.is_dir())
                            && vanishes(request, &key, going)
                    },
                    |step| {
                        step.action == Action::Remove
                            && !step
                                .entry
                                .before
                                .as_ref()
                                .is_some_and(Before::is_there)
                    }
                )
            })
        })
}

/// What happens to the file `entry` of the record, which nothing declares
/// any more.
fn plan_removal(home: &Path, key: &str, entry: &Entry) -> Result<Step> {
    let path = place(home, key);
    let found = look(&path)?;
    let comes_back = entry.before.as_ref().is_some_and(Before::is_there);
    let action = match &found {
        // An apply may have been interrupted between the two.
        Found::Nothing if comes_back => Action::Remove,
        Found::Nothing => Action::Forget,
        found if entry.left(found, &path).is_some() => Action::Remove,
        _ if entry.never_came() => Action::Forget,
        _ => Action::Leave
    };
    Ok(Step {
        key: key.to_string(),
        path,
        found,
        action,
        entry: entry.clone(),
        first: false
    })
}

/// Plans what is put in the place `key`. `None` when the user changed what
/// Zoi put there, which stays.
fn plan_write(
    request: &Request,
    key: &str,
    want: &Want,
    going: &BTreeMap<String, Step>
) -> Result<Option<Step>> {
    // Zoi's own files are where its configuration is, wherever that leads.
    let is_zois = matches!(
        want,
        Want::File {
            header: Some(_),
            ..
        }
    );
    let is_link = |step: &Step| {
        step.action == Action::Remove && matches!(step.found, Found::Link(_))
    };
    let below_going_link = going
        .iter()
        .any(|(folder, step)| is_inside(key, folder) && is_link(step));
    // What is behind a link that goes is not what will be there.
    let (path, found) = if below_going_link {
        (place(request.home, key), Found::Nothing)
    } else {
        let path = if is_zois {
            place(request.home, key)
        } else {
            dotfile_target(request.home, key)?
        };
        let found = if vanishes(request, key, going) {
            Found::Nothing
        } else {
            look(&path)?
        };
        (path, found)
    };
    if let Want::Link { to } = want {
        // A relative source counts from the directory the link is in.
        let source = path.parent().unwrap_or(&path).join(to);
        if !source.exists() {
            bail!(
                "'{}' does not exist, so '{}' is not linked to it",
                to.display(),
                path.display()
            );
        }
        if is_same_place(&source, &path) {
            bail!(
                "'{}' cannot be a link to itself: name the file it is kept in",
                path.display()
            );
        }
    }

    let known = request.record.files.get(key);
    let state = want.state();
    let was_there = |entry: Option<&Entry>| {
        entry
            .and_then(|entry| entry.before.clone())
            .filter(Before::is_there)
    };
    let step = |action, before| Step {
        key: key.to_string(),
        path: path.clone(),
        found: found.clone(),
        action,
        entry: Entry {
            state: state.clone(),
            earlier: known.and_then(|entry| entry.left(&found, &path)).cloned(),
            pending: true,
            before,
            dir: None,
            by: request.file.to_path_buf()
        },
        first: false
    };
    let write = |aside| Action::Write {
        want: want.clone(),
        aside
    };

    if found.is(&state) || is_copy(&found, want, &path) {
        let action = if found.has_mode(&state) {
            Action::Keep
        } else {
            write(None)
        };
        return Ok(Some(step(action, was_there(known))));
    }
    if found == Found::Nothing
        || known.is_some_and(|entry| entry.left(&found, &path).is_some())
        || (known.is_none() && has_header(&path, want))
    {
        return Ok(Some(step(write(None), was_there(known))));
    }
    if known.is_some_and(|entry| !entry.never_came())
        && !request.replace.has(key)
    {
        return Ok(None);
    }
    let aside = match &found {
        Found::Link(to) => Before::Link(to.clone()),
        _ => Before::Backup(backup_path(&path))
    };
    let before = was_there(known).unwrap_or_else(|| aside.clone());
    Ok(Some(step(write(Some(aside)), Some(before))))
}

/// Whether the file at `path` starts as Zoi's own do.
fn has_header(path: &Path, want: &Want) -> bool {
    let Want::File {
        header: Some(header),
        ..
    } = want
    else {
        return false;
    };
    !path.is_symlink()
        && fs::read(path)
            .is_ok_and(|content| content.starts_with(header.as_bytes()))
}

/// Whether the file at `path` is what Windows has instead of the link `want`
/// for a user who may make none: the same file, or a copy.
fn is_copy(found: &Found, want: &Want, path: &Path) -> bool {
    let (true, Want::Link { to }, Found::File { hash: found, .. }) =
        (cfg!(windows), want, found)
    else {
        return false;
    };
    let source = path.parent().unwrap_or(path).join(to);
    fs::read(source).is_ok_and(|content| hash(&content) == *found)
}

/// The folders above `path` that are not there, but for those above `home`.
fn missing_dirs(home: &Path, path: &Path) -> impl Iterator<Item = String> {
    path.ancestors()
        .skip(1)
        .take_while(|dir| dir.symlink_metadata().is_err())
        .map(|dir| key_of(home, dir))
        .filter(|key| !key.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
}

/// The files and links of `file` in `record` that are another than Zoi left,
/// which it does not replace by itself.
#[must_use]
pub fn changed(home: &Path, record: &Record, file: &Path) -> Vec<String> {
    record
        .files
        .iter()
        .filter(|(key, entry)| {
            let path = place(home, key);
            entry.by == file
                && !entry.never_came()
                && look(&path).is_ok_and(|found| {
                    found != Found::Nothing
                        && entry.left(&found, &path).is_none()
                })
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Decides what has to be done for `request`. Nothing is changed.
#[must_use]
pub fn plan(request: &Request) -> FilePlan {
    let mut plan = FilePlan::default();
    let mut going = BTreeMap::new();
    for (key, entry) in &request.record.files {
        if entry.by != request.file
            || request.wanted.contains_key(key)
            || !(request.touches)(key)
        {
            continue;
        }
        match plan_removal(request.home, key, entry) {
            Ok(mut step) => {
                // What is written there must not go through a link that
                // goes, or into a folder that is replaced.
                step.first = request
                    .wanted
                    .keys()
                    .any(|new| is_inside(new, key) || is_inside(key, new));
                going.insert(key.clone(), step);
            }
            Err(e) => plan.problems.push(format!("{e:#}"))
        }
    }
    for (key, want) in request.wanted {
        if !(request.touches)(key) {
            continue;
        }
        let link_above = request.wanted.iter().find(|(folder, above)| {
            is_inside(key, folder) && matches!(above, Ok(Want::Link { .. }))
        });
        if let Some((folder, _)) = link_above {
            plan.problems.push(format!(
                "'{key}' is inside '{folder}', which is a link: put it where \
                 the link leads"
            ));
            continue;
        }
        let planned = match want {
            Ok(want) => plan_write(request, key, want, &going)
                .map_err(|e| format!("{e:#}")),
            Err(why) => Err(why.clone())
        };
        match planned {
            Ok(Some(step)) => {
                if matches!(step.action, Action::Write { .. }) {
                    plan.dirs.extend(missing_dirs(request.home, &step.path));
                    // A link that goes is a folder afterwards.
                    for gone in going.values().filter(|gone| {
                        is_inside(key, &gone.key)
                            && gone.action == Action::Remove
                            && !gone
                                .entry
                                .before
                                .as_ref()
                                .is_some_and(Before::is_there)
                    }) {
                        plan.dirs.extend(
                            step.path
                                .ancestors()
                                .skip(1)
                                .take_while(|dir| dir.starts_with(&gone.path))
                                .map(|dir| key_of(request.home, dir))
                        );
                    }
                }
                plan.steps.push(step);
            }
            Ok(None) => plan.changed.push(key.clone()),
            Err(why) => plan.problems.push(why)
        }
    }
    plan.steps.extend(going.into_values());
    plan
}

impl FilePlan {
    /// Puts everything that may be Zoi's once this was carried out, or was
    /// interrupted, into `record`.
    pub fn announce(&self, record: &mut Record) {
        for step in &self.steps {
            match step.action {
                Action::Keep => {
                    record.files.insert(step.key.clone(), settled(step));
                }
                Action::Write { .. } => {
                    record.files.insert(step.key.clone(), step.entry.clone());
                }
                Action::Remove | Action::Forget | Action::Leave => {}
            }
        }
        record.dirs.extend(self.dirs.iter().cloned());
    }

    /// Whether something is put in the place `key`.
    #[must_use]
    pub fn writes(&self, key: &str) -> bool {
        self.steps.iter().any(|step| {
            step.key == key && matches!(step.action, Action::Write { .. })
        })
    }

    /// Whether something is put or removed in the folder `dir`, or in the
    /// place of one it is in.
    #[must_use]
    pub fn changes_in(&self, dir: &Path) -> bool {
        self.steps.iter().any(|step| {
            let place = Path::new(&step.key);
            matches!(step.action, Action::Write { .. } | Action::Remove)
                && (place.starts_with(dir) || dir.starts_with(place))
        })
    }

    /// Leaves the place `key` as it is, also in the record.
    pub fn hold(&mut self, key: &str) {
        self.steps.retain(|step| step.key != key);
    }

    /// What it does, for a person. The content of private files is left out.
    #[must_use]
    pub fn changes(&self) -> Vec<Change> {
        let mut changes: Vec<Change> =
            self.steps.iter().filter_map(described).collect();
        changes.sort_by(|a, b| a.text.cmp(&b.text));
        changes
    }

    /// Writes the files and links, after removing what is in their way, and
    /// says in `record` what was done. Returns what failed: that stays, and
    /// is tried again by the next apply.
    pub fn write(&self, record: &mut Record) -> Vec<String> {
        let mut problems = self.remove_steps(record, true);
        for step in &self.steps {
            let Action::Write { want, aside } = &step.action else {
                continue;
            };
            match put(step, want, aside.as_ref()) {
                Ok(()) => {
                    record.files.insert(step.key.clone(), settled(step));
                }
                Err(e) => problems.push(format!("{e:#}"))
            }
        }
        problems
    }

    /// Removes what goes, and says so in `record`. Returns what failed.
    pub fn remove(&self, home: &Path, record: &mut Record) -> Vec<String> {
        let problems = self.remove_steps(record, false);
        prune_dirs(home, record);
        problems
    }

    /// Removes what goes before (`first`) or after the others are written.
    fn remove_steps(&self, record: &mut Record, first: bool) -> Vec<String> {
        let mut problems = Vec::new();
        for step in self.steps.iter().filter(|step| step.first == first) {
            match step.action {
                Action::Remove => {
                    if let Err(e) = take_away(step) {
                        problems.push(format!("{e:#}"));
                        continue;
                    }
                }
                Action::Forget | Action::Leave => {}
                Action::Keep | Action::Write { .. } => continue
            }
            record.files.remove(&step.key);
        }
        if first {
            // Folders in the place of a new link. Those that something is
            // written to are named by it in the record already.
            for step in &self.steps {
                if matches!(step.action, Action::Write { .. })
                    && step.found == Found::Nothing
                    && step.path.is_dir()
                    && !step.path.is_symlink()
                {
                    remove_empty_dirs(&step.path);
                }
            }
        }
        problems
    }
}

/// Removes the folder `dir` if there is nothing but empty folders in it.
fn remove_empty_dirs(dir: &Path) {
    for child in fs::read_dir(dir).into_iter().flatten().flatten() {
        if child.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty_dirs(&child.path());
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Removes the folders Zoi made that nothing of Zoi's is in and that are
/// empty, and takes them and those that are the user's now out of `record`.
fn prune_dirs(home: &Path, record: &mut Record) {
    // The deepest first.
    let dirs: Vec<String> = record.dirs.iter().rev().cloned().collect();
    for dir in dirs {
        if record.files.keys().any(|key| is_inside(key, &dir)) {
            continue;
        }
        // Fails when there is something in it.
        let _ = fs::remove_dir(place(home, &dir));
        record.dirs.remove(&dir);
    }
}

/// What the record says about `step` once it was carried out.
fn settled(step: &Step) -> Entry {
    Entry {
        earlier: None,
        pending: false,
        dir: real_dir(&step.path),
        ..step.entry.clone()
    }
}

/// `step` in words, or `None` when it changes nothing.
fn described(step: &Step) -> Option<Change> {
    let key = &step.key;
    let kept_as = |aside: &Before| match aside {
        Before::Backup(path) => format!(
            "yours is kept as {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
        Before::Link(to) => format!("yours led to {}", to.display())
    };
    match &step.action {
        Action::Keep | Action::Forget => None,
        Action::Write { want, aside } => {
            let mut notes = Vec::new();
            match want {
                Want::Link { to } => {
                    notes.push(format!("link to {}", to.display()));
                }
                Want::File { private: true, .. } => {
                    notes.push("private, its content is not shown".to_string());
                }
                Want::File { .. } => {}
            }
            notes.extend(aside.as_ref().map(kept_as));
            let text = if notes.is_empty() {
                key.clone()
            } else {
                format!("{key} ({})", notes.join("; "))
            };
            Some(match want {
                Want::File {
                    content,
                    private: false,
                    ..
                } => {
                    let old = match step.found {
                        Found::Nothing => None,
                        Found::File { .. } if !is_private(&step.entry) => {
                            fs::read(&step.path).ok()
                        }
                        _ => Some(Vec::new())
                    };
                    let old = old.as_deref().map(String::from_utf8_lossy);
                    Change::file(
                        &text,
                        old.as_deref(),
                        &String::from_utf8_lossy(content)
                    )
                }
                _ if step.found == Found::Nothing => Change::add(&text),
                _ => Change::update(&text)
            })
        }
        Action::Remove => {
            let what = match &step.found {
                Found::Link(to) => format!("{key} (link to {})", to.display()),
                _ => key.clone()
            };
            Some(match &step.entry.before {
                Some(before) if before.is_there() => {
                    Change::update(&match before {
                        Before::Backup(_) => {
                            format!("{key} (yours from before comes back)")
                        }
                        Before::Link(to) => format!(
                            "{key} (your link to {} comes back)",
                            to.display()
                        )
                    })
                }
                _ => Change::remove(&what)
            })
        }
        Action::Leave => Some(Change::note(&format!(
            "{key} stays: you changed it since Zoi put it there"
        )))
    }
}

/// Whether what Zoi had put there before is private.
fn is_private(entry: &Entry) -> bool {
    matches!(entry.earlier, Some(State::File { private: true, .. }))
}

/// Refuses to go on when the place is not as it was when it was looked at:
/// installing packages can take long.
fn check_unchanged(step: &Step) -> Result<()> {
    if look(&step.path)? == step.found {
        return Ok(());
    }
    bail!(
        "'{}' was changed meanwhile, and stays as it is",
        step.path.display()
    )
}

/// Puts `want` in the place of `step`. What is there of the user's goes
/// `aside`, and back if this fails.
fn put(step: &Step, want: &Want, aside: Option<&Before>) -> Result<()> {
    let path = &step.path;
    check_unchanged(step)?;
    let dir = path.parent().unwrap_or(path);
    fs::create_dir_all(dir)
        .with_context(|| format!("making {}", dir.display()))?;
    // A link is replaced, and where it led is in the record.
    let backup = match aside {
        Some(Before::Backup(backup)) => Some(backup),
        _ => None
    };
    if let Some(backup) = backup {
        if backup.symlink_metadata().is_ok() {
            bail!(
                "'{}' stays: there is another '{}' now",
                path.display(),
                backup.display()
            );
        }
        fs::rename(path, backup).with_context(|| {
            format!(
                "moving '{}' aside to '{}'",
                path.display(),
                backup.display()
            )
        })?;
    }
    let done = match want {
        Want::Link { to } => replace_link(to, path),
        Want::File { content, mode, .. } => write_file(path, content, *mode)
    };
    if done.is_err()
        && let Some(backup) = backup
    {
        fs::rename(backup, path)
            .with_context(|| format!("moving '{}' back", backup.display()))?;
    }
    done
}

/// Writes a file with exactly these permissions.
fn write_file(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    // The one that is replaced passes its permissions on, and is never open
    // to more people than the new one.
    if path.is_file() && !path.is_symlink() {
        zoi_core::utils::set_mode(path, mode)
            .with_context(|| format!("changing {}", path.display()))?;
    }
    zoi_core::atomic::replace(path, content, mode)
}

/// Makes `path` a link to `to`, in one step when there is a file or a link.
fn replace_link(to: &Path, path: &Path) -> Result<()> {
    let linking = || format!("linking '{}'", path.display());
    let dir = path.parent().unwrap_or(path);
    let resolved = dir.join(to);
    let link = |link: &Path| {
        if resolved.is_dir() {
            zoi_core::utils::symlink_dir(to, link)
        } else {
            zoi_core::utils::symlink_file(to, link)
        }
    };
    if path.symlink_metadata().is_err() || cfg!(windows) {
        return link(path).with_context(linking);
    }
    // In a private folder, so nothing can be in its place.
    let temp = tempfile::Builder::new()
        .prefix(".zoi-")
        .tempdir_in(dir)
        .with_context(linking)?;
    let new = temp.path().join("link");
    link(&new)
        .and_then(|()| fs::rename(&new, path))
        .with_context(linking)
}

/// Removes what Zoi put in the place of `step`, and brings back what was
/// there before.
fn take_away(step: &Step) -> Result<()> {
    let path = &step.path;
    check_unchanged(step)?;
    let removing = || format!("removing '{}'", path.display());
    let before = step.entry.before.as_ref().filter(|b| b.is_there());
    if let Some(Before::Link(to)) = before {
        return replace_link(to, path);
    }
    if step.found != Found::Nothing {
        zoi_core::utils::remove_link(path).with_context(removing)?;
    }
    if let Some(Before::Backup(backup)) = before {
        let dir = path.parent().unwrap_or(path);
        fs::create_dir_all(dir)
            .and_then(|()| fs::rename(backup, path))
            .with_context(|| {
                format!(
                    "moving '{}' back to '{}'",
                    backup.display(),
                    path.display()
                )
            })?;
    }
    Ok(())
}

/// The path `key` of `dotfiles` without `.` and doubled `/` in it, by which
/// two entries for one place are found.
///
/// # Errors
///
/// Returns an error if it names no place inside the home directory.
pub fn normal_key(key: &str) -> Result<String> {
    let mut parts = Vec::new();
    for part in Path::new(key).components() {
        match part {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            Component::CurDir => {}
            _ => bail!(
                "Dotfile target '{key}' must stay inside the home directory"
            )
        }
    }
    if parts.is_empty() {
        bail!("Dotfile target '{key}' names no file");
    }
    Ok(parts.join("/"))
}

/// Every way a place can be found.
#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    /// A home directory, with the record of what was put there.
    struct Home {
        /// The temporary directory it is in.
        temp: tempfile::TempDir,
        /// What the record says.
        record: Record
    }

    /// The `home.lua` everything is declared by.
    const FILE: &str = "/dots/home.lua";

    /// Something wanted, by its name.
    type Wanted = BTreeMap<String, Result<Want, String>>;

    /// A file with this content.
    fn file(content: &str) -> Want {
        Want::File {
            content: content.as_bytes().to_vec(),
            mode: 0o644,
            private: false,
            header: None
        }
    }

    /// Only `want` is wanted, in the place `key`.
    fn one(key: &str, want: Want) -> Wanted {
        BTreeMap::from([(key.to_string(), Ok(want))])
    }

    impl Home {
        /// An empty one, next to a folder `dots`.
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("temp dir");
            fs::create_dir_all(temp.path().join("home")).expect("home");
            fs::create_dir_all(temp.path().join("dots")).expect("dots");
            Self {
                temp,
                record: Record::default()
            }
        }

        /// The path `name` in the home directory.
        fn at(&self, name: &str) -> PathBuf {
            self.temp.path().join("home").join(name)
        }

        /// Writes the file `name` in the home directory.
        fn write(&self, name: &str, text: &str) {
            let path = self.at(name);
            fs::create_dir_all(path.parent().expect("folder")).expect("mkdir");
            fs::write(path, text).expect("write");
        }

        /// The text of the file `name` in the home directory.
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.at(name)).unwrap_or_default()
        }

        /// A link to the file `name` in `dots`, which it makes.
        fn link(&self, name: &str) -> Want {
            let to = self.temp.path().join("dots").join(name);
            fs::write(&to, name).expect("write");
            Want::Link { to }
        }

        /// The plan for `wanted`.
        fn plan(&self, wanted: &Wanted, replace: &Replace) -> FilePlan {
            plan(&Request {
                home: &self.temp.path().join("home"),
                record: &self.record,
                file: Path::new(FILE),
                wanted,
                touches: &|_| true,
                replace
            })
        }

        /// Carries `wanted` out, and returns the plan.
        fn apply(&mut self, wanted: &Wanted) -> FilePlan {
            let plan = self.plan(wanted, &Replace::None);
            self.carry_out(&plan);
            plan
        }

        /// Carries `plan` out, which has to work.
        fn carry_out(&mut self, plan: &FilePlan) {
            plan.announce(&mut self.record);
            let home = self.temp.path().join("home");
            let mut failed = plan.write(&mut self.record);
            failed.extend(plan.remove(&home, &mut self.record));
            assert_eq!(failed, [] as [String; 0]);
        }

        /// Everything in the home directory, with where links lead and what
        /// is in files.
        fn all(&self) -> Vec<String> {
            /// Adds what is in `dir`.
            fn walk(home: &Path, dir: &Path, all: &mut Vec<String>) {
                for child in fs::read_dir(dir).expect("folder") {
                    let path = child.expect("child").path();
                    let name = key_of(home, &path);
                    if let Ok(to) = fs::read_link(&path) {
                        all.push(format!("{name} -> {}", to.display()));
                    } else if path.is_dir() {
                        all.push(format!("{name}/"));
                        walk(home, &path, all);
                    } else {
                        let text = fs::read_to_string(&path).expect("text");
                        all.push(format!("{name}: {text}"));
                    }
                }
            }
            let mut all = Vec::new();
            let home = self.temp.path().join("home");
            walk(&home, &home, &mut all);
            all.sort();
            all
        }
    }

    #[test]
    fn what_is_declared_no_more_goes_with_its_folders() {
        let mut home = Home::new();
        home.write(".config/mine", "mine");
        let before = home.all();
        let mut wanted = one(".config/app/deep/a", file("a"));
        wanted.insert(".zshrc".into(), Ok(home.link("zshrc")));
        home.apply(&wanted);
        assert_eq!(home.read(".config/app/deep/a"), "a");
        assert_eq!(home.read(".zshrc"), "zshrc");
        assert_eq!(
            home.plan(&wanted, &Replace::None).changes(),
            [] as [Change; 0]
        );
        home.apply(&Wanted::new());
        assert_eq!(home.all(), before);
        assert!(home.record.files.is_empty() && home.record.dirs.is_empty());
    }

    #[test]
    fn what_was_in_the_way_comes_back() {
        let mut home = Home::new();
        home.write(".zshrc", "mine");
        home.write(".zshrc.zoi-bak", "older");
        home.write("nvim/init.lua", "mine");
        symlink("elsewhere", home.at(".vimrc")).expect("link");
        let before = home.all();
        let mut wanted = one(".zshrc", home.link("zshrc"));
        wanted.insert(".vimrc".into(), Ok(home.link("vimrc")));
        wanted.insert("nvim".into(), Ok(home.link("nvim")));
        home.apply(&wanted);
        assert_eq!(home.read(".zshrc.zoi-bak.1"), "mine");
        assert_eq!(home.read("nvim.zoi-bak/init.lua"), "mine");
        assert_eq!(home.read(".vimrc"), "vimrc");
        home.apply(&Wanted::new());
        assert_eq!(home.all(), before);
    }

    #[test]
    fn what_the_user_changed_stays() {
        let mut home = Home::new();
        let mut wanted = one("a", file("zoi"));
        wanted.insert("b".into(), Ok(home.link("b")));
        home.apply(&wanted);
        home.write("a", "mine");
        fs::remove_file(home.at("b")).expect("rm");
        symlink("mine", home.at("b")).expect("link");
        let mine = home.all();

        // Declared with something new, it is named.
        wanted.insert("a".into(), Ok(file("new")));
        let plan = home.apply(&wanted);
        assert_eq!(plan.changed, ["a", "b"]);
        assert_eq!(home.all(), mine);
        // Named again, until somebody decides.
        assert_eq!(home.apply(&wanted).changed, ["a", "b"]);

        // Declared no more, it is the user's.
        let mut left = Home {
            record: home.record.clone(),
            ..home
        };
        left.apply(&Wanted::new());
        assert_eq!(left.all(), mine);
        assert!(left.record.files.is_empty());
    }

    #[test]
    fn a_changed_file_is_replaced_when_asked_and_kept() {
        let mut home = Home::new();
        let wanted = one("a", file("zoi"));
        home.apply(&wanted);
        home.write("a", "mine");
        let these = Replace::These(BTreeSet::from(["a".to_string()]));
        let plan = home.plan(&wanted, &these);
        home.carry_out(&plan);
        assert_eq!(home.all(), ["a.zoi-bak: mine", "a: zoi"]);
        // What the user wrote themselves is taken over.
        home.write("a", "new");
        let wanted = one("a", file("new"));
        assert_eq!(home.apply(&wanted).changed, [] as [&str; 0]);
        assert_eq!(home.all(), ["a.zoi-bak: mine", "a: new"]);
        home.apply(&Wanted::new());
        assert_eq!(home.all(), ["a: mine"]);
    }

    #[test]
    fn a_folder_that_was_moved_away_keeps_its_files() {
        let mut home = Home::new();
        home.apply(&one("app/a", file("zoi")));
        let repository = home.temp.path().join("dots/app");
        fs::rename(home.at("app"), &repository).expect("move");
        symlink(&repository, home.at("app")).expect("link");
        home.apply(&Wanted::new());
        assert_eq!(home.read("app/a"), "zoi");
        assert!(home.at("app").is_symlink());
    }

    #[test]
    fn a_folder_and_a_link_take_each_others_place() {
        let mut home = Home::new();
        let repository = home.temp.path().join("dots/nvim");
        fs::create_dir_all(repository.join("lua")).expect("mkdir");
        fs::write(repository.join("lua/a"), "repository").expect("write");
        let link = one(
            "nvim",
            Want::Link {
                to: repository.clone()
            }
        );
        let inside = one("nvim/lua/a", file("zoi"));
        for _ in 0..2 {
            home.apply(&link);
            assert_eq!(home.read("nvim/lua/a"), "repository");
            assert_eq!(home.all().len(), 1);
            home.apply(&inside);
            assert_eq!(home.all(), ["nvim/", "nvim/lua/", "nvim/lua/a: zoi"]);
        }
        let kept = fs::read_to_string(repository.join("lua/a"));
        assert_eq!(kept.expect("read"), "repository");
        home.apply(&Wanted::new());
        assert_eq!(home.all(), [] as [String; 0]);

        // Both at once would write into the repository.
        let mut both = link;
        both.extend(inside);
        let plan = home.plan(&both, &Replace::None);
        assert_eq!(plan.problems.len(), 1, "{:?}", plan.problems);
    }

    #[test]
    fn what_has_no_content_here_stays() {
        let mut home = Home::new();
        home.apply(&one("a", file("zoi")));
        let wanted = BTreeMap::from([("a".into(), Err("no key".to_string()))]);
        assert_eq!(home.apply(&wanted).problems, ["no key"]);
        assert_eq!(home.all(), ["a: zoi"]);
        assert!(home.record.files.contains_key("a"));
    }

    #[test]
    fn a_file_has_its_mode_and_a_secret_is_not_shown() {
        let mut home = Home::new();
        let secret = |content: &str| Want::File {
            content: content.as_bytes().to_vec(),
            mode: 0o600,
            private: true,
            header: None
        };
        home.apply(&one("a", file("hunter2\n")));
        let wanted = one("a", secret("hunter2\n"));
        home.apply(&wanted);
        let mode = |home: &Home| {
            let meta = fs::metadata(home.at("a")).expect("stat");
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode(&home), 0o600);
        for next in [one("a", secret("hunter3")), one("a", file("public"))] {
            let plan = home.plan(&next, &Replace::None);
            let shown = format!("{:?}", plan.changes());
            assert!(!shown.contains("hunter"), "{shown}");
        }
        let text = serde_json::to_string(&home.record).expect("json");
        assert!(!text.contains("hunter"), "{text}");
    }

    /// Wherever an apply stops, applying again ends in the same state, and so
    /// does taking everything away.
    #[test]
    fn an_interrupted_apply_is_finished_or_undone() {
        // How far it came: only the record; the backup too; all but the
        // final record.
        for came in 0..3 {
            for finish in [true, false] {
                let mut home = Home::new();
                home.write("a", "mine");
                home.apply(&one("b", file("old")));
                let before = {
                    let empty = Home::new();
                    empty.write("a", "mine");
                    empty.all()
                };
                let mut wanted = one("a", home.link("a"));
                wanted.insert("b".into(), Ok(file("new")));
                wanted.insert("d/c".into(), Ok(file("c")));
                let plan = home.plan(&wanted, &Replace::None);
                plan.announce(&mut home.record);
                match came {
                    1 => fs::rename(home.at("a"), home.at("a.zoi-bak"))
                        .expect("backup"),
                    2 => {
                        let mut unsaved = home.record.clone();
                        assert_eq!(plan.write(&mut unsaved), [] as [&str; 0]);
                    }
                    _ => {}
                }
                if finish {
                    home.apply(&wanted);
                    assert_eq!(home.read("a"), "a", "{came}");
                    assert_eq!(home.read("a.zoi-bak"), "mine", "{came}");
                    assert_eq!(home.read("b"), "new", "{came}");
                    assert_eq!(home.read("d/c"), "c", "{came}");
                    assert!(home.record.files.values().all(|e| !e.pending));
                }
                home.apply(&Wanted::new());
                assert_eq!(home.all(), before, "{came}, {finish}");
            }
        }
    }

    #[test]
    fn a_file_of_before_the_record_is_known_by_its_header() {
        let mut home = Home::new();
        home.write("env", "# Zoi\nold");
        home.write("other", "old");
        let zois = |content: &str| Want::File {
            content: content.as_bytes().to_vec(),
            mode: 0o600,
            private: true,
            header: Some("# Zoi\n")
        };
        let mut wanted = one("env", zois("# Zoi\nnew"));
        wanted.insert("other".into(), Ok(zois("# Zoi\nnew")));
        home.apply(&wanted);
        assert!(!home.at("env.zoi-bak").exists());
        assert_eq!(home.read("other.zoi-bak"), "old");
    }

    #[test]
    fn two_names_of_one_place_are_one() {
        assert_eq!(normal_key("./a//b/").expect("inside"), "a/b");
        for key in ["/a", "../a", "a/../b", ".", ""] {
            assert!(normal_key(key).is_err(), "{key}");
        }
    }
}
