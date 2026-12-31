//! What runs after packages are installed, upgraded or removed: the
//! alternatives registry, global `PostTransaction` hooks and, in system scope,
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
//!
//! The kernel pipeline counts as part of the transaction: when it fails
//! ([`is_boot_problem`]), the transaction's log records it
//! ([`types::Transaction::failed_steps`]) so it is not shown as a successful
//! one, and the command fails saying how to finish it (`zoi system boot
//! regenerate`) or undo it. Undoing a transaction ([`rollback`]) runs these
//! steps again for what the undo changed, so the restored kernels get their
//! initramfs and boot entries back.
//!
//! In system scope, an update that needs a reboot (a kernel, systemd, the C
//! library, see [`zoi_system::reboot`]) prints a hint and writes
//! `/run/reboot-required`. In every scope, programs that still use a replaced
//! file are named, with what starts each again.

use std::collections::HashSet;
use std::io::Write as _;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use colored::Colorize;
use serde::{Deserialize, Serialize};
use zoi_core::progress::{self, Phase};
use zoi_core::types::{self, Scope};
use zoi_hooks::global::{self as global_hooks, HookTargets, HookWhen};
#[cfg(target_os = "linux")]
use zoi_system::reboot::REBOOT_PACKAGES;
use zoi_system::reboot::StillRunning;
use zoi_transaction as transaction;

/// What a transaction changed, handed to `zoi helper post-transaction`.
#[derive(Debug, Serialize, Deserialize)]
struct PostTransactionInput {
    /// What changed, one entry per operation.
    targets: Vec<HookTargets>,
    /// Where the helper writes the problems it met (a JSON list of
    /// strings), so the caller can tell a failed kernel pipeline from
    /// another failure.
    #[serde(default)]
    output_json: Option<std::path::PathBuf>
}

/// The steps deferred while a [`Batch`] is open.
#[derive(Default)]
struct Deferred {
    /// The transactions to commit after the steps (see [`commit`]).
    commits: Vec<String>,
    /// What each finished transaction changed, by scope.
    targets: Vec<(Scope, HookTargets)>,
    /// The `PreTransaction` hooks that already ran.
    pre_ran: HashSet<String>,
    /// The transactions whose steps were deferred, to record a failed
    /// kernel pipeline in.
    transactions: Vec<String>,
    /// What went wrong before the steps: files without their owner, hooks
    /// that failed before a transaction.
    problems: Vec<String>
}

/// How every problem of the kernel pipeline starts (see
/// [`is_boot_problem`]).
const BOOT_PROBLEM: &str = "kernel pipeline";

/// Whether `problem` (one of those [`run`] returns) is a failure of the
/// kernel pipeline: the boot files (module index, initramfs, unified kernel
/// images, boot entries) could not be regenerated, so the machine may not
/// boot what the transaction installed.
#[must_use]
pub fn is_boot_problem(problem: &str) -> bool {
    problem.starts_with(BOOT_PROBLEM)
}

/// Records the boot problems among `problems` in the logs of
/// `transactions` (see [`types::Transaction::failed_steps`]).
fn record_boot_failure(transactions: &[String], problems: &[String]) {
    let boot: Vec<String> = problems
        .iter()
        .filter(|p| is_boot_problem(p))
        .cloned()
        .collect();
    if boot.is_empty() {
        return;
    }
    for id in transactions {
        if let Err(e) = transaction::record_failed_steps(id, &boot) {
            eprintln!(
                "{}: could not record the failed boot update in transaction \
                 {id}: {e}",
                "Warning".yellow().bold()
            );
        }
    }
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
    owner: bool,
    /// Keeps the machine from shutting down between the transactions and
    /// while the steps after them run.
    _awake: crate::awake::Awake
}

impl Batch {
    /// Opens a batch.
    pub fn open() -> Self {
        let awake = crate::awake::hold();
        let mut batch = BATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let owner = batch.is_none();
        if owner {
            *batch = Some(Deferred::default());
        }
        Self {
            owner,
            _awake: awake
        }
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
        let mut problems = deferred.problems;
        problems.extend(
            by_scope
                .into_iter()
                .flat_map(|(scope, targets)| run_targets(targets, scope))
        );
        record_boot_failure(&deferred.transactions, &problems);
        let worked = problems.is_empty();
        for id in &deferred.commits {
            if let Err(e) = transaction::commit(id) {
                add(
                    &mut problems,
                    format!("transaction {id} was not committed: {e:#}")
                );
            }
        }
        if worked && problems.is_empty() && !deferred.commits.is_empty() {
            clean_old_archives();
        }
        problems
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

/// The packages of `transaction` with files that did not get their owner,
/// mode or capabilities when they were installed, as problems.
fn unset_problems(transaction: &types::Transaction) -> Vec<String> {
    transaction
        .operations
        .iter()
        .filter_map(|operation| match operation {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Upgrade {
                new_manifest: manifest,
                ..
            } => Some(manifest),
            types::TransactionOperation::Uninstall { .. } => None
        })
        .filter_map(|manifest| {
            let count = manifest.attributes.as_ref()?.unset.len();
            (count > 0).then(|| {
                format!(
                    "{count} file(s) of {} did not get their owner, mode or \
                     capabilities; 'zoi package restore {}' tries again",
                    manifest.name, manifest.name
                )
            })
        })
        .collect()
}

/// What went wrong before the steps of transactions outside a [`Batch`]:
/// hooks that failed before the next one that finishes.
static EARLIER: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Runs `PreTransaction` hooks for `manifests`, about to be changed by
/// `operation` (`upgrade` or `remove`), while their files are still there:
/// each triggered hook once. Inside a [`Batch`], a hook that already ran
/// for an earlier transaction of the command does not run again.
///
/// One that fails does not stop the transaction. It is one of the problems
/// the transaction ends with.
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
    let mut problems = Vec::new();
    match global_hooks::run_global_hooks_once(
        HookWhen::PreTransaction,
        &targets,
        scope,
        ran
    ) {
        Ok(failed) => failed.into_iter().for_each(|e| add(&mut problems, e)),
        Err(e) => {
            add(
                &mut problems,
                format!("a pre-transaction hook failed: {e:#}")
            );
        }
    }
    match batch.as_mut() {
        Some(deferred) => deferred.problems.extend(problems),
        None => EARLIER
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(problems)
    }
}

/// Runs the post-transaction steps for `transaction_id` and returns what
/// failed, each problem already printed. Empty when everything worked, or
/// when a [`Batch`] is open: they run when it finishes.
///
/// A system-scope transaction run without root (Zoi escalated each package
/// through `sudo`/`doas`) runs them as root too, through
/// `zoi helper post-transaction`: global hooks, `/etc/alternatives`,
/// `/usr/bin` and the kernel pipeline all need it. It counts as one when it
/// changed any system package (see [`scope_of`]), whatever `scope` the command
/// was given.
pub fn run(transaction_id: &str, mut scope: Scope) -> Vec<String> {
    progress::keep_changes();
    crate::cmd::messages::settle(transaction_id);
    let mut problems = std::mem::take(
        &mut *EARLIER.lock().unwrap_or_else(PoisonError::into_inner)
    );
    if let Err(e) = transaction::record_in_place(transaction_id) {
        eprintln!(
            "{}: could not record that the packages are in place, so an \
             interruption from here on undoes them: {e:#}",
            "Warning".yellow().bold()
        );
    }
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
    if let Ok(transaction) = transaction::read_transaction(transaction_id) {
        for problem in unset_problems(&transaction) {
            add(&mut problems, problem);
        }
        if scope_of(&transaction) == Scope::System {
            scope = Scope::System;
        }
    }
    if let Some(deferred) = BATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        deferred
            .targets
            .extend(targets.into_iter().map(|t| (scope, t)));
        deferred.transactions.push(transaction_id.to_string());
        deferred.problems.append(&mut problems);
        return problems;
    }
    problems.extend(run_targets(targets, scope));
    record_boot_failure(&[transaction_id.to_string()], &problems);
    problems
}

/// Commits `transaction_id` ([`transaction::commit`]) after [`run`], in an
/// open [`Batch`] once that ran the steps: until then an interruption has to
/// leave it unfinished.
///
/// # Errors
///
/// Returns an error if the log cannot be moved to the history.
pub fn commit(transaction_id: &str) -> anyhow::Result<()> {
    if let Some(deferred) = BATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        deferred.commits.push(transaction_id.to_string());
        return Ok(());
    }
    transaction::commit(transaction_id)?;
    clean_old_archives();
    Ok(())
}

/// Deletes the cached archives that were replaced (see
/// [`transaction::old_archives`]), and says how much that freed. What was
/// installed is there whether this works or not.
fn clean_old_archives() {
    match transaction::old_archives::clean() {
        Ok(freed) if freed.archives > 0 => println!(
            "{} Deleted {} old {} from the cache, {}.",
            "::".bold().blue(),
            freed.archives,
            if freed.archives == 1 {
                "archive"
            } else {
                "archives"
            },
            zoi_core::utils::format_bytes(freed.bytes)
        ),
        Ok(_) => {}
        Err(e) => eprintln!(
            "{}: could not delete old archives from the cache: {e:#}",
            "Warning".yellow().bold()
        )
    }
}

/// The scope whose steps `transaction` needs: the system's when it touched
/// the system at all. They are the ones that matter (the kernel pipeline),
/// and run as root.
pub fn scope_of(transaction: &types::Transaction) -> Scope {
    let scopes: Vec<Scope> = transaction
        .operations
        .iter()
        .map(|op| match op {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Uninstall { manifest }
            | types::TransactionOperation::Upgrade {
                new_manifest: manifest,
                ..
            } => manifest.scope
        })
        .collect();
    if scopes.contains(&Scope::System) {
        Scope::System
    } else {
        scopes.first().copied().unwrap_or(Scope::User)
    }
}

/// Undoes `transaction_id` ([`transaction::rollback`]) and runs the
/// post-transaction steps for what the undo changed back: hooks,
/// alternatives and, when a kernel was involved, the kernel pipeline, so
/// the restored kernels get their initramfs, unified kernel images and boot
/// entries again. Returns what failed after the undo, each problem already
/// printed (deferred like [`run`]'s inside a [`Batch`]).
///
/// # Errors
///
/// Returns an error if the transaction cannot be read or the undo itself
/// fails.
pub fn rollback(transaction_id: &str) -> anyhow::Result<Vec<String>> {
    progress::phase(Phase::Undo);
    crate::cmd::messages::forget(transaction_id);
    // Read before the undo, with what was half done: a completed rollback
    // deletes the log.
    let undone = transaction::settle(transaction_id)?;
    {
        let _records = zoi_core::recorder::Batch::open();
        transaction::rollback(transaction_id)?;
    }
    progress::undone();
    let Some(undone) = undone else {
        return Ok(Vec::new());
    };
    let scope = scope_of(&undone);
    let targets = rollback_targets(&undone);
    if let Some(deferred) = BATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        deferred
            .targets
            .extend(targets.into_iter().map(|t| (scope, t)));
        return Ok(Vec::new());
    }
    Ok(run_targets(targets, scope))
}

/// What undoing `undone` changes, as hooks name it: its installs are
/// removed, its removals installed again and its upgrades reverted.
fn rollback_targets(undone: &types::Transaction) -> Vec<HookTargets> {
    let mut targets: Vec<HookTargets> = Vec::new();
    let mut add = |operation: &str, manifest: &types::InstallManifest| {
        if !targets.iter().any(|t| t.operation == operation) {
            targets.push(HookTargets {
                operation: operation.to_string(),
                ..HookTargets::default()
            });
        }
        let entry = targets.iter_mut().find(|t| t.operation == operation);
        if let Some(entry) = entry {
            entry.files.extend(manifest.installed_files.iter().cloned());
            if !entry.packages.contains(&manifest.name) {
                entry.packages.push(manifest.name.clone());
            }
        }
    };
    for op in &undone.operations {
        match op {
            types::TransactionOperation::Install { manifest } => {
                add("remove", manifest);
            }
            types::TransactionOperation::Uninstall { manifest } => {
                add("install", manifest);
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                add("upgrade", new_manifest);
                add("upgrade", old_manifest);
            }
        }
    }
    for entry in &mut targets {
        entry.files.sort();
        entry.files.dedup();
        entry.packages.sort();
    }
    targets
}

/// What build dependencies left for the steps after the transaction they
/// were installed for (see [`after_build_dependencies`]).
static LEFT: Mutex<Vec<Left>> = Mutex::new(Vec::new());

/// An entry of [`LEFT`].
struct Left {
    /// The scope of what was installed.
    scope: Scope,
    /// What the steps still have to run for.
    targets: Vec<HookTargets>,
    /// What failed when they ran, for the command to fail with at its end.
    problems: Vec<String>
}

/// Runs the post-transaction steps for build dependencies that were installed
/// for a package about to be built, at once: the build uses what they make.
///
/// Not in a sysroot, whose packages are built with the host's programs, and
/// which may not have what the hooks need yet: there they run with those of
/// the transaction.
pub fn after_build_dependencies(targets: Vec<HookTargets>, scope: Scope) {
    let (targets, problems) = if zoi_core::sysroot::get_sysroot().is_some() {
        (targets, Vec::new())
    } else {
        (Vec::new(), run_now(targets, scope))
    };
    LEFT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Left {
            scope,
            targets,
            problems
        });
}

/// Runs the post-transaction steps for `targets` and for what build
/// dependencies left in `scope`, and returns what failed (see [`run`]).
fn run_targets(mut targets: Vec<HookTargets>, scope: Scope) -> Vec<String> {
    progress::phase(Phase::Finish);
    let mut problems = Vec::new();
    LEFT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain_mut(|left| {
            if left.scope == scope {
                targets.append(&mut left.targets);
                problems.append(&mut left.problems);
            }
            left.scope != scope
        });
    problems.extend(run_now(targets, scope));
    problems
}

/// Runs the post-transaction steps for `targets`, as root through the
/// helper when the system scope needs it (see [`run`]).
fn run_now(targets: Vec<HookTargets>, scope: Scope) -> Vec<String> {
    let mut problems = Vec::new();
    if targets
        .iter()
        .all(|t| t.files.is_empty() && t.packages.is_empty())
    {
        return problems;
    }
    if zoi_core::utils::system_scope_needs_escalation(scope) {
        match run_escalated(targets) {
            // The helper printed them.
            Ok(failed) => problems.extend(failed),
            Err(e) => add(
                &mut problems,
                format!("the steps after the transaction, run as root: {e}")
            )
        }
        return problems;
    }
    run_steps(&targets, scope)
}

/// Runs the post-transaction steps for `targets` as root through
/// `zoi helper post-transaction`, and returns the problems it met (printed
/// by it).
///
/// # Errors
///
/// Returns an error if no escalator is found, the input cannot be written,
/// or the helper failed without saying why.
fn run_escalated(targets: Vec<HookTargets>) -> anyhow::Result<Vec<String>> {
    let mut cmd = zoi_core::process::root_helper("post-transaction")?;
    let output = tempfile::NamedTempFile::new()?;
    let input = PostTransactionInput {
        targets,
        output_json: Some(output.path().to_path_buf())
    };
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(serde_json::to_string(&input)?.as_bytes())?;
    cmd.arg("--input-json").arg(temp_file.path());
    let succeeded = zoi_core::process::helper_succeeded(
        zoi_core::screen::status(&mut cmd)?
    );
    let reported: Vec<String> = std::fs::read_to_string(output.path())
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    if succeeded || !reported.is_empty() {
        Ok(reported)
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
    if let Some(output) = &input.output_json {
        // The caller made the file, so writing it does not follow a link
        // planted in its place to somewhere else.
        if let Err(e) = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(output)
            .and_then(|mut file| {
                file.write_all(
                    serde_json::to_string(&problems)
                        .unwrap_or_default()
                        .as_bytes()
                )
            })
        {
            eprintln!(
                "{}: could not report the problems to the caller: {e}",
                "Warning".yellow().bold()
            );
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(failure("The transaction completed", &problems))
    }
}

/// The post-transaction steps themselves (see [`run`]).
fn run_steps(targets: &[HookTargets], scope: Scope) -> Vec<String> {
    let _umask = zoi_core::umask::SystemUmask::for_scope(scope);
    let mut problems = Vec::new();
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
    // right state whichever path changed the package. Before the hooks: one
    // that builds a kernel module needs `cc`.
    match zoi_core::alternatives::reconcile(&modified_packages) {
        Ok(changed) => crate::cmd::alt::announce_changes(&changed),
        Err(e) => {
            add(
                &mut problems,
                format!("could not update the alternatives: {e}")
            );
        }
    }

    match global_hooks::run_global_hooks(
        HookWhen::PostTransaction,
        targets,
        scope
    ) {
        Ok(failed) => failed.into_iter().for_each(|e| add(&mut problems, e)),
        Err(e) => add(
            &mut problems,
            format!("a post-transaction hook failed: {e:#}")
        )
    }

    // Only now is it known which sub-packages ended up installed. A system
    // without a service manager has no services to look after.
    if scope == Scope::System
        && let Ok(installed) = crate::pkg::local::get_installed_packages()
        && zoi_core::service::Manager::detect().is_ok()
        && let Err(e) =
            zoi_core::service::drop_moved(&installed, &modified_files)
    {
        add(
            &mut problems,
            format!("could not disable a service that is gone: {e:#}")
        );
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
        problems.extend(refresh_boot_setup());
        problems.extend(load_livepatch(&modified_files));
        announce_reboot(targets);
        announce_os_version();
    }
    announce_kept_services(targets, scope);
    problems
}

/// Says which programs still run the old version of what the transaction
/// replaced, and what to do about each: Linux tells which files a program
/// uses, and elsewhere the services that an upgrade does not restart
/// ([`zoi_core::types::Service::restart`]) are known.
fn announce_kept_services(targets: &[HookTargets], scope: Scope) {
    // The programs of a system being built are not running.
    if zoi_core::sysroot::get_sysroot().is_some()
        || targets.iter().all(|t| t.operation == "install")
    {
        return;
    }
    let Ok(installed) = crate::pkg::local::get_installed_packages() else {
        return;
    };
    let still = still_running(targets, &installed, scope);
    let hints = still.hints(asking_user(), zoi_core::service::ends_session);
    if !hints.is_empty() {
        println!(
            "{} Still running with files from before the update:",
            "::".bold().yellow()
        );
        for hint in hints {
            println!("   {hint}");
        }
    }
    let upgraded: Vec<String> = targets
        .iter()
        .filter(|t| t.operation == "upgrade")
        .flat_map(|t| t.packages.iter().cloned())
        .collect();
    for note in
        zoi_core::service::restart_notes(&installed, &upgraded, scope, |unit| {
            still.has_service(unit)
        })
    {
        println!("{note}");
    }
}

/// The number of the user who ran Zoi, through sudo or not.
fn asking_user() -> u32 {
    #[cfg(unix)]
    return crate::pkg::helper::invoking_uid()
        .unwrap_or_else(|| nix::unistd::geteuid().as_raw());
    #[cfg(not(unix))]
    0
}

/// The programs that use a file `targets` replaced or removed. Not those of
/// the packages that need a reboot, which is told already: every program uses
/// the C library.
#[cfg(target_os = "linux")]
fn still_running(
    targets: &[HookTargets],
    installed: &[types::InstallManifest],
    scope: Scope
) -> StillRunning {
    let needs_reboot = |name: &str| REBOOT_PACKAGES.contains(&name);
    let changed: Vec<&HookTargets> = targets
        .iter()
        .filter(|t| t.operation != "install")
        .collect();
    let mut files: HashSet<&str> = changed
        .iter()
        .flat_map(|t| t.files.iter().map(String::as_str))
        .collect();
    // Every version of a package has a directory of its own in the store.
    let mut stores: Vec<(PathBuf, PathBuf)> = Vec::new();
    for manifest in installed.iter().filter(|m| m.scope == scope) {
        if needs_reboot(&manifest.name) {
            for file in &manifest.installed_files {
                files.remove(file.as_str());
            }
        } else if changed.iter().any(|t| t.packages.contains(&manifest.name))
            && let Ok(version_dir) = crate::pkg::local::get_package_version_dir(
                manifest.scope,
                &manifest.registry_handle,
                &manifest.repo,
                &manifest.name,
                &manifest.store_version()
            )
            && let Some(package_dir) = version_dir.parent()
        {
            stores.push((package_dir.to_path_buf(), version_dir));
        }
    }
    let files: HashSet<PathBuf> = files
        .into_iter()
        .filter(|file| !file.starts_with("${pkgstore}"))
        .map(|file| {
            PathBuf::from(zoi_core::utils::expand_staging_root_placeholders(
                file
            ))
        })
        .collect();
    if files.is_empty() && stores.is_empty() {
        return StillRunning::default();
    }
    StillRunning::using(|file, gone| {
        if gone && files.contains(file) {
            return true;
        }
        let mut stores = stores
            .iter()
            .filter(|(package, _)| file.starts_with(package))
            .peekable();
        stores.peek().is_some()
            && (gone || stores.all(|(_, now)| !file.starts_with(now)))
    })
}

/// The programs that use a file `targets` replaced: only Linux tells.
#[cfg(not(target_os = "linux"))]
fn still_running(
    _targets: &[HookTargets],
    _installed: &[types::InstallManifest],
    _scope: Scope
) -> StillRunning {
    StillRunning::default()
}

/// On the running system, as root: loads the live patch for the running
/// kernel when the transaction changed the installed ones
/// ([`zoi_system::livepatch`]). Returns what failed (printed).
fn load_livepatch(modified_files: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    #[cfg(target_os = "linux")]
    if zoi_core::sysroot::get_sysroot().is_none()
        && zoi_core::utils::is_effective_root()
        && zoi_system::livepatch::transaction_touched_livepatches(
            modified_files
        )
    {
        let root = std::path::Path::new("/");
        match zoi_system::livepatch::load(root, true) {
            Ok(outcome) => outcome.print(),
            Err(e) => add(
                &mut problems,
                format!("could not live patch the running kernel: {e:#}")
            )
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (modified_files, &mut problems);
    problems
}

/// On the running `ZoiOS` system, as root: says so when the transaction
/// changed the distribution's version (os-release's `VERSION_ID`), as a
/// rolling distribution reaches its new versions by updating
/// ([`zoi_system::release`]).
fn announce_os_version() {
    if zoi_core::sysroot::get_sysroot().is_some()
        || !zoi_core::utils::is_effective_root()
        || !zoi_core::utils::is_zoios()
    {
        return;
    }
    match zoi_system::release::check(std::path::Path::new("/")) {
        Ok(Some(change)) => change.print(),
        Ok(None) => {}
        Err(e) => eprintln!("{}: {e:#}", "Warning".yellow().bold())
    }
}

/// On the running system, as root: regenerates the boot files once when
/// they were written by an older boot setup than this Zoi's
/// ([`zoi_system::kernel::boot_setup_outdated`]), so a machine updated to a
/// new Zoi gets its boot entries, boot counting and GRUB boot state even
/// when the update did not touch a kernel. Returns what failed (printed),
/// as kernel pipeline problems.
pub fn refresh_boot_setup() -> Vec<String> {
    let mut problems = Vec::new();
    if zoi_core::sysroot::get_sysroot().is_some()
        || !zoi_core::utils::is_effective_root()
        || !zoi_core::utils::is_zoios()
    {
        return problems;
    }
    match zoi_system::kernel::refresh_boot_setup(std::path::Path::new("/")) {
        None => {}
        Some(Ok(report)) => {
            report.print();
            problems.extend(
                report.errors.iter().map(|e| format!("{BOOT_PROBLEM}: {e}"))
            );
        }
        Some(Err(e)) => {
            add(&mut problems, format!("{BOOT_PROBLEM} failed: {e}"));
        }
    }
    problems
}

/// After a system-scope transaction that installed or upgraded a package
/// needing a reboot ([`zoi_system::reboot`]): prints the hint and, as root
/// on the running system, writes `/run/reboot-required`.
fn announce_reboot(targets: &[HookTargets]) {
    // A system being built under another root is not the one running.
    if zoi_core::sysroot::get_sysroot().is_some() {
        return;
    }
    let need = reboot_need(targets);
    if need.is_empty() {
        return;
    }
    need.print();
    if zoi_core::utils::is_effective_root()
        && let Err(e) = zoi_system::reboot::write_marker(
            &zoi_system::reboot::marker_dir(std::path::Path::new("/")),
            &need
        )
    {
        eprintln!("{}: {e:#}", "Warning".yellow().bold());
    }
}

/// What needs a reboot after `targets`: the packages installed or upgraded
/// (a removal takes nothing new into use).
#[must_use]
pub fn reboot_need(targets: &[HookTargets]) -> zoi_system::reboot::RebootNeed {
    let added: Vec<&HookTargets> =
        targets.iter().filter(|t| t.operation != "remove").collect();
    let packages: Vec<String> = added
        .iter()
        .flat_map(|t| t.packages.iter().cloned())
        .collect();
    let files: Vec<String> =
        added.iter().flat_map(|t| t.files.iter().cloned()).collect();
    zoi_system::reboot::RebootNeed::of(&packages, &files)
}

/// Prints `problem` and adds it to `problems`.
fn add(problems: &mut Vec<String>, problem: String) {
    eprintln!("{} {problem}", "Error:".red().bold());
    problems.push(problem);
}

/// The error a command ends with when its packages are in place but steps
/// after them failed (`problems`, from [`run`], plus a failed commit).
///
/// When the kernel pipeline failed, the error says so first: the
/// transaction is incomplete, the machine may not boot it, and it names the
/// way to finish it and the way to undo it.
#[must_use]
pub fn failure(what: &str, problems: &[String]) -> anyhow::Error {
    let steps = format!(
        "{what}, but {} step(s) after it failed:\n  {}",
        problems.len(),
        problems.join("\n  ")
    );
    if !problems.iter().any(|p| is_boot_problem(p)) {
        return anyhow::anyhow!(steps);
    }
    anyhow::anyhow!(
        "{steps}\nThe transaction is incomplete: the boot files (initramfs, \
         boot entries) could not be regenerated, so the machine may not boot \
         the new kernel. Fix the cause above and run 'sudo zoi system boot \
         regenerate', or undo the transaction with 'zoi transaction undo' \
         (which regenerates the boot files of the restored kernels). Do not \
         reboot before one of them succeeded."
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

/// Gives the kernel that the build `old` was, now replaced, its modules
/// back. Called at once: until the boot files are written after the last
/// package and all hooks, the machine still starts that kernel, and without
/// its modules a power loss would leave it in emergency mode. The boot files'
/// step does it again, so a failure here is only told.
pub fn restore_replaced_kernel(old: &types::InstallManifest) {
    if !zoi_core::utils::is_effective_root() || !updates_running_kernel(old) {
        return;
    }
    if let Err(e) =
        zoi_system::kernel::settle_retained_kernels(std::path::Path::new("/"))
    {
        eprintln!(
            "{}: Failed to restore the modules of the replaced kernel: {e:#}",
            "Warning".yellow().bold()
        );
    }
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
/// removed. With `kernel_retention: 0` no kernel is kept, but the space on
/// `/boot` is checked all the same.
///
/// # Errors
///
/// Returns an error if `/boot` has no room for the update, or the kernel
/// cannot be kept bootable: nothing is removed yet, so the update stops there
/// rather than risk a machine that does not start.
pub fn retain_kernels_before_upgrade() -> anyhow::Result<()> {
    let limit =
        zoi_core::config::read_config().map_or(3, |c| c.kernel_retention);
    let retained = zoi_system::kernel::retain_current_kernels(limit)
        .map_err(|e| e.context("The kernel was not updated"))?;
    if !retained.is_empty() {
        println!(
            "{} Retaining kernel(s) as boot fallback: {}",
            "::".bold().blue(),
            retained.join(", ")
        );
    }
    Ok(())
}
