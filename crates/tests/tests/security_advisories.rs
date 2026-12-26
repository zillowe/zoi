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

/// `--yes` answers other questions, not this one.
#[test]
fn yes_does_not_accept_a_vulnerable_package() {
    use zoi::pkg::install::preflight::check_builds_for_vulnerabilities;
    use zoi_core::advisories::set_accepted;
    use zoi_core::progress::{Code, Details};

    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("temp dir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());
    ctx.set_env_var("HOME", dir.path());
    common::TestContextGuard::set_sysroot(dir.path().to_path_buf());
    let conn = db::open_connection("test-reg").expect("database");
    db::update_advisory(&conn, &tool_advisory("<2.0"), "core", "test-reg")
        .expect("advisory");
    let check = |new: &str, installed: &[types::InstallManifest]| {
        let new = installed_tool(new);
        check_builds_for_vulnerabilities(&[(&new).into()], installed, true)
    };

    check("2.0", &[]).expect("it is not affected");
    let error = check("1.0", &[]).expect_err("nobody accepted it");
    assert_eq!(Code::of(&error), Some(Code::Vulnerable));
    let told = Details::of(&error).advisories;
    let problem = told.first().expect("the advisory");
    assert_eq!(problem.id, "ZSA-2026-D0009");
    assert_eq!(problem.version, "1.0-1");
    assert_eq!(problem.severity, "high");
    let error = error.to_string();
    assert!(
        error.contains("--accept-advisory ZSA-2026-D0009"),
        "{error}"
    );

    // Refusing an update would leave the problem there.
    check("1.1", &[installed_tool("1.0")]).expect("no worse than before");
    check("1.1", &[installed_tool("2.0")]).expect_err("worse than before");
    let mut elsewhere = installed_tool("1.0");
    elsewhere.scope = types::Scope::System;
    check("1.1", &[elsewhere]).expect_err("that is another copy");

    set_accepted(&["ZSA-2026-D0008".to_string()]);
    check("1.0", &[]).expect_err("another one was accepted");
    set_accepted(&["ZSA-2026-D0009".to_string()]);
    check("1.0", &[]).expect("it was accepted");

    // Nothing is, against the policy.
    let config = zoi_core::utils::get_system_config_dir();
    std::fs::create_dir_all(&config).expect("a directory");
    std::fs::write(
        config.join("config.yaml"),
        "policy:\n  advisory_enforcement_unoverridable: true\n"
    )
    .expect("a policy");
    zoi_core::utils::invalidate_run_caches();
    let error = check("1.0", &[]).expect_err("the policy forbids it");
    assert!(error.to_string().contains("policy"), "{error}");
}

/// An older build can have problems the installed one has not.
#[test]
fn a_rollback_to_a_vulnerable_build_is_refused() {
    use zoi_core::progress::Code;

    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("temp dir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path().join("db"));
    ctx.set_env_var("HOME", dir.path());
    ctx.set_env_var("XDG_DATA_HOME", dir.path().join("data"));
    common::TestContextGuard::set_sysroot(dir.path().to_path_buf());
    let conn = db::open_connection("test-reg").expect("database");
    db::update_advisory(&conn, &tool_advisory("<2.0"), "core", "test-reg")
        .expect("advisory");
    for version in ["1.0", "2.0"] {
        zoi::pkg::local::write_manifest(&installed_tool(version))
            .expect("install");
    }

    let error = zoi::cmd::rollback::run("tool", None, true, None)
        .expect_err("nobody accepted it");
    assert_eq!(Code::of(&error), Some(Code::Vulnerable), "{error:#}");
    let installed =
        zoi::pkg::local::get_installed_packages().expect("installed");
    let versions: Vec<&str> =
        installed.iter().map(|m| m.version.as_str()).collect();
    assert_eq!(versions, ["2.0"], "nothing was changed");
}

/// Undoing an update warns of the problems that come back, but nothing makes
/// it impossible: `--yes` and a policy that blocks installs do not.
#[test]
fn undoing_warns_of_vulnerable_builds_and_goes_on() {
    use zoi::cmd::transaction::{problems_brought_back, undo};
    use zoi::pkg::transaction;

    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("temp dir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path().join("db"));
    ctx.set_env_var("HOME", dir.path());
    ctx.set_env_var("XDG_DATA_HOME", dir.path().join("data"));
    ctx.set_env_var("XDG_STATE_HOME", dir.path().join("state"));
    common::TestContextGuard::set_sysroot(dir.path().to_path_buf());
    common::TestContextGuard::set_offline(true);
    let conn = db::open_connection("test-reg").expect("database");
    db::update_advisory(&conn, &tool_advisory("<2.0"), "core", "test-reg")
        .expect("advisory");
    let config = zoi_core::utils::get_system_config_dir();
    std::fs::create_dir_all(&config).expect("a directory");
    std::fs::write(
        config.join("config.yaml"),
        "policy:\n  advisory_enforcement_unoverridable: true\n"
    )
    .expect("a policy");
    zoi_core::utils::invalidate_run_caches();

    let versions = ["1.0", "2.0", "2.1"].map(installed_tool);
    for version in &versions {
        zoi::pkg::local::write_manifest(version).expect("install");
    }
    let [old, new, newest] = versions.map(Box::new);
    let mut tx = transaction::begin().expect("begin");
    let upgrade = |from: &types::InstallManifest,
                   to: &types::InstallManifest| {
        types::TransactionOperation::Upgrade {
            old_manifest: Box::new(from.clone()),
            new_manifest: Box::new(to.clone())
        }
    };
    let fixed = upgrade(&new, &newest);
    transaction::record_operation(&mut tx, upgrade(&old, &new))
        .expect("record");
    transaction::record_operation(&mut tx, fixed.clone()).expect("record");
    transaction::commit(&tx.id).expect("commit");

    let ids = |tx: &types::Transaction| -> Vec<String> {
        problems_brought_back(tx)
            .expect("installed packages")
            .into_iter()
            .map(|problem| problem.id)
            .collect()
    };
    assert_eq!(ids(&tx), ["ZSA-2026-D0009"]);
    let mut only_fixed = tx.clone();
    only_fixed.operations = vec![fixed];
    assert!(ids(&only_fixed).is_empty(), "2.0 is not affected");

    undo(Some(&tx.id), true, true).expect("shown");
    undo(Some(&tx.id), false, true).expect("undone");
    let installed =
        zoi::pkg::local::get_installed_packages().expect("installed");
    let versions: Vec<&str> =
        installed.iter().map(|m| m.version.as_str()).collect();
    assert_eq!(versions, ["1.0"]);
}

/// `zoi audit --for` audits what a fresh system gets: also what the packages
/// need, and whatever this machine has installed.
#[test]
fn a_fresh_system_is_audited_before_it_is_installed() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let db_dir = tmp.path().join("db");
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    let add = |name: &str, rest: &str| {
        let dir = db_dir.join("zoidberg/core").join(name);
        std::fs::create_dir_all(&dir).expect("package directory");
        std::fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "1.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }}
}})
{rest}
"#
            )
        )
        .expect("recipe");
    };
    add("app", r#"dependencies({ runtime = { "zoi:@core/tool" } })"#);
    add("tool", "");
    std::fs::write(
        db_dir.join("zoidberg/repo.yaml"),
        "name: zoidberg\nhandle: zoidberg\n"
    )
    .expect("repo.yaml");
    // The same vulnerable build, installed here.
    let mut here = installed_tool("1.0");
    here.registry_handle = "zoidberg".to_string();
    zoi::pkg::local::write_manifest(&here).expect("install");
    let audit = |packages: &[&str]| {
        let packages: Vec<String> =
            packages.iter().map(ToString::to_string).collect();
        let audited = zoi::cmd::audit::run_for("parlex", &packages, true);
        zoi::pkg::sysroot::set_host_managers_denied(false);
        audited
    };

    // An index that was opened but never synced knows nothing, which is not
    // "none".
    let conn = db::open_connection_in(&db_dir, "zoidberg").expect("database");
    let error = audit(&["@core/app"]).expect_err("no index");
    assert!(error.to_string().contains("not synced"), "{error:#}");

    let tool = types::Package {
        name: "tool".to_string(),
        repo: "core".to_string(),
        version: Some("1.0".to_string()),
        ..Default::default()
    };
    db::update_package(&conn, &tool, "zoidberg", None, None, None)
        .expect("index");
    let advise = |range: &str| {
        db::update_advisory(&conn, &tool_advisory(range), "core", "zoidberg")
            .expect("advisory");
    };
    advise("<1.0");
    assert!(!audit(&["@core/app"]).expect("audit"));
    advise("<2.0");
    assert!(audit(&["@core/app"]).expect("audit"));

    let error = zoi::cmd::audit::run_for("fedora", &[], true)
        .expect_err("not a ZoiOS distribution");
    assert!(error.to_string().contains("only ZoiOS"), "{error}");
}
