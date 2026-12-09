//! What runs after packages are installed, upgraded or removed: global
//! `PostTransaction` hooks, the alternatives registry and, in system scope,
//! the kernel pipeline (module index, initramfs, boot entries).
//!
//! The packages are in place by then, so a failure here does not roll them
//! back, but it must not go unnoticed either: a kernel installed without an
//! initramfs leaves a machine that may not boot. The problems are returned
//! for the command to fail with once it has finished its own bookkeeping.

use colored::Colorize;
use zoi_core::types::Scope;
use zoi_transaction as transaction;

/// Runs the post-transaction steps for `transaction_id` (`operation` is
/// `install`, `upgrade` or `remove`, as hooks see it) and returns what
/// failed, each problem already printed. Empty when everything worked.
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

    if let Err(e) = crate::pkg::hooks::global::run_global_hooks(
        crate::pkg::hooks::global::HookWhen::PostTransaction,
        &modified_files,
        &modified_packages,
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
