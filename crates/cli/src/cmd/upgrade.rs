//! Logic for the `upgrade` command.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg;
use crate::pkg::types::{InstallManifest, Scope};

/// Run the upgrade command.
///
/// # Errors
///
/// Returns an error if the upgrade fails, and the errors
/// `managed_by_package_manager` and `already_on_latest` when nothing was
/// upgraded for that reason (already told to the user).
pub fn run(
    branch: &str,
    status: &str,
    number: &str,
    force: bool,
    tag: Option<String>,
    custom_branch: Option<String>
) -> Result<()> {
    if let Ok(exe) = std::env::current_exe()
        && let Ok(installed) = pkg::local::get_installed_packages()
        && let Some(managed) = find_managing_package(&exe, &installed)
    {
        if !force {
            print_zoi_managed_guidance(&managed);
            return Err(anyhow!("managed_by_package_manager"));
        }
        println!(
            "{}{}",
            "Warning: ".yellow().bold(),
            format!(
                "Forcing a self-upgrade of a binary managed by the {} \
                 package; Zoi's records for it will no longer match the \
                 binary until it is updated with 'zoi update'.",
                managed.source
            )
            .yellow()
        );
    }

    println!("{} Upgrading Zoi...", "::".bold().blue());

    pkg::upgrade::run(branch, status, number, force, tag, custom_branch)
}

/// Whether there is a newer Zoi and what would bring it, without upgrading:
/// `zoi upgrade --check`. `latest` is only looked for when this binary is
/// upgraded by `zoi upgrade`: its package manager knows better otherwise.
///
/// # Errors
///
/// Returns an error if the place of this binary, the installed packages or
/// the releases cannot be read.
pub fn check(
    branch: &str,
    status: &str,
    number: &str
) -> Result<serde_json::Value> {
    let exe = std::env::current_exe()?;
    let installed = pkg::local::get_installed_packages()?;
    let (managed_by, command, scope) =
        if let Some(managed) = find_managing_package(&exe, &installed) {
            let command = format!("zoi update {}", managed.sources());
            (Some(managed.source), Some(command), managed.scope)
        } else if let Some(manager) = pkg::upgrade::package_manager(&exe) {
            let command = pkg::upgrade::manager_command(manager);
            (
                Some(manager.to_string()),
                command.map(str::to_string),
                Scope::System
            )
        } else {
            // The new binary is put next to the old one first.
            let mine = exe.parent().is_some_and(|dir| {
                tempfile::Builder::new().tempfile_in(dir).is_ok()
            });
            let scope = if mine { Scope::User } else { Scope::System };
            (None, Some("zoi upgrade".to_string()), scope)
        };
    let (latest, newer) = if managed_by.is_some() {
        (None, false)
    } else {
        let (latest, newer) = pkg::upgrade::latest(branch, status, number)?;
        (Some(latest), newer)
    };
    Ok(serde_json::json!({
        "schema": "zoi.upgrade.v1",
        "current": number,
        "latest": latest,
        "newer": newer,
        "managed_by": managed_by,
        "command": command,
        "scope": if scope == Scope::System { "system" } else { "user" },
    }))
}

/// Says what [`check`] found.
pub fn print_check(found: &serde_json::Value) {
    let text = |name: &str| {
        found
            .get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    };
    let sudo = if text("scope") == "system" {
        "sudo "
    } else {
        ""
    };
    if let Some(manager) =
        found.get("managed_by").and_then(serde_json::Value::as_str)
    {
        println!("Zoi {} was installed by {manager}.", text("current"));
        if manager.starts_with('@') {
            println!(
                "Update it with '{}'.",
                format!("{sudo}{}", text("command")).cyan()
            );
        } else if !text("command").is_empty() {
            println!("Update it with '{}'.", text("command").cyan());
        }
    } else if found.get("newer") == Some(&serde_json::Value::Bool(true)) {
        println!(
            "Zoi {} is available ({} is installed). Get it with '{}'.",
            text("latest").green(),
            text("current"),
            format!("{sudo}{}", text("command")).cyan()
        );
    } else {
        println!("Zoi {} is the latest version.", text("current"));
    }
}

/// An installed Zoi package that owns the running `zoi` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagingPackage {
    /// Source of the owning package, e.g. `@core/zoi`.
    pub source: String,
    /// Scope the package is installed in.
    pub scope: Scope,
    /// Source of the installed `zoid` package in the same scope and
    /// repository, if any, which should be updated together with Zoi.
    pub daemon_source: Option<String>
}

impl ManagingPackage {
    /// What to update: Zoi, and its daemon where that is installed.
    #[must_use]
    pub fn sources(&self) -> String {
        match &self.daemon_source {
            Some(daemon) => format!("{} {daemon}", self.source),
            None => self.source.clone()
        }
    }
}

/// Returns the installed package whose recorded files include `exe`, i.e. a
/// `zoi` binary installed and tracked by Zoi itself (such as `@core/zoi` from
/// Zoidberg).
///
/// Such a binary must be updated with `zoi update`, which keeps the package's
/// manifest, file index and database record in step with the files.
/// `zoi upgrade` replaces the binary in place and would leave them stale.
#[must_use]
pub fn find_managing_package(
    exe: &Path,
    installed: &[InstallManifest]
) -> Option<ManagingPackage> {
    let exe = canonical(exe);
    let owner = installed.iter().find(|manifest| {
        manifest.name == "zoi" && owned_files(manifest).any(|f| f == exe)
    })?;

    let daemon_source = installed
        .iter()
        .find(|m| {
            m.name == "zoid" && m.scope == owner.scope && m.repo == owner.repo
        })
        .map(package_source);

    Some(ManagingPackage {
        source: package_source(owner),
        scope: owner.scope,
        daemon_source
    })
}

/// Returns the absolute paths of the files `manifest` installed.
fn owned_files(manifest: &InstallManifest) -> impl Iterator<Item = PathBuf> {
    let version_dir = pkg::local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .ok();
    let scope = manifest.scope;
    manifest.installed_files.iter().filter_map(move |file| {
        let version_dir = version_dir.as_ref()?;
        pkg::utils::expand_placeholders(file, version_dir, scope)
            .ok()
            .map(|p| canonical(Path::new(&p)))
    })
}

/// Resolves symlinks where possible, so a binary reached through a link
/// still matches the recorded file.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Formats a manifest as an unversioned package source (`@repo/name`), so
/// `zoi update` moves it to the newest version.
fn package_source(manifest: &InstallManifest) -> String {
    format!("@{}/{}", manifest.repo, manifest.name)
}

/// Explains that this Zoi is a Zoi-managed package and how to update it.
fn print_zoi_managed_guidance(managed: &ManagingPackage) {
    let sources = managed.sources();
    let sudo = if managed.scope == Scope::System {
        "sudo "
    } else {
        ""
    };
    eprintln!(
        "{}{}",
        "Warning: ".yellow().bold(),
        format!(
            "This Zoi binary is managed by Zoi itself (package {}).",
            managed.source
        )
        .yellow()
    );
    eprintln!(
        "Update it with '{}', which keeps Zoi's records of the package in \
         step with the files.",
        format!("{sudo}zoi update {sources}").cyan()
    );
    eprintln!(
        "To self-upgrade the binary anyway, run with the '{}' flag.",
        "--force".cyan()
    );
}
