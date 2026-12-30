//! Damaged databases: said by what only reads, made again by what may write.
//!
//! Nothing but speed depends on them. Which packages are installed, with
//! their files and the reason for each, is in the package store, what is
//! pinned and the history of transactions in files of their own, and what a
//! registry has in its tree.

use std::path::PathBuf;

use colored::Colorize;

use crate::pkg;
use crate::pkg::db::{self, Condition};

/// Warns that the database of installed packages could not be made again.
fn warn(error: &anyhow::Error) {
    eprintln!(
        "{} The database of installed packages is damaged, and could not be \
         made again: {error:#}",
        "Warning:".yellow()
    );
}

/// Makes the database of installed packages again if it is damaged, and says
/// so. Only while holding Zoi's lock. A failure is a warning, as Zoi works
/// without it.
pub(crate) fn repair_installed() {
    let begins = || {
        eprintln!(
            "{} Making the database of installed packages...",
            "::".bold().blue()
        );
    };
    match pkg::uninstall::database::repair(begins) {
        Ok(Some(rebuilt)) => {
            if let Some(old) = rebuilt.damaged {
                eprintln!(
                    "{} The database of installed packages was damaged and \
                     has been made again. The old one is kept as {}. {}",
                    "Warning:".yellow(),
                    old.display(),
                    pkg::uninstall::database::LOST
                );
            }
        }
        Ok(None) => {}
        Err(e) => warn(&e)
    }
}

/// Makes the databases again that are damaged (see [`repair_installed`]).
pub(crate) fn repair() {
    repair_installed();
    if let Err(e) = pkg::sync::repair_indexes(false) {
        eprintln!(
            "{} The index of a registry is damaged, and could not be made \
             again: {e:#}",
            "Warning:".yellow()
        );
    }
}

/// The databases that a quick look finds damaged. With `thoroughly`, all of
/// each that is not large is looked at.
pub(crate) fn damaged(thoroughly: bool) -> Vec<PathBuf> {
    /// `PRAGMA quick_check` reads about 40 MB in a second.
    const LARGE: u64 = 16 << 20;

    let is_damaged = |path: &PathBuf| match db::condition(path) {
        Condition::Damaged => true,
        Condition::Empty => false,
        Condition::Good => {
            thoroughly
                && path.metadata().is_ok_and(|file| file.len() <= LARGE)
                && !db::is_whole(path)
        }
    };
    db::get_db_path("local")
        .into_iter()
        .chain(
            pkg::sync::synced_indexes()
                .into_iter()
                .map(|(_, path)| path)
        )
        .filter(is_damaged)
        .collect()
}

/// Whether the database at `path` is the system's, and this is not root.
pub(crate) fn needs_root(path: &std::path::Path) -> bool {
    !pkg::utils::is_effective_root()
        && path.starts_with(zoi_core::utils::get_system_data_dir())
}

/// Warns of damaged databases, with what makes them again.
pub(crate) fn warn_damaged() {
    for path in damaged(false) {
        let sudo = if needs_root(&path) { "sudo " } else { "" };
        eprintln!(
            "{} The database {} is damaged. Zoi works without it, but slower. \
             '{sudo}zoi doctor --rebuild-db' makes it again.",
            "Warning:".yellow(),
            path.display()
        );
    }
}
