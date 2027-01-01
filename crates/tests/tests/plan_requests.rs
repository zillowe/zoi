//! What the steps between resolving packages and downloading them ask the
//! registry's server, counted by a server on this machine.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use tempfile::{TempDir, tempdir};
use zoi_core::progress::Code;
use zoi_core::types::{InstallReason, Package};
use zoi_install::plan::{
    DownloadSize, InstallAction, PrebuiltDetails, create_install_plan
};
use zoi_install::published::{CarefulLookup, unpublished_downloads};
use zoi_install::resolver::{DependencyGraph, InstallNode};

mod common;

/// The registry of these tests.
const REGISTRY: &str = "testreg";

/// A registry that publishes its archives on a server that counts.
struct Fixture {
    /// Keeps the environment of the test.
    _ctx: common::TestContextGuard,
    /// The home and the registry.
    _tmp: TempDir,
    /// The paths that were asked for.
    requests: Arc<Mutex<Vec<String>>>
}

impl Fixture {
    /// A registry with no package in its index. Its server has what `has`
    /// returns for a path.
    fn new(
        has: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static
    ) -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        ctx.set_env_var("HOME", tmp.path());
        ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
        common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());
        common::TestContextGuard::set_offline(false);
        common::TestContextGuard::set_pkg_dirs(Vec::new());

        let requests = Arc::default();
        let base = serve(has, Arc::clone(&requests));
        let archive =
            format!("{base}/{{name}}-{{full_version}}-{{platform}}.zpa");
        let registry = tmp.path().join("db").join(REGISTRY);
        fs::create_dir_all(&registry).expect("registry");
        fs::write(
            registry.join("repo.yaml"),
            format!(
                "name: {REGISTRY}\nhandle: {REGISTRY}\ndescription: \
                 test\npkg:\n  - type: main\n    url: \"{archive}\"\n    \
                 hash: \"{archive}.hash\"\n    size: \"{archive}.size\"\n    \
                 files: \"{archive}.files\"\n"
            )
        )
        .expect("repo.yaml");
        zoi_db::open_connection(REGISTRY).expect("index");
        zoi_install::util::set_download_retry_attempts(1);
        Self {
            _ctx: ctx,
            _tmp: tmp,
            requests
        }
    }

    /// Adds `names` to the synced index, with their archives, as a sync
    /// does.
    fn index<S: AsRef<str>>(&self, names: &[S]) {
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        conn.execute_batch("BEGIN").expect("begin");
        for name in names {
            let name = name.as_ref();
            let id = zoi_db::update_package(
                &conn,
                &node(name).pkg,
                REGISTRY,
                None,
                None,
                None
            )
            .expect("package");
            zoi_db::set_package_hash(&conn, id, &"ab".repeat(64))
                .expect("hash");
            zoi_db::set_package_sizes(&conn, id, 100, 300).expect("sizes");
            zoi_db::set_package_archive_name(&conn, id, &new_name(name))
                .expect("name");
        }
        conn.execute_batch("COMMIT").expect("commit");
        assert_eq!(self.asked(), Vec::<String>::new());
    }

    /// The paths that were asked for since the last call, sorted.
    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(
            &mut *self.requests.lock().unwrap_or_else(PoisonError::into_inner)
        );
        asked.sort();
        asked
    }
}

/// Serves, on threads of its own, what `has` returns for a path and notes in
/// `requests` what is asked for. Returns the address.
fn serve(
    has: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    requests: Arc<Mutex<Vec<String>>>
) -> String {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let address = listener.local_addr().expect("address");
    let has = Arc::new(has);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (has, requests) = (Arc::clone(&has), Arc::clone(&requests));
            std::thread::spawn(move || {
                let mut stream = stream;
                let reader = BufReader::new(stream.try_clone().expect("clone"));
                // Up to the empty line that ends the request.
                let lines: Vec<String> = reader
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                let path = lines
                    .first()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_string();
                let found = has(&path);
                let status = if found.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body = found.unwrap_or_default();
                requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                     close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    format!("http://{address}")
}

/// `name` 1.0-2, as resolved from the registry.
fn node(name: &str) -> InstallNode {
    InstallNode {
        recommended: Vec::new(),
        pkg: Package {
            name: name.to_string(),
            repo: "core".to_string(),
            version: Some("1.0".to_string()),
            revision: "2".to_string(),
            bins: Some(vec![name.to_string()]),
            ..Default::default()
        },
        version: "1.0".to_string(),
        revision: "2".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: InstallReason::Direct,
        source: format!("@core/{name}"),
        registry_handle: REGISTRY.to_string(),
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: Vec::new(),
        git_sha: None
    }
}

/// The nodes of `names`, by name.
fn nodes<S: AsRef<str>>(names: &[S]) -> HashMap<String, InstallNode> {
    names
        .iter()
        .map(|name| (name.as_ref().to_string(), node(name.as_ref())))
        .collect()
}

/// Whether `path` is the checksum of an archive.
fn is_hash(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e == "hash")
}

#[test]
fn looking_for_conflicts_asks_the_server_nothing() {
    let fixture = Fixture::new(|_| Some(Vec::new()));
    let names: Vec<String> = (0..50).map(|n| format!("tool-{n}")).collect();
    let graph = DependencyGraph {
        nodes: nodes(&names),
        ..Default::default()
    };
    for yes in [true, false] {
        zoi_install::preflight::check_graph(&graph, &[], yes)
            .expect("no conflict");
        zoi_install::preflight::check_graph_with_updates(&graph, &[], yes)
            .expect("no conflict");
        zoi_install::preflight::check_upgrade_conflicts(&[&graph], &[], yes)
            .expect("no conflict");
    }
    assert_eq!(fixture.asked(), Vec::<String>::new());
}

/// The file name of the archive of `name` 1.0-2.
fn new_name(name: &str) -> String {
    let platform = zoi_core::utils::get_platform().expect("platform");
    format!("{name}-1.0-2-{platform}.zpa")
}

/// A server that has the archives `files`, each holding its own name, and
/// what is published next to them.
fn archives(
    files: &[String]
) -> impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static {
    let files = files.to_vec();
    move |path| {
        let path = path.trim_start_matches('/');
        let file = files.iter().find(|file| path.starts_with(*file))?;
        match path.strip_prefix(file.as_str())? {
            "" => Some(file.clone().into_bytes()),
            ".hash" => {
                let digest = zoi_core::hash::bytes_digest(file.as_bytes());
                let hex = digest.trim_start_matches("sha512-");
                Some(format!("{hex}  {file}\n").into_bytes())
            }
            ".size" => Some(b"down: 100\ninstall: 300\n".to_vec()),
            _ => None
        }
    }
}

/// What is downloaded for `name` by `plan`.
fn details<'a>(
    plan: &'a HashMap<String, InstallAction>,
    name: &str
) -> &'a PrebuiltDetails {
    match plan.get(name) {
        Some(InstallAction::DownloadAndInstall(details)) => details,
        _ => panic!("{name} is not downloaded")
    }
}

/// The file `plan` downloads for `name`.
fn file(plan: &HashMap<String, InstallAction>, name: &str) -> String {
    zoi_install::plan::archive_file_name(details(plan, name))
        .expect("a file name")
        .to_string()
}

/// Downloads the archive of `name` as `plan` says and returns what it holds.
fn download(
    plan: &HashMap<String, InstallAction>,
    name: &str
) -> anyhow::Result<String> {
    let (path, _) = zoi_install::installer::download_and_cache_archive(
        &node(name),
        details(plan, name),
        None,
        false,
        false
    )?;
    Ok(fs::read_to_string(path)?)
}

#[test]
fn a_plan_asks_only_about_what_the_index_does_not_have() {
    let names: Vec<String> = (0..300).map(|n| format!("tool-{n}")).collect();
    let mut files: Vec<String> =
        names.iter().map(|name| new_name(name)).collect();
    files.push(new_name("fresh"));
    let fixture = Fixture::new(archives(&files));

    // As it was: one request for each.
    let all = nodes(&names);
    let plan = create_install_plan(&all, None, false).expect("plan");
    assert_eq!(unpublished_downloads(&all, &plan), Vec::<String>::new());
    let asked = fixture.asked();
    let hashes = asked.iter().filter(|path| is_hash(path)).count();
    println!("not indexed: {} requests, {hashes} for .hash", asked.len());
    assert_eq!(hashes, 300, "each is asked about once");
    drop(fixture);

    let fixture = Fixture::new(archives(&files));
    fixture.index(&names);
    let plan = create_install_plan(&all, None, false).expect("plan");
    assert_eq!(unpublished_downloads(&all, &plan), Vec::<String>::new());
    let asked = fixture.asked();
    println!("indexed: {} requests", asked.len());
    assert_eq!(asked, Vec::<String>::new());
    assert_eq!(details(&plan, "tool-7").download_size, 100);
    assert_eq!(file(&plan, "tool-7"), new_name("tool-7"));

    // One the index does not have, and one whose build is not there yet.
    let mut all = all;
    all.extend(nodes(&["fresh", "unbuilt"]));
    let plan = create_install_plan(&all, None, false).expect("plan");
    assert_eq!(
        unpublished_downloads(&all, &plan),
        ["unbuilt 1.0-2 (testreg)"]
    );
    let hash = |file: String| format!("/{file}.hash");
    let mut asked = fixture.asked();
    asked.retain(|path| is_hash(path));
    assert_eq!(asked, ["fresh", "unbuilt"].map(|name| hash(new_name(name))));

    // A check of the archives takes nobody's word.
    let one = nodes(&["tool-1"]);
    let lookup = CarefulLookup::start();
    let plan = create_install_plan(&one, None, false).expect("plan");
    assert_eq!(lookup.unanswered(&plan), None);
    assert_eq!(fixture.asked(), [hash(new_name("tool-1"))]);
}

#[test]
fn another_build_than_the_indexed_one_is_asked_about() {
    let fixture = Fixture::new(archives(&[new_name("tool")]));
    fixture.index(&["tool"]);
    let mut all = nodes(&["tool"]);
    for node in all.values_mut() {
        node.revision = "3".to_string();
        node.pkg.revision = "3".to_string();
    }
    let plan = create_install_plan(&all, None, false).expect("plan");
    assert_eq!(unpublished_downloads(&all, &plan), ["tool 1.0-3 (testreg)"]);
    assert_ne!(fixture.asked(), Vec::<String>::new());
}

#[test]
fn an_index_that_is_out_of_date_is_told_at_the_download() {
    let fixture = Fixture::new(archives(&[]));
    fixture.index(&["tool"]);
    let all = nodes(&["tool"]);
    let plan = create_install_plan(&all, None, false).expect("plan");
    assert_eq!(unpublished_downloads(&all, &plan), Vec::<String>::new());
    let error = download(&plan, "tool").expect_err("it is gone");
    assert_eq!(Code::of(&error), Some(Code::NotPublished));
    let error = format!("{error:#}");
    assert!(error.contains("Run 'zoi sync'"), "{error}");
    assert_eq!(unpublished_downloads(&all, &plan), ["tool 1.0-2 (testreg)"]);
}

/// The checksums are synced: no request for each package, whether its archive
/// is downloaded or here already. One that differs is asked about.
#[test]
fn a_synced_checksum_is_not_asked_for_again() {
    let fixture = Fixture::new(archives(&[new_name("tool")]));
    fixture.index(&["tool"]);
    let conn = zoi_db::open_connection(REGISTRY).expect("index");
    let set_hash = |hash: &str| {
        conn.execute("UPDATE packages SET archive_hash = ?1", [hash])
            .expect("hash");
    };
    let digest = zoi_core::hash::bytes_digest(new_name("tool").as_bytes());
    set_hash(digest.trim_start_matches("sha512-"));
    let plan =
        create_install_plan(&nodes(&["tool"]), None, false).expect("plan");
    fixture.asked();

    let archive = format!("/{}", new_name("tool"));
    assert_eq!(download(&plan, "tool").expect("new"), new_name("tool"));
    assert_eq!(fixture.asked(), std::slice::from_ref(&archive));
    assert_eq!(download(&plan, "tool").expect("cached"), new_name("tool"));
    assert_eq!(fixture.asked(), Vec::<String>::new());

    // A damaged one is still noticed, and replaced.
    let cached = zoi_core::cache::get_archive_cache_root()
        .expect("cache")
        .join(&details(&plan, "tool").info.folder)
        .join(new_name("tool"));
    fs::write(&cached, "damaged").expect("write");
    assert_eq!(download(&plan, "tool").expect("again"), new_name("tool"));
    assert_eq!(
        fixture.asked(),
        [archive.clone(), format!("{archive}.hash")]
    );

    // The registry has another build than the index knows.
    set_hash(&"ab".repeat(64));
    assert_eq!(download(&plan, "tool").expect("cached"), new_name("tool"));
    assert_eq!(fixture.asked(), [format!("{archive}.hash")]);
}

/// The total before the question is what is downloaded, not what the cache
/// or a package directory has.
#[test]
fn archives_that_are_here_are_not_part_of_the_download() {
    let fixture = Fixture::new(archives(&[]));
    let names = ["one", "two", "three"];
    fixture.index(&names);
    let all = nodes(&names);
    let mut plan = create_install_plan(&all, None, false).expect("plan");
    // The same archive for a second entry.
    if let Some(action) = plan.get("one").cloned() {
        plan.insert("one-again".to_string(), action);
    }
    let size = |fresh: bool| {
        let size = DownloadSize::of(plan.values(), fresh);
        (size.download, size.here)
    };
    assert_eq!(size(false), (300, 0));
    assert_eq!(DownloadSize::of(plan.values(), false).note(), "");

    let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
    fs::create_dir_all(&cache).expect("mkdir");
    fs::write(cache.join(new_name("one")), "one").expect("write");
    fs::write(cache.join(format!("{}.part", new_name("two"))), "t")
        .expect("write");
    assert_eq!(size(false), (200, 100), "a part is not the archive");
    assert_eq!(
        DownloadSize::of(plan.values(), false).note(),
        " (100 B already downloaded)"
    );
    // Forced, the cached archive is downloaded again...
    assert_eq!(size(true), (300, 0));

    // ...but never one from a package directory.
    let dir = tempdir().expect("tempdir");
    fs::write(dir.path().join(new_name("two")), "two").expect("write");
    common::TestContextGuard::set_pkg_dirs(vec![dir.path().to_path_buf()]);
    assert_eq!(size(false), (100, 200));
    assert_eq!(size(true), (200, 100));

    fs::write(cache.join(new_name("three")), "three").expect("write");
    assert_eq!(size(false), (0, 300));
}

/// An archive that was made with a delta is of use in the cache only: for
/// another folder it is downloaded, which the size says.
#[test]
fn the_size_counts_archives_made_with_deltas() {
    use zoi::cmd::download::download_size;

    let fixture = Fixture::new(archives(&[]));
    fixture.index(&["one", "two", "three"]);
    let plan =
        create_install_plan(&nodes(&["one", "two", "three"]), None, false)
            .expect("plan");
    let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
    fs::create_dir_all(&cache).expect("mkdir");
    for name in ["one", "two"] {
        fs::write(cache.join(new_name(name)), name).expect("write");
    }
    let made = cache.join(new_name("two"));
    let own = zoi_core::hash::file_digest(&made).expect("digest");
    fs::write(
        cache.join(format!("{}.rebuilt", new_name("two"))),
        format!("{own}\n{}\n", "ab".repeat(64))
    )
    .expect("note");

    let size = |output: &Path| {
        let size = download_size(&plan, output);
        (size.download, size.here)
    };
    assert_eq!(size(&cache), (100, 200));
    assert_eq!(size(Path::new("/elsewhere")), (200, 100));
}

/// Set for this program when it runs as the one that asks.
#[cfg(target_os = "linux")]
const ASKS: &str = "ZOI_TEST_ASKS_BEFORE_DOWNLOAD";

/// `zoi download --deps` asks with the size of it all, and only when there is
/// somebody to ask and something to download.
#[cfg(target_os = "linux")]
#[allow(clippy::used_underscore_binding)]
#[test]
fn a_download_of_everything_is_asked_about() {
    use std::process::{Command, Stdio};

    use zoi::cmd::download::may_download;

    let question = "Download them? [y/N]";
    if std::env::var_os(ASKS).is_none() {
        for (answer, goes_on) in [("y\n", true), ("n\n", false), ("\n", false)]
        {
            let pty = nix::pty::openpty(None, None).expect("a terminal");
            fs::File::from(pty.master.try_clone().expect("terminal"))
                .write_all(answer.as_bytes())
                .expect("the answer");
            let name = "a_download_of_everything_is_asked_about";
            let output =
                Command::new(std::env::current_exe().expect("the test binary"))
                    .args(["--exact", name, "--nocapture"])
                    .env(ASKS, "1")
                    .stdin(Stdio::from(pty.slave))
                    .output()
                    .expect("the program runs");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            assert!(text.contains("2 packages for /out"), "{text}");
            assert!(text.contains("Total download size: 200 B"), "{text}");
            assert_eq!(text.matches(question).count(), 1, "{text}");
            assert!(text.contains(&format!("goes on: {goes_on}")), "{text}");
        }
        return;
    }

    let mut fixture = Fixture::new(archives(&[]));
    let names = ["one", "two"];
    fixture.index(&names);
    let plan = create_install_plan(&nodes(&names), None, false).expect("plan");
    let out = Path::new("/out");
    // Nobody is there to ask, as in the test suite.
    assert!(may_download(&plan, out, false));

    fixture._ctx.remove_env_var("ZOI_TEST");
    assert!(may_download(&plan, out, true), "-y");
    println!("goes on: {}", may_download(&plan, out, false));
}
