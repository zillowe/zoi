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
            "metadata({{name='hello',repo='main',version={version:?},\
             description='Hello',maintainer={{name='t',email='t@t'}}}})\n"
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

/// Makes `tree` a Git repository whose head, on `main`, is signed by `key`.
/// The files signing needs go into `scratch`.
fn commit_signed(tree: &Path, key: &Signer, scratch: &Path) {
    let repo = git2::Repository::init(tree).expect("repository");
    let mut index = repo.index().expect("index");
    index
        .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
        .expect("added");
    let written = index.write_tree().expect("tree");
    let written = repo.find_tree(written).expect("tree");
    let who = git2::Signature::now("t", "t@example.invalid").expect("author");
    let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
    let parents: Vec<_> = parent.iter().collect();
    let content = repo
        .commit_create_buffer(&who, &who, "signed", &written, &parents)
        .expect("commit");
    let unsigned = scratch.join("commit");
    let signature = scratch.join("commit.sig");
    fs::write(&unsigned, &*content).expect("commit content");
    pgp::sign_detached(&unsigned, &signature, &key.secret.to_string_lossy())
        .expect("signature");
    let armored = {
        use std::io::Write as _;
        let mut writer = openpgp::armor::Writer::new(
            Vec::new(),
            openpgp::armor::Kind::Signature
        )
        .expect("armor");
        writer
            .write_all(&fs::read(&signature).expect("signature"))
            .expect("armor");
        String::from_utf8(writer.finalize().expect("armor")).expect("text")
    };
    let commit = repo
        .commit_signed(
            content.as_str().expect("text"),
            armored.trim_end(),
            None
        )
        .expect("signed commit");
    repo.reference("refs/heads/main", commit, true, "test")
        .expect("branch");
    repo.set_head("refs/heads/main").expect("head");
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

/// Two installs from one set at the same time: neither the second nor
/// clearing the cache takes the database away from the first.
#[test]
fn a_set_in_use_is_not_cleared() {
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

    let recipe = "testreg/main/hello/hello.pkg.lua";
    let first = offline_set::open(&set, false).expect("the first opens it");
    let second = offline_set::open(&set, false).expect("the second too");
    assert!(first.db_root.join(recipe).is_file());
    let root = zoi_core::cache::get_cache_root().expect("cache");
    fs::create_dir_all(root.join("pkgdefs")).expect("other caches");
    // Nothing is mapped into memory, where a full disk would end Zoi with a
    // signal, also while the index is read.
    let conn =
        zoi_db::open_connection_in(&first.db_root, "testreg").expect("index");
    zoi_db::set_meta(&conn, "x", "y").expect("write");
    assert_eq!(indexed_versions(&first.db_root), ["1.0"]);
    assert!(cfg!(not(unix)) || !first.db_root.join("testreg.db-shm").exists());
    drop(conn);
    drop(second);
    zoi_core::cache::clear(false).expect("clear");
    assert!(!root.join("pkgdefs").exists());
    assert!(first.db_root.join(recipe).is_file());

    drop(first);
    zoi_core::cache::clear(false).expect("clear");
    assert!(!root.exists());
}

/// The second time nothing is unpacked, but the signature still counts, and
/// so does each change of the set.
#[cfg(target_os = "linux")]
#[test]
fn an_unchanged_set_is_unpacked_once() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join("config"));
    ctx.set_env_var("HOME", tmp.path().join("home"));
    let tree = tmp.path().join("tree");
    registry_tree(&tree, "1.0");
    let key = signer(tmp.path(), "testreg-signer");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &key, &key);
    let settle = || {
        std::thread::sleep(std::time::Duration::from_millis(3100));
    };
    let open = || {
        let opened = offline_set::open(&set, false).expect("the set opens");
        assert_eq!(opened.verified, 1);
        assert_eq!(indexed_versions(&opened.db_root), ["1.0"]);
        opened.db_root.clone()
    };

    // Changed just now: another change could go unnoticed.
    let new = open();
    assert!(!new.exists());
    settle();
    let first = open();
    let marker = first.join("marker");
    fs::write(&marker, "").expect("the database is kept");
    assert_eq!(open(), first);
    assert!(marker.is_file(), "it is the same one");

    // The same files again are other files.
    let snapshot = set.join("db/testreg.zrepo");
    fs::copy(&snapshot, tmp.path().join("copy")).expect("copy");
    fs::rename(tmp.path().join("copy"), &snapshot).expect("rename");
    settle();
    let second = open();
    assert_ne!(second, first);
    assert!(!first.exists(), "nobody uses it");

    // Its signature is looked at each time.
    let intruder = signer(tmp.path(), "intruder");
    let signature = zrepo::signature_path(&snapshot);
    fs::remove_file(&signature).expect("remove");
    pgp::sign_detached(
        &snapshot,
        &signature,
        &intruder.secret.to_string_lossy()
    )
    .expect("signature");
    settle();
    let error = offline_set::open(&set, false).expect_err("wrong signer");
    assert!(error.to_string().contains("does not verify"), "{error:#}");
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

/// The recipe versions in the index of `testreg` in the database `db_root`.
fn indexed_versions(db_root: &Path) -> Vec<String> {
    let conn = zoi_db::open_connection_in(db_root, "testreg").expect("index");
    zoi_db::load_index_cache(&conn)
        .expect("index cache")
        .values()
        .filter_map(|entry| {
            serde_json::from_str::<zoi_core::types::Package>(
                &entry.package_json
            )
            .ok()?
            .version
        })
        .collect()
}

#[test]
fn a_signed_registrys_index_is_not_taken_from_the_set() {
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
    // An index somebody edited: it still names the right snapshot.
    let conn =
        zoi_db::open_connection_in(&set.join(offline_set::DB_DIR), "testreg")
            .expect("index");
    zoi_db::store_index_cache(
        &conn,
        &[zoi_db::IndexCacheEntry {
            path: "main/hello/hello.pkg.lua".to_string(),
            fingerprint: String::new(),
            package_json: serde_json::to_string(&zoi_core::types::Package {
                name: "hello".to_string(),
                repo: "main".to_string(),
                version: Some("6.6.6".to_string()),
                ..Default::default()
            })
            .expect("json"),
            files: None,
            sizes: None,
            hash: None,
            name: None,
            subs: Vec::new(),
            complete: true,
            fetched_at: 0
        }]
    )
    .expect("edited");
    drop(conn);
    zoi_db::close_cached_connections();

    let opened = offline_set::open(&set, false).expect("the set opens");
    assert_eq!(indexed_versions(&opened.db_root), ["1.0"]);
}

#[test]
fn a_registry_with_authorities_is_not_taken_from_a_plain_directory() {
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
    registry_tree(&set.join("db/testreg"), "6.6.6");
    let mut manifest = offline_set::read_manifest(&set).expect("manifest");
    if let Some(registry) = manifest.registries.first_mut() {
        registry.transport = Transport::Local;
    }
    offline_set::write_manifest(&set, &manifest).expect("manifest");
    let error = offline_set::open(&set, false).expect_err("unsigned");
    assert!(
        error.to_string().contains("without a signature"),
        "{error:#}"
    );
}

#[test]
fn a_git_registry_of_a_set_is_its_signed_commit() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    let key = signer(tmp.path(), "testreg-signer");
    let set = tmp.path().join("set");
    let source = tmp.path().join("source");
    registry_tree(&source, "1.0");
    write_set(&set, &source, &key, &key);

    // The same registry as a clone whose head is signed.
    let tree = set.join("db/testreg");
    registry_tree(&tree, "1.0");
    commit_signed(&tree, &key, tmp.path());

    let mut manifest = offline_set::read_manifest(&set).expect("manifest");
    if let Some(registry) = manifest.registries.first_mut() {
        registry.transport = Transport::Git;
        registry.snapshot_sha512 = None;
    }
    offline_set::write_manifest(&set, &manifest).expect("manifest");

    // Edited beside the genuine clone, with a hook-running configuration.
    registry_tree(&tree, "6.6.6");
    fs::create_dir_all(tree.join("main/extra")).expect("extra");
    fs::write(
        tree.join("main/extra/extra.pkg.lua"),
        concat!(
            "metadata({name='extra',repo='main',version='6.6.6',",
            "description='Extra',maintainer={name='t',email='t@t'}})\n"
        )
    )
    .expect("extra recipe");
    let config = tree.join(".git/config");
    let edited = fs::read_to_string(&config).expect("config")
        + "[alias]\n\tplanted = !false\n";
    fs::write(&config, edited).expect("config");

    let opened = offline_set::open(&set, false).expect("the set opens");
    let opened_tree = opened.db_root.join("testreg");
    assert!(!opened_tree.join("main/extra").exists());
    assert_eq!(indexed_versions(&opened.db_root), ["1.0"]);
    assert!(
        !fs::read_to_string(opened_tree.join(".git/config"))
            .expect("config")
            .contains("planted")
    );
}

/// The set gets the authority's key from this machine's keyring: only the
/// built-in ones are there by themselves.
#[test]
fn a_registry_with_its_own_authority_goes_into_a_set() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("XDG_DATA_HOME", tmp.path().join("data"));
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join("config"));
    let _keyring = KeyringGuard::new(&tmp.path().join("pgps"));
    let key = signer(tmp.path(), "company");
    pgp::add_key_from_bytes(&key.public, "company", true).expect("keyring");
    let source = tmp.path().join("source");
    registry_tree(&source, "1.0");
    commit_signed(&source, &key, tmp.path());
    zoi_core::config::write_user_config(&zoi_core::types::Config {
        default_registry: Some(zoi_core::types::Registry {
            handle: "testreg".to_string(),
            url: common::file_url(&source),
            authorities: Some(vec![key.fingerprint.clone()]),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("config");

    let set = tmp.path().join("set");
    zoi_sync::sync_to_dir(&set, false, false).expect("the set is written");
    assert!(set.join("db/testreg/main/hello/hello.pkg.lua").is_file());
    assert!(set.join("keys/company.asc").is_file());

    // What an offline installation keeps as its database syncs afterwards:
    // the clone of the set comes without its remote.
    let opened = offline_set::open(&set, false).expect("the set opens");
    assert_eq!(indexed_versions(&opened.db_root), ["1.0"]);
    registry_tree(&source, "2.0");
    commit_signed(&source, &key, tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", &opened.db_root);
    zoi_sync::run(false, false, true, false, None).expect("synced");
    assert_eq!(indexed_versions(&opened.db_root), ["2.0"]);
}

/// Undoes what [`zoi::cmd::download::run_deps`] sets for the rest of its
/// process, and the registries of the test.
#[cfg(target_os = "linux")]
struct DownloadGuard;

#[cfg(target_os = "linux")]
impl Drop for DownloadGuard {
    fn drop(&mut self) {
        zoi_core::config::set_project_registries(Vec::new());
        zoi_core::sysroot::set_host_managers_denied(false);
        zoi_core::utils::set_db_dir_override(None);
    }
}

/// The registries of a set are in a temporary directory; what is installed
/// from it is still known when that is gone.
#[cfg(target_os = "linux")]
#[test]
fn what_a_set_installs_is_recorded_with_the_other_packages() {
    let mut ctx = common::TestContextGuard::acquire();
    let _download = DownloadGuard;
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_current_dir(&home);
    common::TestContextGuard::set_sysroot(tmp.path().join("host"));
    let own = zoi_db::get_db_path("local").expect("path");

    let set = tmp.path().join("set");
    zoi_core::utils::set_db_dir_override(Some(set.clone()));
    assert_eq!(zoi_db::get_db_path("local").expect("path"), own);
    let registry = zoi_db::get_db_path("testreg").expect("path");
    assert_eq!(registry, set.join("testreg.db"));
    let conn = zoi_db::open_connection("local").expect("database");
    zoi_db::record_installed_package(
        &conn,
        &zoi_core::types::Package {
            name: "hello".to_string(),
            ..Default::default()
        },
        "testreg",
        zoi_core::types::Scope::System,
        None,
        &zoi_core::types::InstallReason::Direct,
        &["/usr/bin/hello".to_string()]
    )
    .expect("recorded");
    drop(conn);
    zoi_resolver::local::get_installed_packages().expect("packages");
    assert!(!set.join("local.db").exists());

    zoi_core::utils::set_db_dir_override(None);
    zoi_db::close_cached_connections();
    let packages = zoi_db::list_all_packages("local").expect("packages");
    assert_eq!(packages.len(), 1, "{packages:?}");
}

/// Resolving for a fresh system hides this machine's keyring, but the
/// archives are still verified with the keys in it, and only those.
#[cfg(target_os = "linux")]
#[test]
fn archives_for_a_fresh_system_are_verified_with_this_machines_keys() {
    let mut ctx = common::TestContextGuard::acquire();
    let _download = DownloadGuard;
    let tmp = tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_current_dir(&home);
    // The keyring is where Zoi has it, in a root of the test: an override,
    // as in the other tests, would be kept in the fresh root too.
    pgp::set_pgp_dir_override(None);
    common::TestContextGuard::set_sysroot(tmp.path().join("host"));
    common::TestContextGuard::set_offline(true);

    let key = signer(tmp.path(), "testreg-signer");
    let intruder = signer(tmp.path(), "intruder");
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("main/hello")).expect("tree");
    fs::write(
        tree.join("repo.yaml"),
        "version: \"2\"\nname: testreg\ndescription: A test registry\ngit: \
         []\nrepos:\n  - name: main\n    type: official\n    active: \
         true\npkg:\n  - type: main\n    url: \
         \"https://example.invalid/{name}-{full_version}-{platform}.zpa\"\n"
    )
    .expect("repo.yaml");
    let recipe = "metadata({name='hello',repo='main',version='1.0',\
                  description='Hello',types={'pre-compiled'},\
                  maintainer={name='t',email='t@t'}})\n";
    fs::write(tree.join("main/hello/hello.pkg.lua"), recipe).expect("recipe");
    let set = tmp.path().join("set");
    write_set(&set, &tree, &key, &key);
    zoi_core::config::set_project_registries(vec![zoi_core::types::Registry {
        handle: "testreg".to_string(),
        url: "https://example.invalid/testreg/repo.yaml".to_string(),
        authorities: Some(vec![key.fingerprint.clone()]),
        ..Default::default()
    }]);

    // Downloaded already, so that no server is needed.
    let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
    fs::create_dir_all(&cache).expect("cache");
    let platform = zoi_core::utils::get_platform().expect("platform");
    let name = format!("hello-1.0-1-{platform}.zpa");
    let archive = cache.join(&name);
    let files = [("${pkgstore}/share/hello.txt", "hello")];
    common::write_zpa(&archive, "hello", recipe, &files);
    let signature = zoi_install::installer::sidecar_signature(&archive);
    let sign = |by: &Signer| {
        fs::remove_file(&signature).ok();
        pgp::sign_detached(&archive, &signature, &by.secret.to_string_lossy())
            .expect("signature");
    };
    let download = || {
        // As in a new process.
        common::TestContextGuard::set_sysroot(tmp.path().join("host"));
        zoi_core::utils::set_db_dir_override(None);
        zoi::cmd::download::run_deps(&zoi::cmd::download::DepsRequest {
            packages: vec!["#testreg@main/hello".to_string()],
            for_distro: Some("parlex".to_string()),
            db: Some(set.clone()),
            ..Default::default()
        })
    };

    sign(&intruder);
    let error = download().expect_err("signed by a key nobody trusts");
    assert!(!format!("{error:#}").contains("not found"), "{error:#}");
    assert!(!set.join("archives").join(&name).exists());

    sign(&key);
    download().expect("signed by the registry's key");
    assert!(set.join("archives").join(&name).is_file());
    assert!(set.join("archives").join(format!("{name}.sig")).is_file());
    let manifest = offline_set::read_manifest(&set).expect("manifest");
    assert_eq!(manifest.archives, [name]);
}
