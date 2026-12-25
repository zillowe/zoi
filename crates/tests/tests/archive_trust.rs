//! Regression tests for archive trust handling during installation:
//! duplicate/nested manifest entries, the `.pkg.lua` digest bound into the
//! signed manifest, and delta rebuilds carrying the manifest verbatim.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zoi_core::pgp::sequoia_openpgp as openpgp;
use zoi_core::types::Scope;
use zoi_install::archive_trust;

mod common;

/// Writes a `.zpa`-style (tar + zstd) archive holding the given regular-file
/// entries, in order, without deduplicating names.
fn write_archive(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, name, *data)
            .expect("append entry");
    }
    builder.into_inner().expect("finish tar");
}

/// Re-packs an extracted archive directory into a `.zpa`.
fn repack_dir(dir: &Path, output: &Path) {
    let file = fs::File::create(output).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    builder.append_dir_all(".", dir).expect("append dir");
    builder.into_inner().expect("finish tar");
}

/// Extracts a `.zpa` into `dest`.
fn extract(archive: &Path, dest: &Path) {
    let file = fs::File::open(archive).expect("open archive");
    let decoder = zstd::stream::read::Decoder::new(file).expect("decoder");
    tar::Archive::new(decoder)
        .unpack(dest)
        .expect("unpack archive");
}

/// Builds a one-file package and returns the `.zpa` path.
fn build_package(
    root: &Path,
    name: &str,
    version: &str,
    content: &str,
    out: &str
) -> PathBuf {
    let platform = zoi_core::utils::get_platform().expect("platform");
    let write = common::shell_write(&format!("'{content}'"), "data.txt");
    let pkg_lua_content = format!(
        r#"
metadata({{
    name = "{name}",
    repo = "core",
    version = "{version}",
    description = "test",
    maintainer = {{ name = "test", email = "test" }},
    types = {{ "source" }}
}})

function prepare()
    cmd([[{write}]])
end

function package()
    zmkdir("${{pkgstore}}/share")
    zcp("data.txt", "${{pkgstore}}/share/data.txt")
end
"#
    );
    let src_dir = root.join(format!("src-{out}"));
    fs::create_dir_all(&src_dir).expect("src dir");
    let pkg_lua_path = src_dir.join(format!("{name}.pkg.lua"));
    fs::write(&pkg_lua_path, pkg_lua_content).expect("write pkg.lua");

    let output_dir = root.join(out);
    fs::create_dir_all(&output_dir).expect("output dir");
    zoi_package::build::run(
        &pkg_lua_path,
        Some("source"),
        std::slice::from_ref(&platform),
        None,
        zoi_core::types::SignMode::Embed,
        Some(&output_dir),
        Some(version),
        None,
        true,
        "native",
        None,
        false,
        false,
        false
    )
    .expect("build should succeed");
    output_dir.join(format!("{name}-{version}-1-{platform}.zpa"))
}

/// Installs `archive` into the user scope of the current test context.
fn install(archive: &Path, version: &str) -> anyhow::Result<Vec<String>> {
    zoi_install::pkg_install::run(
        archive,
        Some(Scope::User),
        "local",
        Some(version),
        true,
        None,
        false,
        None
    )
    .map(|(files, _)| files)
}

#[test]
fn duplicate_root_manifest_is_rejected() {
    let tmp = tempdir().expect("tempdir");
    let archive = tmp.path().join("dup.zpa");
    write_archive(
        &archive,
        &[
            ("manifest.json", b"{\"first\":true}".as_slice()),
            ("manifest.json", b"{\"second\":true}".as_slice())
        ]
    );
    assert!(archive_trust::scan_archive(&archive).is_err());
}

#[test]
fn duplicate_root_signature_is_rejected() {
    let tmp = tempdir().expect("tempdir");
    let archive = tmp.path().join("dup-sig.zpa");
    write_archive(
        &archive,
        &[
            ("manifest.json", b"{}".as_slice()),
            ("manifest.sig", b"one".as_slice()),
            ("./manifest.sig", b"two".as_slice())
        ]
    );
    assert!(archive_trust::scan_archive(&archive).is_err());
}

#[test]
fn nested_manifest_next_to_root_manifest_is_rejected() {
    let tmp = tempdir().expect("tempdir");
    let archive = tmp.path().join("nested.zpa");
    write_archive(
        &archive,
        &[
            ("manifest.json", b"{}".as_slice()),
            ("pool/manifest.json", b"{\"evil\":true}".as_slice())
        ]
    );
    assert!(archive_trust::scan_archive(&archive).is_err());
}

#[test]
fn nested_manifest_in_legacy_payload_is_ignored() {
    // Legacy `data/` archives have no root manifest; a `manifest.json` that
    // is part of the payload must not make them uninstallable.
    let tmp = tempdir().expect("tempdir");
    let archive = tmp.path().join("legacy.zpa");
    write_archive(
        &archive,
        &[
            ("legacy.pkg.lua", b"-- definition".as_slice()),
            ("data/pkgstore/manifest.json", b"{\"app\":true}".as_slice())
        ]
    );
    let entries =
        archive_trust::scan_archive(&archive).expect("legacy scan succeeds");
    assert!(entries.manifest.is_none());
    assert_eq!(
        entries
            .single_pkg_lua()
            .expect("single definition")
            .map(|(name, _)| name),
        Some("legacy.pkg.lua")
    );
}

#[test]
fn classify_entry_normalizes_like_extraction() {
    use archive_trust::{TrustEntryKind, classify_entry};
    assert_eq!(
        classify_entry(Path::new("./manifest.json")),
        Some((TrustEntryKind::Manifest, Some("manifest.json".to_string())))
    );
    assert_eq!(
        classify_entry(Path::new("/manifest.sig")),
        Some((
            TrustEntryKind::ManifestSig,
            Some("manifest.sig".to_string())
        ))
    );
    assert_eq!(
        classify_entry(Path::new("x/manifest.json")),
        Some((TrustEntryKind::Manifest, None))
    );
    assert_eq!(
        classify_entry(Path::new("foo.pkg.lua.sig")),
        Some((
            TrustEntryKind::PkgLuaSig,
            Some("foo.pkg.lua.sig".to_string())
        ))
    );
    assert_eq!(classify_entry(Path::new("../manifest.json")), None);
    assert_eq!(classify_entry(Path::new("pool/sha256-abc")), None);
}

#[test]
fn install_refuses_archive_with_duplicate_manifest() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let archive = root.join("dup-install.zpa");
    write_archive(
        &archive,
        &[
            ("dup.pkg.lua", b"-- never parsed".as_slice()),
            ("manifest.json", b"{}".as_slice()),
            ("manifest.json", b"{}".as_slice())
        ]
    );
    assert!(install(&archive, "1.0.0").is_err());
}

#[test]
fn built_manifest_binds_the_bundled_pkg_lua() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let archive = build_package(&root, "bind-test", "1.0.0", "hello", "out");
    let entries = archive_trust::scan_archive(&archive).expect("scan");
    let manifest = entries.manifest.as_deref().expect("root manifest");
    let (_, pkg_lua) = entries
        .single_pkg_lua()
        .expect("single definition")
        .expect("definition present");

    let recorded = archive_trust::recorded_pkg_lua_hash(manifest)
        .expect("manifest records the definition digest");
    assert_eq!(recorded, zoi_core::hash::bytes_digest(pkg_lua));
    assert!(recorded.starts_with("sha512-"), "{recorded}");
    assert!(
        archive_trust::check_pkg_lua_binding(manifest, Some(pkg_lua))
            .expect("binding holds")
    );
    assert!(
        archive_trust::check_pkg_lua_binding(
            manifest,
            Some(b"tampered".as_slice())
        )
        .is_err()
    );
}

#[test]
fn install_rejects_swapped_pkg_lua() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let archive = build_package(&root, "swap-test", "1.0.0", "hello", "out");

    // Repacking the untouched contents must still install, so a failure
    // below is attributable to the swapped definition alone.
    let pristine_dir = root.join("pristine");
    fs::create_dir_all(&pristine_dir).expect("dir");
    extract(&archive, &pristine_dir);
    let pristine = root.join("pristine.zpa");
    repack_dir(&pristine_dir, &pristine);
    install(&pristine, "1.0.0").expect("repacked archive installs");

    let tampered_dir = root.join("tampered");
    fs::create_dir_all(&tampered_dir).expect("dir");
    extract(&archive, &tampered_dir);
    let pkg_lua = tampered_dir.join("swap-test.pkg.lua");
    let mut content = fs::read_to_string(&pkg_lua).expect("read pkg.lua");
    content.push_str("\n-- injected\n");
    fs::write(&pkg_lua, content).expect("write pkg.lua");
    let tampered = root.join("tampered.zpa");
    repack_dir(&tampered_dir, &tampered);

    let error = install(&tampered, "1.0.0")
        .expect_err("a definition not matching the manifest digest");
    assert!(
        error.to_string().contains("does not match"),
        "unexpected error: {error}"
    );
}

#[test]
fn delta_rebuild_keeps_manifest_bytes_verbatim() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let v1 = build_package(&root, "delta-raw", "1.0.0", "content-one", "o1");
    let v2 = build_package(&root, "delta-raw", "1.1.0", "content-two", "o2");

    let delta = root.join("delta-raw.zdelta");
    zoi_package::delta::create_zpa_delta(&v1, &v2, &delta, None)
        .expect("create delta");
    let rebuilt = root.join("rebuilt.zpa");
    zoi_package::delta::apply_zpa_delta(&v1, &delta, &rebuilt)
        .expect("apply delta");

    let original = archive_trust::scan_archive(&v2).expect("scan v2");
    let rebuilt_entries =
        archive_trust::scan_archive(&rebuilt).expect("scan rebuilt");
    // Byte-identical manifests are what keep an embedded signature valid
    // (and keep the `.pkg.lua` digest) across a delta upgrade.
    assert_eq!(original.manifest, rebuilt_entries.manifest);
    let manifest = rebuilt_entries.manifest.as_deref().expect("manifest");
    let pkg_lua = rebuilt_entries
        .single_pkg_lua()
        .expect("single definition")
        .map(|(_, bytes)| bytes);
    assert!(
        archive_trust::check_pkg_lua_binding(manifest, pkg_lua)
            .expect("binding survives the delta")
    );
}

#[test]
fn definitions_bound_by_older_archives_still_verify() {
    // Zoi 1.29.x recorded the definition as `pkg_lua_sha256: sha256-<hex>`.
    let pkg_lua = b"metadata({ name = \"old\" })";
    let mut fields = serde_json::Map::new();
    fields.insert(
        archive_trust::LEGACY_PKG_LUA_HASH_KEY.to_string(),
        serde_json::Value::String(format!(
            "sha256-{}",
            archive_trust::sha256_hex(pkg_lua).expect("hash")
        ))
    );
    let manifest = serde_json::Value::Object(fields).to_string();

    assert!(
        archive_trust::check_pkg_lua_binding(
            manifest.as_bytes(),
            Some(pkg_lua.as_slice())
        )
        .expect("binding holds")
    );
    assert!(
        archive_trust::check_pkg_lua_binding(
            manifest.as_bytes(),
            Some(b"tampered".as_slice())
        )
        .is_err(),
        "a definition that does not match must be refused"
    );
}

/// Generates a certificate able to sign.
fn signing_cert(uid: &str) -> openpgp::Cert {
    openpgp::cert::CertBuilder::general_purpose([uid])
        .generate()
        .expect("certificate should generate")
        .0
}

/// A detached signature of `data` by `cert`.
fn sign(cert: &openpgp::Cert, data: &[u8]) -> Vec<u8> {
    use std::io::Write;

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

#[test]
fn embedded_signature_states_are_told_apart() {
    use archive_trust::{EmbeddedSignature, check_embedded_signature};

    let tmp = tempdir().expect("tempdir");
    let signer = signing_cert("Signer <signer@example.org>");
    let stranger = signing_cert("Stranger <stranger@example.org>");
    let definition = b"metadata({ name = \"signed\" })".as_slice();
    let manifest = |version: &str| {
        let mut fields = serde_json::Map::new();
        fields.insert("version".to_string(), version.into());
        fields.insert(
            archive_trust::LEGACY_PKG_LUA_HASH_KEY.to_string(),
            format!(
                "sha256-{}",
                archive_trust::sha256_hex(definition).expect("hash")
            )
            .into()
        );
        serde_json::Value::Object(fields).to_string().into_bytes()
    };
    let manifest_bytes = manifest("1.0.0");
    let changed = manifest("6.6.6");
    let sig = sign(&signer, &manifest_bytes);
    let check = |entries: &[(&str, &[u8])], cert: &openpgp::Cert| {
        let archive = tmp.path().join("signed.zpa");
        write_archive(&archive, entries);
        check_embedded_signature(&archive, std::slice::from_ref(cert))
            .expect("archive should be readable")
    };

    let intact = [
        ("signed.pkg.lua", definition),
        ("manifest.json", manifest_bytes.as_slice()),
        ("manifest.sig", sig.as_slice())
    ];
    assert_eq!(
        check(&intact, &signer),
        EmbeddedSignature::Valid {
            signer: signer.fingerprint().to_hex()
        }
    );
    assert_eq!(check(&intact, &stranger), EmbeddedSignature::Unchecked);
    assert_eq!(
        check(
            &[
                ("signed.pkg.lua", definition),
                ("manifest.json", manifest_bytes.as_slice())
            ],
            &signer
        ),
        EmbeddedSignature::Absent
    );
    assert!(
        matches!(
            check(
                &[
                    ("signed.pkg.lua", definition),
                    ("manifest.json", changed.as_slice()),
                    ("manifest.sig", sig.as_slice())
                ],
                &signer
            ),
            EmbeddedSignature::Invalid(_)
        ),
        "a manifest changed after signing must be invalid"
    );
    assert!(
        matches!(
            check(
                &[
                    ("signed.pkg.lua", b"-- swapped".as_slice()),
                    ("manifest.json", manifest_bytes.as_slice()),
                    ("manifest.sig", sig.as_slice())
                ],
                &signer
            ),
            EmbeddedSignature::Invalid(_)
        ),
        "a definition swapped under a signed manifest must be invalid"
    );
}

/// A validly signed archive is refused under another package's name, another
/// version or in place of a newer build.
#[test]
fn a_signed_archive_has_to_be_the_requested_package() {
    let tmp = tempdir().expect("tempdir");
    let signer = signing_cert("Signer <signer@example.org>");
    let definition = b"metadata({ name = \"tool\" })".as_slice();
    let mut fields = serde_json::Map::new();
    fields.insert(
        archive_trust::LEGACY_PKG_LUA_HASH_KEY.to_string(),
        format!(
            "sha256-{}",
            archive_trust::sha256_hex(definition).expect("hash")
        )
        .into()
    );
    let unnamed = serde_json::Value::Object(fields.clone()).to_string();
    fields.insert(
        archive_trust::PACKAGE_IDENTITY_KEY.to_string(),
        serde_json::json!({
            "name": "tool",
            "sub_package": "main",
            "version": "1.0.0",
            "revision": "2"
        })
    );
    let named = serde_json::Value::Object(fields).to_string();
    let verify = |manifest: &str, name: &str, sub, version: &str, rev: &str| {
        let archive = tmp.path().join("tool.zpa");
        let signature = sign(&signer, manifest.as_bytes());
        write_archive(
            &archive,
            &[
                ("tool.pkg.lua", definition),
                ("manifest.json", manifest.as_bytes()),
                ("manifest.sig", signature.as_slice())
            ]
        );
        archive_trust::verify_signed_manifest(
            &archive,
            vec![signer.clone()],
            |bytes| {
                archive_trust::check_identity(bytes, name, sub, version, rev)
            }
        )
    };

    assert!(verify(&named, "tool", Some("main"), "1.0.0", "2").is_ok());
    // The registry published a newer build since the last sync.
    assert!(verify(&named, "tool", Some("main"), "1.0.0", "1").is_ok());
    for (name, sub, version, revision) in [
        ("other", Some("main"), "1.0.0", "2"),
        ("tool", Some("docs"), "1.0.0", "2"),
        ("tool", Some("main"), "2.0.0", "1"),
        ("tool", Some("main"), "1.0.0", "3")
    ] {
        let error = verify(&named, name, sub, version, revision)
            .expect_err("another package or build");
        assert!(error.to_string().contains("tool:main 1.0.0-2"), "{error}");
    }
    // Archives built before the manifest named the package, unless their
    // registry requires it.
    assert!(verify(&unnamed, "other", None, "2.0.0", "1").is_ok());
    assert!(archive_trust::require_identity(unnamed.as_bytes()).is_err());
    assert!(archive_trust::require_identity(named.as_bytes()).is_ok());
}

/// Builds name the package they are for in the manifest that is signed.
#[test]
fn a_built_manifest_names_the_package() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let archive = build_package(tmp.path(), "named", "1.2.0", "x", "out");
    let dir = tmp.path().join("unpacked");
    fs::create_dir_all(&dir).expect("mkdir");
    extract(&archive, &dir);
    let manifest = fs::read(dir.join("manifest.json")).expect("manifest");
    assert!(
        archive_trust::check_identity(&manifest, "named", None, "1.2.0", "1")
            .is_ok()
    );
    assert!(
        archive_trust::check_identity(&manifest, "named", None, "1.3.0", "1")
            .is_err()
    );
}

/// The regular files of an archive, in order.
fn read_entries(archive: &Path) -> Vec<(String, Vec<u8>)> {
    use std::io::Read;

    let file = fs::File::open(archive).expect("open archive");
    let decoder = zstd::stream::read::Decoder::new(file).expect("decoder");
    tar::Archive::new(decoder)
        .entries()
        .expect("entries")
        .map(|entry| {
            let mut entry = entry.expect("entry");
            let name =
                entry.path().expect("path").to_string_lossy().into_owned();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).expect("data");
            (name, data)
        })
        .collect()
}

/// The signature of a source bundle covers what is built, not only the
/// recipe: a changed patch or source must not pass.
#[test]
fn a_signed_bundle_with_other_contents_is_refused() {
    use openpgp::serialize::SerializeInto;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let signer = signing_cert("Signer <signer@example.org>");
    let secret = signer.as_tsk().armored().to_vec().expect("secret key");
    ctx.set_env_var(
        "ZOI_TEST_BUNDLE_KEY",
        String::from_utf8(secret).expect("armor is text")
    );

    let dir = tmp.path().join("recipe");
    fs::create_dir_all(&dir).expect("recipe dir");
    let recipe = dir.join("signed.pkg.lua");
    fs::write(
        &recipe,
        r#"
metadata({
    name = "signed", repo = "core", version = "1.0.0",
    description = "test", license = "MIT",
    maintainer = { name = "test", email = "test" },
    types = { "source" }
})
function package() zcp("fix.patch", "${pkgstore}/fix.patch") end
"#
    )
    .expect("recipe");
    fs::write(dir.join("fix.patch"), "good").expect("patch");
    let bundle = zoi_package::bundle::run(
        &recipe,
        Some(&tmp.path().join("out")),
        Some("env:ZOI_TEST_BUNDLE_KEY".to_string()),
        zoi_core::types::SignMode::Embed,
        None,
        None
    )
    .expect("bundle");

    let verify = |path: &Path| {
        archive_trust::verify_embedded_bundle_signature(
            path,
            std::slice::from_ref(&signer)
        )
    };
    assert_eq!(
        verify(&bundle).expect("an intact bundle").as_deref(),
        Some("signed.pkg.lua")
    );

    let entries = read_entries(&bundle);
    let rewritten = tmp.path().join("rewritten.zsa");
    let check = |entries: &[(String, Vec<u8>)]| {
        let entries: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        write_archive(&rewritten, &entries);
        verify(&rewritten)
    };
    check(&entries).expect("the same contents");

    let mut changed = entries.clone();
    for (name, data) in &mut changed {
        if name == "fix.patch" {
            *data = b"evil".to_vec();
        }
    }
    let error = check(&changed).expect_err("a changed file");
    assert!(error.to_string().contains("fix.patch"), "{error}");

    let mut added = entries.clone();
    added.push(("extra.sh".to_string(), b"evil".to_vec()));
    assert!(check(&added).is_err(), "an added file");

    // Only the recipe is signed, as older versions of Zoi did.
    let recipe_only: Vec<_> = entries
        .into_iter()
        .filter(|(name, _)| {
            !name.starts_with(zoi_package::bundle::CONTENTS_FILE)
        })
        .collect();
    assert!(check(&recipe_only).is_err(), "unsigned sources");
}
