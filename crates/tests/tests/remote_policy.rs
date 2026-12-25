//! Fetching the remote policy: what is stored, and what stays in force when
//! something is wrong with it.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use zoi_core::config::{read_config, sync_remote_policy};
use zoi_core::pgp::{self, sequoia_openpgp as openpgp};

mod common;

/// What the server has, by path.
type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// Serves `files`; anything else is "not found". Returns the address.
fn serve(files: &Files) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let files = Arc::clone(files);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let reader = BufReader::new(stream.try_clone().expect("clone"));
            // Up to the empty line that ends the request.
            let request: Vec<String> = reader
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            let path = request
                .first()
                .and_then(|line| line.split(' ').nth(1))
                .unwrap_or_default();
            let body = files.lock().expect("files").get(path).cloned();
            let status = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            let head = [
                format!("HTTP/1.1 {status}"),
                format!("Content-Length: {}", body.len()),
                "Connection: close".to_string(),
                String::new(),
                String::new()
            ]
            .join("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{address}")
}

/// A new key.
fn new_key() -> openpgp::Cert {
    openpgp::cert::CertBuilder::general_purpose(["Policy <p@example.org>"])
        .generate()
        .expect("key")
        .0
}

/// A detached signature of `data` by `cert`.
fn sign(cert: &openpgp::Cert, data: &[u8]) -> Vec<u8> {
    use openpgp::serialize::stream::{Message, Signer};

    let policy = openpgp::policy::StandardPolicy::new();
    let keypair = cert
        .keys()
        .unencrypted_secret()
        .with_policy(&policy, None)
        .supported()
        .alive()
        .revoked(false)
        .for_signing()
        .next()
        .expect("signing key")
        .key()
        .clone()
        .into_keypair()
        .expect("keypair");
    let mut out = Vec::new();
    let mut signer = Signer::new(Message::new(&mut out), keypair)
        .expect("signer")
        .detached()
        .build()
        .expect("build signer");
    signer.write_all(data).expect("sign");
    signer.finalize().expect("finish signature");
    out
}

/// A system whose configuration names a policy on a server.
struct Env {
    /// Restores the environment.
    _ctx: common::TestContextGuard,
    /// The root directory.
    _root: TempDir,
    /// What the server has.
    files: Files,
    /// The key trusted to sign the policy.
    key: openpgp::Cert
}

impl Env {
    /// One without a policy on the server.
    fn new() -> Self {
        use openpgp::serialize::SerializeInto as _;

        let ctx = common::TestContextGuard::acquire();
        common::TestContextGuard::set_offline(false);
        let root = tempfile::tempdir().expect("tempdir");
        common::TestContextGuard::set_sysroot(root.path().to_path_buf());
        let key = new_key();
        let public = key.armored().to_vec().expect("public key");
        pgp::add_key_from_bytes(&public, "corp", true).expect("store key");

        let files = Files::default();
        let server = serve(&files);
        let config = zoi_core::utils::get_system_config_dir();
        fs::create_dir_all(&config).expect("config dir");
        fs::write(
            config.join("config.yaml"),
            [
                "remote_policy:".to_string(),
                format!("  url: {server}/policy.yaml"),
                format!("  signature_url: {server}/policy.yaml.sig"),
                "  trusted_keys: [corp]".to_string(),
                String::new()
            ]
            .join("\n")
        )
        .expect("config");
        Self {
            _ctx: ctx,
            _root: root,
            files,
            key
        }
    }

    /// Puts `policy` on the server, signed with `key`.
    fn publish(&self, policy: &str, key: &openpgp::Cert) {
        let signature = sign(key, policy.as_bytes());
        let mut files = self.files.lock().expect("files");
        files.insert("/policy.yaml".to_string(), policy.into());
        files.insert("/policy.yaml.sig".to_string(), signature);
    }
}

/// Where the policy is stored.
fn stored() -> PathBuf {
    zoi_core::utils::get_system_data_dir().join("policy.cache.yaml")
}

/// The packages the policy in force denies.
fn denied() -> Vec<String> {
    read_config()
        .expect("config")
        .policy
        .denied_packages
        .unwrap_or_default()
}

#[test]
fn a_signed_policy_is_stored_and_in_force() {
    let env = Env::new();
    env.publish("denied_packages: [first]\n", &env.key);
    assert_eq!(denied(), [""; 0]);
    sync_remote_policy().expect("fetched");
    assert_eq!(denied(), ["first"]);

    env.publish("denied_packages: [second]\n", &env.key);
    sync_remote_policy().expect("updated");
    assert_eq!(denied(), ["second"]);
    sync_remote_policy().expect("nothing new");
    assert_eq!(denied(), ["second"]);
}

/// The policy that Zoi before 1.40 stored in the cache stays in force until
/// a new one was fetched.
#[test]
fn the_policy_of_an_older_version_stays_in_force() {
    let env = Env::new();
    let old = zoi_core::utils::get_system_cache_dir().join("policy.cache.yaml");
    std::fs::create_dir_all(old.parent().expect("parent")).expect("cache");
    std::fs::write(&old, "denied_packages: [old]\n").expect("old policy");
    assert_eq!(denied(), ["old"]);
    sync_remote_policy().expect("only a warning: nothing is published");
    assert_eq!(denied(), ["old"]);

    env.publish("denied_packages: [new]\n", &env.key);
    sync_remote_policy().expect("fetched");
    assert_eq!(denied(), ["new"]);
    assert!(stored().exists());
    assert!(!old.exists());
}

#[test]
fn a_policy_that_is_not_right_does_not_replace_the_one_in_force() {
    let env = Env::new();
    // Without one in force, nothing is stored either.
    env.publish("denied_packages: [other]\n", &new_key());
    assert!(sync_remote_policy().is_err(), "signed by a stranger");
    assert!(!stored().exists());

    env.publish("denied_packages: [good]\n", &env.key);
    sync_remote_policy().expect("fetched");

    env.publish("denied_packages: [other]\n", &new_key());
    assert!(sync_remote_policy().is_err(), "signed by a stranger");
    assert_eq!(denied(), ["good"]);

    env.publish("denied_packages: [good]\n", &env.key);
    env.files
        .lock()
        .expect("files")
        .insert("/policy.yaml".to_string(), b"denied_packages: []\n".into());
    assert!(sync_remote_policy().is_err(), "changed after signing");
    assert_eq!(denied(), ["good"]);

    env.publish("denied_packages: 3\n", &env.key);
    assert!(sync_remote_policy().is_err(), "signed, but not a policy");
    assert_eq!(denied(), ["good"]);
}

#[test]
fn a_policy_that_cannot_be_fetched_stays_in_force() {
    let env = Env::new();
    assert!(sync_remote_policy().is_err(), "there never was one");
    common::TestContextGuard::set_offline(true);
    assert!(sync_remote_policy().is_err(), "nor is there one offline");
    common::TestContextGuard::set_offline(false);

    env.publish("denied_packages: [good]\n", &env.key);
    sync_remote_policy().expect("fetched");

    // The policy is there, its signature is not.
    env.files.lock().expect("files").remove("/policy.yaml.sig");
    sync_remote_policy().expect("only a warning");
    assert_eq!(denied(), ["good"]);
    common::TestContextGuard::set_offline(true);
    sync_remote_policy().expect("only a warning");
    assert_eq!(denied(), ["good"]);
}
