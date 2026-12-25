//! The master key behind `ZOISEC:` values, and what `zoi home apply` writes
//! with them.
#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use common::TestContextGuard;
use zoi_core::utils::{get_user_config_dir, get_user_home, get_user_state_dir};
use zoi_system::home::{HomeConfig, apply_home_config};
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

#[test]
fn the_environment_file_is_private_and_sorted() {
    let _guard = TestContextGuard::acquire();
    let env = get_user_config_dir().expect("config directory").join("env");
    fs::create_dir_all(env.parent().expect("parent")).expect("mkdir");
    fs::write(&env, "old").expect("write");
    fs::set_permissions(&env, fs::Permissions::from_mode(0o644))
        .expect("chmod");

    let config = HomeConfig {
        env: HashMap::from([
            ("B".to_string(), encrypt_secret("two").expect("encrypt")),
            ("A".to_string(), "one".to_string()),
            ("C".to_string(), "three".to_string())
        ]),
        ..HomeConfig::default()
    };
    apply_home_config(&config).expect("apply");
    assert_eq!(mode(&env), 0o600);
    let text = fs::read_to_string(&env).expect("env");
    assert!(
        text.ends_with("export A='one'\nexport B='two'\nexport C='three'\n"),
        "{text}"
    );
}

#[test]
fn a_dotfile_without_its_source_stops_nothing_else() {
    let _guard = TestContextGuard::acquire();
    let home = get_user_home().expect("home");
    fs::write(home.join(".zshrc"), "mine").expect("write");
    fs::write(home.join("real"), "vim").expect("write");

    let config = HomeConfig {
        dotfiles: HashMap::from([
            (".zshrc".to_string(), "~/dotfile/zshrc".to_string()),
            (".vimrc".to_string(), "~/real".to_string())
        ]),
        env: HashMap::from([("A".to_string(), "one".to_string())]),
        ..HomeConfig::default()
    };
    let error = apply_home_config(&config).expect_err("no such source");
    assert!(error.to_string().contains("does not exist"), "{error}");
    assert_eq!(
        fs::read_to_string(home.join(".zshrc")).expect("still there"),
        "mine"
    );
    assert!(!home.join(".zshrc.zoi-bak").exists());
    assert!(home.join(".vimrc").is_symlink());
    let env = get_user_config_dir().expect("config directory").join("env");
    assert!(env.exists());
}
