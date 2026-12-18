//! Offline package sets: a set is opened only once its registry snapshot
//! verifies against the registry's authorities and its index belongs to
//! that snapshot.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi_core::pgp::{self, sequoia_openpgp as openpgp};
use zoi_sync::offline_set::{self, Manifest, SetRegistry, Transport};
use zoi_sync::zrepo;

mod common;

use openpgp::cert::CertBuilder;
use openpgp::serialize::SerializeInto;

/// Zoi's keyring in `dir` for one test, back to the default when dropped.
/// Run as root (as on CI), Zoi keeps its keyring in the system data
/// directory, which `XDG_DATA_HOME` does not move: without this the tests'
/// keys, stored under the same names, would meet there.
struct KeyringGuard;

impl KeyringGuard {
    /// Points the keyring at `dir`.
    fn new(dir: &Path) -> Self {
        pgp::set_pgp_dir_override(Some(dir.to_path_buf()));
        Self
    }
}

impl Drop for KeyringGuard {
    fn drop(&mut self) {
        pgp::set_pgp_dir_override(None);
    }
}

/// A registry tree with one recipe.
fn registry_tree(root: &Path, version: &str) {
    fs::create_dir_all(root.join("main/hello")).expect("tree");
    fs::write(
        root.join("repo.yaml"),
        "version: \"2\"\nname: testreg\ndescription: A test registry\ngit: \
         []\nrepos: []\n"
    )
    .expect("repo.yaml");
    fs::write(
        root.join("main/hello/hello.pkg.lua"),
        format!(
            "metadata({{name=\"hello\",repo=\"main\",version=\"{version}\"}})\\
             \
             n"
        )
    )
    .expect("recipe");
}

/// A signing key: its secret key file and its public key bytes.
struct Signer {
    /// The secret key, for `pgp::sign_detached`.
    secret: std::path::PathBuf,
    /// The armored public key.
    public: Vec<u8>,
    /// Its fingerprint.
    fingerprint: String
}

/// Generates a signing key whose secret part is written into `dir`.
fn signer(dir: &Path, name: &str) -> Signer {
    let (cert, _) = CertBuilder::general_purpose([format!("<{name}@test>")])
        .generate()
        .expect("certificate");
    let secret = dir.join(format!("{name}.secret.asc"));
    fs::write(&secret, cert.as_tsk().armored().to_vec().expect("tsk"))
        .expect("secret key");
    Signer {
        secret,
        public: cert.armored().to_vec().expect("public key"),
        fingerprint: cert.fingerprint().to_hex()
    }
}

/// Writes a package set into `set` holding registry `testreg` (a snapshot
/// of `tree` signed by `by`, an index bound to it), trusting
/// `authority`'s key. Returns the snapshot's hash.
fn write_set(
    set: &Path,
    tree: &Path,
    by: &Signer,
    authority: &Signer
) -> String {
    let db_dir = set.join(offline_set::DB_DIR);
    fs::create_dir_all(&db_dir).expect("db dir");
    let snapshot = zrepo::base_artifact_path(&db_dir, "testreg");
    zrepo::create_zrepo(tree, &snapshot, None).expect("snapshot");
    pgp::sign_detached(
        &snapshot,
        &zrepo::signature_path(&snapshot),
        &by.secret.to_string_lossy()
    )
    .expect("signature");
    let hash = zoi_core::hash::calculate_file_hash(
        &snapshot,
        zoi_core::hash::DEFAULT_ALGORITHM
    )
    .expect("hash");
    let conn = zoi_db::open_connection_in(&db_dir, "testreg").expect("index");
    zoi_db::set_meta(&conn, zrepo::ZREPO_HASH_META_KEY, &hash).expect("meta");
    drop(conn);
    zoi_db::close_cached_connections();
    fs::create_dir_all(set.join(offline_set::KEYS_DIR)).expect("keys");
    fs::write(set.join("keys/testreg-signer.asc"), &authority.public)
        .expect("public key");
    let mut manifest = Manifest::new();
    manifest.registries.push(SetRegistry {
        handle: "testreg".to_string(),
        url: "https://example.invalid/testreg/repo.yaml".to_string(),
        default: false,
        transport: Transport::Zrepo,
        authorities: Some(vec![authority.fingerprint.clone()]),
        signing_keys: None,
        snapshot_sha512: Some(hash.clone())
    });
    offline_set::write_manifest(set, &manifest).expect("manifest");
    hash
}

#[test]
fn a_signed_set_opens_into_a_working_database() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    let tree = tmp.path().join("tree");
    registry_tree(&tree, "1.0");
    let key = signer(tmp.path(), "testreg-signer");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &key, &key);

    let opened = offline_set::open(&set, false).expect("the set opens");
    assert!(opened.db_root.join("testreg/repo.yaml").is_file());
    assert!(
        opened
            .db_root
            .join("testreg/main/hello/hello.pkg.lua")
            .is_file()
    );
    assert!(opened.db_root.join("testreg.db").is_file());
    assert_eq!(opened.archives, set.join(offline_set::ARCHIVES_DIR));
    // The key the registry is verified by is now in the keyring.
    assert_eq!(
        pgp::get_certs_by_name_or_fingerprint(std::slice::from_ref(
            &key.fingerprint
        ))
        .expect("certificate")
        .len(),
        1
    );
}

#[test]
fn a_set_signed_by_another_key_is_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    let tree = tmp.path().join("tree");
    registry_tree(&tree, "1.0");
    let authority = signer(tmp.path(), "testreg-signer");
    let intruder = signer(tmp.path(), "intruder");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &intruder, &authority);
    let error = offline_set::open(&set, false).expect_err("wrong signer");
    assert!(error.to_string().contains("does not verify"), "{error:#}");
}

#[test]
fn a_swapped_snapshot_or_index_is_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    let key = signer(tmp.path(), "testreg-signer");
    let tree = tmp.path().join("tree");
    registry_tree(&tree, "1.0");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &key, &key);

    // Another validly signed snapshot than the manifest records.
    let newer = tmp.path().join("newer");
    registry_tree(&newer, "2.0");
    let other = tmp.path().join("other");
    write_set(&other, &newer, &key, &key);
    for file in ["testreg.zrepo", "testreg.zrepo.sig"] {
        fs::copy(other.join("db").join(file), set.join("db").join(file))
            .expect("swap");
    }
    let error = offline_set::open(&set, false).expect_err("swapped snapshot");
    assert!(
        error
            .to_string()
            .contains("not the one the package set's manifest"),
        "{error:#}"
    );

    // The manifest rewritten to match, but the index built from another
    // snapshot.
    let mut manifest = offline_set::read_manifest(&set).expect("manifest");
    if let Some(registry) = manifest.registries.first_mut() {
        registry.snapshot_sha512 = offline_set::read_manifest(&other)
            .expect("other manifest")
            .registries
            .first()
            .and_then(|r| r.snapshot_sha512.clone());
    }
    offline_set::write_manifest(&set, &manifest).expect("manifest");
    let error = offline_set::open(&set, false).expect_err("stale index");
    assert!(
        error
            .to_string()
            .contains("was not built from its snapshot"),
        "{error:#}"
    );
}

#[test]
fn an_unsigned_snapshot_of_a_registry_with_authorities_is_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    let key = signer(tmp.path(), "testreg-signer");
    let tree = tmp.path().join("tree");
    registry_tree(&tree, "1.0");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &key, &key);
    fs::remove_file(set.join("db/testreg.zrepo.sig")).expect("unsign");
    let error = offline_set::open(&set, false).expect_err("unsigned");
    assert!(error.to_string().contains("has no signature"), "{error:#}");
}
