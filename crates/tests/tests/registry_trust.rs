//! A registry's keys are pinned by fingerprint the first time it is synced,
//! so its archives must be signed and a later `repo.yaml` change does not
//! change whom Zoi trusts.

use std::path::Path;

use tempfile::tempdir;
use zoi_core::pgp::{self, sequoia_openpgp as openpgp};
use zoi_core::types::{Registry, RepoConfig};

mod common;

use openpgp::cert::CertBuilder;
use openpgp::serialize::SerializeInto;

/// Generates a key and stores it in the keyring as `name`, returning its
/// fingerprint.
fn store_key(name: &str) -> String {
    let (cert, _) = CertBuilder::general_purpose([format!("<{name}@test>")])
        .generate()
        .expect("certificate should generate");
    let armored = cert.armored().to_vec().expect("certificate should armor");
    pgp::add_key_from_bytes(&armored, name, true).expect("key should store");
    cert.fingerprint().to_hex()
}

/// Points Zoi's user data directory (and keyring) at `dir`.
fn isolate_keyring(ctx: &mut common::TestContextGuard, dir: &Path) {
    ctx.set_env_var("HOME", dir.join("home"));
    ctx.set_env_var("XDG_DATA_HOME", dir.join("data"));
}

/// A `repo.yaml` listing keys named `keys`.
fn repo_config(keys: &[&str]) -> RepoConfig {
    let pgp = keys.iter().fold(String::new(), |mut out, name| {
        use std::fmt::Write as _;
        let _ = write!(
            out,
            "  - name: {name}\n    key: https://example.invalid/{name}.asc\n"
        );
        out
    });
    serde_yaml::from_str(&format!(
        "version: \"1\"\nname: third\ndescription: test\npgp:\n{pgp}repos: \
         []\n"
    ))
    .expect("repo.yaml should parse")
}

/// A registry with `authorities`.
fn registry(authorities: Option<Vec<String>>) -> Registry {
    Registry {
        handle: "third".to_string(),
        url: "https://example.invalid/third.git".to_string(),
        name: None,
        description: None,
        advisory_prefix: None,
        authorities,
        signing_keys: None
    }
}

#[test]
fn first_sync_pins_listed_keys_and_later_syncs_keep_them() {
    if zoi_core::utils::is_effective_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, dir.path());
    let first = store_key("third-main");

    // First sync: the listed key becomes the registry's signing key, not an
    // authority (which would also require signed commits).
    let mut reg = registry(None);
    assert!(zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&["third-main"]),
        None
    ));
    assert_eq!(reg.signing_keys, Some(vec![first.clone()]));
    assert_eq!(reg.authorities, None);

    // A key added to repo.yaml later is not trusted by that alone.
    store_key("third-new");
    assert!(!zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&["third-main", "third-new"]),
        None
    ));
    assert_eq!(reg.signing_keys, Some(vec![first]));

    // A registry with authorities (the official one) gets no signing keys.
    let mut official = registry(Some(vec!["third-main".to_string()]));
    assert!(!zoi_sync::pin_registry_keys(
        &mut official,
        &repo_config(&["third-main"]),
        None
    ));
    assert_eq!(official.signing_keys, None);
}

#[test]
fn keys_missing_from_the_keyring_are_not_pinned() {
    if zoi_core::utils::is_effective_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, dir.path());

    let mut reg = registry(None);
    assert!(!zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&["never-imported"]),
        None
    ));
    assert_eq!(reg.signing_keys, None);
    // No keys listed: nothing to pin, the registry stays unsigned.
    assert!(!zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&[]),
        None
    ));
}

#[test]
fn a_key_another_registry_stored_under_the_same_name_is_not_pinned() {
    if zoi_core::utils::is_effective_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, dir.path());
    store_key("packages");
    let source = pgp::get_pgp_dir()
        .expect("keyring")
        .join(".packages.source");
    std::fs::write(&source, "https://other.invalid/packages.asc")
        .expect("where the key came from");

    let mut reg = registry(None);
    assert!(!zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&["packages"]),
        None
    ));
    assert_eq!(reg.signing_keys, None);

    // Its own key of that name is kept apart, and pinned.
    let own = store_key("third-packages");
    let source = pgp::get_pgp_dir()
        .expect("keyring")
        .join(".third-packages.source");
    std::fs::write(&source, "https://example.invalid/packages.asc")
        .expect("where the key came from");
    assert!(zoi_sync::pin_registry_keys(
        &mut reg,
        &repo_config(&["packages"]),
        None
    ));
    assert_eq!(reg.signing_keys, Some(vec![own]));
}
