//! Tamper-evident audit logging for Zoi.
//!
//! This crate provides a hash-chained audit log that records all
//! state-changing operations in Zoi, such as installs and uninstalls.
//! The use of SHA-256 hashes ensures the integrity and chronological
//! order of the log entries.

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zoi_core::{config, types, utils};

/// Manages Zoi's tamper-evident audit log.
///
/// The audit log records all state-changing operations (Install, Uninstall,
/// Upgrade). It uses a "Hash Chain" mechanism where each new entry contains a
/// SHA-256 hash of its contents PLUS the hash of the previous entry. This makes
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
    pub registry: String
}

/// A single line in the audit log, including cryptographic hashes.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AuditLogLine {
    /// The core audit entry data.
    #[serde(flatten)]
    pub entry: AuditEntry,
    /// SHA-256 hash of the previous entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_hash: Option<String>,
    /// SHA-512 hash of the current entry (including `prev_hash`); entries
    /// written by earlier versions carry SHA-256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>
}

/// Result of an audit log verification.
#[derive(Debug, Clone)]
pub struct AuditVerification {
    /// Whether the audit chain is valid.
    pub valid: bool,
    /// Total number of entries checked.
    pub total_entries: usize,
    /// Number of entries with valid hashes.
    pub hashed_entries: usize,
    /// Number of legacy (non-hashed) entries.
    pub legacy_entries: usize,
    /// Descriptive message about the verification result.
    pub message: String
}

/// Returns the path to the audit log file, creating the parent directory if
/// needed.
///
/// # Errors
///
/// Returns an error if no suitable user state directory can be found, or if
/// the audit directory cannot be created.
pub fn get_audit_log_path() -> Result<PathBuf> {
    let zoi_dir = utils::get_user_state_dir()?.join("audit");
    if !zoi_dir.exists() {
        fs::create_dir_all(&zoi_dir)?;
    }
    Ok(zoi_dir.join("audit.json"))
}

/// Returns the current user's name.
fn get_username() -> String {
    #[cfg(unix)]
    {
        std::env::var("USER").unwrap_or_else(|_| "unknown".to_string())
    }
    #[cfg(windows)]
    {
        std::env::var("USERNAME").unwrap_or_else(|_| "unknown".to_string())
    }
}

/// The bytes an audit entry's hash covers: the entry and the previous hash.
fn entry_hash_payload(
    entry: &AuditEntry,
    prev_hash: Option<&str>
) -> Result<String> {
    #[derive(Serialize)]
    struct HashPayload<'a> {
        entry: &'a AuditEntry,
        prev_hash: Option<&'a str>
    }

    Ok(serde_json::to_string(&HashPayload { entry, prev_hash })?)
}

/// Calculates the SHA-512 hash for an audit entry.
fn calculate_entry_hash(
    entry: &AuditEntry,
    prev_hash: Option<&str>
) -> Result<String> {
    Ok(zoi_core::hash::calculate_string_hash(
        &entry_hash_payload(entry, prev_hash)?,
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
    damaged: Vec<usize>
}

/// Whether `start`, the start of an audit log, is that of the format before
/// JSON Lines: one object with the Zoi version and all entries. A line of
/// today's log begins with its time.
fn is_old_format(start: &[u8]) -> bool {
    start
        .trim_ascii_start()
        .strip_prefix(b"{")
        .is_some_and(|rest| rest.trim_ascii_start().starts_with(b"\"version\""))
}

/// The path of the audit log, after moving a log in the old format (see
/// [`is_old_format`]) aside, which is said once.
///
/// # Errors
///
/// Returns an error if the log cannot be read or moved.
fn current_audit_log() -> Result<PathBuf> {
    let path = get_audit_log_path()?;
    let mut start = Vec::new();
    match fs::File::open(&path) {
        Ok(file) => file.take(256).read_to_end(&mut start)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path),
        Err(e) => return Err(e.into())
    };
    if is_old_format(&start)
        && let Some(old) = zoi_core::atomic::set_aside(&path)?
    {
        eprintln!(
            ":: The audit log of an earlier version of Zoi is now {}; a new \
             one was started.",
            old.display()
        );
    }
    Ok(path)
}

/// Reads the audit log from disk.
///
/// # Errors
///
/// Returns an error if the file exists and cannot be read.
fn read_audit_log() -> Result<AuditLog> {
    let content = match fs::read(current_audit_log()?) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into())
    };
    let mut log = AuditLog::default();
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
            return Ok((last.and_then(|line| line.hash), torn));
        }
        start = 0;
    }
}

/// Adds a new event to the audit log. Nothing already in the log is
/// changed, not even a damaged line.
///
/// # Errors
///
/// Returns an error if the configuration or audit log cannot be read,
/// or if writing the event fails.
pub fn log_event(
    action: AuditAction,
    manifest: &types::InstallManifest
) -> Result<()> {
    let config = config::read_config()?;
    if !config.audit_log_enabled {
        return Ok(());
    }

    let mut file = fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(current_audit_log()?)?;
    let (prev_hash, torn) = last_hash(&mut file)?;

    let user = get_username();
    let entry = AuditEntry {
        timestamp: Timestamp::now(),
        user,
        action,
        package_name: manifest.name.clone(),
        version: manifest.version.clone(),
        repo: manifest.repo.clone(),
        package_type: manifest.package_type,
        scope: manifest.scope,
        registry: manifest.registry_handle.clone()
    };

    let hash = Some(calculate_entry_hash(&entry, prev_hash.as_deref())?);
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
        return Err(anyhow!(
            "No history recorded. Audit logging might be disabled."
        ));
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
            hashed_entries: 0,
            legacy_entries: 0,
            message: format!(
                "Line {line} of the audit log is damaged ({} damaged in all).",
                log.damaged.len()
            )
        });
    }
    let mut total_entries = 0usize;
    let mut hashed_entries = 0usize;
    let mut legacy_entries = 0usize;
    let mut previous_hash: Option<String> = None;
    let mut seen_hashed = false;

    for (index, parsed) in log.entries.iter().enumerate() {
        total_entries += 1;

        if let Some(stored_hash) = parsed.hash.as_deref() {
            seen_hashed = true;
            hashed_entries += 1;

            if parsed.prev_hash != previous_hash {
                return Ok(AuditVerification {
                    valid: false,
                    total_entries,
                    hashed_entries,
                    legacy_entries,
                    message: format!(
                        "Audit hash chain is broken at entry {} (prev_hash \
                         mismatch).",
                        index + 1
                    )
                });
            }

            // SHA-512, or SHA-256 for entries written by earlier versions.
            let payload =
                entry_hash_payload(&parsed.entry, parsed.prev_hash.as_deref())?;
            if !zoi_core::hash::bytes_match_hex(payload.as_bytes(), stored_hash)
            {
                return Ok(AuditVerification {
                    valid: false,
                    total_entries,
                    hashed_entries,
                    legacy_entries,
                    message: format!(
                        "Audit hash mismatch at entry {} (entry appears \
                         modified).",
                        index + 1
                    )
                });
            }

            previous_hash = Some(stored_hash.to_string());
        } else {
            legacy_entries += 1;
            if seen_hashed {
                return Ok(AuditVerification {
                    valid: false,
                    total_entries,
                    hashed_entries,
                    legacy_entries,
                    message: format!(
                        "Legacy audit entry detected after chained entries at \
                         entry {}.",
                        index + 1
                    )
                });
            }
        }
    }

    let message = if total_entries == 0 {
        "No audit history found.".to_string()
    } else if hashed_entries == 0 && legacy_entries > 0 {
        "Audit log is valid but uses legacy non-chained entries.".to_string()
    } else {
        "Audit hash chain is valid.".to_string()
    };

    Ok(AuditVerification {
        valid: true,
        total_entries,
        hashed_entries,
        legacy_entries,
        message
    })
}
