//! Post-upgrade hooks that failed.
//!
//! The package is upgraded by the time its hook runs, so the next update has
//! nothing to install. While a hook runs, and until it worked, its build has
//! a mark in the store. `zoi update` runs the hooks of marked packages again,
//! after what it updates, and `zoi doctor` names them.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use zoi_core::types::{Hooks, InstallManifest, Scope};
use zoi_hooks::{self as hooks, HookType};

use crate::pkg::{local, uninstall};

/// The file in a build's directory of the store that marks it.
const MARK: &str = "post-upgrade-failed";

/// What `zoi helper post-upgrade-hooks` runs.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct PostUpgrade {
    /// The hooks of the package.
    pub hooks: Hooks,
    /// Its new build.
    pub manifest: InstallManifest
}

/// Where the mark of the build `manifest` is.
///
/// # Errors
///
/// Returns an error if the store cannot be located.
fn mark_of(manifest: &InstallManifest) -> Result<PathBuf> {
    Ok(local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )?
    .join(MARK))
}

/// Whether the post-upgrade hook of the build `manifest` has yet to work.
#[must_use]
pub fn is_marked(manifest: &InstallManifest) -> bool {
    mark_of(manifest).is_ok_and(|mark| mark.exists())
}

/// Marks the build `manifest` if `hooks` has a post-upgrade hook, which is
/// about to run.
///
/// # Errors
///
/// Returns an error if the store cannot be written.
pub fn mark(hooks: Option<&Hooks>, manifest: &InstallManifest) -> Result<()> {
    if hooks.is_some_and(|hooks| hooks.post_upgrade.is_some()) {
        let mark = mark_of(manifest)?;
        std::fs::write(&mark, "")
            .with_context(|| format!("could not write {}", mark.display()))?;
    }
    Ok(())
}

/// Runs the post-upgrade hook of the build `manifest` and takes its mark
/// away. Whoever calls this can write the store.
///
/// # Errors
///
/// Returns an error if the hook fails, or the mark cannot be removed.
pub fn run(hooks: &Hooks, manifest: &InstallManifest) -> Result<()> {
    hooks::run_hooks(hooks, HookType::PostUpgrade, manifest.scope)?;
    let mark = mark_of(manifest)?;
    match std::fs::remove_file(&mark) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e)
            .with_context(|| format!("could not remove {}", mark.display())),
        _ => Ok(())
    }
}

/// [`run`] for `zoi install`, as root for a system package.
///
/// # Errors
///
/// Returns an error if [`run`] or the root helper fails.
pub fn run_after_install(
    hooks: &Hooks,
    manifest: &InstallManifest
) -> Result<()> {
    if zoi_core::utils::system_scope_needs_escalation(manifest.scope) {
        let work = PostUpgrade {
            hooks: hooks.clone(),
            manifest: manifest.clone()
        };
        crate::pkg::helper::run_helper_as_root("post-upgrade-hooks", &work)
    } else {
        run(hooks, manifest)
    }
}

/// What to say about the build `manifest` when its upgrade could not be
/// finished: how its hook runs again, if that is what is left.
#[must_use]
pub fn advice(manifest: &InstallManifest) -> String {
    if is_marked(manifest) {
        format!(
            ". This runs its post-upgrade hook again: zoi {}",
            command(manifest).join(" ")
        )
    } else {
        String::new()
    }
}

/// The arguments for `zoi` that run the hook of `manifest` again.
#[must_use]
pub fn command(manifest: &InstallManifest) -> Vec<String> {
    vec![
        "update".to_string(),
        "--scope".to_string(),
        manifest.scope.to_string(),
        format!("@{}/{}", manifest.repo, manifest.name),
    ]
}

/// The installed packages of `scope` (of all without one) whose hook has yet
/// to work, one build of each.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn marked(scope: Option<Scope>) -> Result<Vec<InstallManifest>> {
    let mut seen = std::collections::HashSet::new();
    Ok(local::installed_manifests()?
        .iter()
        .filter(|m| scope.is_none_or(|scope| m.scope == scope))
        .filter(|m| {
            mark_of(m).is_ok_and(|mark| mark.exists() && seen.insert(mark))
        })
        .map(|m| (**m).clone())
        .collect())
}

/// Runs the hooks of `packages` again, which were [`marked`] before the
/// update that is over now. One that was updated in it had its new hook run
/// already.
///
/// # Errors
///
/// Returns an error, each reason printed, if a hook fails again: it stays
/// marked.
pub fn run_again(packages: &[InstallManifest]) -> Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    let left: Vec<InstallManifest> = marked(None)?
        .into_iter()
        .filter(|m| packages.iter().any(|before| is_same(before, m)))
        .collect();
    let (as_root, here): (Vec<_>, Vec<_>) = left
        .into_iter()
        .partition(|m| zoi_core::utils::system_scope_needs_escalation(m.scope));
    let ran = run_marked(&here);
    if as_root.is_empty() {
        return ran;
    }
    crate::pkg::helper::run_helper_as_root("failed-hooks", &as_root).and(ran)
}

/// Whether `a` and `b` are the same build of one package in one scope.
fn is_same(a: &InstallManifest, b: &InstallManifest) -> bool {
    a.scope == b.scope
        && a.registry_handle == b.registry_handle
        && a.repo == b.repo
        && a.name == b.name
        && uninstall::same_build(a, b)
}

/// `zoi helper failed-hooks`: [`run_again`] for system packages, as root. The
/// caller only names them: what runs is what the system's store has.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read, or a hook fails
/// again.
pub fn run_again_as_root(named: &[InstallManifest]) -> Result<()> {
    let left: Vec<InstallManifest> = marked(Some(Scope::System))?
        .into_iter()
        .filter(|m| named.iter().any(|name| is_same(name, m)))
        .collect();
    run_marked(&left)
}

/// Runs the hooks of the marked `packages`, which the store has with their
/// recipes.
///
/// # Errors
///
/// Returns an error that names the packages whose hook failed again.
fn run_marked(packages: &[InstallManifest]) -> Result<()> {
    let mut failed = Vec::new();
    for manifest in packages {
        println!(
            "{} Running the post-upgrade hook of {} again, which failed...",
            "::".bold().blue(),
            manifest.name.cyan()
        );
        let ran = uninstall::installed_definition(manifest).and_then(|pkg| {
            // Without a hook, there is only the mark to remove.
            run(&pkg.hooks.unwrap_or_default(), manifest)
        });
        if let Err(e) = ran {
            eprintln!("{} {}: {e:#}", "Error:".red().bold(), manifest.name);
            failed.push(manifest.name.as_str());
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "the post-upgrade hook failed again: {}",
            failed.join(", ")
        ))
    }
}
