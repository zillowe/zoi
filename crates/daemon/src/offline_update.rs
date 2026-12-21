//! `zoid offline-update`: installs the prepared offline update, at the boot
//! `/system-update` sent into `system-update.target`
//! (`zoi-offline-update.service`), then reboots or powers off.
//!
//! The update is `zoi --offline update` over the archives prepared into the
//! cache (see [`zoi_system::offline`]), shown on Plymouth's update screen
//! (`plymouth system-update --progress=N` and `plymouth display-message`).
//! The trigger is removed before anything else, so an update that fails or
//! crashes is not retried at every boot: the service's `FailureAction=reboot`
//! then boots the system normally, and the results tell the desktop what
//! happened.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use zoi_system::offline::{self, Action, OfflinePlan, OfflineResults};

/// How many lines of `zoi`'s output a failure's details keep.
const DETAIL_LINES: usize = 30;

/// The `zoi` arguments installing `plan`: offline (only cached archives),
/// without questions, in the system scope.
#[must_use]
pub(crate) fn zoi_args(plan: &OfflinePlan) -> Vec<String> {
    let mut args: Vec<String> =
        ["--offline", "--yes", "update", "--scope", "system"]
            .iter()
            .map(|a| (*a).to_string())
            .collect();
    if plan.all || plan.sources.is_empty() {
        args.push("--all".to_string());
    } else {
        args.push("--".to_string());
        args.extend(plan.sources.iter().cloned());
    }
    args
}

/// The progress to show after `done` of `total` packages: from 5% (started)
/// to 95% (installed; the steps after it take the rest).
#[must_use]
pub(crate) fn progress(done: usize, total: usize) -> u32 {
    let total = total.max(1);
    let done = done.min(total);
    // Both are small counts; the result is at most 95.
    u32::try_from(5 + done * 90 / total).unwrap_or(95)
}

/// Whether a line of `zoi update`'s output starts the upgrade of a package
/// (`:: Upgrading <source> to <version>...`).
#[must_use]
pub(crate) fn starts_package(line: &str) -> bool {
    line.trim_start().starts_with(":: Upgrading ")
}

/// Runs `plymouth` with `args`, if it is there; Plymouth not running (no
/// splash) is fine.
fn plymouth(args: &[&str]) {
    let _ = Command::new("plymouth")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Shows `message` on the splash screen (and in the journal).
fn show(message: &str) {
    println!("{message}");
    plymouth(&["display-message", &format!("--text={message}")]);
}

/// Installs the prepared offline update of the running system, records the
/// outcome and reboots or powers off as it was triggered.
///
/// # Errors
///
/// Returns an error only when the machine could not be rebooted or powered
/// off; a failed update is recorded in the results (for the desktop to
/// show), not returned.
pub(crate) fn run() -> Result<()> {
    let root = Path::new("/");
    let action = offline::trigger_action(root).unwrap_or(Action::Reboot);
    // Before anything else: a failure must not boot into this again.
    if let Err(e) = offline::cancel(root) {
        eprintln!(
            "Warning: could not remove the offline update trigger: {e:#}"
        );
    }

    match offline::read_prepared(root) {
        Some(plan) => install(root, &plan),
        None => println!("No offline update is prepared; nothing to install.")
    }
    finish(action)
}

/// Installs `plan`, showing progress, and records the outcome.
fn install(root: &Path, plan: &OfflinePlan) {
    plymouth(&["change-mode", "--updates"]);
    plymouth(&["system-update", "--progress=0"]);
    show("Installing updates. Do not turn off your computer.");

    let outcome = run_zoi(plan);
    let results = match outcome {
        Ok(()) => {
            plymouth(&["system-update", "--progress=100"]);
            show("Updates installed.");
            OfflineResults {
                success: true,
                package_ids: plan.package_ids.clone(),
                ..OfflineResults::default()
            }
        }
        Err(e) => {
            show("Installing the updates failed. The system is unchanged.");
            eprintln!("{e:#}");
            OfflineResults {
                success: false,
                package_ids: Vec::new(),
                error_code: Some("transaction-error".to_string()),
                error_details: Some(format!("{e:#}"))
            }
        }
    };
    if let Err(e) = offline::write_results(root, &results) {
        eprintln!("Warning: could not record the update's results: {e:#}");
    }
    if let Err(e) = offline::clear_prepared(root) {
        eprintln!("Warning: could not drop the prepared update: {e:#}");
    }
}

/// Runs `zoi` installing `plan`, moving Plymouth's progress bar as packages
/// start.
///
/// # Errors
///
/// Returns an error with the end of `zoi`'s output when it fails.
fn run_zoi(plan: &OfflinePlan) -> Result<()> {
    let mut child = Command::new("zoi")
        .args(zoi_args(plan))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run zoi")?;
    // stderr is drained on its own thread, so neither pipe fills up.
    let stderr = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
                .inspect(|line| eprintln!("{line}"))
                .collect::<Vec<String>>()
        })
    });
    let total = plan.package_ids.len();
    let mut done = 0usize;
    let mut tail: Vec<String> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            println!("{line}");
            if starts_package(&line) {
                done += 1;
                plymouth(&[
                    "system-update",
                    &format!("--progress={}", progress(done, total))
                ]);
            }
            tail.push(line);
        }
    }
    let status = child.wait().context("Failed to wait for zoi")?;
    let errors = stderr
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    tail.extend(errors);
    let start = tail.len().saturating_sub(DETAIL_LINES);
    Err(anyhow::anyhow!(
        "zoi update failed ({status}):\n{}",
        tail.get(start..).unwrap_or_default().join("\n")
    ))
}

/// Reboots or powers off, as the update was triggered.
///
/// # Errors
///
/// Returns an error if `systemctl` cannot be run or fails.
fn finish(action: Action) -> Result<()> {
    let (mode, verb, message) = match action {
        Action::Reboot => ("--reboot", "reboot", "Restarting..."),
        Action::PowerOff => ("--shutdown", "poweroff", "Powering off...")
    };
    plymouth(&["change-mode", mode]);
    show(message);
    let status = Command::new("systemctl")
        .arg(verb)
        .status()
        .with_context(|| format!("Failed to run systemctl {verb}"))?;
    if !status.success() {
        anyhow::bail!("systemctl {verb} failed ({status})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_or_the_prepared_packages_are_updated_offline() {
        let all = OfflinePlan {
            all: true,
            ..OfflinePlan::default()
        };
        assert_eq!(
            zoi_args(&all),
            ["--offline", "--yes", "update", "--scope", "system", "--all"]
        );
        let some = OfflinePlan {
            sources: vec![
                "@core/bash".to_string(),
                "@core/zoi:main".to_string(),
            ],
            ..OfflinePlan::default()
        };
        assert_eq!(
            zoi_args(&some),
            [
                "--offline",
                "--yes",
                "update",
                "--scope",
                "system",
                "--",
                "@core/bash",
                "@core/zoi:main"
            ]
        );
    }

    #[test]
    fn progress_moves_from_start_to_almost_done() {
        assert_eq!(progress(0, 4), 5);
        assert_eq!(progress(2, 4), 50);
        assert_eq!(progress(4, 4), 95);
        // More packages than prepared (dependencies) stays below 100.
        assert_eq!(progress(9, 4), 95);
        assert_eq!(progress(1, 0), 95);
    }

    #[test]
    fn package_starts_are_recognised() {
        assert!(starts_package(":: Upgrading #zoidberg@core/bash to 5.3..."));
        assert!(starts_package("\n:: Upgrading x to 1"));
        assert!(!starts_package(":: Upgrading these packages?"[..3].trim()));
        assert!(!starts_package("Checking for upgrades..."));
    }
}
