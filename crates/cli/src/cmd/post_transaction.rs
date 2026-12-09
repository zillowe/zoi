//! What runs after packages are installed, upgraded or removed: global
//! `PostTransaction` hooks, the alternatives registry and, in system scope,
//! the kernel pipeline (module index, initramfs, boot entries).
//!
//! The packages are in place by then, so a failure here does not roll them
//! back, but it must not go unnoticed either: a kernel installed without an
//! initramfs leaves a machine that may not boot. The problems are returned
//! for the command to fail with once it has finished its own bookkeeping.

use std::io::Write as _;

use colored::Colorize;
use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;
use zoi_transaction as transaction;

/// What a transaction changed, handed to `zoi helper post-transaction`.
#[derive(Debug, Serialize, Deserialize)]
struct PostTransactionInput {
    /// The files the transaction installed, changed or removed.
    files: Vec<String>,
    /// The names of the packages it changed.
    packages: Vec<String>,
    /// `install`, `upgrade` or `remove`.
    operation: String
}

/// Runs the post-transaction steps for `transaction_id` (`operation` is
/// `install`, `upgrade` or `remove`, as hooks see it) and returns what
/// failed, each problem already printed. Empty when everything worked.
///
/// A system-scope transaction run without root (Zoi escalated each package
/// through `sudo`/`doas`) runs them as root too, through
/// `zoi helper post-transaction`: global hooks, `/etc/alternatives`,
/// `/usr/bin` and the kernel pipeline all need it.
pub fn run(transaction_id: &str, operation: &str, scope: Scope) -> Vec<String> {
    let mut problems = Vec::new();
    let modified_files = match transaction::get_modified_files(transaction_id) {
        Ok(files) => files,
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
    let modified_packages =
        transaction::get_modified_packages(transaction_id).unwrap_or_default();

    if zoi_core::utils::system_scope_needs_escalation(scope) {
        if modified_files.is_empty() && modified_packages.is_empty() {
            return problems;
        }
        let input = PostTransactionInput {
            files: modified_files,
            packages: modified_packages,
            operation: operation.to_string()
        };
        if let Err(e) = run_escalated(&input) {
            add(
                &mut problems,
                format!("the steps after the transaction, run as root: {e}")
            );
        }
        return problems;
    }
    run_steps(&modified_files, &modified_packages, operation, scope)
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
    let problems = run_steps(
        &input.files,
        &input.packages,
        &input.operation,
        Scope::System
    );
    if problems.is_empty() {
        Ok(())
    } else {
        Err(failure("The transaction completed", &problems))
    }
}

/// The post-transaction steps themselves (see [`run`]).
fn run_steps(
    modified_files: &[String],
    modified_packages: &[String],
    operation: &str,
    scope: Scope
) -> Vec<String> {
    let mut problems = Vec::new();
    if let Err(e) = crate::pkg::hooks::global::run_global_hooks(
        crate::pkg::hooks::global::HookWhen::PostTransaction,
        modified_files,
        modified_packages,
        operation,
        scope
    ) {
        add(
            &mut problems,
            format!("a post-transaction hook failed: {e}")
        );
    }

    // Reconciled rather than registered per package, so it converges on the
    // right state whichever path changed the package.
    match zoi_core::alternatives::reconcile(modified_packages) {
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
        match zoi_system::kernel::sync_after_transaction(modified_files) {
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
