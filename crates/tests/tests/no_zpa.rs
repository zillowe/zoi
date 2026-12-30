//! Packages distributed only as their package file (`zpa = false` or
//! `no_zpa = true`): no archives are built or bundled for them, and installs
//! always build them locally.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zoi::pkg::install::plan::{InstallAction, create_install_plan};
use zoi::pkg::install::resolver::InstallNode;
use zoi::pkg::types;

mod common;

fn write_pkg(dir: &Path, flag: &str) -> PathBuf {
    let pkg_dir = dir.join("recipe-only");
    fs::create_dir_all(&pkg_dir).expect("create package dir");
    fs::write(pkg_dir.join("hello.txt"), "hello").expect("write asset");

    let pkg_lua = pkg_dir.join("recipe-only.pkg.lua");
    fs::write(
        &pkg_lua,
        format!(
            r#"
metadata({{
    name = "recipe-only",
    repo = "test",
    version = "1.0.0",
    description = "Distributed only as its package file",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
    bins = {{ "hello-bin" }},
    {flag}
}})

function package()
    zcp("${{pkgluadir}}/hello.txt", "${{pkgstore}}/bin/hello-bin")
end
"#
        )
    )
    .expect("write package file");
    pkg_lua
}

fn build_args(
    package_file: PathBuf,
    output_dir: PathBuf
) -> zoi::cmd::package::build::BuildCommand {
    zoi::cmd::package::build::BuildCommand {
        package_file,
        verbose: false,
        r#type: Some("source".to_string()),
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: Some(output_dir),
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: false,
        root_package: "@core/base:dev".to_string(),
        no_zsa: false,
        keep_zsa: true,
        offline_build: false,
        secret: Vec::new()
    }
}

fn node(pkg: types::Package) -> InstallNode {
    InstallNode {
        recommended: Vec::new(),
        pkg,
        version: "1.0.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: "test".to_string(),
        reason: types::InstallReason::Direct,
        source: "recipe-only".to_string(),
        registry_handle: "zoidberg".to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

fn package(zpa: Option<bool>, no_zpa: Option<bool>) -> types::Package {
    types::Package {
        name: "recipe-only".to_string(),
        repo: "test".to_string(),
        version: Some("1.0.0".to_string()),
        zpa,
        no_zpa,
        ..Default::default()
    }
}

#[test]
fn zpa_flags_disable_archives_and_bundles() {
    for pkg in [package(Some(false), None), package(None, Some(true))] {
        assert!(pkg.is_zpa_disabled());
        // Only the package file is distributed, so no .zsa either: it would
        // redistribute the fetched sources.
        assert!(pkg.is_zsa_disabled());
    }

    for pkg in [package(None, None), package(Some(true), Some(false))] {
        assert!(!pkg.is_zpa_disabled());
        assert!(!pkg.is_zsa_disabled());
    }
}

#[test]
fn install_plan_always_builds_recipe_only_packages() {
    // Planned as a local build without looking for a prebuilt archive (the
    // node's registry does not exist here, so a lookup would fail).
    let graph = HashMap::from([(
        "recipe-only".to_string(),
        node(package(Some(false), None))
    )]);

    let plan = create_install_plan(&graph, None, false).expect("plan");

    assert!(matches!(
        plan.get("recipe-only"),
        Some(InstallAction::BuildAndInstall)
    ));
}

#[test]
fn build_command_skips_recipe_only_packages() {
    for flag in ["zpa = false,", "no_zpa = true,"] {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        ctx.set_current_dir(&root);
        ctx.set_env_var("HOME", &root);

        let pkg_lua = write_pkg(&root, flag);
        let out = root.join("out");
        fs::create_dir_all(&out).expect("create output dir");

        zoi::cmd::package::build::run(build_args(pkg_lua, out.clone()))
            .expect("skipping a recipe-only package is not an error");

        let produced: Vec<_> = fs::read_dir(&out)
            .expect("read output dir")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            produced.is_empty(),
            "no archive or bundle may be produced for {flag}: {produced:?}"
        );
    }
}

#[test]
fn bundle_skips_recipe_only_packages() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);

    let pkg_lua = write_pkg(&root, "zpa = false,");
    let out = root.join("out");
    fs::create_dir_all(&out).expect("create output dir");

    let bundle = zoi::pkg::package::bundle::run(
        &pkg_lua,
        Some(&out),
        None,
        types::SignMode::Embed,
        None,
        None
    )
    .expect("bundling a recipe-only package is not an error");

    assert!(bundle.as_os_str().is_empty(), "no .zsa may be written");
    assert!(
        !out.join("recipe-only-1.0.0-1.zsa").exists(),
        "no .zsa may be written"
    );
}
