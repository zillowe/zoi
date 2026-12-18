//! Implementation of the `download` command for downloading package archives.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::cache;
use zoi_install::resolver::resolve_dependency_graph;
use zoi_install::util;

/// Type of download to perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadType {
    /// Download a pre-built archive (.zpa).
    Archive,
    /// Download a source bundle (.zsa).
    Source
}

/// Downloads one package's archive or source bundle (`zoi download`
/// without `--deps`).
///
/// # Errors
///
/// Returns an error if:
/// - The package cannot be resolved.
/// - The requested download type (Archive or Source) is not available for the
///   package.
/// - The download fails or file system operations fail.
pub fn run_one(
    package_source: &str,
    download_type: DownloadType,
    output_dir: Option<PathBuf>
) -> Result<()> {
    println!(
        "{} Resolving package '{}' for download...",
        "::".bold().blue(),
        package_source.cyan()
    );

    let (graph, _) = resolve_dependency_graph(
        &[package_source.to_string()],
        None,
        false,
        true,
        false,
        None,
        true,
        None
    )?;

    if graph.nodes.is_empty() {
        return Err(anyhow!("Could not resolve package '{package_source}'"));
    }

    // Find the direct package node
    let node = graph
        .nodes
        .values()
        .find(|n| matches!(n.reason, zoi_core::types::InstallReason::Direct))
        .ok_or_else(|| {
            anyhow!("Could not find target package in resolution graph")
        })?;

    println!(
        "{} Resolved to {} v{}",
        "::".bold().green(),
        node.pkg.name.cyan(),
        node.version.yellow()
    );

    let info = if download_type == DownloadType::Source {
        util::find_source_bundle_info(node)?.ok_or_else(|| {
            anyhow!(
                "No source bundle (.zsa) information found for this package \
                 in the registry."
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

    let filename = info
        .final_url
        .split('/')
        .next_back()
        .unwrap_or("package.archive");

    let to_cache = output_dir.is_none();
    let dest_dir = match output_dir {
        Some(dir) => dir,
        None => cache::get_archive_cache_root()?
    };
    std::fs::create_dir_all(&dest_dir).map_err(|e| {
        anyhow::anyhow!("Cannot create '{}': {e}", dest_dir.display())
    })?;
    let dest_path = dest_dir.join(filename);

    // The archive cache already holding it is what a download is for (an
    // install verifies it before use).
    if to_cache && dest_path.is_file() {
        println!(
            "{} Already in the cache: {}",
            "::".bold().green(),
            dest_path.display()
        );
        return Ok(());
    }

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

    // Into `<file>.part`, renamed once complete, as `zoi install` downloads:
    // an interrupted download is resumed next time instead of being taken
    // for the finished file, and the two share the partial file in the
    // cache.
    let part_path = dest_dir.join(format!("{filename}.part"));
    let mut last_error = None;
    for url in util::archive_candidate_urls(&info) {
        match util::download_file_with_progress(
            &url,
            &part_path,
            None,
            (down_size > 0).then_some(down_size)
        ) {
            Ok(()) => {
                last_error = None;
                break;
            }
            Err(e) => {
                eprintln!("{} {e}", "Warning:".yellow());
                last_error = Some(e);
            }
        }
    }
    if let Some(e) = last_error {
        return Err(e.context(format!(
            "Could not download '{filename}' from any source"
        )));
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
    /// Add what an installation of this distribution may need: `parlex`
    /// or a distribution definition file.
    pub distro: Option<String>,
    /// The profiles of `distro`.
    pub profiles: Vec<String>,
    /// The platform to download for (only this machine's is supported).
    pub platform: Option<String>,
    /// The scope to resolve for.
    pub scope: Option<zoi_core::types::Scope>,
    /// An offline package set whose database to resolve with.
    pub db: Option<PathBuf>,
    /// Show more.
    pub verbose: bool
}

/// Whether `name` names a `ZoiOS` distribution `--for` can resolve for.
#[must_use]
pub fn is_zoios_distro(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "parlex" | "zoios")
}

/// The packages `request.distro` adds: its offline set (see
/// [`zoios_installer::distro::Distro::offline_packages`]).
fn distro_packages(request: &DepsRequest) -> Result<Vec<String>> {
    let Some(name) = &request.distro else {
        return Ok(Vec::new());
    };
    let distro = if is_zoios_distro(name) {
        zoios_installer::distro::Distro::builtin()?
    } else {
        zoios_installer::distro::Distro::load(Some(std::path::Path::new(name)))?
            .0
    };
    distro.offline_packages(&request.profiles)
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

/// `zoi download --deps`: resolves `request.packages` (and its distro's)
/// with their whole dependency closure as `zoi install` would (for this
/// machine, or with `--for` for a fresh `ZoiOS` system), downloads and
/// verifies every archive as an install does, and copies them with their
/// signatures into the output directory, recording them in the package
/// set's manifest with `--db`.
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
    std::fs::create_dir_all(&output)
        .map_err(|e| anyhow!("Cannot create '{}': {e}", output.display()))?;

    let mut sources = request.packages.clone();
    for package in distro_packages(request)? {
        if !sources.contains(&package) {
            sources.push(package);
        }
    }
    if sources.is_empty() {
        return Err(anyhow!("Nothing to download: name packages, or --distro"));
    }

    // For a fresh ZoiOS system: resolved as `zoi system distro build`
    // resolves, in an empty root that identifies as ZoiOS, so neither this
    // machine's libraries nor its installed packages satisfy anything.
    let _fresh_root = match &for_distro {
        Some(name) => {
            let root = tempfile::Builder::new()
                .prefix("zoi-download-root-")
                .tempdir()?;
            zoi_system::distro::initialize_zoios_marker(root.path(), false)?;
            zoi_core::sysroot::set_host_managers_denied(true);
            println!(
                "{} Resolving for a fresh {name} system, not this machine.",
                "::".bold().blue()
            );
            Some(root)
        }
        None => None
    };
    let scope = if for_distro.is_some() {
        Some(zoi_core::types::Scope::System)
    } else {
        request.scope
    };

    let (graph, non_zoi_deps) = resolve_dependency_graph(
        &sources, scope, false, true, false, None, false, None
    )?;
    if !non_zoi_deps.is_empty() {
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
    println!(
        "{} {} packages to download into {}",
        "::".bold().blue(),
        plan.len(),
        output.display()
    );

    let mut files = Vec::new();
    let mut unavailable = Vec::new();
    let mut ids: Vec<&String> = plan.keys().collect();
    ids.sort();
    for id in ids {
        let (Some(action), Some(node)) = (plan.get(id), graph.nodes.get(id))
        else {
            continue;
        };
        match action {
            zoi_install::plan::InstallAction::DownloadAndInstall(details) => {
                let (archive, _) =
                    zoi_install::installer::download_and_cache_archive(
                        node,
                        details,
                        None,
                        request.verbose,
                        false
                    )?;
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
                copy_into(&archive, &output.join(&name))?;
                let signature =
                    zoi_install::installer::sidecar_signature(&archive);
                let cached_signature = cache::get_archive_cache_root()?
                    .join(format!("{name}.sig"));
                for sig in [signature, cached_signature] {
                    if sig.is_file() {
                        copy_into(&sig, &output.join(format!("{name}.sig")))?;
                        break;
                    }
                }
                files.push(name);
            }
            zoi_install::plan::InstallAction::InstallFromArchive(path) => {
                if let Some(name) = path.file_name() {
                    copy_into(path, &output.join(name))?;
                    files.push(name.to_string_lossy().into_owned());
                }
            }
            zoi_install::plan::InstallAction::BuildAndInstall => {
                unavailable.push(format!("{} {}", node.pkg.name, node.version));
            }
        }
    }

    if let Some(set) = &opened
        && output == set.archives
    {
        record_in_set(&set.root, &sources, &files)?;
    }
    println!(
        "{} Downloaded {} archives into {}",
        "::".bold().green(),
        files.len(),
        output.display()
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
}
