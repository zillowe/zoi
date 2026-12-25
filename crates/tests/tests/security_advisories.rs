//! Integration tests for security advisory management and checking.

use tempfile::tempdir;
use zoi::pkg::{db, types};

mod common;

#[test]
fn test_advisory_indexing_and_query() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("unwrap failed");
    let db_dir = dir.path().to_path_buf();
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);

    let handle = "test-reg";
    let conn = db::open_connection(handle).expect("unwrap failed");

    let advisory = types::Advisory {
        id: "ZSA-2026-D0001".to_string(),
        package: "test-pkg".to_string(),
        sub_package: None,
        summary: "Critical vulnerability".to_string(),
        severity: types::Severity::Critical,
        cvss: Some("9.8".to_string()),
        affected_range: ">=1.0.0, <1.1.0".to_string(),
        fixed_in: Some("1.1.0".to_string()),
        description: "A test vulnerability".to_string(),
        references: None
    };

    db::update_advisory(&conn, &advisory, "community", handle)
        .expect("unwrap failed");

    let advisories = db::get_advisories_for_package(handle, "test-pkg", None)
        .expect("unwrap failed");

    assert_eq!(advisories.len(), 1);
    assert_eq!(
        advisories.first().expect("Value should exist in test").id,
        "ZSA-2026-D0001"
    );
    assert_eq!(
        advisories
            .first()
            .expect("Value should exist in test")
            .severity,
        types::Severity::Critical
    );
}

#[test]
fn test_sub_package_advisory_filtering() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("unwrap failed");
    let db_dir = dir.path().to_path_buf();
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);

    let handle = "test-reg";
    let conn = db::open_connection(handle).expect("unwrap failed");

    let adv_global = types::Advisory {
        id: "ZSA-2026-C0001".to_string(),
        package: "linux".to_string(),
        sub_package: None,
        summary: "Global kernel bug".to_string(),
        severity: types::Severity::High,
        cvss: None,
        affected_range: ">=5.0.0, <6.0.0".to_string(),
        fixed_in: Some("6.0.0".to_string()),
        description: "Test".to_string(),
        references: None
    };

    let adv_sub = types::Advisory {
        id: "ZSA-2026-A0002".to_string(),
        package: "linux".to_string(),
        sub_package: Some("docs".to_string()),
        summary: "Docs typo exploit".to_string(),
        severity: types::Severity::Low,
        cvss: None,
        affected_range: ">=1.0.0, <9.0.0".to_string(),
        fixed_in: None,
        description: "Test".to_string(),
        references: None
    };

    db::update_advisory(&conn, &adv_global, "core", handle)
        .expect("unwrap failed");
    db::update_advisory(&conn, &adv_sub, "core", handle)
        .expect("unwrap failed");

    let res_base = db::get_advisories_for_package(handle, "linux", None)
        .expect("unwrap failed");
    assert_eq!(res_base.len(), 1);
    assert_eq!(
        res_base.first().expect("Value should exist in test").id,
        "ZSA-2026-C0001"
    );

    let res_docs =
        db::get_advisories_for_package(handle, "linux", Some("docs"))
            .expect("unwrap failed");
    assert_eq!(res_docs.len(), 2);
    let ids: Vec<_> = res_docs.iter().map(|a| &a.id).collect();
    assert!(ids.contains(&&"ZSA-2026-C0001".to_string()));
    assert!(ids.contains(&&"ZSA-2026-A0002".to_string()));

    let res_headers =
        db::get_advisories_for_package(handle, "linux", Some("headers"))
            .expect("unwrap failed");
    assert_eq!(res_headers.len(), 1);
    assert_eq!(
        res_headers.first().expect("Value should exist in test").id,
        "ZSA-2026-C0001"
    );
}

#[test]
fn test_version_range_matching() {
    use semver::{Version, VersionReq};

    let range = ">=1.0.0, <1.1.0";
    let req = VersionReq::parse(range).expect("unwrap failed");

    assert!(req.matches(&Version::parse("1.0.0").expect("unwrap failed")));
    assert!(req.matches(&Version::parse("1.0.5").expect("unwrap failed")));
    assert!(!req.matches(&Version::parse("1.1.0").expect("unwrap failed")));
    assert!(!req.matches(&Version::parse("0.9.9").expect("unwrap failed")));
}

/// An advisory for `core/tool` affecting `range`.
fn tool_advisory(range: &str) -> types::Advisory {
    types::Advisory {
        id: "ZSA-2026-D0009".to_string(),
        package: "tool".to_string(),
        sub_package: None,
        summary: "A bug".to_string(),
        severity: types::Severity::High,
        cvss: None,
        affected_range: range.to_string(),
        fixed_in: None,
        description: "Test".to_string(),
        references: None
    }
}

/// `core/tool` installed at `version` from the registry `test-reg`.
fn installed_tool(version: &str) -> types::InstallManifest {
    serde_json::from_value(serde_json::json!({
        "name": "tool",
        "version": version,
        "revision": "1",
        "repo": "core",
        "repo_type": "official",
        "registry_handle": "test-reg",
        "package_type": "package",
        "description": "",
        "reason": "Direct",
        "scope": "user",
        "bins": null,
        "conflicts": null,
        "replaces": null,
        "provides": null,
        "backup": null,
        "installed_dependencies": [],
        "chosen_options": [],
        "chosen_optionals": [],
        "install_method": null,
        "service": null,
        "installed_files": []
    }))
    .expect("manifest")
}

/// An advisory whose range cannot be compared with the installed version is
/// reported as such, not as "not affected".
#[test]
fn audit_tells_affected_from_unchecked() {
    use zoi::cmd::audit::match_installed;

    let known = |range: &str| {
        [(
            tool_advisory(range),
            "core".to_string(),
            "test-reg".to_string()
        )]
    };
    let counts = |version: &str, range: &str| {
        let (vulnerable, unchecked) =
            match_installed(&[installed_tool(version)], &known(range));
        (vulnerable.len(), unchecked.len())
    };
    assert_eq!(counts("1.0", "<2.0"), (1, 0));
    assert_eq!(counts("2.0", "<2.0"), (0, 0));
    // `^` is semver, and 9.9p2 is not a semver version.
    assert_eq!(counts("9.9p2", "^1.2"), (0, 1));
}

/// A registry that was never synced, or whose database is damaged, fails the
/// audit instead of passing it.
#[test]
fn audit_fails_when_a_registry_cannot_be_read() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("temp dir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());
    let audit = || {
        zoi::cmd::audit::run(false, Some("test-reg".to_string()), None, true)
    };

    let error = audit().expect_err("the registry is not synced");
    assert!(error.to_string().contains("incomplete"), "{error}");

    std::fs::write(dir.path().join("test-reg.db"), "not a database")
        .expect("damaged database");
    assert!(audit().is_err());
}

/// The audit says whether an installed package is vulnerable.
#[test]
fn audit_reports_a_vulnerable_installed_package() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("temp dir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());
    ctx.set_env_var("XDG_DATA_HOME", dir.path().join("data"));
    let conn = db::open_connection("test-reg").expect("database");
    db::update_advisory(&conn, &tool_advisory("<2.0"), "core", "test-reg")
        .expect("advisory");
    let audit = || {
        zoi::cmd::audit::run(false, Some("test-reg".to_string()), None, false)
    };

    zoi::pkg::local::write_manifest(&installed_tool("2.0")).expect("install");
    assert!(!audit().expect("audit"));
    zoi::pkg::local::write_manifest(&installed_tool("1.0")).expect("install");
    assert!(audit().expect("audit"));
}
