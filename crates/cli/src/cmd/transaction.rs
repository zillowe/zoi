//! Logic for the `transaction` command.

use anyhow::Result;
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{ContentArrangement, Table};
use zoi_core::invocation;

use crate::pkg::transaction::State;
use crate::pkg::{install, local, recorder, transaction, types};

/// Returns the source of the installed manifest.
fn manifest_source(manifest: &types::InstallManifest) -> String {
    local::installed_manifest_source(manifest)
}

/// The recorded time `time`, for people: in this machine's time zone.
fn local_time(time: &str) -> String {
    time.parse::<jiff::Timestamp>().map_or_else(
        |_| time.to_string(),
        |time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        }
    )
}

/// The document `zoi transaction list --json` prints for `transactions`.
fn list_json(
    transactions: &[transaction::TransactionMetadata]
) -> serde_json::Value {
    let transactions: Vec<serde_json::Value> = transactions
        .iter()
        .map(|entry| {
            serde_json::json!({
                "id": entry.id,
                "start_time": entry.start_time,
                "end_time": entry.end_time,
                "user": entry.invocation.as_ref().map(|by| &by.user),
                "command": entry.invocation.as_ref().map(|by| &by.command),
                "state": entry.state.id(),
                "operations": entry.operation_count,
                "failed_steps": entry.failed_steps,
            })
        })
        .collect();
    serde_json::json!({
        "schema": "zoi.transactions.v1",
        "transactions": transactions,
    })
}

/// List all transaction logs, in a table or as JSON.
///
/// # Errors
///
/// Returns an error if the transaction list cannot be retrieved.
pub fn list(json: bool) -> Result<()> {
    let transactions = transaction::list_transactions()?;
    if json {
        return crate::cmd::ux::emit_plan_json(&list_json(&transactions));
    }
    if transactions.is_empty() {
        println!("No transaction logs found.");
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            "ID",
            "Started",
            "User",
            "Command",
            "Operations",
            "State",
        ]);

    for entry in transactions {
        let (user, command) = entry
            .invocation
            .map(|by| (by.user, invocation::shorten(&by.command, 60)))
            .unwrap_or_default();
        table.add_row(vec![
            entry.id,
            local_time(&entry.start_time),
            user,
            command,
            entry.operation_count.to_string(),
            entry.state.to_string(),
        ]);
    }

    println!("{table}");
    Ok(())
}

/// List modified files for a specific transaction.
///
/// # Errors
///
/// Returns an error if the modified files for the given transaction ID cannot
/// be retrieved.
pub fn files(transaction_id: &str) -> Result<()> {
    let transaction = transaction::read_transaction(transaction_id)?;
    let mut manifests = Vec::new();
    for op in &transaction.operations {
        match op {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Uninstall { manifest } => {
                manifests.push(manifest.as_ref());
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                manifests.push(old_manifest.as_ref());
                manifests.push(new_manifest.as_ref());
            }
        }
    }

    // Files are recorded relative to their package's store directory
    // (`${pkgstore}/...`); each is shown expanded, with its package.
    let mut modified_files: Vec<(String, String)> = Vec::new();
    for manifest in manifests {
        let label = match &manifest.sub_package {
            Some(sub) => format!("{}:{sub}", manifest.name),
            None => manifest.name.clone()
        };
        let version_dir = crate::pkg::local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        );
        for file in &manifest.installed_files {
            let path = version_dir
                .as_ref()
                .ok()
                .and_then(|dir| {
                    crate::pkg::utils::expand_placeholders(
                        file,
                        dir,
                        manifest.scope
                    )
                    .ok()
                })
                .unwrap_or_else(|| file.clone());
            modified_files.push((path, label.clone()));
        }
    }
    modified_files.sort();
    modified_files.dedup();

    if modified_files.is_empty() {
        println!(
            "No modified files recorded for transaction '{transaction_id}'."
        );
        return Ok(());
    }

    println!(
        "{} Files modified by transaction '{}':",
        "::".bold().blue(),
        transaction_id.cyan()
    );
    for (path, package) in modified_files {
        println!("  - {path} ({})", package.cyan());
    }
    Ok(())
}

/// Show details for a specific transaction.
///
/// # Errors
///
/// Returns an error if the transaction with the given ID cannot be read.
pub fn show(transaction_id: &str) -> Result<()> {
    let transaction = transaction::read_transaction(transaction_id)?;

    println!(
        "{} Transaction {}",
        "::".bold().blue(),
        transaction.id.cyan()
    );
    if let Some(by) = &transaction.invocation {
        println!("Command: {}", by.command);
        println!("User: {}", by.user);
    }
    println!("Started: {}", local_time(&transaction.start_time));
    if let Some(end) = &transaction.end_time {
        println!("Finished: {}", local_time(end));
    }
    match State::of(&transaction)? {
        State::Unfinished => {
            println!("{} it was interrupted.", "Unfinished:".red().bold());
            say_how_to_resolve(&transaction);
        }
        State::Running => println!("Zoi is still working on it."),
        State::Done | State::BootFailed => {}
    }
    println!("Operations: {}", transaction.operations.len());
    if !transaction.failed_steps.is_empty() {
        println!(
            "{} the steps after its packages failed, so the machine may not \
             boot them:",
            "Incomplete:".red().bold()
        );
        for step in &transaction.failed_steps {
            println!("  - {step}");
        }
        println!(
            "  Fix the cause and run `sudo zoi system boot regenerate`, or \
             undo it with `zoi transaction undo {}`.",
            transaction.id
        );
    }

    for (index, operation) in transaction.operations.iter().enumerate() {
        match operation {
            types::TransactionOperation::Install { manifest } => {
                println!(
                    "{}. install {}",
                    index + 1,
                    manifest_source(manifest).green()
                );
            }
            types::TransactionOperation::Uninstall { manifest } => {
                println!(
                    "{}. uninstall {}",
                    index + 1,
                    manifest_source(manifest).red()
                );
            }
            types::TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                println!(
                    "{}. upgrade {} -> {}",
                    index + 1,
                    manifest_source(old_manifest).yellow(),
                    manifest_source(new_manifest).green()
                );
            }
        }
    }

    Ok(())
}

/// Undoes a transaction by reverting all of its recorded operations in
/// reverse order. Falls back to the most recent transaction when no ID is
/// given. With `dry_run`, only shows what that would do.
///
/// Warns of known security problems in the versions that come back, but never
/// refuses because of them: they were installed before, and undoing is the
/// way out of an update that went wrong.
///
/// # Errors
///
/// Returns an error if the transaction cannot be read or the revert fails, or
/// would fail for a package that cannot be found.
pub fn undo(id: Option<&str>, dry_run: bool, yes: bool) -> Result<()> {
    use crate::utils;

    let last = || {
        transaction::get_last_transaction_id()?
            .ok_or_else(|| anyhow::anyhow!("No transactions found to undo."))
    };
    if dry_run {
        let transaction_id = id.map_or_else(last, |id| Ok(id.to_string()))?;
        println!(
            "{} Undoing transaction {} would do this:",
            "::".bold().blue(),
            transaction_id.cyan()
        );
        transaction::preview(&transaction_id)?;
        warn_of_problems(&transaction_id);
        return Ok(());
    }

    let transaction_id = id.map_or_else(last, |id| Ok(id.to_string()))?;
    let tx = transaction::read_transaction(&transaction_id)?;
    refuse_in_snapshot(&tx)?;
    refuse_protected(&tx)?;
    warn_of_problems(&transaction_id);

    if !utils::confirm_command(
        "This will revert all operations recorded in the transaction. Are you \
         sure?",
        yes
    )? {
        println!("Operation aborted.");
        return Ok(());
    }

    println!("Undoing transaction {transaction_id}...");
    // An undo is finished rather than left halfway.
    let _interrupts = crate::interrupt::start_change();
    // Also runs the steps after it for what the undo changed back: a
    // restored kernel gets its initramfs and boot entries again.
    let problems = crate::cmd::post_transaction::rollback(&transaction_id)?;
    if !problems.is_empty() {
        return Err(crate::cmd::post_transaction::failure(
            "The transaction was undone",
            &problems
        ));
    }
    println!("{}", "Transaction undone successfully.".green());
    Ok(())
}

/// Fails in a booted snapshot when `tx` changed the system's packages.
fn refuse_in_snapshot(tx: &types::Transaction) -> Result<()> {
    if crate::cmd::post_transaction::scope_of(tx) == types::Scope::System {
        zoi_system::snapshot::refuse_in_snapshot()?;
    }
    Ok(())
}

/// Fails if undoing `tx` removes a package it installed that the system
/// cannot do without.
///
/// # Errors
///
/// Returns an error that names it, or if the installed packages cannot be
/// read.
pub fn refuse_protected(tx: &types::Transaction) -> Result<()> {
    let new = zoi_core::transaction_log::new_packages(tx);
    let installed = local::get_installed_packages()?;
    crate::pkg::uninstall::protected::Protection::load().check(
        installed.iter().filter(|manifest| {
            new.iter().any(|new| {
                crate::pkg::uninstall::plan::same_package(new, manifest)
            })
        })
    )
}

/// The known security problems that undoing `tx` brings back: those of the
/// builds it replaced or removed that what is installed now does not have.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn problems_brought_back(
    tx: &types::Transaction
) -> Result<Vec<zoi_core::progress::KnownProblem>> {
    let builds: Vec<install::preflight::NewBuild<'_>> =
        zoi_core::transaction_log::brought_back(tx)
            .into_iter()
            .map(Into::into)
            .collect();
    Ok(install::preflight::problems_brought(
        &builds,
        &local::get_installed_packages()?
    ))
}

/// Warns of what [`problems_brought_back`] finds for the transaction `id`.
/// Undoing it says what is wrong with one that cannot be read.
fn warn_of_problems(id: &str) {
    let Ok(problems) = transaction::read_transaction(id)
        .and_then(|tx| problems_brought_back(&tx))
    else {
        return;
    };
    if problems.is_empty() {
        return;
    }
    install::preflight::print_problems(&problems);
    println!(
        "{} Undoing brings these versions back. Update them again when the \
         reason for undoing is gone.\n",
        "::".bold().yellow()
    );
}

/// The transactions an earlier Zoi run started and neither committed nor
/// rolled back: it was killed, or the machine lost power. Only meaningful
/// while holding Zoi's lock, so that none belongs to a running process.
pub(crate) fn interrupted() -> Vec<types::Transaction> {
    transaction::interrupted().unwrap_or_else(|e| {
        eprintln!(
            "{} could not look for interrupted transactions: {e:#}",
            "Warning:".yellow()
        );
        Vec::new()
    })
}

/// Says that `tx` was interrupted, and where.
fn describe_interrupted(tx: &types::Transaction) {
    eprintln!(
        "{} An earlier Zoi transaction did not finish ({}, started {}): {} \
         package operation(s) completed.",
        "Warning:".yellow().bold(),
        tx.id,
        tx.start_time,
        tx.operations.len()
    );
    for pending in tx.pending.iter().filter(|p| transaction::was_begun(p)) {
        let doing = match pending.action.as_str() {
            "remove" => "removing",
            "upgrade" => "upgrading to",
            _ => "installing"
        };
        eprintln!("  It was interrupted while {doing} {}.", pending.label);
    }
}

/// Says how to resolve the interrupted transaction `tx` by hand.
fn say_how_to_resolve(tx: &types::Transaction) {
    let place = transaction::other_project(tx)
        .filter(|directory| directory.is_dir())
        .map_or_else(String::new, |directory| {
            format!(" Run it in {}.", directory.display())
        });
    eprintln!(
        "  Undo it with `zoi transaction undo {}`, or keep its changes with \
         `zoi transaction commit {}`.{place}",
        tx.id, tx.id
    );
}

/// Warns about interrupted transactions, for a command that changes nothing.
/// Returns how many there are.
pub fn warn_interrupted() -> usize {
    let interrupted = interrupted();
    for tx in &interrupted {
        describe_interrupted(tx);
        if transaction::other_project(tx).is_none() {
            eprintln!(
                "  The next command that changes packages {}.",
                if tx.in_place {
                    "finishes it"
                } else {
                    "undoes it"
                }
            );
        }
        say_how_to_resolve(tx);
    }
    interrupted.len()
}

/// Offline mode, until it is dropped.
struct Offline {
    /// Whether it was on before.
    before: bool
}

impl Offline {
    /// Turns it on.
    fn start() -> Self {
        let before = zoi_core::offline::is_offline();
        zoi_core::offline::set_offline(true);
        Self { before }
    }
}

impl Drop for Offline {
    fn drop(&mut self) {
        zoi_core::offline::set_offline(self.before);
    }
}

/// Undoes what an earlier Zoi run was doing when it was killed or the machine
/// lost power, newest first, before another command changes packages. Called
/// while holding Zoi's lock. One whose packages were all in place is finished
/// instead (see [`types::Transaction::in_place`]), and so is one that needs a
/// build that cannot come back.
///
/// Nothing is downloaded or built for it. A transaction of another project is
/// left as it is, with a warning that says how to go on. In a booted snapshot
/// all are.
pub fn recover_interrupted() {
    if zoi_system::snapshot::running_from().is_some() {
        warn_interrupted();
        return;
    }
    // Installs that no transaction of this user tells about.
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        if install::journal::is_waiting(scope)
            && !zoi_core::utils::system_scope_needs_escalation(scope)
            && let Err(e) = install::journal::recover(scope)
        {
            eprintln!("{} {e:#}", "Warning:".yellow());
        }
    }
    let interrupted = interrupted();
    if interrupted.is_empty() {
        return;
    }
    let _interrupts = crate::interrupt::start_change();
    let _offline = Offline::start();
    let mut stopped = false;
    for tx in interrupted.iter().rev() {
        describe_interrupted(tx);
        // One that is older cannot be undone before those after it.
        if stopped || transaction::other_project(tx).is_some() {
            say_how_to_resolve(tx);
            continue;
        }
        if tx.in_place {
            eprintln!("  All its packages are in place. Finishing it.");
            if let Err(e) = finish(tx) {
                eprintln!("{} {e:#}", "Warning:".yellow());
                stopped = true;
            }
            continue;
        }
        eprintln!("  Undoing it.");
        // Steps after it that fail print why.
        if let Err(e) = crate::cmd::post_transaction::rollback(&tx.id) {
            eprintln!("{} It could not be undone: {e:#}", "Warning:".yellow());
            // Each package it did is whole, and it can still be undone when
            // it is finished. Left open, every command would try again.
            if e.is::<transaction::undo::CannotUndo>() {
                match keep(&tx.id) {
                    Ok(()) => {
                        eprintln!(
                            "  Its finished changes are kept instead. An \
                             update it was part of goes on with `zoi update \
                             --all`; `zoi transaction undo {}` tries again to \
                             undo it, with downloads.",
                            tx.id
                        );
                        continue;
                    }
                    Err(e) => eprintln!("{} {e:#}", "Warning:".yellow())
                }
            }
            say_how_to_resolve(tx);
            stopped = true;
        }
    }
    // A failure of the command itself does not undo this.
    zoi_core::progress::keep_changes();
    zoi_core::progress::phase(zoi_core::progress::Phase::Resolve);
}

/// Takes Zoi's lock for something that installs or removes packages without
/// being one of the commands that take it at the start (`zoi exec`, the
/// library), and undoes or finishes what was interrupted first (see
/// [`recover_interrupted`]). With `dry_run`, only warns of that.
///
/// Within something that holds the lock already, nothing was interrupted.
///
/// # Errors
///
/// Returns an error if the lock cannot be taken.
pub fn lock_store(dry_run: bool) -> Result<crate::pkg::lock::LockGuard> {
    let guard = crate::pkg::lock::acquire_lock()?;
    if guard.is_first() {
        if dry_run {
            warn_interrupted();
        } else {
            recover_interrupted();
        }
    }
    Ok(guard)
}

/// Brings the lockfiles up to date with what `tx` changed: they are written
/// at the end of a transaction (see [`recorder::Batch`]), so one that was
/// killed left them as they were before it. Its project, if it changed one's
/// packages, is the one in the current directory.
///
/// # Errors
///
/// Returns an error if the installed packages or a lockfile cannot be read,
/// or a package cannot be recorded.
fn complete_records(tx: &types::Transaction) -> Result<()> {
    let _records = recorder::Batch::open();
    for operation in &tx.operations {
        let (types::TransactionOperation::Install { manifest }
        | types::TransactionOperation::Uninstall { manifest }
        | types::TransactionOperation::Upgrade {
            new_manifest: manifest,
            ..
        }) = operation;
        let installed = local::is_package_installed(
            &manifest.name,
            Some(&manifest.repo),
            manifest.sub_package.as_deref(),
            manifest.scope
        )?;
        let Some(installed) = installed else {
            // A log that does not say which project it is about may be
            // another one's, whose record is not to be touched.
            if manifest.scope != types::Scope::Project || tx.directory.is_some()
            {
                recorder::remove_package_from_record(manifest)?;
            }
            continue;
        };
        if !recorder::is_recorded(&installed)? {
            crate::pkg::uninstall::record_installed(&installed)?;
        }
        install::split::complete_records(&installed);
    }
    Ok(())
}

/// Does what an interrupted transaction whose packages stay has left to do:
/// the records, the steps after the packages (hooks, boot files), the commit,
/// and what follows an upgrade. Steps that fail print why.
///
/// # Errors
///
/// Returns an error if the packages cannot be recorded, the transaction
/// cannot be committed, or an upgrade cannot be finished.
fn finish(tx: &types::Transaction) -> Result<()> {
    complete_records(tx)?;
    crate::cmd::post_transaction::run(
        &tx.id,
        crate::cmd::post_transaction::scope_of(tx)
    );
    crate::cmd::post_transaction::commit(&tx.id)?;
    crate::cmd::update::finish_interrupted(tx)
}

/// Finishes the interrupted transaction `id` with the changes it made (see
/// [`commit`]).
///
/// # Errors
///
/// Returns an error if the package it was interrupted at cannot be put back
/// or removed, or as [`finish`] does.
fn keep(id: &str) -> Result<()> {
    let tx = transaction::read_transaction(id)?;
    let removing: Vec<types::InstallManifest> = tx
        .pending
        .iter()
        .filter_map(|pending| pending.removed.as_deref())
        .filter(|manifest| !transaction::undo::is_intact(manifest))
        // Once it is settled, a removal that was begun counts as done.
        .chain(tx.operations.iter().filter_map(|operation| {
            match operation {
                types::TransactionOperation::Uninstall { manifest } => {
                    transaction::undo::missing_files(manifest)
                        .is_some_and(|missing| missing > 0)
                        .then_some(&**manifest)
                }
                _ => None
            }
        }))
        .cloned()
        .collect();
    let tx = transaction::settle(id)?.unwrap_or(tx);
    for manifest in &removing {
        crate::cmd::update::hand_over_to_installed(manifest)?;
        crate::pkg::uninstall::rollback_install(manifest, false)?;
    }
    finish(&tx)
}

/// Marks an interrupted transaction as finished, keeping its changes, so it
/// is not undone. The package it was interrupted at is not left half done: one
/// that was being installed is as it was before, and one that was being
/// removed is removed. The hooks run and the boot files are written, as after
/// a transaction that was not interrupted.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be read or moved, it is
/// about the project in another directory, that package cannot be put back or
/// removed, or the packages the transaction changed cannot be recorded.
pub fn commit(id: &str) -> Result<()> {
    let tx = transaction::read_transaction(id)?;
    if !transaction::interrupted()?.iter().any(|t| t.id == tx.id) {
        println!("Transaction {id} is already finished.");
        return Ok(());
    }
    refuse_in_snapshot(&tx)?;
    match transaction::other_project(&tx) {
        // Its packages and its record are not found from here, and what is
        // here is not to be taken for them.
        Some(directory) if directory.is_dir() => {
            return Err(anyhow::anyhow!(
                "Transaction {id} changed the packages of the project in {}. \
                 Run this command there.",
                directory.display()
            ));
        }
        // Of a project that was deleted there is only the log left.
        Some(_) => transaction::commit(id)?,
        None => {
            let _interrupts = crate::interrupt::start_change();
            keep(id)?;
        }
    }
    println!("Transaction {id} kept as it is.");
    Ok(())
}
