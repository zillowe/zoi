//! Package archives somebody hands over as files: what `zoi package info`
//! says of who made one, and that `zoi install --sha256` installs exactly
//! the file that was looked at.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi_core::pgp::sequoia_openpgp as openpgp;
use zoi_core::types::{self, Scope};
use zoi_install::archive_trust;
use zoi_install::local_archive::{About, Compared, Doubt, LocalArchive, Trust};
use zoi_resolver::local;

mod common;

/// The registry of these tests.
const REGISTRY: &str = "testreg";

/// A home with one registry, whose packages one key signs.
struct Fixture {
    /// Keeps the environment of the test.
    _ctx: common::TestContextGuard,
    /// The home, and where the files are.
    tmp: TempDir,
    /// The key of the registry.
    registry: openpgp::Cert,
    /// A key nobody knows.
    stranger: openpgp::Cert
}

/// What an archive is made of.
struct Parts {
    /// The version.
    version: &'static str,
    /// More of its metadata.
    extra: &'static str,
    /// What comes after that in its definition.
    code: String,
    /// Whether its manifest says which package it is.
    named: bool
}

impl Default for Parts {
    fn default() -> Self {
        Self {
            version: "1.0.0",
            extra: "",
            code: String::new(),
            named: true
        }
    }
}

/// The entries of an archive, in order.
type Entries = Vec<(String, Vec<u8>)>;

impl Fixture {
    /// The home, with the key of the registry in the keyring.
    fn new() -> Self {
        use openpgp::serialize::SerializeInto;

        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        ctx.set_env_var("HOME", tmp.path());
        ctx.set_current_dir(tmp.path());
        common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());
        common::TestContextGuard::set_offline(true);
        let registry = signing_cert("Registry <registry@example.org>");
        let stranger = signing_cert("Stranger <stranger@example.org>");
        let public = registry.armored().to_vec().expect("public key");
        zoi_core::pgp::add_key_from_bytes(&public, "registry", true)
            .expect("the key is added");
        let fixture = Self {
            _ctx: ctx,
            tmp,
            registry,
            stranger
        };
        Self::configure(Some("registry"), None);
        fixture
    }

    /// Writes the configuration: the key of the registry, and the one that a
    /// policy demands.
    fn configure(authority: Option<&str>, policy: Option<&str>) {
        let mut config = types::Config {
            // Not the official registry, which has keys built into a release.
            default_registry: Some(types::Registry {
                handle: REGISTRY.to_string(),
                url: "https://example.com/registry.git".to_string(),
                authorities: authority.map(|key| vec![key.to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.policy.signature_enforcement =
            policy.map(|key| types::SignatureEnforcementPolicy {
                enable: true,
                trusted_keys: vec![key.to_string()],
                ..Default::default()
            });
        zoi_core::config::write_user_config(&config).expect("config");
    }

    /// Writes `entries` as the archive `name`.
    fn write(&self, name: &str, entries: &Entries) -> PathBuf {
        let path = self.tmp.path().join(name);
        write_archive(&path, entries);
        path
    }

    /// The archive of `parts`, signed by `signer`.
    fn archive(
        &self,
        parts: &Parts,
        signer: Option<&openpgp::Cert>
    ) -> PathBuf {
        let platform = zoi_core::utils::get_platform().expect("platform");
        self.write(
            &format!("hello-{}-1-{platform}.zpa", parts.version),
            &entries(parts, signer)
        )
    }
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

/// What is in the archive of `parts`, signed by `signer`.
fn entries(parts: &Parts, signer: Option<&openpgp::Cert>) -> Entries {
    let Parts {
        version,
        extra,
        code,
        named
    } = parts;
    let definition = format!(
        r#"metadata({{
    name = "hello", repo = "core", version = "{version}",
    description = "Says hello", license = "MIT",
    maintainer = {{ name = "test", email = "test" }},
    types = {{ "pre-compiled" }}, {extra}
}})
{code}
"#
    )
    .into_bytes();
    let content = format!("hello {version}").into_bytes();
    let file = zoi_core::hash::bytes_digest(&content);
    let mapped = serde_json::json!({
        "files": [{
            "dest": "${pkgstore}/share/hello.txt",
            "hash": file,
            "mode": 0o644
        }]
    });
    let mut manifest = serde_json::json!({
        "version": "2",
        "pool": { file.as_str(): { "size": content.len() } },
        "mappings": { "": { "scopes": { "user": mapped } } },
        archive_trust::PKG_LUA_HASH_KEY:
            zoi_core::hash::bytes_digest(&definition)
    });
    if *named && let Some(fields) = manifest.as_object_mut() {
        fields.insert(
            archive_trust::PACKAGE_IDENTITY_KEY.to_string(),
            serde_json::json!({
                "name": "hello", "sub_package": "",
                "version": version, "revision": "1"
            })
        );
    }
    let manifest = manifest.to_string().into_bytes();
    let signature = signer.map(|signer| sign(signer, &manifest));
    let mut entries = vec![
        ("hello.pkg.lua".to_string(), definition),
        ("manifest.json".to_string(), manifest),
    ];
    if let Some(signature) = signature {
        entries.push(("manifest.sig".to_string(), signature));
    }
    entries.push((format!("pool/{file}"), content));
    entries
}

/// Writes a tar + zstd archive holding `entries`.
fn write_archive(path: &Path, entries: &Entries) {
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
            .append_data(&mut header, name, data.as_slice())
            .expect("append entry");
    }
    builder.into_inner().expect("finish tar");
}

/// What `zoi package info` finds out about `file`.
fn look(file: &Path) -> anyhow::Result<About> {
    let copy = LocalArchive::copy(file, None)?;
    let about = copy.about()?;
    copy.check_contents()?;
    Ok(about)
}

/// Why nothing proves who made `file`.
fn doubt(file: &Path) -> Doubt {
    match look(file).expect("a readable file").signature {
        Trust::Unproven { reason } => reason,
        signed @ Trust::Signed { .. } => panic!("{signed:?}")
    }
}

/// Why `file` must not be installed.
fn refusal(file: &Path) -> String {
    look(file).expect_err("a refusal").to_string()
}

/// Runs `zoi install -y --scope user --sha256 DIGEST FILE`.
fn install(
    file: &Path,
    sha256: &str,
    require_signature: bool
) -> anyhow::Result<()> {
    cmd::install::args::InstallArgs {
        sources: vec![file.to_str().expect("text").to_string()],
        repo: None,
        force: false,
        all_optional: false,
        scope: Some(InstallScope::User),
        local: false,
        global: false,
        save: false,
        deps_only: false,
        build_deps_only: false,
        r#type: None,
        dry_run: false,
        build: false,
        frozen: false,
        explain: false,
        plan_json: false,
        retry: 1,
        verbose: false,
        purl: false,
        keep_siblings: false,
        sha256: Some(sha256.to_string()),
        require_signature
    }
    .run_with_plugins(true, None)
}

/// The versions of the package that are installed.
fn versions() -> Vec<String> {
    local::get_installed_manifests_in_scope(Scope::User)
        .expect("installed packages")
        .into_iter()
        .map(|manifest| manifest.version)
        .collect()
}

#[test]
fn a_file_signed_by_a_registry_says_which() {
    let test = Fixture::new();
    let file = test.archive(&Parts::default(), Some(&test.registry));
    let about = look(&file).expect("a good file");
    assert_eq!(
        about.signature,
        Trust::Signed {
            registry: Some(REGISTRY.to_string()),
            key: test.registry.fingerprint().to_hex()
        }
    );
    assert_eq!(about.name, "hello");
    assert_eq!(about.version, "1.0.0-1");
    assert_eq!(about.description, "Says hello");
    assert_eq!(about.size, fs::metadata(&file).expect("file").len());
    assert_eq!(about.installed_size, "hello 1.0.0".len() as u64);
    assert!(!about.runs_commands);
    assert_eq!(about.installed, Vec::new());

    // Programs read these names.
    let json = serde_json::to_value(&about).expect("json");
    assert_eq!(json.pointer("/signature/state"), Some(&"signed".into()));
    assert_eq!(json.pointer("/signature/registry"), Some(&REGISTRY.into()));
}

#[test]
fn nothing_proves_who_made_the_other_files() {
    let test = Fixture::new();
    let parts = Parts::default();
    assert_eq!(doubt(&test.archive(&parts, None)), Doubt::Unsigned);
    assert_eq!(
        doubt(&test.archive(&parts, Some(&test.stranger))),
        Doubt::UnknownKey
    );
    // An older Zoi did not write down which package it built.
    let unnamed = Parts {
        named: false,
        ..Default::default()
    };
    assert_eq!(
        doubt(&test.archive(&unnamed, Some(&test.registry))),
        Doubt::PartlySigned
    );
    // The key is in the keyring, but of no registry.
    Fixture::configure(None, None);
    assert_eq!(
        doubt(&test.archive(&parts, Some(&test.registry))),
        Doubt::OtherKey
    );
}

#[test]
fn a_file_changed_after_it_was_signed_is_refused() {
    let test = Fixture::new();
    let good = entries(&Parts::default(), Some(&test.registry));
    let changed = |entry: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let mut entries = good.clone();
        for (name, data) in &mut entries {
            if name.starts_with(entry) {
                change(data);
            }
        }
        refusal(&test.write("changed.zpa", &entries))
    };
    let manifest = changed("manifest.json", &|data| data.push(b' '));
    assert!(manifest.contains("signature"), "{manifest}");
    let definition = changed("hello.pkg.lua", &|data| {
        data.extend_from_slice(b"\n-- more\n");
    });
    assert!(definition.contains("signature"), "{definition}");
    let content = changed("pool/", &|data| data.fill(b'x'));
    assert!(content.contains("damaged"), "{content}");

    // Cut off, and no archive at all.
    let whole = fs::read(test.archive(&Parts::default(), None)).expect("read");
    let part = test.tmp.path().join("part.zpa");
    fs::write(&part, whole.get(..whole.len() / 2).expect("half"))
        .expect("write");
    assert!(refusal(&part).contains("damaged"));
    fs::write(&part, "text").expect("write");
    assert!(refusal(&part).contains("damaged"));
}

#[test]
fn a_file_for_another_platform_is_refused() {
    let test = Fixture::new();
    let good = entries(&Parts::default(), Some(&test.registry));
    let here = zoi_core::utils::get_platform().expect("platform");
    let other = ["linux-amd64", "linux-arm64"]
        .into_iter()
        .find(|platform| *platform != here)
        .expect("another one");
    let named = test.write(&format!("hello-1.0.0-1-{other}.zpa"), &good);
    assert!(refusal(&named).contains(other));

    let elsewhere = if cfg!(windows) { "linux" } else { "windows" };
    let parts = Parts {
        extra: if cfg!(windows) {
            r#"platforms = { "linux" }"#
        } else {
            r#"platforms = { "windows" }"#
        },
        ..Default::default()
    };
    let said = refusal(&test.archive(&parts, Some(&test.registry)));
    assert!(said.contains(elsewhere), "{said}");
}

#[test]
fn a_policy_decides_which_files_may_be_installed() {
    let test = Fixture::new();
    Fixture::configure(None, Some("registry"));
    let parts = Parts::default();
    assert!(refusal(&test.archive(&parts, None)).contains("not signed"));
    assert!(
        refusal(&test.archive(&parts, Some(&test.stranger)))
            .contains("not signed with one of them")
    );
    let about = look(&test.archive(&parts, Some(&test.registry)))
        .expect("signed with the key");
    assert!(matches!(
        about.signature,
        Trust::Signed { registry: None, .. }
    ));
}

/// Looking at a file does nothing that its definition says.
#[test]
fn looking_at_a_file_runs_nothing_of_it() {
    let test = Fixture::new();
    let mark = test.tmp.path().join("mark");
    let path = mark.to_str().expect("text").replace('\\', "/");
    for code in [
        format!("cmd([[touch '{path}']])"),
        format!("os.execute([[touch '{path}']])"),
        format!("io.open([[{path}]], 'w'):close()"),
        "UTILS.FETCH.url('http://127.0.0.1:9/')".to_string()
    ] {
        let parts = Parts {
            code: code.clone(),
            ..Default::default()
        };
        assert!(look(&test.archive(&parts, None)).is_err(), "{code}");
        assert!(!mark.exists(), "{code}");
    }
    let hooks = Parts {
        code: format!("hooks({{ post_install = {{ [[touch '{path}']] }} }})"),
        ..Default::default()
    };
    let about = look(&test.archive(&hooks, None)).expect("a good file");
    assert!(about.runs_commands);
    assert!(!mark.exists());
}

/// Only the file that was looked at is installed, whatever is at its path by
/// then, and whatever it is called.
#[test]
fn only_the_file_that_was_looked_at_is_installed() {
    let test = Fixture::new();
    let good = entries(&Parts::default(), Some(&test.registry));
    let file = test.write(
        if cfg!(windows) {
            "-it's mine \u{645} @2 #1.zpa"
        } else {
            "-it's \"mine\": \u{645} @2 #1.zpa"
        },
        &good
    );
    let about = look(&file).expect("a good file");

    // Somebody puts another one there, as well signed.
    let newer = Parts {
        version: "2.0.0",
        ..Default::default()
    };
    write_archive(&file, &entries(&newer, Some(&test.registry)));
    let error = install(&file, &about.sha256, true).expect_err("another file");
    assert!(error.to_string().contains("not the one"), "{error}");
    assert_eq!(versions(), Vec::<String>::new());

    write_archive(&file, &good);
    install(&file, &about.sha256, true).expect("the file");
    assert_eq!(versions(), ["1.0.0"]);

    // What is installed is compared with what a file has.
    let compared = |file: &Path| {
        let about = look(file).expect("a good file");
        about.installed.first().map(|copy| {
            assert_eq!(copy.registry, "local");
            assert_eq!(copy.scope, Scope::User);
            copy.file_is
        })
    };
    assert_eq!(compared(&file), Some(Compared::Same));
    let newer = test.archive(&newer, None);
    assert_eq!(compared(&newer), Some(Compared::Newer));

    // It replaces it.
    let about = look(&newer).expect("a good file");
    install(&newer, &about.sha256, false).expect("the newer one");
    assert_eq!(versions(), ["2.0.0"]);
    assert_eq!(compared(&file), Some(Compared::Older));
}

/// What was shown as signed is not installed where its key is not trusted.
#[test]
fn a_signature_can_be_required() {
    let test = Fixture::new();
    let file = test.archive(&Parts::default(), Some(&test.registry));
    let about = look(&file).expect("a good file");
    Fixture::configure(None, None);
    let error = install(&file, &about.sha256, true).expect_err("not trusted");
    assert!(error.to_string().contains("not signed"), "{error}");
    assert_eq!(versions(), Vec::<String>::new());
}
