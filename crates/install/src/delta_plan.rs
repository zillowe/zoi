//! Which deltas make an archive, and from what: worked out with the rest of
//! the plan, so that what an install says it downloads is what it downloads.
//!
//! A registry publishes a delta from one build to the next, and its index
//! tells which there are. Those are followed back to the first build that is
//! here: its archive in the cache, or the build as it is installed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Result, anyhow};
use zoi_core::{cache, types, utils};
use zoi_db::DeltaStep;
use zoi_package::installed_base::{Base, Installed};
use zoi_resolver::local;

use crate::resolver::InstallNode;

/// What deltas begin with.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    /// An archive in the cache.
    Archive(PathBuf),
    /// The build with this full version, as it is installed.
    Installed(String)
}

/// The deltas that make the archive of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaPlan {
    /// What the first is applied to.
    start: Start,
    /// The deltas, in order.
    steps: Vec<DeltaStep>
}

/// What the first delta of a plan is applied to, found and checked.
pub(crate) enum Opened {
    /// An archive.
    Archive(PathBuf),
    /// An installed build.
    Installed(Installed)
}

impl Opened {
    /// It, for applying a delta.
    pub(crate) fn base(&self) -> Base<'_> {
        match self {
            Self::Archive(path) => Base::Archive(path),
            Self::Installed(build) => Base::Installed(build)
        }
    }
}

impl DeltaPlan {
    /// The deltas, in order.
    pub(crate) fn steps(&self) -> &[DeltaStep] {
        &self.steps
    }

    /// How many bytes they have together.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.steps
            .iter()
            .fold(0, |size, step| size.saturating_add(step.size))
    }

    /// Opens what they begin with, for `node`. All files of an installed
    /// build are read, so that nothing is downloaded for one that was
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns an error if it is gone or was changed.
    pub(crate) fn open(&self, node: &InstallNode) -> Result<Opened> {
        match &self.start {
            Start::Archive(path) if path.is_file() => {
                Ok(Opened::Archive(path.clone()))
            }
            Start::Archive(_) => {
                Err(anyhow!("the cached archive of the version before is gone"))
            }
            Start::Installed(version) => {
                let mut build = installed(node, version)?;
                build.verify()?;
                Ok(Opened::Installed(build))
            }
        }
    }
}

/// The build `version` of the package `node` installs, as it is installed in
/// the same scope.
///
/// # Errors
///
/// Returns an error if it is not installed from the registry's archive, or
/// some of its files are gone or were changed.
fn installed(node: &InstallNode, version: &str) -> Result<Installed> {
    let dir = local::get_package_version_dir(
        node.pkg.scope,
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        version
    )?;
    // As it was asked for, or as the sub-package that stands for.
    let named = node.sub_package.as_deref().filter(|sub| !sub.is_empty());
    let subs = [named, node.pkg.effective_sub_package(named)];
    let (record, manifest) = subs
        .into_iter()
        .find_map(|sub| {
            let record = dir.join(local::archive_record_filename(sub));
            let manifest = dir.join(local::manifest_filename(sub));
            (record.is_file() && manifest.is_file())
                .then_some((record, manifest))
        })
        .ok_or_else(|| anyhow!("{version} is not installed"))?;
    let manifest = local::read_store_manifest(&manifest)?;
    // One that was built here has other files than the published one.
    if manifest.install_method.as_deref() != Some("pre-compiled")
        || manifest.store_version() != version
    {
        return Err(anyhow!("{version} is not installed from its archive"));
    }
    if manifest
        .attributes
        .as_ref()
        .is_some_and(|given| !given.regenerated.is_empty())
    {
        return Err(anyhow!("the system writes files of {version} anew"));
    }
    Installed::open(record, files_by_digest(&manifest, &dir))
}

/// The files that the package with `manifest` installed, by the digest they
/// had. Of configuration files the unchanged copy that is kept for updates
/// comes too.
fn files_by_digest(
    manifest: &types::InstallManifest,
    version_dir: &Path
) -> BTreeMap<String, Vec<PathBuf>> {
    let backups: BTreeSet<String> = manifest
        .backup
        .iter()
        .flatten()
        .map(|entry| crate::pkg_install::normalize_backup_entry(entry))
        .collect();
    let mut files: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for (tracked, digest) in manifest.file_digests.iter().flatten() {
        let Ok(path) =
            utils::expand_placeholders(tracked, version_dir, manifest.scope)
        else {
            continue;
        };
        let path = PathBuf::from(path);
        let places = files.entry(digest.clone()).or_default();
        if backups.contains(tracked) {
            places.push(utils::backup_original_path(version_dir, &path));
        }
        places.push(path);
    }
    files
}

/// Whether the file `name` is a package archive, and no source bundle.
pub(crate) fn is_archive(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|ext| ext == "zpa")
}

/// Finds the deltas for the packages of one plan. What is the same for all of
/// them is read once.
pub(crate) struct Planner {
    /// The archive cache.
    cache: PathBuf,
    /// The archives in it.
    archives: BTreeSet<String>,
    /// The deltas of each registry that was asked for, by its handle.
    deltas: Mutex<HashMap<String, std::sync::Arc<zoi_db::Deltas>>>,
    /// How many deltas may be applied for a package.
    max_steps: usize,
    /// How much memory there is for applying one, if that is known.
    memory: Option<u64>
}

impl Planner {
    /// Begins a plan. `None` if none is to be made of deltas: they are turned
    /// off, or nothing can be downloaded.
    pub(crate) fn new() -> Option<Self> {
        let max_steps = zoi_core::config::read_config().ok()?.max_delta_steps;
        if max_steps == 0 || zoi_core::offline::is_offline() {
            return None;
        }
        let cache = cache::get_archive_cache_root().ok()?;
        let archives = std::fs::read_dir(&cache)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_archive(name))
            .collect();
        Some(Self {
            cache,
            archives,
            deltas: Mutex::default(),
            max_steps: usize::try_from(max_steps).unwrap_or(usize::MAX),
            memory: zoi_core::memory::budget()
        })
    }

    /// The deltas that make the archive `node` installs, of which `whole`
    /// bytes would be downloaded (0 if that is not known). `None` when there
    /// are none, or it is better downloaded.
    pub(crate) fn plan(
        &self,
        node: &InstallNode,
        whole: u64
    ) -> Option<DeltaPlan> {
        self.plan_from(node, whole, true)
    }

    /// Does the work of [`Self::plan`]; only `with_installed` may they begin
    /// with an installed build.
    pub(crate) fn plan_from(
        &self,
        node: &InstallNode,
        whole: u64,
        with_installed: bool
    ) -> Option<DeltaPlan> {
        let chain = self.chain(node)?;
        if chain.is_empty() {
            return None;
        }
        let platform = utils::get_platform().ok()?;
        let suffix = node
            .pkg
            .effective_sub_package(
                node.sub_package
                    .as_deref()
                    .or(node.pkg.sub_package.as_deref())
            )
            .map_or_else(String::new, |sub| format!(".{sub}"));
        plan_deltas(
            &node.store_version(),
            &chain,
            Some(whole).filter(|size| *size > 0),
            self.max_steps,
            self.memory,
            |version| {
                let name = format!(
                    "{}-{version}-{platform}{suffix}.zpa",
                    node.pkg.name
                );
                if self.archives.contains(&name) {
                    return Some(Start::Archive(self.cache.join(name)));
                }
                (with_installed && installed(node, version).is_ok())
                    .then(|| Start::Installed(version.to_string()))
            }
        )
    }

    /// The deltas that lead to the archive `node` installs.
    fn chain(&self, node: &InstallNode) -> Option<Vec<DeltaStep>> {
        crate::older::deltas(node, || {
            let handle = &node.registry_handle;
            let mut read =
                self.deltas.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(deltas) = read.get(handle) {
                return std::sync::Arc::clone(deltas);
            }
            let deltas = std::sync::Arc::new(
                zoi_db::newest_deltas(handle).unwrap_or_default()
            );
            read.insert(handle.clone(), std::sync::Arc::clone(&deltas));
            deltas
        })
    }
}

/// The deltas to apply for the build `target`, in order, and what to begin
/// with. `None` when there are none, or a full download is better.
///
/// `chain` are the deltas the registry's index knows (see
/// [`zoi_db::ArchiveInfo::deltas`]). It is followed back to the first build
/// that `start` finds here, for at most `max_steps`, as long as this Zoi can
/// apply each delta with `memory` bytes, and together they are clearly
/// smaller than the archive (`whole` bytes, when that is known).
fn plan_deltas(
    target: &str,
    chain: &[DeltaStep],
    whole: Option<u64>,
    max_steps: usize,
    memory: Option<u64>,
    start: impl Fn(&str) -> Option<Start>
) -> Option<DeltaPlan> {
    let mut steps = Vec::new();
    let mut to = target;
    let mut size = 0u64;
    for _ in 0..max_steps.min(chain.len()) {
        let delta = chain.iter().find(|delta| delta.to == to)?;
        size = size.saturating_add(delta.size);
        if !zoi_core::delta::can_apply(delta.zstd)
            || memory.is_some_and(|memory| delta.memory > memory)
            || whole.is_some_and(|whole| {
                !zoi_package::delta::is_worth_it(size, whole)
            })
        {
            return None;
        }
        steps.push(delta.clone());
        if let Some(start) = start(&delta.from) {
            steps.reverse();
            return Some(DeltaPlan { start, steps });
        }
        to = &delta.from;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The deltas of `chain`, as an index has them.
    fn deltas(chain: &[(&str, &str, u64)]) -> Vec<DeltaStep> {
        chain
            .iter()
            .map(|(from, to, size)| DeltaStep {
                from: (*from).to_string(),
                to: (*to).to_string(),
                size: *size,
                memory: 1000,
                zstd: None
            })
            .collect()
    }

    #[test]
    fn deltas_are_chained_from_the_newest_build_here() {
        let chain = deltas(&[
            ("1.19-1", "1.20-1", 10),
            ("1.18-1", "1.19-1", 20),
            ("1.17-1", "1.18-1", 60)
        ]);
        let plan = |cached: &[&str], installed: &str, size, max| {
            plan_deltas("1.20-1", &chain, size, max, None, |version| {
                if cached.contains(&version) {
                    return Some(Start::Archive(PathBuf::from(version)));
                }
                (version == installed)
                    .then(|| Start::Installed(version.to_string()))
            })
            .map(|plan| {
                let start = match &plan.start {
                    Start::Archive(path) => path.display().to_string(),
                    Start::Installed(version) => format!("installed {version}")
                };
                (start, plan.steps.len(), plan.size())
            })
        };
        let some =
            |start: &str, steps, size| Some((start.to_string(), steps, size));
        assert_eq!(
            plan(&["1.19-1", "1.18-1"], "", Some(100), 3),
            some("1.19-1", 1, 10)
        );
        assert_eq!(
            plan(&["1.18-1", "1.17-1"], "", Some(100), 3),
            some("1.18-1", 2, 30)
        );
        // The fewest bytes win, and an archive if there is no difference.
        assert_eq!(
            plan(&["1.18-1"], "1.19-1", Some(100), 3),
            some("installed 1.19-1", 1, 10)
        );
        assert_eq!(
            plan(&["1.19-1"], "1.18-1", Some(100), 3),
            some("1.19-1", 1, 10)
        );
        assert_eq!(
            plan(&["1.19-1"], "1.19-1", Some(100), 3),
            some("1.19-1", 1, 10)
        );
        assert_eq!(
            plan(&[], "1.18-1", None, 3),
            some("installed 1.18-1", 2, 30)
        );
        // Too many steps, too much to download, and no build of the chain.
        assert_eq!(plan(&["1.18-1"], "", Some(100), 1), None);
        assert_eq!(plan(&["1.17-1"], "1.17-1", Some(100), 3), None);
        assert_eq!(plan(&["1.19-2", "1.16-1"], "1.18-2", None, 3), None);
        assert_eq!(plan(&["1.19-1"], "", Some(100), 0), None);
    }

    #[test]
    fn a_delta_that_cannot_be_applied_is_not_taken() {
        let plan = |chain: &[DeltaStep], memory| {
            plan_deltas("1.20-1", chain, None, 3, memory, |version| {
                (version == "1.18-1")
                    .then(|| Start::Archive(PathBuf::from("base")))
            })
            .is_some()
        };
        let mut chain =
            deltas(&[("1.19-1", "1.20-1", 10), ("1.18-1", "1.19-1", 20)]);
        assert!(plan(&chain, None));
        assert!(plan(&chain, Some(1000)));
        assert!(!plan(&chain, Some(999)));
        assert!(!plan(&[], None));
        for zstd in [1, u32::MAX] {
            if let Some(delta) = chain.last_mut() {
                delta.zstd = Some(zstd);
            }
            assert!(!plan(&chain, None));
        }
    }
}
