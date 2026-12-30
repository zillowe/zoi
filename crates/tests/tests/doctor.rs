//! Integration tests for the system doctor and external tool checks.

use std::fs;

use zoi::pkg::doctor;

use crate::common::registry::{Build, Registry, install, installed};

mod common;

/// What the doctor finds of the kind `id`, as `zoi doctor --json` has it.
fn found(id: &str) -> Vec<serde_json::Value> {
    let report = zoi::cmd::doctor::report();
    report
        .get("findings")
        .and_then(serde_json::Value::as_array)
        .expect("findings")
        .iter()
        .filter(|finding| {
            finding.get("id").and_then(serde_json::Value::as_str) == Some(id)
        })
        .cloned()
        .collect()
}

/// A package without some of its files is named once, with what brings them
/// back. Files that were only changed are for `zoi package verify`.
#[test]
fn missing_files_of_installed_packages_are_found() {
    let registry = Registry::new();
    let files = [
        ("${usrhome}/tool/one", "1"),
        ("${usrhome}/tool/two", "2"),
        ("${usrhome}/tool/three", "3")
    ];
    let build = Build {
        files: &files,
        ..Default::default()
    };
    registry.release("tool", "1.0", build);
    registry.release("whole", "1.0", Build::default());
    registry.index();
    install(&["tool", "whole"]).expect("install");
    assert_eq!(found("missing-files").len(), 0);

    let home = zoi_core::utils::get_target_user_home().expect("home");
    let dir = home.join("tool");
    fs::write(dir.join("three"), "changed").expect("write");
    assert_eq!(found("missing-files").len(), 0);
    for name in ["one", "two"] {
        fs::remove_file(dir.join(name)).expect("remove");
    }
    let missing = found("missing-files");
    assert_eq!(missing.len(), 1, "{missing:?}");
    let finding = missing.first().expect("one");
    let text = finding.to_string();
    assert!(text.contains("tool/one") && text.contains("2 "), "{text}");
    let command: Vec<&str> = finding
        .pointer("/fix/command")
        .and_then(serde_json::Value::as_array)
        .expect("a command")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let source = command.last().expect("a package");
    assert!(source.contains("tool"), "{command:?}");
    assert_eq!(command.get(..2), Some(&["install", "--force"][..]));
    assert!(installed("tool").is_some());
}

#[test]
fn test_doctor_check_external_tools() {
    let result = doctor::check_external_tools();
    assert!(
        result.essential_missing.is_empty()
            || !result
                .essential_missing
                .first()
                .expect("Value should exist in test")
                .is_empty()
    );
}
