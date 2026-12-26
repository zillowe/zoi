//! Regression tests for what `zoi update` does around an upgrade (install
//! reasons, dependent links, split packages, cleaning up old versions), for
//! `zoi rollback`, `zoi mark` and `zoi files` working from the installed
//! package, for the system scope's own lockfile, and for `zoi doctor`'s
//! dependent-link check.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{local, pin, resolve, rollback, transaction, types};

mod common;

fn isolate(ctx: &mut common::TestContextGuard, root: &Path) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("XDG_DATA_HOME", root.join(".local/share"));
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    ctx.set_env_var("XDG_CONFIG_HOME", root.join(".config"));
    ctx.set_env_var("XDG_CACHE_HOME", root.join(".cache"));
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
    ctx.set_current_dir(root);
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    common::TestContextGuard::set_offline(true);
}

fn manifest(
    name: &str,
    sub_package: Option<&str>,
    version: &str,
    revision: &str
) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: revision.to_string(),
        sub_package: sub_package.map(ToString::to_string),
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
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
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec![],
        file_digests: None,
        signature_verified: false,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

fn package_dir(name: &str) -> std::path::PathBuf {
    local::get_package_dir(types::Scope::User, "local", "core", name)
        .expect("package dir")
}

fn installed(name: &str) -> Vec<types::InstallManifest> {
    let request = resolve::parse_source_string(name).expect("request");
    local::find_installed_manifests_matching(&request, types::Scope::User)
        .expect("installed")
}

/// A user who declines the install of a package's replacement keeps the
/// package.
#[test]
fn a_package_stays_until_its_replacement_is_installed() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let old = manifest("old-name", None, "1.0.0", "1");
    local::write_manifest(&old).expect("write");
    let replacement = types::Package {
        name: "new-name".to_string(),
        repo: "core".to_string(),
        ..Default::default()
    };
    let replaced = zoi::cmd::update::finish_replacement(
        &old,
        &replacement,
        None,
        true,
        true,
        None
    )
    .expect("a declined install is not an error");
    assert!(!replaced);
    assert_eq!(installed("old-name").len(), 1);
}

/// `--force` downloads an archive again, but the cached one is the only
/// copy when that is not possible.
#[test]
fn a_forced_install_keeps_the_cached_archive_it_cannot_replace() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
    fs::create_dir_all(&cache).expect("mkdir");
    let archive = cache.join("tool-1.0.0-1-test.zpa");
    fs::write(&archive, "archive").expect("write");

    let node = zoi_install::resolver::InstallNode {
        pkg: types::Package {
            name: "tool".to_string(),
            repo: "core".to_string(),
            ..Default::default()
        },
        version: "1.0.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: types::InstallReason::Direct,
        source: "tool".to_string(),
        registry_handle: "local".to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    };
    let details = zoi_install::plan::PrebuiltDetails {
        info: types::PrebuiltInfo {
            final_url: "https://example.invalid/tool-1.0.0-1-test.zpa"
                .to_string(),
            pgp_url: None,
            hash_url: None,
            size_url: None,
            files_url: None,
            mirror_urls: vec![]
        },
        download_size: 7,
        installed_size: 7
    };
    let (path, _) = zoi_install::installer::download_and_cache_archive(
        &node, &details, None, false, true
    )
    .expect("the cached archive is used");
    assert_eq!(path.file_name(), archive.file_name());
    assert_eq!(fs::read_to_string(&archive).expect("read"), "archive");
}

#[test]
fn cleanup_considers_every_build_and_honours_rollback_false() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    // Builds whose version does not start with a digit were never cleaned
    // up.
    local::write_manifest(&manifest("nightly-tool", None, "nightly", "1"))
        .expect("write");
    local::write_manifest(&manifest("nightly-tool", None, "nightly", "2"))
        .expect("write");
    // A recipe with `rollback = false` keeps no previous version.
    zoi::cmd::update::cleanup_old_versions(
        "nightly-tool",
        types::Scope::User,
        "core",
        "local",
        Some(false)
    )
    .expect("cleanup");
    assert!(!package_dir("nightly-tool").join("nightly-1").exists());
    assert!(package_dir("nightly-tool").join("nightly-2").exists());

    // Otherwise the newest three are kept.
    for version in ["1.0.0", "1.1.0", "1.2.0", "1.10.0"] {
        local::write_manifest(&manifest("kept", None, version, "1"))
            .expect("write");
    }
    zoi::cmd::update::cleanup_old_versions(
        "kept",
        types::Scope::User,
        "core",
        "local",
        None
    )
    .expect("cleanup");
    let dir = package_dir("kept");
    assert!(!dir.join("1.0.0-1").exists());
    for version in ["1.1.0-1", "1.2.0-1", "1.10.0-1"] {
        assert!(dir.join(version).exists(), "{version} is kept");
    }
}

/// After a downgrade the active build can be older than all that are kept.
#[test]
fn cleanup_keeps_the_active_build() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    for version in ["2.0.0", "3.0.0", "4.0.0", "1.1.0"] {
        local::write_manifest(&manifest("back", None, version, "1"))
            .expect("write");
    }
    for rollback in [None, Some(false)] {
        zoi::cmd::update::cleanup_old_versions(
            "back",
            types::Scope::User,
            "core",
            "local",
            rollback
        )
        .expect("cleanup");
        assert!(package_dir("back").join("1.1.0-1").exists());
    }
}

#[test]
fn cleanup_keeps_builds_other_sub_packages_still_use() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&manifest("split", Some("libs"), "1.0.0", "1"))
        .expect("write");
    local::write_manifest(&manifest("split", Some("bin"), "1.0.0", "1"))
        .expect("write");
    local::write_manifest(&manifest("split", Some("bin"), "2.0.0", "1"))
        .expect("write");

    let cleanup = || {
        zoi::cmd::update::cleanup_old_versions(
            "split",
            types::Scope::User,
            "core",
            "local",
            Some(false)
        )
        .expect("cleanup");
    };
    cleanup();
    assert!(
        package_dir("split").join("1.0.0-1").exists(),
        "split:libs is still installed there"
    );

    local::write_manifest(&manifest("split", Some("libs"), "2.0.0", "1"))
        .expect("write");
    cleanup();
    assert!(!package_dir("split").join("1.0.0-1").exists());
    assert!(package_dir("split").join("2.0.0-1").exists());
}

#[test]
fn split_package_upgrades_take_their_installed_siblings() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let bin = manifest("multi", Some("bin"), "1.0.0", "1");
    for sub in ["bin", "libs", "docs"] {
        local::write_manifest(&manifest("multi", Some(sub), "1.0.0", "1"))
            .expect("write");
    }
    let new_pkg = types::Package {
        name: "multi".to_string(),
        repo: "core".to_string(),
        revision: "1".to_string(),
        // `docs` is no longer built.
        sub_packages: Some(vec!["bin".to_string(), "libs".to_string()]),
        ..Default::default()
    };

    let targets = zoi::cmd::update::upgrade_targets(&bin, &new_pkg, "2.0.0")
        .expect("targets");
    let mut subs: Vec<Option<String>> =
        targets.iter().map(|t| t.sub_package.clone()).collect();
    subs.sort();
    assert_eq!(
        subs,
        vec![Some("bin".to_string()), Some("libs".to_string())]
    );
    assert_eq!(
        targets.first().and_then(|t| t.sub_package.as_deref()),
        Some("bin"),
        "the requested sub-package comes first"
    );
}

/// `zoi update name:sub` (which installing another sub-package runs for its
/// older siblings) said the sub-package was not installed.
#[test]
fn updating_a_split_package_finds_its_installed_sub_packages() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    for sub in ["libs", "docs"] {
        local::write_manifest(&manifest("multi", Some(sub), "1.0.0", "1"))
            .expect("write");
    }
    let new_pkg = types::Package {
        name: "multi".to_string(),
        repo: "core".to_string(),
        revision: "2".to_string(),
        sub_packages: Some(vec![
            "main".to_string(),
            "libs".to_string(),
            "docs".to_string(),
        ]),
        ..Default::default()
    };
    let found = |sub: Option<&str>, handle: &str| -> Vec<Option<String>> {
        zoi::cmd::update::installed_to_update(
            sub,
            &new_pkg,
            handle,
            types::Scope::User
        )
        .expect("installed")
        .into_iter()
        .map(|m| m.sub_package)
        .collect()
    };

    assert_eq!(found(Some("libs"), "local"), [Some("libs".to_string())]);
    assert_eq!(found(Some("main"), "local"), Vec::<Option<String>>::new());
    assert_eq!(found(Some("libs"), "other"), Vec::<Option<String>>::new());
    // Without a sub-package: the default one, or else an installed one.
    assert_eq!(found(None, "local"), [Some("docs".to_string())]);
    local::write_manifest(&manifest("multi", Some("main"), "1.0.0", "1"))
        .expect("write");
    assert_eq!(found(None, "local"), [Some("main".to_string())]);
}

#[test]
fn upgrades_keep_the_install_reason() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let mut old = manifest("dep", None, "1.0.0", "1");
    old.reason = types::InstallReason::Dependency {
        parent: "#local@core/app@1.0.0".to_string()
    };
    local::write_manifest(&old).expect("write");
    // The installer records the new build as a direct install.
    let mut new = manifest("dep", None, "2.0.0", "1");
    local::write_manifest(&new).expect("write");

    zoi::cmd::update::keep_install_reason(&old, &mut new);

    assert_eq!(new.reason, old.reason);
    let on_disk = installed("dep");
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk.first().map(|m| &m.reason), Some(&old.reason));
    assert_eq!(on_disk.first().map(|m| m.version.as_str()), Some("2.0.0"));
}

#[test]
fn upgrades_drop_the_old_builds_dependent_links() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&manifest("shared", None, "1.0.0", "1"))
        .expect("write");
    let shared = package_dir("shared");
    for id in [
        "#local@core/app@1.0.0",
        "#local@core/app@2.0.0",
        "#local@core/other@1.0.0"
    ] {
        local::add_dependent(&shared, id).expect("link");
    }
    let mut old = manifest("app", None, "1.0.0", "1");
    old.installed_dependencies =
        vec!["zoi:#local@core/shared@1.0.0".to_string()];
    let new = manifest("app", None, "2.0.0", "1");

    // A new revision of the same version has the same link: it stays.
    let mut same_version = new.clone();
    same_version.revision = "2".to_string();
    let mut old_revision = old.clone();
    old_revision.version = "2.0.0".to_string();
    zoi::cmd::update::unlink_old_build(&old_revision, &same_version);
    assert_eq!(local::get_dependents(&shared).expect("dependents").len(), 3);

    zoi::cmd::update::unlink_old_build(&old, &new);

    let mut dependents = local::get_dependents(&shared).expect("dependents");
    dependents.sort();
    assert_eq!(
        dependents,
        vec![
            "#local@core/app@2.0.0".to_string(),
            "#local@core/other@1.0.0".to_string()
        ]
    );
}

#[test]
fn pins_match_the_package_name_in_any_case() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    pin::write_pinned_packages(&[pin::PinnedPackage {
        source: "Tool".to_string(),
        version: "1.0.0".to_string(),
        kind: pin::LockKind::Keep
    }])
    .expect("pin");
    assert!(pin::is_pinned("tool").expect("pins"));
    assert!(!pin::is_pinned("other").expect("pins"));
}

/// Writes a stored version (manifest + `package.pkg.lua` snapshot) and makes
/// it the active one.
fn stage(m: &types::InstallManifest, root: &Path) {
    local::write_manifest(m).expect("write");
    let source = root.join(format!("{}-{}.pkg.lua", m.name, m.version));
    fs::write(
        &source,
        format!(
            r#"metadata({{
  name = "{}",
  repo = "{}",
  version = "{}",
  description = "test",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
}})

function uninstall(_args)
end
"#,
            m.name, m.repo, m.version
        )
    )
    .expect("write recipe");
    local::persist_package_source(m, &source).expect("persist");
}

#[test]
fn rollback_is_recorded_and_keeps_the_configuration() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let backup = Some(vec!["${pkgstore}/config.toml".to_string()]);
    let mut v1 = manifest("conf-pkg", None, "1.0.0", "1");
    v1.backup.clone_from(&backup);
    v1.installed_files = vec!["${pkgstore}/config.toml".to_string()];
    let mut v2 = manifest("conf-pkg", None, "2.0.0", "1");
    v2.backup = backup;
    v2.installed_files = vec!["${pkgstore}/config.toml".to_string()];
    stage(&v1, &root);
    stage(&v2, &root);
    let dir = package_dir("conf-pkg");
    fs::write(dir.join("1.0.0-1/config.toml"), "default").expect("write");
    fs::write(dir.join("2.0.0-1/config.toml"), "edited").expect("write");

    rollback::run_installed(&v2, true).expect("rollback");

    assert_eq!(
        installed("conf-pkg").first().map(|m| m.version.clone()),
        Some("1.0.0".to_string())
    );
    assert_eq!(
        fs::read_to_string(dir.join("1.0.0-1/config.toml")).expect("read"),
        "edited",
        "the configuration saved when 2.0.0 was removed is restored"
    );
    assert!(!dir.join("config.toml.zoisave").exists());

    // Recorded, so `zoi transaction undo` can return to 2.0.0.
    let id = transaction::get_last_transaction_id()
        .expect("transactions")
        .expect("the rollback is a transaction");
    let recorded = transaction::read_transaction(&id).expect("read");
    let [
        types::TransactionOperation::Upgrade {
            old_manifest,
            new_manifest
        }
    ] = recorded.operations.as_slice()
    else {
        panic!("one upgrade operation: {:?}", recorded.operations);
    };
    assert_eq!(old_manifest.version, "2.0.0");
    assert_eq!(new_manifest.version, "1.0.0");
}

#[test]
fn rollback_by_name_never_picks_a_scope_on_its_own() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&manifest("both", None, "1.0.0", "1"))
        .expect("write");
    let mut system = manifest("both", None, "1.0.0", "1");
    system.scope = types::Scope::System;
    local::write_manifest(&system).expect("write");

    let err = rollback::run("both", true).expect_err("ambiguous");
    assert!(err.to_string().contains("Ambiguous"), "{err}");

    // Nor do the commands, which can be told.
    let err = zoi::cmd::rollback::run("both", None, true, None)
        .expect_err("ambiguous");
    assert!(err.to_string().contains("--scope"), "{err}");
    let err = zoi::cmd::rollback::run(
        "both",
        Some(types::Scope::Project),
        true,
        None
    )
    .expect_err("not there");
    assert!(err.to_string().contains("project scope"), "{err}");
}

#[test]
fn scope_picks_one_of_two_installed_copies() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&manifest("both", None, "1.0.0", "1"))
        .expect("write");
    let mut system = manifest("both", None, "2.0.0", "1");
    system.scope = types::Scope::System;
    local::write_manifest(&system).expect("write");
    let user = Some(types::Scope::User);

    let names = ["both".to_string()];
    zoi::cmd::mark::run(&names, true, false, user).expect("mark");
    let reasons: Vec<bool> = [types::Scope::User, types::Scope::System]
        .into_iter()
        .flat_map(|scope| {
            local::get_installed_manifests_in_scope(scope).expect("installed")
        })
        .map(|m| matches!(m.reason, types::InstallReason::Direct))
        .collect();
    assert_eq!(reasons, [false, true], "only the user's was marked");

    for run in [zoi::cmd::files::run, zoi::cmd::why::run] {
        run("both", user).expect("the user's");
        run("both", Some(types::Scope::Project)).expect_err("not there");
    }

    // Which version to keep cannot be told from two.
    let pin = |scope| {
        zoi::cmd::pin::run_lock(
            "both",
            &zoi::cmd::pin::LockRequest {
                scope,
                ..Default::default()
            },
            true
        )
    };
    let error = pin(None).expect_err("two versions").to_string();
    assert!(error.contains("--scope"), "{error}");
    // No registry has the package, so pinning it ends there.
    let error = pin(user).expect_err("no recipe").to_string();
    assert!(!error.contains("--scope"), "{error}");
}

#[test]
fn mark_and_files_work_without_a_registry_recipe() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let mut gone = manifest("gone", None, "1.0.0", "1");
    gone.installed_files = vec!["${pkgstore}/bin/gone".to_string()];
    local::write_manifest(&gone).expect("write");

    zoi::cmd::files::run("gone", None).expect("files of an installed package");
    zoi::cmd::files::run("absent", None).expect_err("not installed");

    zoi::cmd::mark::run(&["gone".to_string()], true, false, None)
        .expect("mark");
    assert!(matches!(
        installed("gone").first().map(|m| &m.reason),
        Some(types::InstallReason::Dependency { .. })
    ));
    let conn = zoi_db::open_connection("local").expect("db");
    let (version, reason): (String, String) = conn
        .query_row(
            "SELECT version, reason FROM packages WHERE name = 'gone'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?))
        )
        .expect("a database row");
    assert_eq!(version, "1.0.0", "the installed version, not a registry's");
    assert!(reason.starts_with("dependency"), "{reason}");
}

#[test]
fn system_packages_have_their_own_lockfile() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let user_lock = zoi_core::utils::get_user_state_dir()
        .expect("state dir")
        .join("pkgs/zoi.lock");
    let system_lock =
        zoi_core::utils::get_system_data_dir().join("pkgs/zoi.lock");

    // An older Zoi recorded a system package in the user's lockfile.
    let mut system = manifest("sys-tool", None, "1.0.0", "1");
    system.scope = types::Scope::System;
    local::write_manifest(&system).expect("write");
    let mut legacy = system.clone().into_package();
    legacy.scope = types::Scope::User;
    zoi_core::recorder::record_package(
        &legacy,
        &types::InstallReason::Direct,
        &[],
        "local",
        "official",
        &[],
        &[],
        None,
        "",
        None
    )
    .expect("record");
    assert!(user_lock.exists());
    assert!(!system_lock.exists());

    // It is still found, and moves to the system lockfile.
    zoi_core::recorder::update_package_reason(
        &system,
        &types::InstallReason::Dependency {
            parent: "manual".to_string()
        }
    )
    .expect("found through the user lockfile");
    let system_content = fs::read_to_string(&system_lock).expect("system");
    assert!(
        system_content.contains("@core/sys-tool"),
        "{system_content}"
    );
    assert!(
        system_content.contains("\"dependency\""),
        "{system_content}"
    );
    let user_content = fs::read_to_string(&user_lock).expect("user");
    assert!(!user_content.contains("@core/sys-tool"), "{user_content}");

    // A user package is recorded apart from it.
    let user_pkg = manifest("user-tool", None, "1.0.0", "1").into_package();
    zoi_core::recorder::record_package(
        &user_pkg,
        &types::InstallReason::Direct,
        &[],
        "local",
        "official",
        &[],
        &[],
        None,
        "",
        None
    )
    .expect("record");
    let recorded = zoi_core::recorder::get_recorded_packages().expect("read");
    let names: Vec<&str> = recorded.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names.iter().filter(|n| **n == "sys-tool").count(),
        1,
        "{names:?}"
    );
    assert!(names.contains(&"user-tool"), "{names:?}");
    assert!(
        !fs::read_to_string(&system_lock)
            .expect("system")
            .contains("user-tool")
    );
}

/// Records `m` in the lockfile of its scope.
fn record(m: &types::InstallManifest) {
    zoi_core::recorder::record_package(
        &m.clone().into_package(),
        &m.reason,
        &[],
        &m.registry_handle,
        &m.repo_type,
        &[],
        &[],
        None,
        "",
        None
    )
    .expect("record");
}

/// The names of all recorded packages, sorted.
fn recorded_names() -> Vec<String> {
    let mut names: Vec<String> = zoi_core::recorder::get_recorded_packages()
        .expect("read")
        .into_iter()
        .map(|detail| detail.name)
        .collect();
    names.sort();
    names
}

/// The changes of a batch are written once, at its end, and to what the
/// lockfile holds by then: another process may have written it meanwhile.
#[test]
fn a_batch_writes_the_lockfile_once_at_its_end() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());
    let lock = zoi_core::utils::get_user_state_dir()
        .expect("state dir")
        .join("pkgs/zoi.lock");
    let gone = manifest("gone", None, "1.0.0", "1");
    let other = manifest("other", None, "1.0.0", "1");
    record(&other);
    let with_other = fs::read_to_string(&lock).expect("lockfile");
    zoi_core::recorder::remove_package_from_record(&other).expect("remove");
    record(&gone);
    let before = fs::read_to_string(&lock).expect("lockfile");

    let outer = zoi_core::recorder::Batch::open();
    let inner = zoi_core::recorder::Batch::open();
    let mut system = manifest("system", None, "1.0.0", "1");
    system.scope = types::Scope::System;
    for m in [&manifest("first", None, "1.0.0", "1"), &system] {
        record(m);
    }
    zoi_core::recorder::remove_package_from_record(&gone).expect("remove");
    assert_eq!(fs::read_to_string(&lock).expect("lockfile"), before);
    assert_eq!(recorded_names(), ["first", "system"], "reads see them");

    fs::write(&lock, with_other).expect("another process");
    drop(inner);
    assert_eq!(recorded_names(), ["first", "other", "system"]);
    let system_lock =
        zoi_core::utils::get_system_data_dir().join("pkgs/zoi.lock");
    let text = fs::read_to_string(&system_lock).expect("system lockfile");
    assert!(text.contains("@core/system"), "{text}");
    drop(outer);

    // Without a batch, a change is written at once.
    record(&manifest("last", None, "1.0.0", "1"));
    let text = fs::read_to_string(&lock).expect("lockfile");
    assert!(text.contains("@core/last"), "{text}");
}

#[test]
fn doctor_keeps_dependent_links_uninstall_would_match() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&manifest("shared", None, "1.0.0", "1"))
        .expect("write");
    let mut app = manifest("App", None, "1.0.0", "1");
    app.repo = "Core".to_string();
    local::write_manifest(&app).expect("write");
    local::write_manifest(&manifest("split", Some("dev"), "1.0.0", "1"))
        .expect("write");

    let shared = package_dir("shared");
    for id in [
        // Legacy link without a version.
        "#local@core/app",
        // Other casing than the manifest.
        "#local@core/app@1.0.0",
        // Install-graph link without the sub-package.
        "#local@core/split@1.0.0",
        "#local@core/split:dev@1.0.0",
        // Ghosts.
        "#local@core/gone@1.0.0",
        "#local@core/app@0.9.0",
        "#local@core/split:docs@1.0.0"
    ] {
        local::add_dependent(&shared, id).expect("link");
    }

    let mut ghosts: Vec<String> =
        zoi_package::doctor_system::check_ghost_dependents()
            .expect("check")
            .into_iter()
            .map(|(_, id)| id)
            .collect();
    ghosts.sort();
    assert_eq!(
        ghosts,
        vec![
            "#local@core/app@0.9.0".to_string(),
            "#local@core/gone@1.0.0".to_string(),
            "#local@core/split:docs@1.0.0".to_string()
        ]
    );
}
