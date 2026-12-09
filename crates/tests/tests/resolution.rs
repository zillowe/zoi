//! Integration tests for general package resolution logic.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::{config, resolve, types};

mod common;

#[test]
fn test_parse_source_string_basic() {
    let req = resolve::parse_source_string("hello").expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, None);
    assert_eq!(req.handle, None);
    assert_eq!(req.version_spec, None);
}

#[test]
fn test_parse_source_string_repo() {
    let req = resolve::parse_source_string("@community/hello")
        .expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, Some("community".to_string()));
    assert_eq!(req.handle, None);
}

#[test]
fn test_parse_source_string_nested_repo() {
    // The name is the last component; the rest is the nested repository, as
    // installed manifests and lockfiles record it.
    let req =
        resolve::parse_source_string("#zoidberg@core/python/six:dev@1.17.0")
            .expect("unwrap failed");
    assert_eq!(req.name, "six");
    assert_eq!(req.repo, Some("core/python".to_string()));
    assert_eq!(req.sub_package, Some("dev".to_string()));
    assert_eq!(req.version_spec, Some("1.17.0".to_string()));

    // A package named like a nested repository stays a package.
    let req =
        resolve::parse_source_string("@core/python").expect("unwrap failed");
    assert_eq!(req.name, "python");
    assert_eq!(req.repo, Some("core".to_string()));
}

#[test]
fn test_parse_source_string_handle() {
    let req = resolve::parse_source_string("#zoidberg@core/hello")
        .expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, Some("core".to_string()));
    assert_eq!(req.handle, Some("zoidberg".to_string()));
}

#[test]
fn test_parse_source_string_version() {
    let req =
        resolve::parse_source_string("hello@1.2.3").expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.version_spec, Some("1.2.3".to_string()));
}

#[test]
fn test_parse_source_string_subpackage() {
    let req =
        resolve::parse_source_string("linux:headers").expect("unwrap failed");
    assert_eq!(req.name, "linux");
    assert_eq!(req.sub_package, Some("headers".to_string()));
}

#[test]
fn test_parse_source_string_complex() {
    let req = resolve::parse_source_string("#my-reg@extra/pkg:sub@v2.0.0")
        .expect("unwrap failed");
    assert_eq!(req.handle, Some("my-reg".to_string()));
    assert_eq!(req.repo, Some("extra".to_string()));
    assert_eq!(req.name, "pkg");
    assert_eq!(req.sub_package, Some("sub".to_string()));
    assert_eq!(req.version_spec, Some("v2.0.0".to_string()));
}

#[test]
fn test_parse_source_string_local_file_with_relative_prefix() {
    let req =
        resolve::parse_source_string("./athas.pkg.lua").expect("unwrap failed");
    assert_eq!(req.name, "athas");
    assert_eq!(req.repo, None);
    assert_eq!(req.handle, None);
    assert_eq!(req.version_spec, None);
}

#[test]
fn test_parse_source_string_local_file_with_version_and_subpackage() {
    let req = resolve::parse_source_string("athas.pkg.lua:dev@1.2.3")
        .expect("unwrap failed");
    assert_eq!(req.name, "athas");
    assert_eq!(req.sub_package, Some("dev".to_string()));
    assert_eq!(req.version_spec, Some("1.2.3".to_string()));
}

#[test]
fn test_parse_source_string_nested_local_file_with_version() {
    let req = resolve::parse_source_string("tests/assets/test.pkg.lua@1.0.0")
        .expect("unwrap failed");
    assert_eq!(req.name, "test");
    assert_eq!(req.sub_package, None);
    assert_eq!(req.version_spec, Some("1.0.0".to_string()));
}

#[test]
fn test_resolve_requested_version_spec_local_channel_stable() {
    let version = resolve::resolve_requested_version_spec(
        "tests/assets/test_channels.pkg.lua@stable",
        None,
        true,
        true
    )
    .expect("unwrap failed");
    assert_eq!(version, Some("1.0.0".to_string()));
}

#[test]
fn test_resolve_requested_version_spec_local_channel_alpha() {
    let version = resolve::resolve_requested_version_spec(
        "tests/assets/test_channels.pkg.lua@alpha",
        None,
        true,
        true
    )
    .expect("unwrap failed");
    assert_eq!(version, Some("1.1.0-alpha".to_string()));
}

#[test]
fn test_resolve_package_defaults_deterministically_without_stable() {
    let (_, version, _, _, _, _, _) = resolve::resolve_package_and_version(
        "tests/assets/test_no_stable.pkg.lua",
        None,
        true,
        true
    )
    .expect("package should resolve");
    assert_eq!(version, "1.0.0-alpha".to_string());
}

#[test]
fn test_resolve_requested_version_spec_registry_channel_and_exact() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home should be created");

    let db_dir = root.join("db");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        default_registry: Some(types::Registry {
            handle: "testreg".to_string(),
            url: "https://example.invalid/testreg.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        repos: vec!["core".to_string()],
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config should write");

    // The resolver only treats a directory as a synced registry when it
    // carries a `repo.yaml`/`packages.json` marker at its root.
    let reg_root = db_dir.join("testreg");
    fs::create_dir_all(&reg_root).expect("reg dir should be created");
    fs::write(
        reg_root.join("repo.yaml"),
        "name: testreg\nhandle: testreg\n"
    )
    .expect("repo.yaml should write");

    let pkg_dir = db_dir
        .join("testreg")
        .join("core")
        .join("registry-channels");
    fs::create_dir_all(&pkg_dir).expect("pkg dir should be created");
    fs::write(
        pkg_dir.join("registry-channels.pkg.lua"),
        r#"metadata({
  name = "registry-channels",
  repo = "core",
  versions = {
    stable = "4.0.0",
    alpha = "4.1.0-alpha",
  },
  description = "Registry channel test",
  maintainer = { name = "Zoi", email = "zoi@example.com" },
  types = { "source" },
})"#
    )
    .expect("pkg.lua should write");

    let stable = resolve::resolve_requested_version_spec(
        "registry-channels@stable",
        None,
        true,
        true
    )
    .expect("stable should resolve");
    assert_eq!(stable, Some("4.0.0".to_string()));

    let alpha = resolve::resolve_requested_version_spec(
        "registry-channels@alpha",
        None,
        true,
        true
    )
    .expect("alpha should resolve");
    assert_eq!(alpha, Some("4.1.0-alpha".to_string()));

    let exact = resolve::resolve_requested_version_spec(
        "registry-channels@4.0.0",
        None,
        true,
        true
    )
    .expect("exact should resolve");
    assert_eq!(exact, Some("4.0.0".to_string()));
}
