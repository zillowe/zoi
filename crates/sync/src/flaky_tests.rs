//! Looking archives up on a server that fails now and then: what ends up in
//! a registry's index, and how long a sync puts up with it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::index::{
    ArchiveInfo, IndexOptions, PlatformReport, generate, generate_with,
    index_rel_path, parse_index
};
use crate::{IndexSource, refresh_registry_db};

/// What the server does instead of answering properly.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// Answers with this status and `Retry-After`.
    Status(u16, u64),
    /// Closes the connection without an answer.
    Hangup,
    /// Answers with this text.
    Garbage(&'static str)
}

/// "Come back in an hour", which nobody waits for: a lookup that fails at
/// once, however often it would be made again.
const DOWN: Fault = Fault::Status(503, 3600);

/// What the server has, does wrong and was asked.
#[derive(Debug, Default)]
struct State {
    /// Contents by file name.
    files: BTreeMap<String, Vec<u8>>,
    /// Faults for the paths that end in a text, and how many more times.
    faults: Vec<(String, Fault, usize)>,
    /// The file names asked for.
    asked: Vec<String>
}

/// A registry with its archives' small files on a local server.
struct Registry {
    /// Holds the registry's tree.
    tmp: TempDir,
    /// The server's state.
    state: Arc<Mutex<State>>,
    /// Where the server listens.
    base: String,
    /// The platform archives are for.
    platform: String
}

impl Registry {
    /// A registry whose `repo.yaml` names the archives' files with these
    /// suffixes.
    fn new(kinds: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base =
            format!("http://{}", listener.local_addr().expect("address"));
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader =
                    BufReader::new(stream.try_clone().expect("clone"));
                let mut request = String::new();
                let _ = reader.read_line(&mut request);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let name = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                if let Some(answer) = answer(&shared, &name) {
                    let _ = stream.write_all(&answer);
                }
            }
        });
        let tmp = tempfile::tempdir().expect("a directory");
        let archive =
            format!("{base}/{{name}}-{{full_version}}-{{platform}}.zpa");
        let mut repo = format!(
            "name: r\ndescription: Test\nrepos:\n  - name: main\n    type: \
             official\n    active: true\npkg:\n  - type: main\n    url: \
             {archive}\n"
        );
        for kind in kinds {
            for part in ["    ", kind, ": ", &archive, ".", kind, "\n"] {
                repo.push_str(part);
            }
        }
        fs::create_dir_all(tmp.path().join("reg")).expect("registry");
        fs::write(tmp.path().join("reg/repo.yaml"), repo).expect("repo.yaml");
        Self {
            tmp,
            state,
            base,
            platform: zoi_core::utils::get_platform().expect("platform")
        }
    }

    /// The registry's tree.
    fn root(&self) -> PathBuf {
        self.tmp.path().join("reg")
    }

    /// Adds recipe `name` with the sub-packages `subs`, and publishes
    /// everything about its archives.
    fn package(&self, name: &str, subs: &[&str]) {
        let dir = self.root().join("main").join(name);
        fs::create_dir_all(&dir).expect("package directory");
        let quoted: Vec<String> =
            subs.iter().map(|s| format!("'{s}'")).collect();
        let split = if subs.is_empty() {
            String::new()
        } else {
            format!(", sub_packages = {{ {} }}", quoted.join(", "))
        };
        fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                "metadata({{ name = '{name}', repo = 'main', version = '1.0', \
                 description = 'T', maintainer = {{ name = 't', email = 't' \
                 }}{split} }})\n"
            )
        )
        .expect("recipe");
        let archives = if subs.is_empty() {
            vec![String::new()]
        } else {
            subs.iter().map(|s| format!(".{s}")).collect()
        };
        let mut state = self.state.lock().expect("state");
        for sub in archives {
            let file = format!("{name}-1.0-1-{}{sub}.zpa", self.platform);
            for (kind, text) in [
                ("hash", format!("{}  {file}\n", "ab".repeat(64))),
                ("size", "down: 10\ninstall: 20\n".to_string()),
                ("files", format!("usr/bin/{name}\n")),
                ("deps", "{\"provides\":[\"so:libx.so.1\"]}".to_string())
            ] {
                state.files.insert(format!("{file}.{kind}"), text.into());
            }
        }
    }

    /// Makes the next `times` answers to paths ending in `suffix` a `fault`.
    fn fail(&self, suffix: &str, fault: Fault, times: usize) {
        let mut state = self.state.lock().expect("state");
        state.faults.push((suffix.to_string(), fault, times));
    }

    /// Ends all faults, and returns what was asked since the last call.
    fn heal(&self) -> Vec<String> {
        let mut state = self.state.lock().expect("state");
        state.faults.clear();
        std::mem::take(&mut state.asked)
    }

    /// Makes the index with `opts`, for the registry's platform.
    fn try_generate(
        &self,
        opts: IndexOptions
    ) -> anyhow::Result<PlatformReport> {
        let opts = IndexOptions {
            platforms: vec![self.platform.clone()],
            ..opts
        };
        let mut reports = generate(&self.root(), &opts)?;
        Ok(reports.pop().expect("a report"))
    }

    /// Makes the index: how many recipes were carried over.
    fn generate(&self) -> usize {
        self.try_generate(IndexOptions::default())
            .expect("the index is made")
            .reused
    }

    /// The index's text.
    fn index(&self) -> String {
        fs::read_to_string(self.root().join(index_rel_path(&self.platform)))
            .expect("the index")
    }

    /// The archives of package `name` in the index: absent, `null`, or what
    /// it says.
    fn archives(&self, name: &str) -> BTreeMap<String, Option<ArchiveInfo>> {
        parse_index(&self.index(), &self.platform)
            .expect("a valid index")
            .entries
            .get(&format!("main/{name}/{name}.pkg.lua"))
            .expect("the package's entry")
            .archives
            .clone()
    }

    /// Asserts that the index has everything about an archive.
    fn assert_whole(&self, name: &str, sub: &str) {
        let info = self
            .archives(name)
            .remove(sub)
            .flatten()
            .expect("published");
        assert!(info.hash.is_some(), "hash of {name}:{sub}");
        assert_eq!(info.size, Some((10, 20)), "size of {name}:{sub}");
        assert!(info.deps.is_some(), "deps of {name}:{sub}");
    }

    /// Syncs the registry's tree into a new database: until when that is
    /// good (0: to be done again), and how long it took.
    fn sync(&self) -> (i64, Duration) {
        let database = tempfile::tempdir().expect("a directory");
        let started = Instant::now();
        let valid_until = refresh_registry_db(
            "r",
            &self.root(),
            database.path(),
            &IndexSource::Scratch,
            None,
            false,
            None
        )
        .expect("the sync goes on without what it could not look up");
        (valid_until, started.elapsed())
    }
}

/// The server's answer to a request for `name`; `None` to hang up.
fn answer(state: &Mutex<State>, name: &str) -> Option<Vec<u8>> {
    let mut state = state.lock().expect("state");
    state.asked.push(name.to_string());
    let fault = state
        .faults
        .iter_mut()
        .find(|(suffix, _, times)| *times > 0 && name.ends_with(suffix))
        .map(|(_, fault, times)| {
            *times -= 1;
            *fault
        });
    let (status, extra, body) = match fault {
        Some(Fault::Hangup) => return None,
        Some(Fault::Status(status, seconds)) => {
            (status, format!("Retry-After: {seconds}\r\n"), Vec::new())
        }
        Some(Fault::Garbage(text)) => (200, String::new(), text.into()),
        None => match state.files.get(name) {
            Some(body) => (200, String::new(), body.clone()),
            None => (404, String::new(), Vec::new())
        }
    };
    let mut answer = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}Connection: \
         close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend(body);
    Some(answer)
}

/// Everything a registry can publish about an archive.
const ALL: [&str; 4] = ["hash", "size", "files", "deps"];

#[test]
fn an_archive_is_left_out_when_one_of_its_lookups_fails() {
    let unreadable = Fault::Garbage("<html>try again</html>");
    let faults = ALL
        .iter()
        .map(|kind| (*kind, DOWN))
        .chain([("deps", unreadable)]);
    for (kind, fault) in faults {
        let registry = Registry::new(&ALL);
        registry.package("one", &[]);
        registry.package("lib", &["bin", "dev"]);
        registry.fail(&format!(".dev.zpa.{kind}"), fault, usize::MAX);
        registry.generate();
        assert!(
            !registry.archives("lib").contains_key("dev"),
            "{kind}: {fault:?}"
        );
        registry.assert_whole("lib", "bin");
        registry.assert_whole("one", "");

        // The next run asks again, and only for that package.
        registry.heal();
        assert_eq!(registry.generate(), 1);
        registry.assert_whole("lib", "dev");
        assert!(registry.heal().iter().all(|name| name.starts_with("lib-")));
        assert_eq!(registry.generate(), 2);
    }
}

#[test]
fn entries_without_a_hash_size_or_file_list_are_looked_up_again() {
    // The upload was not finished: the server said there is none.
    for kind in ["hash", "size", "files"] {
        let registry = Registry::new(&ALL);
        registry.package("one", &[]);
        registry.package("lib", &["bin", "dev"]);
        let name = format!("lib-1.0-1-{}.dev.zpa.{kind}", registry.platform);
        let take = || registry.state.lock().expect("state").files.remove(&name);
        let missing = take().expect("published");
        registry.generate();
        registry.heal();
        registry
            .state
            .lock()
            .expect("state")
            .files
            .insert(name.clone(), missing);
        assert_eq!(registry.generate(), 1, "without {kind}");
        registry.assert_whole("lib", "dev");
        assert!(registry.heal().contains(&name));
        assert_eq!(registry.generate(), 2, "with {kind}");
        assert_eq!(registry.heal(), Vec::<String>::new());
    }

    // What the registry does not publish is not missing.
    let registry = Registry::new(&["hash"]);
    registry.package("one", &[]);
    registry.generate();
    registry.heal();
    assert_eq!(registry.generate(), 1);
    assert_eq!(registry.heal(), Vec::<String>::new());
}

#[test]
fn a_lookup_that_fails_for_a_moment_is_made_again() {
    let registry = Registry::new(&ALL);
    registry.package("one", &[]);
    registry.package("two", &[]);
    let file = format!("one-1.0-1-{}.zpa", registry.platform);
    registry.fail(&format!("{file}.hash"), Fault::Status(502, 0), 1);
    registry.fail(&format!("{file}.hash"), Fault::Status(429, 1), 1);
    registry.fail(&format!("{file}.hash"), Fault::Hangup, 1);
    let started = Instant::now();
    registry.generate();
    registry.assert_whole("one", "");
    registry.assert_whole("two", "");
    assert!(started.elapsed() >= Duration::from_secs(1), "Retry-After");
    let asked = registry.heal();
    let times = |name: &str| asked.iter().filter(|n| *n == name).count();
    assert_eq!(times(&format!("{file}.hash")), 4);
    assert_eq!(times(&format!("{file}.size")), 1);

    // A sync does the same.
    fs::remove_dir_all(registry.root().join("index")).expect("no index");
    registry.fail(&format!("{file}.size"), Fault::Status(500, 0), 2);
    let (valid_until, _) = registry.sync();
    assert!(valid_until > 0, "everything was looked up");
}

#[test]
fn a_sync_neither_repeats_a_404_nor_waits_for_a_dead_server() {
    let registry = Registry::new(&ALL);
    for n in 0..40 {
        registry.package(&format!("p{n}"), &[]);
    }
    registry.state.lock().expect("state").files.clear();
    let (valid_until, _) = registry.sync();
    assert!(valid_until > 0, "not published is an answer");
    // Four files, each also under the name without the revision.
    assert_eq!(registry.heal().len(), 40 * 8);

    registry.fail("", Fault::Hangup, usize::MAX);
    let (valid_until, took) = registry.sync();
    assert_eq!(valid_until, 0, "to be looked up by the next sync");
    let asked = registry.heal().len();
    assert!(asked < 160, "{asked} requests to a dead server");
    assert!(took < Duration::from_secs(20), "{took:?}");

    // Busy for long: every request fails at once, none is repeated.
    registry.fail("", DOWN, usize::MAX);
    let (valid_until, took) = registry.sync();
    assert_eq!(valid_until, 0);
    assert_eq!(registry.heal().len(), 40 * 4);
    assert!(took < Duration::from_secs(20), "{took:?}");
}

#[test]
fn an_index_is_not_made_without_its_previous_file_lists() {
    let registry = Registry::new(&ALL);
    registry.package("one", &[]);
    let out = registry.tmp.path().join("lists");
    let options = || IndexOptions {
        filelists_url: Some(format!("{}/{{file}}", registry.base)),
        filelists_out: Some(out.clone()),
        ..IndexOptions::default()
    };
    let publish = || {
        for entry in fs::read_dir(&out).expect("lists").flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(entry.path()).expect("list");
            registry
                .state
                .lock()
                .expect("state")
                .files
                .insert(name, bytes);
        }
    };
    registry.try_generate(options()).expect("the first index");
    publish();
    let before = registry.index();
    registry.heal();

    // Failing for a moment: loaded in the end, so nothing is looked up.
    registry.fail(".json.zst", Fault::Status(503, 0), 1);
    registry.fail(".json.zst", Fault::Hangup, 1);
    let report = registry.try_generate(options()).expect("made again");
    assert_eq!(report.reused, 1);
    assert_eq!(registry.heal().len(), 3, "the lists, three times");

    // Failing for good: an error, and the index stays as it was.
    registry.fail(".json.zst", DOWN, usize::MAX);
    let error = registry.try_generate(options()).expect_err("no lists");
    assert!(format!("{error:#}").contains("--refresh-all"), "{error:#}");
    assert_eq!(registry.heal().len(), 1, "nothing is looked up");
    assert_eq!(registry.index(), before);

    // The way out when they are gone: everything is looked up again.
    registry.fail(".json.zst", DOWN, usize::MAX);
    let report = registry
        .try_generate(IndexOptions {
            refresh_all: true,
            ..options()
        })
        .expect("made from scratch");
    assert_eq!((report.reused, report.looked_up), (0, 1));
    registry.assert_whole("one", "");
}

#[test]
fn an_index_made_offline_leaves_out_what_it_cannot_look_up() {
    let registry = Registry::new(&ALL);
    registry.package("old", &[]);
    registry.package("late", &[]);
    let late = format!("late-1.0-1-{}.zpa", registry.platform);
    registry
        .state
        .lock()
        .expect("state")
        .files
        .retain(|name, _| !name.starts_with(&late));
    // The file lists are where nothing answers offline.
    let options = IndexOptions {
        platforms: vec![registry.platform.clone()],
        filelists_url: Some(format!("{}/{{file}}", registry.base)),
        filelists_out: Some(registry.tmp.path().join("lists")),
        ..IndexOptions::default()
    };
    generate(&registry.root(), &options).expect("made online");
    let before = registry.index();
    registry.heal();
    let offline = |options: &IndexOptions| {
        generate_with(&registry.root(), options, None)
            .expect("made offline")
            .pop()
            .expect("a report")
    };

    // Nothing changed: what was looked up online stays, with its lists.
    assert_eq!(offline(&options).left_out, 0);
    assert_eq!(registry.index(), before);

    registry.package("new", &["bin", "dev"]);
    let report = offline(&options);
    assert_eq!((report.reused, report.left_out), (2, 2));
    assert_eq!(registry.archives("new"), BTreeMap::new());
    registry.assert_whole("old", "");
    assert_eq!(registry.archives("late").get(""), Some(&None));
    assert_eq!(registry.index().lines().next(), before.lines().next());

    // An archive to be looked up again may be another one by now.
    let refresh = IndexOptions {
        refresh: vec!["main/old/old.pkg.lua".into()],
        ..options
    };
    assert_eq!(offline(&refresh).left_out, 3);
    assert_eq!(registry.archives("old"), BTreeMap::new());
    assert_eq!(registry.heal(), Vec::<String>::new());
}
