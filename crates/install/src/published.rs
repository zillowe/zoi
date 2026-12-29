//! Falling back to a package's last published build in `--pure` sysroots.
//!
//! A `--pure` build starts from an empty sysroot and installs `@core/base:dev`
//! and the build dependencies into it from their prebuilt archives. When one
//! of those packages gets a new version or revision, its recipe reaches the
//! registry before CI has built and published the archive for it, and that
//! archive is sometimes what the very build needs: building a new Zoi, glibc or
//! Rust needs the previous one in the sysroot. Downloading the new version's
//! archive then fails, and the build can never start.
//!
//! A distribution builds such a package with its previous build installed.
//! For registries synced as a Git clone, Zoi finds that build in the recipe's
//! history: the builds (versions and revisions) the recipe had before, newest
//! first, and the first of them whose archive the registry has published.
//! Shallow clones and `.zrepo` snapshots carry no history, so they keep failing
//! as before.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use colored::Colorize;
use rayon::prelude::*;
use reqwest::StatusCode;
use zoi_core::progress::Code;
use zoi_core::{types, utils};

use crate::plan::{InstallAction, PrebuiltDetails};
use crate::resolver::InstallNode;

/// How many earlier versions of a recipe are tried at most.
const MAX_PREVIOUS_VERSIONS: usize = 5;

/// How many commits of the registry's history are searched at most.
const MAX_COMMITS: usize = 5000;

/// Whether the archive `info` names is known to be missing from the registry:
/// its small `.hash` file (or, without one, the archive) answers 404 Not
/// Found.
///
/// Anything else, a network error included, counts as published, so this
/// never stands in the way of a download that would have worked.
#[must_use]
pub fn archive_missing(info: &types::PrebuiltInfo) -> bool {
    let Ok(client) = utils::get_http_client() else {
        return false;
    };
    let response = match info.hash_url.as_deref() {
        Some(hash_url) => client.get(hash_url).send(),
        None => client.head(&info.final_url).send()
    };
    response.is_ok_and(|response| {
        let status = response.status();
        // Read to its end, the connection is there for the next question.
        let _ =
            std::io::copy(&mut response.take(MAX_ANSWER), &mut std::io::sink());
        status == StatusCode::NOT_FOUND
    })
}

/// How much of an answer about an archive is read at most. They are small.
const MAX_ANSWER: u64 = 64 * 1024;

/// How many archives are asked about at a time: a question is nearly all
/// waiting, so many more than there are processors.
const QUESTIONS: usize = 24;

/// Runs `work`, whose parallel iterators ask registries, on threads for that.
pub(crate) fn asking<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    /// The threads, started on first use.
    static THREADS: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let threads = THREADS.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(QUESTIONS)
            .thread_name(|n| format!("zoi-ask-{n}"))
            .build()
            .ok()
    });
    match threads {
        Some(threads) => threads.install(work),
        None => work()
    }
}

/// Where it is known from whether an archive is missing.
#[derive(Debug, Clone)]
enum Source {
    /// The registry's server, asked once.
    Server(Arc<OnceLock<bool>>),
    /// The synced index.
    Index {
        /// Whether it is missing.
        missing: bool
    },
    /// The synced index had it, and the registry does not (any more).
    Gone
}

/// Which archives are published, as far as this process knows, by the URL
/// that is asked about each.
#[derive(Debug, Default)]
pub(crate) struct Known(Mutex<HashMap<String, Source>>);

/// What this process knows.
pub(crate) static KNOWN: std::sync::LazyLock<Known> =
    std::sync::LazyLock::new(Known::default);

/// The URL asked about the archive `info` names.
fn asked_url(info: &types::PrebuiltInfo) -> &String {
    info.hash_url.as_ref().unwrap_or(&info.final_url)
}

impl Known {
    /// What is known.
    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<String, Source>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the archive `info` names is missing. Asks if that is not
    /// known (see [`archive_missing`]).
    pub(crate) fn missing(&self, info: &types::PrebuiltInfo) -> bool {
        let source = self
            .all()
            .entry(asked_url(info).clone())
            .or_insert_with(|| Source::Server(Arc::default()))
            .clone();
        match source {
            Source::Server(answer) => {
                *answer.get_or_init(|| archive_missing(info))
            }
            Source::Index { missing } => missing,
            Source::Gone => true
        }
    }

    /// Notes that the synced index has the archive `info` names, and that
    /// it is not published under the name of `instead`. What the server said
    /// counts more, and an index that was wrong is not believed again.
    pub(crate) fn note(
        &self,
        info: &types::PrebuiltInfo,
        instead: Option<&types::PrebuiltInfo>
    ) {
        let mut all = self.all();
        match all.get(asked_url(info)) {
            None => {
                all.insert(
                    asked_url(info).clone(),
                    Source::Index { missing: false }
                );
                if let Some(instead) = instead {
                    all.entry(asked_url(instead).clone())
                        .or_insert(Source::Index { missing: true });
                }
            }
            Some(Source::Gone) => {
                if let Some(url) = instead.map(asked_url)
                    && matches!(all.get(url), Some(Source::Index { .. }))
                {
                    all.remove(url);
                }
            }
            Some(_) => {}
        }
    }

    /// Whether the synced index has the archive `info` names, but the
    /// registry does not. Asks, so it is for after a download that failed.
    fn is_gone(&self, info: &types::PrebuiltInfo) -> bool {
        match self.all().get(asked_url(info)) {
            Some(Source::Gone) => return true,
            Some(Source::Index { missing: false }) => {}
            _ => return false
        }
        // The archive can be gone and its small files still be there.
        let gone = archive_missing(info)
            || archive_missing(&types::PrebuiltInfo {
                hash_url: None,
                ..info.clone()
            });
        if gone {
            self.all().insert(asked_url(info).clone(), Source::Gone);
        }
        gone
    }
}

/// What to do after the archive `info` names, of `node`, could not be
/// downloaded because of `error`. When the synced index has it but the
/// registry does not, the server is asked for the other name it can be
/// published under, which is returned.
///
/// # Errors
///
/// Returns `error`, or that the synced index is out of date if the registry
/// has the archive under neither name.
pub fn after_failed_download(
    node: &InstallNode,
    info: &types::PrebuiltInfo,
    error: anyhow::Error
) -> anyhow::Result<types::PrebuiltInfo> {
    if zoi_core::offline::is_offline() || !KNOWN.is_gone(info) {
        return Err(error);
    }
    if let Ok(Some(other)) = crate::util::find_prebuilt_info(node)
        && other.final_url != info.final_url
        && !crate::util::archive_missing_cached(&other)
    {
        return Ok(other);
    }
    Err(Code::NotPublished.mark(anyhow::anyhow!(
        "Registry '{}' no longer has the archive of {} {} that the synced \
         index lists: the index is out of date. Run 'zoi sync' and try again.",
        node.registry_handle,
        node.progress_name(),
        node.store_version()
    )))
}

/// How often a [`CarefulLookup`] asks one URL that gives no clear answer.
const ATTEMPTS: u32 = 4;

/// How long it waits for each answer: they are small, or only headers.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// After this many URLs in a row without a clear answer, a server is not
/// asked any more.
const GIVE_UP_AFTER: u32 = 4;

/// What is known about an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// It is there.
    Published,
    /// The registry does not have it.
    Missing,
    /// No server gave a clear answer, for this reason.
    Unknown(String)
}

/// The answers of a [`CarefulLookup`].
#[derive(Debug, Default)]
struct Lookup {
    /// Those about archives, by the URL asked first.
    answers: Mutex<HashMap<String, Answer>>,
    /// How many URLs in a row each server gave no clear answer for.
    refused: Mutex<HashMap<String, u32>>,
    /// Why the first archive stayed unknown. No more is asked then: not
    /// everything can be known any more.
    unknown: OnceLock<String>
}

impl Lookup {
    /// Whether the archive `info` names is published, asked once.
    fn answer(&self, info: &types::PrebuiltInfo) -> Answer {
        let key = asked_url(info);
        let known = self
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned();
        if let Some(answer) = known {
            return answer;
        }
        if let Some(why) = self.unknown.get() {
            return Answer::Unknown(why.clone());
        }
        let answer = self.ask(info);
        if let Answer::Unknown(why) = &answer {
            let _ = self.unknown.set(why.clone());
        }
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), answer.clone());
        answer
    }

    /// Asks the registry, and everywhere else the archive can be downloaded
    /// from when that gives no clear answer. Only the registry itself can
    /// say that an archive is missing: a mirror may be behind.
    fn ask(&self, info: &types::PrebuiltInfo) -> Answer {
        let hash_url = info.hash_url.as_deref();
        let first = match hash_url {
            Some(url) => self.status(url, false),
            None => self.status(&info.final_url, true)
        };
        let why = match first {
            Ok(status) if status.is_success() => return Answer::Published,
            Ok(StatusCode::NOT_FOUND) => return Answer::Missing,
            Ok(status) => format!("{} answers {status}", server(info)),
            Err(why) => why
        };
        let hashes = hash_url
            .map(zoi_core::cache::mirror_candidate_urls)
            .unwrap_or_default()
            .into_iter()
            .skip(1)
            .map(|url| (url, false));
        let archives = crate::util::archive_candidate_urls(info)
            .into_iter()
            .skip(usize::from(hash_url.is_none()))
            .map(|url| (url, true));
        let found = hashes.chain(archives).any(|(url, head)| {
            self.status(&url, head).is_ok_and(|s| s.is_success())
        });
        if found {
            Answer::Published
        } else {
            Answer::Unknown(why)
        }
    }

    /// The status `url` answers with, for its headers only with `head`. A
    /// server that is busy or does not answer is asked again after a short
    /// pause.
    ///
    /// # Errors
    ///
    /// Returns why there was no clear answer.
    fn status(&self, url: &str, head: bool) -> Result<StatusCode, String> {
        let client =
            utils::get_http_client().map_err(|error| format!("{error:#}"))?;
        let host = host(url);
        let refused = |count: Option<u32>| {
            let mut all =
                self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            let times = all.entry(host.clone()).or_default();
            *times = count.map_or(0, |count| *times + count);
            *times
        };
        let mut why = format!("{host} does not answer");
        if refused(Some(0)) >= GIVE_UP_AFTER {
            return Err(why);
        }
        for attempt in 1..=ATTEMPTS {
            let request = if head {
                client.head(url)
            } else {
                client.get(url)
            };
            match request.timeout(ANSWER_TIMEOUT).send() {
                Ok(response) => {
                    let status = response.status();
                    let busy = status.is_server_error()
                        || status == StatusCode::TOO_MANY_REQUESTS
                        || status == StatusCode::REQUEST_TIMEOUT;
                    if !busy {
                        refused(None);
                        return Ok(status);
                    }
                    why = format!("{host} answers {status}");
                }
                Err(error) if error.is_timeout() => {
                    why = format!("{host} does not answer in time");
                }
                Err(_) => why = format!("{host} cannot be reached")
            }
            // Another archive is unknown already: this one changes nothing.
            if attempt == ATTEMPTS || self.unknown.get().is_some() {
                break;
            }
            utils::retry_backoff_sleep(attempt);
        }
        refused(Some(1));
        Err(why)
    }
}

/// The server of `url`, with its port if it names one.
fn host(url: &str) -> String {
    let parsed = reqwest::Url::parse(url).ok();
    parsed
        .as_ref()
        .and_then(|url| {
            let host = url.host_str()?;
            Some(url.port().map_or_else(
                || host.to_string(),
                |port| format!("{host}:{port}")
            ))
        })
        .unwrap_or_else(|| url.to_string())
}

/// The server asked first about the archive `info` names.
fn server(info: &types::PrebuiltInfo) -> String {
    host(asked_url(info))
}

/// The careful lookup going on, if any.
static CAREFUL: Mutex<Option<Arc<Lookup>>> = Mutex::new(None);

/// The lookup of the [`CarefulLookup`] going on, if any.
fn careful() -> Option<Arc<Lookup>> {
    CAREFUL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// While it lives, whether archives are published is found out carefully,
/// for `zoi download --check`: a server without a clear answer (a timeout,
/// no connection, a 5xx) is asked again, then the archive's other sources,
/// and what is still unknown is told by [`Self::unanswered`]. Otherwise such
/// an archive counts as published (see [`archive_missing`]).
#[derive(Debug)]
pub struct CarefulLookup(Arc<Lookup>);

impl CarefulLookup {
    /// Begins it, for the whole process.
    #[must_use]
    pub fn start() -> Self {
        let lookup = Arc::new(Lookup::default());
        *CAREFUL.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::clone(&lookup));
        Self(lookup)
    }

    /// Why it is unknown whether an archive that `plan` downloads is
    /// published, if it is for any. Asks in parallel for those planning did
    /// not ask about.
    #[must_use]
    pub fn unanswered(
        &self,
        plan: &HashMap<String, InstallAction>
    ) -> Option<String> {
        plan.par_iter().find_map_any(|(_, action)| {
            let InstallAction::DownloadAndInstall(details) = action else {
                return None;
            };
            if crate::plan::archive_is_here(details) {
                return None;
            }
            match self.0.answer(&details.info) {
                Answer::Unknown(why) => Some(why),
                _ => None
            }
        })
    }
}

impl Drop for CarefulLookup {
    fn drop(&mut self) {
        *CAREFUL.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Whether a [`CarefulLookup`] is going on.
pub(crate) fn is_careful() -> bool {
    careful().is_some()
}

/// Whether the archive `info` names is missing, for the [`CarefulLookup`]
/// going on; `None` without one.
pub(crate) fn carefully_missing(info: &types::PrebuiltInfo) -> Option<bool> {
    careful().map(|lookup| lookup.answer(info) == Answer::Missing)
}

/// The packages `plan` would download whose archive the registry has not
/// published (yet), as `name version (registry)` labels in name order.
///
/// A recipe reaches the registry before CI has built and uploaded its
/// archive, so for a while the index offers a version that cannot be
/// downloaded. The install command checks this before asking to proceed
/// instead of failing at the download. Only a 404 counts as missing (see
/// [`archive_missing`]). The synced index and what planning already asked
/// answer for nearly all of them; the rest is asked in parallel. Offline,
/// nothing is reported, and neither is a build whose archive is here already:
/// an older one stays installable after the registry removed it.
#[must_use]
pub fn unpublished_downloads<
    S: std::hash::BuildHasher + Sync,
    T: std::hash::BuildHasher + Sync
>(
    nodes: &std::collections::HashMap<String, InstallNode, S>,
    plan: &std::collections::HashMap<String, InstallAction, T>
) -> Vec<String> {
    let label = |id: &String| {
        let node = nodes.get(id)?;
        let name = node.sub_package.as_ref().map_or_else(
            || node.pkg.name.clone(),
            |sub| format!("{}:{sub}", node.pkg.name)
        );
        Some(format!(
            "{name} {} ({})",
            node.store_version(),
            node.registry_handle
        ))
    };
    let mut missing: Vec<String> =
        unpublished_nodes(plan).iter().filter_map(label).collect();
    missing.sort();
    missing.dedup();
    missing
}

/// The IDs of the packages of `plan` that [`unpublished_downloads`] reports.
#[must_use]
pub fn unpublished_nodes<S: std::hash::BuildHasher + Sync>(
    plan: &HashMap<String, InstallAction, S>
) -> Vec<String> {
    if zoi_core::offline::is_offline() {
        return Vec::new();
    }
    let missing = |(id, action): (&String, &InstallAction)| {
        let InstallAction::DownloadAndInstall(details) = action else {
            return None;
        };
        (!crate::plan::archive_is_here(details)
            && crate::util::archive_missing_cached(&details.info))
        .then(|| id.clone())
    };
    asking(|| plan.par_iter().filter_map(missing).collect())
}

/// The error that the builds `unpublished` ([`unpublished_downloads`]) of
/// `graph` cannot be downloaded yet. `instead` is what to do about it.
#[must_use]
pub fn not_published(
    unpublished: &[String],
    graph: &crate::resolver::DependencyGraph,
    instead: &str
) -> anyhow::Error {
    Code::NotPublished.mark(anyhow::anyhow!(
        "Not published yet: {}.\nThe registry has the new recipe, but its \
         build has not been uploaded (it is usually still being built). \
         {instead}{}",
        unpublished.join(", "),
        graph.older_refusal()
    ))
}

/// Of the labels [`unpublished_downloads`] reports, those whose version
/// the registry does not offer at all (`bat 9.9.9`, an old version), as
/// `name version (the registry offers X)`: the request named a version that
/// was never published, which is not a build still being uploaded.
#[must_use]
pub fn unoffered_versions<
    S: std::hash::BuildHasher,
    T: std::hash::BuildHasher
>(
    nodes: &std::collections::HashMap<String, InstallNode, S>,
    plan: &std::collections::HashMap<String, InstallAction, T>
) -> Vec<String> {
    let mut unoffered: Vec<String> = plan
        .iter()
        .filter_map(|(id, action)| {
            let InstallAction::DownloadAndInstall(details) = action else {
                return None;
            };
            if crate::plan::archive_is_here(details)
                || !crate::util::archive_missing_cached(&details.info)
            {
                return None;
            }
            let node = nodes.get(id)?;
            let offered = zoi_db::get_all_versions(
                &node.registry_handle,
                &node.pkg.name,
                &node.pkg.repo
            )
            .ok()
            .filter(|versions| !versions.is_empty())?;
            if offered.contains(&node.version) {
                return None;
            }
            let offered = crate::versions::offered(
                &node.registry_handle,
                &node.pkg.repo,
                &node.pkg.name
            );
            Some(format!(
                "{} {} (the registry offers {})",
                node.pkg.name,
                node.version,
                offered.join(", ")
            ))
        })
        .collect();
    unoffered.sort();
    unoffered.dedup();
    unoffered
}

/// The packages the recipe at `recipe` described in its registry's Git
/// history, newest first: one per earlier build other than `current`, at
/// most `limit` of them. Builds are told apart by their full version,
/// `[epoch_]version-revision` (as `current` is written), so a new revision of
/// the same version finds the previous revision's build. Empty when the recipe
/// is not in a Git clone with history (a shallow clone, a `.zrepo` snapshot, a
/// local file).
#[must_use]
pub fn previous_versions(
    recipe: &Path,
    platform: &str,
    current: &str,
    limit: usize
) -> Vec<types::Package> {
    let mut found: Vec<types::Package> = Vec::new();
    let Some(dir) = recipe.parent() else {
        return found;
    };
    let Ok(repo) = git2::Repository::discover(dir) else {
        return found;
    };
    if repo.is_shallow() {
        eprintln!(
            "{} The registry at {} is a shallow clone, so the earlier \
             versions of {} cannot be looked up. Run `zoi sync \
             --full-history` to fetch its history.",
            "Note:".yellow(),
            repo.workdir().unwrap_or(dir).display(),
            recipe.display()
        );
        return found;
    }
    let (Some(workdir), Some(file_name)) = (repo.workdir(), recipe.file_name())
    else {
        return found;
    };
    let (Ok(workdir), Ok(recipe_abs)) =
        (workdir.canonicalize(), recipe.canonicalize())
    else {
        return found;
    };
    let Ok(relative) = recipe_abs.strip_prefix(&workdir) else {
        return found;
    };
    let Ok(mut walk) = repo.revwalk() else {
        return found;
    };
    // Newest first; topological order keeps commits made in the same second
    // in history order.
    if walk.push_head().is_err()
        || walk
            .set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
            .is_err()
    {
        return found;
    }
    let Ok(scratch) = tempfile::Builder::new().prefix("zoi-history-").tempdir()
    else {
        return found;
    };
    let scratch_recipe = scratch.path().join(file_name);

    let mut last_blob = None;
    for oid in walk.flatten().take(MAX_COMMITS) {
        let Some(blob_id) = repo
            .find_commit(oid)
            .and_then(|commit| commit.tree())
            .and_then(|tree| tree.get_path(relative))
            .ok()
            .map(|entry| entry.id())
        else {
            continue;
        };
        // Most commits leave the recipe alone: only parse each copy once.
        if last_blob == Some(blob_id) {
            continue;
        }
        last_blob = Some(blob_id);
        let Ok(blob) = repo.find_blob(blob_id) else {
            continue;
        };
        if std::fs::write(&scratch_recipe, blob.content()).is_err() {
            continue;
        }
        let Some(path) = scratch_recipe.to_str() else {
            break;
        };
        // An old recipe may not evaluate on its own (it may read a file next
        // to it that has since changed); such a version is skipped.
        let Ok(pkg) = zoi_lua::parser::parse_lua_package_for_platform(
            path, platform, None, None, true
        ) else {
            continue;
        };
        let Some(version) = pkg.version.as_deref() else {
            continue;
        };
        let full = full_version(&pkg, version);
        if full == current
            || found.iter().any(|p| {
                p.version
                    .as_deref()
                    .is_some_and(|v| full_version(p, v) == full)
            })
        {
            continue;
        }
        found.push(pkg);
        if found.len() >= limit {
            break;
        }
    }
    found
}

/// The full version `[epoch_]version-revision` of `pkg` at `version`.
fn full_version(pkg: &types::Package, version: &str) -> String {
    zoi_core::version::file_version(pkg.epoch, version, &pkg.revision)
}

/// `node` at the earlier build `old`, which the recipe's history evaluated:
/// the whole recipe of that build (epoch, sub-packages, binaries,
/// dependencies...), not the newer recipe with another version number,
/// which would name an archive with the wrong epoch or contents. What the
/// resolver decided for the node (its repository, scope, sub-package and
/// whether it is a private install) is kept, and its dependencies are the
/// old recipe's runtime dependencies, with the options chosen for the node.
fn node_for_previous(node: &InstallNode, old: types::Package) -> InstallNode {
    let mut candidate = node.clone();
    let mut pkg = old;
    pkg.repo.clone_from(&node.pkg.repo);
    pkg.scope = node.pkg.scope;
    pkg.sub_package.clone_from(&node.pkg.sub_package);
    pkg.install_private = node.pkg.install_private;
    if let Some(version) = &pkg.version {
        candidate.version.clone_from(version);
    }
    candidate.revision.clone_from(&pkg.revision);
    candidate.description.clone_from(&pkg.description);
    candidate.dependencies = runtime_requirements(node, &pkg);
    candidate.pkg = pkg;
    candidate
}

/// The runtime dependencies `pkg` declares for `node`'s sub-package and
/// options, written as the resolver writes a node's dependencies (Zoi ones as
/// `source[@version]`, others as given).
fn runtime_requirements(
    node: &InstallNode,
    pkg: &types::Package
) -> Vec<String> {
    let Some(dependencies) = &pkg.dependencies else {
        return Vec::new();
    };
    dependencies
        .resolve(
            &node.chosen_options,
            &node.chosen_optionals,
            node.sub_package.as_deref(),
            false,
            None
        )
        .runtime
        .into_iter()
        .map(|requirement| {
            match zoi_deps::parse_dependency_string(&requirement) {
                Ok(parsed) if parsed.manager == "zoi" => {
                    parsed.version_str.as_ref().map_or_else(
                        || parsed.package.to_string(),
                        |v| format!("{}@{v}", parsed.package)
                    )
                }
                _ => requirement
            }
        })
        .collect()
}

/// The names of the Zoi packages among `requirements`.
fn zoi_dependency_names(requirements: &[String]) -> Vec<String> {
    requirements
        .iter()
        .filter_map(|requirement| {
            let parsed = zoi_deps::parse_dependency_string(requirement).ok()?;
            if parsed.manager != "zoi" {
                return None;
            }
            zoi_resolver::resolve::parse_source_string(parsed.package)
                .ok()
                .map(|request| request.name)
        })
        .collect()
}

/// The Zoi dependencies of the earlier build `candidate` that this install
/// does not provide: neither a dependency of the build it replaces (so in
/// the install's graph) nor already installed in its scope.
fn unmet_dependencies(
    node: &InstallNode,
    candidate: &InstallNode
) -> Vec<String> {
    let planned = zoi_dependency_names(&node.dependencies);
    zoi_dependency_names(&candidate.dependencies)
        .into_iter()
        .filter(|name| {
            !planned.contains(name)
                && zoi_resolver::local::is_package_installed(
                    name,
                    None,
                    None,
                    node.pkg.scope
                )
                .ok()
                .flatten()
                .is_none()
        })
        .collect()
}

/// For a `--pure` sysroot: when `node`'s archive is missing from the
/// registry, the node and action that install its last published version
/// instead, found in the recipe's Git history (see the module documentation).
///
/// `None` when the archive is there, when `action` does not download one, or
/// when no earlier published version is found; the caller then installs
/// `node` as planned.
#[must_use]
pub fn last_published_fallback(
    node: &InstallNode,
    action: &InstallAction
) -> Option<(InstallNode, InstallAction)> {
    let InstallAction::DownloadAndInstall(details) = action else {
        return None;
    };
    if !archive_missing(&details.info) {
        return None;
    }
    let platform = utils::get_platform().ok()?;
    let previous = previous_versions(
        Path::new(&node.source),
        &platform,
        &node.store_version(),
        MAX_PREVIOUS_VERSIONS
    );
    for old in previous {
        let version = old.version.clone()?;
        let shown = full_version(&old, &version);
        let candidate = node_for_previous(node, old);
        // Installing it without a package it needs would leave the sysroot
        // broken: an older build is tried instead.
        let unmet = unmet_dependencies(node, &candidate);
        if !unmet.is_empty() {
            eprintln!(
                "{} {} {shown} needs {}, which this install does not provide; \
                 trying an earlier version.",
                "::".bold().yellow(),
                node.pkg.name.cyan(),
                unmet.join(", ")
            );
            continue;
        }
        let Ok(Some(info)) = crate::util::find_prebuilt_info(&candidate) else {
            continue;
        };
        if archive_missing(&info) {
            continue;
        }
        println!(
            "{} {} {} is not published yet; installing its last published \
             build, {}, to build with.",
            "::".bold().yellow(),
            node.pkg.name.cyan(),
            node.store_version(),
            shown.green()
        );
        let (download_size, installed_size) = crate::util::get_package_sizes(
            &candidate.pkg,
            &candidate.registry_handle,
            &version
        );
        return Some((
            candidate,
            InstallAction::DownloadAndInstall(PrebuiltDetails {
                info,
                download_size,
                installed_size
            })
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_previous_build_keeps_its_own_recipe() {
        let newer = types::Package {
            name: "glibc".to_string(),
            repo: "core".to_string(),
            version: Some("2.41".to_string()),
            revision: "1".to_string(),
            epoch: 1,
            bins: Some(vec!["ldd".to_string(), "new-tool".to_string()]),
            sub_packages: Some(vec!["dev".to_string(), "libs".to_string()]),
            sub_package: Some("dev".to_string()),
            scope: types::Scope::System,
            ..Default::default()
        };
        let node = InstallNode {
            pkg: newer,
            version: "2.41".to_string(),
            revision: "1".to_string(),
            sub_package: Some("dev".to_string()),
            repo_type: "official".to_string(),
            description: "new".to_string(),
            reason: types::InstallReason::Direct,
            source: String::new(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: Vec::new(),
            git_sha: None
        };
        let older = types::Package {
            name: "glibc".to_string(),
            repo: "somewhere-else".to_string(),
            version: Some("2.40".to_string()),
            revision: "3".to_string(),
            epoch: 0,
            description: "old".to_string(),
            bins: Some(vec!["ldd".to_string()]),
            sub_packages: Some(vec!["dev".to_string()]),
            ..Default::default()
        };

        let candidate = node_for_previous(&node, older);

        assert_eq!(candidate.version, "2.40");
        assert_eq!(candidate.revision, "3");
        assert_eq!(candidate.pkg.epoch, 0, "the old build's epoch");
        assert_eq!(candidate.pkg.bins, Some(vec!["ldd".to_string()]));
        assert_eq!(candidate.pkg.sub_packages, Some(vec!["dev".to_string()]));
        assert_eq!(candidate.description, "old");
        // What the resolver decided is kept.
        assert_eq!(candidate.pkg.repo, "core");
        assert_eq!(candidate.pkg.scope, types::Scope::System);
        assert_eq!(candidate.pkg.sub_package.as_deref(), Some("dev"));
        assert_eq!(candidate.store_version(), "2.40-3");
    }

    #[test]
    fn a_previous_build_brings_its_own_dependencies() {
        let deps = |list: &[&str]| types::Dependencies {
            runtime: Some(types::DependencyGroup::Simple(
                list.iter().map(ToString::to_string).collect()
            )),
            build: None,
            test: None
        };
        let node = InstallNode {
            pkg: types::Package {
                name: "tool".to_string(),
                version: Some("2.0".to_string()),
                dependencies: Some(deps(&["zoi:@core/libnew>=2"])),
                ..Default::default()
            },
            version: "2.0".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: "official".to_string(),
            description: String::new(),
            reason: types::InstallReason::Direct,
            source: String::new(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: vec!["@core/libnew@>=2".to_string()],
            git_sha: None
        };
        let older = types::Package {
            name: "tool".to_string(),
            version: Some("1.0".to_string()),
            dependencies: Some(deps(&[
                "zoi:@core/libnew>=1",
                "zoi:@core/zz-not-installed-anywhere"
            ])),
            ..Default::default()
        };

        let candidate = node_for_previous(&node, older);

        assert_eq!(
            candidate.dependencies,
            vec![
                "@core/libnew@>=1".to_string(),
                "@core/zz-not-installed-anywhere".to_string()
            ]
        );
        // libnew is in the install's graph; the other one is provided by
        // nothing, so this build is passed over.
        assert_eq!(
            unmet_dependencies(&node, &candidate),
            vec!["zz-not-installed-anywhere".to_string()]
        );
    }
}
