//! What runs after packages are installed, upgraded or removed: global
//! `PostTransaction` hooks, the alternatives registry and, in system scope,
//! the kernel pipeline (module index, initramfs, boot entries).
//!
//! Each runs once per transaction, after all of its packages, with what the
//! whole transaction changed: a hook triggered by ten packages runs once,
//! with the paths of all ten on its standard input (see
//! [`zoi_hooks::global::run_global_hooks`]). A command made of several
//! transactions (`zoi update a b`, `zoi system apply`) opens a [`Batch`]:
//! the steps then run once for all of them, when the batch finishes, and
//! each `PreTransaction` hook runs once, before the first transaction that
//! triggers it.
//!
//! The packages are in place by then, so a failure here does not roll them
//! back, but it must not go unnoticed either: a kernel installed without an
//! initramfs leaves a machine that may not boot. The problems are returned
//! for the command to fail with once it has finished its own bookkeeping.

use std::collections::HashSet;
use std::io::Write as _;
use std::sync::{Mutex, PoisonError};

use colored::Colorize;
use serde::{Deserialize, Serialize};
use zoi_core::types::{self, Scope};
use zoi_hooks::global::{self as global_hooks, HookTargets, HookWhen};
use zoi_transaction as transaction;

/// What a transaction changed, handed to `zoi helper post-transaction`.
#[derive(Debug, Serialize, Deserialize)]
struct PostTransactionInput {
    /// What changed, one entry per operation.
    targets: Vec<HookTargets>
}

/// The steps deferred while a [`Batch`] is open.
#[derive(Default)]
struct Deferred {
    /// What each finished transaction changed, by scope.
    targets: Vec<(Scope, HookTargets)>,
    /// The `PreTransaction` hooks that already ran.
    pre_ran: HashSet<String>
}

/// The open batch, if any (see [`Batch`]).
static BATCH: Mutex<Option<Deferred>> = Mutex::new(None);

/// Defers the post-transaction steps of every transaction finished while it
/// is open, and runs them once, for all of them, when it finishes (or is
/// dropped).
///
/// Opening a batch while one is open gives an inert one: the outer batch
/// runs everything.
#[must_use = "the deferred steps run when the batch finishes"]
pub struct Batch {
    /// Whether this batch opened the shared state (and so runs it).
    owner: bool
}

impl Batch {
    /// Opens a batch.
    pub fn open() -> Self {
        let mut batch = BATCH.lock().unwrap_or_else(PoisonError::into_inner);
        if batch.is_some() {
            return Self { owner: false };
        }
        *batch = Some(Deferred::default());
        Self { owner: true }
    }

    /// Adds what changed outside a transaction (settings files written into
    /// the root, say) to what the deferred hooks match. Without an open
    /// batch the steps run now.
    pub fn add(&self, scope: Scope, targets: HookTargets) -> Vec<String> {
        if let Some(deferred) = BATCH
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            deferred.targets.push((scope, targets));
            return Vec::new();
        }
        run_targets(vec![targets], scope)
    }

    /// Runs the deferred steps once per scope and returns what failed, each
    /// problem already printed. An inert batch returns nothing: its outer
    /// batch runs them.
    pub fn finish(mut self) -> Vec<String> {
        self.run_deferred()
    }

    /// Takes the deferred steps (when this batch owns them) and runs them.
    fn run_deferred(&mut self) -> Vec<String> {
        if !self.owner {
            return Vec::new();
        }
        self.owner = false;
        let deferred = BATCH
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let mut by_scope: Vec<(Scope, Vec<HookTargets>)> = Vec::new();
        for (scope, targets) in deferred.targets {
            match by_scope.iter_mut().find(|(s, _)| *s == scope) {
                Some((_, all)) => all.push(targets),
                None => by_scope.push((scope, vec![targets]))
            }
        }
        by_scope.sort_by_key(|(scope, _)| *scope);
        by_scope
            .into_iter()
            .flat_map(|(scope, targets)| run_targets(targets, scope))
            .collect()
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        // A command that stopped early still has finished transactions,
        // whose packages need their steps; the problems are printed.
        let _ = self.run_deferred();
    }
}

/// What the operations of `transaction_id` changed, one entry per
/// operation (`install`, `upgrade` and `remove`, as hooks name them).
///
/// # Errors
///
/// Returns an error if the transaction log cannot be read.
pub fn transaction_targets(
    transaction_id: &str
) -> anyhow::Result<Vec<HookTargets>> {
    let transaction = transaction::read_transaction(transaction_id)?;
    let mut targets: Vec<HookTargets> = Vec::new();
    let mut add = |operation: &str, manifest: &types::InstallManifest| {
        let index = targets
            .iter()
            .position(|t| t.operation == operation)
            .unwrap_or_else(|| {
                targets.push(HookTargets {
                    operation: operation.to_string(),
                    ..HookTargets::default()
                });
                targets.len() - 1
            });
        if let Some(entry) = targets.get_mut(index) {
            entry.files.extend(manifest.installed_files.iter().cloned());
            if !entry.packages.contains(&manifest.name) {
                entry.packages.push(manifest.name.clone());
            }
        }
    };
    for op in &transaction.operations {
        match op {
            types::TransactionOperation::Install { manifest } => {
                add("install", manifest);
            }
            types::TransactionOperation::Uninstall { manifest } => {
                add("remove", manifest);
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                // The old build's files are replaced or removed, the new
                // build's installed: both changed.
                add("upgrade", old_manifest);
                add("upgrade", new_manifest);
            }
        }
    }
    for entry in &mut targets {
        entry.files.sort();
        entry.files.dedup();
        entry.packages.sort();
    }
    Ok(targets)
}

/// Runs `PreTransaction` hooks for `manifests`, about to be changed by
/// `operation` (`upgrade` or `remove`), while their files are still there:
/// each triggered hook once. Inside a [`Batch`], a hook that already ran
/// for an earlier transaction of the command does not run again.
pub fn run_pre_transaction_hooks(
    manifests: &[&types::InstallManifest],
    operation: &str,
    scope: Scope
) {
    let (files, packages) = global_hooks::pre_transaction_targets(manifests);
    let targets = [HookTargets {
        operation: operation.to_string(),
        files,
        packages
    }];
    let mut batch = BATCH.lock().unwrap_or_else(PoisonError::into_inner);
    let mut fresh = HashSet::new();
    let ran = match batch.as_mut() {
        Some(deferred) => &mut deferred.pre_ran,
        None => &mut fresh
    };
    if let Err(e) = global_hooks::run_global_hooks_once(
        HookWhen::PreTransaction,
        &targets,
        scope,
        ran
    ) {
        eprintln!(
            "{}: A pre-transaction hook failed: {e}",
            "Warning".yellow().bold()
        );
    }
}

/// Runs the post-transaction steps for `transaction_id` and returns what
/// failed, each problem already printed. Empty when everything worked, or
/// when a [`Batch`] is open: they run when it finishes.
///
/// A system-scope transaction run without root (Zoi escalated each package
/// through `sudo`/`doas`) runs them as root too, through
/// `zoi helper post-transaction`: global hooks, `/etc/alternatives`,
/// `/usr/bin` and the kernel pipeline all need it.
pub fn run(transaction_id: &str, scope: Scope) -> Vec<String> {
    let mut problems = Vec::new();
    let targets = match transaction_targets(transaction_id) {
        Ok(targets) => targets,
        Err(e) => {
            add(
                &mut problems,
                format!(
                    "could not read the files this transaction changed, so no \
                     hooks ran: {e}"
                )
            );
            return problems;
        }
    };
    if let Some(deferred) = BATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        deferred
            .targets
            .extend(targets.into_iter().map(|t| (scope, t)));
        return problems;
    }
    run_targets(targets, scope)
}

/// Runs the post-transaction steps for `targets`, as root through the
/// helper when the system scope needs it (see [`run`]).
fn run_targets(targets: Vec<HookTargets>, scope: Scope) -> Vec<String> {
    let mut problems = Vec::new();
    if targets
        .iter()
        .all(|t| t.files.is_empty() && t.packages.is_empty())
    {
        return problems;
    }
    if zoi_core::utils::system_scope_needs_escalation(scope) {
        if let Err(e) = run_escalated(&PostTransactionInput { targets }) {
            add(
                &mut problems,
                format!("the steps after the transaction, run as root: {e}")
            );
        }
        return problems;
    }
    run_steps(&targets, scope)
}

/// Runs the post-transaction steps as root through
/// `zoi helper post-transaction`.
///
/// # Errors
///
/// Returns an error if no escalator is found, the input cannot be written,
/// or a step failed (the helper printed it).
fn run_escalated(input: &PostTransactionInput) -> anyhow::Result<()> {
    let escalator =
        zoi_core::utils::get_privilege_escalator().ok_or_else(|| {
            anyhow::anyhow!("neither 'sudo' nor 'doas' was found")
        })?;
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(serde_json::to_string(input)?.as_bytes())?;
    let mut cmd = std::process::Command::new(escalator);
    cmd.arg(std::env::current_exe()?);
    if let Some(root) = zoi_core::sysroot::get_sysroot() {
        cmd.arg("--root").arg(root);
    }
    cmd.arg("helper")
        .arg("post-transaction")
        .arg("--input-json")
        .arg(temp_file.path());
    if cmd.status()?.success() {
        Ok(())
    } else {
        Err(anyhow::anyhow!("a step failed (see above)"))
    }
}

/// `zoi helper post-transaction`: runs the system-scope post-transaction
/// steps described by `input_json` (written by [`run`]) as root.
///
/// # Errors
///
/// Returns an error if the input cannot be read, or naming the steps that
/// failed.
pub fn run_from_helper(input_json: &std::path::Path) -> anyhow::Result<()> {
    let content = crate::pkg::helper::read_temp_input(input_json)?;
    let input: PostTransactionInput = serde_json::from_str(&content)?;
    let problems = run_steps(&input.targets, Scope::System);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(failure("The transaction completed", &problems))
    }
}

/// The post-transaction steps themselves (see [`run`]).
fn run_steps(targets: &[HookTargets], scope: Scope) -> Vec<String> {
    let mut problems = Vec::new();
    if let Err(e) = global_hooks::run_global_hooks(
        HookWhen::PostTransaction,
        targets,
        scope
    ) {
        add(
            &mut problems,
            format!("a post-transaction hook failed: {e}")
        );
    }

    let mut modified_files: Vec<String> = targets
        .iter()
        .flat_map(|t| t.files.iter().cloned())
        .collect();
    modified_files.sort();
    modified_files.dedup();
    let mut modified_packages: Vec<String> = targets
        .iter()
        .flat_map(|t| t.packages.iter().cloned())
        .collect();
    modified_packages.sort();
    modified_packages.dedup();

    // Reconciled rather than registered per package, so it converges on the
    // right state whichever path changed the package.
    match zoi_core::alternatives::reconcile(&modified_packages) {
        Ok(changed) => crate::cmd::alt::announce_changes(&changed),
        Err(e) => {
            add(
                &mut problems,
                format!("could not update the alternatives: {e}")
            );
        }
    }

    // A kernel installed, upgraded or removed system-wide needs its module
    // index, initramfs and boot entries rebuilt, or the machine may not boot.
    if scope == Scope::System {
        match zoi_system::kernel::sync_after_transaction(&modified_files) {
            Ok(kernel) => {
                // Prints its errors too.
                kernel.print();
                problems.extend(
                    kernel
                        .errors
                        .iter()
                        .map(|e| format!("kernel pipeline: {e}"))
                );
            }
            Err(e) => {
                add(&mut problems, format!("kernel pipeline failed: {e}"));
            }
        }
    }
    problems
}

/// Prints `problem` and adds it to `problems`.
fn add(problems: &mut Vec<String>, problem: String) {
    eprintln!("{} {problem}", "Error:".red().bold());
    problems.push(problem);
}

/// The error a command ends with when its packages are in place but steps
/// after them failed (`problems`, from [`run`], plus a failed commit).
#[must_use]
pub fn failure(what: &str, problems: &[String]) -> anyhow::Error {
    anyhow::anyhow!(
        "{what}, but {} step(s) after it failed:\n  {}",
        problems.len(),
        problems.join("\n  ")
    )
}

/// Whether updating the package `manifest` records can replace the kernel
/// this machine runs, so the current one must be kept bootable first: a
/// system-scope kernel package (one that installs modules) on `ZoiOS` itself.
/// Another distribution's kernel is not Zoi's, and a sysroot is not the
/// running system.
pub fn updates_running_kernel(manifest: &types::InstallManifest) -> bool {
    manifest.scope == types::Scope::System
        && zoi_core::utils::is_zoios()
        && zoi_core::sysroot::get_sysroot().is_none()
        && manifest
            .installed_files
            .iter()
            .any(|file| file.contains("/usr/lib/modules/"))
}

/// Snapshots the installed kernels so an upgrade cannot leave the machine
/// without a bootable fallback.
///
/// Retention is configured through `kernel_retention` and defaults to three
/// kernels, matching Fedora's behaviour of keeping previous kernels selectable
/// in the boot menu.
///
/// Called by `zoi update` (one package or `--all`) and `zoi install` (a
/// kernel package installed again or upgraded), before any file is
/// removed. Failures are warnings rather than errors: refusing to update a
/// package because a kernel snapshot could not be taken would be worse than
/// proceeding, and the user is told what was not preserved.
pub fn retain_kernels_before_upgrade() {
    let limit =
        zoi_core::config::read_config().map_or(3, |c| c.kernel_retention);

    if limit == 0 {
        return;
    }

    match zoi_system::kernel::retain_current_kernels(limit) {
        Ok(retained) if !retained.is_empty() => {
            println!(
                "{} Retaining kernel(s) as boot fallback: {}",
                "::".bold().blue(),
                retained.join(", ")
            );
        }
        Ok(_) => {}
        Err(e) => eprintln!(
            "{}: Failed to retain the current kernel: {e}. The previous \
             kernel may not be bootable after this update.",
            "Warning".yellow().bold()
        )
    }
}
