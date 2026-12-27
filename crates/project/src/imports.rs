//! Repository import resolution and materialization.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, anyhow};
use sha2::{Digest, Sha512};
use zoi_core::types::{LockImportV2, ZoiLockV2};

use crate::config::{ImportSpec, PackageExportSpec, ProjectConfig};
use crate::lockfile::FrozenLockPackage;

/// Resolves a repository shorthand into a cloneable URL.
///
/// # Errors
///
/// Returns an error when the shorthand uses an unknown provider or is a
/// relative path.
pub fn repository_url(spec: &str) -> Result<String> {
    if spec.starts_with("http://")
        || spec.starts_with("https://")
        || spec.starts_with("file://")
        || spec.starts_with("ssh://")
        || spec.starts_with("git@")
        || Path::new(spec).is_absolute()
    {
        return Ok(spec.to_string());
    }
    if spec.starts_with("./") || spec.starts_with("../") {
        return Err(anyhow!(
            "'{spec}' is a relative path; give a local repository by its \
             absolute path or a file:// URL"
        ));
    }
    let (provider, path) = spec
        .split_once(':')
        .map_or(("github", spec), |(provider, path)| (provider, path));
    let base = match provider {
        "gh" | "github" => "https://github.com/",
        "gl" | "gitlab" => "https://gitlab.com/",
        "cb" | "codeberg" => "https://codeberg.org/",
        _ => return Err(anyhow!("Unknown repository provider: {provider}"))
    };
    Ok(format!("{base}{}.git", path.trim_end_matches('/')))
}

/// Refuses to work in a `.zoi/imports` that is a link: a repository can
/// commit one that leads anywhere, and an import is replaced as a whole.
///
/// # Errors
///
/// Returns an error if `.zoi` or `.zoi/imports` in `parent_dir` is a link.
fn ensure_plain_imports_dir(parent_dir: &Path) -> Result<()> {
    let zoi_dir = parent_dir.join(".zoi");
    for dir in [zoi_dir.join("imports"), zoi_dir] {
        if dir.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
            return Err(anyhow!(
                "Refusing to import into '{}': it is a link. Imports are only \
                 cloned into a real directory.",
                dir.display()
            ));
        }
    }
    Ok(())
}

/// Whether `destination` holds a clone.
fn is_clone(destination: &Path) -> bool {
    destination.join(".git").exists() && !destination.is_symlink()
}

/// Whether `revision` is a full commit hash.
fn is_commit_hash(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64)
        && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Fetches only the commit `revision` names (a branch, else a tag, or a full
/// commit hash; the default branch when `None`) into a new repository at
/// `destination`. `false` when that did not work: not every server gives out
/// a commit by its hash, and other names for one need the whole history.
fn fetch_commit(url: &str, destination: &Path, revision: Option<&str>) -> bool {
    let succeeds = |command: &mut Command| {
        command.output().is_ok_and(|output| output.status.success())
    };
    if let Some(commit) = revision.filter(|r| is_commit_hash(r)) {
        return succeeds(
            zoi_core::git::command()
                .args(["init", "--quiet", "--"])
                .arg(destination)
        ) && succeeds(
            zoi_core::git::command().arg("-C").arg(destination).args([
                "fetch",
                "--quiet",
                "--depth=1",
                "--",
                url,
                commit
            ])
        );
    }
    let mut clone = zoi_core::git::command();
    clone.args(["clone", "--depth=1"]);
    if let Some(name) = revision {
        clone.arg(format!("--branch={name}"));
    }
    succeeds(clone.arg("--").arg(url).arg(destination))
}

/// Clones a repository and optionally checks out a requested revision. A
/// clone that is there already is replaced once the new one is complete.
///
/// # Errors
///
/// Returns an error if repository preparation, cloning, or checkout fails.
fn clone_repository(
    repository: &str,
    destination: &Path,
    revision: Option<&str>
) -> Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        anyhow!("Invalid import directory '{}'", destination.display())
    })?;
    std::fs::create_dir_all(parent)?;
    let url = repository_url(repository)?;
    // An option-like URL (e.g. `--upload-pack=...`) would be interpreted by
    // git as an option and can run arbitrary commands. Reject it before any
    // filesystem change, and end option parsing with `--`.
    if url.starts_with('-') {
        return Err(anyhow!(
            "Refusing to clone import '{repository}': a git URL must not \
             start with '-'."
        ));
    }
    if let Some(revision) = revision {
        validate_revision(revision)?;
    }
    if zoi_core::offline::is_offline() && !Path::new(&url).exists() {
        // Offline the existing clone is the only copy there is: reuse it
        // (checking out the revision asked for, which must be in it) rather
        // than delete it for a clone that cannot happen.
        if is_clone(destination) {
            if let Some(revision) = revision {
                checkout_revision(destination, revision)?;
            }
            return Ok(());
        }
        return Err(anyhow!(
            "Cannot clone import '{repository}': Zoi is offline and it has \
             not been cloned before."
        ));
    }
    let work = tempfile::Builder::new()
        .prefix(".clone-")
        .tempdir_in(parent)?;
    let fresh = work.path().join("new");
    if !fetch_commit(&url, &fresh, revision) {
        if fresh.exists() {
            std::fs::remove_dir_all(&fresh)?;
        }
        let output = zoi_core::git::command()
            .arg("clone")
            .arg("--")
            .arg(url)
            .arg(&fresh)
            .output()
            .map_err(|error| {
                anyhow!("Failed to clone import '{repository}': {error}")
            })?;
        if !output.status.success() {
            return Err(anyhow!(
                "Failed to clone import '{repository}': {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    if let Some(revision) = revision {
        checkout_revision(&fresh, revision)?;
    }
    if destination.symlink_metadata().is_ok() {
        std::fs::rename(destination, work.path().join("old"))?;
    }
    std::fs::rename(&fresh, destination)?;
    Ok(())
}

/// Rejects revisions git would parse as an option.
///
/// `git checkout --detach <rev>` has no way to end option parsing before the
/// revision (a `--` there starts a pathspec list), so a value such as
/// `--orphan=x` must be refused up front.
///
/// # Errors
///
/// Returns an error if the revision is empty or starts with `-`.
fn validate_revision(revision: &str) -> Result<()> {
    if revision.is_empty() || revision.starts_with('-') {
        return Err(anyhow!(
            "Invalid import revision '{revision}': a git revision must not be \
             empty or start with '-'."
        ));
    }
    Ok(())
}

/// The commit `revision` names in a fresh clone: a branch (which a clone
/// only has as `origin/<name>`, except for the default one), a tag, or
/// anything else git understands. A full commit hash is only that, never a
/// branch or tag of the same name.
fn find_commit(repository: &Path, revision: &str) -> Option<String> {
    let candidates = if is_commit_hash(revision) {
        vec![revision.to_string()]
    } else {
        vec![
            format!("refs/remotes/origin/{revision}"),
            format!("refs/tags/{revision}"),
            revision.to_string(),
        ]
    };
    candidates.iter().find_map(|candidate| {
        let output = zoi_core::git::command()
            .arg("-C")
            .arg(repository)
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{candidate}^{{commit}}"))
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        String::from_utf8(output.stdout)
            .ok()
            .map(|commit| commit.trim().to_string())
    })
}

/// Checks out a repository revision (a branch, tag or commit), detached.
///
/// # Errors
///
/// Returns an error if the repository has no such revision or Git cannot
/// check it out.
pub fn checkout_revision(repository: &Path, revision: &str) -> Result<()> {
    validate_revision(revision)?;
    let commit = find_commit(repository, revision).ok_or_else(|| {
        anyhow!(
            "The repository has no branch, tag or commit '{revision}' to \
             check out"
        )
    })?;
    let output = zoi_core::git::command()
        .arg("-C")
        .arg(repository)
        .arg("checkout")
        .arg("--detach")
        .arg(commit)
        .output()
        .map_err(|error| {
            anyhow!("Failed to checkout import revision: {error}")
        })?;
    if !output.status.success() {
        return Err(anyhow!(
            "Failed to checkout import revision '{revision}': {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Reads the currently checked-out revision from a repository.
///
/// # Errors
///
/// Returns an error if Git cannot determine the repository revision.
fn repository_revision(repository: &Path) -> Result<String> {
    let output = zoi_core::git::command()
        .arg("-C")
        .arg(repository)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .map_err(|error| anyhow!("Failed to read import revision: {error}"))?;
    if !output.status.success() {
        return Err(anyhow!(
            "Failed to read import revision: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

/// Computes the SHA-512 content hash of a file.
///
/// # Errors
///
/// Returns an error if the file cannot be read.
fn file_hash(path: &Path) -> Result<String> {
    Ok(format!(
        "sha512-{}",
        hex::encode(Sha512::digest(std::fs::read(path)?))
    ))
}

/// Selects the key holding a named export of a repository manifest.
///
/// Export sources may point at nested imports, so the selected key is used to
/// look up an already resolved path instead of the raw manifest source.
///
/// # Errors
///
/// Returns an error if the requested export does not exist.
fn select_export_key<'a>(
    exports: &'a PackageExportSpec,
    selector: &str
) -> Result<&'a str> {
    if exports.main.is_some()
        && (selector == "main" || exports.packages.is_empty())
    {
        return Ok("main");
    }
    let (key, _) = exports
        .packages
        .get_key_value(selector)
        .ok_or_else(|| unavailable_export(selector, exports))?;
    Ok(key.as_str())
}

/// Builds the error listing the exports a repository makes available.
fn unavailable_export(
    selector: &str,
    exports: &PackageExportSpec
) -> anyhow::Error {
    let mut available: Vec<_> = exports.packages.keys().cloned().collect();
    if exports.main.is_some() {
        available.insert(0, "main".to_string());
    }
    anyhow!(
        "Imported package export '{selector}' was not found. Available: {}",
        available.join(", ")
    )
}

/// Selects an exported package source by name or the default main export.
///
/// # Errors
///
/// Returns an error if the requested export does not exist.
fn select_export(
    exports: &PackageExportSpec,
    selector: &str
) -> Result<String> {
    let key = select_export_key(exports, selector)?;
    if key == "main"
        && let Some(main) = &exports.main
    {
        return Ok(main.clone());
    }
    exports
        .packages
        .get(key)
        .cloned()
        .ok_or_else(|| unavailable_export(selector, exports))
}

/// Resolves an export source to a path contained by its repository root.
///
/// # Errors
///
/// Returns an error if the source is missing, ambiguous, or outside the root.
fn resolve_export_path(root: &Path, source: &str) -> Result<PathBuf> {
    let source = source.strip_prefix("zoi:").unwrap_or(source);
    let path = root.join(source);
    if path.is_file() {
        return ensure_within(root, &path);
    }
    if path.is_dir() {
        let conventional = path.join(format!(
            "{}.pkg.lua",
            path.file_name().and_then(|name| name.to_str()).ok_or_else(
                || anyhow!("Imported package folder has an invalid name")
            )?
        ));
        if conventional.is_file() {
            return ensure_within(root, &conventional);
        }
        let mut candidates = std::fs::read_dir(&path)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate.is_file()
                    && candidate
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".pkg.lua"))
            })
            .collect::<Vec<_>>();
        candidates.sort();
        let candidate = candidates.first().cloned().ok_or_else(|| {
            anyhow!("Imported package folder has no .pkg.lua file")
        })?;
        if candidates.len() != 1 {
            return Err(anyhow!(
                "Imported package folder '{}' is ambiguous",
                path.display()
            ));
        }
        return ensure_within(root, &candidate);
    }
    let flat = root.join(format!("{source}.pkg.lua"));
    if flat.is_file() {
        return ensure_within(root, &flat);
    }
    Err(anyhow!(
        "Imported package source '{source}' does not exist in '{}'",
        root.display()
    ))
}

/// Canonicalizes a path and verifies that it remains within the root.
///
/// # Errors
///
/// Returns an error if canonicalization fails or the path escapes the root.
fn ensure_within(root: &Path, path: &Path) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let path = path.canonicalize()?;
    if !path.starts_with(&root) {
        return Err(anyhow!(
            "Imported package source '{}' escapes '{}'",
            path.display(),
            root.display()
        ));
    }
    Ok(path)
}

/// Splits a package reference into its path and optional version suffix.
fn split_reference(source: &str) -> (&str, Option<&str>) {
    source
        .rsplit_once('@')
        .filter(|(path, _)| !path.contains("://"))
        .map_or((source, None), |(path, version)| (path, Some(version)))
}

/// Formats a package path with an optional version suffix.
fn normalize_reference(path: &Path, suffix: Option<&str>) -> String {
    let mut source = path.to_string_lossy().into_owned();
    if let Some(version) = suffix {
        source.push('@');
        source.push_str(version);
    }
    source
}

/// Builds the stable lockfile key for an import at a given nesting level.
///
/// Top-level imports are keyed by their alias, while nested imports extend the
/// key of the import that declares them (for example `base/nested`).
fn import_key(key_prefix: &str, alias: &str) -> String {
    if key_prefix.is_empty() {
        alias.to_string()
    } else {
        format!("{key_prefix}/{alias}")
    }
}

/// Ensures an import alias is usable as a single path segment and lock key.
///
/// # Errors
///
/// Returns an error if the alias is empty or traverses outside its parent
/// directory.
fn validate_import_alias(alias: &str) -> Result<()> {
    if alias.is_empty()
        || alias.contains(['/', '\\', ':'])
        || alias == "."
        || alias == ".."
    {
        return Err(anyhow!("Invalid import name '{alias}'"));
    }
    Ok(())
}

/// Splits an `alias:selector` reference from a plain export source.
fn split_alias_selector(source: &str) -> Option<(&str, &str)> {
    let (alias, selector) = source.split_once(':')?;
    if alias.is_empty() || selector.is_empty() || alias.contains(['/', '\\']) {
        return None;
    }
    Some((alias, selector))
}

/// Resolves one declared export source of a repository manifest.
///
/// A source is either a path inside the repository or an `alias:selector`
/// reference into one of the nested imports declared by the same manifest.
///
/// # Errors
///
/// Returns an error if the nested alias, export selector, or local source
/// cannot be resolved.
fn resolve_export_source(
    root: &Path,
    nested: &BTreeMap<String, ResolvedImport>,
    source: &str
) -> Result<PathBuf> {
    if let Some((alias, selector)) = split_alias_selector(source) {
        let import = nested
            .get(alias)
            .ok_or_else(|| anyhow!("Unknown import alias '{alias}'"))?;
        let key = select_export_key(&import.exports, selector)?;
        let path = import
            .export_paths
            .get(key)
            .ok_or_else(|| unavailable_export(selector, &import.exports))?;
        return Ok(PathBuf::from(path));
    }
    resolve_export_path(root, source)
}

/// Resolves every export declared by a repository manifest into a concrete
/// path.
///
/// The `main` key always holds the default export, even for manifests that only
/// declare named packages, so `alias:main` keeps working for both forms.
///
/// # Errors
///
/// Returns an error if the manifest declares no export or if one of the
/// declared sources cannot be resolved.
fn resolve_export_paths(
    root: &Path,
    nested: &BTreeMap<String, ResolvedImport>,
    exports: &PackageExportSpec
) -> Result<BTreeMap<String, String>> {
    let default_selector = if exports.main.is_some() {
        "main".to_string()
    } else {
        exports.packages.keys().next().cloned().unwrap_or_default()
    };
    let mut paths = BTreeMap::new();
    paths.insert(
        "main".to_string(),
        resolve_export_source(
            root,
            nested,
            &select_export(exports, &default_selector)?
        )?
        .to_string_lossy()
        .into_owned()
    );
    for (selector, source) in &exports.packages {
        paths.insert(
            selector.clone(),
            resolve_export_source(root, nested, source)?
                .to_string_lossy()
                .into_owned()
        );
    }
    Ok(paths)
}

/// `path` relative to the project root `root` when it is inside it, so
/// `zoi.lock` records `.zoi/imports/...` rather than a path that only exists
/// on this machine.
fn project_relative(root: &Path, path: &str) -> String {
    let path = Path::new(path);
    let root_canonical =
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    path.strip_prefix(root)
        .or_else(|_| path.strip_prefix(&root_canonical))
        .map_or_else(
            |_| path.to_string_lossy().into_owned(),
            // The lockfile is the same on every platform.
            |relative| {
                zoi_core::utils::with_forward_slashes(
                    &relative.to_string_lossy()
                )
            }
        )
}

/// A repository import that has been cloned, verified, and fully expanded.
struct ResolvedImport {
    /// The package exports declared by the repository manifest.
    exports: PackageExportSpec,
    /// Resolved export paths keyed by export selector.
    export_paths: BTreeMap<String, String>
}

/// Resolves an import tree declared by a project or repository manifest.
///
/// The resolver walks imports recursively: every cloned repository may declare
/// further imports, which are materialized below the parent import and recorded
/// under a nested lock key.
struct ImportResolver<'a> {
    /// Lockfile pinning revisions and manifest hashes in frozen mode.
    frozen_lock: Option<&'a ZoiLockV2>,
    /// Canonical repository URLs currently being resolved, used to break
    /// cycles.
    active: Vec<String>,
    /// Whether to clone the imports, or only use the clones that are there.
    clone: bool,
    /// The keys of the imports without a clone, when not cloning.
    missing: Vec<String>,
    /// Lock entries for every resolved import, keyed by nested import key.
    locked: BTreeMap<String, LockImportV2>,
    /// The project root, which the exports recorded in the lock are
    /// relative to.
    project_root: PathBuf
}

impl ImportResolver<'_> {
    /// Resolves every import declared at a single nesting level. Those that
    /// need a missing clone are left out.
    ///
    /// # Errors
    ///
    /// Returns an error if any import at this level cannot be resolved.
    fn resolve_level(
        &mut self,
        imports: &BTreeMap<String, ImportSpec>,
        parent_dir: &Path,
        key_prefix: &str
    ) -> Result<BTreeMap<String, ResolvedImport>> {
        let mut level = BTreeMap::new();
        if !imports.is_empty() {
            ensure_plain_imports_dir(parent_dir)?;
        }
        for (alias, import) in imports {
            validate_import_alias(alias)?;
            let key = import_key(key_prefix, alias);
            let destination =
                parent_dir.join(".zoi").join("imports").join(alias);
            if let Some(resolved) =
                self.resolve_import(&key, import, &destination)?
            {
                level.insert(alias.clone(), resolved);
            }
        }
        Ok(level)
    }

    /// Clones, verifies, and expands one import, rejecting repository cycles.
    /// Returns `None` if it needs a missing clone.
    ///
    /// # Errors
    ///
    /// Returns an error if the import closes a repository cycle or if expanding
    /// the repository fails.
    fn resolve_import(
        &mut self,
        key: &str,
        import: &ImportSpec,
        destination: &Path
    ) -> Result<Option<ResolvedImport>> {
        // Cycle detection keys on the canonical repository URL rather than the
        // alias, so `a` importing `b` importing `a` is caught even when the two
        // manifests spell the repository differently.
        let url = repository_url(&import.repo)?;
        if self.active.contains(&url) {
            return Err(anyhow!(
                "Import cycle detected: import '{key}' resolves to '{url}', \
                 which is already being imported"
            ));
        }
        self.active.push(url);
        let outcome = self.expand_import(key, import, destination);
        self.active.pop();
        outcome
    }

    /// Materializes one import and recursively expands its nested imports.
    /// Returns `None` if it needs a missing clone.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository cannot be cloned or verified, if its
    /// manifest is missing or declares no package, or if one of its exports
    /// cannot be resolved.
    fn expand_import(
        &mut self,
        key: &str,
        import: &ImportSpec,
        destination: &Path
    ) -> Result<Option<ResolvedImport>> {
        let locked = self.frozen_lock.and_then(|lock| lock.imports.get(key));
        let revision = locked
            .map(|entry| entry.resolved_revision.as_str())
            .or(import.rev.as_deref());
        if self.clone {
            clone_repository(&import.repo, destination, revision)?;
        } else if !is_clone(destination) {
            self.missing.push(key.to_string());
            return Ok(None);
        }
        let actual_revision = repository_revision(destination)?;
        if let Some(expected) =
            locked.map(|entry| entry.resolved_revision.as_str())
            && expected != actual_revision
        {
            return Err(anyhow!(
                "Import '{key}' resolved to {actual_revision}, expected \
                 {expected}"
            ));
        }
        let manifest_path = destination.join("zoi.lua");
        if !manifest_path.is_file() {
            return Err(anyhow!(
                "Imported repository '{}' has no zoi.lua",
                import.repo
            ));
        }
        let manifest_hash = file_hash(&manifest_path)?;
        if let Some(expected) = locked.map(|entry| entry.manifest_hash.as_str())
            && expected != manifest_hash
        {
            return Err(anyhow!(
                "Import '{key}' manifest hash does not match zoi.lock"
            ));
        }
        let (nested_imports, exports) =
            crate::lua_config::load_repo_zoi_lua(&manifest_path)?;
        let exports = exports.ok_or_else(|| {
            anyhow!("Imported repository '{}' declares no package", import.repo)
        })?;
        let nested = self.resolve_level(&nested_imports, destination, key)?;
        if nested.len() != nested_imports.len() {
            return Ok(None);
        }
        let export_paths =
            resolve_export_paths(destination, &nested, &exports)?;
        self.locked.insert(
            key.to_string(),
            LockImportV2 {
                repo: import.repo.clone(),
                requested_revision: import.rev.clone(),
                resolved_revision: actual_revision,
                manifest_hash,
                path: None,
                exports: export_paths
                    .iter()
                    .map(|(selector, path)| {
                        (
                            selector.clone(),
                            project_relative(&self.project_root, path)
                        )
                    })
                    .collect()
            }
        );
        Ok(Some(ResolvedImport {
            exports,
            export_paths
        }))
    }
}

/// Resolves repository imports declared by a project `zoi.lua`.
///
/// Nested imports declared by an imported repository are materialized below
/// their parent and recorded under a nested lock key.
///
/// # Errors
///
/// Returns an error if a repository cannot be cloned, pinned, parsed, if the
/// import graph contains a cycle, or if a referenced package export does not
/// exist.
pub fn resolve(
    config: &mut ProjectConfig,
    project_root: &Path
) -> Result<BTreeMap<String, LockImportV2>> {
    resolve_imports(config, project_root, true).map(|(locked, _)| locked)
}

/// As [`resolve`], with the clones that are in `.zoi/imports` as they are:
/// nothing is fetched or changed. Packages that need an import without a
/// clone are taken out of `config`; the names of those imports are returned.
///
/// # Errors
///
/// Returns an error if a clone cannot be read or does not have what the
/// project uses of it.
pub fn resolve_present(
    config: &mut ProjectConfig,
    project_root: &Path
) -> Result<Vec<String>> {
    resolve_imports(config, project_root, false).map(|(_, missing)| missing)
}

/// Resolves the project's imports, cloning them first when `clone` is set.
/// Returns their lock entries and the names of those without a clone.
///
/// # Errors
///
/// As for [`resolve`].
fn resolve_imports(
    config: &mut ProjectConfig,
    project_root: &Path,
    clone: bool
) -> Result<(BTreeMap<String, LockImportV2>, Vec<String>)> {
    let frozen_lock = if zoi_core::frozen::is_frozen() {
        Some(crate::lockfile::read_zoi_lock()?)
    } else {
        None
    };
    let mut resolver = ImportResolver {
        frozen_lock: frozen_lock.as_ref(),
        active: Vec::new(),
        clone,
        missing: Vec::new(),
        locked: BTreeMap::new(),
        project_root: project_root.to_path_buf()
    };
    let imports = resolver.resolve_level(&config.imports, project_root, "")?;

    let left_out = |source: &str| {
        split_reference(source)
            .0
            .split_once(':')
            .is_some_and(|(alias, _)| {
                config.imports.contains_key(alias)
                    && !imports.contains_key(alias)
            })
    };
    config.pkgs.retain(|source| !left_out(source));
    config.pkgs_v2.retain(|source, _| !left_out(source));

    for source in &mut config.pkgs {
        *source = resolve_source_reference(source, &imports)?;
    }
    let old_packages = config.pkgs_v2.clone();
    config.pkgs_v2.clear();
    for (source, spec) in old_packages {
        let renamed = resolve_source_reference(&source, &imports)?;
        config.pkgs_v2.insert(renamed, spec);
    }
    Ok((resolver.locked, resolver.missing))
}

/// Resolves an import alias and export selector to a package source reference.
///
/// Only `alias:selector` where `alias` is a declared import is an import
/// reference. Every other source is returned as written, including those
/// that contain a `:` for another reason: a sub-package (`@core/x:cli`,
/// `x:cli`) or another package manager (`npm:lodash`).
///
/// # Errors
///
/// Returns an error if the export or source path cannot be resolved.
fn resolve_source_reference(
    source: &str,
    imports: &BTreeMap<String, ResolvedImport>
) -> Result<String> {
    let (reference, suffix) = split_reference(source);
    let Some((import, selector)) =
        reference.split_once(':').and_then(|(alias, selector)| {
            imports.get(alias).map(|import| (import, selector))
        })
    else {
        return Ok(source.to_string());
    };
    let key = select_export_key(&import.exports, selector)?;
    let path = import
        .export_paths
        .get(key)
        .ok_or_else(|| unavailable_export(selector, &import.exports))?;
    Ok(normalize_reference(Path::new(path), suffix))
}

/// Takes the packages out of `packages` whose import is not in
/// `.zoi/imports` at the commit `lock` pins, and returns the names of those
/// imports. Nothing is fetched or changed.
///
/// # Errors
///
/// Returns an error if the lockfile names an invalid import or `.zoi/imports`
/// is a link.
pub fn retain_present_locked(
    lock: &ZoiLockV2,
    project_root: &Path,
    packages: &mut Vec<FrozenLockPackage>
) -> Result<Vec<String>> {
    let mut missing = Vec::new();
    for (key, import) in &lock.imports {
        // Relative to the project, as the lockfile records the recipes.
        let mut dir = PathBuf::new();
        for alias in key.split('/') {
            validate_import_alias(alias)?;
            ensure_plain_imports_dir(&project_root.join(&dir))?;
            dir.extend([".zoi", "imports", alias]);
        }
        let clone = project_root.join(&dir);
        let present = is_clone(&clone)
            && repository_revision(&clone)
                .is_ok_and(|revision| revision == import.resolved_revision);
        if !present {
            packages.retain(|p| !Path::new(&p.source).starts_with(&dir));
            missing.push(key.clone());
        }
    }
    Ok(missing)
}

/// Reconstructs locked imports below `.zoi/imports` for frozen installs.
///
/// Nested imports are materialized below their parent import, mirroring the
/// layout produced by [`resolve`].
///
/// # Errors
///
/// Returns an error if a locked repository, revision, or manifest cannot be
/// reproduced.
pub fn materialize_locked(lock: &ZoiLockV2, project_root: &Path) -> Result<()> {
    materialize_locked_level(lock, "", project_root)
}

/// Reconstructs one nesting level of locked imports and recurses into children.
///
/// # Errors
///
/// Returns an error if a locked repository, revision, or manifest cannot be
/// reproduced.
fn materialize_locked_level(
    lock: &ZoiLockV2,
    key_prefix: &str,
    parent_dir: &Path
) -> Result<()> {
    let child_prefix = if key_prefix.is_empty() {
        String::new()
    } else {
        format!("{key_prefix}/")
    };
    for (key, import) in &lock.imports {
        // Keys without `/` are top-level imports; deeper keys belong to a
        // nested level and are handled by the recursive call below.
        let Some(alias) = key.strip_prefix(child_prefix.as_str()) else {
            continue;
        };
        if alias.is_empty() || alias.contains('/') {
            continue;
        }
        validate_import_alias(alias)?;
        ensure_plain_imports_dir(parent_dir)?;
        let destination = parent_dir.join(".zoi").join("imports").join(alias);
        clone_repository(
            &import.repo,
            &destination,
            Some(&import.resolved_revision)
        )?;
        let actual_revision = repository_revision(&destination)?;
        if actual_revision != import.resolved_revision {
            return Err(anyhow!(
                "Import '{key}' resolved to {actual_revision}, expected {}",
                import.resolved_revision
            ));
        }
        let manifest_path =
            destination.join(import.path.as_deref().unwrap_or("zoi.lua"));
        if file_hash(&manifest_path)? != import.manifest_hash {
            return Err(anyhow!(
                "Import '{key}' manifest hash does not match zoi.lock"
            ));
        }
        materialize_locked_level(lock, key, &destination)?;
    }
    Ok(())
}
