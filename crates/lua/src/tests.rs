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

/// The GPU is only looked for when it is asked for, and is no surprise then.
#[test]
fn the_system_table_knows_the_gpu_and_the_kernel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lua = env(dir.path(), None);
    let system: Table = lua.globals().get("SYSTEM").expect("SYSTEM");
    assert!(
        system
            .raw_get::<Option<String>>("GPU")
            .expect("raw")
            .is_none()
    );
    let gpu: Option<String> = system.get("GPU").expect("GPU");
    assert_eq!(gpu, zoi_core::utils::get_gpu_info());
    let kernel: Option<String> = system.get("KERNEL_VER").expect("kernel");
    assert_eq!(kernel, zoi_core::utils::get_kernel_version());
    if cfg!(target_os = "linux") {
        assert!(kernel.is_some_and(|kernel| !kernel.is_empty()));
    }
    let other: Option<String> = system.get("NO_SUCH_KEY").expect("nil");
    assert_eq!(other, None);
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

/// A link that is another name for a page beside it stays one; of every other
/// link, the page it leads to is staged.
#[cfg(unix)]
#[test]
fn zman_keeps_only_links_to_pages_beside_them() {
    use std::os::unix::fs::symlink;

    let build = tempfile::tempdir().expect("tempdir");
    let man = build.path().join("man");
    fs::create_dir_all(&man).expect("mkdir");
    fs::write(man.join("foo.1"), "a").expect("write");
    fs::write(build.path().join("shared.1"), "b").expect("write");
    for (target, link) in [
        ("foo.1", "alias.1"),
        ("foo.1", "other.5"),
        ("../shared.1", "far.1"),
        ("gone.1", "lost.1"),
        ("loop.1", "loop.1")
    ] {
        symlink(target, man.join(link)).expect("symlink");
    }
    let staging = build.path().join("staging");
    let lua = env(build.path(), Some(&staging));
    lua.load(r#"zman("man") zman("man/alias.1") zcp("man/alias.1", "x")"#)
        .exec()
        .expect("zman");

    let ops: Table = lua.globals().get("__ZoiBuildOperations").expect("ops");
    let followed: Vec<(String, bool)> = ops
        .sequence_values::<Table>()
        .map(|op| {
            let op = op.expect("op");
            let by: Option<String> = op.get("follow").expect("follow");
            (op.get("source").expect("source"), by.is_some())
        })
        .collect();
    let expected = [
        ("man/alias.1", false),
        ("man/far.1", true),
        ("man/foo.1", true),
        ("man/loop.1", true),
        ("man/lost.1", true),
        ("man/other.5", true),
        ("man/alias.1", true),
        ("man/alias.1", false)
    ];
    assert_eq!(followed, expected.map(|(page, by)| (page.to_string(), by)));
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

/// The first stream of `bytes` is half of them, the second the rest: what
/// `compress` makes of each, one after the other.
fn two_streams(
    bytes: &[u8],
    compress: impl Fn(&[u8]) -> std::io::Result<Vec<u8>>
) -> Vec<u8> {
    let (first, second) = bytes.split_at(bytes.len() / 2);
    let mut joined = compress(first).expect("compress");
    joined.extend(compress(second).expect("compress"));
    joined
}

/// Archives of several streams (as `pbzip2` makes) are read to the end.
#[test]
fn extract_reads_every_stream() {
    let build = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(build.path().join("src")).expect("mkdir");
    for name in ["a", "b"] {
        fs::write(build.path().join("src").join(name), [b'x'; 4000])
            .expect("write");
    }
    let lua = env(build.path(), None);
    lua.load(r#"UTILS.MAKE_ARCHIVE("src", "src.tar", "tar")"#)
        .exec()
        .expect("make tar");
    let tar = fs::read(build.path().join("src.tar")).expect("read");
    let gz = two_streams(&tar, |part| {
        let mut encoder = flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default()
        );
        encoder.write_all(part)?;
        encoder.finish()
    });
    let xz = two_streams(&tar, |part| {
        let mut encoder = liblzma::write::XzEncoder::new(Vec::new(), 6);
        encoder.write_all(part)?;
        encoder.finish()
    });
    let bz2 = two_streams(&tar, |part| {
        let mut encoder = bzip2::write::BzEncoder::new(
            Vec::new(),
            bzip2::Compression::default()
        );
        encoder.write_all(part)?;
        encoder.finish()
    });
    for (extension, bytes) in [("gz", gz), ("xz", xz), ("bz2", bz2)] {
        // A name that starts like a URL is still a file.
        let name = format!("httpd.tar.{extension}");
        fs::write(build.path().join(&name), bytes).expect("write");
        lua.load(format!(r#"UTILS.EXTRACT("{name}", "{extension}")"#))
            .exec()
            .expect("extract");
        for file in ["a", "b"] {
            let path = build.path().join(extension).join("src").join(file);
            assert_eq!(fs::read(path).expect("file").len(), 4000);
        }
    }
}

/// Writes a `.deb` with one member, `name`.
fn write_deb(path: &Path, name: &str, content: &[u8]) {
    let mut deb = ar::Builder::new(fs::File::create(path).expect("deb"));
    let header =
        ar::Header::new(name.as_bytes().to_vec(), content.len() as u64);
    deb.append(&header, content).expect("member");
}

/// A `.deb` with an uncompressed payload is unpacked, and one Zoi cannot
/// unpack is an error.
#[test]
fn extract_unpacks_a_deb_or_fails() {
    let build = tempfile::tempdir().expect("tempdir");
    fs::write(build.path().join("hello"), "hi").expect("write");
    let lua = env(build.path(), None);
    lua.load(r#"UTILS.MAKE_ARCHIVE("hello", "data.tar", "tar")"#)
        .exec()
        .expect("make tar");
    let tar = fs::read(build.path().join("data.tar")).expect("read");
    write_deb(&build.path().join("good.deb"), "data.tar", &tar);
    write_deb(&build.path().join("odd.deb"), "data.tar.lz", b"?");
    write_deb(&build.path().join("empty.deb"), "control.tar", b"?");

    lua.load(r#"UTILS.EXTRACT("good.deb", "good")"#)
        .exec()
        .expect("extract");
    assert!(build.path().join("good/hello").is_file());
    for name in ["odd", "empty"] {
        lua.load(format!(r#"UTILS.EXTRACT("{name}.deb", "{name}")"#))
            .exec()
            .expect_err("nothing was unpacked");
    }
}

/// `UTILS.MAKE_ARCHIVE` keeps permissions and links, also a dangling one,
/// and names an absolute source by its last component.
#[cfg(unix)]
#[test]
fn make_archive_keeps_modes_and_links() {
    use std::os::unix::fs::PermissionsExt;

    let build = tempfile::tempdir().expect("tempdir");
    let src = build.path().join("src");
    fs::create_dir_all(&src).expect("mkdir");
    fs::write(src.join("tool"), "x").expect("write");
    fs::set_permissions(src.join("tool"), fs::Permissions::from_mode(0o755))
        .expect("chmod");
    std::os::unix::fs::symlink("nowhere", src.join("link")).expect("link");
    let lua = env(build.path(), None);

    for (name, algorithm) in [
        ("a.zip", "zip"),
        ("a.tar", "tar"),
        ("a.tar.gz", "tar.gz"),
        ("a.tar.xz", "tar.xz"),
        ("a.tar.zst", "zst")
    ] {
        lua.load(format!(
            r#"UTILS.MAKE_ARCHIVE([[{}]], "{name}", "{algorithm}")
            UTILS.EXTRACT("{name}", "out-{name}")"#,
            src.display()
        ))
        .exec()
        .expect("make and extract");
        let out = build.path().join(format!("out-{name}")).join("src");
        let mode = fs::metadata(out.join("tool"))
            .expect("tool")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "{name}");
        assert_eq!(
            fs::read_link(out.join("link")).expect("link"),
            Path::new("nowhere"),
            "{name}"
        );
    }
}

/// `cmd` reads output that is not UTF-8, on stdout and stderr, and the
/// session goes on working.
#[cfg(unix)]
#[test]
fn cmd_reads_output_that_is_not_utf8() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    let (out, err, code): (String, String, i32) = lua
        .load(r"return cmd([[printf '\351\n'; printf '\351\n' >&2]], true)")
        .eval()
        .expect("cmd");
    assert_eq!(out, "\u{fffd}");
    assert_eq!((err.as_str(), code), ("\u{fffd}\n", 0));
    let (_, err, code): (String, String, i32) = lua
        .load(r"return cmd('/bin/sh -c \'echo again >&2\'', true)")
        .eval()
        .expect("cmd");
    assert_eq!((err.as_str(), code), ("again\n", 0));
}

/// `cmd` returns with everything the command wrote to stderr, and only
/// that, also in a session that traces its commands.
#[cfg(unix)]
#[test]
fn cmd_returns_all_of_stderr() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    for i in 0..50 {
        let (out, err, code): (String, String, i32) = lua
            .load(format!("return cmd('printf {i} >&2; (exit 3)', true)"))
            .eval()
            .expect("cmd");
        assert_eq!((out.as_str(), err, code), ("", i.to_string(), 3));
    }
    lua.load("cmd('set -x', true)").exec().expect("cmd");
    let (out, err): (String, String) = lua
        .load("return cmd('echo out; echo err >&2', true)")
        .eval()
        .expect("cmd");
    assert_eq!(out, "out");
    assert!(err.lines().any(|line| line == "err"), "{err}");
}

/// Output that is not UTF-8 ends neither the command nor the session. Text
/// that is comes back as it was printed.
#[cfg(unix)]
#[test]
fn cmd_takes_output_in_any_encoding() {
    let build = tempfile::tempdir().expect("tempdir");
    let lua = env(build.path(), None);
    let script = r"
        printf 'caf\303\251 \377 out\nmore\n'
        printf 'caf\303\251 \377 err\n' >&2
        echo last >&2
        exit 3
    ";
    lua.globals().set("SCRIPT", script).expect("set");
    let (out, err, code): (String, String, i32) = lua
        .load("return cmd('(' .. SCRIPT .. ')')")
        .eval()
        .expect("cmd");
    assert_eq!(out, "caf\u{e9} \u{fffd} out\nmore");
    assert_eq!(err.trim_end(), "caf\u{e9} \u{fffd} err\nlast");
    assert_eq!(code, 3);

    let error = lua
        .load(r"cmd([[printf '\377 why\n' >&2; false]], { check = true })")
        .exec()
        .expect_err("it failed");
    assert!(error.to_string().contains("why"), "{error}");
    let after: String = lua.load("return (cmd('echo on'))").eval().expect("on");
    assert_eq!(after, "on");
}

/// A patch that does not apply says which part failed.
#[cfg(target_os = "linux")]
#[test]
fn zpatch_failure_names_the_hunk() {
    if !zoi_core::utils::command_exists("patch") {
        return;
    }
    let build = tempfile::tempdir().expect("tempdir");
    fs::write(build.path().join("f"), "a\nb\n").expect("write");
    fs::write(
        build.path().join("p.diff"),
        "--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n x\n-y\n+z\n"
    )
    .expect("write");
    let lua = env(build.path(), None);
    let error = lua
        .load(r#"zpatch("p.diff")"#)
        .exec()
        .expect_err("the patch does not apply");
    assert!(error.to_string().contains("FAILED"), "{error}");
}
