//! Looking up a recipe's earlier versions in its registry's Git history, for
//! the `--pure` fallback to a package's last published build, and the
//! install command's check for versions whose archive is not published yet.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::install::published::{
    CarefulLookup, previous_versions, unpublished_downloads
};

mod common;

const PLATFORM: &str = "linux-amd64";

/// A recipe for `tool` at `version`, revision 1.
fn recipe(version: &str, description: &str) -> String {
    recipe_revision(version, "1", description)
}

/// A recipe for `tool` at `version` and `revision`.
fn recipe_revision(version: &str, revision: &str, description: &str) -> String {
    format!(
        r#"metadata({{
    name = "tool",
    repo = "core",
    version = "{version}",
    revision = "{revision}",
    description = "{description}",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
}})
"#
    )
}

/// Commits `content` as `core/tool/tool.pkg.lua` in `repo`.
fn commit(repo: &git2::Repository, root: &Path, content: &str, message: &str) {
    let path = root.join("core/tool/tool.pkg.lua");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, content).expect("write recipe");

    let mut index = repo.index().expect("index");
    index
        .add_path(Path::new("core/tool/tool.pkg.lua"))
        .expect("add");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_id).expect("tree");
    let signature =
        git2::Signature::now("test", "test@example.com").expect("signature");
    let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
    let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        message,
        &tree,
        &parents
    )
    .expect("commit");
}

#[test]
fn earlier_versions_come_from_git_history_newest_first() {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    let repo = git2::Repository::init(root).expect("git init");

    commit(&repo, root, &recipe("1.0.0", "first"), "Add tool 1.0.0");
    commit(
        &repo,
        root,
        &recipe("1.1.0", "first"),
        "Update tool to 1.1.0"
    );
    // A change that keeps the version is not another version.
    commit(&repo, root, &recipe("1.1.0", "second"), "Reword tool");
    commit(
        &repo,
        root,
        &recipe("2.0.0", "second"),
        "Update tool to 2.0.0"
    );

    let recipe_path = root.join("core/tool/tool.pkg.lua");
    let versions: Vec<String> =
        previous_versions(&recipe_path, PLATFORM, "2.0.0-1", 5)
            .into_iter()
            .filter_map(|pkg| pkg.version)
            .collect();
    assert_eq!(versions, vec!["1.1.0", "1.0.0"]);

    // The limit caps how far back it looks.
    let newest: Vec<String> =
        previous_versions(&recipe_path, PLATFORM, "2.0.0-1", 1)
            .into_iter()
            .filter_map(|pkg| pkg.version)
            .collect();
    assert_eq!(newest, vec!["1.1.0"]);
}

#[test]
fn a_new_revision_finds_the_previous_revisions_build() {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    let repo = git2::Repository::init(root).expect("git init");

    commit(&repo, root, &recipe_revision("1.0.0", "1", "a"), "Add tool");
    commit(
        &repo,
        root,
        &recipe_revision("1.0.0", "2", "a"),
        "Rebuild tool"
    );
    commit(
        &repo,
        root,
        &recipe_revision("1.0.0", "3", "a"),
        "Rebuild again"
    );

    let recipe_path = root.join("core/tool/tool.pkg.lua");
    let revisions: Vec<String> =
        previous_versions(&recipe_path, PLATFORM, "1.0.0-3", 5)
            .into_iter()
            .map(|pkg| pkg.revision)
            .collect();
    assert_eq!(revisions, vec!["2", "1"]);
}

#[test]
fn recipes_outside_git_have_no_earlier_versions() {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("tool.pkg.lua");
    fs::write(&path, recipe("2.0.0", "local")).expect("write recipe");

    assert!(previous_versions(&path, PLATFORM, "2.0.0-1", 5).is_empty());
}

/// Serves `.hash` files on a background thread: `200` for paths ending in
/// `published.zpa.hash`, `404` for everything else.
fn serve_hashes() -> String {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind an ephemeral port");
    let address = listener.local_addr().expect("read the bound address");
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
            let path = request_line.split_whitespace().nth(1).unwrap_or("");
            let response = if path.ends_with("published.zpa.hash") {
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: \
                 close\r\n\r\nabcd"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: \
                 close\r\n\r\n"
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{address}")
}

/// A node for `name` at `version` and the plan action that downloads its
/// archive, whose `.hash` is at `{base}/{archive}.hash`.
fn download_node(
    base: &str,
    name: &str,
    version: &str,
    archive: &str
) -> (
    zoi::pkg::install::resolver::InstallNode,
    zoi::pkg::install::plan::InstallAction
) {
    use zoi::pkg::install::plan::{InstallAction, PrebuiltDetails};
    use zoi::pkg::install::resolver::InstallNode;
    use zoi::pkg::types::{InstallReason, Package, PrebuiltInfo};

    let node = InstallNode {
        recommended: Vec::new(),
        pkg: Package {
            name: name.to_string(),
            repo: "main".to_string(),
            version: Some(version.to_string()),
            revision: "2".to_string(),
            ..Default::default()
        },
        version: version.to_string(),
        revision: "2".to_string(),
        sub_package: None,
        repo_type: "main".to_string(),
        description: String::new(),
        reason: InstallReason::Direct,
        source: format!("@main/{name}"),
        registry_handle: "testreg".to_string(),
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: Vec::new(),
        git_sha: None
    };
    let url = format!("{base}/{archive}");
    let action = InstallAction::DownloadAndInstall(Box::new(PrebuiltDetails {
        info: PrebuiltInfo {
            folder: std::path::PathBuf::new(),
            final_url: url.clone(),
            pgp_url: None,
            hash_url: Some(format!("{url}.hash")),
            size_url: None,
            files_url: None,
            mirror_urls: Vec::new()
        },
        download_size: 0,
        delta: None,
        installed_size: 0
    }));
    (node, action)
}

/// The install command refuses, before asking to proceed, a version whose
/// archive the registry answers 404 for (pnpm 12.26.0-2 was offered while CI
/// was still building it, and only its download failed).
#[test]
fn unpublished_archives_are_reported_before_installing() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let base = serve_hashes();

    let mut nodes = std::collections::HashMap::new();
    let mut plan = std::collections::HashMap::new();
    for (name, archive) in [
        ("tool", "tool-1.0-2-published.zpa"),
        ("fresh", "fresh-2.0-2-unbuilt.zpa")
    ] {
        let version = if name == "tool" { "1.0" } else { "2.0" };
        let (node, action) = download_node(&base, name, version, archive);
        nodes.insert(name.to_string(), node);
        plan.insert(name.to_string(), action);
    }

    assert_eq!(
        unpublished_downloads(&nodes, &plan),
        vec!["fresh 2.0-2 (testreg)".to_string()]
    );

    common::TestContextGuard::set_offline(true);
    assert!(
        unpublished_downloads(&nodes, &plan).is_empty(),
        "offline, nothing can be known to be missing"
    );
}

/// Serves every path on a background thread: `status` answers for the path
/// and how often it was asked before. Returns the address, and how often
/// anything was asked.
fn serve_statuses(
    status: impl Fn(&str, usize) -> &'static str + Send + 'static
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::Ordering;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind an ephemeral port");
    let address = listener.local_addr().expect("read the bound address");
    let requests = std::sync::Arc::default();
    let counter: std::sync::Arc<std::sync::atomic::AtomicUsize> =
        std::sync::Arc::clone(&requests);
    std::thread::spawn(move || {
        let mut asked = std::collections::HashMap::<String, usize>::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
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
            counter.fetch_add(1, Ordering::SeqCst);
            let before = asked.entry(path.clone()).or_default();
            let status = status(&path, *before);
            *before += 1;
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: \
                     close\r\n\r\n"
                )
                .as_bytes()
            );
        }
    });
    (format!("http://{address}"), requests)
}

/// The nodes and the plan that download `archives` from `base`, with
/// `mirror` as another source.
fn downloads(
    base: &str,
    archives: &[&str],
    mirror: Option<&str>
) -> (
    std::collections::HashMap<String, zoi::pkg::install::resolver::InstallNode>,
    std::collections::HashMap<String, zoi::pkg::install::plan::InstallAction>
) {
    use zoi::pkg::install::plan::InstallAction;

    archives
        .iter()
        .map(|&name| {
            let archive = format!("{name}-1.0-2.zpa");
            let (node, mut action) = download_node(base, name, "1.0", &archive);
            if let InstallAction::DownloadAndInstall(details) = &mut action {
                details.info.mirror_urls = mirror
                    .map(|m| format!("{m}/{archive}"))
                    .into_iter()
                    .collect();
            }
            ((name.to_string(), node), (name.to_string(), action))
        })
        .unzip()
}

/// `zoi download --check`: a busy server is asked again, and its answer
/// counts.
#[test]
fn a_careful_lookup_asks_a_busy_server_again() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let (base, _) = serve_statuses(|path, before| {
        if before == 0 {
            "503 Service Unavailable"
        } else if path.contains("unbuilt") {
            "404 Not Found"
        } else {
            "200 OK"
        }
    });
    let (nodes, plan) = downloads(&base, &["again", "again-unbuilt"], None);
    let lookup = CarefulLookup::start();
    assert_eq!(lookup.unanswered(&plan), None);
    assert_eq!(
        unpublished_downloads(&nodes, &plan),
        ["again-unbuilt 1.0-2 (testreg)"]
    );
}

/// Without a clear answer it is unknown whether an archive is there, unless
/// a mirror has it. An install goes on as if it were.
#[test]
fn a_careful_lookup_tells_when_no_server_answers() {
    use std::sync::atomic::Ordering;

    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let (base, requests) = serve_statuses(|_, _| "503 Service Unavailable");
    let names: Vec<String> = (0..200).map(|i| format!("never-{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (nodes, plan) = downloads(&base, &names, None);
    {
        let lookup = CarefulLookup::start();
        let why = lookup.unanswered(&plan).expect("unknown");
        assert!(why.contains("503"), "{why}");
        // Unknown is not missing.
        assert_eq!(unpublished_downloads(&nodes, &plan), Vec::<String>::new());
        // Not all of them, each at both URLs and a few times.
        let asked = requests.load(Ordering::SeqCst);
        assert!(asked > 1, "{asked}");
        assert!(asked < 1600, "{asked}");
    }

    let (mirror, _) = serve_statuses(|_, _| "200 OK");
    let (_, plan) = downloads(&base, &["mirrored"], Some(&mirror));
    assert_eq!(CarefulLookup::start().unanswered(&plan), None);
    // A mirror without it may only be behind.
    let (behind, _) = serve_statuses(|_, _| "404 Not Found");
    let (nodes, plan) = downloads(&base, &["behind"], Some(&behind));
    assert!(CarefulLookup::start().unanswered(&plan).is_some());

    // No careful lookup goes on any more: asked once, and it counts as there.
    let before = requests.load(Ordering::SeqCst);
    assert_eq!(unpublished_downloads(&nodes, &plan), Vec::<String>::new());
    assert_eq!(requests.load(Ordering::SeqCst), before + 1);
}
