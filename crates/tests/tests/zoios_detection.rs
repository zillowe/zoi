//! Integration tests for `ZoiOS` system detection logic.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::utils;

mod common;

#[test]
fn test_is_zoios_detection() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();

    common::TestContextGuard::set_sysroot(root.clone());

    let os_release_dir = root.join("etc");
    fs::create_dir_all(&os_release_dir).expect("unwrap failed");
    let os_release_path = os_release_dir.join("os-release");

    // Test 1: Not ZoiOS
    fs::write(&os_release_path, "ID=fedora\nID_LIKE=rhel fedora\n")
        .expect("unwrap failed");
    assert!(!utils::is_zoios());

    // Test 2: a distribution made with ZoiOS, as Parlex Linux
    fs::write(&os_release_path, "ID=parlex\nID_LIKE=zoios\n")
        .expect("unwrap failed");
    assert!(utils::is_zoios());

    // Test 3: ZoiOS (ID)
    fs::write(&os_release_path, "ID=zoios\n").expect("unwrap failed");
    assert!(utils::is_zoios());

    // Test 4: ZoiOS (ID_LIKE)
    fs::write(
        &os_release_path,
        "ID=custom-distro\nID_LIKE=\"zoios debian\"\n"
    )
    .expect("unwrap failed");
    assert!(utils::is_zoios());
}

#[test]
fn zoi_should_be_listed_as_a_package_manager_only_on_zoios() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());
    fs::create_dir_all(root.join("etc")).expect("create etc");
    let os_release_path = root.join("etc").join("os-release");

    fs::write(&os_release_path, "ID=parlex\nID_LIKE=zoios\n")
        .expect("write os-release");
    assert!(
        utils::get_all_available_package_managers()
            .contains(&"zoi".to_string())
    );
    if cfg!(target_os = "linux") {
        let native = utils::get_native_package_manager();
        assert_eq!(native.as_deref(), Some("zoi"));
    }

    fs::write(&os_release_path, "ID=fedora\nID_LIKE=\"rhel fedora\"\n")
        .expect("write os-release");
    assert!(
        !utils::get_all_available_package_managers()
            .contains(&"zoi".to_string())
    );
}

#[test]
fn test_scope_compliance_validation() {
    use zoi::pkg::install::preflight::check_scope_compliance;
    use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
    use zoi::pkg::types::{InstallReason, Package, Scope};

    let mut graph = DependencyGraph::default();

    // Package that only allows 'system' scope
    let pkg = Package {
        name: "kernel".to_string(),
        scopes: Some(vec![Scope::System]),
        scope: Scope::User, // Attempting to install in 'user' scope
        ..Default::default()
    };

    graph.nodes.insert(
        "kernel@5.15".to_string(),
        InstallNode {
            recommended: Vec::new(),
            pkg,
            version: "5.15".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: "test".to_string(),
            reason: InstallReason::Direct,
            source: "local".to_string(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: vec![],
            chosen_optionals: vec![],
            dependencies: vec![],
            git_sha: None
        }
    );

    let result = check_scope_compliance(&graph);
    assert!(result.is_err(), "Should fail when scope is not allowed");
    assert!(
        result
            .expect_err("unwrap_err failed")
            .to_string()
            .contains("cannot be installed in user scope (allowed: system)")
    );
}

/// A dependency limited to the system scope, under a user install, asks to
/// be installed system-wide first.
#[test]
fn scope_compliance_tells_how_to_install_a_system_only_dependency() {
    use zoi::pkg::install::preflight::check_scope_compliance;
    use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
    use zoi::pkg::types::{InstallReason, Package, Scope};

    let mut graph = DependencyGraph::default();
    graph.nodes.insert(
        "glibc@2.43".to_string(),
        InstallNode {
            recommended: Vec::new(),
            pkg: Package {
                name: "glibc".to_string(),
                scopes: Some(vec![Scope::System]),
                scope: Scope::User,
                ..Default::default()
            },
            version: "2.43".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: "test".to_string(),
            reason: InstallReason::Dependency {
                parent: "bun".to_string()
            },
            source: "local".to_string(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: vec![],
            chosen_optionals: vec![],
            dependencies: vec![],
            git_sha: None
        }
    );

    let message = check_scope_compliance(&graph)
        .expect_err("a user-scope glibc must be refused")
        .to_string();
    assert!(
        message.contains("zoi install --scope system glibc"),
        "{message}"
    );
}

#[test]
fn zoios_errors_list_every_package_and_what_pulled_it_in() {
    use zoi::pkg::install::preflight::check_zoios_compliance_for;
    use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
    use zoi::pkg::types::{InstallReason, Package};

    fn node(name: &str, repo: &str, reason: InstallReason) -> InstallNode {
        InstallNode {
            recommended: Vec::new(),
            pkg: Package {
                name: name.to_string(),
                repo: repo.to_string(),
                zoios: Some(true),
                ..Default::default()
            },
            version: "1.0".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: "test".to_string(),
            reason,
            source: "local".to_string(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: vec![],
            chosen_optionals: vec![],
            dependencies: vec![],
            git_sha: None
        }
    }

    let mut graph = DependencyGraph::default();
    graph.nodes.insert(
        "fastfetch".to_string(),
        node("fastfetch", "main", InstallReason::Direct)
    );
    graph.nodes.insert(
        "filesystem".to_string(),
        node(
            "filesystem",
            "core",
            InstallReason::Dependency {
                parent: "fastfetch".to_string()
            }
        )
    );

    let err = check_zoios_compliance_for(&graph, false, "NixOS 26.05")
        .expect_err("ZoiOS packages on another system");
    let message = err.to_string();
    assert!(
        message.contains("cannot be installed on\nNixOS 26.05:"),
        "{message}"
    );
    assert!(message.contains("@main/fastfetch"), "{message}");
    assert!(
        message.contains("@core/filesystem (needed by fastfetch)"),
        "{message}"
    );

    assert!(
        check_zoios_compliance_for(&graph, true, "ZoiOS").is_ok(),
        "the same packages on ZoiOS"
    );
}

/// Parents read as the user names packages, without the registry handle
/// and the version the resolver adds.
#[test]
fn parent_names_drop_the_registry_handle_and_version() {
    use zoi::pkg::install::compat::parent_name;

    assert_eq!(parent_name("#zoidberg@core/pam@1.7.3"), "@core/pam");
    assert_eq!(
        parent_name("#zoidberg@core/audit:main@4.2.1"),
        "@core/audit:main"
    );
    assert_eq!(parent_name("#zoidberg@core/pam"), "@core/pam");
    assert_eq!(parent_name("fastfetch"), "fastfetch");
}

/// A ZoiOS-only package asked for directly is never left to the host, so
/// the error does not list what the host lacks to provide it, as it does
/// for a dependency.
#[test]
fn zoios_errors_list_what_the_host_lacks_only_for_dependencies() {
    use zoi::pkg::install::preflight::check_zoios_compliance_for;
    use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
    use zoi::pkg::types::{Compat, InstallReason, Package};

    fn node(name: &str, reason: InstallReason) -> InstallNode {
        InstallNode {
            recommended: Vec::new(),
            pkg: Package {
                name: name.to_string(),
                repo: "main".to_string(),
                zoios: Some(true),
                compat: Some(Compat {
                    libs: vec!["libzoi-test-nowhere.so.9".to_string()],
                    ..Default::default()
                }),
                ..Default::default()
            },
            version: "1.0".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: "test".to_string(),
            reason,
            source: "local".to_string(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: vec![],
            chosen_optionals: vec![],
            dependencies: vec![],
            git_sha: None
        }
    }

    let mut graph = DependencyGraph::default();
    graph
        .nodes
        .insert("tool".to_string(), node("tool", InstallReason::Direct));
    graph.nodes.insert(
        "lib".to_string(),
        node(
            "lib",
            InstallReason::Dependency {
                parent: "tool".to_string()
            }
        )
    );

    let message = check_zoios_compliance_for(&graph, false, "NixOS 26.05")
        .expect_err("ZoiOS packages on another system")
        .to_string();
    let missing = "missing: library libzoi-test-nowhere.so.9";
    assert_eq!(message.matches(missing).count(), 1, "{message}");
    assert!(
        message.contains(&format!("@main/lib (needed by tool)\n    {missing}")),
        "{message}"
    );
}
