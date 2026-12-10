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

/// Runs the `download` command to download a package archive or source bundle.
///
/// # Errors
///
/// Returns an error if:
/// - The package cannot be resolved.
/// - The requested download type (Archive or Source) is not available for the
///   package.
/// - The download fails or file system operations fail.
pub fn run(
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
