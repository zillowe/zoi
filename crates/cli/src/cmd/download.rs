//! Implementation of the `download` command for downloading package archives.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::cache;
use zoi_core::progress::Code;
use zoi_core::screen::Live;
use zoi_install::installer::is_here;
use zoi_install::plan::{DownloadSize, InstallAction};
use zoi_install::resolver::{
    DependencyGraph, Inputs, InstallNode, resolve_with
};
use zoi_install::{pipeline, util};

/// Type of download to perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadType {
    /// Download a pre-built archive (.zpa).
    Archive,
    /// Download a source bundle (.zsa).
    Source
}

/// Resolves `sources` and all they need, installed or not: everything is
/// downloaded. With `newest`, only the newest build of each package does,
/// though it is not published yet.
///
/// # Errors
///
/// Returns an error if they cannot be resolved.
fn resolve_all(
    sources: &[String],
    scope: Option<zoi_core::types::Scope>,
    quiet: bool,
    newest: bool
) -> Result<(DependencyGraph, Vec<String>)> {
    let newest_only = |_: &InstallNode| newest;
    resolve_with(
        &Inputs {
            sources,
            scope,
            yes: true,
            all_optional: false,
            build_type: None,
            quiet,
            project_config: None
        },
        &zoi_install::older::Policy {
            reinstall: zoi_install::older::Reinstall::Everything,
            newest_only: Some(&newest_only),
            silent: false
        }
    )
}

/// The packages of `graph` that were asked for, in the order of their IDs:
/// a split package stands for all its main sub-packages.
fn requested_nodes(graph: &DependencyGraph) -> Vec<&InstallNode> {
    let mut nodes: Vec<(&String, &InstallNode)> = graph
        .nodes
        .iter()
        .filter(|(_, node)| {
            matches!(node.reason, zoi_core::types::InstallReason::Direct)
        })
        .collect();
    nodes.sort_by_key(|(id, _)| *id);
    nodes.into_iter().map(|(_, node)| node).collect()
}

/// Downloads one package's archive or source bundle (`zoi download`
/// without `--deps`): those of all its main sub-packages if it is split.
///
/// # Errors
///
/// Returns an error if:
/// - The package cannot be resolved.
/// - The requested download type (Archive or Source) is not available for the
///   package.
/// - The download fails, does not match its checksum, or file system operations
///   fail.
pub fn run_one(
    package_source: &str,
    download_type: DownloadType,
    output_dir: Option<&Path>
) -> Result<()> {
    println!(
        "{} Resolving package '{}' for download...",
        "::".bold().blue(),
        package_source.cyan()
    );

    let (graph, _) = resolve_all(
        &[package_source.to_string()],
        None,
        true,
        download_type == DownloadType::Source
    )?;

    if graph.nodes.is_empty() {
        return Err(anyhow!("Could not resolve package '{package_source}'"));
    }
    let nodes = requested_nodes(&graph);
    if nodes.is_empty() {
        return Err(anyhow!(
            "Could not find target package in resolution graph"
        ));
    }

    // Sub-packages share one source bundle.
    let mut urls = HashSet::new();
    for node in nodes {
        println!(
            "{} Resolved to {} v{}",
            "::".bold().green(),
            zoi_install::compat::display_name(node).cyan(),
            node.version.yellow()
        );
        let info = if download_type == DownloadType::Source {
            util::find_source_bundle_info(node)?.ok_or_else(|| {
                anyhow!(
                    "No source bundle (.zsa) information found for this \
                     package in the registry."
                )
            })?
        } else {
            util::find_prebuilt_info(node)?.ok_or_else(|| {
                anyhow!(
                    "No pre-built archive (.zpa) information found for this \
                     package in the registry."
                )
            })?
        };
        if urls.insert(info.final_url.clone()) {
            // The synced index can be older than what the registry has.
            download_file(node, &info, output_dir).map_err(|error| {
                zoi_install::published::after_failed_download(
                    node, &info, error
                )
            })?;
        }
    }
    Ok(())
}

/// Downloads the file at `info`, of the package `node`, into `output_dir`
/// (default: the archive cache), once it matches its published checksum.
///
/// # Errors
///
/// Returns an error if the file or its checksum cannot be downloaded, they
/// do not match, or the file cannot be written.
fn download_file(
    node: &InstallNode,
    info: &zoi_core::types::PrebuiltInfo,
    output_dir: Option<&Path>
) -> Result<()> {
    let filename = util::get_filename_from_url(&info.final_url)
        .unwrap_or("package.archive");

    // The archive cache already holding it is what a download is for (an
    // install verifies it before use).
    if output_dir.is_none()
        && let Some(cached) = cache::cached_archive(&info.folder, filename)
    {
        println!(
            "{} Already in the cache: {}",
            "::".bold().green(),
            cached.display()
        );
        return Ok(());
    }
    let dest_path = match output_dir {
        Some(dir) => dir.join(zoi_install::pkg_install::place_among(
            dir,
            &info.folder,
            filename,
            &node.pkg
        )),
        None => cache::get_archive_cache_root()?
            .join(&info.folder)
            .join(filename)
    };
    make_parent(&dest_path)?;

    println!(
        "{} Downloading to: {}",
        "::".bold().blue(),
        dest_path.display()
    );

    let (down_size, _) = util::get_package_sizes(
        &node.pkg,
        &node.registry_handle,
        &node.version
    );

    if zoi_core::offline::is_offline() {
        return Err(anyhow!(
            "Cannot download '{filename}': Zoi is in offline mode."
        ));
    }

    let hash = info
        .hash_url
        .as_ref()
        .map(|url| util::get_expected_hash(url, Some(filename)))
        .transpose()?;

    // Into `<file>.part`, renamed once complete, as `zoi install` downloads:
    // an interrupted download is resumed next time instead of being taken
    // for the finished file, and the two share the partial file in the
    // cache.
    let part_path = dest_path.with_file_name(format!("{filename}.part"));
    let resumed = part_path.exists();
    fetch(info, filename, &part_path, down_size)?;
    if let Some(hash) = &hash {
        let mut matches = check_part(&part_path, hash)?;
        if !matches && resumed {
            // The part left by an earlier attempt can be of another build.
            println!(
                "{} Downloading {filename} again from the start.",
                "::".bold().yellow()
            );
            fetch(info, filename, &part_path, down_size)?;
            matches = check_part(&part_path, hash)?;
        }
        if !matches {
            return Err(anyhow!(
                "'{filename}' does not match its published checksum. The \
                 registry may be publishing a new build: try again later."
            ));
        }
    } else {
        eprintln!(
            "{} The registry publishes no checksum for {filename}, so it was \
             not checked.",
            "Warning:".yellow()
        );
    }
    std::fs::rename(&part_path, &dest_path).map_err(|e| {
        anyhow!("Cannot move the download to '{}': {e}", dest_path.display())
    })?;

    println!(
        "{} Successfully downloaded: {}",
        "::".bold().green(),
        dest_path.display()
    );

    Ok(())
}

/// Creates the directory that the file `path` goes into.
///
/// # Errors
///
/// Returns an error if it cannot be created.
fn make_parent(path: &Path) -> Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| anyhow!("Cannot create '{}': {e}", dir.display()))
}

/// Whether the finished download at `part_path` matches `hash`. One that
/// does not is deleted, so that no later download goes on from it.
///
/// # Errors
///
/// Returns an error if the file cannot be read or deleted.
fn check_part(part_path: &Path, hash: &str) -> Result<bool> {
    let matches = util::verify_file_hash(part_path, hash, None)?;
    if !matches {
        std::fs::remove_file(part_path)?;
    }
    Ok(matches)
}

/// Downloads `filename` to `part_path` from the first of its sources that
/// works; `size` is its size if known, else 0.
///
/// # Errors
///
/// Returns an error if none of them works.
fn fetch(
    info: &zoi_core::types::PrebuiltInfo,
    filename: &str,
    part_path: &Path,
    size: u64
) -> Result<()> {
    let mut last_error = None;
    for url in util::archive_candidate_urls(info) {
        match util::download_file_with_progress(
            &url,
            part_path,
            None,
            (size > 0).then_some(size)
        ) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("{} {e}", "Warning:".yellow());
                last_error = Some(e);
            }
        }
    }
    let message = format!("Could not download '{filename}' from any source");
    Err(match last_error {
        Some(e) => e.context(message),
        None => anyhow!(message)
    })
}

/// What `zoi download --deps` resolves and where it puts the archives.
#[derive(Debug, Clone, Default)]
pub struct DepsRequest {
    /// The packages asked for.
    pub packages: Vec<String>,
    /// Where the archives go (default: the set's `archives/` with `db`,
    /// else the current directory).
    pub output_dir: Option<PathBuf>,
    /// Resolve for a fresh system of this distribution (`parlex`, `zoios`)
    /// rather than this machine.
    pub for_distro: Option<String>,
    /// Add what an installation of this distribution may need: a definition
    /// file, or the `id` of the installed definition (`parlex`).
    pub distro: Option<String>,
    /// The profiles of `distro`.
    pub profiles: Vec<String>,
    /// The platform to download for (only this machine's is supported).
    pub platform: Option<String>,
    /// The scope to resolve for.
    pub scope: Option<zoi_core::types::Scope>,
    /// An offline package set whose database to resolve with.
    pub db: Option<PathBuf>,
    /// Only check that every archive can be downloaded.
    pub check: bool,
    /// Download without asking first.
    pub yes: bool,
    /// Show more.
    pub verbose: bool
}

/// Whether `name` names a `ZoiOS` distribution `--for` can resolve for.
#[must_use]
pub fn is_zoios_distro(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "parlex" | "zoios")
}

/// The packages `request.distro` adds: its offline set (see
/// [`zoios_installer::distro::Distro::offline_packages`]), without those of
/// privacy and security options the registries do not have (yet).
fn distro_packages(request: &DepsRequest) -> Result<Vec<String>> {
    let Some(name) = &request.distro else {
        return Ok(Vec::new());
    };
    let distro = zoios_installer::distro::Distro::named(name)?;
    let mut packages = distro.offline_packages(&request.profiles)?;
    packages.retain(|package| {
        let optional = distro
            .hardening
            .iter()
            .any(|h| h.packages.contains(package));
        if optional
            && let Err(e) = zoi_install::resolver::check_published(package)
        {
            eprintln!(
                "{} {package} is left out of the set: {e:#}",
                "Warning:".yellow().bold()
            );
            return false;
        }
        true
    });
    Ok(packages)
}

/// Adds `files` and `packages` to the manifest of the set at `set`.
fn record_in_set(
    set: &std::path::Path,
    packages: &[String],
    files: &[String]
) -> Result<()> {
    let mut manifest = zoi_sync::offline_set::read_manifest(set)?;
    for package in packages {
        if !manifest.packages.contains(package) {
            manifest.packages.push(package.clone());
        }
    }
    for file in files {
        if !manifest.archives.contains(file) {
            manifest.archives.push(file.clone());
        }
    }
    manifest.archives.sort();
    zoi_sync::offline_set::write_manifest(set, &manifest)
}

/// Copies `from` to `to` unless `to` is already the same file.
fn copy_into(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    let same = std::fs::canonicalize(from)
        .ok()
        .zip(std::fs::canonicalize(to).ok())
        .is_some_and(|(a, b)| a == b);
    if !same {
        std::fs::copy(from, to).map_err(|e| {
            anyhow!("Cannot copy {} to {}: {e}", from.display(), to.display())
        })?;
    }
    Ok(())
}

/// Resolves for a fresh `ZoiOS` system for the rest of the process, as `zoi
/// system distro build` does: in an empty root that identifies as `ZoiOS`,
/// so neither this machine's libraries nor its installed packages satisfy
/// anything. Returns the root, to be kept as long as anything is resolved.
///
/// # Errors
///
/// Returns an error if the root cannot be made.
pub(crate) fn fresh_root() -> Result<tempfile::TempDir> {
    let root = tempfile::Builder::new()
        .prefix("zoi-fresh-root-")
        .tempdir()?;
    zoi_system::distro::initialize_zoios_marker(root.path(), false)?;
    zoi_core::sysroot::set_host_managers_denied(true);
    Ok(root)
}

/// `zoi download --deps --check`: whether every archive of `plan` (over
/// `graph`) can be had: from its registry, or offline from what is here.
///
/// # Errors
///
/// Returns an error that names those that cannot, on one line, which
/// `zoios-installer` shows. It has [`Code::NotPublished`], offline too: the
/// installer tells by the code that asking again is of no use. When no server
/// said whether an archive is there, it has [`Code::Download`] instead.
fn check_archives(
    graph: &DependencyGraph,
    plan: &HashMap<String, InstallAction>,
    lookup: &zoi_install::published::CarefulLookup
) -> Result<()> {
    let nodes = &graph.nodes;
    let missing = if zoi_core::offline::is_offline() {
        zoi_install::plan::missing_offline(nodes, plan)
    } else {
        if let Some(why) = lookup.unanswered(plan) {
            return Err(Code::Download.mark(anyhow!(
                "The server did not say whether the archives are there \
                 ({why}). Try again later"
            )));
        }
        zoi_install::published::unpublished_downloads(nodes, plan)
    };
    if !missing.is_empty() {
        return Err(Code::NotPublished
            .mark(anyhow!("There is no archive of {}", missing.join(", "))));
    }
    println!(
        "{} The archives of all {} packages are there.",
        "::".bold().green(),
        plan.len()
    );
    Ok(())
}

/// Whether `output` is the archive cache.
fn is_the_cache(output: &Path) -> bool {
    cache::get_archive_cache_root()
        .ok()
        .and_then(|root| std::fs::canonicalize(root).ok())
        .zip(std::fs::canonicalize(output).ok())
        .is_some_and(|(cache, output)| cache == output)
}

/// What `zoi download --deps` downloads of `plan` into `output`: whole
/// archives, also of those made with deltas unless `output` is the cache.
#[must_use]
pub fn download_size<S: std::hash::BuildHasher>(
    plan: &HashMap<String, InstallAction, S>,
    output: &Path
) -> DownloadSize {
    let elsewhere = !is_the_cache(output);
    let mut seen = HashSet::new();
    let mut size = DownloadSize::default();
    for action in plan.values() {
        if let InstallAction::DownloadAndInstall(details) = action
            && seen.insert(details.info.final_url.as_str())
        {
            let sum = if is_here(details, elsewhere) {
                &mut size.here
            } else {
                &mut size.download
            };
            *sum = sum.saturating_add(details.download_size);
        }
    }
    size
}

/// Shows what `plan` downloads into `output` and asks whether to go on. Nobody
/// is asked when all of it is here, with `yes`, or without a terminal.
#[must_use]
pub fn may_download<S: std::hash::BuildHasher>(
    plan: &HashMap<String, InstallAction, S>,
    output: &Path,
    yes: bool
) -> bool {
    let size = download_size(plan, output);
    let elsewhere = !is_the_cache(output);
    let missing = plan.values().any(|action| {
        matches!(
            action,
            InstallAction::DownloadAndInstall(details)
                if !is_here(details, elsewhere)
        )
    });
    println!(
        "{} {} packages for {}",
        "::".bold().blue(),
        plan.len(),
        output.display()
    );
    println!(
        "{} Total download size: {}{}",
        "::".bold().blue(),
        zoi_core::utils::format_bytes(size.download),
        size.note()
    );
    !missing
        || !zoi_core::utils::can_ask()
        || zoi_core::utils::ask_for_confirmation("Download them?", yes)
}

/// Gets the archives that `plan` (over `graph`) downloads, several at once.
/// Those that are in the cache already are left as they are when `output` is
/// the cache, as an install checks them, and are checked when they are for
/// somewhere else. Returns them by the ID of their package, and how many were
/// left as they are.
///
/// # Errors
///
/// Returns an error if one cannot be downloaded or verified.
fn get_archives(
    graph: &DependencyGraph,
    plan: &HashMap<String, InstallAction>,
    output: &Path,
    verbose: bool
) -> Result<(HashMap<String, PathBuf>, usize)> {
    let into_cache = is_the_cache(output);
    let mut archives = HashMap::new();
    let mut wanted = HashMap::new();
    for (id, action) in plan {
        let (InstallAction::DownloadAndInstall(details), Some(node)) =
            (action, graph.nodes.get(id))
        else {
            continue;
        };
        let here = into_cache
            .then(|| zoi_install::plan::archive_file_name(details))
            .flatten()
            .and_then(|file| cache::cached_archive(&details.info.folder, file));
        if let Some(archive) = here {
            archives.insert(id.clone(), archive);
        } else {
            wanted.insert(id.as_str(), (node, details));
        }
    }
    let left = archives.len();

    let mut tasks: Vec<pipeline::Task> = wanted
        .keys()
        .map(|id| pipeline::Task {
            id: (*id).to_string(),
            deps: Vec::new(),
            lane: pipeline::Lane::Download,
            size: 0
        })
        .collect();
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    let live = Live::new("Downloading", tasks.len());
    let archives = Mutex::new(archives);
    pipeline::run(
        &tasks,
        pipeline::Gate::PrepareOnly,
        pipeline::Workers::from_config(),
        |id| {
            let (node, details) = wanted
                .get(id)
                .ok_or_else(|| anyhow!("'{id}' is not in the plan"))?;
            let step = live.step(&node.progress_name());
            zoi_install::installer::download_published_archive(
                node,
                details,
                Some(&step),
                verbose
            )
        },
        |_| Ok(pipeline::Order::new()),
        |id, archive| {
            archives
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id.to_string(), archive);
            live.advance();
            Ok(())
        }
    )
    .map_err(|failures| could_not_download(&failures))?;
    drop(live);
    let archives = archives
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    Ok((archives, left))
}

/// One error that names every package of `failures`, with the code of the
/// first.
fn could_not_download(failures: &[pipeline::Failure]) -> anyhow::Error {
    let lines: Vec<String> = failures
        .iter()
        .map(|failure| match &failure.id {
            Some(id) => format!("{id}: {:#}", failure.error),
            None => format!("{:#}", failure.error)
        })
        .collect();
    let error = anyhow!("Could not download {}", lines.join("\n  "));
    match failures.first().and_then(|first| Code::of(&first.error)) {
        Some(code) => code.mark(error),
        None => error
    }
}

/// `zoi download --deps`: resolves `request.packages` (and its distro's)
/// with their whole dependency closure as `zoi install` would (for this
/// machine, or with `--for` for a fresh `ZoiOS` system), downloads and
/// verifies every archive as an install does, and copies them with their
/// signatures into the output directory, recording them in the package
/// set's manifest with `--db`. With `--check`, only checks that it could.
///
/// # Errors
///
/// Returns an error if resolution fails, an archive cannot be downloaded or
/// verified, or a package has no pre-built archive.
#[allow(clippy::too_many_lines)]
pub fn run_deps(request: &DepsRequest) -> Result<()> {
    let host_platform = zoi_core::utils::get_platform()?;
    if let Some(platform) = &request.platform
        && platform != &host_platform
    {
        return Err(anyhow!(
            "Downloading for {platform} on a {host_platform} machine is not \
             supported yet: recipes are evaluated for the machine they are \
             resolved on. Prepare the set on a {platform} machine."
        ));
    }
    let for_distro = request
        .for_distro
        .clone()
        .or_else(|| request.distro.as_ref().map(|_| "zoios".to_string()));
    if let Some(name) = &for_distro
        && !is_zoios_distro(name)
        && request.distro.is_none()
    {
        return Err(anyhow!(
            "--for {name}: only ZoiOS distributions (parlex, zoios) can be \
             resolved for"
        ));
    }

    let opened = match &request.db {
        Some(dir) => {
            println!(
                "{} Opening the offline package set at {}...",
                "::".bold().blue(),
                dir.display()
            );
            let opened = zoi_sync::offline_set::open(dir, request.verbose)?;
            zoi_core::utils::set_db_dir_override(Some(opened.db_root.clone()));
            Some(opened)
        }
        None => None
    };
    let output = request
        .output_dir
        .clone()
        .or_else(|| {
            request
                .db
                .as_ref()
                .map(|d| d.join(zoi_sync::offline_set::ARCHIVES_DIR))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    if !request.check {
        std::fs::create_dir_all(&output).map_err(|e| {
            anyhow!("Cannot create '{}': {e}", output.display())
        })?;
    }

    let mut sources = request.packages.clone();
    for package in distro_packages(request)? {
        if !sources.contains(&package) {
            sources.push(package);
        }
    }
    if sources.is_empty() {
        return Err(anyhow!("Nothing to download: name packages, or --distro"));
    }

    let _fresh_root = match &for_distro {
        Some(name) => {
            // The archives are verified with this machine's keys, which are
            // not in the fresh root.
            let keyring = zoi_core::pgp::keep_pgp_dir()?;
            let root = fresh_root()?;
            println!(
                "{} Resolving for a fresh {name} system, not this machine.",
                "::".bold().blue()
            );
            Some((root, keyring))
        }
        None => None
    };
    let scope = if for_distro.is_some() {
        Some(zoi_core::types::Scope::System)
    } else {
        request.scope
    };

    // Resolving and planning ask for the archives already.
    let lookup = request
        .check
        .then(zoi_install::published::CarefulLookup::start);
    let (graph, non_zoi_deps) = resolve_all(&sources, scope, false, false)?;
    if !request.check && !non_zoi_deps.is_empty() {
        if for_distro.is_some() {
            return Err(anyhow!(
                "These dependencies come from other package managers and \
                 cannot be downloaded: {}",
                non_zoi_deps.join(", ")
            ));
        }
        eprintln!(
            "{} Not downloaded (other package managers install them): {}",
            "Note:".yellow(),
            non_zoi_deps.join(", ")
        );
    }
    let plan =
        zoi_install::plan::create_install_plan(&graph.nodes, None, false)?;
    if let Some(lookup) = &lookup {
        return check_archives(&graph, &plan, lookup);
    }
    if !may_download(&plan, &output, request.yes) {
        println!("Nothing was downloaded.");
        return Ok(());
    }

    let (archives, left) =
        get_archives(&graph, &plan, &output, request.verbose)?;
    let mut files = Vec::new();
    let mut unavailable = Vec::new();
    let mut ids: Vec<&String> = plan.keys().collect();
    ids.sort();
    let into_cache = is_the_cache(&output);
    let live = Live::new("Copying", ids.len());
    for id in ids {
        let (Some(action), Some(node)) = (plan.get(id), graph.nodes.get(id))
        else {
            continue;
        };
        match action {
            InstallAction::DownloadAndInstall(details) => {
                let archive = archives.get(id).ok_or_else(|| {
                    anyhow!("The archive of '{id}' was not downloaded")
                })?;
                let name = zoi_install::plan::archive_file_name(details)
                    .map_or_else(
                        || {
                            archive
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        },
                        ToString::to_string
                    );
                live.advance();
                let folder = &details.info.folder;
                // Those in the cache have their place already.
                if into_cache {
                    files.push(folder.join(&name).to_string_lossy().into());
                    continue;
                }
                let place = zoi_install::pkg_install::place_among(
                    &output, folder, &name, &node.pkg
                );
                let copy = output.join(&place);
                make_parent(&copy)?;
                copy_into(archive, &copy)?;
                let signature =
                    zoi_install::installer::sidecar_signature(archive);
                let cached_signature = cache::get_archive_cache_root()?
                    .join(folder)
                    .join(format!("{name}.sig"));
                for sig in [signature, cached_signature] {
                    if sig.is_file() {
                        copy_into(
                            &sig,
                            &zoi_install::installer::sidecar_signature(&copy)
                        )?;
                        break;
                    }
                }
                files.push(place.to_string_lossy().into_owned());
            }
            InstallAction::InstallFromArchive(path) => {
                if let Some(name) = path.file_name() {
                    copy_into(path, &output.join(name))?;
                    files.push(name.to_string_lossy().into_owned());
                }
            }
            InstallAction::BuildAndInstall => {
                unavailable.push(format!("{} {}", node.pkg.name, node.version));
            }
        }
    }

    drop(live);

    if let Some(set) = &opened
        && output == set.archives
    {
        record_in_set(&set.root, &sources, &files)?;
    }
    println!(
        "{} {} archives are in {}{}",
        "::".bold().green(),
        files.len(),
        output.display(),
        if left == 0 {
            String::new()
        } else {
            format!(" ({left} were there already)")
        }
    );
    if !unavailable.is_empty() {
        return Err(anyhow!(
            "These packages have no pre-built archive, so they cannot be \
             installed offline: {}",
            unavailable.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_zoios_distributions_are_resolved_for() {
        assert!(is_zoios_distro("parlex"));
        assert!(is_zoios_distro("ZoiOS"));
        assert!(!is_zoios_distro("fedora"));
        let error = run_deps(&DepsRequest {
            packages: vec!["@main/htop".to_string()],
            for_distro: Some("fedora".to_string()),
            ..Default::default()
        })
        .expect_err("not a ZoiOS distribution");
        assert!(error.to_string().contains("only ZoiOS"), "{error}");
    }

    #[test]
    fn another_platform_is_refused_before_anything_is_resolved() {
        let error = run_deps(&DepsRequest {
            packages: vec!["@main/htop".to_string()],
            platform: Some("linux-riscv64".to_string()),
            ..Default::default()
        })
        .expect_err("cross-platform");
        assert!(error.to_string().contains("not supported yet"), "{error}");
    }

    /// A graph node for sub-package `sub` with `reason`.
    fn node(sub: &str, reason: zoi_core::types::InstallReason) -> InstallNode {
        InstallNode {
            recommended: Vec::new(),
            pkg: zoi_core::types::Package::default(),
            version: "1.0.0".to_string(),
            revision: "1".to_string(),
            sub_package: Some(sub.to_string()),
            repo_type: "official".to_string(),
            description: String::new(),
            reason,
            source: "test".to_string(),
            registry_handle: "local".to_string(),
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: Vec::new(),
            git_sha: None
        }
    }

    #[test]
    fn every_requested_part_of_a_split_package_is_downloaded() {
        use zoi_core::types::InstallReason;

        let mut graph = DependencyGraph::new();
        for sub in ["tools", "libs", "bin"] {
            graph.nodes.insert(
                format!("split:{sub}"),
                node(sub, InstallReason::Direct)
            );
        }
        graph.nodes.insert(
            "dep".to_string(),
            node(
                "dep",
                InstallReason::Dependency {
                    parent: "split".to_string()
                }
            )
        );
        let subs: Vec<Option<&str>> = requested_nodes(&graph)
            .into_iter()
            .map(|node| node.sub_package.as_deref())
            .collect();
        assert_eq!(subs, [Some("bin"), Some("libs"), Some("tools")]);
    }

    #[test]
    fn a_download_that_does_not_match_its_checksum_is_deleted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let part = dir.path().join("a.zpa.part");
        std::fs::write(&part, "hello").expect("write");
        // SHA-256 of "hello".
        let hash =
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(check_part(&part, hash).expect("check"));
        assert!(part.exists());

        std::fs::write(&part, "other").expect("write");
        assert!(!check_part(&part, hash).expect("check"));
        assert!(!part.exists());
    }
}
