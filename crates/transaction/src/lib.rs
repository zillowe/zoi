//! Transaction management for Zoi package operations.
//!
//! This crate provides the mechanism for recording and rolling back package
//! operations (install, uninstall, upgrade) to ensure system consistency.

#[macro_use]
extern crate zoi_core;

/// Deleting cached archives that newer ones took the place of.
pub mod old_archives;
/// Rollback logic for Zoi transactions.
pub mod rollback;
/// Undoing the operations of a transaction.
pub mod undo;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use uuid::{Timestamp, Uuid};
use zoi_audit as audit;
use zoi_core::invocation::{self, Invocation};
use zoi_core::transaction_log::{self, Event};
use zoi_core::types;
use zoi_install::journal;
use zoi_resolver::local;

/// High-level metadata summarizing a completed or in-progress transaction.
#[derive(Debug, Clone)]
pub struct TransactionMetadata {
    /// The UUID v7 identifier for the transaction.
    pub id: String,
    /// The RFC 3339 timestamp when the transaction began.
    pub start_time: String,
    /// When it was finished (see [`types::Transaction::end_time`]).
    pub end_time: Option<String>,
    /// The command that started it, and who ran that (see
    /// [`types::Transaction::invocation`]).
    pub invocation: Option<Invocation>,
    /// Where it stands.
    pub state: State,
    /// The number of distinct package operations (install, uninstall, upgrade)
    /// recorded.
    pub operation_count: usize,
    /// The steps after the packages that failed (see
    /// [`types::Transaction::failed_steps`]).
    pub failed_steps: Vec<String>
}

/// Where a transaction stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It is finished.
    Done,
    /// It is finished, but the boot files could not be written.
    BootFailed,
    /// Zoi is still working on it.
    Running,
    /// It was interrupted, and neither undone nor finished since.
    Unfinished
}

impl State {
    /// Where `transaction` stands.
    ///
    /// # Errors
    ///
    /// Returns an error if the transaction directory cannot be found.
    pub fn of(transaction: &types::Transaction) -> Result<Self> {
        let active =
            get_transactions_dir()?.join(log_file_name(&transaction.id));
        Ok(if active.exists() {
            if zoi_core::lock::is_held() {
                Self::Running
            } else {
                Self::Unfinished
            }
        } else if transaction.failed_steps.is_empty() {
            Self::Done
        } else {
            Self::BootFailed
        })
    }

    /// Its name in JSON documents.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Done => "ok",
            Self::BootFailed => "boot-failed",
            Self::Running => "running",
            Self::Unfinished => "unfinished"
        }
    }
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(&self.id().replace('-', " "))
    }
}

/// Gets the directory where transaction logs are stored.
fn get_transactions_dir() -> Result<PathBuf> {
    let dir = zoi_core::utils::get_user_state_dir()?.join("transactions");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Validates an externally supplied transaction identifier before using it in
/// a filesystem path.
fn validate_transaction_id(id: &str) -> Result<()> {
    Uuid::parse_str(id)
        .map(|_| ())
        .map_err(|_| anyhow!("Invalid transaction ID: {id}"))
}

/// Gets the path to a specific transaction log file.
fn get_transaction_path(id: &str) -> Result<PathBuf> {
    validate_transaction_id(id)?;
    let dir = get_transactions_dir()?;
    let active_path = dir.join(log_file_name(id));
    if active_path.exists() {
        return Ok(active_path);
    }
    Ok(dir.join("history").join(log_file_name(id)))
}

/// The file name of the log of transaction `id`.
fn log_file_name(id: &str) -> String {
    format!("{id}.{}", transaction_log::EXTENSION)
}

/// Whether `path` is a transaction log file.
fn is_log_file(path: &std::path::Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext == transaction_log::EXTENSION)
}

/// The clock behind transaction ids: a UUID v7 counter that keeps ids
/// strictly increasing within the process, even for two transactions begun
/// in the same millisecond (which a random tail would order either way).
/// The extra sub-millisecond precision orders ids from separate processes
/// too, down to the clock's resolution.
static ID_CONTEXT: std::sync::LazyLock<std::sync::Mutex<uuid::ContextV7>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(
            uuid::ContextV7::new().with_additional_precision()
        )
    });

/// A new transaction id: a UUID v7, greater than every id this process
/// made before (see [`ID_CONTEXT`]).
fn new_transaction_id() -> String {
    let now = jiff::Timestamp::now();
    let seconds = now.as_second().cast_unsigned();
    let nanos = now.subsec_nanosecond().cast_unsigned();
    let context = ID_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Uuid::new_v7(Timestamp::from_unix(&*context, seconds, nanos)).to_string()
}

/// Starts a new package transaction.
///
/// Returns a `Transaction` object with a UUID v7 ID, which provides both
/// uniqueness and chronological sorting: ids made by one process are
/// strictly increasing (see [`new_transaction_id`]). No log file is written
/// until the first operation is recorded.
///
/// # Errors
///
/// Returns an error if the home directory cannot be found.
pub fn begin() -> Result<types::Transaction> {
    zoi_install::split::forget();
    Ok(types::Transaction {
        id: new_transaction_id(),
        start_time: jiff::Timestamp::now().to_string(),
        directory: std::env::current_dir()
            .ok()
            .map(|dir| dir.to_string_lossy().into_owned()),
        invocation: Some(invocation::current()),
        end_time: None,
        operations: Vec::new(),
        pending: Vec::new(),
        in_place: false,
        failed_steps: Vec::new()
    })
}

/// Adds `event` to `transaction`'s log, synced to disk, then to
/// `transaction`.
fn record(transaction: &mut types::Transaction, event: Event) -> Result<()> {
    transaction_log::append(&active_log(transaction)?, transaction, &event)?;
    event.apply(transaction);
    Ok(())
}

/// The log `transaction` is written to while it is not finished.
fn active_log(transaction: &types::Transaction) -> Result<PathBuf> {
    Ok(get_transactions_dir()?.join(log_file_name(&transaction.id)))
}

/// Adds `event` to `transaction`'s log, then to `transaction`, without waiting
/// for the disk.
fn note(transaction: &mut types::Transaction, event: Event) -> Result<()> {
    transaction_log::write(&active_log(transaction)?, transaction, &event)?;
    event.apply(transaction);
    Ok(())
}

/// Records, before it starts, that `transaction` is about to work on a
/// package, and writes the log: if Zoi is interrupted before the operation
/// is recorded, the next run finds the transaction unfinished and knows
/// which package was half done (see [`interrupted`] and [`rollback`]).
///
/// # Errors
///
/// Returns an error if the transaction log cannot be written.
pub fn record_pending(
    transaction: &mut types::Transaction,
    pending: types::PendingOperation
) -> Result<()> {
    if transaction.pending.contains(&pending) {
        return Ok(());
    }
    record(transaction, Event::Begun(vec![pending]))
}

/// [`record_pending`] for one of several threads that work on `transaction`.
/// They wait for the disk together, not one after the other.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be written.
pub fn record_pending_of(
    transaction: &Mutex<types::Transaction>,
    pending: types::PendingOperation
) -> Result<()> {
    let path = {
        let mut transaction =
            transaction.lock().unwrap_or_else(PoisonError::into_inner);
        if !transaction.pending.contains(&pending) {
            note(&mut transaction, Event::Begun(vec![pending]))?;
        }
        active_log(&transaction)?
    };
    // Also for one that is there: another thread may just have written it.
    transaction_log::wait(&path)
}

/// Records that `transaction` is about to remove the packages of `manifests`,
/// all at once: that is one wait for the disk instead of one for each. One
/// that is not begun when Zoi is interrupted is found to be whole, and stays.
/// So a package with a missing file is left out, and has to be recorded when
/// it is its turn.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be written.
pub fn record_pending_removals(
    transaction: &mut types::Transaction,
    manifests: &[&types::InstallManifest]
) -> Result<()> {
    let mut begun = Vec::new();
    for manifest in manifests {
        if undo::is_intact(manifest) {
            begun.push(removal_pending(manifest)?);
        }
    }
    if begun.is_empty() {
        return Ok(());
    }
    record(transaction, Event::Begun(begun))
}

/// Whether work on the package of `pending` can have begun: removals are
/// recorded some time before (see [`record_pending_removals`]).
#[must_use]
pub fn was_begun(pending: &types::PendingOperation) -> bool {
    pending
        .removed
        .as_ref()
        .is_none_or(|manifest| !undo::is_intact(manifest))
}

/// Drops `pending` from `transaction` and writes the log: for an operation
/// that failed and reported its own error, so it is not mistaken for one
/// that was interrupted.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be written.
pub fn clear_pending(
    transaction: &mut types::Transaction,
    pending: &types::PendingOperation
) -> Result<()> {
    let mut left = transaction.pending.clone();
    left.retain(|p| p != pending);
    record(transaction, Event::Pending(left))
}

/// The transaction intent for removing the package `manifest` describes,
/// recorded before it is removed.
///
/// # Errors
///
/// Returns an error if its store directory cannot be determined.
pub fn removal_pending(
    manifest: &types::InstallManifest
) -> Result<types::PendingOperation> {
    let store_dir = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )?;
    Ok(types::PendingOperation {
        action: "remove".to_string(),
        label: format!(
            "{} {}",
            manifest_label(manifest),
            manifest.store_version()
        ),
        store_dir: store_dir.to_string_lossy().into_owned(),
        sub_package: manifest.sub_package.clone(),
        previous: None,
        previous_whole: false,
        removed: Some(Box::new(manifest.clone()))
    })
}

/// The pending operation for the package `manifest` describes: same store
/// directory and sub-package.
fn pending_matches(
    pending: &types::PendingOperation,
    manifest: &types::InstallManifest
) -> bool {
    pending.sub_package == manifest.sub_package
        && local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        )
        .is_ok_and(|dir| dir.to_string_lossy() == pending.store_dir)
}

/// The transactions that were started and neither committed nor rolled
/// back: their logs are still in the active directory. Only meaningful while
/// holding Zoi's lock, when no other Zoi process can be running one.
///
/// # Errors
///
/// Returns an error if the transaction directory cannot be read.
pub fn interrupted() -> Result<Vec<types::Transaction>> {
    let dir = get_transactions_dir()?;
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if is_log_file(&path)
            && let Ok(transaction) = transaction_log::read(&path)
        {
            found.push(transaction);
        }
    }
    found.sort_by(|a: &types::Transaction, b| a.start_time.cmp(&b.start_time));
    Ok(found)
}

/// Reads a transaction from a log file.
///
/// # Errors
///
/// Returns an error if the transaction log file does not exist or cannot be
/// read, or if it is damaged.
pub fn read_transaction(transaction_id: &str) -> Result<types::Transaction> {
    let path = get_transaction_path(transaction_id)?;
    if !path.exists() {
        return Err(anyhow!(
            "Transaction log not found for ID: {transaction_id}"
        ));
    }
    transaction_log::read(&path)
}

/// Records a package operation in the current transaction.
///
/// # Errors
///
/// Returns an error if the transaction log file cannot be written. That the
/// history cannot be written is only told.
pub fn record_operation(
    transaction: &mut types::Transaction,
    operation: types::TransactionOperation
) -> Result<()> {
    let (action, manifest) = match &operation {
        types::TransactionOperation::Install { manifest } => {
            (audit::AuditAction::Install, manifest)
        }
        types::TransactionOperation::Uninstall { manifest } => {
            (audit::AuditAction::Uninstall, manifest)
        }
        types::TransactionOperation::Upgrade { new_manifest, .. } => {
            (audit::AuditAction::Upgrade, new_manifest)
        }
    };
    let manifest = manifest.clone();
    let before = match &operation {
        types::TransactionOperation::Upgrade { old_manifest, .. } => {
            Some(old_manifest.store_version())
        }
        _ => None
    };

    let pending = transaction
        .pending
        .iter()
        .find(|p| pending_matches(p, &manifest))
        .cloned();
    let removed = match &operation {
        types::TransactionOperation::Upgrade { old_manifest, .. } => {
            transaction
                .pending
                .iter()
                .filter(|p| pending_matches(p, old_manifest))
                .filter(|p| Some(*p) != pending.as_ref())
                .cloned()
                .collect()
        }
        _ => Vec::new()
    };
    for old in removed {
        clear_pending(transaction, &old)?;
    }
    // Before the audit log: undoing needs this one.
    match pending {
        Some(pending) => {
            // Until then the disk tells that it was done (see [`settle`]).
            let can_wait = is_found_again(&pending, &operation);
            let event = Event::Finished {
                operation,
                store_dir: pending.store_dir,
                sub_package: pending.sub_package
            };
            if can_wait {
                note(transaction, event)?;
            } else {
                record(transaction, event)?;
            }
        }
        None => record(
            transaction,
            Event::Operation {
                operation,
                pending: transaction.pending.clone()
            }
        )?
    }
    tell_journal(transaction, &action, &manifest, before.as_deref());
    if let Err(e) = audit::log_event(action, &manifest, Some(&transaction.id)) {
        /// Said once: each package would say the same.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "Warning: this is missing in 'zoi history', which cannot be \
                 written: {e:#}"
            );
        });
    }
    Ok(())
}

/// Whether [`finished_operation`] can tell from the disk that `operation`,
/// which was recorded as `pending` when it began, was done.
fn is_found_again(
    pending: &types::PendingOperation,
    operation: &types::TransactionOperation
) -> bool {
    match operation {
        types::TransactionOperation::Install { .. } => {
            pending.previous.is_none() && pending.removed.is_none()
        }
        types::TransactionOperation::Uninstall { .. } => {
            pending.removed.is_some()
        }
        // The old build is looked for next to the new one.
        types::TransactionOperation::Upgrade {
            old_manifest: old,
            new_manifest: new
        } => {
            pending.previous.as_deref() == Some(&old.store_version())
                // The same build again is not told from one that was not.
                && old.store_version() != new.store_version()
                && !local::is_from_another_registry(old, new)
                && old.name == new.name
                && old.repo == new.repo
        }
    }
}

/// Tells the systemd journal, if there is one, that `transaction` did `action`
/// to the package `manifest`, which was at version `before` if it was
/// upgraded.
fn tell_journal(
    transaction: &types::Transaction,
    action: &audit::AuditAction,
    manifest: &types::InstallManifest,
    before: Option<&str>
) {
    let package = zoi_core::progress::package_name(
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref()
    );
    let version = manifest.store_version();
    let (name, message) = match (action, before) {
        (audit::AuditAction::Install, _) => {
            ("install", format!("Installed {package} {version}"))
        }
        (audit::AuditAction::Uninstall, _) => {
            ("remove", format!("Removed {package} {version}"))
        }
        (audit::AuditAction::Upgrade, before) => (
            "upgrade",
            format!(
                "Updated {package} from {} to {version}",
                before.unwrap_or("another version")
            )
        )
    };
    tell_journal_of(
        transaction,
        &message,
        &[
            ("ZOI_ACTION", name),
            ("ZOI_PACKAGE", &package),
            ("ZOI_VERSION", &version),
            ("ZOI_OLD_VERSION", before.unwrap_or_default()),
            ("ZOI_SCOPE", &manifest.scope.to_string())
        ]
    );
}

/// Sends `message` about `transaction` to the systemd journal, with `fields`
/// and those that every entry has.
fn tell_journal_of(
    transaction: &types::Transaction,
    message: &str,
    fields: &[(&str, &str)]
) {
    let mut all = vec![("ZOI_TRANSACTION", transaction.id.as_str())];
    if let Some(invocation) = &transaction.invocation {
        all.push(("ZOI_USER", &invocation.user));
        all.push(("ZOI_COMMAND", &invocation.command));
    }
    all.extend(fields);
    zoi_core::system_journal::send(message, &all);
}

/// Records that every package operation of `transaction_id` is done, once the
/// files of its packages are on the disk. If the steps after them are
/// interrupted, they are run again: undoing it could need builds that are
/// nowhere to be found by then. A transaction that is not in progress is left
/// alone.
///
/// # Errors
///
/// Returns an error if the log cannot be read or written.
pub fn record_in_place(transaction_id: &str) -> Result<()> {
    validate_transaction_id(transaction_id)?;
    let path = get_transactions_dir()?.join(log_file_name(transaction_id));
    if !path.exists() {
        return Ok(());
    }
    let mut transaction = transaction_log::read(&path)?;
    if transaction.in_place {
        return Ok(());
    }
    sync_changes(&transaction);
    record(&mut transaction, Event::InPlace(true))
}

/// Reads the unfinished transaction `transaction_id` to do more in it, after
/// [`record_in_place`]: an interruption undoes it again.
///
/// # Errors
///
/// Returns an error if the log cannot be read or written.
pub fn resume(transaction_id: &str) -> Result<types::Transaction> {
    let mut transaction = read_transaction(transaction_id)?;
    if transaction.in_place {
        record(&mut transaction, Event::InPlace(false))?;
    }
    Ok(transaction)
}

/// Commits a transaction by moving it to the history directory, once the files
/// of its packages are on the disk: a transaction in the history survives a
/// power loss, and one that is not is undone (see [`settle`]).
///
/// # Errors
///
/// Returns an error if the transaction directory cannot be accessed or if
/// the log file cannot be moved to the history directory.
pub fn commit(transaction_id: &str) -> Result<()> {
    validate_transaction_id(transaction_id)?;
    let dir = get_transactions_dir()?;
    let path = dir.join(log_file_name(transaction_id));
    if !path.exists() {
        return Ok(());
    }
    let mut finished = None;
    if let Ok(mut transaction) = transaction_log::read(&path) {
        sync_changes(&transaction);
        // The packages are in place: a full disk does not make this fail.
        let end = Event::End(jiff::Timestamp::now().to_string());
        if let Err(e) = record(&mut transaction, end) {
            eprintln!(
                "{} the end of the transaction was not recorded: {e:#}",
                "Warning:".yellow()
            );
        }
        finished = Some(transaction);
    }

    let history_dir = dir.join("history");
    fs::create_dir_all(&history_dir)?;
    let dest = history_dir.join(log_file_name(transaction_id));
    fs::rename(path, &dest)?;
    // Else a power loss soon after brings it back as an unfinished one.
    zoi_core::atomic::sync_renamed(&dest);
    zoi_core::atomic::sync_directory(&dir);
    if let Some(transaction) = finished {
        let count = transaction.operations.len();
        let what = if count == 1 { "change" } else { "changes" };
        tell_journal_of(
            &transaction,
            &format!("Finished a transaction with {count} {what}"),
            &[("ZOI_ACTION", "finish")]
        );
    }
    Ok(())
}

/// Records in `transaction_id`'s log (unfinished or committed) that the
/// steps `failed` failed after its packages were in place (see
/// [`types::Transaction::failed_steps`]). A transaction with no log (it
/// changed nothing) is left alone.
///
/// # Errors
///
/// Returns an error if the log cannot be read or written.
pub fn record_failed_steps(
    transaction_id: &str,
    failed: &[String]
) -> Result<()> {
    let path = get_transaction_path(transaction_id)?;
    if !path.exists() || failed.is_empty() {
        return Ok(());
    }
    let transaction = transaction_log::read(&path)?;
    transaction_log::append(
        &path,
        &transaction,
        &Event::FailedSteps(failed.to_vec())
    )
}

/// Returns a list of all files modified during a transaction.
///
/// # Errors
///
/// Returns an error if the transaction log file cannot be read or is
/// damaged.
pub fn get_modified_files(transaction_id: &str) -> Result<Vec<String>> {
    let path = get_transaction_path(transaction_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let transaction = transaction_log::read(&path)?;

    let mut files = HashSet::new();
    for op in transaction.operations {
        match op {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Uninstall { manifest } => {
                for file in manifest.installed_files {
                    files.insert(file);
                }
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                for file in old_manifest.installed_files {
                    files.insert(file);
                }
                for file in new_manifest.installed_files {
                    files.insert(file);
                }
            }
        }
    }
    Ok(files.into_iter().collect())
}

/// Returns a list of all packages modified during a transaction.
///
/// # Errors
///
/// Returns an error if the transaction log file cannot be read or is
/// damaged.
pub fn get_modified_packages(transaction_id: &str) -> Result<Vec<String>> {
    let path = get_transaction_path(transaction_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let transaction = transaction_log::read(&path)?;

    let mut packages = HashSet::new();
    for op in transaction.operations {
        match op {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Uninstall { manifest } => {
                packages.insert(manifest.name);
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                packages.insert(old_manifest.name);
                packages.insert(new_manifest.name);
            }
        }
    }
    Ok(packages.into_iter().collect())
}

/// Deletes a transaction log file.
///
/// # Errors
///
/// Returns an error if the transaction log file cannot be deleted.
pub fn delete_log(transaction_id: &str) -> Result<()> {
    let path = get_transaction_path(transaction_id)?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Lists all completed and in-progress transactions.
///
/// # Errors
///
/// Returns an error if the transaction directory cannot be read.
pub fn list_transactions() -> Result<Vec<TransactionMetadata>> {
    let mut transactions = Vec::new();
    for path in transaction_log_paths()? {
        // A single damaged log must not hide every other transaction.
        let transaction = match transaction_log::read(&path) {
            Ok(transaction) => transaction,
            Err(e) => {
                eprintln!(
                    "{} skipping a transaction log: {e:#}",
                    "Warning:".yellow()
                );
                continue;
            }
        };
        transactions.push(TransactionMetadata {
            state: State::of(&transaction)?,
            id: transaction.id,
            start_time: transaction.start_time,
            end_time: transaction.end_time,
            invocation: transaction.invocation,
            operation_count: transaction.operations.len(),
            failed_steps: transaction.failed_steps
        });
    }

    transactions.sort_by(|a, b| b.start_time.cmp(&a.start_time));
    Ok(transactions)
}

/// `name` or `name:sub`, for messages.
fn manifest_label(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    }
}

/// Removes the dependent links that packages installed by `transaction`
/// recorded on each other.
///
/// Those links describe the state being rolled back. Removing them up front
/// means no package directory that survives the rollback (one holding other
/// versions or sub-packages) keeps a link to a package that no longer
/// exists. Links to packages installed before the transaction are left to
/// each package's own removal, which drops them.
fn unlink_transaction_packages(transaction: &types::Transaction) {
    let installed: Vec<&types::InstallManifest> = transaction
        .operations
        .iter()
        .filter_map(|op| match op {
            types::TransactionOperation::Install { manifest } => {
                Some(manifest.as_ref())
            }
            _ => None
        })
        .collect();
    let ids: Vec<String> = installed
        .iter()
        .map(|m| local::installed_manifest_source(m))
        .collect();
    for manifest in &installed {
        let Ok(dir) = local::get_package_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name
        ) else {
            continue;
        };
        for id in &ids {
            let _ = local::remove_dependent(&dir, id);
        }
    }
}

/// Identity of a package for matching dependencies:
/// `(handle, repo, name, sub-package)`.
type PackageKey = (String, String, String, Option<String>);

/// Returns the identity of an installed manifest.
fn manifest_key(manifest: &types::InstallManifest) -> PackageKey {
    (
        manifest.registry_handle.clone(),
        manifest.repo.clone(),
        manifest.name.clone(),
        manifest.sub_package.clone()
    )
}

/// Parses a recorded `zoi:#handle@repo/name[:sub]@version` dependency into a
/// package identity, ignoring the version.
fn dependency_key(dep: &str) -> Option<PackageKey> {
    let source = dep.strip_prefix("zoi:")?.trim().strip_prefix('#')?;
    let (handle, rest) = source.split_once('@')?;
    let (repo_name, _version) = rest.rsplit_once('@')?;
    let (repo, name_sub) = repo_name.rsplit_once('/')?;
    let (name, sub) = match name_sub.split_once(':') {
        Some((name, sub)) => (name, Some(sub.to_string())),
        None => (name_sub, None)
    };
    Some((handle.into(), repo.into(), name.into(), sub))
}

/// Whether the dependency `dep` names the package `key`. A dependency
/// without a sub-package matches every sub-package of that package.
fn dependency_matches(dep: &PackageKey, key: &PackageKey) -> bool {
    dep.0 == key.0
        && dep.1 == key.1
        && dep.2 == key.2
        && (dep.3.is_none() || dep.3 == key.3)
}

/// Orders a transaction's operations for rollback.
///
/// Operations are undone newest first. When every operation is an install
/// (an `install` transaction, the common case), they are additionally
/// ordered by the dependencies the manifests recorded: a package is removed
/// before the packages it depends on, so its pre-remove hooks still find
/// them. Packages that do not depend on each other, and any dependency
/// cycle, keep newest-first order.
fn rollback_order(
    operations: &[types::TransactionOperation]
) -> Vec<&types::TransactionOperation> {
    let newest_first: Vec<&types::TransactionOperation> =
        operations.iter().rev().collect();
    let installs: Option<Vec<&types::InstallManifest>> = newest_first
        .iter()
        .map(|op| match op {
            types::TransactionOperation::Install { manifest } => {
                Some(manifest.as_ref())
            }
            _ => None
        })
        .collect();
    let Some(installs) = installs else {
        return newest_first;
    };

    let keys: Vec<PackageKey> =
        installs.iter().map(|m| manifest_key(m)).collect();
    // depends_on[i] lists the installs that install i depends on.
    let depends_on: Vec<Vec<usize>> = installs
        .iter()
        .enumerate()
        .map(|(i, manifest)| {
            let deps: Vec<PackageKey> = manifest
                .installed_dependencies
                .iter()
                .filter_map(|d| dependency_key(d))
                .collect();
            keys.iter()
                .enumerate()
                .filter(|(j, key)| {
                    *j != i && deps.iter().any(|d| dependency_matches(d, key))
                })
                .map(|(j, _)| j)
                .collect()
        })
        .collect();

    // Remove a package only once nothing remaining depends on it.
    let mut dependents = vec![0usize; installs.len()];
    for deps in &depends_on {
        for &j in deps {
            if let Some(count) = dependents.get_mut(j) {
                *count += 1;
            }
        }
    }
    let mut done = vec![false; installs.len()];
    let mut order = Vec::with_capacity(installs.len());
    let pending = |done: &[bool], i: usize| done.get(i) == Some(&false);
    while order.len() < installs.len() {
        // The newest package nothing remaining depends on; with a cycle,
        // the newest remaining package.
        let next = (0..installs.len())
            .find(|&i| pending(&done, i) && dependents.get(i) == Some(&0))
            .or_else(|| (0..installs.len()).find(|&i| pending(&done, i)));
        let Some(i) = next else { break };
        if let Some(flag) = done.get_mut(i) {
            *flag = true;
        }
        order.push(i);
        for &j in depends_on.get(i).map_or(&[][..], Vec::as_slice) {
            if let Some(count) = dependents.get_mut(j) {
                *count = count.saturating_sub(1);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|i| newest_first.get(i).copied())
        .collect()
}

/// Undoes all operations recorded in a transaction, newest first.
///
/// A package that was half done when Zoi was interrupted is settled first (see
/// [`settle`]). Then every build that has to come back is found, in the store
/// or as an archive that is fetched and verified. If one cannot be, nothing
/// else is changed. Then:
/// - Installed packages are removed. Dependents never block this (see
///   `zoi_uninstall::rollback_install`), collections do not cascade into their
///   dependencies, and a package that is already gone counts as undone, so an
///   incomplete rollback can simply be run again.
/// - Removed packages are installed again.
/// - Upgraded packages get their old build back; one that was replaced by the
///   same build stays.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be read, the transaction is
/// another project's, a package cannot be put back (nothing was changed then),
/// or an operation could not be undone. The log is kept in every case.
pub fn rollback(transaction_id: &str) -> Result<()> {
    let Some(transaction) = settle(transaction_id)? else {
        return Ok(());
    };
    check_project(&transaction)?;

    println!("\n{} Starting Rollback...", "::".bold().blue());
    let mut steps = undo::plan(&rollback_order(&transaction.operations))?;
    undo::fetch(&mut steps)?;
    if transaction.in_place {
        // Interrupted from here on, it is undone further, not finished.
        transaction_log::append(
            &get_transaction_path(transaction_id)?,
            &transaction,
            &Event::InPlace(false)
        )?;
    }

    unlink_transaction_packages(&transaction);

    let mut rollback_failed = false;
    let mut replaced = Vec::new();
    let count = steps.len();
    let live = zoi_core::screen::Live::new("Undoing", count);
    for step in steps {
        let _shown = live.step(&manifest_label(step.manifest()));
        match step.run() {
            Ok(build) => replaced.extend(build),
            Err(e) => {
                eprintln!(
                    "{} Failed to roll back {e:#}",
                    "Error:".red().bold()
                );
                rollback_failed = true;
            }
        }
        live.advance();
    }
    // The packages are back either way.
    if let Err(e) = undo::finish(&replaced) {
        eprintln!(
            "{} Could not clear away the replaced versions: {e:#}",
            "Warning:".yellow()
        );
    }

    if rollback_failed {
        drop(live);
        return Err(anyhow!(
            "Rollback for transaction '{transaction_id}' was incomplete; its \
             log was retained for recovery"
        ));
    }

    sync_changes(&transaction);
    live.summarize("Undid the changes to", count);
    println!("{}", ":: Rollback Complete".bold().blue());
    tell_journal_of(
        &transaction,
        &format!("Undid the changes to {count} packages"),
        &[("ZOI_ACTION", "undo")]
    );
    delete_log(transaction_id)?;
    Ok(())
}

/// Shows how [`rollback`] would undo a transaction. Nothing is changed or
/// downloaded.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be read, the transaction is
/// another project's, or a package cannot be put back.
pub fn preview(transaction_id: &str) -> Result<()> {
    let transaction = read_transaction(transaction_id)?;
    check_project(&transaction)?;
    for pending in transaction.pending.iter().filter(|p| was_begun(p)) {
        println!(
            "{} was not finished: what was changed so far is put back.",
            pending.label.cyan()
        );
    }
    let steps = undo::plan(&rollback_order(&transaction.operations))?;
    if steps.is_empty() && transaction.pending.is_empty() {
        println!("This transaction changed nothing.");
    }
    for step in &steps {
        println!("{}", step.describe());
    }
    Ok(())
}

/// The project whose packages `transaction` changed, when that is not the
/// one in the current directory: its packages cannot be found from here.
#[must_use]
pub fn other_project(transaction: &types::Transaction) -> Option<PathBuf> {
    let directory = PathBuf::from(transaction.directory.as_ref()?);
    let own_store = directory.join(".zoi");
    let changes_project = transaction.operations.iter().any(|operation| {
        changed_manifest(operation).scope == types::Scope::Project
    }) || transaction
        .pending
        .iter()
        .any(|pending| Path::new(&pending.store_dir).starts_with(&own_store));
    let real =
        |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let here = std::env::current_dir().ok()?;
    (changes_project && real(&here) != real(&directory)).then_some(directory)
}

/// Refuses a transaction of [`other_project`].
///
/// # Errors
///
/// Returns an error that names the project.
fn check_project(transaction: &types::Transaction) -> Result<()> {
    let Some(directory) = other_project(transaction) else {
        return Ok(());
    };
    if directory.is_dir() {
        return Err(anyhow!(
            "Transaction {} changed the packages of the project in {}. Run \
             this command there.",
            transaction.id,
            directory.display()
        ));
    }
    Err(anyhow!(
        "Transaction {} changed the packages of a project that is gone ({}).",
        transaction.id,
        directory.display()
    ))
}

/// The manifest an operation is about: for an upgrade, the new one.
fn changed_manifest(
    operation: &types::TransactionOperation
) -> &types::InstallManifest {
    match operation {
        types::TransactionOperation::Install { manifest }
        | types::TransactionOperation::Uninstall { manifest }
        | types::TransactionOperation::Upgrade {
            new_manifest: manifest,
            ..
        } => manifest
    }
}

/// Brings the log of a transaction that was interrupted in line with the disk,
/// and returns the transaction (`None` when it has no log: it changed
/// nothing). Afterwards nothing is pending:
/// - A package that was half installed is as it was before (see
///   [`zoi_install::journal`]).
/// - One that was installed, or removed at least in part, is recorded as an
///   operation.
///
/// # Errors
///
/// Returns an error if the log cannot be read or written, the transaction is
/// another project's, or a half-installed package cannot be put back.
pub fn settle(transaction_id: &str) -> Result<Option<types::Transaction>> {
    let path = get_transaction_path(transaction_id)?;
    if !path.exists() {
        return Ok(None);
    }
    let mut transaction = transaction_log::read(&path)?;
    if transaction.pending.is_empty() {
        // Undoing it can have been interrupted too, while it put a package
        // back: that one only seems to be installed.
        if other_project(&transaction).is_none() {
            recover_installs(&transaction)?;
        }
        return Ok(Some(transaction));
    }
    check_project(&transaction)?;
    recover_installs(&transaction)?;
    for pending in transaction.pending.clone() {
        if let Some(operation) = finished_operation(&pending) {
            record_operation(&mut transaction, operation)?;
        } else {
            remove_unfinished(&pending)?;
        }
    }
    // At once: none of them is changed again before.
    record(&mut transaction, Event::Pending(Vec::new()))?;
    Ok(Some(transaction))
}

/// The `zoi helper` subcommand that puts back, as root, what interrupted
/// installs of system packages changed.
pub const RECOVER_INSTALLS_HELPER: &str = "recover-installs";

/// Puts back what half-installed packages changed in the scopes `transaction`
/// is about, as root for system packages.
///
/// # Errors
///
/// Returns an error if a change cannot be undone.
fn recover_installs(transaction: &types::Transaction) -> Result<()> {
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        if zoi_core::utils::has_no_place(scope) {
            continue;
        }
        let store = local::get_store_base_dir(scope)?;
        let is_about = transaction
            .pending
            .iter()
            .any(|op| Path::new(&op.store_dir).starts_with(&store))
            || transaction
                .operations
                .iter()
                .any(|operation| changed_manifest(operation).scope == scope);
        if !is_about || !journal::is_waiting(scope) {
            continue;
        }
        if zoi_core::utils::system_scope_needs_escalation(scope) {
            zoi_uninstall::run_helper_as_root(RECOVER_INSTALLS_HELPER, "null")?;
        } else {
            journal::recover(scope)?;
        }
    }
    Ok(())
}

/// The operation `pending` turned out to be: it was done, but Zoi was
/// interrupted before that was recorded. A removal that was begun counts.
/// `None` when nothing was changed.
fn finished_operation(
    pending: &types::PendingOperation
) -> Option<types::TransactionOperation> {
    if let Some(manifest) = &pending.removed {
        return (!undo::is_intact(manifest)).then(|| {
            types::TransactionOperation::Uninstall {
                manifest: manifest.clone()
            }
        });
    }
    let build = |dir: &Path, sub_package: Option<&str>| {
        let path = local::find_store_manifest(dir, sub_package)?;
        local::read_store_manifest(&path).ok().map(Box::new)
    };
    let store_dir = Path::new(&pending.store_dir);
    let sub_package = pending.sub_package.as_deref();
    let previous_sub = sub_package.filter(|_| !pending.previous_whole);
    let new_manifest = build(store_dir, sub_package)?;
    match &pending.previous {
        // The same build again.
        Some(version) if *version == new_manifest.store_version() => None,
        Some(version) => Some(types::TransactionOperation::Upgrade {
            old_manifest: build(
                &store_dir.parent()?.join(version),
                previous_sub
            )?,
            new_manifest
        }),
        None => Some(types::TransactionOperation::Install {
            manifest: new_manifest
        })
    }
}

/// Removes the store directory of a build that was being installed, if it
/// has no manifest at all: it was never installed.
///
/// # Errors
///
/// Returns an error if it cannot be removed.
fn remove_unfinished(pending: &types::PendingOperation) -> Result<()> {
    let dir = Path::new(&pending.store_dir);
    if pending.removed.is_some()
        || !dir.is_dir()
        || zoi_uninstall::has_store_manifests(dir)
    {
        return Ok(());
    }
    println!("Removing the partly installed {}...", pending.label.cyan());
    fs::remove_dir_all(dir)
        .map_err(|e| anyhow!("Could not remove {}: {e}", dir.display()))
}

/// Waits until the files of the packages `transaction` changed are on the
/// disk.
fn sync_changes(transaction: &types::Transaction) {
    let mut paths = Vec::new();
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        if !transaction
            .operations
            .iter()
            .any(|operation| changed_manifest(operation).scope == scope)
        {
            continue;
        }
        paths.extend(local::get_store_base_dir(scope).ok());
        match scope {
            types::Scope::User => {
                paths.extend(zoi_core::utils::get_target_user_home());
            }
            // Often filesystems of their own.
            types::Scope::System => paths.extend(
                ["/", "/usr", "/etc", "/var", "/opt"]
                    .map(zoi_core::sysroot::apply_sysroot)
            ),
            types::Scope::Project => {}
        }
    }
    zoi_core::atomic::sync_filesystems(&paths);
}

/// Returns the ID of the most recently created transaction, if any.
///
/// # Errors
///
/// Returns an error if the transaction directory cannot be read.
pub fn get_last_transaction_id() -> Result<Option<String>> {
    // Ids are UUID v7, which sort by creation time. Committed logs are in
    // `history/`, and a committed transaction is as much "the last one" as
    // an unfinished one.
    Ok(transaction_log_paths()?
        .iter()
        .filter_map(|path| path.file_stem().and_then(|s| s.to_str()))
        .filter(|id| validate_transaction_id(id).is_ok())
        .max()
        .map(String::from))
}

/// Every transaction log file: unfinished ones in the transactions
/// directory and committed ones in its `history/`.
fn transaction_log_paths() -> Result<Vec<PathBuf>> {
    let dir = get_transactions_dir()?;
    let mut paths = Vec::new();
    for dir in [dir.clone(), dir.join("history")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            if is_log_file(&path) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

/// The ids of every recorded transaction, finished or not.
///
/// # Errors
///
/// Returns an error if the transaction directory cannot be read.
pub fn ids() -> Result<Vec<String>> {
    Ok(transaction_log_paths()?
        .iter()
        .filter_map(|path| path.file_stem()?.to_str().map(str::to_string))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An install of `name[:sub]` that depends on `deps`
    /// (`name` or `name:sub`).
    fn install(name: &str, deps: &[&str]) -> types::TransactionOperation {
        let (name, sub) = match name.split_once(':') {
            Some((name, sub)) => (name, Some(sub.to_string())),
            None => (name, None)
        };
        types::TransactionOperation::Install {
            manifest: Box::new(types::InstallManifest {
                name: name.to_string(),
                version: "1.0.0".to_string(),
                epoch: 0,
                revision: "1".to_string(),
                sub_package: sub,
                repo: "core".to_string(),
                repo_type: "official".to_string(),
                registry_handle: "zoidberg".to_string(),
                package_type: types::PackageType::Package,
                description: String::new(),
                reason: types::InstallReason::Direct,
                scope: types::Scope::System,
                bins: None,
                alternatives: None,
                conflicts: None,
                replaces: None,
                provides: None,
                detected_deps: None,
                backup: None,
                recommended: Vec::new(),
                protected: false,
                installed_dependencies: deps
                    .iter()
                    .map(|d| format!("zoi:#zoidberg@core/{d}@1.0.0"))
                    .collect(),
                dependencies_v2: None,
                chosen_options: vec![],
                chosen_optionals: vec![],
                install_method: None,
                platform: String::new(),
                service: None,
                installed_files: vec![].into(),
                file_digests: None,
                signature_verified: false,
                archive: None,
                attributes: None,
                installed_size: None,
                sandbox: None,
                completions: None
            })
        }
    }

    /// The rollback order as `name[:sub]` labels.
    fn order(ops: &[types::TransactionOperation]) -> Vec<String> {
        rollback_order(ops)
            .into_iter()
            .filter_map(|op| match op {
                types::TransactionOperation::Install { manifest } => {
                    Some(manifest_label(manifest))
                }
                _ => None
            })
            .collect()
    }

    #[test]
    fn transaction_ids_strictly_increase() {
        let ids: Vec<String> =
            (0..2000).map(|_| new_transaction_id()).collect();
        for pair in ids.windows(2) {
            if let [a, b] = pair {
                assert!(a < b, "{a} !< {b}");
            }
        }
    }

    #[test]
    fn dependents_are_removed_before_their_dependencies() {
        // Recorded out of dependency order, as parallel installs can be.
        let ops = [
            install("app", &["lib"]),
            install("lib", &["glibc"]),
            install("glibc", &[]),
            install("tool", &["glibc"])
        ];
        let order = order(&ops);
        let pos = |name: &str| {
            order.iter().position(|n| n == name).expect("in order")
        };
        assert!(pos("app") < pos("lib"), "{order:?}");
        assert!(pos("lib") < pos("glibc"), "{order:?}");
        assert!(pos("tool") < pos("glibc"), "{order:?}");
    }

    #[test]
    fn sub_packages_and_cycles_are_handled() {
        let ops = [
            install("gcc:libgcc", &[]),
            install("gcc:libstdc++", &["gcc:libgcc"]),
            install("a", &["b"]),
            install("b", &["a"])
        ];
        let order = order(&ops);
        assert_eq!(order.len(), 4, "{order:?}");
        let pos = |name: &str| {
            order.iter().position(|n| n == name).expect("in order")
        };
        assert!(pos("gcc:libstdc++") < pos("gcc:libgcc"), "{order:?}");
    }
}
