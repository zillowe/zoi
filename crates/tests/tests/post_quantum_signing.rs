//! Post-quantum signing and verification.
//!
//! Covers: generating an ML-DSA-87+Ed448 (v6, RFC 9980) key, signing with it
//! in-process, signing with a classical and a post-quantum key at once, the
//! `require_post_quantum` downgrade protection, encrypted keys, and tampered
//! data.

use std::fs;
use std::path::{Path, PathBuf};

use openpgp::cert::CertBuilder;
use openpgp::parse::Parse;
use openpgp::policy::StandardPolicy;
use openpgp::serialize::SerializeInto;
use openpgp::types::PublicKeyAlgorithm;

mod common;
use tempfile::tempdir;
use zoi_core::pgp::{self, sequoia_openpgp as openpgp};

/// The data every test signs.
const DATA: &[u8] = b"manifest.json contents\n";

/// A signing key written to disk, with its public certificate.
struct TestKey {
    /// Path to the secret key file, as passed to `--sign`.
    secret_path: PathBuf,
    /// The public certificate verifiers trust.
    cert: openpgp::Cert
}

/// Generates a post-quantum key with Zoi and writes its secret key to `dir`.
fn post_quantum_key(dir: &Path, name: &str, password: Option<&str>) -> TestKey {
    let key = pgp::generate_post_quantum_key(
        &format!("{name} <{name}@example.org>"),
        password
    )
    .expect("post-quantum key should generate");
    let secret_path = dir.join(format!("{name}.secret.asc"));
    fs::write(&secret_path, &key.secret_key).expect("secret key should write");
    let cert = openpgp::Cert::from_bytes(&key.public_key)
        .expect("public key should parse");
    TestKey { secret_path, cert }
}

/// Generates a classical (v4, Ed25519) signing key and writes its secret key
/// to `dir`, standing in for the keys registries sign with today.
fn classical_key(dir: &Path, name: &str) -> TestKey {
    let (cert, _) = CertBuilder::new()
        .add_userid(format!("{name} <{name}@example.org>"))
        .add_signing_subkey()
        .generate()
        .expect("classical key should generate");
    let secret_path = dir.join(format!("{name}.secret.asc"));
    fs::write(
        &secret_path,
        cert.as_tsk()
            .armored()
            .to_vec()
            .expect("secret key should armor")
    )
    .expect("secret key should write");
    TestKey {
        secret_path,
        cert: cert.strip_secret_key_material()
    }
}

/// Writes [`DATA`] to `dir` and signs it with `keys` (the `--sign` value),
/// returning the detached signature.
fn sign(dir: &Path, keys: &str, password: Option<&str>) -> Vec<u8> {
    let data_path = dir.join("data");
    let sig_path = dir.join("data.sig");
    fs::write(&data_path, DATA).expect("data should write");
    pgp::sign_detached_with_password(&data_path, &sig_path, keys, password)
        .expect("signing should succeed");
    fs::read(sig_path).expect("signature should read")
}

/// Verifies `signature` over [`DATA`] against `certs`.
fn verify(
    signature: &[u8],
    certs: &[&TestKey],
    require_post_quantum: bool
) -> anyhow::Result<()> {
    pgp::verify_signature_bytes_with_policy(
        DATA,
        signature,
        certs.iter().map(|k| k.cert.clone()).collect(),
        require_post_quantum
    )
    .map(drop)
}

#[test]
fn generated_key_is_ml_dsa_87_ed448_v6() {
    let dir = tempdir().expect("tempdir");
    let key = post_quantum_key(dir.path(), "pq", None);
    let policy = StandardPolicy::new();

    let primary = key.cert.primary_key().key();
    assert_eq!(primary.version(), 6, "post-quantum keys are v6 keys");
    assert_eq!(primary.pk_algo(), PublicKeyAlgorithm::MLDSA87_Ed448);
    assert_eq!(key.cert.fingerprint().to_hex().len(), 64);

    let signing: Vec<_> = key
        .cert
        .keys()
        .with_policy(&policy, None)
        .supported()
        .alive()
        .revoked(false)
        .for_signing()
        .collect();
    assert_eq!(signing.len(), 1, "one signing subkey");
    assert!(
        signing
            .iter()
            .all(|k| k.key().pk_algo() == PublicKeyAlgorithm::MLDSA87_Ed448)
    );
    assert!(pgp::is_post_quantum_algo(PublicKeyAlgorithm::MLDSA87_Ed448));
    assert!(!pgp::is_post_quantum_algo(PublicKeyAlgorithm::Ed25519));
}

#[test]
fn generated_revocation_is_an_armored_signature() {
    let key = pgp::generate_post_quantum_key("pq <pq@example.org>", None)
        .expect("post-quantum key should generate");
    let text = String::from_utf8(key.revocation).expect("armor is text");
    assert!(text.starts_with("-----BEGIN PGP SIGNATURE-----"));
}

#[test]
fn post_quantum_signature_verifies_with_or_without_the_requirement() {
    let dir = tempdir().expect("tempdir");
    let pq = post_quantum_key(dir.path(), "pq", None);
    let signature = sign(dir.path(), &pq.secret_path.to_string_lossy(), None);

    verify(&signature, &[&pq], false).expect("plain verification");
    verify(&signature, &[&pq], true).expect("post-quantum verification");
}

#[test]
fn classical_signature_is_rejected_when_post_quantum_is_required() {
    let dir = tempdir().expect("tempdir");
    let classic = classical_key(dir.path(), "classic");
    let signature =
        sign(dir.path(), &classic.secret_path.to_string_lossy(), None);

    verify(&signature, &[&classic], false)
        .expect("classical signatures still verify by default");
    assert!(
        verify(&signature, &[&classic], true).is_err(),
        "a classical-only signature must not satisfy the requirement"
    );
}

#[test]
fn dual_signature_serves_old_and_new_verifiers() {
    let dir = tempdir().expect("tempdir");
    let classic = classical_key(dir.path(), "classic");
    let pq = post_quantum_key(dir.path(), "pq", None);
    let keys = format!(
        "{}, {}",
        classic.secret_path.display(),
        pq.secret_path.display()
    );
    let signature = sign(dir.path(), &keys, None);

    // A verifier that only knows the classical key (an older setup).
    verify(&signature, &[&classic], false)
        .expect("the classical signature still verifies");
    // A verifier that trusts the post-quantum key and requires it.
    verify(&signature, &[&pq], true)
        .expect("the post-quantum signature verifies");
    verify(&signature, &[&classic, &pq], true)
        .expect("both trusted, post-quantum required");
    // Downgrade: the post-quantum key is not trusted, so only the classical
    // signature checks out, which the requirement does not accept.
    assert!(verify(&signature, &[&classic], true).is_err());
}

#[test]
fn encrypted_key_needs_its_passphrase() {
    let dir = tempdir().expect("tempdir");
    let pq = post_quantum_key(dir.path(), "pq", Some("correct horse"));
    let data_path = dir.path().join("data");
    let sig_path = dir.path().join("data.sig");
    fs::write(&data_path, DATA).expect("data should write");
    let keys = pq.secret_path.to_string_lossy().into_owned();

    assert!(
        pgp::sign_detached_with_password(&data_path, &sig_path, &keys, None)
            .is_err(),
        "an encrypted key without a passphrase must fail"
    );
    assert!(
        pgp::sign_detached_with_password(
            &data_path,
            &sig_path,
            &keys,
            Some("wrong")
        )
        .is_err(),
        "a wrong passphrase must fail"
    );

    let signature = sign(dir.path(), &keys, Some("correct horse"));
    verify(&signature, &[&pq], true).expect("signature verifies");
}

#[test]
fn tampered_data_does_not_verify() {
    let dir = tempdir().expect("tempdir");
    let pq = post_quantum_key(dir.path(), "pq", None);
    let signature = sign(dir.path(), &pq.secret_path.to_string_lossy(), None);

    let result = pgp::verify_signature_bytes_with_policy(
        b"manifest.json contents, changed\n",
        &signature,
        vec![pq.cert.clone()],
        false
    );
    assert!(result.is_err());
}

#[test]
fn public_key_cannot_sign_and_missing_keys_are_reported() {
    let dir = tempdir().expect("tempdir");
    let data_path = dir.path().join("data");
    let sig_path = dir.path().join("data.sig");
    fs::write(&data_path, DATA).expect("data should write");

    let key = pgp::generate_post_quantum_key("pq <pq@example.org>", None)
        .expect("post-quantum key should generate");
    let public_path = dir.path().join("pq.asc");
    fs::write(&public_path, &key.public_key).expect("public key should write");

    let public = public_path.to_string_lossy().into_owned();
    assert!(
        pgp::sign_detached_with_password(&data_path, &sig_path, &public, None)
            .is_err(),
        "a public key has nothing to sign with"
    );
    let missing = dir.path().join("missing.asc");
    assert!(
        pgp::sign_detached_with_password(
            &data_path,
            &sig_path,
            &missing.to_string_lossy(),
            None
        )
        .is_err()
    );
    assert!(
        pgp::sign_detached_with_password(&data_path, &sig_path, " , ", None)
            .is_err(),
        "an empty key list must fail"
    );
}

#[test]
fn each_key_can_have_its_own_passphrase() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    let classic = classical_key(dir.path(), "classic");
    let pq = post_quantum_key(dir.path(), "pq", Some("pq passphrase"));
    ctx.set_env_var("ZOI_TEST_PQ_PASSWORD", "pq passphrase");

    // The classical key is unencrypted; the post-quantum key names the
    // variable that holds its own passphrase.
    let keys = format!(
        "{},{}#ZOI_TEST_PQ_PASSWORD",
        classic.secret_path.display(),
        pq.secret_path.display()
    );
    let signature = sign(dir.path(), &keys, Some("unused default"));
    verify(&signature, &[&classic], false).expect("classical signature");
    verify(&signature, &[&pq], true).expect("post-quantum signature");

    let missing =
        format!("{}#ZOI_TEST_UNSET_PASSWORD", pq.secret_path.display());
    let data_path = dir.path().join("data");
    let sig_path = dir.path().join("data.sig");
    assert!(
        pgp::sign_detached_with_password(&data_path, &sig_path, &missing, None)
            .is_err(),
        "an unset passphrase variable must fail"
    );
}

#[test]
fn a_bad_post_quantum_signature_wins_over_a_good_classical_one() {
    let dir = tempdir().expect("tempdir");
    let classic = classical_key(dir.path(), "classic");
    let pq = post_quantum_key(dir.path(), "pq", None);

    // A good classical signature of DATA, followed by a post-quantum
    // signature made over different data: one signature file, the
    // post-quantum half invalid for DATA.
    let mut signature =
        sign(dir.path(), &classic.secret_path.to_string_lossy(), None);
    let other_path = dir.path().join("other");
    let other_sig = dir.path().join("other.sig");
    fs::write(&other_path, b"something else\n").expect("write");
    pgp::sign_detached_with_password(
        &other_path,
        &other_sig,
        &pq.secret_path.to_string_lossy(),
        None
    )
    .expect("signing should succeed");
    signature.extend(fs::read(&other_sig).expect("read"));

    assert!(
        verify(&signature, &[&classic, &pq], false).is_err(),
        "a trusted post-quantum signature that does not verify must fail"
    );
    // Without the post-quantum key trusted, its signature is just unknown.
    verify(&signature, &[&classic], false)
        .expect("the classical signature alone still verifies");
}

/// A registry commit signed the way Git signs through Zoi (`gpg.program`
/// running `zoi pgp sign --armor`): libgit2 stores and extracts the armored
/// signature, and it verifies as `zoi sync` checks a registry's HEAD.
#[test]
fn armored_signature_signs_a_git_commit() {
    let dir = tempdir().expect("tempdir");
    let classic = classical_key(dir.path(), "classic");
    let pq = post_quantum_key(dir.path(), "pq", None);
    let keys = format!(
        "{},{}",
        classic.secret_path.display(),
        pq.secret_path.display()
    );

    let repo =
        git2::Repository::init(dir.path().join("repo")).expect("git init");
    let tree_id = repo
        .index()
        .expect("index")
        .write_tree()
        .expect("write tree");
    let tree = repo.find_tree(tree_id).expect("tree");
    let author =
        git2::Signature::now("test", "test@example.com").expect("signature");
    let buffer = repo
        .commit_create_buffer(&author, &author, "Signed commit", &tree, &[])
        .expect("commit buffer");
    let content = buffer.as_str().expect("utf-8 commit");

    let signature =
        pgp::sign_reader(&mut content.as_bytes(), &keys, None, true)
            .expect("signing should succeed");
    let armored = String::from_utf8(signature).expect("armor is text");
    assert!(armored.starts_with("-----BEGIN PGP SIGNATURE-----"));

    let id = repo
        .commit_signed(content, &armored, None)
        .expect("signed commit");
    let (extracted, data) =
        repo.extract_signature(&id, None).expect("commit is signed");
    let certs = |keys: &[&TestKey]| -> Vec<openpgp::Cert> {
        keys.iter().map(|k| k.cert.clone()).collect()
    };
    pgp::verify_signature_bytes_with_policy(
        &data,
        &extracted,
        certs(&[&classic, &pq]),
        true
    )
    .expect("the post-quantum signature verifies");
    pgp::verify_signature_bytes_with_policy(
        &data,
        &extracted,
        certs(&[&classic]),
        false
    )
    .expect("older verifiers check the classical one");
}
