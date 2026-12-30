//! Tamper-evident audit logging for Zoi.
//!
//! This crate provides a hash-chained audit log that records all
//! state-changing operations in Zoi, such as installs and uninstalls.
//! The use of SHA-512 hashes ensures the integrity and chronological
//! order of the log entries.

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zoi_core::invocation::Invocation;
use zoi_core::{config, types, utils};

/// Manages Zoi's tamper-evident audit log.
///
/// The audit log records all state-changing operations (Install, Uninstall,
/// Upgrade). It uses a "Hash Chain" mechanism where each new entry contains a
/// SHA-512 hash of its contents PLUS the hash of the previous entry. This makes
/// it mathematically impossible to modify or delete a historical entry without
/// breaking the chain.
/// The type of action recorded in the audit log.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum AuditAction {
    /// A package was installed.
    Install,
    /// A package was uninstalled.
    Uninstall,
    /// A package was upgraded.
    Upgrade
}

/// A single entry in the audit log.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AuditEntry {
    /// When the action occurred.
    pub timestamp: Timestamp,
    /// The user who performed the action.
    pub user: String,
    /// The action performed.
    pub action: AuditAction,
    /// Name of the package.
    pub package_name: String,
    /// Version of the package.
    pub version: String,
    /// Repository handle.
    pub repo: String,
    /// Type of the package.
    pub package_type: types::PackageType,
    /// Installation scope.
    pub scope: types::Scope,
    /// Registry handle.
    pub registry: String,
    /// The command that did it, without what may be secret. A Zoi before
    /// 1.44 did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The ID of the transaction it was done in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction: Option<String>
}

/// A single line in the audit log, including cryptographic hashes.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AuditLogLine {
    /// The core audit entry data.
    #[serde(flatten)]
    pub entry: AuditEntry,
    /// Hash of the previous entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_hash: Option<String>,
    /// SHA-512 hash of the current entry (including `prev_hash`).
    pub hash: String
}

/// Result of an audit log verification.
#[derive(Debug, Clone)]
pub struct AuditVerification {
    /// Whether the audit chain is valid.
    pub valid: bool,
    /// Total number of entries checked.
    pub total_entries: usize,
    /// Descriptive message about the verification result.
    pub message: String
}

/// How large the log gets before a new one is begun. An entry is well below a
/// kilobyte, so that this and [`get_older_log_path`] hold many thousands.
const MAX_SIZE: u64 = 5 * 1024 * 1024;

/// Returns the path to the audit log file.
///
/// # Errors
///
/// Returns an error if no suitable user state directory can be found.
pub fn get_audit_log_path() -> Result<PathBuf> {
    Ok(utils::get_user_state_dir()?
        .join("audit")
        .join("audit.json"))
}

/// The log from before the current one was begun. The one before it is gone.
///
/// # Errors
///
/// Returns an error if no suitable user state directory can be found.
pub fn get_older_log_path() -> Result<PathBuf> {
    Ok(get_audit_log_path()?.with_file_name("audit.1.json"))
}

/// Calculates the SHA-512 hash for an audit entry and the previous hash.
fn calculate_entry_hash(
    entry: &AuditEntry,
    prev_hash: Option<&str>
) -> Result<String> {
    #[derive(Serialize)]
    struct HashPayload<'a> {
        entry: &'a AuditEntry,
        prev_hash: Option<&'a str>
    }

    let payload = serde_json::to_string(&HashPayload { entry, prev_hash })?;
    Ok(zoi_core::hash::calculate_string_hash(
        &payload,
        zoi_core::hash::DEFAULT_ALGORITHM
    ))
}

/// What the audit log holds.
#[derive(Default)]
struct AuditLog {
    /// The entries, oldest first.
    entries: Vec<AuditLogLine>,
    /// The numbers (from 1) of the lines that are not entries: cut short by
    /// a crash, or changed by hand.
    damaged: Vec<usize>,
    /// Whether it was so long that there is an older part, before which
    /// entries can be gone.
    is_continued: bool
}

/// Reads the file at `path`, nothing if there is none.
///
/// # Errors
///
/// Returns an error if the file exists and cannot be read.
fn read(path: &Path) -> Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        content => Ok(content?)
    }
}

/// Reads the audit log from disk, the older part first.
///
/// # Errors
///
/// Returns an error if a file exists and cannot be read.
fn read_audit_log() -> Result<AuditLog> {
    let mut content = read(&get_older_log_path()?)?;
    let mut log = AuditLog {
        is_continued: !content.is_empty(),
        ..AuditLog::default()
    };
    if content.last().is_some_and(|byte| *byte != b'\n') {
        content.push(b'\n');
    }
    content.extend(read(&get_audit_log_path()?)?);
    for (index, line) in content.split(|byte| *byte == b'\n').enumerate() {
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice(line) {
            Ok(entry) => log.entries.push(entry),
            Err(_) => log.damaged.push(index + 1)
        }
    }
    Ok(log)
}

/// How much of the end of the log is read to find the last entry. An entry
/// is well below a kilobyte.
const TAIL: u64 = 64 * 1024;

/// The hash of the last entry in the log `file`, which the next one
/// continues from, and whether the log ends in the middle of a line.
/// Damaged lines are passed over.
///
/// # Errors
///
/// Returns an error if the file cannot be read.
fn last_hash(file: &mut fs::File) -> Result<(Option<String>, bool)> {
    let length = file.metadata()?.len();
    let mut start = length.saturating_sub(TAIL);
    loop {
        let mut content = Vec::new();
        file.seek(SeekFrom::Start(start))?;
        file.read_to_end(&mut content)?;
        let torn = content.last().is_some_and(|byte| *byte != b'\n');
        let last = content
            .rsplit(|byte| *byte == b'\n')
            .find_map(|line| serde_json::from_slice::<AuditLogLine>(line).ok());
        if last.is_some() || start == 0 {
            return Ok((last.map(|line| line.hash), torn));
        }
        start = 0;
    }
}

/// Opens the file at `path` to add to it. Only its owner may read a new one:
/// it has the commands that were run.
///
/// # Errors
///
/// Returns an error if it cannot be opened or made.
fn open(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(path)?)
}

/// Adds a new event, of `transaction`, to the audit log. Nothing already in the
/// log is changed, not even a damaged line. A log that got long becomes the
/// older one, and a new one continues it.
///
/// What is done to another root (`--root`, or an image that is made) is not
/// recorded: that system's history begins when it runs.
///
/// # Errors
///
/// Returns an error if the configuration or audit log cannot be read,
/// or if writing the event fails.
pub fn log_event(
    action: AuditAction,
    manifest: &types::InstallManifest,
    transaction: Option<&str>
) -> Result<()> {
    let config = config::read_config()?;
    if !config.audit_log_enabled || zoi_core::sysroot::get_sysroot().is_some() {
        return Ok(());
    }

    let path = get_audit_log_path()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = open(&path)?;
    let (prev_hash, mut torn) = last_hash(&mut file)?;
    // One that cannot be moved only gets longer.
    if file.metadata()?.len() >= MAX_SIZE
        && fs::rename(&path, get_older_log_path()?).is_ok()
    {
        file = open(&path)?;
        torn = false;
    }

    let Invocation { command, user } = zoi_core::invocation::current();
    let entry = AuditEntry {
        timestamp: Timestamp::now(),
        user,
        action,
        package_name: manifest.name.clone(),
        version: manifest.version.clone(),
        repo: manifest.repo.clone(),
        package_type: manifest.package_type,
        scope: manifest.scope,
        registry: manifest.registry_handle.clone(),
        command: Some(command),
        transaction: transaction.map(ToString::to_string)
    };

    let hash = calculate_entry_hash(&entry, prev_hash.as_deref())?;
    let mut line = serde_json::to_vec(&AuditLogLine {
        entry,
        prev_hash,
        hash
    })?;
    line.push(b'\n');
    if torn {
        line.insert(0, b'\n');
    }
    file.write_all(&line)?;
    Ok(())
}

/// Returns the full audit history.
///
/// # Errors
///
/// Returns an error if the audit log cannot be read from disk.
pub fn get_history() -> Result<Vec<AuditEntry>> {
    let log = read_audit_log()?;
    Ok(log.entries.into_iter().map(|l| l.entry).collect())
}

/// Exports the audit history to a file.
///
/// # Errors
///
/// Returns an error if the history is empty, the export path is invalid,
/// or if writing to the export path fails.
pub fn export_history(export_path: &Path, ndjson: bool) -> Result<usize> {
    let log = read_audit_log()?;
    if log.entries.is_empty() {
        return Err(anyhow!("There is no history to export."));
    }

    if let Some(parent) = export_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    if ndjson {
        let mut content = String::new();
        for entry in &log.entries {
            content.push_str(&serde_json::to_string(entry)?);
            content.push('\n');
        }
        fs::write(export_path, content)?;
    } else {
        let json = serde_json::to_string_pretty(&log.entries)?;
        fs::write(export_path, json)?;
    }

    Ok(log.entries.len())
}

/// Verifies the integrity of the audit log hash chain.
///
/// # Errors
///
/// Returns an error if the audit log cannot be read from disk.
pub fn verify_chain() -> Result<AuditVerification> {
    let log = read_audit_log()?;
    if let Some(line) = log.damaged.first() {
        return Ok(AuditVerification {
            valid: false,
            total_entries: log.entries.len(),
            message: format!(
                "Line {line} of the audit log is damaged ({} damaged in all).",
                log.damaged.len()
            )
        });
    }
    let total_entries = log.entries.len();
    let invalid = |message: String| {
        Ok(AuditVerification {
            valid: false,
            total_entries,
            message
        })
    };
    // What came before the older part is gone, and not proof of anything.
    let mut previous_hash = log
        .entries
        .first()
        .filter(|_| log.is_continued)
        .and_then(|line| line.prev_hash.as_deref());
    for (index, line) in log.entries.iter().enumerate() {
        if line.prev_hash.as_deref() != previous_hash {
            return invalid(format!(
                "Audit hash chain is broken at entry {} (prev_hash mismatch).",
                index + 1
            ));
        }
        if calculate_entry_hash(&line.entry, previous_hash)? != line.hash {
            return invalid(format!(
                "Audit hash mismatch at entry {} (entry appears modified).",
                index + 1
            ));
        }
        previous_hash = Some(&line.hash);
    }

    Ok(AuditVerification {
        valid: true,
        total_entries,
        message: if total_entries == 0 {
            "No audit history found.".to_string()
        } else {
            "Audit hash chain is valid.".to_string()
        }
    })
}
