//! Integration tests for ephemeral environment management, with a shell
//! script as the program.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use tempfile::tempdir;
use zoi::cmd::shell;
use zoi::pkg::{config, db, local, plugin, resolve, types};

mod common;

#[test]
fn test_ephemeral_environment_path() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    // Don't set sysroot to avoid bubblewrap sandbox
    // common::TestContextGuard::set_sysroot(root.clone());

    let home = root.join("home");
    fs::create_dir_all(&home).expect("unwrap failed");
    ctx.set_env_var("HOME", home.clone());

    let bin_name = "test-bin";
    let pkg_name = "test-pkg";
    let version = "1.0.0";
    let handle = "zoidberg";

    let cfg = types::Config {
        default_registry: Some(types::Registry {
            handle: handle.to_string(),
            url: "http://dummy".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        repos: vec!["core".to_string()],
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg_lua_content = format!(
        r#"
metadata({{
    name = "{pkg_name}",
    repo = "core",
    version = "{version}",
    description = "test",
    maintainer = {{ name = "test", email = "test" }},
    bins = {{ "{bin_name}" }},
    types = {{ "pre-compiled" }}
}})
"#
    );

    let db_root = resolve::get_db_root().expect("unwrap failed");
    let registry_root = db_root.join(handle);
    fs::create_dir_all(&registry_root).expect("unwrap failed");

    // Create minimal repo.yaml so the resolver recognizes this as a synced
    // registry
    let repo_yaml_content = r#"name: "Test-Registry"
description: "A test registry"
handle: "zoidberg"
advisory_prefix: "RSA"

git:
  - type: main
    url: "https://example.com/registry.git"

repos:
  - name: core
    type: official
    active: true
"#;
    fs::write(registry_root.join("repo.yaml"), repo_yaml_content)
        .expect("unwrap failed");

    let pkg_db_dir = registry_root.join("core").join(pkg_name);
    fs::create_dir_all(&pkg_db_dir).expect("unwrap failed");
    let pkg_lua_path = pkg_db_dir.join(format!("{pkg_name}.pkg.lua"));
    fs::write(&pkg_lua_path, &pkg_lua_content).expect("unwrap failed");

    let version_dir = local::get_package_version_dir(
        types::Scope::User,
        handle,
        "core",
        pkg_name,
        &format!("{version}-1")
    )
    .expect("unwrap failed");
    let bin_dir = version_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("unwrap failed");

    let binary_path = bin_dir.join(bin_name);
    fs::write(&binary_path, "#!/bin/sh\necho 'hello'").expect("unwrap failed");
    let mut perms = fs::metadata(&binary_path)
        .expect("unwrap failed")
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&binary_path, perms).expect("unwrap failed");

    let manifest = types::InstallManifest {
        name: "test-pkg".to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: handle.to_string(),
        package_type: types::PackageType::Package,
        description: "test".to_string(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
        bins: Some(vec![bin_name.to_string()]),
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
        installed_files: vec![binary_path.to_string_lossy().to_string()].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    };
    local::write_manifest(&manifest).expect("unwrap failed");

    let conn = db::open_connection(handle).expect("unwrap failed");
    let pkg_meta = types::Package {
        name: pkg_name.to_string(),
        repo: "core".to_string(),
        version: Some(version.to_string()),
        bins: Some(vec![bin_name.to_string()]),
        alternatives: None,
        ..Default::default()
    };
    db::update_package(
        &conn,
        &pkg_meta,
        handle,
        Some(types::Scope::User),
        None,
        None
    )
    .expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");

    let signals = root.join("signals.txt");
    let mut run_cmd =
        format!("{} > {}", bin_name, root.join("out.txt").display());
    if cfg!(target_os = "linux") {
        run_cmd.push_str("; cat /proc/self/status > ");
        run_cmd.push_str(&signals.to_string_lossy());
    }
    shell::enter_ephemeral_shell(
        &[pkg_name.to_string()],
        Some(run_cmd),
        false,
        Some(&pm)
    )
    .expect("unwrap failed");

    let out_file = root.join("out.txt");
    assert!(
        out_file.exists(),
        "Ephemeral command should have executed and created output file"
    );
    let content = fs::read_to_string(out_file).expect("unwrap failed");
    assert_eq!(content.trim(), "hello");

    // The program reacts to a closed terminal and to Ctrl-C as if Zoi had not
    // run it.
    if cfg!(target_os = "linux") {
        let ignored = |status: &std::path::Path| {
            let status = fs::read_to_string(status).expect("a status");
            let ignored = status
                .lines()
                .find_map(|line| line.strip_prefix("SigIgn:"))
                .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
                .expect("the ignored signals");
            // SIGHUP and SIGINT.
            ignored & 0b11
        };
        assert_eq!(ignored(&signals), ignored("/proc/self/status".as_ref()));
    }
}
