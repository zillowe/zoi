use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rayon::prelude::*;
use zoi_core::types;

use crate::delta_plan::{DeltaPlan, Planner};
use crate::resolver::InstallNode;
use crate::util;

/// Details about a pre-built package available for download.
#[derive(Clone)]
pub struct PrebuiltDetails {
    /// Information about the pre-built archive.
    pub info: types::PrebuiltInfo,
    /// The size of the whole archive, in bytes.
    pub download_size: u64,
    /// The estimated size of the package once installed, in bytes.
    pub installed_size: u64,
    /// The deltas that are downloaded instead of the archive, if any.
    pub delta: Option<DeltaPlan>
}

impl PrebuiltDetails {
    /// How many bytes are downloaded if the archive is not here: those of the
    /// deltas, or of the archive. With `fresh` (`--force`) no deltas are
    /// used.
    #[must_use]
    pub fn to_download(&self, fresh: bool) -> u64 {
        self.delta
            .as_ref()
            .filter(|_| !fresh)
            .map_or(self.download_size, DeltaPlan::size)
    }
}

/// Represents the action to be taken for installing a package.
#[derive(Clone)]
pub enum InstallAction {
    /// Download the pre-built archive and install it.
    DownloadAndInstall(Box<PrebuiltDetails>),
    /// Install from a local archive file.
    InstallFromArchive(PathBuf),
    /// Build the package from source and install it.
    BuildAndInstall
}

impl InstallAction {
    /// How much there is to install, in bytes; 0 when that is not known.
    #[must_use]
    pub fn size(&self) -> u64 {
        match self {
            Self::DownloadAndInstall(details) => {
                details.installed_size.max(details.download_size)
            }
            Self::InstallFromArchive(path) => {
                std::fs::metadata(path).map_or(0, |archive| archive.len())
            }
            Self::BuildAndInstall => 0
        }
    }
}

/// The packages `items` installs as [`zoi_core::progress`] names them, with
/// the bytes to download for each. An archive several of them are installed
/// from counts once. With `fresh` (`--force`) no deltas are used.
pub fn progress_sizes<'a>(
    items: impl IntoIterator<Item = (&'a InstallNode, &'a InstallAction)>,
    fresh: bool
) -> Vec<(String, u64)> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .map(|(node, action)| {
            let size = match action {
                InstallAction::DownloadAndInstall(details)
                    if seen.insert(details.info.final_url.as_str()) =>
                {
                    details.to_download(fresh)
                }
                _ => 0
            };
            (node.progress_name(), size)
        })
        .collect()
}

/// Creates an execution plan for installing the resolved dependency graph.
///
/// This function decides the Install Action for each package:
/// - Download and Install: If a pre-built archive exists in the registry for
///   the target platform and the user didn't force a build.
/// - Build and Install: If no pre-built archive is available, if the package
///   disables prebuilt archives (`zpa = false`), or if the user explicitly
///   requested a build (via `--build` or `--type source`).
///
/// The registries' servers are only asked, in parallel, about archives the
/// synced index does not list as published.
///
/// # Errors
///
/// Returns an error if the plan cannot be created.
pub fn create_install_plan<S: std::hash::BuildHasher + Sync>(
    graph: &HashMap<String, InstallNode, S>,
    build_type: Option<&str>,
    build: bool
) -> Result<HashMap<String, InstallAction>> {
    let planner = Planner::new();
    let decide = |(id, node): (&String, &InstallNode)| {
        let is_archive =
            Path::new(&node.source).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("zpa")
                    || ext.eq_ignore_ascii_case("zsa")
            });

        if (build
            || (build_type.is_some()
                && build_type != Some("pre-compiled")
                && build_type != Some("pre-built")))
            && !is_archive
        {
            return (id.clone(), InstallAction::BuildAndInstall);
        }

        if is_archive {
            return (
                id.clone(),
                InstallAction::InstallFromArchive(PathBuf::from(&node.source))
            );
        }

        // Only the package file is distributed: there is no archive to
        // look for, so it is always built on this machine.
        if node.pkg.is_zpa_disabled() {
            return (id.clone(), InstallAction::BuildAndInstall);
        }

        let action = match util::find_prebuilt_info(node) {
            Ok(Some(info)) => {
                // The node's sub-package lives on the node, not on its
                // `pkg`. Without it, `gcc:libgcc` was sized as the whole
                // of gcc.
                let mut pkg = node.pkg.clone();
                if pkg.sub_package.is_none() {
                    pkg.sub_package.clone_from(&node.sub_package);
                }
                let (down_size, inst_size) = util::get_package_sizes(
                    &pkg,
                    &node.registry_handle,
                    &node.version
                );

                let mut details = PrebuiltDetails {
                    info,
                    download_size: down_size,
                    installed_size: inst_size,
                    delta: None
                };
                let has_deltas = archive_file_name(&details)
                    .is_some_and(crate::delta_plan::is_archive);
                if has_deltas && !archive_is_here(&details) {
                    details.delta = planner
                        .as_ref()
                        .and_then(|planner| planner.plan(node, down_size));
                }
                InstallAction::DownloadAndInstall(Box::new(details))
            }
            Ok(None) => InstallAction::BuildAndInstall,
            Err(e) => {
                eprintln!(
                    "Error finding prebuilt info for {}: {}. Assuming build.",
                    node.pkg.name, e
                );
                InstallAction::BuildAndInstall
            }
        };
        (id.clone(), action)
    };
    Ok(crate::published::asking(|| {
        graph.par_iter().map(decide).collect()
    }))
}

/// The archive file `details` downloads, as the cache and pkg-dirs name it.
#[must_use]
pub fn archive_file_name(details: &PrebuiltDetails) -> Option<&str> {
    util::get_filename_from_url(&details.info.final_url)
}

/// What an offline install of `plan` (over `nodes`) lacks, one line per
/// package, sorted: archives that are not `available`, and packages with no
/// archive, which would have to be built from source.
#[must_use]
pub fn missing_offline_with<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    plan: &HashMap<String, InstallAction, S>,
    available: impl Fn(&PrebuiltDetails) -> bool
) -> Vec<String> {
    let mut missing: Vec<String> = plan
        .iter()
        .filter_map(|(id, action)| {
            let node = nodes.get(id)?;
            let name = format!(
                "@{}/{}{} {}",
                node.pkg.repo,
                node.pkg.name,
                node.sub_package
                    .as_deref()
                    .map(|s| format!(":{s}"))
                    .unwrap_or_default(),
                node.version
            );
            match action {
                InstallAction::DownloadAndInstall(details) => {
                    let file = archive_file_name(details)?;
                    (!available(details)).then(|| format!("{name} ({file})"))
                }
                InstallAction::BuildAndInstall => Some(format!(
                    "{name} (no pre-built archive: it would be built from \
                     source)"
                )),
                InstallAction::InstallFromArchive(_) => None
            }
        })
        .collect();
    missing.sort();
    missing
}

/// [`missing_offline_with`] against the pkg-dirs (an offline package set's
/// archives among them) and the archive cache.
#[must_use]
pub fn missing_offline<S: std::hash::BuildHasher>(
    nodes: &HashMap<String, InstallNode, S>,
    plan: &HashMap<String, InstallAction, S>
) -> Vec<String> {
    missing_offline_with(nodes, plan, archive_is_here)
}

/// The bytes of the archives a plan needs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSize {
    /// Those to download.
    pub download: u64,
    /// Those that are here already (see [`reuses_archive`]).
    pub here: u64
}

impl DownloadSize {
    /// Adds up what `actions` download. An archive several of them need
    /// counts once. With `fresh`, cached ones are downloaded again.
    pub fn of<'a>(
        actions: impl IntoIterator<Item = &'a InstallAction>,
        fresh: bool
    ) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut size = Self::default();
        for action in actions {
            let InstallAction::DownloadAndInstall(details) = action else {
                continue;
            };
            if !seen.insert(details.info.final_url.as_str()) {
                continue;
            }
            let (sum, bytes) = if reuses_archive(details, fresh) {
                (&mut size.here, details.download_size)
            } else {
                (&mut size.download, details.to_download(fresh))
            };
            *sum = sum.saturating_add(bytes);
        }
        size
    }

    /// What to add behind the size of the download, if anything is here
    /// already: ` (310.57 MiB already downloaded)`.
    #[must_use]
    pub fn note(&self) -> String {
        if self.here == 0 {
            return String::new();
        }
        format!(
            " ({} already downloaded)",
            zoi_core::utils::format_bytes(self.here)
        )
    }
}

/// Whether installing uses the archive of `details` that is here instead of
/// downloading it. With `fresh` (`--force`), one from the cache is
/// downloaded again if that is possible; one in a pkg-dir never is.
#[must_use]
pub fn reuses_archive(details: &PrebuiltDetails, fresh: bool) -> bool {
    if !fresh || zoi_core::offline::is_offline() {
        return archive_is_here(details);
    }
    archive_file_name(details).is_some_and(|file| {
        zoi_core::pkgdir::find_in_pkg_dirs(&details.info.folder, file).is_some()
    })
}

/// Whether the archive `file` of a package with the folder `folder`
/// ([`zoi_core::cache::archive_folder`]) is in a pkg-dir or the archive cache.
pub(crate) fn file_is_here(folder: &Path, file: &str) -> bool {
    zoi_core::pkgdir::find_in_pkg_dirs(folder, file).is_some()
        || zoi_core::cache::cached_archive(folder, file).is_some()
}

/// Whether the archive `info` names is in a pkg-dir or the archive cache.
pub(crate) fn info_is_here(info: &types::PrebuiltInfo) -> bool {
    util::get_filename_from_url(&info.final_url)
        .is_some_and(|file| file_is_here(&info.folder, file))
}

/// Whether the archive `details` downloads is in a pkg-dir or the archive
/// cache already.
#[must_use]
pub fn archive_is_here(details: &PrebuiltDetails) -> bool {
    info_is_here(&details.info)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resolved node of package `name`.
    fn node(name: &str) -> InstallNode {
        InstallNode {
            recommended: Vec::new(),
            pkg: types::Package {
                name: name.to_string(),
                repo: "core".to_string(),
                ..Default::default()
            },
            version: "1.0".to_string(),
            revision: "1".to_string(),
            sub_package: None,
            repo_type: String::new(),
            description: String::new(),
            reason: types::InstallReason::Direct,
            source: name.to_string(),
            registry_handle: "zoidberg".to_string(),
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: Vec::new(),
            git_sha: None
        }
    }

    /// Downloading `file`.
    fn download(file: &str) -> InstallAction {
        InstallAction::DownloadAndInstall(Box::new(PrebuiltDetails {
            info: types::PrebuiltInfo {
                folder: PathBuf::new(),
                final_url: format!("https://example.invalid/pkgs/{file}"),
                pgp_url: None,
                hash_url: None,
                size_url: None,
                files_url: None,
                mirror_urls: Vec::new()
            },
            download_size: 0,
            installed_size: 0,
            delta: None
        }))
    }

    #[test]
    fn an_offline_install_lists_everything_it_lacks() {
        let nodes: HashMap<String, InstallNode> = ["a", "b", "c"]
            .into_iter()
            .map(|n| (n.to_string(), node(n)))
            .collect();
        let plan: HashMap<String, InstallAction> = HashMap::from([
            ("a".to_string(), download("a-1.0-1-linux-amd64.zpa")),
            ("b".to_string(), download("b-1.0-1-linux-amd64.zpa")),
            ("c".to_string(), InstallAction::BuildAndInstall)
        ]);
        let missing = missing_offline_with(&nodes, &plan, |details| {
            archive_file_name(details)
                .is_some_and(|file| file.starts_with("a-"))
        });
        assert_eq!(
            missing,
            [
                "@core/b 1.0 (b-1.0-1-linux-amd64.zpa)",
                "@core/c 1.0 (no pre-built archive: it would be built from \
                 source)"
            ]
        );
    }
}
