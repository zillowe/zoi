//! Integration tests for Bubblewrap sandbox integration.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::package::bwrap;
use zoi::pkg::utils;

mod common;

#[test]
fn test_bwrap_build_checks_command_existence() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let pkg_lua_path = root.join("test.pkg.lua");
    fs::write(
        &pkg_lua_path,
        "metadata({ name = 'test', repo = 'core', types = {'source'}, \
         maintainer = {name='test', email='test'} })"
    )
    .expect("unwrap failed");

    // If bwrap doesn't exist, it should return an error
    if !utils::command_exists("bwrap") {
        let result = bwrap::run(&bwrap::SandboxedBuild {
            package_file: &pkg_lua_path,
            build_type: None,
            platforms: &["linux-amd64".to_string()],
            sign_key: None,
            sign_mode: zoi_core::types::SignMode::Embed,
            output_dir: None,
            version_override: None,
            sub_packages: None,
            fakeroot: false,
            install_deps: false,
            test: false,
            no_zsa: false,
            keep_zsa: false,
            several: false,
            offline: false,
            secrets: &[]
        });
        let expected = if cfg!(target_os = "linux") {
            "Bubblewrap ('bwrap') is not installed"
        } else {
            "Bubblewrap ('bwrap') is only supported on Linux"
        };
        let error = result.expect_err("there is no bwrap").to_string();
        assert!(error.contains(expected), "{error}");
    }
}
