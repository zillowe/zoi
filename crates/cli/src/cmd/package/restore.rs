//! Implementation of the `package restore` command.
//!
//! Gives the files of installed packages the modes, owners, groups,
//! capabilities and `SELinux` labels they were installed with, and puts back
//! their links and directories.

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::install::restore::{self, Restored};
use crate::pkg::types;

/// Arguments for the `zoi package restore` command.
#[derive(clap::Parser, Debug)]
pub struct RestoreCommand {
    /// The packages whose files are put back.
    #[arg(value_name = "PACKAGES", required_unless_present = "all")]
    pub packages: Vec<String>,

    /// Put back the files of every installed package.
    #[arg(long, conflicts_with = "packages")]
    pub all: bool,

    /// Only packages of this scope.
    #[arg(long, value_enum)]
    pub scope: Option<crate::cli::SetupScope>
}

/// Runs the restore command.
///
/// # Errors
///
/// Returns an error if no package matches, the packages cannot be read, or
/// something could not be put back.
pub fn run(cmd: &RestoreCommand) -> Result<()> {
    let manifests =
        super::verify::installed_packages(&cmd.packages, cmd.scope)?;
    if manifests.is_empty() {
        return Err(anyhow!("No installed packages matched."));
    }
    let (as_root, here): (Vec<_>, Vec<_>) =
        manifests.into_iter().partition(|manifest| {
            zoi_core::utils::system_scope_needs_escalation(manifest.scope)
        });
    let mut result = if here.is_empty() {
        Ok(())
    } else {
        restore_all(&here)
    };
    if !as_root.is_empty() {
        result = result.and(crate::pkg::helper::run_helper_as_root(
            "restore-files",
            &as_root
        ));
    }
    result
}

/// Puts back the files of `manifests`, and tells what was done.
///
/// # Errors
///
/// Returns an error if a package cannot be read, or something could not be
/// put back.
pub fn restore_all(manifests: &[types::InstallManifest]) -> Result<()> {
    let mut bad = 0;
    let mut damaged = Vec::new();
    for manifest in manifests {
        let done = restore::restore(manifest)?;
        tell(manifest, &done);
        bad += done.failed.len();
        if !done.damaged.is_empty() {
            damaged.push(match &manifest.sub_package {
                Some(sub) => {
                    format!("@{}/{}:{sub}", manifest.repo, manifest.name)
                }
                None => format!("@{}/{}", manifest.repo, manifest.name)
            });
        }
    }
    if !damaged.is_empty() {
        return Err(anyhow!(
            "files are damaged. Install again: zoi install --force {}",
            damaged.join(" ")
        ));
    }
    if bad > 0 {
        return Err(anyhow!("{bad} file(s) could not be put back"));
    }
    Ok(())
}

/// Prints what was done for a package.
fn tell(manifest: &types::InstallManifest, done: &Restored) {
    println!("{}", super::verify::heading(manifest));
    for (path, was) in &done.restored {
        println!("  {}: {path}: {was}", "restored".green());
    }
    for (path, why) in &done.failed {
        println!("  {}: {path}: {why}", "failed".red().bold());
    }
    for (path, why) in &done.damaged {
        println!("  {}: {path}: {why}", "damaged".red().bold());
    }
    if done.restored.is_empty() && done.is_whole() {
        println!("  {}", "nothing to do".green());
    }
}
