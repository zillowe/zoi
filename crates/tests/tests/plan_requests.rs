//! What the steps between resolving packages and downloading them ask the
//! registry's server, counted by a server on this machine.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex, PoisonError};

use tempfile::{TempDir, tempdir};
use zoi_core::types::{InstallReason, Package};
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
    /// A registry with no package in its index. Its server has the paths that
    /// `has` accepts.
    fn new(has: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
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
        Self {
            _ctx: ctx,
            _tmp: tmp,
            requests
        }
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

/// Serves, on threads of its own, a short text at the paths that `has`
/// accepts and notes in `requests` what is asked for. Returns the address.
fn serve(
    has: impl Fn(&str) -> bool + Send + Sync + 'static,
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
                let status = if has(&path) {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: \
                     close\r\n\r\n"
                );
            });
        }
    });
    format!("http://{address}")
}

/// `name` 1.0-2, as resolved from the registry.
fn node(name: &str) -> InstallNode {
    InstallNode {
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

#[test]
fn looking_for_conflicts_asks_the_server_nothing() {
    let fixture = Fixture::new(|_| true);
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
