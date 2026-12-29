use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Result, anyhow};

use crate::types;

/// A change to a lockfile. Returns whether it changed anything.
type Change = Box<dyn Fn(&mut types::ZoiLockV2) -> Result<bool> + Send>;

/// The changes the open [`Batch`]es have not written yet.
struct Pending {
    /// How many batches are open.
    open: usize,
    /// The changes, in order, each with the scope whose lockfile it is for.
    changes: Vec<(types::Scope, Change)>
}

/// The changes to write later. Held while a lockfile is changed, so two
/// threads never write one at the same time.
static PENDING: Mutex<Pending> = Mutex::new(Pending {
    open: 0,
    changes: Vec::new()
});

/// Locks [`PENDING`]. A thread that panicked while it held the lock leaves
/// at most changes that were not written.
fn lock_pending() -> MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// While one of these exists, changes to the lockfiles are collected; they
/// are written, each lockfile once, when it is dropped. Without one, every
/// change reads and writes the whole file, and in the system scope without
/// root starts `sudo` for it.
///
/// Open one around the packages of a transaction and drop it before the
/// transaction is committed or rolled back: if Zoi is killed in between, the
/// transaction's log still tells which records are missing.
///
/// Only the changes are kept, not the file: what another process (a helper
/// running as root) writes in the meantime is not lost.
#[derive(Debug)]
#[must_use = "changes are only collected while this is held"]
pub struct Batch(());

impl Batch {
    /// Starts collecting changes.
    pub fn open() -> Self {
        lock_pending().open += 1;
        Self(())
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let mut pending = lock_pending();
        pending.open = pending.open.saturating_sub(1);
        let changes = std::mem::take(&mut pending.changes);
        let mut problems = Vec::new();
        // The user scope first: the first write of the system scope's
        // lockfile takes entries out of the user's.
        for scope in [
            types::Scope::User,
            types::Scope::Project,
            types::Scope::System
        ] {
            if let Err(e) = write_changes(scope, &changes, &mut problems) {
                problems.push(format!("{e:#}"));
            }
        }
        if !problems.is_empty() {
            eprintln!(
                "Warning: the package record (zoi.lock) could not be updated: \
                 {}",
                problems.join("; ")
            );
        }
    }
}

/// Applies those of `changes` that are for `scope` to `lockfile`, and
/// returns whether they changed it. A change that fails is added to
/// `problems`, and the others are still made.
fn apply_changes(
    lockfile: &mut types::ZoiLockV2,
    scope: types::Scope,
    changes: &[(types::Scope, Change)],
    problems: &mut Vec<String>
) -> bool {
    let mut any = false;
    for (_, change) in changes.iter().filter(|(s, _)| *s == scope) {
        match change(lockfile) {
            Ok(did) => any |= did,
            Err(e) => problems.push(format!("{e:#}"))
        }
    }
    any
}

/// Writes those of `changes` that are for `scope` to its lockfile (see
/// [`apply_changes`]).
fn write_changes(
    scope: types::Scope,
    changes: &[(types::Scope, Change)],
    problems: &mut Vec<String>
) -> Result<()> {
    if !changes.iter().any(|(s, _)| *s == scope) {
        return Ok(());
    }
    let mut lockfile = read_lockfile(scope)?;
    if apply_changes(&mut lockfile, scope, changes, problems) {
        lockfile.version = "2".to_string();
        write_lockfile(&mut lockfile, scope)?;
    }
    Ok(())
}

/// Makes `change` to the lockfile of `scope`: now, or when the open
/// [`Batch`] ends.
fn change_lockfile(
    scope: types::Scope,
    change: impl Fn(&mut types::ZoiLockV2) -> Result<bool> + Send + 'static
) -> Result<()> {
    let mut pending = lock_pending();
    if pending.open > 0 {
        if !crate::frozen::is_frozen() {
            pending.changes.push((scope, Box::new(change)));
        }
        return Ok(());
    }
    let mut lockfile = read_lockfile(scope)?;
    if change(&mut lockfile)? {
        lockfile.version = "2".to_string();
        write_lockfile(&mut lockfile, scope)?;
    }
    Ok(())
}

/// The key of a package in a lockfile: `@repo/name[:sub]`.
fn package_key(repo: &str, name: &str, sub_package: Option<&str>) -> String {
    let base = format!("@{}/{}", repo.trim(), name.trim());
    match sub_package {
        Some(sub) => format!("{base}:{}", sub.trim()),
        None => base
    }
}

/// The user scope's lockfile, in the user's state directory. Before system
/// packages had their own, it recorded those too.
fn user_lockfile_path() -> Result<PathBuf> {
    Ok(crate::utils::get_user_state_dir()?
        .join("pkgs")
        .join("zoi.lock"))
}

/// Whether `lockfile` was written on `platform`, or on one it covers.
fn is_lock_for(lockfile: &types::ZoiLockV2, platform: &str) -> bool {
    let covers = |recorded: &str| {
        recorded.is_empty()
            || recorded == platform
            || crate::utils::is_platform_compatible(
                platform,
                &[recorded.to_string()]
            )
    };
    lockfile.platform.as_deref().is_none_or(covers)
        && lockfile
            .installed_packages
            .values()
            .all(|package| covers(&package.platform))
}

/// The lockfile of the project in `dir` for this platform: `zoi.lock`, or
/// `zoi.<platform>.lock` when `zoi.lock` was written on another platform,
/// whose lock it stays.
///
/// # Errors
///
/// Returns an error if the platform cannot be determined.
pub fn project_lockfile_path(dir: &Path) -> Result<PathBuf> {
    let shared = dir.join("zoi.lock");
    let platform = crate::utils::get_platform()?;
    // A damaged zoi.lock is reported by whoever reads it.
    let foreign = read_lockfile_at(&shared)
        .ok()
        .flatten()
        .is_some_and(|lockfile| !is_lock_for(&lockfile, &platform));
    Ok(if foreign {
        dir.join(format!("zoi.{platform}.lock"))
    } else {
        shared
    })
}

/// Returns the path to the lockfile for the given scope: `zoi.lock` in the
/// project for project packages, next to the system store
/// (`/var/lib/zoi/pkgs/zoi.lock` on Linux) for system packages, and in the
/// user's state directory for user packages.
fn get_lockfile_path(scope: types::Scope) -> Result<PathBuf> {
    let path = match scope {
        types::Scope::Project => {
            project_lockfile_path(&std::env::current_dir()?)?
        }
        types::Scope::System => crate::utils::get_system_data_dir()
            .join("pkgs")
            .join("zoi.lock"),
        types::Scope::User => user_lockfile_path()?
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(path)
}

/// Reads and parses the lockfile at `path`; `None` when there is none (or
/// it is empty).
fn read_lockfile_at(path: &Path) -> Result<Option<types::ZoiLockV2>> {
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path)?;
    if content.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&content)?))
}

/// Whether the package a lockfile entry records has an active build in the
/// store of `scope`.
fn installed_in(
    scope: types::Scope,
    detail: &types::LockPackageDetailV2
) -> bool {
    let Ok(store_base) = crate::utils::get_store_base_dir(scope) else {
        return false;
    };
    let package_id = crate::utils::generate_package_id(
        &detail.registry,
        &detail.repo,
        &detail.name
    );
    let latest = store_base
        .join(crate::utils::get_package_dir_name(
            &package_id,
            &detail.name
        ))
        .join("latest");
    latest.is_dir()
}

/// Reads and parses the lockfile for the given scope.
///
/// System packages used to be recorded in the user's lockfile. Until the
/// system scope has a lockfile of its own, the entries of the user's that
/// are installed in the system store are read as the system's; the first
/// write moves them over (see [`write_lockfile`]).
fn read_lockfile(scope: types::Scope) -> Result<types::ZoiLockV2> {
    let empty = || types::ZoiLockV2 {
        version: "2".to_string(),
        ..Default::default()
    };
    if let Some(lockfile) = read_lockfile_at(&get_lockfile_path(scope)?)? {
        return Ok(lockfile);
    }
    if scope != types::Scope::System {
        return Ok(empty());
    }
    let Ok(Some(mut legacy)) =
        user_lockfile_path().and_then(|path| read_lockfile_at(&path))
    else {
        return Ok(empty());
    };
    legacy
        .installed_packages
        .retain(|_, detail| installed_in(types::Scope::System, detail));
    Ok(legacy)
}

/// After the system scope's lockfile was first written, drops the entries
/// it took over from the user's lockfile (see [`read_lockfile`]) from the
/// latter, unless the package is installed in the user scope as well.
fn drop_migrated_entries(system: &types::ZoiLockV2) -> Result<()> {
    let path = user_lockfile_path()?;
    let Some(mut user) = read_lockfile_at(&path)? else {
        return Ok(());
    };
    let before = user.installed_packages.len();
    user.installed_packages.retain(|key, detail| {
        !system.installed_packages.contains_key(key)
            || installed_in(types::Scope::User, detail)
    });
    if user.installed_packages.len() != before {
        fs::write(path, serde_json::to_string_pretty(&user)?)?;
    }
    Ok(())
}

/// Persists the state of the Zoi environment into the lockfile (`zoi.lock`).
///
/// Each package is recorded with the hash of its version directory, by which
/// `zoi install` verifies the project's packages.
fn write_lockfile(
    lockfile: &mut types::ZoiLockV2,
    scope: types::Scope
) -> Result<()> {
    if crate::frozen::is_frozen() {
        return Ok(());
    }
    let path = get_lockfile_path(scope)?;

    let first_system_write =
        scope == types::Scope::System && read_lockfile_at(&path)?.is_none();
    let content = serde_json::to_string_pretty(lockfile)?;
    store_lockfile(&path, &content, scope)?;
    if first_system_write && let Err(e) = drop_migrated_entries(lockfile) {
        eprintln!(
            "Warning: could not remove the system packages from the user \
             lockfile: {e}"
        );
    }
    Ok(())
}

/// The hidden helper subcommand that writes the system scope's lockfile as
/// root (see [`write_system_lockfile`]).
pub const WRITE_SYSTEM_LOCKFILE_HELPER: &str = "write-system-lockfile";

/// Writes the lockfile `content` to `path`. The system scope's lockfile,
/// which only root may write, is written as root through `zoi helper
/// write-system-lockfile` and sudo or doas when this process is a user's:
/// a system package's install or removal ran as root in a helper, but its
/// record is kept here. The escalation that helper needed has usually just
/// cached the credentials, so nothing is asked again.
fn store_lockfile(
    path: &Path,
    content: &str,
    scope: types::Scope
) -> Result<()> {
    if crate::utils::system_scope_needs_escalation(scope) {
        return write_system_lockfile_as_root(content);
    }
    fs::write(path, content)?;
    Ok(())
}

/// Runs `zoi helper write-system-lockfile` as root, with `content` in a
/// temporary file, in the same root as this process.
fn write_system_lockfile_as_root(content: &str) -> Result<()> {
    use std::io::Write as _;
    let escalator =
        crate::utils::get_privilege_escalator().ok_or_else(|| {
            anyhow!(
                "the system lockfile needs root, but neither 'sudo' nor \
                 'doas' was found"
            )
        })?;
    let mut input = tempfile::NamedTempFile::new()?;
    input.write_all(content.as_bytes())?;
    input.flush()?;
    let mut cmd = std::process::Command::new(escalator);
    cmd.arg(std::env::current_exe()?);
    if let Some(root) = crate::sysroot::get_sysroot() {
        cmd.arg("--root").arg(root);
    }
    cmd.arg("helper")
        .arg(WRITE_SYSTEM_LOCKFILE_HELPER)
        .arg("--input-json")
        .arg(input.path());
    if crate::screen::status(&mut cmd)?.success() {
        Ok(())
    } else {
        Err(anyhow!(
            "zoi helper {WRITE_SYSTEM_LOCKFILE_HELPER} failed (see above)"
        ))
    }
}

/// Writes `content`, a serialized lockfile, as the system scope's lockfile.
/// `zoi helper write-system-lockfile` runs it as root: the content must be a
/// lockfile, and it goes to the system lockfile's own path, never one the
/// caller names.
///
/// # Errors
///
/// Returns an error if `content` is not a lockfile or cannot be written.
pub fn write_system_lockfile(content: &str) -> Result<()> {
    let _: types::ZoiLockV2 = serde_json::from_str(content)
        .map_err(|e| anyhow!("not a Zoi lockfile: {e}"))?;
    fs::write(get_lockfile_path(types::Scope::System)?, content)?;
    Ok(())
}

/// Records a package installation or update in the lockfile.
///
/// # Errors
///
/// Returns an error if:
/// - The lockfile cannot be read or written.
pub fn record_package(
    pkg: &types::Package,
    reason: &types::InstallReason,
    installed_dependencies: &[String],
    registry_handle: &str,
    repo_type: &str,
    chosen_options: &[String],
    chosen_optionals: &[String],
    sub_package: Option<&str>,
    source_request: &str,
    git_sha: Option<&str>
) -> Result<()> {
    record_package_as(
        pkg,
        reason,
        installed_dependencies,
        registry_handle,
        repo_type,
        chosen_options,
        chosen_optionals,
        sub_package,
        source_request,
        git_sha,
        None
    )
}

/// How a package's source is recorded in a lockfile.
///
/// A package resolved from a registry is recorded by its registry source
/// (`#handle@repo/name[:sub]@version`), never by the path of the recipe in
/// the local copy of the registry: that path is under the user's home
/// directory and means nothing on another machine. A local recipe (registry
/// handle `local`) inside the current directory (the project) is recorded
/// relative to it.
fn lock_source(
    pkg: &types::Package,
    registry_handle: &str,
    sub_package: Option<&str>,
    source_request: &str,
    git_sha: Option<&str>,
    definition_hash: Option<&String>
) -> Option<types::LockPackageSourceV2> {
    if source_request.is_empty() {
        return None;
    }
    let source_path = Path::new(source_request);
    let relative = |path: &Path| {
        let cwd = std::env::current_dir().unwrap_or_default();
        path.strip_prefix(&cwd)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    };
    let (kind, request, path) = if source_request.starts_with("http://")
        || source_request.starts_with("https://")
    {
        ("url", source_request.to_string(), None)
    } else if source_request.starts_with("#git") {
        ("git", source_request.to_string(), None)
    } else if registry_handle != "local" && !registry_handle.is_empty() {
        let version = pkg.version.as_deref().unwrap_or_default();
        let base = format!(
            "#{}@{}/{}",
            registry_handle.trim(),
            pkg.repo.trim(),
            pkg.name.trim()
        );
        let request = match sub_package {
            Some(sub) => format!("{base}:{}@{version}", sub.trim()),
            None => format!("{base}@{version}")
        };
        ("registry", request, None)
    } else if source_path.is_file() {
        let path = relative(source_path);
        ("local", path.clone(), Some(path))
    } else {
        ("registry", source_request.to_string(), None)
    };
    Some(types::LockPackageSourceV2 {
        kind: kind.to_string(),
        url: (kind == "url").then(|| request.clone()),
        request,
        revision: git_sha.map(ToString::to_string),
        path,
        definition_hash: definition_hash.cloned()
    })
}

/// Records a package installation or update in the lockfile, as
/// [`record_package`] does; `built` says whether this install built it from
/// source (`Some(true)`) or installed a pre-built archive (`Some(false)`),
/// which is recorded as its `install_method`. With `None` the method
/// recorded before is kept, or guessed from the package's types.
///
/// # Errors
///
/// Returns an error if:
/// - The lockfile cannot be read or written.
pub fn record_package_as(
    pkg: &types::Package,
    reason: &types::InstallReason,
    installed_dependencies: &[String],
    registry_handle: &str,
    repo_type: &str,
    chosen_options: &[String],
    chosen_optionals: &[String],
    sub_package: Option<&str>,
    source_request: &str,
    git_sha: Option<&str>,
    built: Option<bool>
) -> Result<()> {
    let key = package_key(&pkg.repo, &pkg.name, sub_package);

    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other
    };
    let platform = format!("{os}-{arch}");

    let hash = compute_package_hash(pkg, registry_handle);
    let source_path = Path::new(source_request);
    let definition_hash = source_path
        .is_file()
        .then(|| {
            crate::hash::calculate_file_hash(
                source_path,
                crate::hash::HashAlgorithm::Sha512
            )
        })
        .transpose()?
        .map(|hash| format!("sha512-{hash}"));
    let source = lock_source(
        pkg,
        registry_handle,
        sub_package,
        source_request,
        git_sha,
        definition_hash.as_ref()
    );
    let from_source = built.unwrap_or_else(|| {
        pkg.types.contains(&"source".to_string())
            && !pkg.types.contains(&"pre-compiled".to_string())
    });
    let install_method = if from_source {
        "source".to_string()
    } else {
        "pre-compiled".to_string()
    };

    let detail = types::LockPackageDetailV2 {
        name: pkg.name.clone(),
        sub_package: sub_package.map(ToString::to_string),
        repo: pkg.repo.clone(),
        repo_type: repo_type.to_string(),
        version: pkg.version.clone().unwrap_or_default(),
        epoch: pkg.epoch,
        revision: pkg.revision.clone(),
        registry: registry_handle.to_string(),
        why: match reason {
            types::InstallReason::Direct => "direct".to_string(),
            types::InstallReason::Dependency { .. } => "dependency".to_string()
        },
        description: pkg.description.clone(),
        package_type_install: format!("{:?}", pkg.package_type).to_lowercase(),
        install_method,
        installed_sub_packages: sub_package
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        platform,
        hash,
        dependencies: pkg.dependencies.clone().map(types::to_dependencies_v2),
        source,
        definition_hash,
        resolved_dependencies: installed_dependencies.to_vec(),
        chosen_options: chosen_options.to_vec(),
        chosen_optionals: chosen_optionals.to_vec(),
        git_sha: git_sha.map(ToString::to_string),
        required_by: Vec::new(),
        host_provided: Vec::new()
    };

    let registry_handle = registry_handle.to_string();
    change_lockfile(pkg.scope, move |lockfile| {
        let mut detail = detail.clone();
        if built.is_none()
            && let Some(previous) = lockfile.installed_packages.get(&key)
            && !previous.install_method.is_empty()
        {
            detail.install_method.clone_from(&previous.install_method);
        }
        lockfile.installed_packages.insert(key.clone(), detail);
        if !lockfile.registries.contains_key(&registry_handle)
            && let Some(reg_info) = resolve_registry_info(&registry_handle)
        {
            lockfile
                .registries
                .insert(registry_handle.clone(), reg_info);
        }
        Ok(true)
    })
}

/// Calculates the current SHA-512 directory hash for an installed package
/// version.
///
/// This is used to verify that the files in the store haven't been modified
/// since they were originally staged.
fn compute_package_hash(pkg: &types::Package, registry_handle: &str) -> String {
    let Some(version) = &pkg.version else {
        return String::new();
    };
    let Ok(store_base) = crate::utils::get_store_base_dir(pkg.scope) else {
        return String::new();
    };
    let package_id = crate::utils::generate_package_id(
        registry_handle,
        &pkg.repo,
        &pkg.name
    );
    let package_dir_name =
        crate::utils::get_package_dir_name(&package_id, &pkg.name);
    let version_dir =
        store_base
            .join(&package_dir_name)
            .join(crate::version::file_version(
                pkg.epoch,
                version,
                &pkg.revision
            ));
    if version_dir.exists() {
        format!(
            "sha512-{}",
            crate::hash::calculate_dir_hash(&version_dir).unwrap_or_default()
        )
    } else {
        String::new()
    }
}

/// Resolves the registry information for a given registry handle.
fn resolve_registry_info(
    registry_handle: &str
) -> Option<types::LockRegistryV2> {
    let Ok(config) = crate::config::read_config() else {
        return None;
    };
    let reg = config
        .default_registry
        .as_ref()
        .filter(|r| r.handle == registry_handle)
        .or_else(|| {
            config
                .added_registries
                .iter()
                .find(|r| r.handle == registry_handle)
        })?;

    let db_root = crate::utils::get_db_root().ok()?;
    let reg_path = db_root.join(registry_handle);
    let revision =
        resolve_git_head(&reg_path).unwrap_or_else(|| "unknown".to_string());

    Some(types::LockRegistryV2 {
        url: reg.url.clone(),
        revision
    })
}

/// Resolves the current Git HEAD revision for a repository.
///
/// `.git/HEAD` is the repository's, not Zoi's: only a ref under `refs/`
/// without `..` is followed (a crafted `ref: ../../etc/shadow` would
/// otherwise read any file), and only a commit ID (40 or 64 hex digits) is
/// returned. A packed ref, or anything else, gives `None`.
fn resolve_git_head(repo_path: &Path) -> Option<String> {
    let git_dir = repo_path.join(".git");
    let content = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let content = content.trim();
    let id = match content.strip_prefix("ref: ") {
        Some(ref_path) => {
            let safe = ref_path.starts_with("refs/")
                && Path::new(ref_path)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)));
            if !safe {
                return None;
            }
            fs::read_to_string(git_dir.join(ref_path))
                .ok()?
                .trim()
                .to_string()
        }
        None => content.to_string()
    };
    is_commit_id(&id).then_some(id)
}

/// Whether `id` is a Git commit ID: 40 (SHA-1) or 64 (SHA-256) hex digits.
fn is_commit_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// Updates the installation reason for a package in the lockfile.
///
/// # Errors
///
/// Returns an error if:
/// - The lockfile cannot be read or written.
/// - The package is not found in the lockfile.
pub fn update_package_reason(
    manifest: &types::InstallManifest,
    new_reason: &types::InstallReason
) -> Result<()> {
    let key = package_key(
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref()
    );
    let why = match new_reason {
        types::InstallReason::Direct => "direct",
        types::InstallReason::Dependency { .. } => "dependency"
    };
    change_lockfile(manifest.scope, move |lockfile| {
        let Some(detail) = lockfile.installed_packages.get_mut(&key) else {
            return Err(anyhow!("Package '{key}' not found in record."));
        };
        detail.why = why.to_string();
        Ok(true)
    })
}

/// Records, on the lockfile entry `package_key` (`@repo/name[:sub]`) of
/// `scope`, the dependencies the host system provided for it. Does nothing
/// when the package is not recorded.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read or written.
pub fn record_host_provided(
    scope: types::Scope,
    package_key: &str,
    host_provided: Vec<types::HostProvidedDep>
) -> Result<()> {
    let key = package_key.to_string();
    change_lockfile(scope, move |lockfile| {
        let Some(detail) = lockfile.installed_packages.get_mut(&key) else {
            return Ok(false);
        };
        if detail.host_provided == host_provided {
            return Ok(false);
        }
        detail.host_provided.clone_from(&host_provided);
        Ok(true)
    })
}

/// Removes a package from the lockfile record, unless that is of a build from
/// another registry, which took its place.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read or written.
pub fn remove_package_from_record(
    manifest: &types::InstallManifest
) -> Result<()> {
    let key = package_key(
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref()
    );
    let handle = manifest.registry_handle.clone();
    change_lockfile(manifest.scope, move |lockfile| {
        let is_other =
            lockfile.installed_packages.get(&key).is_some_and(|detail| {
                !detail.registry.is_empty()
                    && !detail.registry.eq_ignore_ascii_case(&handle)
            });
        Ok(!is_other && lockfile.installed_packages.remove(&key).is_some())
    })
}

/// Whether the lockfile records the build `manifest` describes.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read.
pub fn is_recorded(manifest: &types::InstallManifest) -> Result<bool> {
    let key = package_key(
        &manifest.repo,
        &manifest.name,
        manifest.sub_package.as_deref()
    );
    let lockfile = read_recorded(manifest.scope, &lock_pending())?;
    Ok(lockfile.installed_packages.get(&key).is_some_and(|detail| {
        detail.registry == manifest.registry_handle
            && detail.version == manifest.version
            && detail.epoch == manifest.epoch
            && detail.revision == manifest.revision
    }))
}

/// [`read_lockfile`], with the changes that are not written yet.
fn read_recorded(
    scope: types::Scope,
    pending: &Pending
) -> Result<types::ZoiLockV2> {
    let mut lockfile = read_lockfile(scope)?;
    // Changes that fail are reported when they are written.
    apply_changes(&mut lockfile, scope, &pending.changes, &mut Vec::new());
    Ok(lockfile)
}

/// Returns all recorded packages across all scopes.
///
/// # Errors
///
/// Returns an error if reading the lockfile for any scope fails.
pub fn get_recorded_packages() -> Result<Vec<types::LockPackageDetailV2>> {
    let mut all_packages = Vec::new();
    let pending = lock_pending();
    let system = read_recorded(types::Scope::System, &pending).ok();
    if let Ok(user) = read_recorded(types::Scope::User, &pending) {
        // A user lockfile from before system packages had their own may
        // still hold them: they are the system's (read above) unless the
        // package is installed for the user as well.
        all_packages.extend(user.installed_packages.into_iter().filter_map(
            |(key, detail)| {
                let systems = system.as_ref().is_some_and(|system| {
                    system.installed_packages.contains_key(&key)
                });
                (!systems || installed_in(types::Scope::User, &detail))
                    .then_some(detail)
            }
        ));
    }
    if let Some(system) = system {
        all_packages.extend(system.installed_packages.into_values());
    }
    if let Ok(project) = read_recorded(types::Scope::Project, &pending) {
        all_packages.extend(project.installed_packages.into_values());
    }
    Ok(all_packages)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{resolve_git_head, write_system_lockfile};

    /// A repository whose `.git/HEAD` holds `head`, with a branch
    /// `refs/heads/main` at a commit.
    fn repo(head: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        let git = dir.path().join(".git");
        fs::create_dir_all(git.join("refs/heads")).expect("refs");
        fs::write(git.join("HEAD"), head).expect("HEAD");
        fs::write(git.join("refs/heads/main"), format!("{}\n", "a".repeat(40)))
            .expect("branch");
        dir
    }

    #[test]
    fn git_head_follows_branches_and_detached_commits() {
        let branch = repo("ref: refs/heads/main\n");
        assert_eq!(resolve_git_head(branch.path()), Some("a".repeat(40)));
        let detached = repo(&format!("{}\n", "b".repeat(64)));
        assert_eq!(resolve_git_head(detached.path()), Some("b".repeat(64)));
    }

    #[test]
    fn git_head_never_reads_outside_the_refs() {
        let outside = repo("ref: refs/../../../../etc/hostname\n");
        assert_eq!(resolve_git_head(outside.path()), None);
        let absolute = repo("ref: /etc/hostname\n");
        assert_eq!(resolve_git_head(absolute.path()), None);
        let not_an_id = repo("not a commit\n");
        assert_eq!(resolve_git_head(not_an_id.path()), None);
    }

    #[test]
    fn the_root_helper_writes_only_lockfiles() {
        let err = write_system_lockfile("{\"not\": \"a lockfile\"}")
            .expect_err("content that is no lockfile is refused");
        assert!(err.to_string().contains("not a Zoi lockfile"), "{err}");
    }
}
