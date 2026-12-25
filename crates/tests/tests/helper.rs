//! Tests for Zoi internal helper functions.

use std::io::Write;
use std::path::PathBuf;

use zoi::pkg::helper;

#[test]
fn test_helper_get_hash_sha256() {
    let mut temp_file =
        tempfile::NamedTempFile::new().expect("Failed to create temp file");
    write!(temp_file, "hello world").expect("Failed to write");
    let file_path = temp_file.path().to_str().expect("unwrap failed");

    let hash = helper::get_hash(file_path, helper::HashType::Sha256)
        .expect("get_hash failed");
    assert_eq!(
        hash,
        "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
    );
}

#[test]
fn test_helper_get_hash_sha512() {
    let mut temp_file =
        tempfile::NamedTempFile::new().expect("Failed to create temp file");
    write!(temp_file, "hello world").expect("Failed to write");
    let file_path = temp_file.path().to_str().expect("unwrap failed");

    let hash = helper::get_hash(file_path, helper::HashType::Sha512)
        .expect("get_hash failed");
    assert_eq!(
        hash,
        "309ecc489c12d6eb4cc40f50c902f2b4d0ed77ee511a7c7a9bcd3ca86d4cd86f989dd35bc5ff499670da34255b45b0cfd830e81f605dcf7dc5542e93ae9cd76f"
    );
}

#[test]
fn test_helper_validate_registry_yaml() {
    let res =
        helper::validate::run(&PathBuf::from("tests/assets/zoidberg.yaml"));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_hook_yaml() {
    let res =
        helper::validate::run(&PathBuf::from("tests/assets/test.hook.yaml"));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_packages_json() {
    let res =
        helper::validate::run(&PathBuf::from("tests/assets/packages.json"));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_repo_yaml() {
    let res = helper::validate::run(&PathBuf::from("tests/assets/repo.yaml"));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_advisories_json() {
    let res =
        helper::validate::run(&PathBuf::from("tests/assets/advisories.json"));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_sec_yaml() {
    let res = helper::validate::run(&PathBuf::from(
        "tests/assets/ZSA-2026-D0042.sec.yaml"
    ));
    assert!(res.is_ok(), "Validation failed: {res:?}");
}

#[test]
fn test_helper_validate_invalid_file() {
    let mut temp_file =
        tempfile::NamedTempFile::new().expect("Failed to create temp file");
    write!(temp_file, "invalid content").expect("Failed to write");

    let res = helper::validate::run(temp_file.path());
    assert!(res.is_err(), "Expected validation to fail");
    assert!(
        res.expect_err("unwrap_err failed")
            .to_string()
            .contains("Unsupported file extension")
    );
}

/// `zoi helper validate` accepts a `.pkg.lua` recipe, as documented, and
/// reports a broken one.
#[test]
fn test_helper_validate_package_recipe() {
    let dir = tempfile::tempdir().expect("temp dir");
    let good = dir.path().join("hello.pkg.lua");
    std::fs::write(
        &good,
        "metadata({ name = 'hello', repo = 'community', version = '1.0.0', \
         description = 'Hello', maintainer = { name = 'Test', email = \
         'test@example.com' }, types = { 'source' } })\n"
    )
    .expect("write");
    helper::validate::run(&good).expect("a valid recipe should validate");

    let bad = dir.path().join("broken.pkg.lua");
    std::fs::write(&bad, "metadata({ name = ").expect("write");
    assert!(helper::validate::run(&bad).is_err());
}

/// The input of a root helper is judged by the file, not by where it is:
/// the caller's temp directory is often not root's.
#[test]
fn test_helper_reads_input_outside_the_temp_dir() {
    let dir = tempfile::tempdir_in(
        std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo")
    )
    .expect("directory outside the temp directory");
    let mut input =
        tempfile::NamedTempFile::new_in(dir.path()).expect("input file");
    write!(input, "{{}}").expect("write");
    assert_eq!(
        helper::read_temp_input(input.path()).expect("readable input"),
        "{}"
    );
    assert!(helper::read_temp_input(dir.path()).is_err());
}

/// An input another user could have planted or changed is refused.
#[cfg(unix)]
#[test]
fn test_helper_refuses_links_and_writable_input() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temp dir");
    let input = dir.path().join("input.json");
    std::fs::write(&input, "{}").expect("write");
    std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o600))
        .expect("chmod");
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&input, &link).expect("symlink");
    assert!(helper::read_temp_input(&input).is_ok());
    assert!(helper::read_temp_input(&link).is_err());

    std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o666))
        .expect("chmod");
    assert!(helper::read_temp_input(&input).is_err());
}
