//! Command for viewing and verifying the audit history of Zoi operations.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Cell, Color, ContentArrangement, Table};

use crate::cmd::ux;
use crate::pkg::audit;

/// The document `zoi history --json` prints for `entries`.
fn history_json(entries: &[audit::AuditEntry]) -> serde_json::Value {
    serde_json::json!({
        "schema": "zoi.history.v1",
        "entries": entries,
    })
}

/// Runs the 'history' command.
///
/// Displays the audit history in a table or as JSON, exports it to a file,
/// or verifies the cryptographic integrity of the history chain.
///
/// # Errors
///
/// Returns an error if the history cannot be retrieved, exported, or verified.
pub fn run(
    verify: bool,
    export: Option<PathBuf>,
    ndjson: bool,
    json: bool
) -> Result<()> {
    if verify {
        let report = audit::verify_chain()?;
        if report.valid {
            println!(
                "{} {} (entries: {})",
                "::".bold().blue(),
                report.message.green(),
                report.total_entries
            );
            return Ok(());
        }
        return Err(anyhow!(report.message));
    }

    if let Some(path) = export {
        let total = audit::export_history(&path, ndjson)?;
        println!(
            "{} Exported {} audit entr{} to {} (format: {}).",
            "::".bold().green(),
            total,
            if total == 1 { "y" } else { "ies" },
            path.display().to_string().cyan(),
            if ndjson { "ndjson" } else { "json" }
        );
        return Ok(());
    }

    if json {
        return ux::emit_plan_json(&history_json(&audit::get_history()?));
    }

    println!("{} Zoi operation history...", "::".bold().blue());

    let history = audit::get_history()?;

    if history.is_empty() {
        println!("No history recorded. Audit logging might be disabled.");
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            "Date/Time",
            "User",
            "Action",
            "Package",
            "Version",
            "Repo",
            "Type",
            "Scope",
            "Command",
        ]);

    for entry in history {
        let action_cell = match entry.action {
            audit::AuditAction::Install => {
                Cell::new("Install").fg(Color::Green)
            }
            audit::AuditAction::Uninstall => {
                Cell::new("Uninstall").fg(Color::Red)
            }
            audit::AuditAction::Upgrade => {
                Cell::new("Upgrade").fg(Color::Yellow)
            }
        };

        table.add_row(vec![
            Cell::new(
                entry
                    .timestamp
                    .to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d %H:%M:%S")
            ),
            Cell::new(entry.user),
            action_cell,
            Cell::new(entry.package_name).fg(Color::Cyan),
            Cell::new(entry.version),
            Cell::new(entry.repo),
            Cell::new(format!("{:?}", entry.package_type)),
            Cell::new(format!("{:?}", entry.scope)),
            Cell::new(entry.command.unwrap_or_default()),
        ]);
    }

    println!("{table}");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::history_json;
    use crate::pkg::{audit, types};

    /// An empty history is a document too, and an entry has the fields the
    /// documentation lists.
    #[test]
    fn the_history_is_one_json_document() {
        assert_eq!(
            history_json(&[]),
            serde_json::json!({ "schema": "zoi.history.v1", "entries": [] })
        );

        let entry = audit::AuditEntry {
            timestamp: "2026-01-02T03:04:05Z".parse().expect("a timestamp"),
            user: "user".to_string(),
            action: audit::AuditAction::Upgrade,
            package_name: "hello".to_string(),
            version: "2.0.0".to_string(),
            repo: "core".to_string(),
            package_type: types::PackageType::Package,
            scope: types::Scope::User,
            registry: "zoidberg".to_string(),
            command: Some("zoi update --all".to_string()),
            transaction: Some("id".to_string())
        };
        let document = history_json(&[entry]);
        let field = |name: &str| {
            document
                .pointer(&format!("/entries/0/{name}"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        for (name, value) in [
            ("timestamp", "2026-01-02T03:04:05Z"),
            ("package_name", "hello"),
            ("version", "2.0.0"),
            ("repo", "core"),
            ("scope", "user"),
            ("registry", "zoidberg"),
            ("command", "zoi update --all"),
            ("transaction", "id")
        ] {
            assert_eq!(field(name).as_deref(), Some(value), "{name}");
        }
    }
}
