//! Security regression tests for the PGP keyring.
//!
//! Covers: key-name validation, refusing to replace a stored key with a
//! different fingerprint, exact (non-prefix) trusted-key matching, and
//! `addPgpKey` name validation from Lua.

use std::fs;
use std::path::Path;

use mlua::Lua;
use tempfile::tempdir;
use zoi_core::pgp::{self, sequoia_openpgp as openpgp};

mod common;

use openpgp::cert::CertBuilder;
use openpgp::parse::Parse;
use openpgp::serialize::SerializeInto;

/// Generates a fresh certificate and returns it with its armored public key.
fn new_cert(uid: &str) -> (openpgp::Cert, Vec<u8>) {
    let (cert, _) = CertBuilder::general_purpose([uid])
        .generate()
        .expect("certificate should generate");
    let armored = cert.armored().to_vec().expect("certificate should armor");
    (cert, armored)
}

/// Points Zoi's user data directory at `dir`.
fn isolate_keyring(ctx: &mut common::TestContextGuard, dir: &Path) {
    ctx.set_env_var("HOME", dir.join("home"));
    ctx.set_env_var("XDG_DATA_HOME", dir.join("data"));
}

/// Running these as root would touch the system keyring.
fn running_as_root() -> bool {
    zoi_core::utils::is_effective_root()
}

#[test]
fn key_names_must_be_single_safe_components() {
    for bad in ["", "../evil", "a/b", "a\\b", ".hidden", "x..y", "nul\0"] {
        assert!(
            pgp::validate_key_name(bad).is_err(),
            "{bad:?} should be rejected"
        );
    }
    for good in ["zillowe-main", "alice_2024", "Key.Name"] {
        assert!(
            pgp::validate_key_name(good).is_ok(),
            "{good:?} should be accepted"
        );
    }
}

#[test]
fn stored_key_is_not_replaced_by_a_different_fingerprint() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());

    let (_, alice) = new_cert("Alice <alice@example.org>");
    let (_, mallory) = new_cert("Mallory <mallory@example.org>");

    pgp::add_key_from_bytes(&alice, "maintainer", true)
        .expect("first key should be stored");
    pgp::add_key_from_bytes(&alice, "maintainer", true)
        .expect("re-adding the same key is fine");

    let err = pgp::add_key_from_bytes(&mallory, "maintainer", true)
        .expect_err("a different key must not replace the stored one");
    assert!(err.to_string().contains("different key"), "{err}");

    let stored =
        fs::read(pgp::get_pgp_dir().expect("pgp dir").join("maintainer.asc"))
            .expect("stored key");
    assert_eq!(stored, alice, "the original key must be kept");

    assert!(
        pgp::add_key_from_bytes(&alice, "../escape", true).is_err(),
        "path-like names must be refused"
    );
    assert!(!tmp.path().join("data/zoi/escape.asc").exists());
}

#[test]
fn trusted_keys_require_exact_name_or_full_fingerprint() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());

    let (cert, armored) = new_cert("Trusted <trusted@example.org>");
    pgp::add_key_from_bytes(&armored, "trusted", true).expect("store key");
    let fpr = cert.fingerprint().to_hex();

    let spaced: String = fpr
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).expect("hex"))
        .collect::<Vec<_>>()
        .join(" ");

    for ok in [
        "trusted".to_string(),
        fpr.clone(),
        fpr.to_lowercase(),
        spaced
    ] {
        let certs =
            pgp::get_certs_by_name_or_fingerprint(std::slice::from_ref(&ok))
                .unwrap_or_else(|e| panic!("{ok} should resolve: {e}"));
        assert_eq!(certs.len(), 1);
    }

    let prefix = fpr.get(..16).expect("prefix").to_string();
    let suffix = fpr.get(fpr.len() - 16..).expect("suffix").to_string();
    for bad in [prefix, suffix, "TRUSTED".to_string(), "trust".to_string()] {
        assert!(
            pgp::get_certs_by_name_or_fingerprint(std::slice::from_ref(&bad))
                .is_err(),
            "{bad} must not match"
        );
    }
}

#[test]
fn add_pgp_key_from_lua_rejects_unsafe_names() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());
    let (_, armored) = new_cert("Lua <lua@example.org>");
    let key_file = tmp.path().join("key.asc");
    fs::write(&key_file, &armored).expect("key file");

    let lua = Lua::new();
    zoi_lua::functions::setup_lua_environment(
        &lua,
        "linux-amd64",
        None,
        None,
        None,
        Some(tmp.path().to_str().expect("utf-8")),
        None,
        None,
        None,
        None,
        true
    )
    .expect("environment");

    let result = lua
        .load(format!(
            "return addPgpKey([[{}]], \"../../evil\")",
            key_file.display()
        ))
        .exec();
    assert!(result.is_err(), "unsafe key names must raise an error");

    let ok: bool = lua
        .load(format!(
            "return addPgpKey([[{}]], \"lua-key\")",
            key_file.display()
        ))
        .eval()
        .expect("valid name should work");
    assert!(ok);
}

#[test]
fn a_secret_key_is_stored_as_its_public_part_only() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());

    let (cert, _) = new_cert("Signer <signer@example.org>");
    let secret = cert.as_tsk().armored().to_vec().expect("armor secret");
    let key_file = tmp.path().join("signer.secret.asc");
    fs::write(&key_file, &secret).expect("write secret key");

    pgp::add_key_from_path(
        key_file.to_str().expect("utf-8 path"),
        Some("signer"),
        true
    )
    .expect("a secret key is imported as its public part");

    let stored_path = pgp::get_pgp_dir().expect("pgp dir").join("signer.asc");
    let stored = fs::read_to_string(&stored_path).expect("stored key");
    assert!(!stored.contains("PRIVATE KEY"), "{stored}");
    let stored_cert =
        openpgp::Cert::from_bytes(stored.as_bytes()).expect("parse stored");
    assert!(
        !stored_cert.is_tsk(),
        "no secret key material may be stored"
    );
    assert_eq!(stored_cert.fingerprint(), cert.fingerprint());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&stored_path).expect("meta").permissions();
        assert_eq!(mode.mode() & 0o777, 0o644);
    }
}

#[test]
fn a_file_that_is_not_a_key_is_refused_before_it_is_called_valid() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());
    let not_a_key = tmp.path().join("hostname");
    fs::write(&not_a_key, "host\n").expect("write");
    let err = pgp::add_key_from_path(
        not_a_key.to_str().expect("utf-8 path"),
        Some("host"),
        true
    )
    .expect_err("not a key");
    assert!(err.to_string().contains("Not a valid PGP key"), "{err}");
    assert!(
        !pgp::get_pgp_dir()
            .expect("pgp dir")
            .join("host.asc")
            .exists()
    );
}

/// A revocation published after a key was stored takes effect, and an older
/// copy of the key does not undo it.
#[test]
fn a_revoked_key_is_no_longer_trusted() {
    if running_as_root() {
        return;
    }
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    isolate_keyring(&mut ctx, tmp.path());

    let (cert, revocation) =
        CertBuilder::general_purpose(["Reg <reg@example.org>"])
            .generate()
            .expect("certificate should generate");
    let public = cert.armored().to_vec().expect("armor");
    let secret = tmp.path().join("secret.asc");
    fs::write(&secret, cert.as_tsk().armored().to_vec().expect("armor"))
        .expect("secret key");
    let revoked = cert
        .clone()
        .insert_packets(revocation)
        .expect("revocation")
        .0
        .armored()
        .to_vec()
        .expect("armor");

    let data = tmp.path().join("data.bin");
    let signature = tmp.path().join("data.sig");
    // Larger than one read of the file.
    fs::write(&data, vec![7u8; 300_000]).expect("data");
    pgp::sign_detached_with_password(
        &data,
        &signature,
        &secret.to_string_lossy(),
        None
    )
    .expect("sign");
    let verify = || {
        let certs = pgp::get_certs_by_name_or_fingerprint(&["reg".to_string()])
            .expect("stored key");
        pgp::verify_trusted_signature(&data, &signature, certs)
    };

    pgp::add_key_from_bytes(&public, "reg", true).expect("store");
    verify().expect("a good signature");
    pgp::add_key_from_bytes(&revoked, "reg", true).expect("update");
    assert!(verify().is_err(), "a revoked key must not verify");
    pgp::add_key_from_bytes(&public, "reg", true).expect("an old copy");
    assert!(verify().is_err(), "an old copy must not undo it");

    // A revoked key that is not stored yet is refused.
    assert!(pgp::add_key_from_bytes(&revoked, "other", true).is_err());

    // The data is still checked to its end.
    pgp::add_key_from_bytes(&public, "fresh", true).expect("store");
    let certs = pgp::get_certs_by_name_or_fingerprint(&["fresh".to_string()])
        .expect("stored key");
    let mut changed = vec![7u8; 300_000];
    if let Some(last) = changed.last_mut() {
        *last = 8;
    }
    fs::write(&data, changed).expect("data");
    assert!(pgp::verify_trusted_signature(&data, &signature, certs).is_err());
}

/// A key that vouches for itself with SHA-1 only, as old ones do, is still
/// refused, and the message says so; so it does for the other reasons.
#[test]
fn a_refused_signature_says_why() {
    use openpgp::Packet;
    use openpgp::packet::signature::SignatureBuilder;
    use openpgp::types::{HashAlgorithm, KeyFlags, SignatureType};

    let (modern, _) = new_cert("Modern <modern@example.org>");
    let key = modern
        .primary_key()
        .key()
        .clone()
        .parts_into_secret()
        .expect("secret key");
    let mut signer = key.clone().into_keypair().expect("key pair");
    let user = openpgp::packet::UserID::from("Old <old@example.org>");
    let bare = openpgp::Cert::from_packets(std::iter::once(Packet::from(
        key.role_into_primary()
    )))
    .expect("bare certificate");
    let certified =
        |hash: HashAlgorithm, signer: &mut openpgp::crypto::KeyPair| {
            let binding = user
                .bind(
                    signer,
                    &bare,
                    SignatureBuilder::new(SignatureType::PositiveCertification)
                        .set_hash_algo(hash)
                        .set_key_flags(
                            KeyFlags::empty().set_certification().set_signing()
                        )
                        .expect("key flags")
                )
                .expect("self-signature");
            bare.clone()
                .insert_packets([
                    Packet::from(user.clone()),
                    Packet::from(binding)
                ])
                .expect("certificate")
                .0
        };
    let old = certified(HashAlgorithm::SHA1, &mut signer);
    let new = certified(HashAlgorithm::SHA256, &mut signer);

    let tmp = tempdir().expect("temp dir");
    let secret = tmp.path().join("secret.asc");
    fs::write(&secret, new.as_tsk().armored().to_vec().expect("armor"))
        .expect("secret key");
    let (data, sig) = (tmp.path().join("data"), tmp.path().join("data.sig"));
    fs::write(&data, "data").expect("data");
    pgp::sign_detached_with_password(
        &data,
        &sig,
        &secret.to_string_lossy(),
        None
    )
    .expect("sign");
    let (other, _) = new_cert("Other <other@example.org>");

    let why = |cert: &openpgp::Cert| {
        let one = pgp::verify_detached_signature(&data, &sig, cert)
            .expect_err("refused");
        let many = pgp::verify_detached_signature_multi_key(
            &data,
            &sig,
            vec![cert.clone()]
        )
        .expect_err("refused");
        let (one, many) = (format!("{one:#}"), format!("{many:#}"));
        println!("{one}\n{many}");
        assert!(one.starts_with("No valid signature found: "), "{one}");
        [one, many]
    };
    pgp::verify_detached_signature(&data, &sig, &new).expect("good");
    let fingerprint = new.fingerprint().to_hex();
    for text in why(&old) {
        assert!(text.contains(&fingerprint), "{text}");
        assert!(text.contains("SHA1"), "{text}");
    }
    for text in why(&other) {
        assert!(text.contains("which is not one of the keys"), "{text}");
        assert!(text.contains(&fingerprint), "{text}");
    }
    fs::write(&data, "other data").expect("data");
    for text in why(&new) {
        assert!(text.contains("does not match the data"), "{text}");
    }
}
