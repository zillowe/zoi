//! The master key behind `ZOISEC:` values.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use common::TestContextGuard;
use zoi_core::utils::get_user_state_dir;
use zoi_system::secret::{
    decrypt_secret, encrypt_secret, export_master_key, import_master_key
};

/// The permission bits of the file at `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

/// The master key's file.
fn key_file() -> PathBuf {
    get_user_state_dir()
        .expect("state directory")
        .join("master.key")
}

#[test]
fn decrypting_without_a_key_makes_none() {
    let _guard = TestContextGuard::acquire();
    let secret = encrypt_secret("hunter2").expect("encrypt");
    assert_eq!(decrypt_secret(&secret).expect("decrypt"), "hunter2");
    assert_eq!(mode(&key_file()), 0o600);

    fs::remove_file(key_file()).expect("rm");
    let error = decrypt_secret(&secret).expect_err("no key");
    assert!(error.to_string().contains("import-key"), "{error}");
    assert!(!key_file().exists());
}

#[test]
fn importing_a_key_keeps_the_old_one() {
    let _guard = TestContextGuard::acquire();
    let old_secret = encrypt_secret("old").expect("encrypt");
    let old = export_master_key().expect("export");
    fs::remove_file(key_file()).expect("rm");
    let new_secret = encrypt_secret("new").expect("encrypt");

    // The same key again is nothing to keep.
    let new = export_master_key().expect("export");
    import_master_key(&new).expect("import");
    let backup = key_file().with_file_name("master.key.bak");
    assert!(!backup.exists());

    let bytes = fs::read(key_file()).expect("key");
    import_master_key(&old).expect("import");
    assert_eq!(decrypt_secret(&old_secret).expect("decrypt"), "old");
    assert!(decrypt_secret(&new_secret).is_err());
    assert_eq!(fs::read(&backup).expect("backup"), bytes);
    assert_eq!(mode(&backup), 0o600);
    assert_eq!(mode(&key_file()), 0o600);
}
