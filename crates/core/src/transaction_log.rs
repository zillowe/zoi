//! The log file of a package transaction.
//!
//! One JSON line per [`Event`], added at the end and synced: recording an
//! operation costs the same however many came before it. Reading the log
//! plays the events back into a [`Transaction`]. A last line cut short by a
//! crash is ignored when reading and removed by the next write; what it was
//! about to record had not been confirmed to anyone.

use std::fs;
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::invocation::Invocation;
use crate::types::{
    InstallManifest, PendingOperation, Transaction, TransactionOperation
};

/// The extension of a transaction log file (`<transaction id>.jsonl`).
pub const EXTENSION: &str = "jsonl";

/// One line of a transaction log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Event {
    /// The transaction began. Always the first line.
    Begin {
        /// The transaction's id.
        id: String,
        /// When it began.
        start_time: String,
        /// The directory it began in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
        /// The command that began it, and who ran that.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invocation: Option<Invocation>
    },
    /// The package operations in progress changed to these.
    Pending(Vec<PendingOperation>),
    /// A package operation finished.
    Operation {
        /// What was done.
        operation: TransactionOperation,
        /// The operations still in progress.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pending: Vec<PendingOperation>
    },
    /// Whether all packages are in place (see [`Transaction::in_place`]).
    InPlace(bool),
    /// Steps after the packages failed.
    FailedSteps(Vec<String>),
    /// The transaction was finished, at this time.
    End(String)
}

impl Event {
    /// Applies this event to `transaction`.
    pub fn apply(self, transaction: &mut Transaction) {
        match self {
            Self::Begin {
                id,
                start_time,
                directory,
                invocation
            } => {
                transaction.id = id;
                transaction.start_time = start_time;
                transaction.directory = directory;
                transaction.invocation = invocation;
            }
            Self::Pending(pending) => transaction.pending = pending,
            Self::Operation { operation, pending } => {
                transaction.operations.push(operation);
                transaction.pending = pending;
            }
            Self::InPlace(in_place) => transaction.in_place = in_place,
            Self::End(time) => transaction.end_time = Some(time),
            Self::FailedSteps(steps) => {
                for step in steps {
                    if !transaction.failed_steps.contains(&step) {
                        transaction.failed_steps.push(step);
                    }
                }
            }
        }
    }
}

/// `event` as a line of the log.
fn line(event: &Event) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    Ok(line)
}

/// Adds `event` to the log of `transaction` at `path` and syncs it. The
/// first event creates the file.
///
/// # Errors
///
/// Returns an error if the log cannot be written; it is left as it was.
pub fn append(
    path: &Path,
    transaction: &Transaction,
    event: &Event
) -> Result<()> {
    let begin = || {
        line(&Event::Begin {
            id: transaction.id.clone(),
            start_time: transaction.start_time.clone(),
            directory: transaction.directory.clone(),
            invocation: transaction.invocation.clone()
        })
    };
    let mut data = line(event)?;
    let opened = fs::OpenOptions::new().read(true).write(true).open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut content = begin()?;
            content.append(&mut data);
            crate::atomic::replace(path, &content, 0o644)?;
            if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
                reserve(&file, content.len() as u64);
            }
            return Ok(());
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to open {}", path.display()));
        }
    };
    let end = complete_length(&mut file)?;
    if end == 0 {
        let mut content = begin()?;
        content.append(&mut data);
        data = content;
    }
    // Not without need: it can give back the space of `reserve`.
    if file.metadata()?.len() != end {
        file.set_len(end)?;
    }
    file.seek(SeekFrom::Start(end))?;
    if let Err(e) = file.write_all(&data).and_then(|()| file.sync_data()) {
        // A full disk: do not leave half a line for the next event to follow.
        let _ = file.set_len(end);
        return Err(e)
            .with_context(|| format!("Failed to write {}", path.display()));
    }
    let end = end + data.len() as u64;
    if matches!(event, Event::End(_)) {
        let _ = file.set_len(end);
    } else {
        reserve(&file, end);
    }
    Ok(())
}

/// How much space a log has for more events.
#[cfg(target_os = "linux")]
const RESERVE: u64 = 64 * 1024;

/// Reserves space after the first `end` bytes of the log `file`. The disk can
/// fill up while hooks run, and what is recorded then is small: that the
/// packages are in place. Without that, the next run undoes them.
///
/// Not every filesystem can do this; events are then written as long as there
/// is space.
#[cfg(target_os = "linux")]
fn reserve(file: &fs::File, end: u64) {
    use std::os::unix::fs::MetadataExt as _;

    use nix::fcntl::{FallocateFlags, fallocate};

    let Ok(meta) = file.metadata() else {
        return;
    };
    if meta.blocks() * 512 >= end + RESERVE / 2 {
        return;
    }
    let (Ok(offset), Ok(length)) = (end.try_into(), RESERVE.try_into()) else {
        return;
    };
    let _ =
        fallocate(file, FallocateFlags::FALLOC_FL_KEEP_SIZE, offset, length);
}

/// Nothing is reserved here.
#[cfg(not(target_os = "linux"))]
fn reserve(_file: &fs::File, _end: u64) {}

/// The length of the complete lines in `file`: all of it, unless a crash
/// cut its last line short.
fn complete_length(file: &mut fs::File) -> Result<u64> {
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(0);
    }
    let mut last = [0_u8; 1];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(length);
    }
    let mut content = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut content)?;
    Ok(content
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline as u64 + 1))
}

/// Reads the transaction logged at `path`.
///
/// # Errors
///
/// Returns an error if the log cannot be read, or a line other than the
/// last is damaged.
pub fn read(path: &Path) -> Result<Transaction> {
    let content = fs::read(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    parse(&content)
        .with_context(|| format!("Failed to read {}", path.display()))
}

/// Plays back the events in `content`.
fn parse(content: &[u8]) -> Result<Transaction> {
    let mut transaction = Transaction {
        id: String::new(),
        start_time: String::new(),
        directory: None,
        invocation: None,
        end_time: None,
        operations: Vec::new(),
        pending: Vec::new(),
        in_place: false,
        failed_steps: Vec::new()
    };
    let mut lines = content
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .peekable();
    while let Some(line) = lines.next() {
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => event.apply(&mut transaction),
            Err(_) if lines.peek().is_none() => {}
            Err(e) => return Err(e.into())
        }
    }
    if transaction.id.is_empty() {
        return Err(anyhow!("it does not say which transaction it is of"));
    }
    Ok(transaction)
}

/// The first change of each package in `transaction`, which tells what was
/// there before, and whether something was.
fn first_changes(transaction: &Transaction) -> Vec<(&InstallManifest, bool)> {
    let is_same = |a: &InstallManifest, b: &InstallManifest| {
        a.scope == b.scope
            && a.registry_handle == b.registry_handle
            && a.repo == b.repo
            && a.name == b.name
            && a.sub_package == b.sub_package
    };
    let mut changed: Vec<(&InstallManifest, bool)> = Vec::new();
    for operation in &transaction.operations {
        let (manifest, was_there) = match operation {
            TransactionOperation::Install { manifest } => (manifest, false),
            TransactionOperation::Uninstall { manifest }
            | TransactionOperation::Upgrade {
                old_manifest: manifest,
                ..
            } => (manifest, true)
        };
        if !changed.iter().any(|(known, _)| is_same(known, manifest)) {
            changed.push((manifest, was_there));
        }
    }
    changed
}

/// The builds that undoing `transaction` brings back: those it replaced or
/// removed first of each package.
#[must_use]
pub fn brought_back(transaction: &Transaction) -> Vec<&InstallManifest> {
    first_changes(transaction)
        .into_iter()
        .filter_map(|(manifest, was_there)| was_there.then_some(manifest))
        .collect()
}

/// The packages that were not there before `transaction`: undoing it removes
/// them.
#[must_use]
pub fn new_packages(transaction: &Transaction) -> Vec<&InstallManifest> {
    first_changes(transaction)
        .into_iter()
        .filter_map(|(manifest, was_there)| (!was_there).then_some(manifest))
        .collect()
}

/// Writing, reading and repairing a log.
#[cfg(test)]
mod tests {
    use super::*;

    /// A transaction with nothing recorded yet.
    fn transaction() -> Transaction {
        Transaction {
            id: "id".to_string(),
            start_time: "now".to_string(),
            directory: None,
            invocation: None,
            end_time: None,
            operations: Vec::new(),
            pending: Vec::new(),
            in_place: false,
            failed_steps: Vec::new()
        }
    }

    /// The event that `label` is being installed.
    fn installing(label: &str) -> Event {
        Event::Pending(vec![PendingOperation {
            action: "install".to_string(),
            label: label.to_string(),
            store_dir: String::new(),
            sub_package: None,
            previous: None,
            previous_whole: false,
            removed: None
        }])
    }

    /// What the log at `path` says is being installed.
    fn pending(path: &Path) -> Vec<String> {
        read(path)
            .expect("read")
            .pending
            .into_iter()
            .map(|p| p.label)
            .collect()
    }

    #[test]
    fn events_are_added_without_rewriting_the_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.jsonl");
        append(&path, &transaction(), &installing("a")).expect("append");
        let before = fs::read(&path).expect("read");
        append(&path, &transaction(), &installing("b")).expect("append");
        let after = fs::read(&path).expect("read");
        assert!(after.starts_with(&before));
        assert_eq!(pending(&path), ["b"]);
        assert_eq!(read(&path).expect("read").id, "id");
    }

    #[test]
    fn the_log_says_who_did_it_and_when_it_ended() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.jsonl");
        let invocation = Invocation {
            command: "zoi update --all".to_string(),
            user: "anna".to_string()
        };
        let begun = Transaction {
            invocation: Some(invocation.clone()),
            ..transaction()
        };
        append(&path, &begun, &installing("a")).expect("append");
        let logged = read(&path).expect("read");
        assert_eq!(logged.invocation, Some(invocation));
        assert_eq!(logged.end_time, None);
        append(&path, &begun, &Event::End("later".to_string()))
            .expect("append");
        assert_eq!(
            read(&path).expect("read").end_time.as_deref(),
            Some("later")
        );

        // The first line of a Zoi before 1.44.
        fs::write(&path, "{\"begin\":{\"id\":\"i\",\"start_time\":\"t\"}}\n")
            .expect("write");
        assert_eq!(read(&path).expect("read").invocation, None);
    }

    /// The space for the last events is there before a full disk needs it, and
    /// is given back at the end.
    #[cfg(target_os = "linux")]
    #[test]
    fn space_is_reserved_for_the_end_of_the_log() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.jsonl");
        append(&path, &transaction(), &installing("a")).expect("append");
        let (size, blocks) = {
            let meta = fs::metadata(&path).expect("log");
            (meta.len(), meta.blocks())
        };
        assert_eq!(size, fs::read(&path).expect("read").len() as u64);
        if blocks * 512 < size + RESERVE {
            // This filesystem cannot reserve space.
            return;
        }
        append(&path, &transaction(), &Event::InPlace(true)).expect("append");
        let meta = fs::metadata(&path).expect("log");
        assert!(meta.blocks() * 512 >= meta.len() + RESERVE / 2);
        assert!(read(&path).expect("read").in_place);
        append(&path, &transaction(), &Event::End("later".to_string()))
            .expect("append");
        let meta = fs::metadata(&path).expect("log");
        assert!(meta.blocks() * 512 < meta.len() + RESERVE / 2);
    }

    #[test]
    fn a_torn_last_line_is_ignored_and_then_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.jsonl");
        append(&path, &transaction(), &installing("a")).expect("append");
        let mut content = fs::read(&path).expect("read");
        content.extend_from_slice(b"{\"pending\":[{\"act");
        fs::write(&path, &content).expect("tear");
        assert_eq!(pending(&path), ["a"]);
        append(&path, &transaction(), &installing("b")).expect("append");
        assert_eq!(pending(&path), ["b"]);
    }

    #[test]
    fn damage_before_the_last_line_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("log.jsonl");
        append(&path, &transaction(), &installing("a")).expect("append");
        let mut content = fs::read(&path).expect("read");
        content.extend_from_slice(b"garbage\n");
        fs::write(&path, &content).expect("damage");
        append(&path, &transaction(), &installing("b")).expect("append");
        assert!(read(&path).is_err());
    }

    #[test]
    fn undoing_brings_back_what_was_there_first() {
        let tool = |name: &str, version: &str| -> Box<InstallManifest> {
            let manifest = serde_json::json!({
                "name": name, "version": version, "revision": "1",
                "repo": "core", "repo_type": "official",
                "registry_handle": "reg", "package_type": "package",
                "description": "", "reason": "Direct", "scope": "user",
                "bins": null, "conflicts": null, "replaces": null,
                "provides": null, "backup": null,
                "installed_dependencies": [], "chosen_options": [],
                "chosen_optionals": [], "install_method": null,
                "service": null, "installed_files": []
            });
            serde_json::from_value(manifest).expect("a manifest")
        };
        let upgrade = |old: &str, new: &str| TransactionOperation::Upgrade {
            old_manifest: tool("a", old),
            new_manifest: tool("a", new)
        };
        let transaction = Transaction {
            operations: vec![
                upgrade("1", "2"),
                upgrade("2", "3"),
                TransactionOperation::Install {
                    manifest: tool("b", "1")
                },
                TransactionOperation::Uninstall {
                    manifest: tool("b", "1")
                },
                TransactionOperation::Uninstall {
                    manifest: tool("c", "1")
                },
            ],
            ..transaction()
        };
        let back: Vec<_> = brought_back(&transaction)
            .into_iter()
            .map(|m| (m.name.as_str(), m.version.as_str()))
            .collect();
        assert_eq!(back, [("a", "1"), ("c", "1")]);
        let new: Vec<_> = new_packages(&transaction)
            .into_iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(new, ["b"]);
    }
}
