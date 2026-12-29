//! Snapshots of `/` taken before a command changes the system (see
//! [`zoi_system::snapshot`]): `zoi system apply` and rollbacks in `zoid`,
//! and system-scope installs, updates and removals, as the `snapshots`
//! setting asks.
//!
//! One command takes one snapshot, however many transactions it is made of:
//! while a [`PreSnapshot`] is held, taking another does nothing (the outer
//! one covers it). When the command ends, the snapshot records the
//! transactions it was taken before.
//!
//! Snapshots need root. A system-scope command run without it (Zoi
//! escalates each package through `sudo`/`doas`) takes and records the
//! snapshot through `zoi helper snapshot-pre` and
//! `zoi helper snapshot-record`.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_system::snapshot::{self, SystemRunner, Trigger};

/// The longest description recorded (it becomes a boot menu title).
const MAX_DESCRIPTION: usize = 60;

/// The name of `trigger` on the helper's command line.
#[must_use]
pub fn trigger_name(trigger: Trigger) -> &'static str {
    match trigger {
        Trigger::Apply => "apply",
        Trigger::Rollback => "rollback",
        Trigger::Install => "install",
        Trigger::Update => "update",
        Trigger::Uninstall => "uninstall"
    }
}

/// The trigger named `name` (see [`trigger_name`]).
///
/// # Errors
///
/// Returns an error for an unknown name.
pub fn parse_trigger(name: &str) -> Result<Trigger> {
    Ok(match name {
        "apply" => Trigger::Apply,
        "rollback" => Trigger::Rollback,
        "install" => Trigger::Install,
        "update" => Trigger::Update,
        "uninstall" => Trigger::Uninstall,
        other => return Err(anyhow!("unknown snapshot trigger '{other}'"))
    })
}

/// `description` cut to [`MAX_DESCRIPTION`] characters.
fn shorten(description: &str) -> String {
    if description.chars().count() <= MAX_DESCRIPTION {
        return description.to_string();
    }
    let mut short: String =
        description.chars().take(MAX_DESCRIPTION - 3).collect();
    short.push_str("...");
    short
}

/// The snapshot of the command in progress.
struct State {
    /// Whether the snapshot was attempted (a session defers it to the
    /// first change).
    taken: bool,
    /// The snapshot taken, if one was.
    number: Option<u32>,
    /// The transactions recorded before the snapshot.
    before: BTreeSet<String>,
    /// The generation to record, set by [`PreSnapshot::finish`].
    generation: Option<u32>
}

/// The command in progress's snapshot, while a [`PreSnapshot`] owns it.
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Locks [`STATE`].
fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The snapshot taken before a command's change (or none), held while the
/// command runs. Dropping it records the transactions the command made.
#[must_use = "the snapshot records the command's transactions when dropped"]
pub struct PreSnapshot {
    /// Whether this guard owns the command's snapshot (an inner one is
    /// inert).
    owner: bool
}

/// Takes the snapshot before `trigger` (as root, or through the helper);
/// a failure is printed.
fn take_now(trigger: Trigger, description: &str) -> Option<u32> {
    let description = shorten(description);
    if zoi_core::utils::is_effective_root() {
        return snapshot::pre_snapshot(&SystemRunner, trigger, &description)
            .map(|info| info.number);
    }
    snapshot::manager_for(&SystemRunner, trigger)?;
    match pre_snapshot_escalated(trigger, &description) {
        Ok(number) => number,
        Err(e) => {
            eprintln!(
                "{} could not snapshot / before {description}: {e:#}",
                "Warning:".yellow()
            );
            None
        }
    }
}

impl PreSnapshot {
    /// Snapshots `/` before `trigger` (`description` says what is about to
    /// happen), when the `snapshots` setting asks for it and the system
    /// supports it. Inside a command that already took one (or holds a
    /// [`Self::session`] that did), nothing more is taken. A failure is
    /// printed and the command goes on.
    ///
    /// # Errors
    ///
    /// Returns an error if the system runs from a snapshot: nothing is
    /// changed there.
    pub fn take(trigger: Trigger, description: &str) -> Result<Self> {
        snapshot::refuse_in_snapshot()?;
        let mut current = state();
        if let Some(open) = current.as_mut() {
            if !open.taken {
                // An open session: its first change is snapshotted.
                open.taken = true;
                open.before = crate::cmd::system::transaction_ids();
                open.number = take_now(trigger, description);
            }
            return Ok(Self { owner: false });
        }
        *current = Some(State {
            taken: true,
            before: crate::cmd::system::transaction_ids(),
            number: take_now(trigger, description),
            generation: None
        });
        Ok(Self { owner: true })
    }

    /// Opens a session for a command made of several changes (`zoi update
    /// a b`): the first [`Self::take`] inside it takes the snapshot, the
    /// later ones nothing, and the session records every transaction
    /// when dropped. A session inside a command that holds a snapshot is
    /// inert.
    pub fn session() -> Self {
        let mut current = state();
        if current.is_some() {
            return Self { owner: false };
        }
        *current = Some(State {
            taken: false,
            number: None,
            before: BTreeSet::new(),
            generation: None
        });
        Self { owner: true }
    }

    /// The snapshot taken for the command, if any.
    #[must_use]
    pub fn number(&self) -> Option<u32> {
        state().as_ref().and_then(|s| s.number)
    }

    /// Ends the command, recording `generation` (the generation it
    /// recorded, if any) and its transactions on the snapshot.
    pub fn finish(self, generation: Option<u32>) {
        if self.owner
            && let Some(open) = state().as_mut()
        {
            open.generation = generation;
        }
    }
}

impl Drop for PreSnapshot {
    fn drop(&mut self) {
        if !self.owner {
            return;
        }
        let Some(State {
            number: Some(number),
            before,
            generation,
            ..
        }) = state().take()
        else {
            return;
        };
        let transactions = crate::cmd::system::new_transactions(&before);
        if transactions.is_empty() && generation.is_none() {
            return;
        }
        let important = are_important(&transactions);
        let recorded = if zoi_core::utils::is_effective_root() {
            snapshot::record_change(
                &SystemRunner,
                number,
                generation,
                &transactions,
                important
            )
        } else {
            record_escalated(number, &transactions, important)
        };
        if let Err(e) = recorded {
            eprintln!(
                "{} could not record the transactions on snapshot {number}: \
                 {e:#}",
                "Warning:".yellow()
            );
        }
    }
}

/// What a notice says of the snapshot `number` that the system runs from, a
/// sentence each. Only root may be able to read its record `info`.
fn notice_lines(
    number: u32,
    info: Option<&snapshot::SnapshotInfo>
) -> [String; 3] {
    let about = info.map_or_else(String::new, |info| {
        format!(
            " ({}, {})",
            info.created_at.strftime("%Y-%m-%d %H:%M UTC"),
            info.description.replace(char::is_control, " ")
        )
    });
    [
        format!("This is snapshot {number}{about}."),
        "Changes to the system are lost at the next start. Files in /home are \
         kept."
            .to_string(),
        "To keep this system, run 'sudo zoi system snapshot rollback' and \
         restart. To go back to the normal one, restart."
            .to_string()
    ]
}

/// `zoi system snapshot notice`: tells that the system runs from a snapshot,
/// in `file` (which `pam_motd` shows at login) or in a notification on the
/// `desktop`. Does nothing when it does not.
///
/// # Errors
///
/// Returns an error if the file cannot be written, or no desktop shows the
/// notification.
pub fn notice(file: Option<&std::path::Path>, desktop: bool) -> Result<()> {
    let Some(number) = snapshot::running_from() else {
        return Ok(());
    };
    let info = snapshot::SnapshotManager::detect(&SystemRunner)
        .ok()
        .and_then(|manager| manager.read(number).ok());
    let lines = notice_lines(number, info.as_ref());
    if let Some(file) = file {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, format!("\n  {}\n\n", lines.join("\n  ")))?;
    }
    if desktop {
        notify(&lines)?;
    }
    Ok(())
}

/// Shows `lines` in a notification of the desktop, the first as its title. It
/// stays until it is closed.
fn notify(lines: &[String; 3]) -> Result<()> {
    let [title, lost, keep] = lines;
    // The body can hold markup.
    let body = format!("{lost}\n{keep}")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let output = std::process::Command::new("busctl")
        .args([
            "--user",
            "--",
            "call",
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            "susssasa{sv}i",
            "Zoi",
            "0",
            "dialog-warning",
            title,
            &body,
            "0",
            "1",
            "urgency",
            "y",
            "2",
            "0"
        ])
        .output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "the desktop shows no notifications: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Whether one of `transactions` changed what the system starts with. A log
/// that cannot be read counts for nothing.
fn are_important(transactions: &[String]) -> bool {
    transactions.iter().any(|id| {
        let packages =
            zoi_transaction::get_modified_packages(id).unwrap_or_default();
        let files = zoi_transaction::get_modified_files(id).unwrap_or_default();
        snapshot::is_important(&packages, &files)
    })
}

/// Runs `zoi helper <args>` as root and returns its standard output (its
/// errors go to the terminal).
fn run_helper(args: &[String]) -> Result<String> {
    let escalator = zoi_core::utils::get_privilege_escalator()
        .ok_or_else(|| anyhow!("neither 'sudo' nor 'doas' was found"))?;
    let output = std::process::Command::new(escalator)
        .arg(std::env::current_exe()?)
        .arg("helper")
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(anyhow!("the helper failed (see above)"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The line `zoi helper snapshot-pre` prints the snapshot number on.
const NUMBER_PREFIX: &str = "snapshot-number=";

/// [`PreSnapshot::take`] through `zoi helper snapshot-pre`.
fn pre_snapshot_escalated(
    trigger: Trigger,
    description: &str
) -> Result<Option<u32>> {
    let out = run_helper(&[
        "snapshot-pre".into(),
        "--trigger".into(),
        trigger_name(trigger).into(),
        "--description".into(),
        description.into()
    ])?;
    let mut number = None;
    for line in out.lines() {
        match line.strip_prefix(NUMBER_PREFIX) {
            Some(n) => number = n.trim().parse().ok(),
            None => println!("{line}")
        }
    }
    Ok(number)
}

/// Records `transactions` on snapshot `number` through
/// `zoi helper snapshot-record`, and whether they are `important`.
fn record_escalated(
    number: u32,
    transactions: &[String],
    important: bool
) -> Result<()> {
    let mut args = vec![
        "snapshot-record".to_string(),
        "--number".into(),
        number.to_string(),
    ];
    if important {
        args.push("--important".into());
    }
    for id in transactions {
        args.push("--transaction".into());
        args.push(id.clone());
    }
    run_helper(&args).map(|_| ())
}

/// `zoi helper snapshot-pre`: takes the snapshot before `trigger` as root
/// and prints its number for the unprivileged Zoi.
///
/// # Errors
///
/// Returns an error for an unknown trigger.
pub fn helper_pre(trigger: &str, description: &str) -> Result<()> {
    let trigger = parse_trigger(trigger)?;
    if let Some(info) =
        snapshot::pre_snapshot(&SystemRunner, trigger, description)
    {
        println!("{NUMBER_PREFIX}{}", info.number);
    }
    Ok(())
}

/// `zoi helper snapshot-record`: records `transactions` on snapshot
/// `number` as root, and whether they are `important`.
///
/// # Errors
///
/// Returns an error if the record cannot be written.
pub fn helper_record(
    number: u32,
    transactions: &[String],
    important: bool
) -> Result<()> {
    snapshot::record_change(
        &SystemRunner,
        number,
        None,
        transactions,
        important
    )
}

/// The `zoi system snapshot list` table: number, date, kind, generation,
/// state (important, pinned, the one running) and description.
#[must_use]
pub fn format_snapshots(
    snapshots: &[snapshot::SnapshotInfo],
    booted: Option<u32>
) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<6} {:<24} {:<13} {:<5} {:<16} {:<17} Description",
        "#", "Created At", "Kind", "Gen", "Kernel", "State"
    );
    let _ = writeln!(out, "{:-<117}", "");
    for snapshot in snapshots {
        let mut state = Vec::new();
        if snapshot.important {
            state.push("important");
        }
        if snapshot.pinned {
            state.push("pinned");
        }
        if booted == Some(snapshot.number) {
            state.push("running");
        }
        let _ = writeln!(
            out,
            "{:<6} {:<24} {:<13} {:<5} {:<16} {:<17} {}",
            snapshot.number,
            snapshot.created_at.strftime("%Y-%m-%d %H:%M:%S UTC"),
            snapshot.kind.as_str(),
            snapshot
                .generation
                .map_or_else(|| "-".to_string(), |g| g.to_string()),
            snapshot.kernel.as_deref().unwrap_or("-"),
            if state.is_empty() {
                "-".to_string()
            } else {
                state.join(",")
            },
            snapshot.description
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_says_which_snapshot_runs_and_how_to_keep_it() {
        let info: snapshot::SnapshotInfo =
            serde_json::from_value(serde_json::json!({
                "number": 12,
                "created_at": "2026-12-29T18:59:10Z",
                "kind": "pre",
                "description": "zoi update\u{1b}[31m"
            }))
            .expect("a record");
        let [first, lost, keep] = notice_lines(12, Some(&info));
        assert_eq!(
            first,
            "This is snapshot 12 (2026-12-29 18:59 UTC, zoi update [31m)."
        );
        assert!(lost.contains("/home"), "{lost}");
        assert!(keep.contains("sudo zoi system snapshot rollback"), "{keep}");
        let [first, ..] = notice_lines(12, None);
        assert_eq!(first, "This is snapshot 12.");
    }

    #[test]
    fn the_list_says_what_is_important_and_pinned() {
        let snapshots: Vec<snapshot::SnapshotInfo> =
            serde_json::from_value(serde_json::json!([
                {
                    "number": 1,
                    "created_at": "2026-01-01T00:00:00Z",
                    "kind": "manual",
                    "description": "after installation"
                },
                {
                    "number": 2,
                    "created_at": "2026-01-02T00:00:00Z",
                    "kind": "pre",
                    "description": "zoi update",
                    "important": true,
                    "pinned": true
                }
            ]))
            .expect("records");
        let list = format_snapshots(&snapshots, None);
        assert!(list.contains("important,pinned  zoi update"), "{list}");
        assert!(!list.contains("important,pinned  after"), "{list}");
    }
}
