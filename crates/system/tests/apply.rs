//! `zoi system apply` without packages: accounts and settings applied to a
//! fake root, and undone when they leave `system.lua`.
#![cfg(unix)]

use std::fs;

use tempfile::TempDir;
use zoi_system::apply::{
    AppliedState, ApplyOutcome, apply_configuration, load_applied_state,
    read_applied_state, write_applied_state
};
use zoi_system::config::{
    KeyboardConfig, ServiceConfig, SystemConfig, TailscaleConfig, UserConfig
};
use zoi_system::distro::install_system_lua;
use zoi_system::machine::MachineConfig;
use zoi_system::plan::{ACCOUNTS, BOOT, Kind, SERVICES, SETTINGS};

/// A configuration with a hostname, a keyboard layout and one user.
fn config() -> SystemConfig {
    let mut config = SystemConfig::default();
    config.system.hostname = Some("box".to_string());
    config.system.keyboard = Some(KeyboardConfig {
        layout: Some("de".to_string()),
        ..KeyboardConfig::default()
    });
    config
        .users
        .insert("alice".to_string(), UserConfig::default());
    config
}

#[test]
fn what_leaves_system_lua_is_undone() {
    let root = TempDir::new().expect("root");
    let r = root.path();

    let first = apply_configuration(r, &config(), false);
    assert!(first.problems().is_empty(), "{:?}", first.problems());
    assert!(r.join("etc/hostname").exists());
    assert!(r.join("etc/X11/xorg.conf.d/00-keyboard.conf").exists());
    assert!(r.join("home/alice").is_dir());
    let state = read_applied_state(r);
    assert_eq!(state.users, vec!["alice".to_string()]);
    assert_eq!(state.groups, vec!["alice".to_string()]);

    // The same configuration again changes nothing.
    let again = apply_configuration(r, &config(), false);
    assert!(again.accounts.is_empty(), "{:?}", again.accounts);
    assert_eq!(again.settings.changed, Vec::<String>::new());
    assert_eq!(again.settings.removed, Vec::<String>::new());

    // Keyboard and user dropped.
    let mut smaller = config();
    smaller.system.keyboard = None;
    smaller.users.clear();
    let outcome = apply_configuration(r, &smaller, false);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(!r.join("etc/X11/xorg.conf.d/00-keyboard.conf").exists());
    assert!(r.join("etc/hostname").exists());
    assert_eq!(outcome.accounts.removed_users, vec!["alice".to_string()]);
    assert_eq!(outcome.accounts.removed_groups, vec!["alice".to_string()]);
    let passwd = fs::read_to_string(r.join("etc/passwd")).expect("passwd");
    assert!(!passwd.contains("alice"), "{passwd}");
    assert!(r.join("home/alice").is_dir(), "the home is kept");
    let state = read_applied_state(r);
    assert_eq!(state.users, Vec::<String>::new());
    assert_eq!(state.groups, Vec::<String>::new());
}

/// Nobody is locked out over SSH.
#[test]
fn ssh_passwords_go_only_when_a_key_works() {
    const FILE: &str = "etc/ssh/sshd_config.d/00-zoi-passwords.conf";
    let root = TempDir::new().expect("root");
    let r = root.path();
    fs::create_dir_all(r.join("etc/ssh")).expect("dir");
    fs::write(
        r.join("etc/ssh/sshd_config"),
        "Include /etc/ssh/sshd_config.d/*.conf\n"
    )
    .expect("sshd_config");
    let mut with = config();
    with.machine = Some(MachineConfig {
        ssh_passwords: Some(false),
        ..MachineConfig::default()
    });
    let outcome = apply_configuration(r, &with, false);
    assert!(!r.join(FILE).exists());
    assert!(
        outcome
            .settings
            .warnings
            .iter()
            .any(|w| w.contains("Passwords still work")),
        "{:?}",
        outcome.settings.warnings
    );

    // One from a time when a key worked goes too.
    fs::create_dir_all(r.join("etc/ssh/sshd_config.d")).expect("dir");
    fs::write(r.join(FILE), "PasswordAuthentication no\n").expect("write");
    let mut state = read_applied_state(r);
    state.managed.push(format!("/{FILE}"));
    write_applied_state(r, &state).expect("state");
    apply_configuration(r, &with, false);
    assert!(!r.join(FILE).exists());
}

#[test]
fn a_computer_that_does_not_sleep_can_again() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let mut with = config();
    with.machine = Some(MachineConfig {
        sleep: Some(false),
        ..MachineConfig::default()
    });
    let files = [
        "etc/systemd/sleep.conf.d/50-zoi.conf",
        "etc/systemd/logind.conf.d/50-zoi.conf"
    ];
    let outcome = apply_configuration(r, &with, false);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(files.iter().all(|file| r.join(file).exists()));
    apply_configuration(r, &config(), false);
    assert!(!files.iter().any(|file| r.join(file).exists()));
}

/// Whoever applies it may be logged in through Tailscale.
#[test]
fn tailscale_stays_on_when_its_block_is_gone() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let with = SystemConfig {
        tailscale: Some(TailscaleConfig {
            ssh_only: true,
            login_server: None
        }),
        ..SystemConfig::default()
    };
    let report = zoi_system::settings::apply_settings(r, &with, false);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(r.join("etc/zoi/tailscale.json").exists());
    assert!(r.join("etc/firewalld/zones/tailscale.xml").exists());
    for unit in ["tailscaled.service", "zoi-tailscale.service"] {
        assert_eq!(report.services.get(unit), Some(&true), "{unit}");
    }
    let state = AppliedState {
        config: Some(with),
        managed: report.managed,
        services: report.services,
        ..AppliedState::default()
    };
    write_applied_state(r, &state).expect("state");

    let outcome = apply_configuration(r, &SystemConfig::default(), true);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("stays on")),
        "{:?}",
        outcome.warnings
    );
    let changes = &outcome.service_changes;
    assert!(
        !changes.iter().any(|c| c.text.contains("tailscaled")),
        "{changes:?}"
    );
}

#[test]
fn accounts_created_by_hand_are_never_removed() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    fs::create_dir_all(r.join("etc")).expect("etc");
    fs::write(r.join("etc/passwd"), "bob:x:1500:1500::/home/bob:/bin/sh\n")
        .expect("passwd");
    let outcome = apply_configuration(r, &SystemConfig::default(), false);
    assert_eq!(outcome.accounts.removed_users, Vec::<String>::new());
    let passwd = fs::read_to_string(r.join("etc/passwd")).expect("passwd");
    assert!(passwd.contains("bob:"), "{passwd}");
}

#[test]
fn a_dry_run_reads_and_writes_only_the_root() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let outcome = apply_configuration(r, &config(), true);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(!r.join("etc/passwd").exists());
    assert!(!r.join("etc/hostname").exists());
    assert!(!r.join(zoi_system::apply::APPLIED_STATE).exists());
}

#[test]
fn desktop_is_reported_as_not_acted_on() {
    let root = TempDir::new().expect("root");
    let mut config = SystemConfig::default();
    config.system.desktop = Some("gnome".to_string());
    let outcome = apply_configuration(root.path(), &config, true);
    assert!(outcome.warnings.iter().any(|w| w.contains("desktop")));
}

/// When the accounts could not be applied, the old ones stay, and nothing
/// new is recorded as applied.
#[test]
fn a_failed_account_step_removes_nobody() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    apply_configuration(r, &config(), false);

    let mut renamed = config();
    renamed.users.clear();
    renamed.users.insert(
        "bob".to_string(),
        UserConfig {
            ssh_keys: Some(vec!["not a key".to_string()]),
            password_hash: Some("$y$bob".to_string()),
            ..UserConfig::default()
        }
    );
    let outcome = apply_configuration(r, &renamed, false);
    assert_eq!(outcome.problems().len(), 1, "{:?}", outcome.problems());
    assert_eq!(outcome.accounts.removed_users, Vec::<String>::new());
    let passwd = fs::read_to_string(r.join("etc/passwd")).expect("passwd");
    assert!(passwd.contains("alice:"), "{passwd}");
    let state = read_applied_state(r);
    assert_eq!(state.users, vec!["alice".to_string()]);
    let users = state.config.expect("a configuration").users;
    assert!(users.contains_key("alice") && !users.contains_key("bob"));

    // Once it works, alice goes.
    if let Some(bob) = renamed.users.get_mut("bob") {
        bob.ssh_keys = None;
    }
    let outcome = apply_configuration(r, &renamed, false);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert_eq!(outcome.accounts.removed_users, vec!["alice".to_string()]);
    let shadow = fs::read_to_string(r.join("etc/shadow")).expect("shadow");
    assert!(shadow.contains("bob:$y$bob:"), "{shadow}");
}

/// A password changed with `passwd` stays through the next apply.
#[test]
fn an_apply_does_not_put_a_password_back() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let mut config = config();
    if let Some(alice) = config.users.get_mut("alice") {
        alice.password_hash = Some("$y$first".to_string());
    }
    apply_configuration(r, &config, false);
    let path = r.join("etc/shadow");
    let shadow = fs::read_to_string(&path).expect("shadow");
    fs::write(&path, shadow.replace("$y$first", "$y$mine")).expect("passwd");

    let outcome = apply_configuration(r, &config, false);
    assert!(outcome.accounts.is_empty(), "{:?}", outcome.accounts);
    let shadow = fs::read_to_string(&path).expect("shadow");
    assert!(shadow.contains("alice:$y$mine:"), "{shadow}");
}

/// What holds password hashes is for root only.
#[cfg(unix)]
#[test]
fn records_with_password_hashes_are_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = TempDir::new().expect("root");
    let r = root.path();
    let mut config = config();
    config.source = Some("system({})".to_string());
    config.anyway = true;
    config.run = Some(zoi_system::config::RunOptions {
        offline: true,
        ..Default::default()
    });
    apply_configuration(r, &config, false);
    install_system_lua(r, &config, false).expect("system.lua");
    for file in [zoi_system::apply::APPLIED_STATE, "etc/zoi/system.lua"] {
        let mode = fs::metadata(r.join(file)).expect(file).permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }
    let recorded = read_applied_state(r).config.expect("a configuration");
    assert!(!recorded.anyway, "it is for one apply");
    assert_eq!(recorded.run, None, "it is for one apply");
}

/// Every user may be able to read them, and replacing a file keeps its
/// permissions.
#[test]
fn records_that_everybody_can_read_become_private() {
    use std::os::unix::fs::PermissionsExt as _;

    use zoi_system::apply::APPLIED_STATE;
    use zoi_system::generation::GenerationManager;

    let root = TempDir::new().expect("root");
    let r = root.path();
    let mode = |file: &str| {
        fs::metadata(r.join(file)).expect(file).permissions().mode() & 0o777
    };
    let open = |file: &str| {
        fs::set_permissions(r.join(file), fs::Permissions::from_mode(0o644))
            .expect(file);
    };
    let mut config = config();
    config.source = Some("system({})".to_string());
    apply_configuration(r, &config, false);
    install_system_lua(r, &config, false).expect("system.lua");
    open(APPLIED_STATE);
    // Reading it is enough.
    let _ = read_applied_state(r);
    assert_eq!(mode(APPLIED_STATE), 0o600);
    open(APPLIED_STATE);
    write_applied_state(r, &AppliedState::default()).expect("write");
    assert_eq!(mode(APPLIED_STATE), 0o600);

    // Also when it stays as it is.
    open("etc/zoi/system.lua");
    install_system_lua(r, &config, false).expect("the same");
    assert_eq!(mode("etc/zoi/system.lua"), 0o600);

    let store = r.join("generations");
    let old = GenerationManager::with_root(store.clone()).expect("store");
    old.record_generation(Vec::new(), Vec::new(), Some(&config))
        .expect("record");
    let files = ["generations/1/system.json", "generations/1/system.lua"];
    for file in files {
        open(file);
    }
    old.record_generation(Vec::new(), Vec::new(), Some(&config))
        .expect("the next one");
    for file in files {
        assert_eq!(mode(file), 0o600, "{file}");
        open(file);
    }
    GenerationManager::with_root(store).expect("store");
    for file in files {
        assert_eq!(mode(file), 0o600, "{file}");
    }
    // It has no password hashes, and everybody may list generations.
    assert_eq!(mode("generations/1/generation.json"), 0o644);
}

/// Records that Zoi enabled `docker.service` on the system under `root`.
fn docker_was_enabled(root: &std::path::Path) {
    let state = AppliedState {
        services: [("docker.service".to_string(), true)].into(),
        ..AppliedState::default()
    };
    write_applied_state(root, &state).expect("state");
}

/// A service whose package is gone has nothing left to disable.
#[test]
fn a_service_gone_with_its_package_is_done() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    docker_was_enabled(r);
    let outcome = apply_configuration(r, &SystemConfig::default(), false);
    assert!(outcome.problems().is_empty(), "{:?}", outcome.problems());
    assert!(read_applied_state(r).services.is_empty());
}

/// A service the user added to a distribution's may fail; the others not.
#[test]
fn only_optional_services_may_fail() {
    let failed = || ApplyOutcome {
        failed_services: vec![
            "mine.service".to_string(),
            "sshd.service".to_string(),
        ],
        ..ApplyOutcome::default()
    };
    let mut strict = failed();
    strict.excuse_services(&[]);
    assert_eq!(strict.warnings, [] as [std::string::String; 0]);
    let problems = strict.problems().join("\n");
    assert!(
        problems.contains("mine.service, sshd.service"),
        "{problems}"
    );

    let mut outcome = failed();
    outcome.excuse_services(&["mine.service".to_string()]);
    let problems = outcome.problems().join("\n");
    assert!(problems.contains("sshd.service"), "{problems}");
    assert!(!problems.contains("mine.service"), "{problems}");
    let warnings = outcome.warnings.join("\n");
    assert!(warnings.contains("mine.service"), "{warnings}");

    outcome.excuse_services(&["sshd.service".to_string()]);
    assert!(outcome.problems().is_empty(), "the build goes on");
}

/// Nothing is disabled when the services are invalid, so it is done later.
#[test]
fn a_service_that_was_not_undone_is_remembered() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    docker_was_enabled(r);
    let mut config = SystemConfig::default();
    config
        .services
        .insert("bad name".to_string(), ServiceConfig { enable: true });
    let outcome = apply_configuration(r, &config, false);
    assert_eq!(outcome.problems().len(), 1, "{:?}", outcome.problems());
    assert_eq!(
        read_applied_state(r).services.get("docker.service"),
        Some(&true)
    );
}

/// Makes the file at `path` unreadable, and says whether it is: root reads
/// everything.
#[cfg(unix)]
fn deny(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000))
        .expect("chmod");
    fs::read(path).is_err()
}

/// No record and one that only root can read are not the same.
#[cfg(unix)]
#[test]
fn a_record_that_cannot_be_read_is_not_a_missing_one() {
    use zoi_system::kernel::configured_boot;

    let root = TempDir::new().expect("root");
    let r = root.path();
    assert!(load_applied_state(r).expect("none is fine").is_none());
    let boot = configured_boot(r);
    assert!(!boot.denied && boot.problem.is_none(), "{boot:?}");

    let mut config = SystemConfig::default();
    config.system.kernel_params = Some("quiet".to_string());
    let state = AppliedState {
        config: Some(config),
        ..AppliedState::default()
    };
    write_applied_state(r, &state).expect("state");
    assert!(load_applied_state(r).expect("readable").is_some());
    assert!(configured_boot(r).cmdline.contains("quiet"));

    // Not even when there is a system.lua: it may not be what was applied.
    fs::create_dir_all(r.join("etc/zoi")).expect("dir");
    fs::write(r.join("etc/zoi/system.lua"), "system({})").expect("lua");
    if !deny(&r.join(zoi_system::apply::APPLIED_STATE)) {
        return; // running as root
    }
    let error = load_applied_state(r).expect_err("denied");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    let boot = configured_boot(r);
    assert!(boot.denied && boot.problem.is_some(), "{boot:?}");
    let outcome = apply_configuration(r, &SystemConfig::default(), true);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("needs root")),
        "{:?}",
        outcome.warnings
    );
}

/// Nor is a `system.lua` that only root can read.
#[cfg(unix)]
#[test]
fn a_system_lua_that_cannot_be_read_is_not_a_missing_one() {
    let root = TempDir::new().expect("root");
    let lua = root.path().join("etc/zoi/system.lua");
    fs::create_dir_all(lua.parent().expect("parent")).expect("dir");
    fs::write(&lua, "system({})").expect("lua");
    if !deny(&lua) {
        return; // running as root
    }
    let boot = zoi_system::kernel::configured_boot(root.path());
    assert!(boot.denied && boot.problem.is_some(), "{boot:?}");
}

/// Everything under `dir`: each path with its kind, mode, modification time
/// and content.
fn tree(dir: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(path) = left.pop() {
        let meta = fs::symlink_metadata(&path).expect("metadata");
        let mode = std::os::unix::fs::MetadataExt::mode(&meta);
        let content = if meta.is_dir() {
            for entry in fs::read_dir(&path).expect("directory") {
                left.push(entry.expect("entry").path());
            }
            String::new()
        } else if meta.is_symlink() {
            fs::read_link(&path).expect("link").display().to_string()
        } else {
            format!("{:?}", fs::read(&path).expect("file"))
        };
        found.push(format!(
            "{} {mode:?} {:?} {content}",
            path.display(),
            meta.modified().expect("time")
        ));
    }
    found.sort();
    found
}

/// A dry run over a system with an earlier configuration leaves every file
/// and directory as it is, and says what the apply then does.
#[test]
fn a_dry_run_changes_nothing_and_says_what_would() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    let key = format!("ssh-ed25519 AAAA{} alice", "C3NzaC1l".repeat(8));
    let mut old = config();
    old.system.network = Some("networkd".to_string());
    if let Some(alice) = old.users.get_mut("alice") {
        alice.ssh_keys = Some(vec![key.clone()]);
        alice.password_hash = Some("$y$secret".to_string());
    }
    apply_configuration(r, &old, false);
    docker_was_enabled_too(r);

    let mut new = SystemConfig::default();
    new.system.hostname = Some("tower".to_string());
    new.system.locale = Some("en_US.UTF-8".to_string());
    new.system.kernel_params = Some("quiet".to_string());
    new.users.insert(
        "bob".to_string(),
        UserConfig {
            ssh_keys: Some(vec![key]),
            password_hash: Some("$y$hidden".to_string()),
            ..UserConfig::default()
        }
    );
    new.services
        .insert("sshd.service".to_string(), ServiceConfig { enable: true });

    let before = tree(r);
    let outcome = apply_configuration(r, &new, true);
    assert_eq!(tree(r), before);

    let plan = outcome.plan();
    assert!(plan.problems.is_empty(), "{:?}", plan.problems);
    assert!(!plan.is_empty());
    let has = |section: &str, kind: Kind, text: &str| {
        let changes = plan.section(section);
        assert!(
            changes
                .iter()
                .any(|c| c.kind == kind && c.text.contains(text)),
            "{text}: {changes:?}"
        );
    };
    has(ACCOUNTS, Kind::Add, "user bob: UID ");
    has(ACCOUNTS, Kind::Add, "home directory /home/bob");
    has(ACCOUNTS, Kind::Change, "SSH keys of bob: 1");
    has(ACCOUNTS, Kind::Remove, "user alice (/home/alice is kept)");
    has(ACCOUNTS, Kind::Remove, "SSH keys of alice");
    has(ACCOUNTS, Kind::Remove, "group alice");
    has(SETTINGS, Kind::Change, "/etc/hostname");
    has(SETTINGS, Kind::Add, "/etc/locale.conf");
    has(SETTINGS, Kind::Remove, "00-keyboard.conf");
    has(SETTINGS, Kind::Remove, "20-wired.network");
    has(SERVICES, Kind::Change, "sshd.service");
    has(BOOT, Kind::Change, "quiet");
    let hostname = plan
        .section(SETTINGS)
        .iter()
        .find(|c| c.text == "/etc/hostname")
        .expect("hostname");
    assert_eq!(hostname.lines, ["- box", "+ tower"]);
    // A unit that is gone has nothing to disable.
    assert!(!format!("{plan:?}").contains("docker"));
    assert!(!format!("{plan:?}").contains("$y$"), "{plan:?}");

    // What was said is what happens.
    let applied = apply_configuration(r, &new, false);
    assert_eq!(
        applied.accounts.created_users,
        outcome.accounts.created_users
    );
    assert_eq!(
        applied.accounts.removed_users,
        outcome.accounts.removed_users
    );
    assert_eq!(
        applied.accounts.created_homes,
        outcome.accounts.created_homes
    );
    assert_eq!(applied.settings.changed, outcome.settings.changed);
    assert_eq!(applied.settings.removed, outcome.settings.removed);
}

/// Adds `docker.service` to the services Zoi enabled under `root`.
fn docker_was_enabled_too(root: &std::path::Path) {
    let mut state = read_applied_state(root);
    state.services.insert("docker.service".to_string(), true);
    write_applied_state(root, &state).expect("state");
}

/// Once a configuration is applied, a dry run of it finds nothing to do.
#[test]
fn a_dry_run_of_what_was_applied_is_empty() {
    let root = TempDir::new().expect("root");
    let r = root.path();
    apply_configuration(r, &config(), false);
    let before = tree(r);
    let plan = apply_configuration(r, &config(), true).plan();
    assert!(plan.is_empty(), "{plan:?}");
    assert_eq!(tree(r), before);
}

/// Why a generation has no configuration to compare with is said.
#[test]
fn a_generation_without_a_configuration_says_so() {
    use zoi_system::generation::GenerationManager;

    let root = TempDir::new().expect("root");
    let generations = GenerationManager::with_root(root.path().to_path_buf())
        .expect("generations");
    let old = generations.create_generation(Vec::new()).expect("old");
    let new = generations
        .record_generation(Vec::new(), Vec::new(), Some(&config()))
        .expect("new");
    let error = |id: u32| {
        generations
            .read_config(id)
            .expect_err("no configuration")
            .to_string()
    };
    assert!(error(old).contains("no saved configuration"));
    assert!(error(99).contains("does not exist"));
    let saved = generations.read_config(new).expect("saved");
    assert_eq!(saved.system.hostname.as_deref(), Some("box"));

    fs::write(root.path().join(new.to_string()).join("system.json"), "{")
        .expect("damage");
    assert!(error(new).contains("damaged"));
}

/// Accounts that cannot be made are a problem of the dry run too.
#[test]
fn a_dry_run_reports_what_cannot_be_applied() {
    let root = TempDir::new().expect("root");
    let mut config = config();
    if let Some(alice) = config.users.get_mut("alice") {
        alice.password_hash = Some("plain text".to_string());
    }
    let plan = apply_configuration(root.path(), &config, true).plan();
    assert_eq!(plan.problems.len(), 1, "{:?}", plan.problems);
    assert!(!format!("{plan:?}").contains("plain text"));
    assert_eq!(tree(root.path()).len(), 1, "only the root itself");
}
