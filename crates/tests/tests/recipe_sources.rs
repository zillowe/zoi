//! Declarative recipe `sources`: downloading from a local server with the
//! pinned digest (right and wrong), `path` sources beside the recipe,
//! detached signatures (good, bad, from an unknown key, over the
//! decompressed file), reuse of the source cache, `--offline`, the static
//! checks of `zoi package doctor`, and a whole `zoi package build`.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha512};
use tempfile::tempdir;
use zoi_core::pgp::sequoia_openpgp as openpgp;
use zoi_core::source::Source;
use zoi_core::types::Package;
use zoi_package::sources::{self, SourceOptions};

mod common;

/// How often each path was requested from a [`serve`]d server.
type Hits = Arc<Mutex<HashMap<String, usize>>>;

/// Serves `files` (path → body) over HTTP on a background thread, `404` for
/// anything else. Returns the base URL and the request counts.
fn serve(files: HashMap<String, Vec<u8>>) -> (String, Hits) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind an ephemeral port");
    let address = listener.local_addr().expect("read the bound address");
    let hits: Hits = Arc::default();
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader =
                BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err()
                    || header.trim().is_empty()
                {
                    break;
                }
            }
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            *counter
                .lock()
                .expect("hits lock")
                .entry(path.clone())
                .or_default() += 1;
            let _ = match files.get(&path) {
                Some(body) => stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: \
                             {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes()
                    )
                    .and_then(|()| stream.write_all(body)),
                None => stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\
                      Connection: close\r\n\r\n"
                )
            };
        }
    });
    (format!("http://{address}"), hits)
}

/// How often `path` was requested.
fn hits_of(hits: &Hits, path: &str) -> usize {
    hits.lock()
        .expect("hits lock")
        .get(path)
        .copied()
        .unwrap_or_default()
}

/// The SHA-512 of `bytes`, as hex.
fn sha512(bytes: &[u8]) -> String {
    hex::encode(Sha512::digest(bytes))
}

/// An uncompressed tar holding `<top>/hello.txt`.
fn tar_bytes(top: &str) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let body = b"hello from upstream\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(body.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, format!("{top}/hello.txt"), &body[..])
        .expect("append to tar");
    builder.into_inner().expect("finish tar")
}

/// `bytes` compressed with gzip.
fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default()
    );
    encoder.write_all(bytes).expect("gzip");
    encoder.finish().expect("finish gzip")
}

/// A fresh signing certificate.
fn new_cert() -> openpgp::Cert {
    openpgp::cert::CertBuilder::general_purpose(["Upstream <u@example.org>"])
        .generate()
        .expect("generate a certificate")
        .0
}

/// The armored public key of `cert`.
fn armored(cert: &openpgp::Cert) -> Vec<u8> {
    use openpgp::serialize::SerializeInto;
    cert.armored().to_vec().expect("armor the certificate")
}

/// A detached, armored signature over `data` made with `cert`.
fn sign(cert: &openpgp::Cert, data: &[u8]) -> Vec<u8> {
    use openpgp::serialize::stream::{Armorer, Message, Signer};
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
        .expect("a signing key")
        .key()
        .clone()
        .into_keypair()
        .expect("a key pair");
    let mut out = Vec::new();
    {
        let message = Message::new(&mut out);
        let message = Armorer::new(message)
            .kind(openpgp::armor::Kind::Signature)
            .build()
            .expect("armorer");
        let mut signer = Signer::new(message, keypair)
            .expect("signer")
            .detached()
            .build()
            .expect("detached signer");
        signer.write_all(data).expect("sign");
        signer.finalize().expect("finish the signature");
    }
    out
}

/// An isolated build: `HOME` (and so the source cache) under `root`, a
/// recipe directory and a build directory.
struct Fixture {
    /// The recipe's directory.
    recipe_dir: PathBuf,
    /// The build directory sources are placed in.
    build_dir: PathBuf
}

impl Fixture {
    /// Sets up the directories under `root`.
    fn new(ctx: &mut common::TestContextGuard, root: &Path) -> Self {
        ctx.set_env_var("HOME", root.join("home"));
        ctx.remove_env_var("XDG_CACHE_HOME");
        ctx.set_env_var("XDG_DATA_HOME", root.join("data"));
        common::TestContextGuard::set_offline(false);
        let recipe_dir = root.join("recipe");
        let build_dir = root.join("build");
        fs::create_dir_all(&recipe_dir).expect("recipe dir");
        fs::create_dir_all(&build_dir).expect("build dir");
        Self {
            recipe_dir,
            build_dir
        }
    }

    /// Fetches and places `list` into a fresh build directory.
    fn fetch(&self, list: &[Source]) -> anyhow::Result<Vec<PathBuf>> {
        let _ = fs::remove_dir_all(&self.build_dir);
        fs::create_dir_all(&self.build_dir)?;
        let refs: Vec<&Source> = list.iter().collect();
        let opts = SourceOptions {
            pkg_lua_dir: &self.recipe_dir,
            build_dir: &self.build_dir,
            platform: "linux-amd64",
            build_type: Some("source"),
            quiet: true
        };
        Ok(sources::fetch_and_place(&refs, &opts)?
            .into_iter()
            .map(|placed| placed.path)
            .collect())
    }
}

/// The source of `url` pinned with `digest`.
fn url_source(url: String, digest: String) -> Source {
    Source {
        url: vec![url],
        sha512: Some(digest),
        ..Default::default()
    }
}

#[test]
fn a_url_source_is_verified_unpacked_cached_and_reused_offline() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let tarball = gzip(&tar_bytes("foo-1.0"));
    let digest = sha512(&tarball);
    let (base, hits) =
        serve(HashMap::from([("/foo-1.0.tar.gz".to_string(), tarball)]));
    let list = [url_source(format!("{base}/foo-1.0.tar.gz"), digest)];

    let placed = fx.fetch(&list).expect("first fetch");
    assert_eq!(placed, vec![fx.build_dir.clone()]);
    assert_eq!(
        fs::read_to_string(fx.build_dir.join("foo-1.0/hello.txt"))
            .expect("unpacked file"),
        "hello from upstream\n"
    );
    // An unpacked archive is not kept unless asked for.
    assert!(!fx.build_dir.join("foo-1.0.tar.gz").exists());
    assert_eq!(hits_of(&hits, "/foo-1.0.tar.gz"), 1);

    fx.fetch(&list).expect("second fetch");
    assert_eq!(hits_of(&hits, "/foo-1.0.tar.gz"), 1, "served from cache");

    common::TestContextGuard::set_offline(true);
    let offline = fx.fetch(&list);
    common::TestContextGuard::set_offline(false);
    offline.expect("an offline fetch uses the cache");
    assert!(fx.build_dir.join("foo-1.0/hello.txt").exists());
    assert_eq!(hits_of(&hits, "/foo-1.0.tar.gz"), 1);
}

#[test]
fn a_wrong_digest_fails_naming_expected_and_actual() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let body = b"not what the recipe pinned".to_vec();
    let actual = sha512(&body);
    let (base, _hits) = serve(HashMap::from([("/tool.bin".to_string(), body)]));
    let expected = "ab".repeat(64);
    let list = [url_source(format!("{base}/tool.bin"), expected.clone())];

    let error = format!("{:#}", fx.fetch(&list).expect_err("must fail"));
    assert!(error.contains("sha512 mismatch"), "{error}");
    assert!(error.contains(&expected), "{error}");
    assert!(error.contains(&actual), "{error}");
    assert!(!fx.build_dir.join("tool.bin").exists());

    // Nothing was cached: offline, it is missing.
    common::TestContextGuard::set_offline(true);
    let offline = fx.fetch(&list);
    common::TestContextGuard::set_offline(false);
    let error = format!("{:#}", offline.expect_err("not cached"));
    assert!(error.contains("offline"), "{error}");
}

#[test]
fn a_mirror_is_tried_after_a_file_with_a_wrong_digest() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fixture = Fixture::new(&mut ctx, tmp.path());
    let archive = gzip(&tar_bytes("demo-1.0"));
    let (base, hits) = serve(HashMap::from([
        ("/broken.tar.gz".to_string(), b"<html>busy</html>".to_vec()),
        ("/demo-1.0.tar.gz".to_string(), archive.clone())
    ]));
    let mut source =
        url_source(format!("{base}/broken.tar.gz"), sha512(&archive));
    source.url.push(format!("{base}/demo-1.0.tar.gz"));

    fixture
        .fetch(&[source])
        .expect("the mirror has the right file");
    assert_eq!(hits_of(&hits, "/broken.tar.gz"), 1);
    assert_eq!(hits_of(&hits, "/demo-1.0.tar.gz"), 1);
}

#[test]
fn a_url_source_without_a_digest_or_with_a_bad_one_is_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let unpinned = Source {
        url: vec!["https://example.invalid/x.tar.gz".to_string()],
        ..Default::default()
    };
    let error = format!("{:#}", fx.fetch(&[unpinned]).expect_err("unpinned"));
    assert!(error.contains("sha512"), "{error}");

    let skipped = url_source(
        "https://example.invalid/x.tar.gz".to_string(),
        "SKIP".to_string()
    );
    let error = format!("{:#}", fx.fetch(&[skipped]).expect_err("SKIP"));
    assert!(error.contains("hex digits"), "{error}");

    let ftp =
        url_source("ftp://example.invalid/x".to_string(), "ab".repeat(64));
    let error = format!("{:#}", fx.fetch(&[ftp]).expect_err("ftp"));
    assert!(error.contains("unsupported URL"), "{error}");
}

#[test]
fn path_sources_come_from_the_recipe_directory_only() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    fs::create_dir_all(fx.recipe_dir.join("patches")).expect("mkdir");
    fs::write(fx.recipe_dir.join("patches/fix.patch"), "--- a\n+++ b\n")
        .expect("write patch");
    fs::write(tmp.path().join("secret"), "outside").expect("write secret");

    let patch = Source {
        path: Some("patches/fix.patch".to_string()),
        sha512: Some(sha512(b"--- a\n+++ b\n")),
        ..Default::default()
    };
    let dir = Source {
        path: Some("patches".to_string()),
        name: Some("all-patches".to_string()),
        ..Default::default()
    };
    let placed = fx.fetch(&[patch, dir]).expect("local sources");
    assert_eq!(
        placed,
        vec![
            fx.build_dir.join("fix.patch"),
            fx.build_dir.join("all-patches")
        ]
    );
    assert!(fx.build_dir.join("all-patches/fix.patch").is_file());

    let escaping = Source {
        path: Some("../secret".to_string()),
        ..Default::default()
    };
    let error = format!("{:#}", fx.fetch(&[escaping]).expect_err("escape"));
    assert!(error.contains("outside the recipe"), "{error}");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            tmp.path().join("secret"),
            fx.recipe_dir.join("link")
        )
        .expect("symlink");
        let via_link = Source {
            path: Some("link".to_string()),
            ..Default::default()
        };
        let error = format!("{:#}", fx.fetch(&[via_link]).expect_err("link"));
        assert!(error.contains("outside the recipe"), "{error}");
    }
}

#[test]
fn signatures_need_a_good_signature_from_a_listed_key() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let upstream = new_cert();
    let stranger = new_cert();
    let fpr = upstream.fingerprint().to_hex();
    fs::create_dir_all(fx.recipe_dir.join("keys/pgp")).expect("mkdir");
    fs::write(
        fx.recipe_dir.join(format!("keys/pgp/{fpr}.asc")),
        armored(&upstream)
    )
    .expect("write key");
    fs::write(fx.recipe_dir.join("stranger.asc"), armored(&stranger))
        .expect("write key");

    let good = b"good release".to_vec();
    let forged = b"forged release".to_vec();
    let (base, _hits) = serve(HashMap::from([
        ("/good.bin".to_string(), good.clone()),
        ("/good.bin.sig".to_string(), sign(&upstream, &good)),
        ("/forged.bin".to_string(), forged.clone()),
        ("/forged.bin.sig".to_string(), sign(&stranger, &forged))
    ]));
    let signed = |file: &str, body: &[u8], keys: Vec<String>| Source {
        url: vec![format!("{base}/{file}")],
        sha512: Some(sha512(body)),
        sig: vec![".sig".to_string()],
        keys,
        ..Default::default()
    };

    // By fingerprint, found beside the recipe as keys/pgp/<FPR>.asc.
    fx.fetch(&[signed("good.bin", &good, vec![fpr.clone()])])
        .expect("good signature");
    assert!(fx.build_dir.join("good.bin").is_file());

    // Signed by a key the recipe does not list.
    let error = format!(
        "{:#}",
        fx.fetch(&[signed("forged.bin", &forged, vec![fpr.clone()])])
            .expect_err("bad signature")
    );
    assert!(error.contains("no good signature"), "{error}");
    assert!(!fx.build_dir.join("forged.bin").exists());

    // A key that is nowhere to be found.
    let unknown = "0123456789ABCDEF0123456789ABCDEF01234567".to_string();
    let error = format!(
        "{:#}",
        fx.fetch(&[signed("good.bin", &good, vec![unknown])])
            .expect_err("unknown key")
    );
    assert!(error.contains("no key"), "{error}");

    // `sig` without `keys`, and `keys` without `sig`.
    let mut no_keys = signed("good.bin", &good, Vec::new());
    assert!(fx.fetch(std::slice::from_ref(&no_keys)).is_err());
    no_keys.sig.clear();
    no_keys.keys = vec![fpr];
    assert!(fx.fetch(&[no_keys]).is_err());

    // A key file path and an inline key work as well.
    fx.fetch(&[signed(
        "forged.bin",
        &forged,
        vec!["stranger.asc".to_string()]
    )])
    .expect("key file");
    let inline = String::from_utf8(armored(&stranger)).expect("utf-8");
    fx.fetch(&[signed("forged.bin", &forged, vec![inline])])
        .expect("inline key");
}

#[test]
fn a_signature_can_cover_the_decompressed_file() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let upstream = new_cert();
    fs::write(fx.recipe_dir.join("upstream.asc"), armored(&upstream))
        .expect("write key");
    let tar = tar_bytes("linux-1.0");
    let compressed = gzip(&tar);
    let other = gzip(&tar_bytes("other-1.0"));
    let (base, all_hits) = serve(HashMap::from([
        ("/linux-1.0.tar.gz".to_string(), compressed.clone()),
        ("/linux-1.0.tgz".to_string(), compressed.clone()),
        ("/again.tar.gz".to_string(), compressed.clone()),
        ("/other.tar.gz".to_string(), other.clone()),
        ("/linux-1.0.tar.sign".to_string(), sign(&upstream, &tar))
    ]));
    let mut source = Source {
        url: vec![format!("{base}/linux-1.0.tar.gz")],
        sha512: Some(sha512(&compressed)),
        sig: vec![format!("{base}/linux-1.0.tar.sign")],
        keys: vec!["upstream.asc".to_string()],
        sig_decompressed: true,
        ..Default::default()
    };
    fx.fetch(std::slice::from_ref(&source))
        .expect("signature over the tar");
    assert!(fx.build_dir.join("linux-1.0/hello.txt").is_file());

    // `.tgz` is the same, and the signature has to be over that tar.
    let named = |name: &str, digest: String| Source {
        url: vec![format!("{base}/{name}")],
        sha512: Some(digest),
        ..source.clone()
    };
    fx.fetch(&[named("linux-1.0.tgz", sha512(&compressed))])
        .expect("a .tgz");
    let error = fx
        .fetch(&[named("other.tar.gz", sha512(&other))])
        .expect_err("another tar");
    let error = format!("{error:#}");
    assert!(error.contains("no good signature"), "{error}");

    // The pinned digest comes first, however good the signature is.
    let hits = hits_of(&all_hits, "/linux-1.0.tar.sign");
    let error = fx
        .fetch(&[named("again.tar.gz", sha512(b"something else"))])
        .expect_err("the wrong digest");
    let error = format!("{error:#}");
    assert!(!error.contains("signature"), "{error}");
    assert_eq!(hits_of(&all_hits, "/linux-1.0.tar.sign"), hits);
    let mut unpinned = source.clone();
    unpinned.sha512 = None;
    assert!(fx.fetch(&[unpinned]).is_err(), "a digest is required");

    source.sig_decompressed = false;
    assert!(fx.fetch(&[source]).is_err(), "not over the .tar.gz");
}

/// A small file that decompresses to more than a source archive holds is not
/// read to its end to check a signature over that.
#[test]
fn a_decompression_bomb_is_refused() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let upstream = new_cert();
    fs::write(fx.recipe_dir.join("upstream.asc"), armored(&upstream))
        .expect("write key");
    // Just over 1 GiB, in 16 MiB parts that decompress one after another.
    let bomb = gzip(&vec![0; 16 << 20]).repeat(65);
    fs::write(fx.recipe_dir.join("bomb.tar.gz"), &bomb).expect("write it");
    fs::write(fx.recipe_dir.join("bomb.tar.sign"), sign(&upstream, b"x"))
        .expect("write a signature");
    let error = fx
        .fetch(&[Source {
            path: Some("bomb.tar.gz".to_string()),
            sig: vec!["bomb.tar.sign".to_string()],
            keys: vec!["upstream.asc".to_string()],
            sig_decompressed: true,
            ..Default::default()
        }])
        .expect_err("a bomb");
    let error = format!("{error:#}");
    assert!(error.contains("far more"), "{error}");
}

#[test]
fn recipe_sources_parse_and_doctor_checks_them() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());
    let recipe = fx.recipe_dir.join("demo.pkg.lua");
    fs::write(
        &recipe,
        format!(
            r#"
local version = ZOI.VERSION or "1.0"
metadata({{
  name = "demo", repo = "community", version = version,
  description = "demo", license = "MIT",
  maintainer = {{ name = "x", email = "x@example.org" }},
  types = {{ "source" }},
  sources = {{
    {{ url = {{ "https://a.example/demo-" .. version .. ".tar.gz",
               "https://b.example/demo-" .. version .. ".tar.gz" }},
      sha512 = "{digest}" }},
    {{ url = "http://plain.example/extra.bin", sha256 = "{short}",
      extract = false, platforms = {{ "linux" }} }},
    {{ url = "https://a.example/nohash.tar.gz" }},
    {{ path = "../outside.patch" }},
    {{ url = "https://a.example/s.bin", sha512 = "{digest}",
      keys = {{ "ABCDEF" }} }},
  }},
}})
"#,
            digest = "ab".repeat(64),
            short = "cd".repeat(32)
        )
    )
    .expect("write recipe");

    let pkg: Package = zoi::pkg::lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8"),
        None,
        None,
        true
    )
    .expect("parse");
    assert_eq!(pkg.sources.len(), 5);
    let first = pkg.sources.first().expect("first source");
    assert_eq!(first.url.len(), 2);
    assert_eq!(
        sources::source_name(first).ok().as_deref(),
        Some("demo-1.0.tar.gz")
    );

    let report =
        zoi::pkg::package::doctor::run(&recipe, None, None).expect("doctor");
    let errors = report.errors.join("\n");
    let warnings = report.warnings.join("\n");
    assert!(errors.contains("nohash.tar.gz' is downloaded but pins no digest"));
    assert!(errors.contains("outside the recipe"), "{errors}");
    assert!(errors.contains("has `keys` but no `sig`"), "{errors}");
    assert!(warnings.contains("plain http"), "{warnings}");
    assert!(!errors.contains("demo-1.0.tar.gz"), "{errors}");

    // A misspelled field is an error, not silently ignored.
    fs::write(
        &recipe,
        r#"
metadata({
  name = "demo", repo = "community", version = "1.0",
  description = "demo", license = "MIT",
  maintainer = { name = "x", email = "x@example.org" },
  types = { "source" },
  sources = { { url = "https://a.example/x.tar.gz", sha521 = "00" } },
})
"#
    )
    .expect("write recipe");
    let error = zoi::pkg::lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8"),
        None,
        None,
        true
    )
    .expect_err("unknown field");
    assert!(format!("{error:#}").contains("sha521"), "{error:#}");
}

#[test]
fn a_package_build_fetches_its_sources_before_prepare() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let tarball = gzip(&tar_bytes("tool-2.0"));
    let (base, hits) = serve(HashMap::from([(
        "/tool-2.0.tar.gz".to_string(),
        tarball.clone()
    )]));
    fs::write(fx.recipe_dir.join("extra.txt"), "local file\n")
        .expect("write extra");
    let recipe = fx.recipe_dir.join("tool.pkg.lua");
    fs::write(
        &recipe,
        format!(
            r#"
local version = ZOI.VERSION or "2.0"
metadata({{
  name = "tool", repo = "community", version = version,
  description = "tool", license = "MIT",
  maintainer = {{ name = "x", email = "x@example.org" }},
  types = {{ "source" }},
  sources = {{
    {{ url = "{base}/tool-" .. version .. ".tar.gz", sha512 = "{digest}" }},
    {{ path = "extra.txt" }},
  }},
}})
function prepare()
  -- Sources are in place before prepare() runs.
  cmd([[cat tool-2.0/hello.txt]], {{ check = true }})
  cmd([[cat extra.txt]], {{ check = true }})
  cmd([[echo patched >> tool-2.0/hello.txt]], {{ check = true }})
end
function package()
  zcp("tool-2.0/hello.txt", "${{pkgstore}}/share/hello.txt")
  zcp(SOURCES["extra.txt"], "${{pkgstore}}/share/extra.txt")
end
"#,
            digest = sha512(&tarball)
        )
    )
    .expect("write recipe");

    let out = tmp.path().join("out");
    let args = zoi::cmd::package::build::BuildCommand {
        package_file: recipe.clone(),
        verbose: false,
        r#type: None,
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: Some(out.clone()),
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: false,
        root_package: "@core/base:dev".to_string(),
        no_zsa: false,
        keep_zsa: false,
        offline_build: false,
        secret: Vec::new()
    };
    zoi::cmd::package::build::run(args).expect("build");
    let platform = zoi::utils::get_platform().expect("platform");
    let files = fs::read_to_string(
        out.join(format!("tool-2.0-1-{platform}.zpa.files"))
    )
    .expect("files list");
    assert!(files.contains("${pkgstore}/share/hello.txt"), "{files}");
    assert!(files.contains("${pkgstore}/share/extra.txt"), "{files}");
    assert_eq!(hits_of(&hits, "/tool-2.0.tar.gz"), 1);
}

#[test]
fn an_expired_key_is_only_a_warning_in_doctor() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let dir = tmp.path();

    // Valid for a day, two days ago: the signatures it made back then still
    // verify, so doctor cannot call it unusable.
    let day = std::time::Duration::from_hours(24);
    let created = std::time::SystemTime::now() - 2 * day;
    let cert = openpgp::cert::CertBuilder::general_purpose([
        "Upstream <u@example.org>"
    ])
    .set_creation_time(created)
    .set_validity_period(day)
    .generate()
    .expect("generate an expiring certificate")
    .0;
    let fpr = cert.fingerprint().to_hex();
    fs::create_dir_all(dir.join("keys/pgp")).expect("mkdir");
    fs::write(dir.join(format!("keys/pgp/{fpr}.asc")), armored(&cert))
        .expect("write key");

    let recipe = dir.join("r.pkg.lua");
    fs::write(
        &recipe,
        format!(
            r#"
metadata({{
  name = "r", repo = "community", version = "1.0",
  description = "r", license = "MIT",
  maintainer = {{ name = "x", email = "x@example.org" }},
  types = {{ "source" }},
  sources = {{ {{ url = "https://example.org/r.bin",
                 sha512 = "{digest}", sig = ".sig",
                 keys = {{ "{fpr}" }} }} }},
}})
"#,
            digest = "ab".repeat(64)
        )
    )
    .expect("write recipe");
    let report =
        zoi::pkg::package::doctor::run(&recipe, None, None).expect("doctor");
    let errors = report.errors.join("\n");
    assert!(!errors.contains(&fpr), "{errors}");
    let warnings = report.warnings.join("\n");
    assert!(warnings.contains("not valid today"), "{warnings}");
}

/// A real upstream key (iwd's, Marcel Holtmann's) whose self-signatures use
/// SHA-1, which Sequoia's standard policy rejects.
const SHA1_BOUND_KEY: &str = include_str!("assets/sha1-bound-key.asc");

/// Its fingerprint.
const SHA1_BOUND_FPR: &str = "E932D120BC2AEC444E558F0106CA9F5D1DCF2659";

#[test]
fn a_sha1_bound_key_fails_with_advice_to_rely_on_the_hash() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    fs::create_dir_all(fx.recipe_dir.join("keys/pgp")).expect("mkdir");
    fs::write(
        fx.recipe_dir.join(format!("keys/pgp/{SHA1_BOUND_FPR}.asc")),
        SHA1_BOUND_KEY
    )
    .expect("write key");

    // Any signature: the key itself is refused before it is checked.
    let body = b"release".to_vec();
    let (base, _hits) = serve(HashMap::from([
        ("/r.bin".to_string(), body.clone()),
        ("/r.bin.sig".to_string(), sign(&new_cert(), &body))
    ]));
    let source = Source {
        url: vec![format!("{base}/r.bin")],
        sha512: Some(sha512(&body)),
        sig: vec![".sig".to_string()],
        keys: vec![SHA1_BOUND_FPR.to_string()],
        ..Default::default()
    };
    let error = format!("{:#}", fx.fetch(&[source]).expect_err("SHA-1 key"));
    assert!(error.contains("SHA1"), "{error}");
    assert!(error.contains("rely on its pinned hash"), "{error}");

    // `zoi package doctor` says so before anything is downloaded.
    let recipe = fx.recipe_dir.join("r.pkg.lua");
    fs::write(
        &recipe,
        format!(
            r#"
metadata({{
  name = "r", repo = "community", version = "1.0",
  description = "r", license = "MIT",
  maintainer = {{ name = "x", email = "x@example.org" }},
  types = {{ "source" }},
  sources = {{ {{ url = "https://example.org/r.bin",
                 sha512 = "{digest}", sig = ".sig",
                 keys = {{ "{SHA1_BOUND_FPR}" }} }} }},
}})
"#,
            digest = "ab".repeat(64)
        )
    )
    .expect("write recipe");
    let report =
        zoi::pkg::package::doctor::run(&recipe, None, None).expect("doctor");
    let errors = report.errors.join("\n");
    assert!(errors.contains("never verify"), "{errors}");
    assert!(errors.contains("rely on its pinned hash"), "{errors}");
}

/// Two builds that need the same source at once download it once, instead
/// of writing the same partial file.
#[test]
fn a_source_wanted_by_two_builds_is_downloaded_once() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let fx = Fixture::new(&mut ctx, tmp.path());

    let body = vec![b'x'; 8 << 20];
    let digest = sha512(&body);
    let (base, hits) = serve(HashMap::from([("/big.bin".to_string(), body)]));
    let source = url_source(format!("{base}/big.bin"), digest);

    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let builds: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|name| {
                let build_dir = tmp.path().join(name);
                let (source, start, fx) = (&source, &start, &fx);
                scope.spawn(move || {
                    fs::create_dir_all(&build_dir).expect("build dir");
                    let opts = SourceOptions {
                        pkg_lua_dir: &fx.recipe_dir,
                        build_dir: &build_dir,
                        platform: "linux-amd64",
                        build_type: Some("source"),
                        quiet: true
                    };
                    start.wait();
                    sources::fetch_and_place(&[source], &opts)
                        .map(|placed| placed.len())
                })
            })
            .collect();
        for build in builds {
            let placed = build.join().expect("thread").expect("fetch");
            assert_eq!(placed, 1);
        }
    });
    assert_eq!(hits_of(&hits, "/big.bin"), 1);
}
