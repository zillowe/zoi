//! Integration tests for package services (`service{}`): generated units,
//! units a package ships, and their lifecycle across install, `zoi service`
//! and uninstall.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{local, types};
use zoi_core::service::{self, Action};

mod common;

/// An installed-package manifest with the given service.
fn manifest(
    name: &str,
    scope: types::Scope,
    service: types::Service,
    installed_files: Vec<String>
) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: None,
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: Some(service),
        installed_files,
        file_digests: None,
        signature_verified: false,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

/// A test context with a sysroot, a home in it, the given service
/// manager, and no real service-manager commands.
fn context(root: &Path, manager: &str) -> common::TestContextGuard {
    let mut ctx = common::TestContextGuard::acquire();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home dir should be created");
    ctx.set_env_var("HOME", home);
    ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
    ctx.set_env_var("ZOI_SERVICE_MANAGER", manager);
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    ctx
}

#[test]
fn generated_systemd_service_lifecycle() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");

    let svc = types::Service {
        run: Some("${pkgstore}/bin/test-pkg --port 80%".to_string()),
        working_dir: Some("/tmp".to_string()),
        env: Some(HashMap::from([(
            "GREETING".to_string(),
            "say \"hi\"".to_string()
        )])),
        run_at_load: true,
        ..Default::default()
    };
    let m = manifest("test-service", types::Scope::System, svc, vec![]);
    let unit = tmp
        .path()
        .join("etc/systemd/system/zoi-test-service.service");

    service::activate(&m, true).expect("install should set the service up");
    let content = fs::read_to_string(&unit).expect("unit written at install");
    let exec = content
        .lines()
        .find(|l| l.starts_with("ExecStart="))
        .expect("ExecStart line");
    assert!(exec.ends_with("/latest/bin/test-pkg --port 80%%"), "{exec}");
    assert!(
        !exec.contains(&*tmp.path().to_string_lossy()),
        "paths are as the target system sees them: {exec}"
    );
    assert!(content.contains("Environment=\"GREETING=say \\\"hi\\\"\"\n"));
    assert!(content.contains("WantedBy=multi-user.target"));

    // In a sysroot systemd does not run the system: enabling works,
    // starting does not.
    service::control(&m, Action::Enable).expect("enable works in a root");
    assert!(service::control(&m, Action::Start).is_err());

    service::deactivate(&m, true).expect("siblings keep the unit");
    assert!(unit.exists());
    service::deactivate(&m, false).expect("uninstall removes the service");
    assert!(!unit.exists(), "generated unit removed on uninstall");
}

#[test]
fn user_scope_service_goes_to_the_user_manager() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let svc = types::Service {
        run: Some("/usr/bin/agent".to_string()),
        ..Default::default()
    };
    let m = manifest("agent", types::Scope::User, svc, vec![]);
    service::activate(&m, true).expect("activate");
    let unit = zoi_core::sysroot::apply_sysroot(
        tmp.path()
            .join("home/.config/systemd/user/zoi-agent.service")
    );
    let content = fs::read_to_string(&unit).expect("user unit written");
    assert!(content.contains("WantedBy=default.target"));
}

#[test]
fn shipped_units_are_managed_not_written() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let svc = types::Service {
        units: BTreeMap::from([
            ("systemd".to_string(), vec!["sshd".to_string()]),
            ("openrc".to_string(), vec!["sshd".to_string()])
        ]),
        ..Default::default()
    };
    let owner = manifest(
        "openssh",
        types::Scope::System,
        svc.clone(),
        vec!["${usrroot}/usr/lib/systemd/system/sshd.service".to_string()]
    );
    service::activate(&owner, true).expect("activate shipped unit");
    assert!(
        !tmp.path().join("etc/systemd/system").exists(),
        "a shipped unit is not generated"
    );
    let lines = service::status_lines(&owner).expect("status");
    assert_eq!(lines.first().map(|l| l.0.as_str()), Some("sshd.service"));

    // A sub-package that does not install the unit file has no service.
    let sibling =
        manifest("openssh", types::Scope::System, svc.clone(), vec![]);
    assert_eq!(service::status_lines(&sibling).expect("status"), vec![]);

    // Shipped units run system-wide.
    let user = manifest("openssh", types::Scope::User, svc, vec![]);
    assert!(service::activate(&user, true).is_err());
}

#[test]
fn openrc_enables_shipped_scripts_in_a_root() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "openrc");
    let svc = types::Service {
        units: BTreeMap::from([(
            "openrc".to_string(),
            vec!["sshd".to_string()]
        )]),
        run_at_load: true,
        ..Default::default()
    };
    let m = manifest(
        "openssh",
        types::Scope::System,
        svc,
        vec!["${usrroot}/etc/init.d/sshd".to_string()]
    );
    let link = tmp.path().join("etc/runlevels/default/sshd");

    service::activate(&m, false).expect("an upgrade enables nothing");
    assert!(!link.is_symlink());
    service::activate(&m, true).expect("a first install enables it");
    assert_eq!(
        fs::read_link(&link).expect("runlevel link"),
        Path::new("/etc/init.d/sshd")
    );
    service::deactivate(&m, false).expect("deactivate");
    assert!(!link.is_symlink(), "uninstall disables it");

    // OpenRC services are never generated.
    let generated = manifest(
        "agent",
        types::Scope::System,
        types::Service {
            run: Some("/usr/bin/agent".to_string()),
            ..Default::default()
        },
        vec![]
    );
    assert!(service::activate(&generated, true).is_err());
}

#[test]
fn zoi_service_finds_installed_packages() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let svc = types::Service {
        run: Some("/usr/bin/test-pkg".to_string()),
        ..Default::default()
    };
    let m = manifest("svc-pkg", types::Scope::User, svc, vec![]);
    local::write_manifest(&m).expect("manifest written");

    // In a sysroot systemd does not run the system: enable, not start.
    zoi::pkg::service::manage_service("svc-pkg", Action::Enable)
        .expect("enable through zoi service");
    let unit = zoi_core::sysroot::apply_sysroot(
        tmp.path()
            .join("home/.config/systemd/user/zoi-svc-pkg.service")
    );
    assert!(unit.exists(), "a missing unit is written on first use");
    let listed = zoi::pkg::service::list_services().expect("list");
    assert!(listed.iter().any(|(pkg, unit, _)| {
        pkg == "svc-pkg" && unit == "zoi-svc-pkg.service"
    }));
    assert!(
        zoi::pkg::service::manage_service("not-installed", Action::Start)
            .is_err()
    );
}
