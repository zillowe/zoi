//! Tests of the Lua API run in a full build environment.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use mlua::{Lua, Table};

use crate::functions::setup_lua_environment;

/// Sets up a full environment for `linux-amd64` with `build_dir` and, when
/// given, `staging_dir`, as `package()` (with staging) or `prepare()` and
/// `build()` (without) see it.
fn env(build_dir: &Path, staging_dir: Option<&Path>) -> Lua {
    let lua = Lua::new();
    setup_lua_environment(
        &lua,
        "linux-amd64",
        Some("1.0.0"),
        None,
        None,
        build_dir.to_str(),
        staging_dir.and_then(Path::to_str),
        None,
        Some(zoi_core::types::Scope::User),
        Some("source"),
        true
    )
    .expect("setup");
    lua
}

/// The destinations of the `zcp` operations recorded so far, by source.
fn zcp_ops(lua: &Lua) -> Vec<(String, String)> {
    let Ok(ops) = lua.globals().get::<Table>("__ZoiBuildOperations") else {
        return Vec::new();
    };
    ops.sequence_values::<Table>()
        .map(|op| {
            let op = op.expect("op");
            (
                op.get::<String>("source").expect("source"),
                op.get::<String>("destination").expect("destination")
            )
        })
        .collect()
}

/// Serves one HTTP response with `status` and `body` on a local port and
/// returns its URL.
fn serve_once(status: &'static str, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{addr}/file.txt")
}

/// `LOCATION`'s staging paths raise a clear error in `prepare()` and `build()`
/// instead of pointing at the real store (or `/`).
#[test]
fn staging_locations_are_unavailable_before_package() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    let err = lua
        .load("return LOCATION.PKGSTORE")
        .eval::<mlua::Value>()
        .expect_err("PKGSTORE must not be readable in build()");
    assert!(err.to_string().contains("only available in package()"));
    assert!(lua.load("return LOCATION.STAGINGDIR").exec().is_err());
    // The build directory stays readable.
    let dir: String = lua
        .load("return LOCATION.BUILDDIR")
        .eval()
        .expect("BUILDDIR");
    assert_eq!(dir, build.path().to_string_lossy());

    let staging = build.path().join("staging");
    let lua = env(build.path(), Some(&staging));
    let store: String = lua
        .load("return LOCATION.PKGSTORE")
        .eval()
        .expect("PKGSTORE");
    assert_eq!(store, staging.join("pkgstore").to_string_lossy());
}

/// `zman` walks a directory recursively, resolved against the build
/// directory, and files each page by its own section.
#[test]
fn zman_walks_directories_and_infers_sections() {
    let build = tempfile::tempdir().expect("tempdir");
    let man = build.path().join("doc/man");
    fs::create_dir_all(man.join("sub")).expect("mkdir");
    fs::write(man.join("foo.1"), "a").expect("write");
    fs::write(man.join("sub/bar.5.gz"), "b").expect("write");
    fs::write(man.join("sub/baz.3pm"), "c").expect("write");
    fs::write(man.join("Makefile.am"), "not a page").expect("write");
    let staging = build.path().join("staging");
    let lua = env(build.path(), Some(&staging));

    lua.load(r#"zman("doc/man")"#).exec().expect("zman");

    let mut ops = zcp_ops(&lua);
    ops.sort();
    assert_eq!(
        ops,
        vec![
            (
                "doc/man/foo.1".to_string(),
                "${pkgstore}/man/man1/foo.1".to_string()
            ),
            (
                "doc/man/sub/bar.5.gz".to_string(),
                "${pkgstore}/man/man5/bar.5.gz".to_string()
            ),
            (
                "doc/man/sub/baz.3pm".to_string(),
                "${pkgstore}/man/man3/baz.3pm".to_string()
            ),
        ]
    );
}

/// `UTILS.FS.exists`, `verifyHash` and `UTILS.ARCHIVE.list` look in the
/// build directory before the working directory.
#[test]
fn file_apis_resolve_against_the_build_directory() {
    let build = tempfile::tempdir().expect("tempdir");
    fs::write(build.path().join("only-in-build.txt"), "abc").expect("write");
    let lua = env(build.path(), None);

    let exists: bool = lua
        .load(r#"return UTILS.FS.exists("only-in-build.txt")"#)
        .eval()
        .expect("exists");
    assert!(exists);

    // sha256 of "abc".
    let ok: bool = lua
        .load(
            r#"return verifyHash("only-in-build.txt",
            "sha256-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")"#
        )
        .eval()
        .expect("verifyHash");
    assert!(ok);
    // A mismatch is reported as false, not raised.
    let bad: bool = lua
        .load(r#"return verifyHash("only-in-build.txt", "sha256-00")"#)
        .eval()
        .expect("verifyHash mismatch");
    assert!(!bad);
}

/// `UTILS.EXTRACT` handles plain `.tar` (made here with
/// `UTILS.MAKE_ARCHIVE`) and `.tar.bz2`.
#[test]
fn extract_supports_plain_and_bzip2_tarballs() {
    let build = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(build.path().join("src")).expect("mkdir");
    fs::write(build.path().join("src/hello.txt"), "hi").expect("write");
    let lua = env(build.path(), None);

    lua.load(r#"UTILS.MAKE_ARCHIVE("src", "src.tar", "tar")"#)
        .exec()
        .expect("make tar");
    lua.load(r#"UTILS.EXTRACT("src.tar", "plain")"#)
        .exec()
        .expect("extract .tar");
    assert!(build.path().join("plain/src/hello.txt").is_file());

    let tar_bytes = fs::read(build.path().join("src.tar")).expect("read tar");
    let mut encoder = bzip2::write::BzEncoder::new(
        fs::File::create(build.path().join("src.tar.bz2")).expect("create"),
        bzip2::Compression::default()
    );
    encoder.write_all(&tar_bytes).expect("compress");
    encoder.finish().expect("finish");
    lua.load(r#"UTILS.EXTRACT("src.tar.bz2", "bz")"#)
        .exec()
        .expect("extract .tar.bz2");
    assert!(build.path().join("bz/src/hello.txt").is_file());

    let listed: Vec<String> = lua
        .load(r#"return UTILS.ARCHIVE.list("src.tar.bz2")"#)
        .eval()
        .expect("list");
    assert!(listed.iter().any(|p| p.ends_with("hello.txt")));
}

/// `UTILS.FILE` writes into the build directory, never relative to the
/// process's working directory, and refuses paths that leave it.
#[test]
fn utils_file_writes_into_the_build_directory() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    let url = serve_once("200 OK", "remote");
    lua.load(format!(r#"UTILS.FILE("{url}", "dl/remote.txt")"#))
        .exec()
        .expect("UTILS.FILE");
    assert_eq!(
        fs::read_to_string(build.path().join("dl/remote.txt")).expect("read"),
        "remote"
    );

    assert!(
        lua.load(r#"UTILS.FILE("http://127.0.0.1:1/x", "../escape.txt")"#)
            .exec()
            .is_err()
    );
}

/// `UTILS.FETCH.url` raises on an error status instead of returning the
/// error page.
#[test]
fn fetch_url_fails_on_error_status() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    let url = serve_once("404 Not Found", "not found");
    let err = lua
        .load(format!(r#"return UTILS.FETCH.url("{url}")"#))
        .eval::<String>()
        .expect_err("a 404 must raise");
    assert!(err.to_string().contains("404"));
}
