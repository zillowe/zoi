//! Hooks bundled by a split package come from a verified package when every
//! sub-package installed from it was verified.
//!
//! Split packages record each sub-package in `manifest-<sub>.json`; only
//! `manifest.json` used to be read, so their hooks (glibc's, systemd's) were
//! always treated as untrusted and asked for confirmation.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::hooks::global::package_signature_verified;

fn write(dir: &Path, name: &str, verified: bool) {
    fs::write(
        dir.join(name),
        format!(r#"{{"name": "glibc", "signature_verified": {verified}}}"#)
    )
    .expect("write manifest");
}

#[test]
fn a_verified_split_package_is_verified() {
    let tmp = tempdir().expect("tempdir");
    write(tmp.path(), "manifest-main.json", true);
    write(tmp.path(), "manifest-locales.json", true);
    assert!(package_signature_verified(tmp.path(), false));
}

#[test]
fn one_unverified_sub_package_is_enough_to_distrust_the_hooks() {
    let tmp = tempdir().expect("tempdir");
    write(tmp.path(), "manifest-main.json", true);
    write(tmp.path(), "manifest-lib32.json", false);
    assert!(!package_signature_verified(tmp.path(), false));
}

#[test]
fn single_packages_and_missing_manifests() {
    let tmp = tempdir().expect("tempdir");
    assert!(
        !package_signature_verified(tmp.path(), false),
        "no manifest: not verified"
    );
    write(tmp.path(), "manifest.json", true);
    assert!(package_signature_verified(tmp.path(), false));
    // Other JSON files in the version directory are not manifests.
    fs::write(tmp.path().join("files.json"), "{}").expect("write");
    assert!(package_signature_verified(tmp.path(), false));
}
