//! The published registry index (`index/<platform>.jsonl`): `zoi registry
//! generate-metadata --index` writes it, and `zoi sync` uses it instead of
//! evaluating recipes and fetching every archive's `.files`, `.size` and
//! `.hash`, falling back to both where the index does not cover a recipe.
//!
//! Archives are "published" by a small HTTP server in the test that counts
//! the requests it answers.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tempfile::{TempDir, tempdir};
use zoi::pkg::{config, db, types};
use zoi_sync::index;

mod common;

/// Serves the files of a directory over HTTP on 127.0.0.1, counting the
/// requests by path.
struct Server {
    /// The URL the directory is served at (no trailing slash).
    base: String,
    /// Requests answered, by path.
    hits: Arc<Mutex<HashMap<String, usize>>>
}

impl Server {
    /// Serves `dir` until the test process ends.
    fn start(dir: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base =
            format!("http://{}", listener.local_addr().expect("local address"));
        let hits = Arc::new(Mutex::new(HashMap::new()));
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader =
                    BufReader::new(stream.try_clone().expect("clone"));
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                *counter
                    .lock()
                    .expect("hits")
                    .entry(path.clone())
                    .or_default() += 1;
                let file = dir.join(path.trim_start_matches('/'));
                let response = match fs::read(&file) {
                    Ok(body) => {
                        let mut r = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: \
                             {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        r.extend(body);
                        r
                    }
                    Err(_) => b"HTTP/1.1 404 Not Found\r\nContent-Length: \
                                0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                };
                let _ = stream.write_all(&response);
            }
        });
        Self { base, hits }
    }

    /// Requests answered since the last call, and forgets them.
    fn take_hits(&self) -> usize {
        let mut hits = self.hits.lock().expect("hits");
        let total = hits.values().sum();
        hits.clear();
        total
    }
}

/// An isolated environment (home, sysroot, database directory) with a
/// registry at `<tmp>/reg` whose archives are served from `<tmp>/pub`.
struct Env {
    /// Holds the temporary directory for the test's lifetime.
    tmp: TempDir,
    /// The archive server.
    server: Server,
    /// The platform syncs index for.
    platform: String,
    /// Restores the environment on drop.
    _ctx: common::TestContextGuard
}

impl Env {
    /// Sets everything up, with packages `one` (1.0), `two` (2.0) and the
    /// split `lib` (3.0: `bin` and `dev`) published, and `late` (1.0) not
    /// published yet.
    fn new() -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        ctx.set_env_var("HOME", &home);
        ctx.set_env_var("XDG_CONFIG_HOME", home.join(".config"));
        ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));
        ctx.set_env_var("XDG_CACHE_HOME", home.join(".cache"));
        ctx.set_env_var("XDG_STATE_HOME", home.join(".local/state"));
        ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
        let work = tmp.path().join("work");
        fs::create_dir_all(&work).expect("work dir");
        ctx.set_current_dir(&work);
        common::TestContextGuard::set_sysroot(tmp.path().join("root"));
        common::TestContextGuard::set_offline(false);

        let published = tmp.path().join("pub");
        fs::create_dir_all(&published).expect("pub dir");
        let server = Server::start(published.clone());
        let platform = zoi_core::utils::get_platform().expect("platform");

        let reg = tmp.path().join("reg");
        let template = format!(
            "{}/{{name}}-{{full_version}}-{{platform}}.zpa",
            server.base
        );
        fs::create_dir_all(&reg).expect("registry");
        fs::write(
            reg.join("repo.yaml"),
            [
                "version: \"2\"".to_string(),
                "name: idx".into(),
                "description: Test".into(),
                "repos:".into(),
                "  - name: main".into(),
                "    type: official".into(),
                "    active: true".into(),
                "pkg:".into(),
                "  - type: main".into(),
                format!("    url: {template}"),
                format!("    hash: {template}.hash"),
                format!("    size: {template}.size"),
                format!("    files: {template}.files"),
                String::new()
            ]
            .join("\n")
        )
        .expect("repo.yaml");
        let env = Self {
            tmp,
            server,
            platform,
            _ctx: ctx
        };
        env.recipe("one", "1.0", "");
        env.recipe("two", "2.0", "");
        env.recipe(
            "lib",
            "3.0",
            "sub_packages = { 'bin', 'dev' }, main_subs = { 'bin' },"
        );
        env.recipe("late", "1.0", "");
        env.publish("one-1.0-1", "one", &["usr/bin/one"]);
        env.publish("two-1.0-1", "nope", &[]);
        env.publish("two-2.0-1", "two", &["usr/bin/two", "usr/share/two"]);
        env.publish("lib-3.0-1", "lib.bin", &["usr/bin/libtool-x"]);
        env.publish("lib-3.0-1", "lib.dev", &["usr/include/lib.h"]);

        config::write_user_config(&types::Config {
            default_registry: Some(types::Registry {
                handle: "idx".into(),
                url: env.registry().to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect("user config");
        env
    }

    /// The registry's root.
    fn registry(&self) -> PathBuf {
        self.tmp.path().join("reg")
    }

    /// The directory archives are served from.
    fn published(&self) -> PathBuf {
        self.tmp.path().join("pub")
    }

    /// Writes recipe `main/<name>` at `version`, with `extra` fields.
    fn recipe(&self, name: &str, version: &str, extra: &str) {
        let dir = self.registry().join("main").join(name);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                "metadata({{ name = '{name}', repo = 'main', version = \
                 '{version}', description = 'Test {name}', maintainer = {{ \
                 name = 'T', email = 't@example.com' }}, types = {{ \
                 'pre-compiled' }}, bins = {{ '{name}' }}, {extra} }})\n"
            )
        )
        .expect("recipe");
    }

    /// Publishes the `.hash`, `.size` and `.files` of the archive
    /// `<stem>-<platform>.zpa`, or `<stem>-<platform>.<sub>.zpa` when `kind`
    /// is `<name>.<sub>`.
    fn publish(&self, stem: &str, kind: &str, files: &[&str]) {
        let sub = kind.split_once('.').map(|(_, s)| format!(".{s}"));
        let name =
            format!("{stem}-{}{}.zpa", self.platform, sub.unwrap_or_default());
        let base = self.published().join(&name);
        fs::write(
            base.with_extension("zpa.hash"),
            format!("{}  {name}\n", hash_of(&name))
        )
        .expect("hash");
        fs::write(base.with_extension("zpa.size"), "down: 100\ninstall: 300\n")
            .expect("size");
        fs::write(base.with_extension("zpa.files"), files.join("\n"))
            .expect("files");
    }

    /// Generates the index for this platform, file lists in the tree.
    fn generate(
        &self,
        opts: index::IndexOptions
    ) -> Vec<index::PlatformReport> {
        index::generate(
            &self.registry(),
            &index::IndexOptions {
                platforms: vec![self.platform.clone()],
                ..opts
            }
        )
        .expect("generate the index")
    }
}

/// A made-up SHA-512 for `name`.
fn hash_of(name: &str) -> String {
    zoi_core::hash::bytes_digest(name.as_bytes())
        .trim_start_matches("sha512-")
        .to_string()
}

/// Runs a global `zoi sync` without package manager detection.
fn sync() {
    zoi_sync::run(false, false, true, false, None).expect("sync");
}

/// The archive hash and sizes the synced index has for `name` (`sub`).
fn archive_row(name: &str, sub: Option<&str>) -> (Option<String>, String) {
    let hash = db::get_package_hash_from_db("idx", name, sub, "main")
        .expect("hash query");
    let sizes =
        db::get_package_sizes_from_db("idx", name, sub).expect("size query");
    (hash, format!("{sizes:?}"))
}

/// The synced file list of `name` (`sub`).
fn files(name: &str, sub: Option<&str>) -> Option<Vec<String>> {
    db::get_package_files_from_db("idx", name, sub, "main").expect("files")
}

#[test]
fn a_sync_with_the_index_makes_no_archive_requests_and_indexes_the_same() {
    let env = Env::new();

    // Without an index: three requests per archive (one, two, lib:bin,
    // lib:dev, late), two more for each that is missing under its full
    // version (late's legacy name).
    sync();
    let without = env.server.take_hits();
    assert!(
        without >= 15,
        "expected per-archive requests, got {without}"
    );
    let expected: Vec<_> = [
        ("one", None),
        ("two", None),
        ("lib", None),
        ("lib", Some("bin")),
        ("lib", Some("dev"))
    ]
    .iter()
    .map(|(n, s)| (archive_row(n, *s), files(n, *s)))
    .collect();
    assert_eq!(
        archive_row("two", None).0,
        Some(hash_of(&format!("two-2.0-1-{}.zpa", env.platform)))
    );

    let reports = env.generate(index::IndexOptions::default());
    assert_eq!(reports.first().map(|r| r.packages), Some(4));
    assert!(env.server.take_hits() > 0, "generating looks archives up");
    let index_file = env.registry().join(index::index_rel_path(&env.platform));
    assert!(index_file.exists());

    // From scratch, with the index: no request at all.
    fs::remove_file(env.tmp.path().join("db/idx.db")).expect("remove db");
    db::close_cached_connections();
    sync();
    assert_eq!(env.server.take_hits(), 0, "the index answers everything");
    for ((name, sub), (row, _)) in [
        ("one", None),
        ("two", None),
        ("lib", None),
        ("lib", Some("bin")),
        ("lib", Some("dev"))
    ]
    .iter()
    .zip(&expected)
    {
        assert_eq!(&archive_row(name, *sub), row, "{name} {sub:?}");
    }
    // The file lists come when a command needs them.
    assert_eq!(files("one", None), None);
    assert!(index::ensure_file_lists("idx").expect("load the file lists"));
    for ((name, sub), (_, list)) in [
        ("one", None),
        ("two", None),
        ("lib", None),
        ("lib", Some("bin")),
        ("lib", Some("dev"))
    ]
    .iter()
    .zip(&expected)
    {
        let mut got = files(name, *sub);
        let mut want = list.clone();
        if let Some(l) = got.as_mut() {
            l.sort();
        }
        if let Some(l) = want.as_mut() {
            l.sort();
        }
        assert_eq!(got, want, "files of {name} {sub:?}");
    }
    assert!(
        !index::ensure_file_lists("idx").expect("second call"),
        "loaded once"
    );
}

#[test]
fn the_index_package_is_used_without_evaluating_the_recipe() {
    let env = Env::new();
    env.generate(index::IndexOptions::default());
    env.server.take_hits();

    // A value only the index has proves the recipe was not evaluated.
    let path = env.registry().join(index::index_rel_path(&env.platform));
    let text = fs::read_to_string(&path).expect("index");
    fs::write(&path, text.replace("Test one", "From the index"))
        .expect("edit index");

    sync();
    let one = db::get_indexed_package("idx", "main", "one")
        .expect("query")
        .expect("one is indexed");
    assert_eq!(one.description, "From the index");
    assert_eq!(env.server.take_hits(), 0);
}

#[test]
fn recipes_the_index_does_not_cover_are_evaluated_and_looked_up() {
    let env = Env::new();
    env.generate(index::IndexOptions::default());
    env.server.take_hits();

    // `two` changed since the index was made: its entry is not used.
    env.recipe("two", "1.0", "");
    sync();
    let hits = env.server.take_hits();
    // Its `.files`, `.size`, `.hash` and `.deps`; the `.deps` is not
    // published, so it is also tried under the legacy plain version.
    assert_eq!(hits, 5, "only two's archive is looked up");
    assert_eq!(
        archive_row("two", None).0,
        Some(hash_of(&format!("two-1.0-1-{}.zpa", env.platform)))
    );

    // An index this Zoi cannot read is not used at all.
    let path = env.registry().join(index::index_rel_path(&env.platform));
    let text = fs::read_to_string(&path).expect("index");
    fs::write(&path, text.replacen("\"format\":1", "\"format\":99", 1))
        .expect("edit index");
    env.recipe("one", "1.0", "tags = { 'x' },");
    fs::remove_file(env.tmp.path().join("db/idx.db")).expect("remove db");
    db::close_cached_connections();
    sync();
    assert!(env.server.take_hits() >= 15, "everything is looked up");
}

#[test]
fn generating_again_only_looks_up_what_changed_or_is_unpublished() {
    let env = Env::new();
    let first = env.generate(index::IndexOptions::default());
    assert_eq!(first.first().map(|r| r.reused), Some(0));
    env.server.take_hits();

    let again = env.generate(index::IndexOptions::default());
    let report = again.first().expect("report");
    // `late` is not published yet, so it is looked up again (under its full
    // version and the legacy plain one).
    assert_eq!((report.reused, report.looked_up), (3, 1));
    let hits = env.server.take_hits();
    assert_eq!(hits, 8, "only late is looked up");

    env.publish("late-1.0-1", "late", &["usr/bin/late"]);
    let refreshed = env.generate(index::IndexOptions {
        refresh: vec!["main/one/one.pkg.lua".into()],
        ..Default::default()
    });
    let report = refreshed.first().expect("report");
    assert_eq!((report.reused, report.looked_up), (2, 2));

    let text = fs::read_to_string(
        env.registry().join(index::index_rel_path(&env.platform))
    )
    .expect("index");
    let parsed = index::parse_index(&text, &env.platform).expect("parse");
    let late = parsed.entries.get("main/late/late.pkg.lua").expect("late");
    assert!(matches!(late.archives.get(""), Some(Some(_))));
}

#[test]
fn file_lists_published_at_a_url_are_fetched_once_and_verified() {
    let env = Env::new();
    let out = env.published();
    env.generate(index::IndexOptions {
        filelists_url: Some(format!("{}/{{file}}", env.server.base)),
        filelists_out: Some(out.clone()),
        ..Default::default()
    });
    assert!(
        !env.registry()
            .join("index")
            .join(format!("{}.files.json.zst", env.platform))
            .exists(),
        "lists published elsewhere stay out of the tree"
    );
    sync();
    env.server.take_hits();

    assert!(index::ensure_file_lists("idx").expect("fetch the lists"));
    assert_eq!(env.server.take_hits(), 1, "one request for all lists");
    assert_eq!(files("two", None).map(|l| l.len()), Some(2));

    // Tampered lists are refused.
    let lists: Vec<PathBuf> = fs::read_dir(&out)
        .expect("pub")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".files.json.zst"))
        .collect();
    let list = lists.first().expect("lists written");
    let mut bytes = fs::read(list).expect("read");
    if let Some(last) = bytes.last_mut() {
        *last ^= 0xff;
    }
    fs::write(list, bytes).expect("tamper");
    let conn = db::open_connection("idx").expect("db");
    db::set_meta(&conn, index::FILELISTS_LOADED_META_KEY, "").expect("forget");
    drop(conn);
    assert!(index::ensure_file_lists("idx").is_err());
}
