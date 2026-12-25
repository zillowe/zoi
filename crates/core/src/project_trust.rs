//! Which projects the user trusts, and with what.
//!
//! A project arrives with its checkout, so nothing in it may choose where
//! packages come from by being there. Two records in the user's state
//! directory say otherwise:
//!
//! - `approved-projects.json`: the projects approved with `zoi env allow`, by
//!   directory, with the hash of their `zoi.lua` (and of their
//!   `.zoi/pkgs/config.yaml`, by its path, when there is one).
//! - `project-databases.json`: the `.zoi/pkgs/db` directories the user's own
//!   `zoi sync --local` made, with the registries it synced there.
//!
//! Neither helps a database whose files git tracks: a pull changes it.
//!
//! Root has a state directory of its own, so it trusts neither what a user
//! approved nor what a user synced.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha512};

use crate::sysroot::apply_sysroot;
use crate::types::Registry;
use crate::utils;

/// The approvals: the hash of a file's content by project directory
/// (`zoi.lua`) or by the file's own path (`config.yaml`).
pub type Approved = BTreeMap<String, String>;

/// The registries `zoi sync --local` synced into a project's database: URL
/// by handle.
pub type SyncedRegistries = BTreeMap<String, String>;

/// The file approvals are kept in, in a state directory.
const APPROVALS: &str = "approved-projects.json";

/// The file, in a state directory, that lists the project databases its
/// owner synced.
const DATABASES: &str = "project-databases.json";

/// The files in a state directory that say what its owner trusts.
pub(crate) const RECORDS: [&str; 2] = [APPROVALS, DATABASES];

/// Where a project keeps its package database.
const PROJECT_DB: [&str; 3] = [".zoi", "pkgs", "db"];

/// Whether this process uses no project's database or package sources.
static PROJECTS_IGNORED: AtomicBool = AtomicBool::new(false);

/// Uses no project's database or package sources in this process, whatever
/// its working directory: for programs nobody started for a project (shims,
/// the daemon, the root helper).
pub fn ignore_projects() {
    PROJECTS_IGNORED.store(true, Ordering::Relaxed);
    utils::invalidate_run_caches();
}

/// Whether [`ignore_projects`] was called.
#[must_use]
pub fn projects_ignored() -> bool {
    PROJECTS_IGNORED.load(Ordering::Relaxed)
}

/// The hash approvals record for a file with this content.
#[must_use]
pub fn content_hash(content: &[u8]) -> String {
    format!("sha512-{}", hex::encode(Sha512::digest(content)))
}

/// The file approvals are kept in.
///
/// # Errors
///
/// Returns an error if there is no user state directory.
pub fn approvals_path() -> Result<PathBuf> {
    Ok(approvals_in(&utils::get_user_state_dir()?))
}

/// The approvals' file in the state directory `state`.
fn approvals_in(state: &Path) -> PathBuf {
    state.join(APPROVALS)
}

/// The file in the state directory `state` that lists the project
/// databases synced by its owner.
fn databases_in(state: &Path) -> PathBuf {
    state.join(DATABASES)
}

/// Reads one of the records; an empty one when there is no file yet.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is damaged.
pub fn read_store<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).with_context(|| {
            format!(
                "{} is damaged; remove it and approve your projects again",
                path.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => {
            Err(e).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

/// Writes one of the records, readable by the user only.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn write_store<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    crate::atomic::write(path, serde_json::to_string_pretty(value)?, 0o600)?;
    utils::invalidate_run_caches();
    Ok(())
}

/// Locks a record for changing it, until the returned file is dropped.
/// Reading needs no lock: the file is replaced in one step.
///
/// # Errors
///
/// Returns an error if the lock file cannot be created or locked.
pub fn lock_store(store: &Path) -> Result<fs::File> {
    if let Some(dir) = store.parent() {
        fs::create_dir_all(dir)?;
    }
    let path = store.with_extension("lock");
    let lock = || {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.lock()?;
        std::io::Result::Ok(file)
    };
    lock().with_context(|| format!("Failed to lock {}", path.display()))
}

/// The name a directory is recorded under: its real path, so a link to a
/// project is the same project.
///
/// # Errors
///
/// Returns an error if the directory does not exist or its path is not
/// UTF-8 (it could then be mistaken for another one).
pub fn project_key(root: &Path) -> Result<String> {
    let path = root
        .canonicalize()
        .with_context(|| format!("Failed to find {}", root.display()))?;
    path_key(&path)
}

/// `path` as a record names it.
fn path_key(path: &Path) -> Result<String> {
    path.to_str().map(ToString::to_string).ok_or_else(|| {
        anyhow!("The path {} is not valid UTF-8", path.display())
    })
}

/// The name the `config.yaml` of the project recorded as `project` is
/// recorded under.
#[must_use]
pub fn config_key(project: &str) -> String {
    format!("{project}/.zoi/pkgs/config.yaml")
}

/// Whether the project at `root` was approved, with its `zoi.lua` as it is
/// now.
///
/// # Errors
///
/// Returns an error if the project or the approvals cannot be read.
pub fn is_approved(root: &Path) -> Result<bool> {
    is_approved_in(&utils::get_user_state_dir()?, root)
}

/// [`is_approved`] by the owner of the state directory `state`.
///
/// # Errors
///
/// As for [`is_approved`].
pub fn is_approved_in(state: &Path, root: &Path) -> Result<bool> {
    let approved: Approved = read_store(&approvals_in(state))?;
    let Some(recorded) = approved.get(&project_key(root)?) else {
        return Ok(false);
    };
    let path = root.join("zoi.lua");
    let content = fs::read(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(*recorded == content_hash(&content))
}

/// Records the content of the `config.yaml` of the project at `root` in
/// `approved`, or that it has none.
///
/// # Errors
///
/// Returns an error if the project or the file cannot be read.
pub fn approve_config(approved: &mut Approved, root: &Path) -> Result<()> {
    let key = config_key(&project_key(root)?);
    let path = apply_sysroot(root.canonicalize()?)
        .join(".zoi")
        .join("pkgs")
        .join("config.yaml");
    match fs::read(&path) {
        Ok(content) => {
            approved.insert(key, content_hash(&content));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            approved.remove(&key);
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read {}", path.display()));
        }
    }
    Ok(())
}

/// Whether the project at `root` was approved together with `content`, that
/// of its `config.yaml`.
///
/// # Errors
///
/// Returns an error if the project or the approvals cannot be read.
pub(crate) fn is_config_approved(root: &Path, content: &[u8]) -> Result<bool> {
    let state = utils::get_user_state_dir()?;
    if !is_approved_in(&state, root)? {
        return Ok(false);
    }
    let approved: Approved = read_store(&approvals_in(&state))?;
    Ok(approved
        .get(&config_key(&project_key(root)?))
        .is_some_and(|hash| *hash == content_hash(content)))
}

/// The package database of the project at `root`, whether or not it exists
/// or may be used.
#[must_use]
pub fn project_db_path(root: &Path) -> PathBuf {
    let mut path = apply_sysroot(root);
    path.extend(PROJECT_DB);
    path
}

/// The name the database at `db` is recorded under; `None` when it is
/// reached through a link inside the project, which could lead to another
/// project's.
fn database_key(root: &Path, db: &Path) -> Option<String> {
    let mut expected = apply_sysroot(root).canonicalize().ok()?;
    expected.extend(PROJECT_DB);
    let real = db.canonicalize().ok()?;
    (real == expected).then(|| path_key(&real).ok()).flatten()
}

/// The registries `zoi sync --local` of the owner of `state` synced into
/// the database of the project at `root`; `None` when it did not make it.
fn synced_registries_in(state: &Path, root: &Path) -> Option<SyncedRegistries> {
    let key = database_key(root, &project_db_path(root))?;
    // Damaged records vouch for nothing; the next local sync writes new ones.
    let mut records: BTreeMap<String, SyncedRegistries> =
        read_store(&databases_in(state)).unwrap_or_default();
    records.remove(&key)
}

/// Whether git tracks files in the database of the project at `root`: then a
/// `git pull` changes them, whoever made the database. `false` when git cannot
/// tell, as without git there is no pull either.
fn is_tracked_by_git(root: &Path) -> bool {
    let root = apply_sysroot(root);
    let in_repository = root.canonicalize().is_ok_and(|real| {
        real.ancestors().any(|dir| dir.join(".git").exists())
    });
    if !in_repository {
        return false;
    }
    let mut git = Command::new("git");
    // Set in a git hook, where they can name another repository or index, or
    // turn off the pattern below.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_LITERAL_PATHSPECS"
    ] {
        git.env_remove(name);
    }
    // In any case: `.ZOI` is the same directory on some systems. The
    // repository's own configuration must not start a program.
    let output = git
        .arg("-C")
        .arg(&root)
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z", "--"])
        .arg(":(icase).zoi")
        .stdin(Stdio::null())
        .output();
    output.is_ok_and(|output| {
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .any(is_in_database)
    })
}

/// Whether `path`, relative to a project and as git lists it, is in the
/// project's database, or is a link or submodule the database is in.
fn is_in_database(path: &str) -> bool {
    let path = path.to_lowercase();
    let database = PROJECT_DB.join("/");
    let within = |dir: &str, path: &str| {
        path.strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    !path.is_empty() && (within(&database, &path) || within(&path, &database))
}

/// Whether the user's own `zoi sync --local` made the database of the
/// project at `root`, and no `git pull` can have changed it since.
///
/// # Errors
///
/// Returns an error if there is no user state directory.
pub fn is_own_database(root: &Path) -> Result<bool> {
    Ok(
        synced_registries_in(&utils::get_user_state_dir()?, root).is_some()
            && !is_tracked_by_git(root)
    )
}

/// Records that the user's own `zoi sync --local` made the database of the
/// project at `root`, holding `registries`.
///
/// # Errors
///
/// Returns an error if the database is reached through a link or the record
/// cannot be written.
pub fn record_local_sync(
    root: &Path,
    registries: SyncedRegistries
) -> Result<()> {
    let db = project_db_path(root);
    let key = database_key(root, &db)
        .ok_or_else(|| anyhow!("{} is a link or is missing", db.display()))?;
    let path = databases_in(&utils::get_user_state_dir()?);
    let _lock = lock_store(&path)?;
    let mut records: BTreeMap<String, SyncedRegistries> =
        read_store(&path).unwrap_or_default();
    // Projects that are gone need no record.
    records.retain(|db, _| Path::new(db).exists());
    records.insert(key, registries);
    write_store(&path, &records)
}

/// Whether a project's database may be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseTrust {
    /// The user's own `zoi sync --local` made it, or the project is
    /// approved.
    Trusted,
    /// It came with the project.
    Unknown,
    /// Git tracks files in it, so a pull changes it.
    Tracked,
    /// It has its own copy of a registry the user configured, with this
    /// handle, which would take that one's place.
    Shadows(String)
}

/// Whether the owner of the state directory `state`, who configured the
/// registries `configured`, may use the database of the project at `root`.
///
/// A registry of the same handle and URL is fine in one the user synced:
/// that is how a project pins the revision of a registry.
#[must_use]
pub fn database_trust(
    state: &Path,
    root: &Path,
    configured: &[Registry]
) -> DatabaseTrust {
    let synced = synced_registries_in(state, root);
    if synced.is_none()
        // Without a `zoi.lua`, or with damaged approvals, nothing is.
        && !is_approved_in(state, root).unwrap_or(false)
    {
        return DatabaseTrust::Unknown;
    }
    // An approval covers `zoi.lua`, not what a pull does to the database.
    if is_tracked_by_git(root) {
        return DatabaseTrust::Tracked;
    }
    let db = project_db_path(root);
    let synced = synced.unwrap_or_default();
    let shadowed = configured.iter().find(|registry| {
        let handle = &registry.handle;
        !handle.is_empty()
            && (db.join(handle).exists()
                || db.join(format!("{handle}.db")).exists())
            && !synced.get(handle).is_some_and(|url| {
                crate::config::same_git_url(url, &registry.url)
            })
    });
    shadowed.map_or(DatabaseTrust::Trusted, |registry| {
        DatabaseTrust::Shadows(registry.handle.clone())
    })
}

/// Whether the database at `db` holds a registry: neither the lock of a
/// sync nor the index of installed packages (`local.db`) is one.
fn holds_registries(db: &Path) -> bool {
    fs::read_dir(db)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && !name.starts_with("local.db")
        })
}

/// An answer of [`usable_project_db`]: the database it is about, the
/// [`utils::run_cache_generation`] it was found in, and whether it may be
/// used.
type CachedAnswer = (PathBuf, u64, bool);

/// The database of the project at `root` when package resolution may use it
/// ([`database_trust`]). One that is ignored is named once, with what to
/// run.
///
/// # Errors
///
/// Returns an error if the configuration or the state directory cannot be
/// read.
pub fn usable_project_db(root: &Path) -> Result<Option<PathBuf>> {
    /// The last answer: it is asked for many times during a run.
    static LAST: Mutex<Option<CachedAnswer>> = Mutex::new(None);
    if projects_ignored() {
        return Ok(None);
    }
    let db = project_db_path(root);
    if !db.is_dir() {
        return Ok(None);
    }
    let generation = utils::run_cache_generation();
    let last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some((path, found_in, usable)) = last
        && path == db
        && found_in == generation
    {
        return Ok(usable.then_some(db));
    }
    let usable = holds_registries(&db)
        && match database_trust(
            &utils::get_user_state_dir()?,
            root,
            &crate::config::configured_registries()?
        ) {
            DatabaseTrust::Trusted => true,
            DatabaseTrust::Unknown => {
                crate::config::warn_once(&format!(
                    "ignoring {}, which you did not sync. Run 'zoi sync \
                     --local' to make your own.",
                    db.display()
                ));
                false
            }
            DatabaseTrust::Tracked => {
                crate::config::warn_once(&format!(
                    "ignoring {}: git tracks files in it, so a pull can \
                     change it. Run 'git rm -r --cached .zoi/pkgs/db' and \
                     'zoi sync --local' to make your own.",
                    db.display()
                ));
                false
            }
            DatabaseTrust::Shadows(handle) => {
                crate::config::warn_once(&format!(
                    "ignoring {}: it has a copy of your registry '{handle}'. \
                     Run 'zoi sync --local' to make your own.",
                    db.display()
                ));
                false
            }
        };
    *LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((db.clone(), generation, usable));
    Ok(usable.then_some(db))
}

/// Which files count as the database's.
#[cfg(test)]
mod tests {
    use super::is_in_database;

    #[test]
    fn a_database_is_tracked_by_its_files_or_a_directory_above() {
        for path in [
            ".zoi/pkgs/db/reg/repo.yaml",
            ".ZOI/pkgs/DB/reg.db",
            ".zoi/pkgs/db",
            ".zoi/pkgs",
            ".zoi"
        ] {
            assert!(is_in_database(path), "{path}");
        }
        for path in ["", ".zoi/pkgs/config.yaml", ".zoi/pkgs/dbs", ".zo"] {
            assert!(!is_in_database(path), "{path}");
        }
    }
}
