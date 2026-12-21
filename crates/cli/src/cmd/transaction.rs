//! Logic for the `transaction` command.

use anyhow::Result;
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{ContentArrangement, Table};

use crate::pkg::{local, transaction, types};

/// Returns the source of the installed manifest.
fn manifest_source(manifest: &types::InstallManifest) -> String {
    local::installed_manifest_source(manifest)
}

/// List all transaction logs.
///
/// # Errors
///
/// Returns an error if the transaction list cannot be retrieved.
pub fn list() -> Result<()> {
    let transactions = transaction::list_transactions()?;
    if transactions.is_empty() {
        println!("No transaction logs found.");
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec!["ID", "Started", "Operations", "State"]);

    for entry in transactions {
        // A transaction whose boot files could not be regenerated is not a
        // successful one, even though its packages are in place.
        let state = if entry.failed_steps.is_empty() {
            "ok"
        } else {
            "boot failed"
        };
        table.add_row(vec![
            entry.id,
            entry.start_time,
            entry.operation_count.to_string(),
            state.to_string(),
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
    println!("Started: {}", transaction.start_time);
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
/// given.
///
/// # Errors
///
/// Returns an error if the transaction cannot be read or the revert fails.
pub fn undo(id: Option<&str>, yes: bool, global_yes: bool) -> Result<()> {
    use crate::utils;

    let skip_confirm = yes || global_yes;
    if !utils::ask_for_confirmation(
        "This will revert all operations recorded in the transaction. Are you \
         sure?",
        skip_confirm
    ) {
        println!("Operation aborted.");
        return Ok(());
    }

    let transaction_id = match id {
        Some(id) => id.to_string(),
        None => transaction::get_last_transaction_id()?
            .ok_or_else(|| anyhow::anyhow!("No transactions found to undo."))?
    };

    println!("Undoing transaction {transaction_id}...");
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

/// Warns about transactions an earlier Zoi run started and neither
/// committed nor rolled back (it was killed, or the machine lost power),
/// with what was done and what was half done. Called while holding Zoi's
/// lock, so none of them belongs to a running process.
pub fn warn_interrupted() {
    let Ok(interrupted) = transaction::interrupted() else {
        return;
    };
    for tx in interrupted {
        eprintln!(
            "{} An earlier Zoi transaction did not finish ({}, started {}): \
             {} package operation(s) completed.",
            "Warning:".yellow().bold(),
            tx.id,
            tx.start_time,
            tx.operations.len()
        );
        for pending in &tx.pending {
            let doing = match pending.action.as_str() {
                "remove" => "removing",
                "upgrade" => "upgrading to",
                _ => "installing"
            };
            eprintln!("  It was interrupted while {doing} {}.", pending.label);
        }
        eprintln!(
            "  Undo it with `zoi transaction undo {}`, or keep its changes \
             with `zoi transaction commit {}`.",
            tx.id, tx.id
        );
    }
}

/// Marks an interrupted transaction as finished, keeping its changes, so it
/// is no longer reported.
///
/// # Errors
///
/// Returns an error if the transaction log cannot be read or moved.
pub fn commit(id: &str) -> Result<()> {
    let tx = transaction::read_transaction(id)?;
    if !transaction::interrupted()?.iter().any(|t| t.id == tx.id) {
        println!("Transaction {id} is already finished.");
        return Ok(());
    }
    for pending in &tx.pending {
        eprintln!(
            "{} {} was left half done; reinstall it (`zoi install --force`) \
             or remove it.",
            "Note:".yellow(),
            pending.label
        );
    }
    transaction::commit(id)?;
    println!("Transaction {id} kept as it is.");
    Ok(())
}
