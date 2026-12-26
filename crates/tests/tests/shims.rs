//! Integration tests for package shim generation and management.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::plugin::PluginManager;
use zoi::pkg::{db, local, shim, types};

mod common;

#[test]
fn test_shim_resolution_logic() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let home = root.join("home");
    fs::create_dir_all(&home).expect("unwrap failed");
    ctx.set_env_var("HOME", home.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let bin_name = "hello";
    let pkg_name = "hello-pkg";
    let v1 = "1.0.0";
    let v2 = "2.0.0";

    let pkg_id =
        zoi::pkg::utils::generate_package_id("local", "core", pkg_name);
    let pkg_dir_name = zoi::pkg::utils::get_package_dir_name(&pkg_id, pkg_name);
    let store_base =
        local::get_store_base_dir(types::Scope::User).expect("unwrap failed");

    for v in &[v1, v2] {
        let pkg_path = store_base.join(&pkg_dir_name);
        let version_path = pkg_path.join(v);
        let bin_dir = version_path.join("bin");
        fs::create_dir_all(&bin_dir).expect("Failed to create store path");
        let binary_path = bin_dir.join(bin_name);
        fs::write(&binary_path, format!("echo 'Version {v}'"))
            .expect("Failed to write mock binary");
        // Only executable files are programs (a package's completion file
        // can share the command's name).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                &binary_path,
                fs::Permissions::from_mode(0o755)
            )
            .expect("Failed to make mock binary executable");
        }
    }

    zoi_core::utils::link_latest(&store_base.join(&pkg_dir_name), v1)
        .expect("latest");

    let conn = db::open_connection("local").expect("Failed to open local db");
    let pkg = types::Package {
        name: pkg_name.to_string(),
        repo: "core".to_string(),
        version: Some(v1.to_string()),
        bins: Some(vec![bin_name.to_string()]),
        ..Default::default()
    };
    db::update_package(
        &conn,
        &pkg,
        "local",
        Some(types::Scope::User),
        None,
        None
    )
    .expect("Failed to update package in db");

    let pm = PluginManager::new().expect("unwrap failed");

    let providers =
        db::find_provides("local", bin_name).expect("unwrap failed");
    println!(
        "Providers for '{}': {:?}",
        bin_name,
        providers.iter().map(|(p, _)| &p.name).collect::<Vec<_>>()
    );
    assert!(!providers.is_empty(), "Should find providers in DB");

    let resolved = shim::resolve_to_installed_bin(bin_name, Some(&pm), None)
        .expect("unwrap failed");
    println!("Resolved default: {}", resolved.display());
    let canonical_resolved =
        resolved.canonicalize().unwrap_or(resolved.clone());
    assert!(canonical_resolved.to_string_lossy().contains(v1));

    ctx.set_env_var("ZOI_HELLO_VERSION", v2);
    let resolved_v2 = shim::resolve_to_installed_bin(bin_name, Some(&pm), None)
        .expect("unwrap failed");
    println!("Resolved v2 override: {}", resolved_v2.display());
    let canonical_v2 =
        resolved_v2.canonicalize().unwrap_or(resolved_v2.clone());
    assert!(canonical_v2.to_string_lossy().contains(v2));
}

/// Where links are not allowed, as on Windows, a shim is a copy of Zoi, which
/// an upgrade of Zoi does not change.
#[test]
fn copies_of_an_older_zoi_are_replaced() {
    use zoi_core::utils::{is_zoi_shim, refresh_shim_copies};

    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).expect("mkdir");
    let zoi = |version: &str| {
        format!("\0ZOI_SKIP_LOCK\0{version}\0on_resolve_shim_version\0")
    };
    let program = tmp.path().join("zoi.exe");
    std::fs::write(&program, zoi("1.40.0")).expect("write");
    let write = |name: &str, content: &str| {
        let path = bin.join(name);
        std::fs::write(&path, content).expect("write");
        path
    };
    let old = write("rg.exe", &zoi("1.39.0"));
    let current = write("fd.exe", &zoi("1.40.0"));
    let own = write("zoi-mini.exe", &zoi("1.39.0"));
    let tool = write("bat.exe", "it only names ZOI_SKIP_LOCK");
    // One that is not refreshed is still known, to be removed with its tool.
    assert_eq!(is_zoi_shim(&old), cfg!(windows));
    assert!(!is_zoi_shim(&tool));

    assert_eq!(refresh_shim_copies(&bin, &program), 1);

    let read = |path| std::fs::read_to_string(path).expect("read");
    assert_eq!(read(&old), zoi("1.40.0"));
    assert_eq!(read(&current), zoi("1.40.0"));
    assert_eq!(read(&own), zoi("1.39.0"), "a program of its own");
    assert_eq!(read(&tool), "it only names ZOI_SKIP_LOCK");
    assert_eq!(refresh_shim_copies(&bin, &program), 0, "once is enough");
}
