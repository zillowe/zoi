//! Ports that containers publish, closed until firewalld opens them:
//! `machine({ strict_container_ports = true })`.
//!
//! Docker forwards a published port before firewalld sees it, and firewalld
//! lets in what was forwarded. With `StrictForwardPorts=yes`, it only lets in
//! the ports that one of its own rules forwards. Nothing else changes: how
//! containers reach each other and the internet is left to Docker.
//!
//! Podman run as root asks firewalld for this setting, and refuses to start a
//! container that publishes a port when it is on.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

use super::{MachineConfig, works};
use crate::plan::Change;
use crate::settings::SettingsReport;

/// firewalld's configuration. It reads no other files beside it.
pub(super) const FILE: &str = "/etc/firewalld/firewalld.conf";

/// Its setting.
const SETTING: &str = "StrictForwardPorts";

/// firewalld's unit.
const FIREWALLD: &str = "firewalld.service";

/// Writes the setting `new` asks for into the system under `root`. Without
/// one, firewalld's default comes back if `old`, which was applied before,
/// had turned it on.
///
/// # Errors
///
/// Returns an error if firewalld's configuration cannot be read or written.
pub(super) fn settle(
    root: &Path,
    old: Option<&MachineConfig>,
    new: Option<&MachineConfig>,
    dry_run: bool,
    report: &mut SettingsReport
) -> Result<()> {
    let of = |settings: Option<&MachineConfig>| {
        settings.and_then(|machine| machine.strict_container_ports)
    };
    let strict = match (of(new), of(old)) {
        (Some(strict), _) => strict,
        (None, Some(true)) => false,
        (None, _) => return Ok(())
    };
    if strict && !crate::service::unit_exists(root, FIREWALLD) {
        report.warnings.push(
            "machine({ strict_container_ports = true }) does nothing without \
             firewalld: install @main/firewalld"
                .to_string()
        );
        return Ok(());
    }
    let path = root.join(FILE.trim_start_matches('/'));
    let text = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e).with_context(|| format!("Failed to read {FILE}"));
        }
    };
    let now = text.as_deref().unwrap_or_default();
    if is_strict(now) == strict {
        return Ok(());
    }
    let wanted = with_setting(now, strict);
    if dry_run {
        report
            .changes
            .push(Change::file(FILE, text.as_deref(), &wanted));
    } else {
        zoi_core::atomic::replace(&path, &wanted, 0o644)
            .with_context(|| format!("Failed to write {FILE}"))?;
    }
    report.changed.push(FILE.to_string());
    Ok(())
}

/// The value of [`SETTING`] in a `line` that sets it.
fn value(line: &str) -> Option<&str> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == SETTING).then_some(value.trim())
}

/// Whether `text`, firewalld's configuration, has it on, as firewalld reads
/// it.
fn is_strict(text: &str) -> bool {
    text.lines()
        .filter_map(value)
        .next_back()
        .is_some_and(|value| {
            !["", "no", "false"].contains(&value.to_ascii_lowercase().as_str())
        })
}

/// `text` with the setting on or off, in its place if it has one.
fn with_setting(text: &str, strict: bool) -> String {
    let setting = format!("{SETTING}={}", if strict { "yes" } else { "no" });
    let mut found = false;
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        if value(line).is_none() {
            lines.push(line);
        } else if !found {
            found = true;
            lines.push(&setting);
        }
    }
    if !found {
        lines.push(&setting);
    }
    lines.join("\n") + "\n"
}

/// Has the running firewalld read its configuration again. Docker adds its
/// own rules again after that. Returns what to tell.
pub(super) fn reload() -> Option<String> {
    (!works("systemctl", &["try-reload-or-restart", FIREWALLD])).then(|| {
        "firewalld could not read its new settings: run `sudo systemctl \
         restart firewalld`"
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block with the setting.
    fn block(strict: Option<bool>) -> MachineConfig {
        MachineConfig {
            strict_container_ports: strict,
            ..MachineConfig::default()
        }
    }

    /// Writes `text` into `path` under `root`.
    fn put(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }

    #[test]
    fn the_setting_is_changed_in_its_place() {
        let text = "# StrictForwardPorts\n# Defaults to \
                    \"no\".\nStrictForwardPorts=no\n\nIPv6_rpfilter=strict\n";
        let strict = with_setting(text, true);
        assert_eq!(
            strict,
            text.replace("StrictForwardPorts=no", "StrictForwardPorts=yes")
        );
        assert!(is_strict(&strict) && !is_strict(text));
        assert_eq!(with_setting(&strict, false), text);
        assert_eq!(with_setting("", true), "StrictForwardPorts=yes\n");
    }

    #[test]
    fn it_is_turned_off_only_by_who_turned_it_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let conf = "etc/firewalld/firewalld.conf";
        put(root, conf, "DefaultZone=public\nStrictForwardPorts=no\n");
        let mut report = SettingsReport::default();
        let mut settle = |old: Option<bool>, new: Option<bool>, dry_run| {
            settle(
                root,
                Some(&block(old)),
                Some(&block(new)),
                dry_run,
                &mut report
            )
            .expect("settle");
            is_strict(&fs::read_to_string(root.join(conf)).expect("read"))
        };
        assert!(!settle(None, Some(true), false), "firewalld is not there");
        put(root, "usr/lib/systemd/system/firewalld.service", "");
        assert!(!settle(None, Some(true), true), "a dry run");
        assert!(settle(None, Some(true), false));
        // Somebody else's.
        assert!(settle(None, None, false));
        assert!(!settle(Some(true), None, false));
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(report.changes.len(), 1);
    }
}
