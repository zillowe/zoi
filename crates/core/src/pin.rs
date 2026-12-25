use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::types::Scope;

/// What a lock (`zoi pin`) allows for its package. Every operation that
/// resolves packages (install, update, dependency resolution) treats it as
/// a constraint, and a plan that needs something else fails naming it.
#[derive(
    Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum LockKind {
    /// Only the recorded version (`zoi pin foo`, `zoi pin foo 1.2`). Pins
    /// written before lock kinds existed are of this kind.
    #[default]
    Keep,
    /// Only versions in the recorded range (`zoi pin foo@<2`,
    /// `zoi pin foo --max 1.9`).
    Range,
    /// No version at all (`zoi pin --forbid foo`).
    Forbid
}

impl LockKind {
    /// The kind's name, as `zoi pin list` shows it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LockKind::Keep => "keep",
            LockKind::Range => "range",
            LockKind::Forbid => "forbid"
        }
    }
}

/// A lock on a package, by name: see [`LockKind`].
///
/// Stored in `pinned.json` as `{ "source": name, "kind": ..., "version":
/// ... }`; entries without a kind (the format before lock kinds) are
/// [`LockKind::Keep`] locks, so old files keep working unchanged.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PinnedPackage {
    /// The package's name (a lock covers every sub-package).
    pub source: String,
    /// The version (`Keep`) or version requirement (`Range`); empty for
    /// `Forbid`.
    #[serde(default)]
    pub version: String,
    /// What the lock allows.
    #[serde(default)]
    pub kind: LockKind
}

impl PinnedPackage {
    /// Whether the lock is on the package `name` (names compare
    /// case-insensitively, as package requests do).
    #[must_use]
    pub fn is_for(&self, name: &str) -> bool {
        self.source.eq_ignore_ascii_case(name)
    }

    /// Whether the lock allows `version`. `in_range(version, requirement)`
    /// reads a `Range` lock's requirement (the solver's syntax, which this
    /// crate does not parse). A `Keep` lock matches its version with or
    /// without a revision or epoch (`1.2`, `1.2-3`, `1_1.2-3`).
    pub fn allows(
        &self,
        version: &str,
        in_range: impl Fn(&str, &str) -> bool
    ) -> bool {
        match self.kind {
            LockKind::Keep => same_version(&self.version, version),
            LockKind::Range => in_range(version, &self.version),
            LockKind::Forbid => false
        }
    }

    /// The lock as a sentence fragment: `pinned to 1.2`, `held to <2`,
    /// `forbidden`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self.kind {
            LockKind::Keep => format!("pinned to {}", self.version),
            LockKind::Range => format!("held to {}", self.version),
            LockKind::Forbid => "forbidden".to_string()
        }
    }

    /// The command that removes the lock.
    #[must_use]
    pub fn unpin_command(&self) -> String {
        format!("zoi unpin {}", self.source)
    }
}

/// Whether two versions name the same upstream version, ignoring an epoch
/// or revision either one carries.
fn same_version(a: &str, b: &str) -> bool {
    /// The upstream version of `v`. The day of a date (`2026-12-07`) is no
    /// revision.
    fn upstream(v: &str) -> &str {
        let (_, rest) = crate::version::split_epoch(v);
        let (version, revision) = crate::version::split_revision(rest);
        let digits = |part: &str, count: usize| {
            part.len() == count && part.bytes().all(|c| c.is_ascii_digit())
        };
        let is_date = revision.is_some_and(|day| digits(day, 2))
            && version.split_once('-').is_some_and(|(year, month)| {
                digits(year, 4) && digits(month, 2)
            });
        if is_date { rest } else { version }
    }
    a == b || upstream(a) == upstream(b)
}

/// Returns the path to the `pinned.json` file in the user's Zoi directory.
fn get_pinned_json_path() -> Result<PathBuf, io::Error> {
    let zoi_dir =
        crate::utils::get_user_state_dir().map_err(io::Error::other)?;
    if !zoi_dir.exists() {
        fs::create_dir_all(&zoi_dir)?;
    }
    Ok(zoi_dir.join("pinned.json"))
}

/// Loads the locks from `pinned.json`.
///
/// # Errors
///
/// Returns an `io::Error` if the home directory cannot be found, if creating
/// the `.zoi` directory fails, or if reading the `pinned.json` file fails.
/// A damaged file is an error of the kind `InvalidData`: without it, locked
/// packages would be upgraded.
pub fn get_pinned_packages() -> Result<Vec<PinnedPackage>, io::Error> {
    read_locks(&get_pinned_json_path()?)
}

/// Loads the locks root made with `zoi pin`, which hold the system's packages
/// for everyone. None when they are the caller's own, which
/// [`get_pinned_packages`] returns.
///
/// # Errors
///
/// Returns an `io::Error` if the file is there but cannot be read.
pub fn get_system_pinned_packages() -> Result<Vec<PinnedPackage>, io::Error> {
    let path = crate::utils::get_system_state_dir().join("pinned.json");
    if get_pinned_json_path().is_ok_and(|own| own == path) {
        return Ok(Vec::new());
    }
    read_locks(&path)
}

/// Loads the locks from the file `path`; none when it does not exist.
fn read_locks(path: &Path) -> Result<Vec<PinnedPackage>, io::Error> {
    if !path.exists() {
        return Ok(Vec::new());
    }

    let contents = fs::read_to_string(path)?;
    serde_json::from_str(&contents).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the pins in {} cannot be read: {e}. Repair the file, or \
                 delete it to remove every pin",
                path.display()
            )
        )
    })
}

/// Saves the locks to `pinned.json`.
///
/// # Errors
///
/// Returns an `io::Error` if the home directory cannot be found, if creating
/// the `.zoi` directory fails, or if writing to `pinned.json` fails.
pub fn write_pinned_packages(
    packages: &[PinnedPackage]
) -> Result<(), io::Error> {
    let path = get_pinned_json_path()?;
    let contents = serde_json::to_string_pretty(packages)?;
    crate::atomic::write(&path, contents, 0o644)
        .map_err(|e| io::Error::other(format!("{e:#}")))
}

/// The lock on the package `name`, if there is one.
///
/// # Errors
///
/// Returns an `io::Error` if loading the locks fails.
pub fn lock_for(name: &str) -> Result<Option<PinnedPackage>, io::Error> {
    Ok(get_pinned_packages()?.into_iter().find(|p| p.is_for(name)))
}

/// The lock on the package `name` installed in `scope`, if there is one: the
/// caller's, else for a package of the system root's, which updating it
/// respects.
///
/// # Errors
///
/// Returns an `io::Error` if loading the locks fails.
pub fn lock_for_scope(
    name: &str,
    scope: Scope
) -> Result<Option<PinnedPackage>, io::Error> {
    let own = lock_for(name)?;
    if own.is_some() || scope != Scope::System {
        return Ok(own);
    }
    Ok(get_system_pinned_packages()?
        .into_iter()
        .find(|p| p.is_for(name)))
}

/// Retrieves the pinned version for a given source, if it has a `Keep`
/// lock.
///
/// # Errors
///
/// Returns an `io::Error` if loading the pinned packages fails.
pub fn get_pinned_version(source: &str) -> Result<Option<String>, io::Error> {
    Ok(lock_for(source)?
        .filter(|p| p.kind == LockKind::Keep)
        .map(|p| p.version))
}

/// Checks if a package has a lock of any kind.
///
/// `zoi pin` records the package's name, so `source` should be the resolved
/// package name (`foo`, not `@core/foo` or `foo:bin`); a pin covers every
/// sub-package of the package. Names are compared case-insensitively, as
/// package requests are.
///
/// # Errors
///
/// Returns an `io::Error` if loading the pinned packages fails.
pub fn is_pinned(source: &str) -> Result<bool, io::Error> {
    Ok(lock_for(source)?.is_some())
}
