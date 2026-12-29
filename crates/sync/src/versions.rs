//! The list of the builds a registry still keeps besides the newest ones, and
//! the deltas between them, made with the registry's index.
//!
//! It is brought up to date from the list before: the build that the newest
//! one replaces is added, and those whose archives were removed are left out.
//! Without a list before, the builds come from the Git history of the index
//! itself. A build is listed with the text of its recipe, which is in the Git
//! history too, by the digest the index gave.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use colored::Colorize;
use rayon::prelude::*;
use zoi_core::version::{FullVersion, is_newer};
use zoi_core::{types, version};
use zoi_db::{
    ArchiveInfo, DeltaStep, PackageVersions, PublishedBuild,
    VERSION_LIST_FORMAT, VersionList
};

use crate::IndexContext;
use crate::index::{
    IndexEntry, PublishedIndex, archive_keys, builds_for, cannot_look_up,
    full_version, index_rel_path, is_published
};

/// How many commits of the registry's history are searched at most.
const MAX_COMMITS: usize = 5000;

/// The longest chain of deltas an index has of an archive: the default
/// `max_delta_steps`.
const MAX_DELTAS: usize = 3;

/// How many builds that had to be left out are named.
const MAX_NAMED: usize = 5;

/// A build that was published once.
#[derive(Debug, Clone)]
struct Once {
    /// Its full version.
    version: String,
    /// The digest of its recipe, when its text is still to be found.
    digest: String,
    /// The text of its recipe, once it is known.
    recipe: Option<String>,
    /// Its archives, by sub-package.
    archives: BTreeMap<String, ArchiveInfo>,
    /// Those that are not there any more.
    gone: BTreeSet<String>
}

impl Once {
    /// The build that `entry` of an index has as the newest; `None` when
    /// nothing of it was published.
    fn of(entry: &IndexEntry) -> Option<Self> {
        let archives: BTreeMap<String, ArchiveInfo> = entry
            .archives
            .iter()
            .filter_map(|(key, info)| Some((key.clone(), info.clone()?)))
            .collect();
        (!archives.is_empty()).then(|| Self {
            version: full_version(&entry.package),
            digest: entry.recipe.clone(),
            recipe: None,
            archives,
            gone: BTreeSet::new()
        })
    }

    /// Whether any of it is still there.
    fn is_there(&self) -> bool {
        self.archives.keys().any(|key| !self.gone.contains(key))
    }
}

impl From<PublishedBuild> for Once {
    fn from(build: PublishedBuild) -> Self {
        Self {
            version: build.version,
            digest: zoi_core::hash::bytes_digest(build.recipe.as_bytes()),
            recipe: Some(build.recipe),
            archives: build.archives,
            gone: BTreeSet::new()
        }
    }
}

/// What the list before says.
pub(crate) enum Before {
    /// These builds, by recipe path.
    Listed(Vec<PackageVersions>),
    /// There was none: the builds come from the history of the index.
    Unknown
}

/// Completes `entries`, the index just made, with the older builds: the last
/// published one of each package whose newest is not (completely) published,
/// and the deltas that lead to each archive. Returns the list of all older
/// builds.
///
/// `index` is the index before and `before` its list. Whether the builds of a
/// package are still there is only asked for the recipes in `changed`, as
/// registries remove old builds when they publish new ones; for all with
/// `everything`, and when there was no list. A build that could not be asked
/// about is kept.
pub(crate) fn update(
    ctx: &IndexContext,
    index: Option<&PublishedIndex>,
    before: Before,
    entries: &mut [IndexEntry],
    changed: &HashSet<String>,
    everything: bool
) -> Vec<PackageVersions> {
    let (known, everything): (HashMap<String, Vec<Once>>, bool) = match before {
        Before::Listed(packages) => (
            packages
                .into_iter()
                .map(|p| {
                    let builds = p.builds.into_iter().map(Once::from).collect();
                    (p.path, builds)
                })
                .collect(),
            everything
        ),
        Before::Unknown => (index_history(ctx).unwrap_or_default(), true)
    };
    let offline = cannot_look_up(ctx);
    let mut builds: Vec<Vec<Once>> = entries
        .par_iter()
        .map(|entry| {
            let mut builds = older_builds(
                entry,
                index.and_then(|index| index.entries.get(&entry.path)),
                known.get(&entry.path).map_or(&[], Vec::as_slice)
            );
            if !offline && (everything || changed.contains(&entry.path)) {
                for build in &mut builds {
                    build.gone = gone(ctx, entry, build);
                }
            }
            builds
        })
        .collect();

    let left_out = find_recipes(ctx, entries, &mut builds);
    if !left_out.is_empty() {
        let named: Vec<&str> = left_out
            .iter()
            .take(MAX_NAMED)
            .map(String::as_str)
            .collect();
        eprintln!(
            "{} {} older build(s) are left out, as their recipes cannot be \
             read from the registry's Git history: {}{}",
            "Warning:".yellow(),
            left_out.len(),
            named.join(", "),
            if left_out.len() > MAX_NAMED {
                ", ..."
            } else {
                ""
            }
        );
    }

    entries
        .par_iter_mut()
        .zip(builds)
        .filter_map(|(entry, mut builds)| {
            if !offline {
                set_deltas(ctx, entry, &mut builds);
            }
            let kept: Vec<PublishedBuild> =
                builds.into_iter().filter_map(finished).collect();
            entry.previous = previous(ctx, entry, &kept).cloned();
            (!kept.is_empty()).then(|| PackageVersions {
                path: entry.path.clone(),
                name: entry.package.name.clone(),
                repo: entry.package.repo.clone(),
                builds: kept
            })
        })
        .collect()
}

/// The build `once` as it is listed, if any of it is there and its recipe is
/// known.
fn finished(once: Once) -> Option<PublishedBuild> {
    let gone = once.gone;
    let archives: BTreeMap<String, ArchiveInfo> = once
        .archives
        .into_iter()
        .filter(|(key, _)| !gone.contains(key))
        .collect();
    Some(PublishedBuild {
        version: once.version,
        recipe: once.recipe.filter(|_| !archives.is_empty())?,
        archives
    })
}

/// The builds of the package of `entry` that are older than its newest one,
/// the newest first: the `known` ones, and what `before`, its entry in the
/// index before, had.
fn older_builds(
    entry: &IndexEntry,
    before: Option<&IndexEntry>,
    known: &[Once]
) -> Vec<Once> {
    let newest = full_version(&entry.package);
    let mut builds = known.to_vec();
    if let Some(before) = before {
        builds.extend(before.previous.clone().map(Once::from));
        builds.extend(Once::of(before));
    }
    builds.retain(|build| {
        is_newer(
            FullVersion::parse(&build.version),
            FullVersion::parse(&newest)
        )
    });
    // Of the same build, the one whose recipe is known comes first.
    builds.sort_by(|a, b| {
        FullVersion::parse(&b.version)
            .cmp(&FullVersion::parse(&a.version))
            .then_with(|| b.recipe.is_some().cmp(&a.recipe.is_some()))
    });
    builds.dedup_by(|later, first| later.version == first.version);
    builds
}

/// A stand-in for the package of `entry` at the full version `full`, for the
/// addresses of what is published of it.
fn at_version(entry: &IndexEntry, full: &str) -> types::Package {
    let parsed = FullVersion::parse(full);
    types::Package {
        name: entry.package.name.clone(),
        repo: entry.package.repo.clone(),
        epoch: parsed.epoch,
        version: Some(parsed.version.to_string()),
        revision: parsed.revision.to_string(),
        ..Default::default()
    }
}

/// The sub-package a key of [`IndexEntry::archives`] stands for.
fn sub_of(key: &str) -> Option<&str> {
    Some(key).filter(|key| !key.is_empty())
}

/// The archives of `build` the server says are not there.
fn gone(
    ctx: &IndexContext,
    entry: &IndexEntry,
    build: &Once
) -> BTreeSet<String> {
    // The smallest file published next to each archive tells.
    let Some(template) = crate::archive_template(ctx, |p| p.hash.as_ref())
        .or_else(|| crate::archive_template(ctx, |p| p.size.as_ref()))
        .or_else(|| crate::archive_template(ctx, |p| p.files.as_ref()))
    else {
        return BTreeSet::new();
    };
    let pkg = at_version(entry, &build.version);
    build
        .archives
        .keys()
        .filter(|key| {
            matches!(
                crate::fetch_from_template(ctx, &pkg, sub_of(key), template),
                Ok(None)
            )
        })
        .cloned()
        .collect()
}

/// Fills in the recipes of `builds` (those of `entries`, in the same order)
/// from the registry's Git history. Returns the builds whose recipe is not
/// there, or does not describe them by itself: it may read files next to it
/// that have changed since.
fn find_recipes(
    ctx: &IndexContext,
    entries: &[IndexEntry],
    builds: &mut [Vec<Once>]
) -> Vec<String> {
    let mut wanted: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    for (entry, builds) in entries.iter().zip(builds.iter()) {
        for build in builds {
            if build.recipe.is_none() && build.is_there() {
                wanted
                    .entry(PathBuf::from(&entry.path))
                    .or_default()
                    .insert(build.digest.clone());
            }
        }
    }
    if wanted.is_empty() {
        return Vec::new();
    }
    let texts = recipes_in_history(ctx, wanted).unwrap_or_default();
    entries
        .par_iter()
        .zip(builds.par_iter_mut())
        .flat_map_iter(|(entry, builds)| {
            let mut left_out = Vec::new();
            for build in builds {
                if build.recipe.is_some() || !build.is_there() {
                    continue;
                }
                build.recipe = texts
                    .get(&build.digest)
                    .filter(|text| describes(ctx, entry, build, text))
                    .cloned();
                if build.recipe.is_none() {
                    left_out.push(format!("{} {}", entry.path, build.version));
                }
            }
            left_out
        })
        .collect()
}

/// Whether the recipe `text` alone describes `build` of the package of
/// `entry`.
fn describes(
    ctx: &IndexContext,
    entry: &IndexEntry,
    build: &Once,
    text: &str
) -> bool {
    let evaluated = || {
        let scratch = tempfile::Builder::new()
            .prefix("zoi-index-")
            .tempdir()
            .ok()?;
        let alone = scratch.path().join(Path::new(&entry.path).file_name()?);
        fs::write(&alone, text).ok()?;
        zoi_lua::parser::parse_lua_package_traced(
            alone.to_str()?,
            ctx.platform,
            None,
            None,
            true
        )
        .ok()
    };
    evaluated().is_some_and(|(pkg, _)| {
        let keys = archive_keys(&pkg);
        pkg.name == entry.package.name
            && full_version(&pkg) == build.version
            && build.archives.keys().all(|key| keys.contains(key))
    })
}

/// Calls `see` with each version that the files in the history of the
/// registry's Git repository had, newest first, until it returns `false`:
/// their path relative to the registry, and their content. Of each commit
/// only the files it changed are looked at, and only those that `looks_at`
/// accepts.
fn walk_history(
    ctx: &IndexContext,
    looks_at: impl Fn(&Path) -> bool,
    mut see: impl FnMut(&Path, &[u8]) -> bool
) -> Option<()> {
    let root = ctx.registry_path.canonicalize().ok()?;
    let repo = git2::Repository::discover(&root).ok()?;
    let workdir = repo.workdir()?.canonicalize().ok()?;
    let prefix = root.strip_prefix(&workdir).ok()?.to_path_buf();
    let mut walk = repo.revwalk().ok()?;
    walk.push_head().ok()?;
    walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
        .ok()?;
    for commit in walk.flatten().take(MAX_COMMITS) {
        let commit = repo.find_commit(commit).ok()?;
        let tree = commit.tree().ok()?;
        // A shallow clone ends with a commit whose parent is not there: it
        // is seen as if it added everything.
        let parent = commit.parent(0).and_then(|parent| parent.tree()).ok();
        let mut options = git2::DiffOptions::new();
        options.skip_binary_check(true);
        if !prefix.as_os_str().is_empty() {
            options.pathspec(&prefix).ok()?;
        }
        let diff = repo
            .diff_tree_to_tree(parent.as_ref(), Some(&tree), Some(&mut options))
            .ok()?;
        for delta in diff.deltas() {
            let file = delta.new_file();
            let Some(path) =
                file.path().and_then(|path| path.strip_prefix(&prefix).ok())
            else {
                continue;
            };
            if file.id().is_zero() || !looks_at(path) {
                continue;
            }
            let Ok(blob) = repo.find_blob(file.id()) else {
                continue;
            };
            if !see(path, blob.content()) {
                return Some(());
            }
        }
    }
    Some(())
}

/// The recipes with the digests `wanted`, by the path each is at, from the
/// registry's Git history.
fn recipes_in_history(
    ctx: &IndexContext,
    mut wanted: HashMap<PathBuf, HashSet<String>>
) -> Option<HashMap<String, String>> {
    let paths: HashSet<PathBuf> = wanted.keys().cloned().collect();
    let mut found = HashMap::new();
    walk_history(
        ctx,
        |path| paths.contains(path),
        |path, content| {
            let digest = zoi_core::hash::bytes_digest(content);
            if let Some(digests) = wanted.get_mut(path)
                && digests.remove(&digest)
            {
                if digests.is_empty() {
                    wanted.remove(path);
                }
                if let Ok(text) = String::from_utf8(content.to_vec()) {
                    found.insert(digest, text);
                }
            }
            !wanted.is_empty()
        }
    )?;
    Some(found)
}

/// The builds the versions of the index in the registry's Git history had as
/// the newest, by recipe path.
fn index_history(ctx: &IndexContext) -> Option<HashMap<String, Vec<Once>>> {
    let index = PathBuf::from(index_rel_path(ctx.platform));
    let mut builds: HashMap<String, Vec<Once>> = HashMap::new();
    // Most lines are the same in one version after the other.
    let mut seen: HashSet<u64> = HashSet::new();
    let hasher = std::hash::RandomState::new();
    walk_history(
        ctx,
        |path| path == index,
        |_, content| {
            let new: Vec<&[u8]> = content
                .split(|byte| *byte == b'\n')
                .skip(1)
                .filter(|line| {
                    let line = std::hash::BuildHasher::hash_one(&hasher, line);
                    seen.insert(line)
                })
                .collect();
            let found: Vec<(String, Once)> = new
                .par_iter()
                .filter_map(|line| {
                    let entry: IndexEntry =
                        serde_json::from_slice(line).ok()?;
                    Some((entry.path.clone(), Once::of(&entry)?))
                })
                .collect();
            for (path, build) in found {
                let builds = builds.entry(path).or_default();
                if builds.iter().all(|known| known.version != build.version) {
                    builds.push(build);
                }
            }
            true
        }
    )?;
    Some(builds)
}

/// The best of the older `builds` for while the newest of `entry` is not
/// (completely) published: the newest that has as many of its archives as any.
fn previous<'a>(
    ctx: &IndexContext,
    entry: &IndexEntry,
    builds: &'a [PublishedBuild]
) -> Option<&'a PublishedBuild> {
    if is_published(entry) || !builds_for(&entry.package, ctx.platform) {
        return None;
    }
    let keys = archive_keys(&entry.package);
    let has = |build: &PublishedBuild| {
        keys.iter()
            .filter(|key| build.archives.contains_key(*key))
            .count()
    };
    let most = builds.iter().map(has).max()?;
    builds.iter().find(|build| has(build) == most)
}

/// What the registry says about the delta of one archive.
struct PublishedDelta {
    /// Its size in bytes.
    size: u64,
    /// The full version it is made from, when that is named.
    from: Option<String>
}

/// Reads the `.size` of a delta: its size, and since Zoi 1.44.0 a line
/// `from: <full version>`.
fn parse_delta_size(text: &str) -> Option<PublishedDelta> {
    let mut size = None;
    let mut from = None;
    for line in text.lines().map(str::trim) {
        if let Some(version) = line.strip_prefix("from:") {
            from = Some(version.trim().to_string()).filter(|v| !v.is_empty());
        } else if size.is_none() {
            size = line.trim_start_matches("down:").trim().parse().ok();
        }
    }
    Some(PublishedDelta { size: size?, from })
}

/// Records the deltas of the archives of `entry` and of its older `builds`
/// (newest first) that are not known yet. One that could not be looked up
/// stays unknown.
fn set_deltas(ctx: &IndexContext, entry: &mut IndexEntry, builds: &mut [Once]) {
    let Some(template) = ctx
        .repo_config
        .and_then(|config| {
            config.delta.iter().find(|link| link.link_type == "main")
        })
        .and_then(|link| link.size.as_ref())
    else {
        return;
    };
    // The archives an earlier build of the list was made with.
    let mut earlier: Vec<(String, BTreeMap<String, ArchiveInfo>)> = Vec::new();
    for index in (0..builds.len()).rev() {
        let Some(build) = builds.get_mut(index) else {
            continue;
        };
        if build.is_there() {
            let pkg = at_version(entry, &build.version);
            for (key, info) in &mut build.archives {
                if info.deltas.is_none() && !build.gone.contains(key) {
                    info.deltas = deltas(ctx, template, &pkg, key, &earlier);
                }
            }
        }
        earlier.push((build.version.clone(), build.archives.clone()));
    }
    let pkg = at_version(entry, &full_version(&entry.package));
    for (key, info) in &mut entry.archives {
        if let Some(info) = info
            && info.deltas.is_none()
        {
            info.deltas = deltas(ctx, template, &pkg, key, &earlier);
        }
    }
}

/// The deltas that lead to the archive `key` of `pkg`, given the archives of
/// the builds before it (`earlier`, oldest first). `None` when the lookup
/// failed.
fn deltas(
    ctx: &IndexContext,
    template: &str,
    pkg: &types::Package,
    key: &str,
    earlier: &[(String, BTreeMap<String, ArchiveInfo>)]
) -> Option<Vec<DeltaStep>> {
    let Some(published) =
        crate::fetch_from_template(ctx, pkg, sub_of(key), template)
            .ok()?
            .and_then(|sidecar| parse_delta_size(&sidecar.text))
    else {
        return Some(Vec::new());
    };
    let build = |from: &str| {
        earlier
            .iter()
            .rev()
            .find(|(version, _)| version == from)
            .and_then(|(_, archives)| archives.get(key))
    };
    let from = published.from.or_else(|| {
        // Before Zoi 1.44.0 a delta did not say what it is made from. That
        // is the build before it, of the same channel: versions of the same
        // shape.
        let own = shape(&full_version(pkg));
        earlier
            .iter()
            .rev()
            .find(|(version, archives)| {
                archives.contains_key(key) && shape(version) == own
            })
            .map(|(version, _)| version.clone())
    });
    let Some(from) = from else {
        return Some(Vec::new());
    };
    let before = match build(&from) {
        // Looked up again next time, as the whole chain is wanted.
        Some(info) => Some(info.deltas.clone()?),
        None => None
    };
    let mut chain = vec![DeltaStep {
        from,
        to: full_version(pkg),
        size: published.size,
        format: None
    }];
    chain.extend(before.into_iter().flatten());
    chain.truncate(MAX_DELTAS);
    Some(chain)
}

/// The shape of the full version `full`: without its revision and digits.
fn shape(full: &str) -> String {
    let (_, rest) = version::split_epoch(full);
    version::split_revision(rest)
        .0
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect()
}

/// The list of the older builds `packages` for `platform`, as it is
/// published.
///
/// # Errors
///
/// Returns an error if it cannot be written as JSON.
pub(crate) fn encode(
    platform: &str,
    packages: Vec<PackageVersions>
) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&VersionList {
        format: VERSION_LIST_FORMAT,
        platform: platform.to_string(),
        packages
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_of_a_delta_may_name_its_base() {
        let read =
            |text| parse_delta_size(text).map(|delta| (delta.size, delta.from));
        assert_eq!(read("7270\n"), Some((7270, None)));
        assert_eq!(
            read("7270\nfrom: 1_1.19-2\n"),
            Some((7270, Some("1_1.19-2".to_string())))
        );
        assert_eq!(read("not a size"), None);
    }

    #[test]
    fn channels_differ_in_the_shape_of_their_versions() {
        assert_eq!(shape("1.19-1"), shape("1_2.30-4"));
        assert_ne!(shape("1.19-1"), shape("1.19.1-1"));
        assert_ne!(shape("1.19-1"), shape("1.20-rc1-1"));
    }
}
