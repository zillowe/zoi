//! What follows the installation of packages that a build needs: alternatives,
//! global hooks and the other steps after a transaction.
//!
//! They are installed while a package is built, outside the transaction of
//! that package, and stay when it fails. So they count as a transaction of
//! their own, whose steps run once, before the build: it uses what they make,
//! such as compiled `GSettings` schemas.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::Result;
use colored::Colorize;
use zoi_core::types::{InstallManifest, Scope};
use zoi_hooks::global::{self as global_hooks, HookTargets, HookWhen};
use zoi_resolver::local;

use crate::resolver::InstallNode;

/// Runs the steps after a transaction for what changed in a scope, and
/// reports what fails itself.
pub type Steps = fn(Vec<HookTargets>, Scope);

/// The steps of the program (see [`set_steps`]).
static STEPS: OnceLock<Steps> = OnceLock::new();

/// Sets what runs after build dependencies were installed. Without it, only
/// the alternatives are set up and the global hooks run.
pub fn set_steps(steps: Steps) {
    let _ = STEPS.set(steps);
}

/// What was installed, by the scope it went into: a system package a build
/// needs stays one when the build is for a user.
type Changed = BTreeMap<Scope, Vec<HookTargets>>;

thread_local! {
    /// What the running calls of [`with_steps`] on this thread installed,
    /// the outermost first: a build dependency can itself be built from
    /// source, with build dependencies of its own.
    static CHANGED: RefCell<Vec<Changed>> =
        const { RefCell::new(Vec::new()) };
}

/// Runs `install`, which installs what a build needs, and then the steps
/// after it for all it installed, once for each scope. They also run when it
/// fails, as what it installed until then stays.
///
/// In the environment of a pure build, the alternatives (`cc`) are set up and
/// only the hooks for it run ([`global_hooks::run_pure_hooks`]), and nothing
/// when `install` fails: the environment is thrown away.
///
/// # Errors
///
/// Returns the error of `install`. What fails after it is only reported.
pub fn with_steps<T>(install: impl FnOnce() -> Result<T>) -> Result<T> {
    CHANGED.with_borrow_mut(|levels| levels.push(Changed::new()));
    let result = install();
    let changed = CHANGED.with_borrow_mut(Vec::pop).unwrap_or_default();
    if !zoi_core::sysroot::host_managers_denied() {
        for (scope, targets) in changed {
            report(run_steps(targets, scope));
        }
    } else if result.is_ok() && !changed.is_empty() {
        let targets: Vec<HookTargets> =
            changed.into_values().flatten().collect();
        set_alternatives(&targets);
        report(global_hooks::run_pure_hooks(&targets));
    }
    result
}

/// Runs the steps after a transaction for what changed in `scope`.
///
/// # Errors
///
/// Returns an error if a hook failed.
fn run_steps(targets: Vec<HookTargets>, scope: Scope) -> Result<()> {
    if let Some(steps) = STEPS.get() {
        steps(targets, scope);
        return Ok(());
    }
    set_alternatives(&targets);
    let failed = global_hooks::run_global_hooks(
        HookWhen::PostTransaction,
        &targets,
        scope
    )?;
    if failed.is_empty() {
        return Ok(());
    }
    Err(anyhow::anyhow!("{}", failed.join(", ")))
}

/// Says that the hooks for build dependencies failed, if they did.
fn report(ran: Result<()>) {
    if let Err(e) = ran {
        eprintln!(
            "{}: the hooks for the installed build dependencies failed: {e:#}",
            "Warning".yellow().bold()
        );
    }
}

/// Registers the alternatives of the packages in `targets`. What fails is
/// only reported.
fn set_alternatives(targets: &[HookTargets]) {
    let packages: Vec<String> = targets
        .iter()
        .flat_map(|target| target.packages.iter().cloned())
        .collect();
    if let Err(e) = zoi_core::alternatives::reconcile(&packages) {
        eprintln!(
            "{}: could not set up the alternatives of the installed build \
             dependencies: {e:#}",
            "Warning".yellow().bold()
        );
    }
}

/// Notes that `nodes` were installed, `before` being what was installed
/// until then, when a [`with_steps`] is waiting for it.
pub(crate) fn installed<'a>(
    nodes: impl Iterator<Item = &'a InstallNode>,
    before: &[InstallManifest]
) {
    let mut nodes = nodes.peekable();
    if nodes.peek().is_none() || CHANGED.with_borrow(Vec::is_empty) {
        return;
    }
    let now = match local::get_installed_packages() {
        Ok(now) => now,
        Err(e) => {
            eprintln!(
                "{}: could not read which build dependencies were installed, \
                 so no hooks run for them: {e:#}",
                "Warning".yellow().bold()
            );
            return;
        }
    };
    let is_package = |m: &InstallManifest, node: &InstallNode| {
        m.scope == node.pkg.scope
            && m.registry_handle == node.registry_handle
            && m.repo == node.pkg.repo
            && m.name == node.pkg.name
            && m.sub_package == node.sub_package
    };
    let mut changed = Changed::new();
    for node in nodes {
        let old = before.iter().find(|m| is_package(m, node));
        let operation = if old.is_some() { "upgrade" } else { "install" };
        let new = now.iter().filter(|m| {
            is_package(m, node) && m.store_version() == node.store_version()
        });
        for manifest in old.into_iter().chain(new) {
            let targets = changed.entry(manifest.scope).or_default();
            add(targets, operation, manifest);
        }
    }
    CHANGED.with_borrow_mut(|levels| {
        if let Some(level) = levels.last_mut() {
            for (scope, targets) in changed {
                level.entry(scope).or_default().extend(targets);
            }
        }
    });
}

/// Adds the files and the name of `manifest` to the entry of `targets` for
/// `operation`.
fn add(
    targets: &mut Vec<HookTargets>,
    operation: &str,
    manifest: &InstallManifest
) {
    if !targets.iter().any(|t| t.operation == operation) {
        targets.push(HookTargets {
            operation: operation.to_string(),
            ..HookTargets::default()
        });
    }
    if let Some(entry) = targets.iter_mut().find(|t| t.operation == operation) {
        entry.files.extend(manifest.installed_files.iter().cloned());
        if !entry.packages.contains(&manifest.name) {
            entry.packages.push(manifest.name.clone());
        }
    }
}
