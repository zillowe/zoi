//! Integration tests for package uninstallation logic.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi::pkg::{local, plugin, resolve, types, uninstall};

mod common;

fn sample_manifest(name: &str, repo: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: repo.to_string(),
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
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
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

fn sample_manifest_in_scope(
    name: &str,
    repo: &str,
    scope: types::Scope
) -> types::InstallManifest {
    let mut manifest = sample_manifest(name, repo);
    manifest.scope = scope;
    manifest
}

fn sample_manifest_version(
    name: &str,
    repo: &str,
    version: &str
) -> types::InstallManifest {
    let mut manifest = sample_manifest(name, repo);
    manifest.version = version.to_string();
    manifest
}

/// Installs a versioned package directly into the store (manifest + stored
/// source), mimicking a previous install without a registry.
fn stage_stored_version(name: &str, repo: &str, version: &str, root: &Path) {
    let manifest = sample_manifest_version(name, repo, version);
    local::write_manifest(&manifest).expect("unwrap failed");
    let source = root.join(format!("{name}-{version}.pkg.lua"));
    write_package_source(&source, name, repo, version, None);
    local::persist_package_source(&manifest, &source).expect("unwrap failed");
}

fn active_version(name: &str) -> String {
    let request = resolve::parse_source_string(name).expect("unwrap failed");
    local::find_installed_manifests_matching(&request, types::Scope::User)
        .expect("unwrap failed")
        .first()
        .expect("package should be installed")
        .version
        .clone()
}

fn write_package_source(
    path: &Path,
    name: &str,
    repo: &str,
    version: &str,
    uninstall_target: Option<&str>
) {
    let uninstall_ops = uninstall_target.map_or_else(
        || "local __ZoiUninstallOperations = {}".to_string(),
        |target| {
            format!(
                r#"__ZoiUninstallOperations = {{
  {{ op = "zrm", path = "{target}" }},
}}"#
            )
        }
    );

    fs::write(
        path,
        format!(
            r#"metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "{version}",
  description = "test",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
}})

{uninstall_ops}

function uninstall(_args)
end
"#
        )
    )
    .expect("unwrap failed");
}

#[test]
fn test_uninstall_uses_stored_package_source_over_registry_drift() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    let db_root = root.join("db");
    ctx.set_env_var("HOME", &root);
    ctx.set_env_var("ZOI_DB_DIR", &db_root);
    common::TestContextGuard::set_sysroot(root.clone());

    let manifest = sample_manifest("test-pkg", "core");
    local::write_manifest(&manifest).expect("unwrap failed");

    // `${usrhome}` is the home directory inside the sysroot.
    let home = zoi_core::utils::get_target_user_home().expect("home");
    fs::create_dir_all(&home).expect("home");
    let stored_hit = home.join("stored-hit");
    let db_hit = home.join("db-hit");
    fs::write(&stored_hit, "stored").expect("unwrap failed");
    fs::write(&db_hit, "db").expect("unwrap failed");

    let stored_source = root.join("stored.pkg.lua");
    write_package_source(
        &stored_source,
        "test-pkg",
        "core",
        "1.0.0",
        Some("${usrhome}/stored-hit")
    );
    local::persist_package_source(&manifest, &stored_source)
        .expect("unwrap failed");

    let db_pkg_dir = db_root.join("local").join("core").join("test-pkg");
    fs::create_dir_all(&db_pkg_dir).expect("unwrap failed");
    write_package_source(
        &db_pkg_dir.join("test-pkg.pkg.lua"),
        "test-pkg",
        "core",
        "1.0.0",
        Some("${usrhome}/db-hit")
    );

    uninstall::run("test-pkg", Some(types::Scope::User), true, false, false)
        .expect("unwrap failed");

    assert!(
        !stored_hit.exists(),
        "stored uninstall script should have been used"
    );
    assert!(
        db_hit.exists(),
        "registry drift script should not be consulted when a stored source \
         exists"
    );
}

#[test]
fn test_uninstall_requires_explicit_source_for_ambiguous_name_matches() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    local::write_manifest(&sample_manifest("shared", "core"))
        .expect("unwrap failed");
    local::write_manifest(&sample_manifest("shared", "extra"))
        .expect("unwrap failed");

    let err =
        uninstall::run("shared", Some(types::Scope::User), true, false, false)
            .expect_err("unwrap_err failed");
    assert!(err.to_string().contains("ambiguous"));
}

#[test]
fn test_uninstall_explicit_source_removes_only_matching_install() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let core_manifest = sample_manifest("shared", "core");
    let extra_manifest = sample_manifest("shared", "extra");
    local::write_manifest(&core_manifest).expect("unwrap failed");
    local::write_manifest(&extra_manifest).expect("unwrap failed");

    let core_source = root.join("core.pkg.lua");
    write_package_source(&core_source, "shared", "core", "1.0.0", None);
    local::persist_package_source(&core_manifest, &core_source)
        .expect("unwrap failed");

    let extra_source = root.join("extra.pkg.lua");
    write_package_source(&extra_source, "shared", "extra", "1.0.0", None);
    local::persist_package_source(&extra_manifest, &extra_source)
        .expect("unwrap failed");

    uninstall::run(
        "#local@extra/shared@1.0.0",
        Some(types::Scope::User),
        true,
        false,
        false
    )
    .expect("unwrap failed");

    let core_request = resolve::parse_source_string("#local@core/shared@1.0.0")
        .expect("unwrap failed");
    let extra_request =
        resolve::parse_source_string("#local@extra/shared@1.0.0")
            .expect("unwrap failed");

    assert_eq!(
        local::find_installed_manifests_matching(
            &core_request,
            types::Scope::User
        )
        .expect("unwrap failed")
        .len(),
        1
    );
    assert!(
        local::find_installed_manifests_matching(
            &extra_request,
            types::Scope::User
        )
        .expect("unwrap failed")
        .is_empty()
    );
}

#[test]
fn test_uninstall_versioned_active_rolls_back_to_previous_stored_version() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("rollback-pkg", "core", "1.1.0", &root);
    stage_stored_version("rollback-pkg", "core", "1.2.0", &root);
    assert_eq!(active_version("rollback-pkg"), "1.2.0");

    let removed = uninstall::run(
        "rollback-pkg@1.2.0",
        Some(types::Scope::User),
        true,
        false,
        false
    )
    .expect("unwrap failed");
    assert_eq!(removed.version, "1.2.0");

    // The previous stored version is activated like a rollback.
    assert_eq!(active_version("rollback-pkg"), "1.1.0");
    let old_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "rollback-pkg",
        "1.2.0-1"
    )
    .expect("unwrap failed");
    assert!(
        !old_dir.exists(),
        "removed version directory should be gone"
    );
}

#[test]
fn test_uninstall_versioned_last_version_removes_package_completely() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("lastver-pkg", "core", "1.2.0", &root);

    uninstall::run(
        "lastver-pkg@1.2.0",
        Some(types::Scope::User),
        true,
        false,
        false
    )
    .expect("unwrap failed");

    assert!(
        local::is_package_installed(
            "lastver-pkg",
            None,
            None,
            types::Scope::User
        )
        .expect("unwrap failed")
        .is_none()
    );
}

#[test]
fn test_uninstall_non_active_version_keeps_active_install() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("multi-pkg", "core", "1.1.0", &root);
    stage_stored_version("multi-pkg", "core", "1.2.0", &root);

    let removed = uninstall::run(
        "multi-pkg@1.1.0",
        Some(types::Scope::User),
        true,
        false,
        false
    )
    .expect("unwrap failed");
    assert_eq!(removed.version, "1.1.0");

    // The active install is untouched.
    assert_eq!(active_version("multi-pkg"), "1.2.0");
    let old_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "multi-pkg",
        "1.1.0-1"
    )
    .expect("unwrap failed");
    assert!(
        !old_dir.exists(),
        "removed version directory should be gone"
    );
}

#[test]
fn test_uninstall_unknown_version_errors() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("pinned-pkg", "core", "1.2.0", &root);

    let err = uninstall::run(
        "pinned-pkg@9.9.9",
        Some(types::Scope::User),
        true,
        false,
        false
    )
    .expect_err("unwrap_err failed");
    assert!(err.to_string().contains("9.9.9"));
    // The installed version survives the failed removal.
    assert_eq!(active_version("pinned-pkg"), "1.2.0");
}

#[test]
fn test_cmd_uninstall_pinned_active_version_rolls_back() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("cli-rollback-pkg", "core", "1.1.0", &root);
    stage_stored_version("cli-rollback-pkg", "core", "1.2.0", &root);

    let plugin_manager = plugin::PluginManager::new().expect("unwrap failed");
    cmd::uninstall::run(
        &[String::from("cli-rollback-pkg@1.2.0")],
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        Some(&plugin_manager),
        false,
        false,
        false
    )
    .expect("unwrap failed");

    assert_eq!(active_version("cli-rollback-pkg"), "1.1.0");
}

#[test]
fn test_cmd_uninstall_respects_scope_override_when_names_overlap() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    let user_manifest =
        sample_manifest_in_scope("shared", "core", types::Scope::User);
    let system_manifest =
        sample_manifest_in_scope("shared", "core", types::Scope::System);
    local::write_manifest(&user_manifest).expect("unwrap failed");
    local::write_manifest(&system_manifest).expect("unwrap failed");

    let user_source = root.join("user.pkg.lua");
    write_package_source(&user_source, "shared", "core", "1.0.0", None);
    local::persist_package_source(&user_manifest, &user_source)
        .expect("unwrap failed");

    let system_source = root.join("system.pkg.lua");
    write_package_source(&system_source, "shared", "core", "1.0.0", None);
    local::persist_package_source(&system_manifest, &system_source)
        .expect("unwrap failed");

    let plugin_manager = plugin::PluginManager::new().expect("unwrap failed");
    cmd::uninstall::run(
        &[String::from("shared")],
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        Some(&plugin_manager),
        false,
        false,
        false
    )
    .expect("unwrap failed");

    assert!(
        local::is_package_installed("shared", None, None, types::Scope::User)
            .expect("unwrap failed")
            .is_none()
    );
    assert!(
        local::is_package_installed("shared", None, None, types::Scope::System)
            .expect("unwrap failed")
            .is_some()
    );
}

/// Completions a recipe stages with `zshell()` are linked at install but not
/// listed in the manifest: uninstalling removes the links into its store, and
/// leaves links into other stores.
#[cfg(unix)]
#[test]
fn test_uninstall_removes_staged_completion_links() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    stage_stored_version("comp-pkg", "core", "1.0.0", &root);
    let version_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "comp-pkg",
        "1.0.0-1"
    )
    .expect("unwrap failed");
    let staged = version_dir.join("shell").join("zsh").join("_comp-pkg");
    fs::create_dir_all(staged.parent().expect("parent")).expect("mkdir");
    fs::write(&staged, "#compdef comp-pkg\n").expect("write completion");

    let links = zoi_core::utils::get_user_completions_dir("zsh")
        .expect("unwrap failed");
    fs::create_dir_all(&links).expect("mkdir");
    std::os::unix::fs::symlink(&staged, links.join("_comp-pkg")).expect("link");

    uninstall::run("comp-pkg", Some(types::Scope::User), true, false, false)
        .expect("unwrap failed");
    assert!(
        fs::symlink_metadata(links.join("_comp-pkg")).is_err(),
        "the link into the removed store should be gone"
    );

    // A link into another package's store stays.
    stage_stored_version("comp-pkg", "core", "1.0.0", &root);
    fs::create_dir_all(staged.parent().expect("parent")).expect("mkdir");
    fs::write(&staged, "#compdef comp-pkg\n").expect("write completion");
    let elsewhere = root.join("elsewhere-_comp-pkg");
    fs::write(&elsewhere, "#compdef other\n").expect("write other");
    fs::create_dir_all(&links).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, links.join("_other")).expect("link");
    uninstall::run("comp-pkg", Some(types::Scope::User), true, false, false)
        .expect("unwrap failed");
    assert!(fs::symlink_metadata(links.join("_other")).is_ok());
}

/// Packages removed together know which of them are gone: a file that several
/// have goes with the last one, not before, also when a link leads to it.
#[test]
#[cfg(unix)]
fn a_shared_file_goes_with_the_last_package_that_has_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    common::TestContextGuard::set_sysroot(root.clone());
    let share = root.join("share");
    fs::create_dir(&share).expect("share");
    std::os::unix::fs::symlink("share", root.join("link")).expect("link");
    for file in ["common", "of-a", "of-b", "of-c"] {
        fs::write(share.join(file), file).expect("write");
    }
    for (name, common) in [("a", "share"), ("b", "link"), ("c", "share")] {
        let mut manifest = sample_manifest(name, "core");
        manifest.installed_files = vec![
            format!("${{usrroot}}/share/of-{name}"),
            format!("${{usrroot}}/{common}/common"),
        ]
        .into();
        local::write_manifest(&manifest).expect("manifest");
        let source = root.join(format!("{name}.pkg.lua"));
        write_package_source(&source, name, "core", "1.0.0", None);
        local::persist_package_source(&manifest, &source).expect("source");
    }
    let remove = |names: &[&str]| {
        let names: Vec<String> =
            names.iter().map(ToString::to_string).collect();
        cmd::uninstall::run(
            &names,
            Some(InstallScope::User),
            false,
            false,
            false,
            true,
            false,
            None,
            false,
            false,
            false
        )
        .expect("removed");
    };

    remove(&["a", "b"]);
    assert!(share.join("common").exists(), "c has it too");
    assert!(share.join("of-c").exists());
    assert!(!share.join("of-a").exists() && !share.join("of-b").exists());

    let mut manifest = sample_manifest("a", "core");
    manifest.installed_files =
        vec!["${usrroot}/link/common".to_string()].into();
    local::write_manifest(&manifest).expect("manifest");
    remove(&["a", "c"]);
    assert!(!share.join("common").exists(), "nothing has it any more");

    // The link goes with its package: "d" has nothing in the directory then.
    fs::write(share.join("common"), "again").expect("write");
    for (name, files) in [
        ("a", vec!["share/common"]),
        ("b", vec!["share/common", "link"]),
        ("c", vec!["share/common"]),
        ("d", vec!["link/common"])
    ] {
        let mut manifest = sample_manifest(name, "core");
        manifest.installed_files = files
            .iter()
            .map(|file| format!("${{usrroot}}/{file}"))
            .collect::<Vec<_>>()
            .into();
        local::write_manifest(&manifest).expect("manifest");
        let source = root.join(format!("{name}.pkg.lua"));
        write_package_source(&source, name, "core", "1.0.0", None);
        local::persist_package_source(&manifest, &source).expect("source");
    }
    remove(&["a", "b", "c"]);
    assert!(!root.join("link").exists());
    assert!(!share.join("common").exists(), "nothing leads to it");
}

/// Stages `name` 1.0.0 in the user store, installed for `reason`, needing
/// the packages `deps` names.
fn stage_with_deps(
    name: &str,
    reason: types::InstallReason,
    deps: &[&str],
    root: &Path
) {
    let mut manifest = sample_manifest(name, "core");
    manifest.reason = reason;
    manifest.installed_dependencies = deps
        .iter()
        .map(|dep| format!("zoi:#local@core/{dep}@1.0.0"))
        .collect();
    local::write_manifest(&manifest).expect("unwrap failed");
    let source = root.join(format!("{name}.pkg.lua"));
    write_package_source(&source, name, "core", "1.0.0", None);
    local::persist_package_source(&manifest, &source).expect("unwrap failed");
}

/// Installs `pkg1` (needing `lib1`) and `pkg2` (needing `lib1` and `lib2`),
/// then uninstalls `pkg2` with `keep_deps`.
fn uninstall_pkg2_beside_pkg1(keep_deps: bool) {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    common::TestContextGuard::set_sysroot(root.clone());

    let dependency = |parent: &str| types::InstallReason::Dependency {
        parent: format!("#local@core/{parent}@1.0.0")
    };
    stage_with_deps("lib1", dependency("pkg1"), &[], &root);
    stage_with_deps("lib2", dependency("pkg2"), &[], &root);
    stage_with_deps("pkg1", types::InstallReason::Direct, &["lib1"], &root);
    stage_with_deps(
        "pkg2",
        types::InstallReason::Direct,
        &["lib1", "lib2"],
        &root
    );

    cmd::uninstall::args::UninstallArgs {
        packages: vec!["pkg2".to_string()],
        scope: Some(InstallScope::User),
        local: false,
        global: false,
        verbose: false,
        save: false,
        recursive: false,
        keep_deps,
        remove_protected: false,
        dry_run: false,
        explain: false,
        plan_json: false
    }
    .run_with_plugins(true, None)
    .expect("unwrap failed");

    let installed = |name: &str| {
        local::is_package_installed(name, None, None, types::Scope::User)
            .expect("unwrap failed")
            .is_some()
    };
    assert!(!installed("pkg2"), "pkg2 should be removed");
    assert!(installed("pkg1"), "pkg1 was not asked for");
    assert!(installed("lib1"), "pkg1 still needs lib1");
    assert_eq!(
        installed("lib2"),
        keep_deps,
        "lib2 goes with pkg2 unless --keep-deps"
    );
}

#[test]
fn test_uninstall_removes_dependencies_nothing_else_needs_by_default() {
    uninstall_pkg2_beside_pkg1(false);
}

#[test]
fn test_uninstall_keep_deps_leaves_unneeded_dependencies() {
    uninstall_pkg2_beside_pkg1(true);
}

/// A plugin that refuses one of the packages stops the whole uninstall
/// before anything is removed.
#[test]
fn test_uninstall_refused_by_a_plugin_removes_nothing() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    common::TestContextGuard::set_sysroot(root.clone());

    for name in ["first", "second"] {
        stage_with_deps(name, types::InstallReason::Direct, &[], &root);
    }

    // It refuses the second package it is asked about, whichever that is.
    let plugin_manager = plugin::PluginManager::new().expect("unwrap failed");
    plugin_manager
        .lua
        .load(
            r#"
        local asked = 0
        zoi.on_pre_uninstall(function()
            asked = asked + 1
            if asked == 2 then error("this one stays") end
        end)
    "#
        )
        .exec()
        .expect("Failed to load lua");
    let error = cmd::uninstall::run(
        &["first".to_string(), "second".to_string()],
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        Some(&plugin_manager),
        false,
        false,
        false
    )
    .expect_err("the plugin refused");
    assert!(error.to_string().contains("this one stays"), "{error}");

    for name in ["first", "second"] {
        assert!(
            local::is_package_installed(name, None, None, types::Scope::User)
                .expect("unwrap failed")
                .is_some(),
            "{name} should still be installed"
        );
    }
}
