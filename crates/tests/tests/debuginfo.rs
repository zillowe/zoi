//! `zoi debuginfo`: build-ids, finding the package that ships one, taking
//! the debug file out of its archive, and the debuginfod server.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::tempdir;
use zoi::cmd::debuginfo::{self, Answer};
use zoi::pkg::{db, types};

mod common;

/// A build-id the tests use when no compiler is at hand.
const BUILD_ID: &str = "ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12";

/// Compiles a tiny C program with debug info and a build-id into `dir`,
/// when a C compiler is installed.
fn compile(dir: &Path) -> Option<PathBuf> {
    let source = dir.join("hello.c");
    fs::write(&source, "int main(void) { return 0; }\n").ok()?;
    let program = dir.join("hello");
    let status = Command::new("cc")
        .arg("-g")
        .arg("-Wl,--build-id=sha1")
        .arg("-o")
        .arg(&program)
        .arg(&source)
        .status()
        .ok()?;
    status.success().then_some(program)
}

/// Writes a pooled `.zpa` whose `debug` sub-package has `content` as the
/// debug file of `build_id`, with `pool_content` in its pool (the same, or
/// tampered with).
fn write_zpa(path: &Path, build_id: &str, content: &[u8], pool_content: &[u8]) {
    let digest = zoi_core::hash::bytes_digest(content);
    let dest =
        format!("usr/lib/debug{}", debuginfo::debug_file_suffix(build_id));
    let mut scopes = BTreeMap::new();
    scopes.insert(
        types::Scope::System,
        types::ScopeMapping {
            files: vec![types::MappedFile {
                dest,
                hash: digest.clone(),
                mode: 0o644,
                mtime: None,
                owner: None,
                group: None,
                capabilities: None
            }],
            ..Default::default()
        }
    );
    let mut mappings = BTreeMap::new();
    mappings.insert(
        "debug".to_string(),
        types::SubPackageMapping {
            scopes,
            ..Default::default()
        }
    );
    let mut pool = BTreeMap::new();
    pool.insert(
        digest.clone(),
        types::PoolFileEntry {
            size: content.len() as u64
        }
    );
    let manifest = types::PooledZpaManifest {
        version: "1".to_string(),
        pool,
        mappings
    };
    let manifest = serde_json::to_vec(&manifest).expect("manifest json");

    let file = fs::File::create(path).expect("zpa");
    let encoder = zstd::stream::write::Encoder::new(file, 3).expect("zstd");
    let mut tar = tar::Builder::new(encoder);
    for (name, data) in [
        ("manifest.json".to_string(), manifest.as_slice()),
        (format!("pool/{digest}"), pool_content)
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data).expect("tar entry");
    }
    tar.into_inner()
        .expect("tar")
        .finish()
        .expect("zstd finish");
}

#[test]
fn build_ids_are_normalized_and_laid_out_like_gdb_expects() {
    assert_eq!(
        debuginfo::normalize_build_id(" AB12CD ").expect("valid"),
        "ab12cd"
    );
    assert!(debuginfo::normalize_build_id("abc").is_err(), "odd length");
    assert!(debuginfo::normalize_build_id("zz12").is_err(), "not hex");
    assert!(debuginfo::normalize_build_id("ab").is_err(), "too short");
    assert!(debuginfo::normalize_build_id("../../etc").is_err());
    assert_eq!(
        debuginfo::debug_file_rel(BUILD_ID),
        PathBuf::from(
            ".build-id/ab/12cd34ef56ab12cd34ef56ab12cd34ef56ab12.debug"
        )
    );
}

#[test]
fn the_build_id_is_read_from_a_program() {
    let dir = tempdir().expect("tempdir");
    let Some(program) = compile(dir.path()) else {
        eprintln!("No C compiler: skipped");
        return;
    };
    let id = debuginfo::build_id_of(&program).expect("build-id");
    assert_eq!(id.len(), 40, "{id}");
    // readelf agrees, when it is installed.
    if let Ok(out) = Command::new("readelf").arg("-n").arg(&program).output() {
        let notes = String::from_utf8_lossy(&out.stdout);
        if notes.contains("Build ID") {
            assert!(notes.contains(&id), "{notes}");
        }
    }
    let source = dir.path().join("hello.c");
    assert!(debuginfo::build_id_of(&source).is_err(), "not ELF");
}

#[test]
fn the_debug_file_is_taken_out_of_the_archive_and_checked() {
    let dir = tempdir().expect("tempdir");
    let content = b"\x7fELF fake debug file";
    let archive = dir.path().join("hello-1.0-1.debug.zpa");
    write_zpa(&archive, BUILD_ID, content, content);

    let dest = dir
        .path()
        .join("cache")
        .join(debuginfo::debug_file_rel(BUILD_ID));
    debuginfo::extract_debug_file(&archive, BUILD_ID, &dest).expect("extract");
    assert_eq!(fs::read(&dest).expect("debug file"), content);

    // Another build-id is not in it.
    let other = "00112233";
    assert!(
        debuginfo::extract_debug_file(&archive, other, &dir.path().join("x"))
            .is_err()
    );

    // A pool entry that does not match the manifest's digest is refused,
    // and nothing is left behind.
    let tampered = dir.path().join("tampered.zpa");
    write_zpa(&tampered, BUILD_ID, content, b"something else");
    let dest = dir.path().join("tampered").join("hello.debug");
    let err = debuginfo::extract_debug_file(&tampered, BUILD_ID, &dest)
        .expect_err("tampered pool entry");
    assert!(err.to_string().contains("digest"), "{err}");
    assert!(!dest.exists());
    assert_eq!(
        fs::read_dir(dest.parent().expect("parent"))
            .expect("dir")
            .count(),
        0,
        "no temporary file is left"
    );
}

#[test]
fn the_registry_file_lists_say_which_package_ships_a_build_id() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());

    let handle = "zoidberg";
    let conn = db::open_connection(handle).expect("open db");
    let pkg = types::Package {
        name: "hello".to_string(),
        repo: "core".to_string(),
        version: Some("1.0".to_string()),
        ..Default::default()
    };
    let id = db::update_package(
        &conn,
        &pkg,
        handle,
        Some(types::Scope::System),
        Some("debug"),
        None
    )
    .expect("insert package");
    let file = format!(
        "${{usrroot}}/usr/lib/debug{}",
        debuginfo::debug_file_suffix(BUILD_ID)
    );
    db::index_package_files(
        &conn,
        id,
        &[
            file.clone(),
            "${usrroot}/usr/lib/debug/.build-id/ab/ffff.debug".to_string()
        ]
    )
    .expect("index files");
    drop(conn);
    db::close_cached_connections();

    let wanted = debuginfo::debug_file_suffix(BUILD_ID);
    let found = db::find_build_id_files(handle, &wanted).expect("query");
    assert_eq!(found.len(), 1, "{found:?}");
    let found = found.into_iter().next().expect("one match");
    assert_eq!(found.path, file);
    assert_eq!(found.sub_package.as_deref(), Some("debug"));
    let owner = debuginfo::DebugOwner {
        registry: handle.to_string(),
        file: found
    };
    assert_eq!(owner.source(), "#zoidberg@core/hello:debug");

    // Only the whole path from the build-id directory on is a match.
    for other in ["/.build-id/ab/%.debug", "/ffff.debug"] {
        assert_eq!(
            db::find_build_id_files(handle, other).expect("query"),
            Vec::new()
        );
    }
}

/// A debugger asks for every library a program loads, most of which no
/// package has debug info for: a lookup must not read all file lists, also
/// in a database made before there was an index for it.
#[test]
fn build_ids_are_looked_up_by_index() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempdir().expect("tempdir");
    ctx.set_env_var("ZOI_DB_DIR", dir.path());
    let plan = |conn: &db::Connection| -> String {
        conn.prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            db::BUILD_ID_FILES_QUERY
        ))
        .expect("prepare")
        .query_map(["/.build-id/ab/ffff.debug"], |row| row.get::<_, String>(3))
        .expect("plan")
        .map(|step| step.expect("step"))
        .collect::<Vec<_>>()
        .join("\n")
    };

    let conn = db::open_connection("zoidberg").expect("open db");
    let steps = plan(&conn);
    assert!(steps.contains("idx_package_files_build_id"), "{steps}");

    conn.execute_batch(
        "DROP INDEX idx_package_files_build_id; PRAGMA user_version = 3;"
    )
    .expect("back to version 3");
    drop(conn);
    let conn = db::open_connection("zoidberg").expect("migrate");
    let steps = plan(&conn);
    assert!(steps.contains("idx_package_files_build_id"), "{steps}");
}

/// Sends `request` to `listener`'s server and returns the response.
fn request(listener: TcpListener, request: &str) -> String {
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        debuginfo::serve_on(&listener, Some(1)).expect("serve");
    });
    let mut stream = TcpStream::connect(address).expect("connect");
    stream.write_all(request.as_bytes()).expect("send");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("receive");
    server.join().expect("server thread");
    String::from_utf8_lossy(&response).into_owned()
}

#[test]
fn the_server_answers_the_debuginfod_api() {
    let _ctx = common::TestContextGuard::acquire();
    let cached = debuginfo::cache_dir()
        .expect("cache dir")
        .join(debuginfo::debug_file_rel(BUILD_ID));
    fs::create_dir_all(cached.parent().expect("parent")).expect("cache");
    fs::write(&cached, b"debug bytes").expect("cached file");

    // Fetched before: served from the cache, without any lookup.
    assert_eq!(
        debuginfo::answer(&format!("/buildid/{BUILD_ID}/debuginfo")),
        Answer::File(cached.clone())
    );
    assert!(matches!(
        debuginfo::answer("/buildid/not-hex/debuginfo"),
        Answer::BadRequest(_)
    ));
    assert!(matches!(
        debuginfo::answer(&format!("/buildid/{BUILD_ID}/source/usr/src/a.c")),
        Answer::NotFound(_)
    ));
    assert!(matches!(debuginfo::answer("/metrics"), Answer::NotFound(_)));

    let bind = || TcpListener::bind("127.0.0.1:0").expect("bind");
    let response = request(
        bind(),
        &format!(
            "GET /buildid/{}/debuginfo HTTP/1.1\r\nHost: x\r\n\r\n",
            BUILD_ID.to_uppercase()
        )
    );
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.contains("Content-Length: 11\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\ndebug bytes"), "{response}");

    let response = request(
        bind(),
        &format!("HEAD /buildid/{BUILD_ID}/debuginfo HTTP/1.1\r\n\r\n")
    );
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(
        response.ends_with("\r\n\r\n"),
        "no body for HEAD: {response}"
    );

    let response = request(
        bind(),
        &format!("GET /buildid/{BUILD_ID}/source/a.c HTTP/1.1\r\n\r\n")
    );
    assert!(response.starts_with("HTTP/1.1 404 "), "{response}");

    let response = request(bind(), "POST / HTTP/1.1\r\n\r\n");
    assert!(response.starts_with("HTTP/1.1 405 "), "{response}");
}
