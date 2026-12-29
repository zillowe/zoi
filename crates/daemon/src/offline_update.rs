//! `zoid offline-update`: installs the prepared offline update, at the boot
//! `/system-update` sent into `system-update.target`
//! (`zoi-offline-update.service`), then reboots or powers off.
//!
//! The update is `zoi --offline update` over the archives prepared into the
//! cache, with the registries it was prepared with (see
//! [`zoi_system::offline`]), shown on Plymouth's update screen
//! (`plymouth system-update --progress=N` and `plymouth display-message`).
//! All archives are looked for and verified first: when one is missing or
//! not the one that was prepared, nothing is installed.
//! The trigger is removed before anything else, so an update that fails or
//! crashes is not retried at every boot: the service's `FailureAction=reboot`
//! then boots the system normally, and the results tell the desktop what
//! happened.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use zoi_core::progress::{Changed, Event, Line};
use zoi_system::offline::{self, Action, OfflinePlan, OfflineResults};

/// How many lines of `zoi`'s output a failure's details keep.
const DETAIL_LINES: usize = 30;

/// The `zoi` arguments that resolve the updates and verify their archives in
/// the cache, and install nothing. As when they were prepared, this is about
/// all updates.
const CHECK_ARGS: &[&str] = &[
    "--offline",
    "--yes",
    "update",
    "--scope",
    "system",
    "--all",
    "--download-only"
];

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

/// Runs `plymouth` with `args`, if it is there; Plymouth not running (no
/// splash) is fine.
fn plymouth(args: &[&str]) {
    if cfg!(test) {
        return;
    }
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
    // A shutdown meanwhile undoes the update instead of cutting it off.
    crate::ending::catch_signals();
    let root = Path::new("/");
    let action = offline::trigger_action(root).unwrap_or(Action::Reboot);
    // Before anything else: a failure must not boot into this again.
    if let Err(e) = offline::cancel(root) {
        eprintln!(
            "Warning: could not remove the offline update trigger: {e:#}"
        );
    }

    // One that was taken with an update due would start with this each time.
    if let Err(e) = zoi_system::snapshot::refuse_in_snapshot() {
        println!("{e:#}.");
        return finish(action);
    }

    match offline::read_prepared(root) {
        Some(plan) => install(root, &plan, "zoi"),
        None => println!("No offline update is prepared; nothing to install.")
    }
    finish(action)
}

/// Installs `plan` with the program `zoi`, showing progress, and records the
/// outcome.
fn install(root: &Path, plan: &OfflinePlan, zoi: &str) {
    plymouth(&["change-mode", "--updates"]);
    plymouth(&["system-update", "--progress=0"]);
    show("Installing updates. Do not turn off your computer.");

    let failed = |code: &str, error: &anyhow::Error| OfflineResults {
        success: false,
        package_ids: Vec::new(),
        error_code: Some(code.to_string()),
        error_details: Some(format!("{error:#}"))
    };
    let checked = check(root, plan, zoi);
    if checked.is_err() && zoi_core::process::end_requested() {
        // It says nothing about the updates: they stay prepared.
        show("Stopped before installing the updates.");
        return;
    }
    let results = if let Err(e) = checked {
        show(
            "The prepared updates cannot be installed any more. The system is \
             unchanged."
        );
        let e = e.context(
            "The prepared updates cannot be installed any more. Nothing was \
             changed; download them again"
        );
        eprintln!("{e:#}");
        failed("update-not-found", &e)
    } else {
        match run_zoi(root, plan, zoi, &zoi_args(plan), true) {
            Ok(()) => {
                plymouth(&["system-update", "--progress=100"]);
                show("Updates installed.");
                OfflineResults {
                    success: true,
                    package_ids: plan.package_ids.clone(),
                    ..OfflineResults::default()
                }
            }
            Err(Failure { error, changed }) => {
                show(match changed {
                    Some(Changed::No | Changed::Undone) => {
                        "Installing the updates failed. The system is \
                         unchanged."
                    }
                    _ => "Installing the updates failed. Some may be installed."
                });
                eprintln!("{error:#}");
                failed("transaction-error", &error)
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

/// Checks that `plan` can be installed: its registries are there, and `zoi`
/// finds and verifies every archive in the cache.
///
/// # Errors
///
/// Returns an error saying what is missing.
fn check(root: &Path, plan: &OfflinePlan, zoi: &str) -> Result<()> {
    if plan.registries && !root.join(offline::REGISTRIES).is_dir() {
        anyhow::bail!("/{} is missing", offline::REGISTRIES);
    }
    let args: Vec<String> =
        CHECK_ARGS.iter().map(|arg| (*arg).to_string()).collect();
    run_zoi(root, plan, zoi, &args, false).map_err(|failure| failure.error)
}

/// A run of `zoi` that failed.
struct Failure {
    /// Why, with the end of its output.
    error: anyhow::Error,
    /// Whether packages changed, as far as it said.
    changed: Option<Changed>
}

impl From<anyhow::Error> for Failure {
    /// It did not run.
    fn from(error: anyhow::Error) -> Self {
        Self {
            error,
            changed: Some(Changed::No)
        }
    }
}

/// Runs the program `zoi` with `args` and the registries of `plan`. With
/// `progress` Plymouth's progress bar moves with what it tells
/// (`--progress-fd`).
///
/// # Errors
///
/// Returns an error with the end of `zoi`'s output when it fails.
fn run_zoi(
    root: &Path,
    plan: &OfflinePlan,
    zoi: &str,
    args: &[String],
    progress: bool
) -> Result<(), Failure> {
    let mut cmd = Command::new(zoi);
    if plan.registries {
        cmd.env("ZOI_DB_DIR", root.join(offline::REGISTRIES));
    }
    // Its messages go to standard error then, the progress to the pipe.
    cmd.args(["--progress-fd", "1"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, _program) =
        crate::ending::Program::start(&mut cmd).context("Failed to run zoi")?;
    // stderr is drained on its own thread, so neither pipe fills up.
    let stderr = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            zoi_core::process::output_lines(stderr)
                .inspect(|line| eprintln!("{line}"))
                .collect::<Vec<String>>()
        })
    });
    let mut shown = 0;
    let mut changed = None;
    if let Some(stdout) = child.stdout.take() {
        for line in zoi_core::process::output_lines(stdout) {
            let Some(line) = Line::parse(&line) else {
                continue;
            };
            if let Event::End { changed: what, .. } = line.event {
                changed = Some(what);
            }
            // The rest is done once it ended well.
            let percent = line.percent.map_or(shown, |percent| percent.min(99));
            if progress && percent > shown {
                shown = percent;
                plymouth(&["system-update", &format!("--progress={shown}")]);
            }
        }
    }
    let status = child.wait().map_err(|e| Failure {
        error: anyhow::Error::new(e).context("Failed to wait for zoi"),
        changed
    })?;
    let tail = stderr
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let start = tail.len().saturating_sub(DETAIL_LINES);
    Err(Failure {
        error: anyhow::anyhow!(
            "zoi update failed ({status}):\n{}",
            tail.get(start..).unwrap_or_default().join("\n")
        ),
        changed
    })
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

    /// Installs a prepared update of the system in `root` with a `zoi` that
    /// notes its arguments and registries, and fails while there is a file
    /// `stale` (when it only looks) or `broken`. Returns the results and what
    /// it was asked.
    fn install_with(root: &Path) -> (OfflineResults, Vec<String>) {
        use std::os::unix::fs::PermissionsExt as _;

        let zoi = root.join("zoi");
        let script = format!(
            r#"#!/bin/sh
cd "{}" || exit 1
echo "$ZOI_DB_DIR $*" >> asked
case "$*" in
  *--download-only*) [ ! -e stale ] || {{ echo "No archive" >&2; exit 1; }} ;;
  *) [ ! -e broken ] || {{ echo "Broken" >&2; exit 1; }} ;;
esac
"#,
            root.display()
        );
        std::fs::write(&zoi, script).expect("a program");
        std::fs::set_permissions(&zoi, std::fs::Permissions::from_mode(0o755))
            .expect("it can be run");
        let plan = OfflinePlan {
            package_ids: vec!["bash;5.3;amd64;core".to_string()],
            all: true,
            registries: true,
            ..OfflinePlan::default()
        };
        offline::write_prepared(root, &plan).expect("prepared");
        install(root, &plan, &zoi.to_string_lossy());
        assert!(!offline::is_prepared(root));
        let asked =
            std::fs::read_to_string(root.join("asked")).unwrap_or_default();
        (
            offline::read_results(root).expect("results"),
            asked.lines().map(ToString::to_string).collect()
        )
    }

    #[test]
    fn an_update_is_only_installed_when_its_archives_are_there() {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path();
        let registries = root.join(offline::REGISTRIES);
        let prepare = || {
            std::fs::create_dir_all(&registries).expect("registries");
            let _ = std::fs::remove_file(root.join("asked"));
        };

        prepare();
        let (results, asked) = install_with(root);
        assert!(results.success, "{results:?}");
        assert_eq!(results.package_ids, ["bash;5.3;amd64;core"]);
        // Both runs see the registries the update was prepared with.
        let with = registries.display().to_string();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked.iter().all(|run| run.starts_with(&with)), "{asked:?}");

        prepare();
        std::fs::write(root.join("stale"), "").expect("a file");
        let (results, asked) = install_with(root);
        assert!(!results.success);
        assert_eq!(results.error_code.as_deref(), Some("update-not-found"));
        assert!(
            results
                .error_details
                .is_some_and(|text| text.contains("Nothing was changed")
                    && text.contains("No archive"))
        );
        assert_eq!(asked.len(), 1, "it was only looked at: {asked:?}");
        std::fs::remove_file(root.join("stale")).expect("it was there");

        prepare();
        std::fs::write(root.join("broken"), "").expect("a file");
        let (results, _) = install_with(root);
        assert_eq!(results.error_code.as_deref(), Some("transaction-error"));
    }

    #[test]
    fn a_shutdown_during_the_check_keeps_the_update() {
        if !crate::ending::in_own_process(
            "offline_update::tests::a_shutdown_during_the_check_keeps_the_update"
        ) {
            return;
        }
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path();
        let plan = OfflinePlan::default();
        offline::write_prepared(root, &plan).expect("prepared");
        let _ = zoi_core::process::request_end();
        install(root, &plan, "false");
        assert!(offline::is_prepared(root));
        assert_eq!(offline::read_results(root), None);
    }

    /// The synced ones could offer something else.
    #[test]
    fn an_update_without_its_registries_is_not_installed() {
        let dir = tempfile::tempdir().expect("a directory");
        let (results, asked) = install_with(dir.path());
        assert!(!results.success);
        assert!(asked.is_empty(), "{asked:?}");
    }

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
}
