//! `zoi system snapshot status`, `diff` and `restore`: what changed since a
//! btrfs snapshot of `/`, and getting single files back from it (see
//! [`zoi_system::snapshot_files`]).
//!
//! They run here rather than in `zoid`, which would answer nobody else while
//! it compares a whole system. Snapshots hold files only root may read
//! (`/etc/shadow`), so they need root.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use colored::Colorize;
use zoi_core::types::{InstallManifest, Scope};
use zoi_resolver::local;
use zoi_system::snapshot::{SnapshotManager, SystemRunner};
use zoi_system::snapshot_files::{self, Change, Difference};

/// The longest file whose lines are compared, in bytes.
const MAX_TEXT: u64 = 1024 * 1024;

/// The snapshots of the running system.
///
/// # Errors
///
/// Returns an error without root, or if the system has no snapshots.
fn manager(runner: &SystemRunner) -> Result<SnapshotManager<'_>> {
    if !zoi_core::utils::is_effective_root() {
        bail!("Snapshots hold files only root may read: run this as root.");
    }
    SnapshotManager::detect(runner)
        .map_err(|reason| anyhow!("No snapshots: {reason}."))
}

/// The root to compare with: that of snapshot `to`, or the running system.
fn other_root(
    manager: &SnapshotManager<'_>,
    to: Option<u32>
) -> Result<PathBuf> {
    to.map_or_else(|| Ok(PathBuf::from("/")), |to| manager.files_of(to))
}

/// The packages installed in the system at `root`.
fn packages_in(root: &Path) -> Result<Vec<InstallManifest>> {
    if root == Path::new("/") {
        return local::get_installed_manifests_in_scope(Scope::System);
    }
    // There was none before: a `SnapshotManager` needs that.
    zoi_core::sysroot::set_sysroot(root.to_path_buf());
    let packages = local::get_installed_manifests_in_scope(Scope::System);
    zoi_core::sysroot::clear_sysroot();
    packages
}

/// The version of each package in `packages`, by a name that tells
/// sub-packages and registries apart.
fn versions(packages: &[InstallManifest]) -> BTreeMap<String, String> {
    packages
        .iter()
        .map(|package| {
            (
                zoi_uninstall::unversioned_manifest_source(package),
                zoi_core::version::display_version(
                    package.epoch,
                    &package.version,
                    &package.revision
                )
            )
        })
        .collect()
}

/// One line for each package that is not the same in `new` as in `old`.
fn package_changes(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>
) -> Vec<String> {
    let mut lines: Vec<(&String, String)> = Vec::new();
    for (name, before) in old {
        match new.get(name) {
            None => lines.push((name, format!("- {name} {before}"))),
            Some(after) if after != before => {
                lines.push((name, format!("~ {name} {before} -> {after}")));
            }
            Some(_) => {}
        }
    }
    for (name, after) in new {
        if !old.contains_key(name) {
            lines.push((name, format!("+ {name} {after}")));
        }
    }
    lines.sort_by_key(|(name, _)| *name);
    lines.into_iter().map(|(_, line)| line).collect()
}

/// `change` on one line: `+` for added, `-` for removed, `~` for changed.
fn file_line(change: &Change) -> String {
    let slash = if change.is_dir && change.path != Path::new("/") {
        "/"
    } else {
        ""
    };
    let path = change.path.display();
    match &change.difference {
        Difference::Added => format!("+ {path}{slash}"),
        Difference::Removed => format!("- {path}{slash}"),
        Difference::Changed(what) => {
            format!("~ {path}{slash} ({})", what.join(", "))
        }
    }
}

/// Prints `line` in the colour of its first character.
fn print_line(line: &str) {
    println!(
        "{}",
        match line.chars().next() {
            Some('+') => line.green(),
            Some('-') => line.red(),
            _ => line.yellow()
        }
    );
}

/// `zoi system snapshot status`: the packages and files that are not the
/// same in snapshot `to` (or the running system) as in snapshot `number`.
///
/// # Errors
///
/// Returns an error without root, if a snapshot does not exist or something
/// cannot be read.
pub fn status(number: u32, to: Option<u32>) -> Result<()> {
    let runner = SystemRunner;
    let manager = manager(&runner)?;
    let old = manager.files_of(number)?;
    let new = other_root(&manager, to)?;
    let packages = package_changes(
        &versions(&packages_in(&old)?),
        &versions(&packages_in(&new)?)
    );
    let files = snapshot_files::compare(&old, &new, &[])?;
    println!("{} ({})", "Packages".bold(), packages.len());
    for line in &packages {
        print_line(line);
    }
    println!("\n{} ({})", "Files".bold(), files.len());
    for change in &files {
        print_line(&file_line(change));
    }
    Ok(())
}

/// `zoi system snapshot diff`: the changed lines of the files at and below
/// `paths` (all without any), from snapshot `number` to snapshot `to` (or
/// the running system).
///
/// # Errors
///
/// Returns an error without root, if a snapshot or path does not exist or
/// something cannot be read.
pub fn diff(number: u32, to: Option<u32>, paths: &[PathBuf]) -> Result<()> {
    let runner = SystemRunner;
    let manager = manager(&runner)?;
    let old = manager.files_of(number)?;
    let new = other_root(&manager, to)?;
    let changes = snapshot_files::compare(&old, &new, paths)?;
    if changes.is_empty() {
        println!("Nothing changed.");
    }
    for change in &changes {
        println!("{}", file_line(change).bold());
        if change.is_dir {
            continue;
        }
        let (Some(before), Some(after)) = (
            snapshot_files::text_of(&old, &change.path, MAX_TEXT)?,
            snapshot_files::text_of(&new, &change.path, MAX_TEXT)?
        ) else {
            continue;
        };
        // The first two lines name the files, as the line above does.
        let patch = diffy::create_patch(&before, &after).to_string();
        for line in patch.lines().skip(2) {
            match line.chars().next() {
                Some('+' | '-') => print_line(line),
                _ => println!("{line}")
            }
        }
    }
    Ok(())
}

/// The installed packages that own something in `changes`.
fn owners(changes: &[Change], packages: &[InstallManifest]) -> Vec<String> {
    let files: HashSet<String> = changes
        .iter()
        .map(|change| format!("${{usrroot}}{}", change.path.display()))
        .collect();
    let mut owners: Vec<String> = packages
        .iter()
        .filter(|p| p.installed_files.iter().any(|f| files.contains(f)))
        .map(|p| p.name.clone())
        .collect();
    owners.sort();
    owners.dedup();
    owners
}

/// `zoi system snapshot restore`: brings the files at and below `paths` in
/// the running system back to what they are in snapshot `number`, after
/// asking (unless `yes`). What only the running system has stays.
///
/// # Errors
///
/// Returns an error without root, in a booted snapshot, if the snapshot or a
/// path does not exist, or if something could not be restored.
pub fn restore(number: u32, paths: &[PathBuf], yes: bool) -> Result<()> {
    let runner = SystemRunner;
    let manager = manager(&runner)?;
    if manager.layout().booted_snapshot().is_some() {
        bail!(
            "The system runs from a snapshot, which cannot be changed. Roll \
             back to it with 'zoi system snapshot rollback'."
        );
    }
    let old = manager.files_of(number)?;
    let live = Path::new("/");
    let (changes, kept): (Vec<Change>, Vec<Change>) =
        snapshot_files::compare(&old, live, paths)?
            .into_iter()
            .partition(Change::is_restorable);
    if !kept.is_empty() {
        println!("These stay as they are:");
        for change in &kept {
            println!("  {}", file_line(change));
        }
    }
    if changes.is_empty() {
        println!("There is nothing to restore.");
        return Ok(());
    }
    println!("Restored from snapshot {number} is:");
    for change in &changes {
        println!("  {}", change.path.display().to_string().cyan());
    }
    let owners = owners(&changes, &packages_in(live)?);
    if !owners.is_empty() {
        println!(
            "{} some of these belong to installed packages ({}), which may \
             not work with older files.",
            "Warning:".yellow(),
            owners.join(", ")
        );
    }
    if !zoi_core::utils::ask_for_confirmation("Replace what is there now?", yes)
    {
        println!("Nothing was restored.");
        return Ok(());
    }

    let _lock = crate::pkg::lock::acquire_lock()?;
    let _snapshots = manager.lock()?;
    let mut failed = 0;
    for change in &changes {
        if let Err(e) = snapshot_files::restore(&old, live, change) {
            eprintln!("{} {e:#}", "Error:".red());
            failed += 1;
        }
    }
    println!("Restored {} of {}.", changes.len() - failed, changes.len());
    if failed > 0 {
        bail!("{failed} could not be restored.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_are_compared_by_version() {
        let packages = |list: &[(&str, &str)]| -> BTreeMap<String, String> {
            list.iter()
                .map(|(name, version)| {
                    ((*name).to_string(), (*version).to_string())
                })
                .collect()
        };
        assert_eq!(
            package_changes(
                &packages(&[("bash", "5.2-1"), ("old", "1-1"), ("vim", "9-1")]),
                &packages(&[("bash", "5.3-1"), ("new", "2-1"), ("vim", "9-1")])
            ),
            ["~ bash 5.2-1 -> 5.3-1", "+ new 2-1", "- old 1-1"]
        );
    }

    #[test]
    fn a_change_is_one_line() {
        let line = |path: &str, difference, is_dir| {
            file_line(&Change {
                path: path.into(),
                difference,
                is_dir
            })
        };
        assert_eq!(line("/srv/new", Difference::Added, true), "+ /srv/new/");
        assert_eq!(line("/etc/x", Difference::Removed, false), "- /etc/x");
        assert_eq!(
            line("/", Difference::Changed(vec!["mode", "owner"]), true),
            "~ / (mode, owner)"
        );
    }
}
