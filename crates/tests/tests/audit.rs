//! Integration tests for the Zoi audit log and hash chain verification.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::audit::{self, AuditAction, AuditEntry};
use zoi::pkg::types::{InstallManifest, InstallReason, PackageType, Scope};
use zoi::pkg::{config, types};

mod common;

fn test_manifest(name: &str, version: &str) -> InstallManifest {
    InstallManifest {
        name: name.to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "community".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "zoidberg".to_string(),
        package_type: PackageType::Package,
        description: String::new(),
        reason: InstallReason::Direct,
        scope: Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("pre-compiled".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec![].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

#[test]
fn test_audit_entry_serialization() {
    let manifest = test_manifest("audit-test", "2.0.0");

    let entry = AuditEntry {
        timestamp: jiff::Timestamp::now(),
        user: "test-user".to_string(),
        action: AuditAction::Install,
        package_name: manifest.name.clone(),
        version: manifest.version.clone(),
        repo: manifest.repo.clone(),
        package_type: manifest.package_type,
        scope: manifest.scope,
        registry: manifest.registry_handle.clone(),
        command: None,
        transaction: None
    };

    let json = serde_json::to_string(&entry).expect("unwrap failed");
    assert!(json.contains("audit-test"));
    assert!(json.contains("test-user"));
    assert!(json.contains("Install"));
}

#[test]
fn test_audit_hash_chain_verification_and_tamper_detection() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    ctx.set_env_var("HOME", tmp.path());

    // No configuration: it is on.
    let manifest_a = test_manifest("audit-a", "1.0.0");
    let manifest_b = test_manifest("audit-b", "1.1.0");

    audit::log_event(AuditAction::Install, &manifest_a, None)
        .expect("audit entry A should be logged");
    audit::log_event(AuditAction::Upgrade, &manifest_b, None)
        .expect("audit entry B should be logged");

    let report =
        audit::verify_chain().expect("audit chain should be verifiable");
    assert!(report.valid, "expected valid chain: {}", report.message);
    assert_eq!(report.total_entries, 2);

    let log_path =
        audit::get_audit_log_path().expect("audit log path should resolve");
    let content =
        fs::read_to_string(&log_path).expect("audit log should exist");
    assert_eq!(content.lines().count(), 2, "one line per event");
    fs::write(
        &log_path,
        content.replacen("audit-a", "tampered-package", 1)
    )
    .expect("tampered log should write");

    let tamper_report =
        audit::verify_chain().expect("tampered chain should still parse");
    assert!(!tamper_report.valid);
    assert!(
        tamper_report.message.contains("hash mismatch"),
        "unexpected tamper message: {}",
        tamper_report.message
    );
}

/// A log cut short by a crash is reported, and what is left of it stays when
/// the next event is added.
#[test]
fn a_damaged_audit_log_is_reported_and_never_overwritten() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    ctx.set_env_var("HOME", tmp.path());
    let cfg = types::Config {
        audit_log_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config should be written");

    for name in ["audit-a", "audit-b"] {
        audit::log_event(
            AuditAction::Install,
            &test_manifest(name, "1.0.0"),
            None
        )
        .expect("log");
    }
    let log_path = audit::get_audit_log_path().expect("path");
    let mut content = fs::read(&log_path).expect("read");
    content.truncate(content.len() - 20);
    fs::write(&log_path, &content).expect("tear");

    assert!(!audit::verify_chain().expect("verify").valid);
    audit::log_event(
        AuditAction::Install,
        &test_manifest("audit-c", "1.0.0"),
        None
    )
    .expect("log");
    let after = fs::read(&log_path).expect("read");
    assert!(after.starts_with(&content), "the history was overwritten");
    let names: Vec<String> = audit::get_history()
        .expect("history")
        .into_iter()
        .map(|entry| entry.package_name)
        .collect();
    assert_eq!(names, ["audit-a", "audit-c"]);
    assert!(!audit::verify_chain().expect("verify").valid);
}

#[test]
fn test_audit_export_json_and_ndjson() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    ctx.set_env_var("HOME", tmp.path());

    let cfg = types::Config {
        audit_log_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config should be written");

    let manifest_a = test_manifest("audit-export-a", "1.0.0");
    let manifest_b = test_manifest("audit-export-b", "1.1.0");
    audit::log_event(AuditAction::Install, &manifest_a, None)
        .expect("audit entry A should be logged");
    audit::log_event(AuditAction::Upgrade, &manifest_b, None)
        .expect("audit entry B should be logged");

    let json_path = tmp.path().join("exports").join("audit-history.json");
    let ndjson_path = tmp.path().join("exports").join("audit-history.ndjson");

    let exported_json = audit::export_history(&json_path, false)
        .expect("json export should work");
    let exported_ndjson = audit::export_history(&ndjson_path, true)
        .expect("ndjson export should work");

    assert_eq!(exported_json, 2);
    assert_eq!(exported_ndjson, 2);

    let json_content =
        fs::read_to_string(&json_path).expect("json export file should exist");
    let parsed_json: serde_json::Value = serde_json::from_str(&json_content)
        .expect("json export should be valid JSON");
    let arr = parsed_json
        .as_array()
        .expect("json export should be an array");
    assert_eq!(arr.len(), 2);
    assert!(
        arr.first()
            .expect("Value should exist in test")
            .get("hash")
            .is_some(),
        "json export should include hash field"
    );

    let ndjson_content = fs::read_to_string(&ndjson_path)
        .expect("ndjson export file should exist");
    let lines: Vec<&str> = ndjson_content.lines().collect();
    assert_eq!(lines.len(), 2);
    for line in lines {
        let value: serde_json::Value = serde_json::from_str(line)
            .expect("ndjson line should be valid JSON");
        assert!(
            value.get("hash").is_some(),
            "ndjson line should include hash field"
        );
    }
}

/// Logs the installation of the package `name`.
fn log(name: &str) {
    audit::log_event(AuditAction::Install, &test_manifest(name, "1"), None)
        .expect("log");
}

/// A long log becomes the older one. The chain goes on, also when the one
/// before it is gone.
#[test]
fn a_long_audit_log_is_continued_in_a_new_one() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let path = audit::get_audit_log_path().expect("path");
    let older = audit::get_older_log_path().expect("path");
    let lengthen = || {
        // Empty lines are no entries.
        let mut content = fs::read(&path).expect("read");
        content.resize(content.len() + 5 * 1024 * 1024, b'\n');
        fs::write(&path, content).expect("write");
    };
    let names = || -> Vec<String> {
        audit::get_history()
            .expect("history")
            .into_iter()
            .map(|entry| entry.package_name)
            .collect()
    };

    log("a");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).expect("log").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "it has commands");
    }
    lengthen();
    log("b");
    assert!(older.exists());
    assert!(fs::metadata(&path).expect("log").len() < 2048);
    assert_eq!(names(), ["a", "b"]);
    assert!(audit::verify_chain().expect("verify").valid);

    log("c");
    lengthen();
    log("d");
    assert_eq!(names(), ["b", "c", "d"]);
    let report = audit::verify_chain().expect("verify");
    assert!(report.valid, "{}", report.message);

    // Without the older part it cannot be told what is gone.
    fs::remove_file(&older).expect("remove");
    assert!(!audit::verify_chain().expect("verify").valid);
}

/// That the history cannot be written keeps nobody from installing.
#[test]
fn a_history_that_cannot_be_written_fails_no_transaction() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = audit::get_audit_log_path().expect("path");
    let dir = dir.parent().expect("a directory");
    fs::create_dir_all(dir.parent().expect("a directory")).expect("mkdir");
    // As on a full disk or a read-only system, also for root.
    fs::write(dir, "in the way").expect("write");
    let manifest = test_manifest("a", "1");
    audit::log_event(AuditAction::Install, &manifest, None)
        .expect_err("it cannot be written");

    let mut transaction = zoi_transaction::begin().expect("a transaction");
    zoi_transaction::record_operation(
        &mut transaction,
        types::TransactionOperation::Install {
            manifest: Box::new(manifest)
        }
    )
    .expect("the transaction goes on");
}
