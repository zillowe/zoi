//! Integration tests for package services (`service{}`): generated units,
//! units a package ships, and their lifecycle across install, `zoi service`
//! and uninstall.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::service::{choose, closest, resolve_in};
use zoi::pkg::{local, types};
use zoi_core::service::{self, Action, AtBoot, Shipped, State, Target, Unit};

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
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: None,
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: Some(service),
        installed_files: installed_files.into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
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

/// Does with a package's services what `zoi service <action> <name>` does.
#[cfg(unix)]
fn act(package: &types::InstallManifest, action: Action) -> anyhow::Result<()> {
    let installed = std::slice::from_ref(package);
    let found = resolve_in(&package.name, false, installed)?;
    service::perform(&found.target, &[found.services], action)
}

/// The names of the units `name` stands for among the installed packages.
fn units(
    name: &str,
    user: bool,
    installed: &[types::InstallManifest]
) -> anyhow::Result<Vec<String>> {
    let found = resolve_in(name, user, installed)?;
    Ok(found.services.units.into_iter().map(|u| u.name).collect())
}

/// A `service{}` block with the units a package ships for a manager.
fn shipping(manager: &str, units: &[&str]) -> types::Service {
    types::Service {
        units: BTreeMap::from([(
            manager.to_string(),
            units.iter().map(ToString::to_string).collect()
        )]),
        ..Default::default()
    }
}

/// The path a manifest records for a unit of the system.
fn unit_path(name: &str) -> String {
    format!("${{usrroot}}/usr/lib/systemd/system/{name}")
}

/// Writes a file below `root`.
fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
}

#[cfg(unix)]
#[test]
fn generated_systemd_service_lifecycle() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");

    let svc = types::Service {
        run: Some("${pkgstore}/bin/test-pkg --port 80%".to_string()),
        working_dir: Some("/tmp".to_string()),
        env: Some(std::collections::HashMap::from([(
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
    act(&m, Action::Enable).expect("enable works in a root");
    assert!(act(&m, Action::Start).is_err());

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
    let target = Target::detect(false).expect("systemd");
    let declared = service::declared_units(&owner, &target).expect("valid");
    let unit = Unit {
        name: "sshd.service".to_string(),
        generated: false
    };
    assert_eq!(declared, Some(vec![unit]));

    // A sub-package that does not install the unit file has no service.
    let sibling =
        manifest("openssh", types::Scope::System, svc.clone(), vec![]);
    let declared = service::declared_units(&sibling, &target).expect("valid");
    assert_eq!(declared, Some(vec![]));

    // Shipped units run system-wide.
    let user = manifest("openssh", types::Scope::User, svc, vec![]);
    assert!(service::activate(&user, true).is_err());
}

#[cfg(unix)]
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
    let found = zoi::pkg::service::resolve("svc-pkg", false).expect("found");
    assert!(found.target.is_user(), "installed for the user");
    service::perform(&found.target, &[found.services], Action::Enable)
        .expect("enable through zoi service");
    let unit = zoi_core::sysroot::apply_sysroot(
        tmp.path()
            .join("home/.config/systemd/user/zoi-svc-pkg.service")
    );
    assert!(unit.exists(), "a missing unit is written on first use");
    let listed = zoi::pkg::service::list(false, false).expect("list");
    assert!(listed.iter().any(|service| {
        service.package.as_deref() == Some("svc-pkg")
            && service.status.unit == "zoi-svc-pkg.service"
            && service.user
    }));
    assert!(zoi::pkg::service::resolve("not-installed", false).is_err());
}

/// A system service shipped for `OpenRC` under `name`, enabled on install.
#[cfg(unix)]
fn openrc_package(name: &str) -> types::InstallManifest {
    manifest(
        "openssh",
        types::Scope::System,
        types::Service {
            units: BTreeMap::from([(
                "openrc".to_string(),
                vec![name.to_string()]
            )]),
            run_at_load: true,
            ..Default::default()
        },
        vec![format!("${{usrroot}}/etc/init.d/{name}")]
    )
}

/// A new version may give its service another name.
#[cfg(unix)]
#[test]
fn an_upgrade_replaces_a_renamed_service() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "openrc");
    let old = openrc_package("sshd");
    let new = openrc_package("sshd2");
    let link = |name: &str| tmp.path().join("etc/runlevels/default").join(name);

    // The user turned it off: the new one stays off too.
    service::activate(&old, true).expect("install");
    act(&old, Action::Disable).expect("disable");
    service::upgrade(&new, &old).expect("upgrade");
    assert!(!link("sshd").is_symlink() && !link("sshd2").is_symlink());

    act(&old, Action::Enable).expect("enable");
    service::upgrade(&new, &old).expect("upgrade");
    assert!(!link("sshd").is_symlink(), "the old one is gone");
    assert!(link("sshd2").is_symlink(), "the new one takes its place");

    // The same service, or one whose script is still there, is left alone.
    service::upgrade(&new, &new).expect("reinstall");
    assert!(link("sshd2").is_symlink());
    let script = tmp.path().join("etc/init.d/sshd2");
    fs::create_dir_all(script.parent().expect("parent")).expect("mkdir");
    fs::write(&script, "").expect("script");
    let mut without = new.clone();
    without.service = None;
    without.installed_files = vec![].into();
    service::upgrade(&without, &new).expect("upgrade");
    assert!(link("sshd2").is_symlink(), "another package has it");
    fs::remove_file(&script).expect("remove");
    service::upgrade(&without, &new).expect("upgrade");
    assert!(!link("sshd2").is_symlink());
}

/// A service that the package which replaces another has as well stays
/// enabled when the old one goes; its other services do not.
#[cfg(unix)]
#[test]
fn a_replaced_package_leaves_the_service_its_successor_has() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "openrc");
    let package = |name: &str, scripts: &[&str]| {
        for script in scripts {
            write(tmp.path(), &format!("etc/init.d/{script}"), "");
        }
        let files = scripts
            .iter()
            .map(|script| format!("${{usrroot}}/etc/init.d/{script}"))
            .collect();
        let mut service = shipping("openrc", scripts);
        service.run_at_load = true;
        manifest(name, types::Scope::System, service, files)
    };
    let enabled = |script: &str| {
        let link = tmp.path().join("etc/runlevels/default").join(script);
        link.is_symlink()
    };
    let old = package("old", &["shared", "gone"]);
    let new = package("new", &["shared"]);
    service::activate(&old, true).expect("the old package");
    service::activate(&new, true).expect("the new package");
    assert!(enabled("shared") && enabled("gone"));

    service::deactivate_replaced(&old, &[old.clone(), new.clone()], &[new])
        .expect("the old package goes");
    assert!(enabled("shared"));
    assert!(!enabled("gone"));

    // Nobody else has it.
    service::deactivate_replaced(&old, std::slice::from_ref(&old), &[])
        .expect("the old package goes");
    assert!(!enabled("shared"));
}

/// A service stays enabled when its file moves to another sub-package, in
/// whatever order the two are upgraded, unless that one is not installed.
#[cfg(unix)]
#[test]
fn a_service_that_moves_between_sub_packages_stays_enabled() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "openrc");
    let link = tmp.path().join("etc/runlevels/default/sshd");
    let old = openrc_package("sshd");
    service::activate(&old, true).expect("install");

    let mut without = old.clone();
    without.installed_files = vec![].into();
    let mut owner = old.clone();
    owner.sub_package = Some("server".to_string());
    // The file is gone until the other sub-package is upgraded.
    service::upgrade(&without, &old).expect("upgrade");
    assert!(link.is_symlink());

    let changed = &old.installed_files;
    let both = [without.clone(), owner];
    let dropped = service::drop_moved(&both, changed).expect("check");
    assert!(dropped.is_empty(), "{dropped:?}");
    assert!(link.is_symlink());

    let dropped = service::drop_moved(&[without], changed).expect("check");
    assert_eq!(dropped, ["sshd"]);
    assert!(!link.is_symlink(), "nothing installed has it");
}

/// A generated unit goes when the new version has no service, with the
/// links that enable it.
#[cfg(unix)]
#[test]
fn an_upgrade_removes_a_dropped_generated_service() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let old = manifest(
        "agent",
        types::Scope::System,
        types::Service {
            run: Some("/usr/bin/agent".to_string()),
            ..Default::default()
        },
        vec![]
    );
    service::activate(&old, true).expect("install");
    let dir = tmp.path().join("etc/systemd/system");
    let unit = dir.join("zoi-agent.service");
    assert!(unit.is_file());
    let wants = dir.join("multi-user.target.wants");
    fs::create_dir_all(&wants).expect("mkdir");
    let link = wants.join("zoi-agent.service");
    std::os::unix::fs::symlink(&unit, &link).expect("enable");

    let mut new = old.clone();
    new.service = None;
    service::upgrade(&new, &old).expect("upgrade");
    assert!(!unit.exists());
    assert!(!link.is_symlink());
}

/// A context without a sysroot, in which each of `programs` is `script`
/// (which finds a directory for its state in `$STATE`) and the service
/// manager counts as running.
#[cfg(unix)]
fn faked_manager(
    dir: &Path,
    manager: &str,
    programs: &[&str],
    script: &str
) -> common::TestContextGuard {
    use std::os::unix::fs::PermissionsExt as _;
    let mut ctx = common::TestContextGuard::acquire();
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    for program in programs {
        let path = bin.join(program);
        fs::write(
            &path,
            format!("#!/bin/sh\necho \"$*\" >> $STATE/log\n{script}")
        )
        .expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
    let old = std::env::var("PATH").unwrap_or_default();
    ctx.set_env_var("PATH", format!("{}:{old}", bin.display()));
    ctx.set_env_var("STATE", dir);
    ctx.set_env_var("HOME", dir);
    ctx.set_env_var("ZOI_SERVICE_MANAGER", manager);
    ctx.set_env_var("ZOI_TEST_SERVICE_MANAGER_RUNS", "1");
    ctx.remove_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS");
    zoi_core::sysroot::clear_sysroot();
    ctx
}

/// The command lines the fake programs were run with, without the queries,
/// and forgets them.
#[cfg(unix)]
fn command_lines(dir: &Path) -> Vec<String> {
    const QUERIES: &[&str] =
        &["print", "print-disabled", "query", "queryex", "qc", "show"];
    let log = dir.join("log");
    let text = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_file(log);
    text.lines()
        .filter(|line| {
            let verb = line.split_whitespace().find(|w| !w.starts_with("--"));
            !verb.is_some_and(|verb| QUERIES.contains(&verb))
        })
        .map(ToString::to_string)
        .collect()
}

/// The commands alone of [`command_lines`].
#[cfg(unix)]
fn commands(dir: &Path) -> Vec<String> {
    command_lines(dir)
        .iter()
        .filter_map(|line| line.split_whitespace().next())
        .map(ToString::to_string)
        .collect()
}

/// launchd refuses to load a disabled service, and keeps the plist it has
/// read until the service is loaded anew.
#[cfg(unix)]
#[test]
fn launchd_services_are_enabled_first_and_loaded_anew() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(
        dir,
        "launchd",
        &["launchctl"],
        "case $1 in\nprint) [ -e $STATE/loaded ] && echo 'state = running' \
         ;;\nenable) rm -f $STATE/disabled ;;\ndisable) touch $STATE/disabled \
         ;;\nbootstrap) [ ! -e $STATE/disabled ] && touch $STATE/loaded \
         ;;\nbootout) rm $STATE/loaded ;;\nesac\n"
    );
    let agent = manifest(
        "agent",
        types::Scope::User,
        types::Service {
            run: Some("/usr/bin/agent".to_string()),
            run_at_load: true,
            ..Default::default()
        },
        vec![]
    );
    service::activate(&agent, true).expect("install");
    assert_eq!(commands(dir), ["enable", "bootstrap"]);
    service::activate(&agent, false).expect("upgrade");
    assert_eq!(commands(dir), ["bootout", "bootstrap", "kickstart"]);
    service::deactivate(&agent, false).expect("uninstall");
    assert_eq!(commands(dir), ["bootout", "disable"]);
    service::activate(&agent, true).expect("install again");
    assert_eq!(commands(dir), ["enable", "bootstrap"]);

    // The new version has no service.
    let mut new = agent.clone();
    new.service = None;
    service::upgrade(&new, &agent).expect("upgrade");
    assert_eq!(commands(dir), ["bootout"]);
    assert!(!dir.join("loaded").exists());
}

/// Windows stops a service in the background and does not start it before
/// it has stopped.
#[cfg(unix)]
#[test]
fn a_windows_service_is_started_once_it_has_stopped() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(
        dir,
        "windows",
        &["sc"],
        "case $1 in\nstop) echo STOP_PENDING > $STATE/state ;;\nstart) grep \
         -q STOPPED $STATE/state || exit 1\necho RUNNING > $STATE/state \
         ;;\nquery) cat $STATE/state\nif grep -q PENDING $STATE/state; \
         then\necho STOPPED > $STATE/state; fi ;;\nesac\n"
    );
    fs::write(dir.join("state"), "RUNNING\n").expect("state");
    let agent = manifest(
        "agent",
        types::Scope::User,
        types::Service {
            run: Some("agent.exe".to_string()),
            ..Default::default()
        },
        vec![]
    );
    service::activate(&agent, false).expect("upgrade");
    assert_eq!(commands(dir), ["config", "stop", "start"]);
    let state = fs::read_to_string(dir.join("state")).expect("state");
    assert_eq!(state.trim(), "RUNNING");
}

/// One service that does not come back must not leave the others on the old
/// version.
#[cfg(unix)]
#[test]
fn a_failed_restart_does_not_stop_the_others() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(
        dir,
        "windows",
        &["sc"],
        "case \"$1 $2\" in\n'start one') exit 1 ;;\nstop*) touch $STATE/$2 \
         ;;\nquery*) [ -e $STATE/$2 ] && echo STOPPED || echo RUNNING \
         ;;\nesac\n"
    );
    let package = manifest(
        "pair",
        types::Scope::System,
        types::Service {
            units: BTreeMap::from([(
                "windows".to_string(),
                vec!["one".to_string(), "two".to_string()]
            )]),
            ..Default::default()
        },
        vec![]
    );
    let err = service::activate(&package, false).expect_err("one fails");
    assert!(err.to_string().contains("one: "), "{err}");
    assert_eq!(commands(dir), ["stop", "start", "stop", "start"]);
}

/// A `systemctl` that shows the units there are files of in `$STATE/units`,
/// and does nothing else.
#[cfg(unix)]
const SYSTEMCTL: &str = "while [ $# -gt 0 ] && [ \"$1\" != -- ]; do shift; \
                         done\n[ $# -gt 0 ] || exit 0\nshift\nfor unit; \
                         do\necho \"Id=$unit\"\ncat \"$STATE/units/$unit\" \
                         2>/dev/null || echo LoadState=not-found\necho\ndone\n";

/// Says what the fake `systemctl` shows of a unit, one property a word.
#[cfg(unix)]
fn show(dir: &Path, unit: &str, properties: &str) {
    let text = properties.replace(' ', "\n");
    let path = format!("units/{unit}");
    write(dir, &path, &format!("LoadState=loaded\n{text}\n"));
}

/// A package of the system that ships and declares systemd units.
#[cfg(unix)]
fn systemd_package(name: &str, units: &[&str]) -> types::InstallManifest {
    manifest(
        name,
        types::Scope::System,
        shipping("systemd", units),
        units.iter().map(|unit| unit_path(unit)).collect()
    )
}

/// systemd brings units that need each other in order, but only those it is
/// given in one call.
#[cfg(unix)]
#[test]
fn units_go_to_systemd_in_one_call() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(dir, "systemd", &["systemctl"], SYSTEMCTL);
    let package = systemd_package("zt-print", &["zt.socket", "zt.service"]);
    show(
        dir,
        "zt.socket",
        "ActiveState=active UnitFileState=disabled"
    );
    show(
        dir,
        "zt.service",
        "ActiveState=active UnitFileState=disabled CanReload=yes"
    );

    service::activate(&package, false).expect("upgrade");
    assert_eq!(
        command_lines(dir),
        ["daemon-reload", "try-restart zt.socket zt.service"]
    );
    for (action, lines) in [
        (Action::Start, ["start zt.socket zt.service"].as_slice()),
        (Action::Restart, &["restart zt.socket zt.service"]),
        (Action::Reload, &["reload zt.service", "restart zt.socket"]),
        (
            Action::Enable,
            &[
                "--quiet enable zt.socket zt.service",
                "start zt.socket zt.service"
            ]
        ),
        (Action::EnableOnly, &["--quiet enable zt.socket zt.service"]),
        (
            Action::Disable,
            &[
                "--quiet disable zt.socket zt.service",
                "stop zt.socket zt.service"
            ]
        ),
        (
            Action::DisableOnly,
            &["--quiet disable zt.socket zt.service"]
        ),
        (Action::Block, &["--quiet mask zt.socket zt.service"]),
        (Action::Unblock, &["--quiet unmask zt.socket zt.service"])
    ] {
        act(&package, action).expect("done");
        assert_eq!(command_lines(dir), lines, "{action:?}");
    }
    service::deactivate(&package, false).expect("uninstall");
    assert_eq!(
        command_lines(dir),
        ["--quiet disable --now zt.socket zt.service"]
    );
}

/// The service Zoi generates for a package has another name in the one that
/// replaces it, and goes on there as it was: on or off, running or not.
#[cfg(unix)]
#[test]
fn a_generated_service_goes_on_under_its_new_name() {
    let script = format!(
        "case \"$*\" in *is-active*) sed -n s/^ActiveState=//p \
         $STATE/units/zoi-old.service; exit ;; esac\n{SYSTEMCTL}"
    );
    let enable = "--user --quiet enable zoi-new.service";
    let enable_now = "--user --quiet enable --now zoi-new.service";
    let (stop, start) = (
        "--user stop zoi-old.service",
        "--user start zoi-new.service"
    );
    for (enabled, runs, restart, expected) in [
        (true, true, true, [stop, enable_now].as_slice()),
        (true, false, true, &[enable]),
        (false, true, true, &[stop, start]),
        (false, false, true, &[]),
        // One that must not be stopped is not started twice.
        (true, true, false, &[enable])
    ] {
        let tmp = tempdir().expect("temp dir");
        let dir = tmp.path();
        let _ctx = faked_manager(dir, "systemd", &["systemctl"], &script);
        let package = |name: &str| {
            let service = types::Service {
                run: Some("/usr/bin/agent".to_string()),
                run_at_load: true,
                restart,
                ..Default::default()
            };
            manifest(name, types::Scope::User, service, vec![])
        };
        let (old, new) = (package("old"), package("new"));
        service::activate(&old, true).expect("the old package");
        let units = dir.join(".config/systemd/user");
        if enabled {
            let wants = units.join("default.target.wants");
            fs::create_dir_all(&wants).expect("mkdir");
            std::os::unix::fs::symlink(
                units.join("zoi-old.service"),
                wants.join("zoi-old.service")
            )
            .expect("enable");
        }
        let state = if runs { "active" } else { "inactive" };
        show(dir, "zoi-old.service", &format!("ActiveState={state}"));
        show(dir, "zoi-new.service", "ActiveState=inactive");
        command_lines(dir);

        service::activate_in_place(&new, std::slice::from_ref(&old))
            .expect("the new package");
        assert_eq!(command_lines(dir), ["--user daemon-reload"]);

        let installed = [old.clone(), new.clone()];
        service::deactivate_replaced(&old, &installed, &[new])
            .expect("the old package goes");
        let lines: Vec<String> = command_lines(dir)
            .into_iter()
            .filter(|line| {
                !line.contains("is-active") && !line.contains("daemon-reload")
            })
            .collect();
        assert_eq!(lines, expected, "{enabled} {runs} {restart}");
        assert!(!units.join("zoi-old.service").exists());
        assert!(units.join("zoi-new.service").exists());
    }
}

/// What a socket started goes with it, and what cannot be done is refused
/// before anything changes.
#[cfg(unix)]
#[test]
fn units_are_treated_by_what_systemd_says_of_them() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(dir, "systemd", &["systemctl"], SYSTEMCTL);

    let web = systemd_package("zt-web", &["zt-web.socket"]);
    show(
        dir,
        "zt-web.socket",
        "ActiveState=active Triggers=zt-web.service"
    );
    act(&web, Action::Stop).expect("stop");
    assert_eq!(command_lines(dir), ["stop zt-web.socket zt-web.service"]);

    // Enabling a unit without [Install] does nothing; starting it works.
    let helper = systemd_package("zt-helper", &["zt-helper.service"]);
    show(dir, "zt-helper.service", "UnitFileState=static");
    act(&helper, Action::Enable).expect("start");
    assert_eq!(command_lines(dir), ["start zt-helper.service"]);

    show(dir, "zt-helper.service", "UnitFileState=masked");
    let err = act(&helper, Action::Start).expect_err("blocked");
    assert!(err.to_string().contains("unblock"), "{err}");

    let bus = systemd_package("zt-bus", &["dbus.socket"]);
    show(dir, "dbus.socket", "ActiveState=active");
    assert!(act(&bus, Action::Stop).is_err());
    assert!(act(&bus, Action::Restart).is_err());
    assert_eq!(command_lines(dir), Vec::<String>::new());

    // auditd: only the system itself may stop it.
    let audit = systemd_package("zt-audit", &["zt-audit.service"]);
    show(
        dir,
        "zt-audit.service",
        "ActiveState=active RefuseManualStop=yes"
    );
    service::activate(&audit, false).expect("upgrade");
    assert_eq!(command_lines(dir), ["daemon-reload"]);
}

/// A login screen is not restarted by an upgrade, nor stopped when its
/// package is removed; the user is told instead.
#[cfg(unix)]
#[test]
fn a_service_can_be_left_running() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(dir, "systemd", &["systemctl"], SYSTEMCTL);
    let mut package = systemd_package("zt-seat", &["zt-seat.service"]);
    if let Some(service) = package.service.as_mut() {
        service.restart = false;
    }
    show(dir, "zt-seat.service", "ActiveState=active");
    let notes = |upgraded: &str| {
        // A sub-package of the same name adds no second line.
        let installed = [package.clone(), package.clone()];
        let upgraded = [upgraded.to_string()];
        let scope = types::Scope::System;
        service::restart_notes(&installed, &upgraded, scope, |_| false)
    };

    service::upgrade(&package, &package).expect("upgrade");
    assert_eq!(command_lines(dir), ["daemon-reload"]);
    let told = notes("zt-seat");
    assert_eq!(told.len(), 1);
    assert!(
        told.iter()
            .all(|note| note.contains("zoi service restart zt-seat")),
        "{told:?}"
    );
    assert_eq!(notes("other"), [] as [std::string::String; 0]);

    service::deactivate(&package, false).expect("uninstall");
    assert_eq!(command_lines(dir), ["--quiet disable zt-seat.service"]);

    // One that does not run needs no words.
    show(dir, "zt-seat.service", "ActiveState=inactive");
    assert_eq!(notes("zt-seat"), [] as [std::string::String; 0]);
}

#[cfg(unix)]
#[test]
fn openrc_is_driven_by_its_own_commands() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(
        dir,
        "openrc",
        &["rc-service", "rc-update", "rc-status"],
        ""
    );
    let package = manifest(
        "zt-web",
        types::Scope::System,
        shipping("openrc", &["zt-web"]),
        vec!["${usrroot}/etc/init.d/zt-web".to_string()]
    );
    service::activate(&package, false).expect("upgrade");
    assert_eq!(command_lines(dir), ["--ifstarted zt-web restart"]);
    for (action, lines) in [
        (Action::Start, ["zt-web start"].as_slice()),
        (Action::Stop, &["zt-web stop"]),
        (Action::Restart, &["zt-web restart"]),
        (Action::Enable, &["add zt-web default", "zt-web start"]),
        (Action::EnableOnly, &["add zt-web default"]),
        // It is in no runlevel, so there is nothing to take out.
        (Action::Disable, &["--ifstarted zt-web stop"])
    ] {
        act(&package, action).expect("done");
        assert_eq!(command_lines(dir), lines, "{action:?}");
    }
    assert!(act(&package, Action::Block).is_err());
}

#[cfg(unix)]
#[test]
fn launchd_and_windows_do_what_they_can() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let service = types::Service {
        run: Some("/usr/bin/agent".to_string()),
        restart: false,
        ..Default::default()
    };
    let agent = manifest("agent", types::Scope::User, service, vec![]);
    {
        let _ctx = faked_manager(
            dir,
            "launchd",
            &["launchctl"],
            "case $1 in print) echo 'state = running' ;; esac\n"
        );
        service::activate(&agent, false).expect("upgrade");
        assert_eq!(commands(dir), Vec::<String>::new());
        act(&agent, Action::Stop).expect("stop");
        assert_eq!(commands(dir), ["kill"]);
        act(&agent, Action::Restart).expect("restart");
        assert_eq!(commands(dir), ["kickstart"]);
        assert!(act(&agent, Action::Block).is_err());
        service::deactivate(&agent, false).expect("uninstall");
        assert_eq!(commands(dir), ["disable"]);
    }
    let _ctx = faked_manager(
        dir,
        "windows",
        &["sc"],
        "case $1 in query) echo RUNNING ;; esac\n"
    );
    act(&agent, Action::Disable).expect("disable");
    assert_eq!(
        command_lines(dir),
        ["config zoi-agent start= demand", "stop zoi-agent"]
    );
    act(&agent, Action::Block).expect("block");
    assert_eq!(command_lines(dir), ["config zoi-agent start= disabled"]);
}

/// A package's name stands for the services of all its installed
/// sub-packages; those without one are no error.
#[test]
fn sub_packages_are_managed_together() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let service = shipping("systemd", &["audio", "audio-pulse.socket"]);
    let part = |sub: Option<&str>, files: Vec<String>| {
        let mut part =
            manifest("audio", types::Scope::System, service.clone(), files);
        part.sub_package = sub.map(ToString::to_string);
        part
    };
    let installed = [
        part(Some("docs"), vec![]),
        part(None, vec![unit_path("audio.service")]),
        part(Some("pulse"), vec![unit_path("audio-pulse.socket")])
    ];
    let both = ["audio.service", "audio-pulse.socket"];
    let find = |name: &str| units(name, false, &installed);
    assert_eq!(find("audio").expect("all"), both);
    assert_eq!(find("@core/audio").expect("all"), both);
    assert_eq!(find("audio:pulse").expect("one"), ["audio-pulse.socket"]);
    assert!(find("@extra/audio").is_err(), "from another repository");
    let err = find("audio:docs").expect_err("has none");
    assert!(err.to_string().contains("has no service"), "{err}");
}

/// Units a package ships without declaring them are found by its files.
#[test]
fn undeclared_units_are_found() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "systemd");
    let dir = "usr/lib/systemd/system";
    let install = "[Install]\nWantedBy=timers.target\n";
    write(tmp.path(), &format!("{dir}/tool.service"), "[Service]\n");
    write(tmp.path(), &format!("{dir}/tool.timer"), install);
    write(tmp.path(), &format!("{dir}/shell@.service"), "[Service]\n");
    let mut tool = manifest(
        "tool",
        types::Scope::System,
        types::Service::default(),
        vec![unit_path("tool.service"), unit_path("tool.timer")]
    );
    tool.service = None;
    let mut agent = tool.clone();
    agent.name = "agent".to_string();
    agent.installed_files =
        vec!["${usrroot}/usr/lib/systemd/user/agent.service".to_string()]
            .into();
    let installed = [tool, agent];
    let find = |name: &str| units(name, false, &installed);

    assert_eq!(find("tool").expect("the timer"), ["tool.timer"]);
    assert_eq!(find("tool.service").expect("by name"), ["tool.service"]);
    let found = resolve_in("tool.service", false, &installed).expect("found");
    assert_eq!(found.package.as_deref(), Some("tool"));

    // Templates run as instances only.
    assert_eq!(find("shell@a").expect("instance"), ["shell@a.service"]);
    assert!(find("shell@").is_err());

    let err = find("agent").expect_err("a service of users");
    assert!(err.to_string().contains("--user"), "{err}");
    let own = units("agent", true, &installed).expect("the user's");
    assert_eq!(own, ["agent.service"]);

    let err = find("tol").expect_err("a typo");
    assert!(err.to_string().contains("tool"), "{err}");
    for name in ["-f", "--root=/x", "", "../x", "a b"] {
        assert!(find(name).is_err(), "{name}");
    }
}

/// A unit in a package, for [`choose`].
fn shipped(name: &str, enableable: bool) -> Shipped {
    Shipped {
        name: name.to_string(),
        enableable,
        template: name.contains("@.")
    }
}

#[test]
fn the_obvious_unit_is_chosen() {
    let pick = |units: &[(&str, bool)]| {
        let units: Vec<Shipped> =
            units.iter().map(|(name, on)| shipped(name, *on)).collect();
        choose("web", &units)
    };
    for (units, chosen) in [
        // The one of the package's name, before others.
        (
            [("web.service", true), ("web-log.service", true)].as_slice(),
            "web.service"
        ),
        // Of a pair the one that can be enabled, else the service.
        (
            &[("web.service", false), ("web.socket", true)],
            "web.socket"
        ),
        (
            &[("web.socket", true), ("web.service", true)],
            "web.service"
        ),
        // The only one to enable, the only one there is.
        (&[("a.service", false), ("b.timer", true)], "b.timer"),
        (&[("a.service", false), ("a@.service", true)], "a.service")
    ] {
        assert_eq!(pick(units).expect("one").as_deref(), Some(chosen));
    }
    assert_eq!(pick(&[]).expect("none"), None);
    let err = pick(&[("a.service", true), ("b.service", true)])
        .expect_err("several")
        .to_string();
    assert!(err.contains("a.service, b.service"), "{err}");
    let err = pick(&[("a@.service", true)])
        .expect_err("template")
        .to_string();
    assert!(err.contains("a@NAME"), "{err}");
}

#[test]
fn a_typo_is_answered_with_the_closest_names() {
    let known: Vec<String> = ["cups", "fstrim.timer", "sshd", "sssd"]
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(closest("shhd", &known), ["sshd"]);
    assert_eq!(closest("cup", &known), ["cups"]);
    assert_eq!(closest("FSTRIM", &known), ["fstrim.timer"]);
    assert_eq!(
        closest("postgresql", &known),
        [] as [std::string::String; 0]
    );
}

/// In another root the files tell what systemd would.
#[cfg(unix)]
#[test]
fn units_of_another_root_are_read_from_its_files() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().expect("temp dir");
    let root = tmp.path();
    let _ctx = context(root, "systemd");
    let install = concat!(
        "[Unit]\nDescription=A server\nRequires=net.target\n",
        "[Install]\nWantedBy=multi-user.target\n"
    );
    for (name, text) in [
        ("on.service", install),
        ("off.service", install),
        ("helper.service", "[Service]\n"),
        ("blocked.service", install)
    ] {
        write(root, &format!("usr/lib/systemd/system/{name}"), text);
    }
    let etc = root.join("etc/systemd/system");
    let wants = etc.join("multi-user.target.wants");
    fs::create_dir_all(&wants).expect("mkdir");
    symlink(
        "/usr/lib/systemd/system/on.service",
        wants.join("on.service")
    )
    .expect("enable");
    symlink("/dev/null", etc.join("blocked.service")).expect("block");
    write(
        root,
        "etc/systemd/system/on.service.d/a.conf",
        "[Service]\n"
    );

    let target = Target::detect(false).expect("systemd");
    assert!(!target.is_live());
    let all = service::all(&target).expect("list");
    let at_boot =
        |name: &str| all.iter().find(|s| s.unit == name).map(|s| s.enabled);
    assert_eq!(at_boot("on.service"), Some(AtBoot::Enabled));
    assert_eq!(at_boot("off.service"), Some(AtBoot::Disabled));
    assert_eq!(at_boot("helper.service"), Some(AtBoot::OnDemand));
    assert_eq!(at_boot("blocked.service"), Some(AtBoot::Blocked));
    let on = all.iter().find(|s| s.unit == "on.service").expect("listed");
    assert_eq!(on.description, "A server");
    assert_eq!(on.needs, ["net.target"]);
    assert_eq!(on.overrides.len(), 1);
    assert_eq!(on.state, State::Unknown, "nothing runs there");

    // Only what is kept in files can be changed.
    let found = resolve_in("off", false, &[]).expect("found");
    let services = [found.services];
    for action in [Action::EnableOnly, Action::Disable] {
        service::perform(&target, &services, action).expect("offline");
    }
    for action in [Action::Start, Action::Reload, Action::Block] {
        let err = service::perform(&target, &services, action)
            .expect_err("needs systemd");
        assert!(err.to_string().contains("--root"), "{err}");
    }
}

/// Most containers have no service manager, and most packages have services
/// for some managers only: installing them there is no error.
#[cfg(target_os = "linux")]
#[test]
fn nothing_is_wrong_without_a_manager_for_the_service() {
    let tmp = tempdir().expect("temp dir");
    let mut ctx = context(tmp.path(), "systemd");
    let mut package = manifest(
        "web",
        types::Scope::System,
        shipping("openrc", &["web"]),
        vec!["${usrroot}/etc/init.d/web".to_string()]
    );
    service::activate(&package, true).expect("not for systemd");

    ctx.remove_env_var("ZOI_SERVICE_MANAGER");
    assert!(Target::detect(false).is_err(), "an empty root has none");
    if let Some(service) = package.service.as_mut() {
        service.run_at_load = true;
    }
    service::activate(&package, true).expect("install");
    service::upgrade(&package, &package).expect("upgrade");
    service::deactivate(&package, false).expect("uninstall");
}

/// `restart` is only written when it is off, so older versions of Zoi read
/// the packages that do not use it as before.
#[test]
fn restart_is_only_written_when_it_is_off() {
    let mut service = shipping("systemd", &["web"]);
    let text = serde_json::to_string(&service).expect("json");
    assert!(!text.contains("restart"), "{text}");
    let read: types::Service = serde_json::from_str(&text).expect("read");
    assert!(read.restart);
    service.restart = false;
    let text = serde_json::to_string(&service).expect("json");
    let read: types::Service = serde_json::from_str(&text).expect("read");
    assert!(!read.restart);
}

#[test]
fn status_exits_with_the_worst_state() {
    use zoi::cmd::service::exit_code;

    let code = |names: &[&[State]]| {
        let names: Vec<Vec<State>> =
            names.iter().map(|states| states.to_vec()).collect();
        exit_code(&names)
    };
    assert_eq!(code(&[&[State::Running]]), 0);
    // A socket waits for the service it starts.
    assert_eq!(code(&[&[State::Running, State::Stopped]]), 0);
    assert_eq!(code(&[&[State::Running, State::Failed]]), 3);
    assert_eq!(code(&[&[State::Running], &[State::Stopped]]), 3);
    assert_eq!(code(&[&[State::Stopped], &[State::Unknown]]), 4);
}

/// A socket that listens does not hide that the service it starts failed.
#[cfg(unix)]
#[test]
fn a_failed_service_of_a_socket_counts() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx =
        faked_manager(dir, "systemd", &["systemctl", "journalctl"], SYSTEMCTL);
    show(
        dir,
        "zt-web.socket",
        "ActiveState=active Triggers=zt-web.service"
    );
    let code = |state: &str| {
        show(dir, "zt-web.service", &format!("ActiveState={state}"));
        let names = ["zt-web.socket".to_string()];
        zoi::cmd::service::status(&names, false, true).expect("status")
    };
    assert_eq!(code("inactive"), 0, "it waits to be needed");
    assert_eq!(code("active"), 0);
    assert_eq!(code("failed"), 3);
}

/// `OpenRC`'s commands only know the system's services, so `--user` must not
/// reach them.
#[test]
fn openrc_has_no_services_of_a_user() {
    let tmp = tempdir().expect("temp dir");
    let _ctx = context(tmp.path(), "openrc");
    write(tmp.path(), "etc/init.d/sshd", "#!/sbin/openrc-run\n");
    assert_eq!(units("sshd", false, &[]).expect("the system's"), ["sshd"]);
    let err = units("sshd", true, &[]).expect_err("not the user's");
    assert!(err.to_string().contains("OpenRC"), "{err}");
    assert!(zoi::pkg::service::list(true, true).is_err());

    // Without --user nothing is wrong, also with a package of the user.
    let service = types::Service {
        run: Some("/usr/bin/agent".to_string()),
        ..Default::default()
    };
    let agent = manifest("agent", types::Scope::User, service, vec![]);
    let err = units("agent", false, std::slice::from_ref(&agent))
        .expect_err("has none");
    assert!(err.to_string().contains("OpenRC"), "{err}");
    let err = units("nosuch", false, std::slice::from_ref(&agent))
        .expect_err("unknown");
    assert!(err.to_string().contains("no package or service"), "{err}");
    local::write_manifest(&agent).expect("manifest");
    let listed = zoi::pkg::service::list(false, false).expect("list");
    assert!(listed.is_empty());
}

/// Following the log of one unit never ends, so the others of the same
/// package would never be shown.
#[cfg(unix)]
#[test]
fn only_one_log_is_followed() {
    let tmp = tempdir().expect("temp dir");
    let dir = tmp.path();
    let _ctx = faked_manager(dir, "openrc", &["rc-status"], "");
    let package = manifest(
        "zt-pair",
        types::Scope::System,
        shipping("openrc", &["zt-one", "zt-two"]),
        vec![
            "${usrroot}/etc/init.d/zt-one".to_string(),
            "${usrroot}/etc/init.d/zt-two".to_string(),
        ]
    );
    let found = resolve_in("zt-pair", false, &[package]).expect("found");
    let query = service::LogQuery {
        follow: true,
        ..Default::default()
    };
    let err = service::logs(&found.target, &[found.services], &query)
        .expect_err("two logs");
    assert!(err.to_string().contains("zt-one, zt-two"), "{err}");
}

/// `OpenRC`'s scripts, settings and their directories can be links in another
/// root, too.
#[cfg(unix)]
#[test]
fn openrc_links_of_another_root_stay_in_it() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().expect("temp dir");
    let host = tmp.path().join("host");
    let root = tmp.path().join("root");
    let image = root.join(host.strip_prefix("/").expect("absolute"));
    let _ctx = context(&root, "openrc");
    let description = |name: &str| {
        let target = Target::detect(false).expect("openrc");
        service::all(&target)
            .expect("list")
            .into_iter()
            .find(|status| status.unit == name)
            .map(|status| (status.description, status.overrides.len()))
    };
    write(&host, "script", "description=\"Host\"\n");
    write(&host, "conf", "description=\"Host settings\"\n");
    write(&host, "scripts/two", "description=\"Host\"\n");
    for dir in ["etc/init.d", "etc/conf.d"] {
        fs::create_dir_all(root.join(dir)).expect("mkdir");
    }
    symlink(host.join("script"), root.join("etc/init.d/one")).expect("link");
    symlink(host.join("conf"), root.join("etc/conf.d/one")).expect("link");
    // The image has neither file, so nothing is known of the service.
    assert_eq!(description("one"), Some((String::new(), 0)));

    write(&image, "script", "description=\"Image\"\n");
    assert_eq!(description("one"), Some(("Image".to_string(), 0)));
    write(&image, "conf", "description=\"Image settings\"\n");
    assert_eq!(description("one"), Some(("Image settings".to_string(), 1)));

    // The whole directory is a link.
    fs::remove_dir_all(root.join("etc/init.d")).expect("remove");
    symlink(host.join("scripts"), root.join("etc/init.d")).expect("link");
    assert_eq!(description("two"), None);
    write(&image, "scripts/two", "description=\"Image\"\n");
    assert_eq!(description("two"), Some(("Image".to_string(), 0)));
}

/// Links in another root lead to its files, not to those of the running
/// system at the same path.
#[cfg(unix)]
#[test]
fn links_of_another_root_stay_in_it() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().expect("temp dir");
    let host = tmp.path().join("host");
    let root = tmp.path().join("root");
    let image = root.join(host.strip_prefix("/").expect("absolute"));
    let _ctx = context(&root, "systemd");
    for (at, description, install) in [
        (&host, "Host", "[Install]\nWantedBy=multi-user.target\n"),
        (&image, "Image", "")
    ] {
        let text = format!("[Unit]\nDescription={description}\n{install}");
        write(at, "one.service", &text);
        write(at, "units/two.service", &text);
    }
    // A link to a file, and one to a directory of units.
    let units = root.join("usr/lib/systemd/system");
    fs::create_dir_all(&units).expect("mkdir");
    symlink(host.join("one.service"), units.join("one.service")).expect("link");
    let local = root.join("usr/local/lib/systemd");
    fs::create_dir_all(&local).expect("mkdir");
    symlink(host.join("units"), local.join("system")).expect("link");

    let target = Target::detect(false).expect("systemd");
    let all = service::all(&target).expect("list");
    for name in ["one.service", "two.service"] {
        let status = all.iter().find(|s| s.unit == name).expect(name);
        assert_eq!(status.description, "Image", "{name}");
        assert_eq!(status.enabled, AtBoot::OnDemand, "{name}");
    }
    let mut package = manifest(
        "one",
        types::Scope::System,
        types::Service::default(),
        vec![unit_path("one.service")]
    );
    package.service = None;
    let shipped = service::shipped_units(&package, &target);
    assert_eq!(shipped.len(), 1);
    assert!(shipped.iter().all(|unit| !unit.enableable), "{shipped:?}");
}

/// On `ZoiOS` a change `system.lua` says otherwise about does not last.
#[test]
fn a_change_against_system_lua_is_pointed_out() {
    use zoi::cmd::service::declared_note;

    let text = "-- [\"sshd\"] is the server\nservices({\n  [\"sshd\"] = { \
                enable = true },\n  cups = { enable = false }\n})\n";
    let note = declared_note(text, "sshd.service", false).expect("note");
    assert!(note.contains("line 3"), "{note}");
    assert!(note.contains("[\"sshd\"] = { enable = false }"), "{note}");
    assert_eq!(declared_note(text, "sshd.service", true), None);
    let note = declared_note(text, "cups.service", true).expect("note");
    assert!(note.contains("line 4"), "{note}");
    assert_eq!(declared_note(text, "other.service", true), None);
}

#[test]
fn a_list_is_filtered() {
    use zoi::cmd::service::Filter;

    let status = |state, enabled| service::UnitStatus {
        state,
        enabled,
        ..Default::default()
    };
    let failed = status(State::Failed, AtBoot::Enabled);
    let running = status(State::Running, AtBoot::Disabled);
    let all = Filter::default();
    assert!(all.keeps(&failed) && all.keeps(&running));
    let only = Filter {
        failed: true,
        ..all
    };
    assert!(only.keeps(&failed) && !only.keeps(&running));
    let either = Filter {
        running: true,
        ..only
    };
    assert!(either.keeps(&failed) && either.keeps(&running));
    let enabled = Filter {
        enabled: true,
        ..either
    };
    assert!(enabled.keeps(&failed) && !enabled.keeps(&running));
}
