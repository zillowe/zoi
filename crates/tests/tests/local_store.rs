//! Regression tests for local store state handling: dependent-link
//! matching, corrupt manifests and atomic manifest writes.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{local, resolve, types};

mod common;

fn sample_manifest(name: &str, version: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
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

fn isolate(ctx: &mut common::TestContextGuard, root: &Path) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("XDG_DATA_HOME", root.join(".local/share"));
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    ctx.set_env_var("XDG_CONFIG_HOME", root.join(".config"));
    ctx.set_env_var("XDG_CACHE_HOME", root.join(".cache"));
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    common::TestContextGuard::set_sysroot(root.to_path_buf());
}

fn dependents_of(dir: &Path) -> Vec<String> {
    let mut deps = local::get_dependents(dir).expect("unwrap failed");
    deps.sort();
    deps
}

#[test]
fn test_remove_dependent_matches_sub_package_and_install_graph_shapes() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let dir = tmp.path();

    // Install graph shape (no sub-package) is removed by the `:sub` shape.
    local::add_dependent(dir, "#h@core/parent@1.0.0").expect("unwrap failed");
    local::remove_dependent(dir, "#h@core/parent:dev@1.0.0")
        .expect("unwrap failed");
    assert_eq!(dependents_of(dir), [] as [std::string::String; 0]);

    // `:sub` shape is removed by the exact `:sub` ID.
    local::add_dependent(dir, "#h@core/parent:dev@1.0.0")
        .expect("unwrap failed");
    local::remove_dependent(dir, "#h@core/parent:dev@1.0.0")
        .expect("unwrap failed");
    assert_eq!(dependents_of(dir), [] as [std::string::String; 0]);

    // Legacy unversioned IDs are removed by a versioned ID.
    local::add_dependent(dir, "#h@core/parent").expect("unwrap failed");
    local::remove_dependent(dir, "#h@core/parent@1.0.0")
        .expect("unwrap failed");
    assert_eq!(dependents_of(dir), [] as [std::string::String; 0]);
}

#[test]
fn test_remove_dependent_keeps_unrelated_links() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let dir = tmp.path();

    for id in [
        "#h@core/parent:dev@1.0.0",
        "#h@core/parent@2.0.0",
        "#h@core/parent-two@1.0.0",
        "#h@core/parent:docs@1.0.0"
    ] {
        local::add_dependent(dir, id).expect("unwrap failed");
    }

    // Removing the main package's link must not drop links held by its
    // sub-packages, other versions or similarly named packages.
    local::remove_dependent(dir, "#h@core/parent@1.0.0")
        .expect("unwrap failed");
    // Removing one sub-package's link must not drop another sub-package's.
    local::remove_dependent(dir, "#h@core/parent:other@1.0.0")
        .expect("unwrap failed");

    assert_eq!(
        dependents_of(dir),
        vec![
            "#h@core/parent-two@1.0.0".to_string(),
            "#h@core/parent:dev@1.0.0".to_string(),
            "#h@core/parent:docs@1.0.0".to_string(),
            "#h@core/parent@2.0.0".to_string(),
        ]
    );
}

#[test]
fn test_corrupt_manifest_does_not_block_lookups() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    isolate(&mut ctx, tmp.path());

    let good = sample_manifest("good-pkg", "1.0.0");
    let bad = sample_manifest("bad-pkg", "1.0.0");
    local::write_manifest(&good).expect("unwrap failed");
    local::write_manifest(&bad).expect("unwrap failed");

    let bad_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "bad-pkg",
        "1.0.0-1"
    )
    .expect("unwrap failed");
    fs::write(bad_dir.join("manifest.json"), "{ truncated")
        .expect("unwrap failed");

    let manifests = local::get_installed_manifests_in_scope(types::Scope::User)
        .expect("a corrupt manifest must not fail the whole scan");
    let names: Vec<&str> = manifests.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, vec!["good-pkg"]);

    let request =
        resolve::parse_source_string("good-pkg").expect("unwrap failed");
    let matches =
        local::find_installed_manifests_matching(&request, types::Scope::User)
            .expect("lookup should succeed despite the corrupt manifest");
    assert_eq!(matches.len(), 1);
}

#[test]
fn test_write_manifest_is_atomic_and_leaves_no_temp_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    isolate(&mut ctx, tmp.path());

    let manifest = sample_manifest("atomic-pkg", "1.0.0");
    local::write_manifest(&manifest).expect("unwrap failed");
    // Overwrite an existing manifest as upgrades and reason changes do.
    local::update_manifest_reason(
        &manifest,
        types::InstallReason::Dependency {
            parent: "#local@core/other@1.0.0".to_string()
        }
    )
    .expect("unwrap failed");

    let version_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "atomic-pkg",
        "1.0.0-1"
    )
    .expect("unwrap failed");
    let names: Vec<String> = fs::read_dir(&version_dir)
        .expect("unwrap failed")
        .map(|e| {
            e.expect("unwrap failed")
                .file_name()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    assert_eq!(names, vec!["manifest.json".to_string()]);

    let read_back =
        local::read_store_manifest(&version_dir.join("manifest.json"))
            .expect("unwrap failed");
    assert!(matches!(
        read_back.reason,
        types::InstallReason::Dependency { .. }
    ));

    let file = tmp.path().join("plain.txt");
    local::write_file_atomic(&file, b"first").expect("unwrap failed");
    local::write_file_atomic(&file, b"second").expect("unwrap failed");
    assert_eq!(fs::read_to_string(&file).expect("unwrap failed"), "second");
}

#[test]
fn latest_links_are_relative_and_found_under_a_relative_root() {
    // `--root ./target` used to give every `latest` link a relative target
    // that resolved against the link's own directory, so no installed
    // package was found: `update` saw nothing and `install` reinstalled
    // every dependency.
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("unwrap failed");
    let root = tmp.path().join("target");
    fs::create_dir_all(&root).expect("unwrap failed");
    isolate(&mut ctx, &root);
    ctx.set_current_dir(tmp.path());
    common::TestContextGuard::set_sysroot(Path::new("target").to_path_buf());

    let manifest = sample_manifest("rel-pkg", "1.2.3");
    local::write_manifest(&manifest).expect("unwrap failed");

    let package_dir = local::get_package_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )
    .expect("unwrap failed");
    assert!(package_dir.starts_with(&root), "{}", package_dir.display());
    assert_eq!(
        fs::read_link(package_dir.join("latest")).expect("latest link"),
        // `latest` names the full-version directory, `version-revision`.
        Path::new("1.2.3-1")
    );
    assert!(
        local::get_installed_packages()
            .expect("unwrap failed")
            .iter()
            .any(|m| m.name == "rel-pkg"),
        "the package must be listed as installed"
    );
}

/// The installed (sub-)packages named `name`, as `sub@version` labels.
fn installed_labels(name: &str) -> Vec<String> {
    let mut labels: Vec<String> = local::get_installed_packages()
        .expect("installed packages are listed")
        .into_iter()
        .filter(|m| m.name == name)
        .map(|m| {
            format!(
                "{}@{}",
                m.sub_package.as_deref().unwrap_or_default(),
                m.store_version()
            )
        })
        .collect();
    labels.sort();
    labels
}

#[test]
fn split_sub_packages_at_different_versions_are_all_installed() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    let sub = |sub: &str, version: &str| {
        let mut manifest = sample_manifest("split", version);
        manifest.sub_package = Some(sub.to_string());
        manifest
    };
    // `extra` stays at 1.0.0 while `main` moves to 2.0.0, which moves
    // `latest` to a version without `extra`'s manifest.
    local::write_manifest(&sub("main", "1.0.0")).expect("write");
    local::write_manifest(&sub("extra", "1.0.0")).expect("write");
    local::write_manifest(&sub("main", "2.0.0")).expect("write");
    // The build `main` was upgraded from is kept for a rollback.
    assert_eq!(installed_labels("split"), ["extra@1.0.0-1", "main@2.0.0-1"]);

    let found = local::is_package_installed(
        "split",
        Some("core"),
        Some("extra"),
        types::Scope::User
    )
    .expect("lookup");
    assert_eq!(found.map(|m| m.version).as_deref(), Some("1.0.0"));

    // `main` uninstalled: `latest` names a version that is gone, and
    // `extra` is still found.
    let package_dir =
        local::get_package_dir(types::Scope::User, "local", "core", "split")
            .expect("package dir");
    fs::remove_dir_all(package_dir.join("2.0.0-1")).expect("remove");
    fs::remove_file(package_dir.join("1.0.0-1/manifest-main.json"))
        .expect("remove");
    assert_eq!(installed_labels("split"), ["extra@1.0.0-1"]);
}

#[test]
fn an_older_whole_package_build_is_not_installed() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());

    local::write_manifest(&sample_manifest("whole", "1.0.0")).expect("write");
    local::write_manifest(&sample_manifest("whole", "2.0.0")).expect("write");
    assert_eq!(installed_labels("whole"), ["@2.0.0-1"]);
}

/// The installed-packages index answers as reading the store does, even
/// when the store changes behind its back: edited in place (same size,
/// long after being indexed) or removed by hand.
#[test]
fn the_installed_index_follows_the_store() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate(&mut ctx, tmp.path());
    let scope = types::Scope::User;
    let installed = |name: &str| {
        local::is_package_installed(name, Some("core"), None, scope)
            .expect("lookup")
            .map(|m| m.version)
    };

    local::write_manifest(&sample_manifest("alpha", "1.0.0")).expect("write");
    local::write_manifest(&sample_manifest("beta", "2.0.0")).expect("write");
    assert_eq!(installed("alpha").as_deref(), Some("1.0.0"));

    // Past the window in which recent changes are always read again, so
    // the next lookups are answered from the index.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    assert_eq!(installed("alpha").as_deref(), Some("1.0.0"));
    assert_eq!(installed("alpha").as_deref(), Some("1.0.0"));

    let version_dir = local::get_package_version_dir(
        scope, "local", "core", "alpha", "1.0.0-1"
    )
    .expect("version dir");
    let path = version_dir.join("manifest.json");
    let edited = fs::read_to_string(&path)
        .expect("read")
        .replace("\"1.0.0\"", "\"1.0.9\"");
    fs::write(&path, edited).expect("write");
    assert_eq!(installed("alpha").as_deref(), Some("1.0.9"));

    fs::remove_dir_all(version_dir.parent().expect("package dir"))
        .expect("remove");
    assert_eq!(installed("alpha"), None);

    let request = resolve::PackageRequest {
        handle: None,
        repo: None,
        name: "BETA".to_string(),
        sub_package: None,
        version_spec: None
    };
    let found = local::find_installed_manifests_matching(&request, scope)
        .expect("find");
    assert_eq!(found.len(), 1);
    let listed = local::get_installed_packages_with_type().expect("list");
    let names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["beta"]);
}
