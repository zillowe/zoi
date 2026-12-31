//! A registry in a Git repository, its archives on a small HTTP server and
//! its published index, for tests of what is published when.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tempfile::{TempDir, tempdir};
use zoi::cli::InstallScope;
use zoi::pkg::{config, local, resolve, types};
use zoi::{cmd, pkg};
use zoi_core::types::Scope;
use zoi_sync::index;

use super::{TestContextGuard, write_zpa_bytes};

/// The registry's handle.
pub(crate) const REGISTRY: &str = "idx";

/// Serves the files of `dir` on threads of its own, by the last part of the
/// path alone, and notes the names asked for in `asked`. Returns the address.
fn serve(dir: PathBuf, asked: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let name = request
                .split_whitespace()
                .nth(1)
                .and_then(|path| path.rsplit('/').next())
                .unwrap_or_default()
                .to_string();
            let body = fs::read(dir.join(&name)).ok();
            asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(name);
            let status = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            let mut response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            if !request.starts_with("HEAD") {
                response.extend(body);
            }
            let _ = stream.write_all(&response);
        }
    });
    format!("http://{address}")
}

/// What a build is made of, but for its name and version.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Build<'a> {
    /// More metadata fields of the recipe.
    pub(crate) fields: &'a str,
    /// Its runtime dependencies.
    pub(crate) deps: &'a [&'a str],
    /// The capabilities it provides (`so:libx.so.1`).
    pub(crate) provides: &'a [&'a str],
    /// Those it needs.
    pub(crate) requires: &'a [&'a str],
    /// More files, with their contents.
    pub(crate) files: &'a [(&'a str, &'a str)]
}

/// The registry, in an isolated home.
pub(crate) struct Registry {
    /// Keeps the environment of the test.
    _ctx: TestContextGuard,
    /// The home, the registry and what it publishes.
    tmp: TempDir,
    /// The address of the server.
    base: String,
    /// What it was asked for.
    asked: Arc<Mutex<Vec<String>>>,
    /// The platform.
    pub(crate) platform: String
}

impl Registry {
    /// An empty registry, for packages that go to another root.
    pub(crate) fn new() -> Self {
        Self::for_root(true)
    }

    /// An empty registry, for packages that go to another root if it is
    /// `elsewhere`.
    pub(crate) fn for_root(elsewhere: bool) -> Self {
        let mut ctx = TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let root = tmp.path();
        ctx.set_env_var("HOME", root);
        ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
        ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
        ctx.set_current_dir(root);
        if elsewhere {
            TestContextGuard::set_sysroot(root.to_path_buf());
        }
        TestContextGuard::set_offline(false);
        TestContextGuard::set_pkg_dirs(Vec::new());
        zoi_core::frozen::set_frozen(false);
        zoi_install::util::set_download_retry_attempts(1);

        let published = root.join("pub");
        fs::create_dir_all(&published).expect("pub");
        let asked = Arc::default();
        let base = serve(published, Arc::clone(&asked));
        let registry = Self {
            _ctx: ctx,
            base,
            asked,
            platform: zoi_core::utils::get_platform().expect("platform"),
            tmp
        };
        git2::Repository::init(registry.path()).expect("git init");
        registry.serve_at("a");
        config::write_user_config(&types::Config {
            default_registry: Some(types::Registry {
                handle: REGISTRY.into(),
                url: registry.path().to_string_lossy().into_owned(),
                ..Default::default()
            }),
            repos: vec!["main".into()],
            ..Default::default()
        })
        .expect("user config");
        registry
    }

    /// The registry's root.
    pub(crate) fn path(&self) -> PathBuf {
        self.tmp.path().join("reg")
    }

    /// The directory of what it publishes.
    pub(crate) fn published(&self) -> PathBuf {
        self.tmp.path().join("pub")
    }

    /// Has the archives be at another address, below `at`. What a program
    /// learned about whether they are published is about their address, and
    /// lasts: this stands for another run of Zoi.
    pub(crate) fn serve_at(&self, at: &str) {
        let build = format!(
            "{}/{at}/{{name}}-{{full_version}}-{{platform}}",
            self.base
        );
        let archive = format!("{build}.zpa");
        fs::write(
            self.path().join("repo.yaml"),
            format!(
                "version: \"2\"\nname: {REGISTRY}\ndescription: \
                 test\nrepos:\n  - name: main\n    type: official\n    \
                 active: true\npkg:\n  - type: main\n    url: \
                 \"{archive}\"\n    hash: \"{archive}.hash\"\n    size: \
                 \"{archive}.size\"\n    files: \"{archive}.files\"\n"
            )
        )
        .expect("repo.yaml");
    }

    /// The names asked for since the last call.
    pub(crate) fn take_asked(&self) -> Vec<String> {
        std::mem::take(
            &mut *self.asked.lock().unwrap_or_else(PoisonError::into_inner)
        )
    }

    /// Commits the recipe of `build` of `name` at `version`, as a registry
    /// has it before it is built.
    pub(crate) fn push(&self, name: &str, version: &str, build: Build<'_>) {
        let rel = Path::new("main").join(name).join(format!("{name}.pkg.lua"));
        let path = self.path().join(&rel);
        fs::create_dir_all(path.parent().expect("directory")).expect("mkdir");
        fs::write(&path, recipe(name, version, build)).expect("recipe");

        self.commit(&rel);
    }

    /// Commits the index, as the registry's CI does.
    pub(crate) fn commit_index(&self) {
        self.commit(
            &Path::new("index").join(format!("{}.jsonl", self.platform))
        );
    }

    /// The address of `file` among what is published.
    pub(crate) fn url(&self, file: &str) -> String {
        format!("{}/{file}", self.base)
    }

    /// Commits the file `rel` of the registry.
    fn commit(&self, rel: &Path) {
        let repo = git2::Repository::open(self.path()).expect("repository");
        let mut files = repo.index().expect("index");
        files.add_path(rel).expect("add");
        files.write().expect("write index");
        let tree = files.write_tree().expect("tree");
        let tree = repo.find_tree(tree).expect("tree");
        let who = git2::Signature::now("t", "t@example.com").expect("who");
        let parent =
            repo.head().ok().and_then(|head| head.peel_to_commit().ok());
        let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
        repo.commit(Some("HEAD"), &who, &who, "t", &tree, &parents)
            .expect("commit");
    }

    /// The archive of `name` (or `name:sub`) at `version`.
    pub(crate) fn archive(&self, name: &str, version: &str) -> PathBuf {
        let (name, sub) = name.split_once(':').unwrap_or((name, ""));
        let dot = if sub.is_empty() { "" } else { "." };
        self.published().join(format!(
            "{name}-{version}-1-{}{dot}{sub}.zpa",
            self.platform
        ))
    }

    /// The cached archive of `name` (or `name:sub`) at `version`, which need
    /// not be there. Its directory is.
    pub(crate) fn cached(&self, name: &str, version: &str) -> PathBuf {
        let archive = self.archive(name, version);
        let folder = zoi_core::cache::archive_folder(REGISTRY, "main");
        let dir = archive_cache().join(folder);
        fs::create_dir_all(&dir).expect("its folder");
        dir.join(archive.file_name().expect("name"))
    }

    /// Publishes the archive of `build` of `name` (or `name:sub`) at
    /// `version`.
    pub(crate) fn publish(&self, name: &str, version: &str, build: Build<'_>) {
        let archive = self.archive(name, version);
        let (data, same) = (format!("{name} {version}"), same());
        // Sub-packages share a directory in the store.
        let (package, sub) = name.split_once(':').unwrap_or((name, ""));
        let data_file = format!("${{pkgstore}}/share/{sub}data.txt");
        let same_file = format!("${{pkgstore}}/share/{sub}same.txt");
        let mut files = vec![
            (data_file.as_str(), data.as_str()),
            (same_file.as_str(), same.as_str()),
        ];
        files.extend(build.files);
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(dest, content)| (*dest, content.as_bytes()))
            .collect();
        write_zpa_bytes(
            &archive,
            name,
            Some(version),
            &recipe(package, version, build),
            &files
        );
        let sidecar = |ext: &str, content: String| {
            fs::write(format!("{}.{ext}", archive.display()), content)
                .expect("sidecar");
        };
        let size = fs::metadata(&archive).expect("archive").len();
        let hash = zoi_core::hash::calculate_file_hash(
            &archive,
            zoi_core::hash::DEFAULT_ALGORITHM
        )
        .expect("hash");
        sidecar("hash", hash);
        sidecar("size", format!("down: {size}\ninstall: 300\n"));
        sidecar("files", data_file.clone());
        let deps = zoi_core::autodeps::DetectedDeps {
            provides: build.provides.iter().map(ToString::to_string).collect(),
            requires: build
                .requires
                .iter()
                .map(|need| ((*need).to_string(), vec![format!("bin/{name}")]))
                .collect::<BTreeMap<_, _>>()
        };
        if !deps.is_empty() {
            sidecar("deps", serde_json::to_string(&deps).expect("deps"));
        }
    }

    /// Publishes the delta from the build of `name` at `from` to that at
    /// `to`.
    pub(crate) fn delta(&self, name: &str, from: &str, to: &str) {
        zoi_package::delta::create_zpa_delta(
            &self.archive(name, from),
            &self.archive(name, to),
            &self.archive(name, to).with_extension("zbundle"),
            None
        )
        .expect("delta");
    }

    /// Changes the bytes of the published file of `name` at `version` with
    /// the extension `ext`. With `signed_off`, its hash is that of the
    /// changed ones.
    pub(crate) fn damage(
        &self,
        name: &str,
        version: &str,
        ext: &str,
        signed_off: bool
    ) {
        let path = self.archive(name, version).with_extension(ext);
        let mut data = fs::read(&path).expect("published file");
        let middle = data.len() / 2;
        *data.get_mut(middle).expect("a byte") ^= 0x55;
        fs::write(&path, &data).expect("write");
        if signed_off {
            let hash = path.with_extension(format!("{ext}.hash"));
            assert!(hash.is_file(), "{}", hash.display());
            fs::write(hash, zoi_core::hash::bytes_digest(&data)).expect("hash");
        }
    }

    /// Removes the archive of `name` at `version` from what is published.
    pub(crate) fn prune(&self, name: &str, version: &str) {
        let archive = self.archive(name, version);
        let file = archive.file_name().expect("name").to_string_lossy();
        for entry in fs::read_dir(self.published()).expect("pub").flatten() {
            if entry.file_name().to_string_lossy().starts_with(&*file) {
                fs::remove_file(entry.path()).expect("remove");
            }
        }
    }

    /// Commits the recipe and publishes the archive.
    pub(crate) fn release(&self, name: &str, version: &str, build: Build<'_>) {
        self.push(name, version, build);
        self.publish(name, version, build);
    }

    /// Generates the index with `options`, as the registry's CI does.
    pub(crate) fn index_with(&self, options: index::IndexOptions) {
        index::generate(
            &self.path(),
            &index::IndexOptions {
                platforms: vec![self.platform.clone()],
                ..options
            }
        )
        .expect("generate the index");
    }

    /// Generates the index and syncs it.
    pub(crate) fn index(&self) {
        self.index_with(index::IndexOptions::default());
        self.sync();
    }

    /// Syncs, and forgets what the server was asked for until then.
    pub(crate) fn sync(&self) {
        zoi_sync::run(false, false, true, false, None).expect("sync");
        self.take_asked();
    }

    /// Changes each line of the index with `edit`, and syncs it.
    pub(crate) fn edit_index(&self, edit: impl Fn(&mut serde_json::Value)) {
        let path = self
            .path()
            .join("index")
            .join(format!("{}.jsonl", self.platform));
        let text = fs::read_to_string(&path).expect("index");
        let mut edited = String::new();
        for line in text.lines() {
            let mut line = serde_json::from_str(line).expect("a line");
            edit(&mut line);
            edited.push_str(&line.to_string());
            edited.push('\n');
        }
        fs::write(&path, edited).expect("index");
        self.sync();
    }

    /// The entries of the index, by the package's name.
    pub(crate) fn entries(&self) -> BTreeMap<String, serde_json::Value> {
        let path = self
            .path()
            .join("index")
            .join(format!("{}.jsonl", self.platform));
        fs::read_to_string(path)
            .expect("index")
            .lines()
            .skip(1)
            .map(|line| {
                let entry: serde_json::Value =
                    serde_json::from_str(line).expect("an entry");
                let name = entry
                    .pointer("/package/name")
                    .and_then(serde_json::Value::as_str)
                    .expect("name")
                    .to_string();
                (name, entry)
            })
            .collect()
    }

    /// The version of the older build the index has of `name`.
    pub(crate) fn previous(&self, name: &str) -> Option<String> {
        self.entries()
            .get(name)?
            .pointer("/previous/version")?
            .as_str()
            .map(str::to_string)
    }
}

/// The archive cache.
pub(crate) fn archive_cache() -> PathBuf {
    zoi_core::cache::get_archive_cache_root().expect("archive cache")
}

/// Deletes everything in the archive cache: as root, it is that of all tests.
pub(crate) fn empty_cache() {
    let cache = archive_cache();
    for file in zoi_core::cache::cached_files(&cache) {
        fs::remove_file(cache.join(file.folder).join(file.name))
            .expect("remove");
    }
}

/// What all archives contain, so that a delta is much smaller than one.
fn same() -> String {
    (0..200)
        .map(|n: u32| zoi_core::hash::bytes_digest(&n.to_le_bytes()))
        .collect()
}

/// The recipe of `build` of `name` at `version`.
fn recipe(name: &str, version: &str, build: Build<'_>) -> String {
    let deps = if build.deps.is_empty() {
        String::new()
    } else {
        format!(
            "dependencies({{ runtime = {{ '{}' }} }})\n",
            build.deps.join("', '")
        )
    };
    format!(
        "metadata({{ name = '{name}', repo = 'main', version = '{version}', \
         description = '{name} {version}', maintainer = {{ name = 'T', email \
         = 't@example.com' }}, types = {{ 'pre-compiled' }}, {} }})\n{deps}",
        build.fields
    )
}

/// The installed build of `name` (or `name:sub`), if any.
pub(crate) fn installed(name: &str) -> Option<types::InstallManifest> {
    let request =
        resolve::parse_source_string(&format!("@main/{name}")).expect("name");
    local::find_installed_manifests_matching(&request, Scope::User)
        .expect("installed packages")
        .into_iter()
        .next()
}

/// The installed version of `name`, if any.
pub(crate) fn version_of(name: &str) -> Option<String> {
    installed(name).map(|manifest| manifest.version)
}

/// Runs `zoi install -y --scope user` for `sources`; with `plan_only`, with
/// `--dry-run`.
fn run_install(
    sources: &[&str],
    plan_only: bool
) -> anyhow::Result<cmd::install::Outcome> {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    cmd::install::run(
        &sources,
        None,
        false,
        false,
        true,
        Some(InstallScope::User),
        false,
        false,
        false,
        false,
        false,
        None,
        plan_only,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        false,
        None
    )
}

/// Runs `zoi install -y --scope user` for `sources`.
pub(crate) fn install(sources: &[&str]) -> anyhow::Result<()> {
    run_install(sources, false).map(|_| ())
}

/// Runs `zoi install -y --scope user --dry-run` for `sources`.
pub(crate) fn plan_install(sources: &[&str]) -> anyhow::Result<()> {
    run_install(sources, true).map(|_| ())
}

/// Runs `zoi update -y` for `names`, or `--all` without any.
pub(crate) fn update(names: &[&str]) -> anyhow::Result<()> {
    let names: Vec<String> =
        names.iter().map(|name| format!("@main/{name}")).collect();
    let all = names.is_empty();
    cmd::update::run(all, &names, true, false, false, false, false, false)
}

/// What an install of `sources` in the user's scope resolves to.
pub(crate) fn resolve(
    sources: &[&str]
) -> pkg::install::resolver::DependencyGraph {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    pkg::install::resolver::resolve_dependency_graph(
        &sources,
        Some(Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .expect("resolved")
    .0
}
