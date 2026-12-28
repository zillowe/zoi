//! The settings and files that an application keeps for the user, all in one
//! folder: how much they are, deleting them, keeping a copy in a file and
//! bringing that back. Everybody on a computer has their own, also of an
//! application that is for everyone.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod archive;
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[path = "data/nowhere.rs"]
mod archive;

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{Flatpak, is_id};
use crate::process::{Said, Stopper, plain};

/// The version of the copies that are made here.
const FORMAT: u32 = 1;

/// What a copy says of itself, at its start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    /// The version of how it is made.
    format: u32,
    /// The ID of the application.
    pub id: String,
    /// The version of that.
    pub version: Option<String>,
    /// When it was made, in seconds since 1970.
    pub made: i64,
    /// The bytes of all files in it.
    pub bytes: u64,
    /// How many files and folders are in it.
    pub count: u64
}

impl Label {
    /// The one of a copy of what the application `id` has, with its
    /// `version`, that is `made` now.
    #[must_use]
    pub fn new(id: &str, version: Option<String>, made: i64) -> Self {
        Self {
            format: FORMAT,
            id: id.to_string(),
            version,
            made,
            bytes: 0,
            count: 0
        }
    }
}

/// What the copy in the file `path` says of itself.
///
/// # Errors
///
/// Returns an error if it is no copy that was made here.
pub fn read_label(path: &Path) -> Result<Label> {
    let mut label = archive::read_label(path)?;
    label.version = label.version.as_deref().map(plain);
    Ok(label)
}

/// How many bytes the application `id` keeps in `dir`; `None` if nothing.
///
/// # Errors
///
/// Returns why that cannot be told.
pub fn kept(id: &str, dir: &Path) -> Result<Option<u64>> {
    ensure!(is_id(id), "This is not the ID of an application.");
    let own = dir.join(id);
    match fs::symlink_metadata(&own) {
        Ok(meta) if meta.is_dir() => Ok(Some(crate::upkeep::size_of(&own))),
        Ok(_) => bail!(
            "{} leads to another place, so it is left alone here.",
            own.display()
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into())
    }
}

impl Flatpak {
    /// Makes sure that the application `id` does not run: what it has open is
    /// not whole.
    fn ensure_closed(&self, id: &str) -> Result<()> {
        let running = self.ask(&["ps", "--columns=application"])?;
        ensure!(
            !running.lines().any(|line| line.trim() == id),
            "It is running, maybe in the background. Close it first."
        );
        Ok(())
    }

    /// Deletes what the installed application `id` keeps in `dir`. What the
    /// user allowed it stays.
    ///
    /// # Errors
    ///
    /// Returns an error if it runs, or something could not be deleted.
    pub fn clear_data(&self, id: &str, dir: &Path) -> Result<()> {
        ensure!(kept(id, dir)?.is_some(), "It has kept nothing.");
        self.ensure_closed(id)?;
        archive::delete_all(&dir.join(id))
    }

    /// Makes a copy of what the application of `label` keeps in `dir`, as the
    /// file `to`. Its cache is not in it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when `stopper` cancelled it, and
    /// an error if it runs, or not everything could be read or written. There
    /// is no new file then.
    pub fn keep_data(
        &self,
        label: &Label,
        dir: &Path,
        to: &Path,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<()> {
        let id = &label.id;
        ensure!(kept(id, dir)?.is_some(), "It has kept nothing.");
        self.ensure_closed(id)?;
        archive::keep(&dir.join(id), to, label, stopper, say, &|| {
            self.ensure_closed(id)
        })
    }

    /// Puts what is in the copy `from`, which said `label` of itself, in the
    /// place of what that application keeps in `dir`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when `stopper` cancelled it, and
    /// an error if it runs, or the copy is not whole or another one by now.
    /// Everything is as it was then, unless the error says otherwise.
    pub fn bring_data(
        &self,
        label: &Label,
        dir: &Path,
        from: &Path,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<()> {
        ensure!(
            read_label(from)? == *label,
            "The file is not the one you were shown any more."
        );
        // Also makes sure that it is no link.
        kept(&label.id, dir)?;
        self.ensure_closed(&label.id)?;
        archive::bring(from, dir, label, stopper, say, &|| {
            self.ensure_closed(&label.id)
        })
    }
}
