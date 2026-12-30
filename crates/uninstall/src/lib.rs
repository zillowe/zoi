//! Uninstallation logic for Zoi packages.
//!
//! This crate handles the safe removal of packages, including cleaning up
//! binaries, completion scripts, service units, and dependency management.

#[macro_use]
extern crate zoi_core;

/// Rebuilding the database of installed packages.
pub mod database;
/// Removing what interrupted installs and old versions left in the store.
pub mod leftovers;
/// Decides what a removal takes along and in which order.
pub mod plan;
/// Packages the system cannot do without.
pub mod protected;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::anyhow;
use colored::Colorize;
use mlua::Lua;
use zoi_core::{recorder, types, utils as core_utils};
use zoi_db as db;
use zoi_deps as dependencies;
use zoi_hooks as hooks;
use zoi_resolver::{local, package_dirs, resolve};
use zoi_telemetry as telemetry;

/// Gets the root directory for binaries based on the installation scope.
fn get_bin_root(scope: types::Scope) -> anyhow::Result<PathBuf> {
    match scope {
        types::Scope::User => core_utils::get_user_bin_dir(),
        types::Scope::System => Ok(core_utils::get_system_bin_dir()),
        types::Scope::Project => {
            let current_dir = zoi_core::utils::current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("bin"))
        }
    }
}

/// Stops and disables a package's services before its files are removed
/// (see `zoi_core::service::deactivate`). A failure is a warning: the
/// package is removed either way.
pub fn deactivate_services(
    manifest: &types::InstallManifest,
    version_dir: &std::path::Path
) {
    if manifest.service.is_none() {
        return;
    }
    // Other sub-packages of the same build keep a generated service.
    let own = local::manifest_filename(manifest.sub_package.as_deref());
    let others_remain = fs::read_dir(version_dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name != own
                && name.starts_with("manifest")
                && std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
    });
    if let Err(e) = zoi_core::service::deactivate(manifest, others_remain) {
        eprintln!(
            "Warning: could not remove the service of '{}': {e}",
            manifest.name
        );
    }
}

/// [`deactivate_services`] for a package that another one replaced: the
/// services that one has too stay, as the user left them.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn deactivate_replaced_services(
    manifest: &types::InstallManifest
) -> anyhow::Result<()> {
    let installed = local::get_installed_manifests_in_scope(manifest.scope)?;
    let successors = zoi_resolver::moved::counterparts(manifest, &installed);
    if let Err(e) = zoi_core::service::deactivate_replaced(
        manifest,
        &installed,
        &successors
    ) {
        eprintln!(
            "Warning: could not hand over the service of '{}': {e}",
            manifest.name
        );
    }
    Ok(())
}

/// Returns the package source of a Zoi dependency string, or `None` for
/// dependencies handled by other package managers (or unparsable ones).
///
/// Install manifests record Zoi dependencies as
/// `zoi:#handle@repo/name[:sub]@version`. The generic dependency parser is
/// meant for `manager:package[@version][:description]` and would report
/// `#handle` as the package (and `:sub@version` as a description), so the
/// source is taken verbatim after the `zoi:` prefix instead.
fn zoi_dependency_source(dep_str: &str) -> Option<&str> {
    let dep = dependencies::parse_dependency_string(dep_str).ok()?;
    if dep.manager != "zoi" {
        return None;
    }
    let source = dep_str.strip_prefix("zoi:").unwrap_or(dep_str).trim();
    (!source.is_empty()).then_some(source)
}

/// Finds the installed manifest for the package part of a `zoi:` dependency
/// string (for example `#handle@repo/name:sub@1.2.0`).
///
/// Dependency strings record the version that was installed at the time. If
/// the dependency has since been upgraded, the lookup falls back to matching
/// the package identity without the version. Returns `None` when nothing or
/// more than one package matches.
fn find_dependency_manifest(
    dep_package: &str,
    scope: types::Scope
) -> Option<types::InstallManifest> {
    let mut request = resolve::parse_source_string(dep_package).ok()?;
    if let Ok(mut matches) =
        local::find_installed_manifests_matching(&request, scope)
        && matches.len() == 1
    {
        return matches.pop();
    }
    request.version_spec = None;
    let mut matches = local::find_installed_meeting(&request, scope).ok()?;
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

/// Returns the source string of an installed manifest without its version
/// pin (`#handle@repo/name[:sub]`).
///
/// This is what to pass to [`run`] to remove a package: with its version it
/// means "remove this version", which activates an older stored one if there
/// is any.
#[must_use]
pub fn unversioned_manifest_source(
    manifest: &types::InstallManifest
) -> String {
    match &manifest.sub_package {
        Some(sub) => format!(
            "#{}@{}/{}:{}",
            manifest.registry_handle, manifest.repo, manifest.name, sub
        ),
        None => format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        )
    }
}

/// Removes a package that a transaction installed, as part of rolling that
/// transaction back.
///
/// Unlike a normal uninstall:
/// - Dependents do not block it. The package did not exist before the
///   transaction, so anything depending on it was installed by the same
///   transaction (and is being removed too) or was already broken.
/// - A collection does not uninstall its dependencies; the transaction log
///   lists every package it installed, and rollback removes each one.
/// - It is idempotent: a package that is no longer installed, or now active as
///   another build, counts as already rolled back. Re-running an incomplete
///   rollback therefore converges instead of failing again.
///
/// # Errors
///
/// Returns an error if this build of the package is still installed and
/// cannot be removed.
pub fn rollback_install(
    manifest: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    let request =
        resolve::parse_source_string(&unversioned_manifest_source(manifest))?;
    let Ok((active, _)) = find_active_manifest(&request, Some(manifest.scope))
    else {
        return Ok(());
    };
    if manifest_full_version(&active) != manifest_full_version(manifest)
        || active.sub_package != manifest.sub_package
    {
        return Ok(());
    }

    // The package that takes its place has the last word: the one it replaced,
    // which is back, or the one that replaces it.
    let removal = if has_counterpart(manifest)? {
        Removal::Replaced
    } else {
        Removal::Uninstall
    };
    remove_as(manifest, removal, true, quiet).map(|_| ())
}

/// Whether a package that `manifest` replaces, or one that replaces it, is
/// installed in its scope: another one, or the same from another registry.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn has_counterpart(manifest: &types::InstallManifest) -> anyhow::Result<bool> {
    use zoi_resolver::moved::is_replaced_by;

    Ok(local::installed_in_scope(manifest.scope)?
        .iter()
        .any(|other| {
            local::is_from_another_registry(other, manifest)
                || (!plan::same_package(other, manifest)
                    && (is_replaced_by(other, manifest)
                        || is_replaced_by(manifest, other)))
        }))
}

/// The installed build of the package `manifest` describes (the same
/// sub-package, in the same scope), whatever its version.
#[must_use]
pub fn installed_build(
    manifest: &types::InstallManifest
) -> Option<types::InstallManifest> {
    let request =
        resolve::parse_source_string(&unversioned_manifest_source(manifest))
            .ok()?;
    find_active_manifest(&request, Some(manifest.scope))
        .ok()
        .map(|(active, _)| active)
        .filter(|active| active.sub_package == manifest.sub_package)
}

/// Whether two manifests are of the same build: epoch, version and
/// revision.
#[must_use]
pub fn same_build(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    manifest_full_version(a) == manifest_full_version(b)
}

/// Replaces the installed build `current` with the build stored as
/// `version`, to undo an upgrade. Packages that depend on it do not block
/// it: the package stays installed.
///
/// # Errors
///
/// Returns an error if `version` is not in the store or `current` cannot be
/// removed.
pub fn replace_with_stored(
    current: &types::InstallManifest,
    version: &str,
    quiet: bool
) -> anyhow::Result<()> {
    let package_dir = local::get_package_dir(
        current.scope,
        &current.registry_handle,
        &current.repo,
        &current.name
    )?;
    let target =
        activation_target(&package_dir, current, Some(version), false)?;
    if core_utils::system_scope_needs_escalation(current.scope) {
        let removal = Removal::Uninstall;
        remove_escalated(current, Some(version), removal, true, quiet)?;
    } else {
        let removal = Removal::Uninstall;
        remove_installed(current, Some(version), removal, true, quiet)?;
    }
    if let Some((version, stored)) = target {
        record_activated_version(current.scope, &version, &stored, quiet);
    }
    Ok(())
}

/// Whether to print what is done to a package: not when `quiet`, and not where
/// a live line shows it.
fn tells(quiet: bool) -> bool {
    !quiet && !zoi_core::screen::is_condensed()
}

/// Runs `zoi helper <subcommand> --input-json <file>` as root through sudo or
/// doas, with `input` in the file, in the same root as this process.
///
/// # Errors
///
/// Returns an error if there is no escalator, the file cannot be written, or
/// the helper fails (it printed why).
pub fn run_helper_as_root(subcommand: &str, input: &str) -> anyhow::Result<()> {
    let mut cmd = zoi_core::process::root_helper(subcommand)?;
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(input.as_bytes())?;
    cmd.arg("--input-json").arg(temp_file.path());
    if zoi_core::process::helper_succeeded(zoi_core::screen::status(&mut cmd)?)
    {
        Ok(())
    } else {
        Err(anyhow!("zoi helper {subcommand} failed (see above)"))
    }
}

/// Removes what is left of `replaced` after another build of the package,
/// `by`, was installed over it: its links on the packages it depended on and
/// its store directory. Changed configuration files in that directory are
/// saved first, as an uninstall does.
///
/// # Errors
///
/// Returns an error if the configuration cannot be saved or the directory
/// cannot be removed.
pub fn finish_replacement(
    replaced: &types::InstallManifest,
    by: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    // Two revisions of one version share their link, which `by` needs.
    if !local::installed_manifest_source(replaced)
        .eq_ignore_ascii_case(&local::installed_manifest_source(by))
    {
        unlink_from_dependencies(replaced, quiet);
    }
    let version = replaced.store_version();
    if version == by.store_version() {
        return Ok(());
    }
    let package_dir = local::get_package_dir(
        replaced.scope,
        &replaced.registry_handle,
        &replaced.repo,
        &replaced.name
    )?;
    let version_dir = package_dir.join(&version);
    let sub_package = replaced.sub_package.as_deref();
    if local::find_store_manifest(&version_dir, sub_package).is_none() {
        return Ok(());
    }
    // Files outside the store belong to `by` now.
    let store_base = local::get_store_base_dir(replaced.scope).ok();
    let in_store = types::InstallManifest {
        backup: replaced.backup.as_ref().map(|files| {
            files
                .iter()
                .filter(|file| !is_outside_store(file, store_base.as_deref()))
                .cloned()
                .collect()
        }),
        ..replaced.clone()
    };
    save_changed_backups(
        &in_store,
        &package_dir,
        &version_dir,
        &OtherFiles::default(),
        Removal::Uninstall,
        quiet
    )?;
    remove_stored_version_dir(&package_dir, &version, sub_package, quiet)?;
    Ok(())
}

/// Finds the active installed manifest, ignoring any version pin in the
/// request.
///
/// Installed manifests are only indexed under `latest/`, so a request like
/// `package@1.2.0` must first resolve the package identity (name, repo,
/// handle, sub-package, scope) without the version, then decide which stored
/// version the pin refers to.
fn find_active_manifest(
    request: &resolve::PackageRequest,
    scope_override: Option<types::Scope>
) -> anyhow::Result<(types::InstallManifest, types::Scope)> {
    let mut unversioned = resolve::PackageRequest {
        handle: request.handle.clone(),
        repo: request.repo.clone(),
        name: request.name.clone(),
        sub_package: request.sub_package.clone(),
        version_spec: None
    };
    let _ = &mut unversioned;
    find_installed_manifest(&unversioned, scope_override)
}

/// Lists every stored version of a package that has a manifest for the given
/// sub-package.
///
/// Returns `(store directory, manifest)` pairs sorted oldest build first
/// (epoch, version, revision).
fn list_stored_version_manifests(
    package_dir: &std::path::Path,
    sub_package: Option<&str>
) -> Vec<(String, types::InstallManifest)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(package_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "latest" || name == "dependents" || name.starts_with('.') {
            continue;
        }
        let version_dir = entry.path();
        if !version_dir.is_dir() {
            continue;
        }
        let manifest_path =
            local::find_store_manifest(&version_dir, sub_package);
        let Some(manifest_path) = manifest_path else {
            continue;
        };
        if let Ok(manifest) = local::read_store_manifest(&manifest_path)
            && manifest.sub_package.as_deref() == sub_package
        {
            out.push((name, manifest));
        }
    }
    out.sort_by(|a, b| {
        manifest_full_version(&a.1)
            .cmp(&manifest_full_version(&b.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Searches every store directory for a specific stored version.
///
/// Used when the `latest` link is missing but a versioned uninstall was
/// requested. Returns the stored manifest and its scope.
///
/// This is also used by the CLI to resolve `zoi uninstall package@1.2.0`
/// when `1.2.0` is no longer the active version.
pub fn find_stored_version_anywhere(
    request: &resolve::PackageRequest,
    scope_override: Option<types::Scope>
) -> Option<(types::InstallManifest, types::Scope)> {
    let version = request.version_spec.as_deref()?;
    let scopes = if let Some(scope) = scope_override {
        vec![scope]
    } else {
        vec![
            types::Scope::Project,
            types::Scope::User,
            types::Scope::System,
        ]
    };
    for scope in scopes {
        let Ok(store_root) = local::get_store_base_dir(scope) else {
            continue;
        };
        if !store_root.exists() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&store_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let package_dir = entry.path();
            if !package_dir.is_dir() {
                continue;
            }
            let stored = list_stored_version_manifests(
                &package_dir,
                request.sub_package.as_deref()
            );
            if let Some((_, manifest)) = find_stored_version(&stored, version) {
                if !manifest.name.eq_ignore_ascii_case(&request.name) {
                    continue;
                }
                if request.handle.as_ref().is_some_and(|handle| {
                    !manifest.registry_handle.eq_ignore_ascii_case(handle)
                }) {
                    continue;
                }
                if request.repo.as_ref().is_some_and(|repo| {
                    !manifest.repo.eq_ignore_ascii_case(repo)
                }) {
                    continue;
                }
                return Some((manifest.clone(), scope));
            }
        }
    }
    None
}

/// The full version (epoch, version, revision) a stored manifest records.
fn manifest_full_version(
    manifest: &types::InstallManifest
) -> zoi_core::version::FullVersion<'_> {
    zoi_core::version::FullVersion::new(
        manifest.epoch,
        &manifest.version,
        &manifest.revision
    )
}

/// Finds the stored build a user named: by its store directory, the full
/// version (`1.2.3-2`, `1_1.2.3-2`), or else by the plain version
/// (`1.2.3`), which picks the newest stored revision of that version.
/// `stored` is sorted oldest first.
fn find_stored_version<'a>(
    stored: &'a [(String, types::InstallManifest)],
    wanted: &str
) -> Option<&'a (String, types::InstallManifest)> {
    stored
        .iter()
        .find(|(dir, _)| dir == wanted)
        .or_else(|| stored.iter().rev().find(|(_, m)| m.version == wanted))
}

/// Removes a non-active stored version without touching the active install
/// (shims, database, lockfile): its whole directory, or only the files of
/// `sub_package` while another sub-package of the build uses it.
fn remove_stored_version_dir(
    package_dir: &std::path::Path,
    version: &str,
    sub_package: Option<&str>,
    quiet: bool
) -> anyhow::Result<types::InstallManifest> {
    let version_dir = package_dir.join(version);
    let manifest_path = local::find_store_manifest(&version_dir, sub_package)
        .ok_or_else(|| {
        anyhow!(
            "Version '{version}' has no install manifest in {}",
            version_dir.display()
        )
    })?;
    let manifest = local::read_store_manifest(&manifest_path)?;
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    if !has_store_manifests(&version_dir) {
        fs::remove_dir_all(&version_dir)?;
        return Ok(manifest);
    }
    remove_store_files(&manifest, &version_dir);
    if tells(quiet) {
        println!(
            "Keeping {}: other sub-packages use it.",
            version_dir.display()
        );
    }
    Ok(manifest)
}

/// Removes the files `manifest` installed into `version_dir`, except those
/// another sub-package with a manifest there also installed. Its own
/// manifest is gone already. Nothing is removed when a manifest there cannot
/// be read, as its files are not known then.
fn remove_store_files(
    manifest: &types::InstallManifest,
    version_dir: &std::path::Path
) {
    let mut shared: HashSet<String> = HashSet::new();
    for path in store_manifest_paths(version_dir) {
        let Ok(other) = local::read_store_manifest(&path) else {
            return;
        };
        shared.extend(other.installed_files);
    }
    for file in &manifest.installed_files {
        if !file.starts_with("${pkgstore}/") || shared.contains(file) {
            continue;
        }
        let Ok(path) =
            core_utils::expand_placeholders(file, version_dir, manifest.scope)
        else {
            continue;
        };
        let path = PathBuf::from(path);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            let _ = fs::remove_dir(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
        for dir in path.ancestors().skip(1) {
            // Fails on a directory that is not empty, which ends the walk.
            if dir == version_dir
                || !dir.starts_with(version_dir)
                || fs::remove_dir(dir).is_err()
            {
                break;
            }
        }
    }
}

/// Loads the richest package definition available for a stored manifest.
///
/// Prefers the `package.pkg.lua` snapshot stored next to the manifest so the
/// database and lockfile keep full metadata (bins, description, tags);
/// falls back to the manifest-derived blueprint.
fn load_stored_package(
    version_dir: &std::path::Path,
    manifest: &types::InstallManifest
) -> types::Package {
    let stored_source = version_dir.join("package.pkg.lua");
    if stored_source.exists()
        && let Some(path_str) = stored_source.to_str()
        && let Ok(mut pkg) = zoi_lua::parser::parse_lua_package(
            path_str,
            Some(&manifest.version),
            Some(manifest.scope),
            true
        )
    {
        pkg.repo.clone_from(&manifest.repo);
        pkg.scope = manifest.scope;
        pkg.registry_handle = Some(manifest.registry_handle.clone());
        pkg.sub_package.clone_from(&manifest.sub_package);
        return pkg;
    }
    let mut pkg = manifest.clone().into_package();
    pkg.description.clone_from(&manifest.description);
    pkg.registry_handle = Some(manifest.registry_handle.clone());
    pkg
}

/// The sub-packages the split package of `manifest` installs when none is
/// named (`main_subs`), from the recipe kept with the install.
fn main_subs(manifest: &types::InstallManifest) -> Vec<String> {
    local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    )
    .ok()
    .and_then(|dir| load_stored_package(&dir, manifest).main_subs)
    .unwrap_or_default()
}

/// Re-creates binary shims for a stored manifest being re-activated: its
/// `bins`, as install links them. A file in the way that is not a shim (a
/// program another package put there) is left alone.
fn restore_version_shims(
    manifest: &types::InstallManifest,
    scope: types::Scope,
    quiet: bool
) {
    let Some(bins) = manifest.bins.as_ref().filter(|b| !b.is_empty()) else {
        return;
    };
    let Ok(bin_root) = get_bin_root(scope) else {
        return;
    };
    if let Err(e) = fs::create_dir_all(&bin_root) {
        if !quiet {
            eprintln!(
                "{} could not create bin dir {}: {}",
                "Warning:".yellow(),
                bin_root.display(),
                e
            );
        }
        return;
    }
    let Ok(zoi_exe) = core_utils::shim_target() else {
        return;
    };
    for bin in bins {
        let link_path = bin_root.join(bin);
        // A system package's program in /usr/bin is never replaced.
        if core_utils::shim_would_replace_a_file(&link_path) {
            continue;
        }
        if let Err(e) = core_utils::symlink_file(&zoi_exe, &link_path) {
            if !quiet {
                eprintln!(
                    "{} failed to restore shim for {bin}: {}",
                    "Warning:".yellow(),
                    e
                );
            }
        } else if tells(quiet) {
            println!("Restored shim for {}...", bin.cyan());
        }
    }
}

/// The completion files a manifest's package staged in its store, as
/// `(shell, file name)`: the `${pkgstore}/shell/<shell>/<file>` entries of
/// its installed files (from `zshell()`), and the recipe's `completions`.
/// Only this (sub-)package's own files: a split package's version directory
/// holds every installed sub-package's. A package that is not split owns
/// everything under `<version_dir>/shell/` too, which covers manifests that
/// do not list those files.
fn staged_completions(
    manifest: &types::InstallManifest,
    version_dir: Option<&std::path::Path>
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = manifest
        .installed_files
        .iter()
        .filter_map(|f| f.strip_prefix("${pkgstore}/shell/"))
        .filter_map(|rest| rest.split_once('/'))
        .filter(|(_, file)| !file.contains('/'))
        .map(|(shell, file)| (shell.to_string(), file.to_string()))
        .collect();
    let mut add = |entry: (String, String)| {
        if !out.contains(&entry) {
            out.push(entry);
        }
    };
    for completion in manifest.completions.iter().flatten() {
        add((completion.shell.clone(), completion.filename.clone()));
    }
    if manifest.sub_package.is_none()
        && let Some(version_dir) = version_dir
        && let Ok(shells) = fs::read_dir(version_dir.join("shell"))
    {
        for shell in shells.flatten() {
            let shell_name = shell.file_name().to_string_lossy().to_string();
            for file in
                fs::read_dir(shell.path()).into_iter().flatten().flatten()
            {
                if file.file_type().is_ok_and(|t| t.is_file()) {
                    add((
                        shell_name.clone(),
                        file.file_name().to_string_lossy().to_string()
                    ));
                }
            }
        }
    }
    out
}

/// Removes the completion links of a manifest's own completion files (see
/// [`staged_completions`]) that point into `version_dir` from the shells'
/// directories. Links of other sub-packages and other
/// packages stay. Links recorded in the manifest's installed files are also
/// removed with them, after an ownership check.
///
/// # Errors
///
/// Returns an error if a completion directory cannot be determined or a
/// link cannot be removed.
fn remove_completion_links(
    manifest: &types::InstallManifest,
    version_dir: &std::path::Path,
    quiet: bool
) -> anyhow::Result<()> {
    let scope = manifest.scope;
    let points_here = |path: &std::path::Path| {
        fs::read_link(path).is_ok_and(|target| target.starts_with(version_dir))
    };
    for (shell, file) in staged_completions(manifest, Some(version_dir)) {
        let link = core_utils::get_completions_dir(scope, &shell)?.join(&file);
        if !points_here(&link) {
            continue;
        }
        if tells(quiet) {
            println!(
                "Removing {} completion {}...",
                shell.cyan(),
                link.display()
            );
        }
        fs::remove_file(&link)?;
    }
    Ok(())
}

/// Links the completions a stored manifest's package staged in its store
/// (see [`staged_completions`]) into the shells' directories again, as
/// install does, when its version is re-activated. A file in the way that
/// is not a link into this package's store is left alone, with a warning.
fn restore_version_completions(
    manifest: &types::InstallManifest,
    version_dir: &std::path::Path,
    scope: types::Scope,
    quiet: bool
) {
    let package_dir = version_dir.parent().unwrap_or(version_dir);
    for (shell, file) in staged_completions(manifest, Some(version_dir)) {
        let store_path = version_dir.join("shell").join(&shell).join(&file);
        if !store_path.is_file() {
            if !quiet {
                eprintln!(
                    "{} completion source for {} not found in store, skipping.",
                    "Warning:".yellow(),
                    file.cyan()
                );
            }
            continue;
        }
        let Ok(root) = core_utils::get_completions_dir(scope, &shell) else {
            continue;
        };
        if core_utils::validate_path_component(&file).is_err() {
            continue;
        }
        let link_path = root.join(&file);
        let ours = match fs::read_link(&link_path) {
            Ok(target) => target.starts_with(package_dir),
            Err(_) => fs::symlink_metadata(&link_path).is_err()
        };
        if !ours {
            if !quiet {
                eprintln!(
                    "{} not restoring {shell} completion {}: another file is \
                     in the way.",
                    "Warning:".yellow(),
                    link_path.display()
                );
            }
            continue;
        }
        let linked = fs::create_dir_all(&root)
            .map_err(|e| anyhow!(e.to_string()))
            .and_then(|()| {
                core_utils::symlink_file(&store_path, &link_path)
                    .map_err(|e| anyhow!(e.to_string()))
            });
        if let Err(e) = linked
            && !quiet
        {
            eprintln!(
                "{} failed to restore completion {}: {}",
                "Warning:".yellow(),
                file.cyan(),
                e
            );
        }
    }
}

/// Activates a previously stored version after its newer version was
/// uninstalled: [`activate_stored_files`], then
/// [`record_activated_version`].
fn activate_stored_version(
    package_dir: &std::path::Path,
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    activate_stored_files(package_dir, scope, version, manifest, quiet)?;
    record_activated_version(scope, version, manifest, quiet);
    Ok(())
}

/// Makes a stored version the active one on disk. This mirrors `rollback`:
/// it only uses what is already in the store and never downloads or
/// reinstalls from a registry. It re-points `latest`, rewrites the manifest,
/// restores shims and completions, and re-registers the version as a
/// dependent of its dependencies.
fn activate_stored_files(
    package_dir: &std::path::Path,
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    let version_dir = package_dir.join(version);
    // Re-point `latest` at the previous version (same helper installs use).
    if let Err(e) = core_utils::link_latest(package_dir, version) {
        return Err(anyhow!(
            "Failed to point 'latest' at version '{version}': {e}"
        ));
    }
    // Persist through the canonical writer as well so that the index and
    // `latest` stay consistent with installs.
    if let Err(e) = local::write_manifest(manifest)
        && !quiet
    {
        eprintln!(
            "{} failed to rewrite manifest for version '{version}': {}",
            "Warning:".yellow(),
            e
        );
    }
    restore_version_shims(manifest, scope, quiet);
    restore_version_completions(manifest, &version_dir, scope, quiet);

    // Re-register this version as a dependent of its Zoi dependencies; the
    // links of the version that was just removed were dropped with it.
    let parent_id = local::installed_manifest_source(manifest);
    for dep_str in &manifest.installed_dependencies {
        let Some(dep_source) = zoi_dependency_source(dep_str) else {
            continue;
        };
        let Some(dep_manifest) = find_dependency_manifest(dep_source, scope)
        else {
            if !quiet {
                eprintln!(
                    "{} dependency {} of version '{version}' is not installed.",
                    "Warning:".yellow(),
                    dep_source.cyan()
                );
            }
            continue;
        };
        if let Err(e) = local::get_package_dir(
            dep_manifest.scope,
            &dep_manifest.registry_handle,
            &dep_manifest.repo,
            &dep_manifest.name
        )
        .and_then(|dep_dir| local::add_dependent(&dep_dir, &parent_id))
            && !quiet
        {
            eprintln!(
                "{} failed to record dependent link for {}: {}",
                "Warning:".yellow(),
                dep_source,
                e
            );
        }
    }

    Ok(())
}

/// Records an activated stored version and its files in this user's
/// database, and returns its package definition.
fn index_activated_version(
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest
) -> types::Package {
    let version_dir = local::get_package_dir(
        scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )
    .map(|dir| dir.join(version))
    .unwrap_or_default();
    let pkg = load_stored_package(&version_dir, manifest);
    if let Ok(conn) = db::open_connection("local") {
        let _ = db::record_installed_package(
            &conn,
            &pkg,
            &manifest.registry_handle,
            scope,
            manifest.sub_package.as_deref(),
            &manifest.reason,
            &manifest.installed_files
        );
    }
    pkg
}

/// Records `version` of a package, which is in the store, in the database
/// and the lockfile. `source` is where it came from, empty when that is not
/// known.
fn record_build(
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest,
    source: &str
) -> anyhow::Result<()> {
    let pkg = index_activated_version(scope, version, manifest);
    recorder::record_package(
        &pkg,
        &manifest.reason,
        &manifest.installed_dependencies,
        &manifest.registry_handle,
        &manifest.repo_type,
        &manifest.chosen_options,
        &manifest.chosen_optionals,
        manifest.sub_package.as_deref(),
        source,
        None
    )
}

/// Records an installed package in the database and the lockfile, from its
/// manifest: for one whose install ended before it was recorded.
///
/// # Errors
///
/// Returns an error if the lockfile cannot be read or written.
pub fn record_installed(
    manifest: &types::InstallManifest
) -> anyhow::Result<()> {
    let source = if manifest.registry_handle == "local" {
        String::new()
    } else {
        local::installed_manifest_source(manifest)
    };
    record_build(manifest.scope, &manifest.store_version(), manifest, &source)
}

/// Records an activated stored version (see [`activate_stored_files`]) in
/// the database and the lockfile, so it becomes the recorded install.
fn record_activated_version(
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest,
    quiet: bool
) {
    if let Err(e) = record_build(scope, version, manifest, "")
        && !quiet
    {
        eprintln!(
            "{} failed to record rolled-back version '{version}': {}",
            "Warning:".yellow(),
            e
        );
    }
    if !quiet {
        println!(
            "{} Activated previous version {} from the store.",
            "::".bold().green(),
            version.green()
        );
    }
}

/// Re-activates a version of a package that is still present in the store.
///
/// Points `latest` at the version, rewrites its manifest, restores shims,
/// completions and dependent links, and updates the database row, file index
/// and lockfile. Nothing is downloaded. Files the version installed outside
/// the store (`${usrroot}`, `${usrhome}`, `${applications}`, absolute paths)
/// are not kept in the store and are therefore not restored; check
/// [`files_outside_store`] first.
///
/// # Errors
///
/// Returns an error if the package directory cannot be determined or the
/// `latest` link cannot be re-pointed.
pub fn activate_stored_manifest(
    manifest: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    let package_dir = local::get_package_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )?;
    activate_stored_version(
        &package_dir,
        manifest.scope,
        &manifest.store_version(),
        manifest,
        quiet
    )
}

/// Returns the manifest entries that live outside the Zoi store.
///
/// `${pkgstore}/...` entries (and relative entries) are inside the store.
/// `${usrroot}`, `${usrhome}` and `${applications}` entries, and absolute
/// paths that are not under the scope's store directory, are outside it.
/// The store keeps no copy of those files, so a version that installed any
/// cannot be re-activated from the store alone.
pub fn files_outside_store(manifest: &types::InstallManifest) -> Vec<String> {
    let store_base = local::get_store_base_dir(manifest.scope).ok();
    // Completion links point into the store and are linked again when the
    // version is activated.
    let completion_links: Vec<PathBuf> = staged_completions(manifest, None)
        .into_iter()
        .filter_map(|(shell, file)| {
            core_utils::get_completions_dir(manifest.scope, &shell)
                .ok()
                .map(|dir| dir.join(file))
        })
        .collect();
    manifest
        .installed_files
        .iter()
        .filter(|file| is_outside_store(file, store_base.as_deref()))
        .filter(|file| {
            core_utils::expand_placeholders(
                file,
                std::path::Path::new(""),
                manifest.scope
            )
            .is_ok_and(|path| !completion_links.contains(&PathBuf::from(path)))
        })
        .cloned()
        .collect()
}

/// Why the build `manifest` describes cannot be activated from the store
/// alone, or `None` if it can: it installed files outside the store, some of
/// its files are gone, or a package it needs is not installed any more.
#[must_use]
pub fn why_not_activatable(
    manifest: &types::InstallManifest
) -> Option<String> {
    let outside = files_outside_store(manifest).len();
    if outside > 0 {
        return Some(format!(
            "it installed {outside} file(s) outside the package store, which \
             keeps no copy of them"
        ));
    }
    let Ok(version_dir) = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    ) else {
        return Some("its store directory is unknown".to_string());
    };
    let gone = manifest
        .installed_files
        .iter()
        .filter(|file| file.starts_with("${pkgstore}/"))
        .filter(|file| {
            !core_utils::expand_placeholders(file, &version_dir, manifest.scope)
                .is_ok_and(|path| fs::symlink_metadata(path).is_ok())
        })
        .count();
    if gone > 0 {
        return Some(format!("{gone} of its files are missing in the store"));
    }
    let needed: Vec<&str> = manifest
        .installed_dependencies
        .iter()
        .filter_map(|dep| zoi_dependency_source(dep))
        .filter(|dep| find_dependency_manifest(dep, manifest.scope).is_none())
        .collect();
    (!needed.is_empty()).then(|| {
        format!("it needs {}, not installed any more", needed.join(", "))
    })
}

/// Returns whether a single manifest file entry lives outside the store.
fn is_outside_store(file: &str, store_base: Option<&std::path::Path>) -> bool {
    if file.starts_with("${pkgstore}") {
        return false;
    }
    if ["${usrroot}", "${usrhome}", "${applications}"]
        .iter()
        .any(|placeholder| file.starts_with(placeholder))
    {
        return true;
    }
    let path = std::path::Path::new(file);
    if path.is_absolute() {
        return store_base.is_none_or(|base| !path.starts_with(base));
    }
    false
}

/// Rolls the active version of a package back to an older version that is
/// still kept in the store.
///
/// The active version is removed through the regular uninstall path (hooks,
/// `uninstall()` script, files, shims, completions and its dependent links),
/// except that the package's own dependents do not block the operation
/// because the package stays installed. `target_version` is then activated
/// (see [`activate_stored_manifest`]): `latest`, shims, completions,
/// dependent links, database row, file index and lockfile all move to it.
///
/// Nothing is changed when the rollback cannot be completed from the store:
/// the call fails up front if `target_version` has no manifest in the store,
/// if it installed files outside the store (they cannot be restored and the
/// paths may be shared with the active version), or if a system package is
/// rolled back without root privileges.
///
/// # Errors
///
/// Returns an error if a pre-flight check fails or the uninstall/activation
/// fails.
pub fn rollback_to_stored_version(
    current: &types::InstallManifest,
    target_version: &str,
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    let scope = current.scope;
    let package_dir = local::get_package_dir(
        scope,
        &current.registry_handle,
        &current.repo,
        &current.name
    )?;
    let stored = list_stored_version_manifests(
        &package_dir,
        current.sub_package.as_deref()
    );
    let Some((target_dir, target)) =
        find_stored_version(&stored, target_version)
    else {
        return Err(anyhow!(
            "Version '{target_version}' of '{}' is not in the store.",
            current.name
        ));
    };
    if *target_dir == current.store_version() {
        return Err(anyhow!(
            "Version '{target_version}' of '{}' is already active.",
            current.name
        ));
    }
    let target_version = target_dir.as_str();

    let outside = files_outside_store(target);
    if !outside.is_empty() {
        let preview: Vec<&str> =
            outside.iter().take(5).map(String::as_str).collect();
        let more = outside.len().saturating_sub(preview.len());
        return Err(anyhow!(
            "Cannot roll back '{}' to {target_version} from the store: that \
             version installed {} file(s) outside the Zoi store ({}{}), which \
             the store does not keep a copy of. Nothing was changed. Install \
             it explicitly instead, e.g. `zoi install {}`.",
            current.name,
            outside.len(),
            preview.join(", "),
            if more > 0 {
                format!(", and {more} more")
            } else {
                String::new()
            },
            local::installed_manifest_source(target)
        ));
    }

    if core_utils::system_scope_needs_escalation(scope) {
        return Err(anyhow!(
            "Rolling back the system package '{}' requires root privileges. \
             Re-run the command with sudo or doas.",
            current.name
        ));
    }

    run_with_options(
        &local::installed_manifest_source(current),
        Some(scope),
        yes,
        quiet,
        false,
        &RunOptions {
            planned: true,
            activate_version: Some(target_version),
            ..RunOptions::default()
        }
    )?;
    Ok(())
}

/// Removes a package that another package now replaces (it was moved,
/// renamed or merged; see `zoi_resolver::moved`).
///
/// Its dependents do not block it: the caller has handed them to the
/// replacing package. Files the replacing package installed over it are
/// kept, as files another package owns always are.
///
/// # Errors
///
/// Returns an error if the package cannot be removed.
pub fn remove_replaced(
    manifest: &types::InstallManifest,
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    remove_as(manifest, Removal::Replaced, yes, quiet).map(|_| ())
}

/// Removes what is left of the package `whole`, installed in one piece before
/// it was split, once its last sub-package is gone: the files none of them had,
/// its builds in the store and its records. The sub-packages ran the hooks for
/// a removal, so they do not run again, and a changed configuration file stays
/// where it is.
///
/// # Errors
///
/// Returns an error if it cannot be removed.
pub fn remove_rest_of(
    whole: &types::InstallManifest,
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    if core_utils::system_scope_needs_escalation(whole.scope) {
        remove_escalated(whole, None, Removal::Replaced, yes, quiet)?;
    } else {
        remove_installed(whole, None, Removal::Replaced, yes, quiet)?;
    }
    recorder::remove_package_from_record(whole)?;
    let conn = db::open_connection("local")?;
    db::delete_package(
        &conn,
        &whole.name,
        None,
        &whole.repo,
        Some(whole.scope),
        Some(&whole.registry_handle)
    )?;
    Ok(())
}

/// Why a package is removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// It is not wanted any more.
    #[default]
    Uninstall,
    /// Another package has taken its place and is installed already. As in an
    /// upgrade, its hooks for a removal and its `uninstall()` do not run and
    /// the services both have stay: they would undo what the new package set
    /// up. Changed configuration files stay where they are.
    Replaced
}

/// Internal knobs for [`run_with_options`].
#[derive(Debug, Default)]
struct RunOptions<'a> {
    /// The caller has worked out what goes and what stays: do not refuse
    /// when other packages depend on this one, and remove nothing but it.
    /// Used by rollback, where the package stays installed or never was.
    planned: bool,
    /// Why it is removed.
    removal: Removal,
    /// After removing the active version, activate exactly this stored
    /// version instead of the newest remaining one. Fails if it is missing.
    activate_version: Option<&'a str>
}

/// Finds an installed manifest matching the given package request.
fn find_installed_manifest(
    request: &resolve::PackageRequest,
    scope_override: Option<types::Scope>
) -> anyhow::Result<(types::InstallManifest, types::Scope)> {
    let scopes = if let Some(scope) = scope_override {
        vec![scope]
    } else {
        vec![
            types::Scope::Project,
            types::Scope::User,
            types::Scope::System,
        ]
    };

    for scope in scopes {
        let mut matches =
            local::find_installed_manifests_matching(request, scope)?;
        match matches.len() {
            0 => {}
            1 => return Ok((matches.remove(0), scope)),
            _ => {
                return Err(anyhow!(
                    "Package '{}' is ambiguous in {} scope. Use an explicit \
                     source like '#handle@repo/name[:sub]@version'.",
                    request.name,
                    scope
                ));
            }
        }
    }

    if scope_override.is_some() {
        Err(anyhow!(
            "Package '{}' is not installed in the specified scope.",
            request.name
        ))
    } else {
        Err(anyhow!(
            "Package '{}' is not installed by Zoi.",
            request.name
        ))
    }
}

/// Package definition loaded for an installed manifest.
struct LoadedPackage {
    /// The package definition.
    pkg: types::Package,
    /// Lua source of the definition, if one could be found.
    lua_path: Option<PathBuf>,
    /// Whether `lua_path` is the `package.pkg.lua` snapshot kept in the
    /// version directory (as opposed to a registry fallback).
    from_store: bool
}

/// The definition of the installed package `manifest` describes: the one kept
/// in the store, else the registry's, else what the manifest says.
///
/// # Errors
///
/// Returns an error if the one in the store cannot be read.
pub fn installed_definition(
    manifest: &types::InstallManifest
) -> anyhow::Result<types::Package> {
    Ok(load_installed_package(manifest, true, true)?.pkg)
}

/// Loads an installed package definition and its Lua source path from a
/// manifest.
///
/// Prefers the `package.pkg.lua` snapshot in the store. If it is missing,
/// the definition is resolved from the registry; if that fails too, the
/// manifest itself is used so the package can still be removed (without
/// running its `uninstall()` script).
fn load_installed_package(
    manifest: &types::InstallManifest,
    yes: bool,
    quiet: bool
) -> anyhow::Result<LoadedPackage> {
    let installed_source_path = local::get_package_source_path(manifest)?;
    if installed_source_path.exists() {
        let path = installed_source_path.to_str().ok_or_else(|| {
            anyhow!("Stored package source path contains invalid UTF-8")
        })?;
        let mut pkg = zoi_lua::parser::parse_lua_package(
            path,
            Some(&manifest.version),
            Some(manifest.scope),
            true
        )?;
        pkg.repo.clone_from(&manifest.repo);
        pkg.scope = manifest.scope;
        pkg.registry_handle = Some(manifest.registry_handle.clone());
        pkg.sub_package.clone_from(&manifest.sub_package);
        return Ok(LoadedPackage {
            pkg,
            lua_path: Some(installed_source_path),
            from_store: true
        });
    }

    let source = local::installed_manifest_source(manifest);
    match resolve::resolve_package_and_version(
        &source,
        Some(manifest.scope),
        true,
        yes
    ) {
        Ok((mut pkg, _, _, pkg_lua_path, _, _, _)) => {
            pkg.scope = manifest.scope;
            pkg.sub_package.clone_from(&manifest.sub_package);
            Ok(LoadedPackage {
                pkg,
                lua_path: Some(pkg_lua_path),
                from_store: false
            })
        }
        Err(e) => {
            if !quiet {
                eprintln!(
                    "{} the package definition of '{}' is missing from the \
                     store and could not be resolved from its registry ({}). \
                     Removing it using its install manifest only; its \
                     uninstall() script will not run.",
                    "Warning:".yellow(),
                    manifest.name,
                    e
                );
            }
            let mut pkg = manifest.clone().into_package();
            pkg.description.clone_from(&manifest.description);
            Ok(LoadedPackage {
                pkg,
                lua_path: None,
                from_store: false
            })
        }
    }
}

/// Runs a package's Lua `uninstall()` function and the `zrm` operations it
/// queued.
///
/// `lua_from_store` tells whether `pkg_lua_path` is the snapshot kept in the
/// version directory; only then is it required to stay inside that
/// directory. A registry fallback lives in the synced registry tree and is
/// read directly.
fn run_lua_uninstall(
    pkg_lua_path: &std::path::Path,
    lua_from_store: bool,
    manifest: &types::InstallManifest,
    version_dir: &std::path::Path,
    scope: types::Scope,
    quiet: bool
) -> anyhow::Result<()> {
    let lua = Lua::new();
    lua.set_app_data(zoi_lua::api::system::ChangesSystem);
    // `cmd` and other build-time APIs need a real working directory; the
    // uninstall script gets a throwaway one that is removed afterwards.
    let work_dir = tempfile::Builder::new()
        .prefix("zoi-uninstall-")
        .tempdir()?;
    let work_dir_str = work_dir.path().to_string_lossy().to_string();
    zoi_lua::functions::setup_lua_environment(
        &lua,
        &core_utils::get_platform()?,
        Some(&manifest.version),
        pkg_lua_path.to_str(),
        None,
        Some(&work_dir_str),
        None,
        manifest.sub_package.as_deref(),
        Some(scope),
        None,
        true
    )
    .map_err(|e| anyhow!(e.to_string()))?;
    // The environment has one that does nothing, for recipes without.
    let get_uninstall =
        || lua.globals().get::<mlua::Function>("uninstall").ok();
    let nothing = get_uninstall();
    let lua_code = if lua_from_store {
        core_utils::read_file_within(version_dir, pkg_lua_path)?
    } else {
        fs::read_to_string(pkg_lua_path).map_err(|e| {
            anyhow!(
                "Failed to read package definition {}: {e}",
                pkg_lua_path.display()
            )
        })?
    };
    lua.load(&lua_code)
        .exec()
        .map_err(|e| anyhow!(e.to_string()))?;

    if let Some(uninstall_fn) =
        get_uninstall().filter(|own| Some(own) != nothing.as_ref())
    {
        if tells(quiet) {
            println!("Running uninstall() script...");
        }
        uninstall_fn
            .call::<()>(())
            .map_err(|e| anyhow!(e.to_string()))?;
        forget_places();
    }

    if let Ok(uninstall_ops) =
        lua.globals().get::<mlua::Table>("__ZoiUninstallOperations")
    {
        for op in uninstall_ops.sequence_values::<mlua::Table>() {
            let op = op.map_err(|e| anyhow!(e.to_string()))?;
            if let Ok(op_type) = op.get::<String>("op")
                && op_type == "zrm"
            {
                let path_to_remove: String =
                    op.get("path").map_err(|e| anyhow!(e.to_string()))?;
                let path = PathBuf::from(core_utils::expand_placeholders(
                    &path_to_remove,
                    version_dir,
                    scope
                )?);
                if path.exists() {
                    if tells(quiet) {
                        println!("Removing {}...", path.display());
                    }
                    if path.is_dir() {
                        fs::remove_dir_all(path)?;
                    } else {
                        fs::remove_file(path)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Uninstalls one or more packages from the system.
///
/// This is a complex multi-stage operation:
/// - Dependent Check: Verifies if any other package requires this one (via the
///   `dependents/` directory). Blocks if busy.
/// - Hook Execution: Runs the `pre_remove` hook defined in `.pkg.lua`.
/// - Lua Cleanup: Executes the `uninstall()` function and `zrm` operations.
/// - File Removal: Deletes every file recorded in the package's
///   `InstallManifest`.
/// - Shim/Completion Cleanup: Unlinks binaries and completions if no other
///   package provides them (ref-counting via the database).
///
/// If `recursive` is true, Zoi also attempts to uninstall any dependencies
/// that are no longer needed by any other package.
///
/// # Errors
///
/// Returns an error if:
/// - The package is not found or is ambiguous.
/// - The package has dependents that must be uninstalled first.
/// - Hook execution fails.
/// - File system operations (removal, backup) fail.
/// - Escalation to root fails.
///
/// # Panics
///
/// Panics if internal dependency consistency checks fail.
pub fn run(
    package_name: &str,
    scope_override: Option<types::Scope>,
    yes: bool,
    quiet: bool,
    dry_run: bool
) -> anyhow::Result<types::InstallManifest> {
    run_with_options(
        package_name,
        scope_override,
        yes,
        quiet,
        dry_run,
        &RunOptions::default()
    )
}

/// Implementation of [`run`] with the internal [`RunOptions`] knobs.
fn run_with_options(
    package_name: &str,
    scope_override: Option<types::Scope>,
    yes: bool,
    quiet: bool,
    dry_run: bool,
    opts: &RunOptions<'_>
) -> anyhow::Result<types::InstallManifest> {
    let request = resolve::parse_source_string(package_name)?;
    // Resolve the package identity through the active (`latest`) manifest,
    // ignoring any version pin. The pin is handled below against the store
    // so `zoi uninstall package@1.2.0` works even when 1.2.0 is not the
    // active version.
    let (manifest, scope) = match find_active_manifest(&request, scope_override)
    {
        Ok(found) => found,
        Err(active_err) => {
            // Fallback for versioned requests when `latest` is missing or
            // broken but the version still exists in the store.
            if let Some(version) = request.version_spec.as_deref() {
                if let Some(found) =
                    find_stored_version_anywhere(&request, scope_override)
                {
                    found
                } else {
                    return Err(anyhow!(
                        "Version '{version}' of package '{}' is not \
                         installed. {}",
                        request.name,
                        active_err
                    ));
                }
            } else {
                return Err(active_err);
            }
        }
    };
    // A version pin that does not point at the active version means "remove
    // just this stored version" - shims, database and lockfile stay on the
    // active install.
    if let Some(version) = request.version_spec.clone()
        && version != manifest.version
        && version != manifest.store_version()
    {
        let handle = manifest.registry_handle.as_str();
        let package_dir = local::get_package_dir(
            scope,
            handle,
            &manifest.repo,
            &manifest.name
        )?;
        let stored = list_stored_version_manifests(
            &package_dir,
            manifest.sub_package.as_deref()
        );
        if let Some((stored_dir, _)) = find_stored_version(&stored, &version) {
            let version = stored_dir.clone();
            if dry_run {
                return Ok(manifest);
            }
            // Dependents use the active version, so none of them needs this
            // one.
            let removed = remove_stored_version_dir(
                &package_dir,
                &version,
                manifest.sub_package.as_deref(),
                quiet
            )?;
            if !quiet {
                println!(
                    "Removed stored version {} of '{}'. Active version {} is \
                     unchanged.",
                    version.cyan(),
                    manifest.name.bold(),
                    manifest.version.green()
                );
            }
            return Ok(removed);
        }
        let available: Vec<String> =
            stored.iter().map(|(v, _)| v.clone()).collect();
        if available.is_empty() {
            return Err(anyhow!(
                "Version '{version}' of package '{}' is not installed.",
                request.name
            ));
        }
        return Err(anyhow!(
            "Version '{version}' of package '{}' is not installed. Stored \
             versions: {}.",
            request.name,
            available.join(", ")
        ));
    }
    let sub_package_to_uninstall = manifest.sub_package.clone();
    // A removal through the helper loads it again, as root.
    let loaded = load_installed_package(&manifest, yes, quiet)?;

    let pkg = &loaded.pkg;
    let is_collection = pkg.package_type == types::PackageType::Collection;
    if is_collection && tells(quiet) {
        println!("Uninstalling collection '{}'...", pkg.name.bold());
    }

    if dry_run {
        return Ok(manifest);
    }

    let handle = manifest.registry_handle.as_str();
    let package_dir =
        local::get_package_dir(scope, handle, &pkg.repo, &pkg.name)?;

    // Checked before anything is removed, so a refused uninstall leaves
    // everything as it was.
    let mut unneeded = Vec::new();
    let mut protection = None;
    if !opts.planned {
        let installed = plan::Installed::new(local::get_installed_packages()?)?;
        protection = Some(installed.protection().check([&manifest]));
        let dependents = installed.needed_by(&manifest, &[]);
        if !dependents.is_empty() {
            return Err(needed_error(&manifest, &dependents));
        }
        // A collection stands for what it brought in, which goes with it
        // unless another package needs it or the user installed it.
        if is_collection {
            unneeded = installed.removal_order(
                installed.unneeded_without(std::slice::from_ref(&manifest))
            );
        }
    }

    // Decided before anything is removed, so a missing target leaves the
    // package as it was.
    let activation = activation_target(
        &package_dir,
        &manifest,
        opts.activate_version,
        request.version_spec.is_some()
    )?;
    let activate = activation.as_ref().map(|(v, _)| v.as_str());
    // Going back to an older build does not remove it.
    if activate.is_none() {
        protection.unwrap_or(Ok(()))?;
    }

    if core_utils::system_scope_needs_escalation(scope) {
        remove_escalated(&manifest, activate, opts.removal, yes, quiet)?;
    } else {
        remove_loaded(&manifest, &loaded, activate, opts.removal, quiet)?;
    }

    if let Some((version, activated)) = &activation {
        record_activated_version(scope, version, activated, quiet);
        if let Ok(true) = telemetry::posthog_capture_event(
            "uninstall",
            pkg,
            env!("CARGO_PKG_VERSION"),
            &manifest.registry_handle,
            None
        ) && tells(quiet)
        {
            println!("{} telemetry queued", "Info:".green());
        }
        // An older version of the collection stays, and with it what the
        // collection brought in.
        return Ok(manifest);
    }

    if let Err(e) = recorder::remove_package_from_record(&manifest)
        && !quiet
    {
        eprintln!(
            "{} Failed to remove package from lockfile: {}",
            "Warning:".yellow(),
            e
        );
    }

    if let Ok(conn) = db::open_connection("local") {
        let _ = db::delete_package(
            &conn,
            &pkg.name,
            sub_package_to_uninstall.as_deref(),
            &pkg.repo,
            Some(scope),
            Some(&manifest.registry_handle)
        );
    }

    if tells(quiet) {
        println!("Removed manifest for '{}'.", pkg.name);
    }

    if let Ok(true) = telemetry::posthog_capture_event(
        "uninstall",
        pkg,
        env!("CARGO_PKG_VERSION"),
        &manifest.registry_handle,
        None
    ) && tells(quiet)
    {
        println!("{} telemetry queued", "Info:".green());
    }

    for dependency in unneeded {
        if let Err(e) = remove_planned(&dependency, yes, quiet)
            && !quiet
        {
            eprintln!(
                "{} Could not uninstall '{}', which the collection brought \
                 in: {e}",
                "Warning:".yellow(),
                unversioned_manifest_source(&dependency)
            );
        }
    }

    Ok(manifest)
}

/// The error for a package that `dependents` still need.
#[must_use]
pub fn needed_error(
    manifest: &types::InstallManifest,
    dependents: &[types::InstallManifest]
) -> anyhow::Error {
    let names: Vec<String> = dependents
        .iter()
        .map(local::installed_manifest_source)
        .collect();
    anyhow!(
        "Cannot uninstall '{}' because other packages depend on it:\n  - \
         {}\n\nUninstall these packages too, or first.",
        unversioned_manifest_source(manifest),
        names.join("\n  - ")
    )
}

/// Removes a package completely, with all its stored versions, as one step
/// of a removal worked out with [`plan::Installed`]: what needs it is not
/// checked again, and what a collection brought in is left to the plan.
///
/// # Errors
///
/// Returns an error if the package cannot be removed.
pub fn remove_planned(
    manifest: &types::InstallManifest,
    yes: bool,
    quiet: bool
) -> anyhow::Result<types::InstallManifest> {
    remove_as(manifest, Removal::Uninstall, yes, quiet)
}

/// [`remove_planned`], for the reason `removal`.
///
/// # Errors
///
/// Returns an error if the package cannot be removed.
fn remove_as(
    manifest: &types::InstallManifest,
    removal: Removal,
    yes: bool,
    quiet: bool
) -> anyhow::Result<types::InstallManifest> {
    run_with_options(
        &unversioned_manifest_source(manifest),
        Some(manifest.scope),
        yes,
        quiet,
        false,
        &RunOptions {
            planned: true,
            removal,
            activate_version: None
        }
    )
}

/// The stored version to activate once the active version of `manifest` is
/// removed: `requested` (rollback), or with a version-pinned uninstall
/// (`pinned`) the newest other stored version. `None` removes the package
/// completely.
///
/// A version that installed files outside the store is not chosen for a
/// pinned uninstall: those files are gone, so it would only seem installed.
///
/// # Errors
///
/// Returns an error if `requested` is not in the store.
fn activation_target(
    package_dir: &std::path::Path,
    manifest: &types::InstallManifest,
    requested: Option<&str>,
    pinned: bool
) -> anyhow::Result<Option<(String, types::InstallManifest)>> {
    let current = manifest.store_version();
    let mut remaining: Vec<_> = list_stored_version_manifests(
        package_dir,
        manifest.sub_package.as_deref()
    )
    .into_iter()
    .filter(|(version, _)| *version != current)
    .collect();
    if let Some(target) = requested {
        let found = remaining
            .into_iter()
            .find(|(version, _)| version == target)
            .ok_or_else(|| {
                anyhow!(
                    "Version {target} of '{}' is not in the store.",
                    manifest.name
                )
            })?;
        return Ok(Some(found));
    }
    if !pinned {
        return Ok(None);
    }
    remaining.retain(|(_, stored)| files_outside_store(stored).is_empty());
    Ok(remaining.pop())
}

/// Removes a system package as root through `zoi helper elevate-uninstall`,
/// which runs [`remove_installed`] with the same arguments.
///
/// # Errors
///
/// Returns an error if no escalator is found or the helper fails.
fn remove_escalated(
    manifest: &types::InstallManifest,
    activate: Option<&str>,
    removal: Removal,
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    let mut cmd = zoi_core::process::root_helper("elevate-uninstall")?;
    if tells(quiet) {
        println!(
            "{} Removing the system package as root...",
            "::".bold().blue()
        );
    }
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(serde_json::to_string(manifest)?.as_bytes())?;

    cmd.arg("--manifest-json").arg(temp_file.path());
    if let Some(version) = activate {
        cmd.arg("--activate").arg(version);
    }
    if removal == Removal::Replaced {
        cmd.arg("--replaced");
    }
    if yes {
        cmd.arg("--yes");
    }
    if quiet {
        cmd.arg("--quiet");
    }
    let condensed = zoi_core::screen::is_condensed();
    if condensed {
        cmd.arg("--condensed");
    }
    let status = zoi_core::screen::helper_status(&mut cmd, condensed)
        .map_err(|e| anyhow!("Failed to spawn privilege escalator: {e}"))?;
    if !zoi_core::process::helper_succeeded(status) {
        return Err(anyhow!("Escalated uninstallation failed."));
    }
    Ok(())
}

/// Removes the active version of an installed package from disk, then
/// either activates the stored version `activate` (its `latest` link,
/// manifest, shims, completions and dependent links) or removes the
/// package's other stored versions.
///
/// This is every step of an uninstall that touches the filesystem: services,
/// the `pre_remove` hook, the `uninstall()` script, configuration files
/// (`backup`), shims, completions, installed files, the store and dependent
/// links, and the `post_remove` hook. A package that was replaced goes without
/// its hooks and script (see [`Removal::Replaced`]). The lockfile is left to
/// the caller, and so is its database when that is not this user's. It never
/// escalates: `zoi helper elevate-uninstall` runs it as root for a system
/// package.
///
/// # Errors
///
/// Returns an error if the `pre_remove` hook or the `uninstall()` script
/// fails, a file cannot be removed, or `activate` is not in the store.
pub fn remove_installed(
    manifest: &types::InstallManifest,
    activate: Option<&str>,
    removal: Removal,
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    let loaded = load_installed_package(manifest, yes, quiet)?;
    remove_loaded(manifest, &loaded, activate, removal, quiet)
}

/// [`remove_installed`] of a package whose definition is `loaded`.
///
/// # Errors
///
/// As [`remove_installed`].
fn remove_loaded(
    manifest: &types::InstallManifest,
    loaded: &LoadedPackage,
    activate: Option<&str>,
    removal: Removal,
    quiet: bool
) -> anyhow::Result<()> {
    let scope = manifest.scope;
    let package_dir = local::get_package_dir(
        scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )?;
    let target = match activate {
        Some(version) => {
            activation_target(&package_dir, manifest, Some(version), false)?
        }
        None => None
    };
    remove_active_version(manifest, loaded, &package_dir, removal, quiet)?;

    let Some((version, stored)) = target else {
        remove_remaining_versions(
            &package_dir,
            manifest.sub_package.as_deref(),
            quiet
        );
        // The caller drops the row in its own database. When this runs as
        // root for a user, root's can have one too, and a row left behind
        // would keep claiming the files.
        if let Ok(conn) = db::open_connection("local") {
            let _ = db::delete_package(
                &conn,
                &manifest.name,
                manifest.sub_package.as_deref(),
                &manifest.repo,
                Some(scope),
                Some(&manifest.registry_handle)
            );
        }
        return Ok(());
    };
    if !quiet {
        println!(
            "Version {} still available in the store. Rolling back '{}' to \
             {}...",
            version.cyan(),
            manifest.name.bold(),
            version.green()
        );
    }
    note_removed(manifest, true);
    activate_stored_files(&package_dir, scope, &version, &stored, quiet)?;
    // As above: the caller updates its own database, this is root's.
    index_activated_version(scope, &version, &stored);
    Ok(())
}

/// Removes every remaining stored version of a (sub-)package, as a complete
/// uninstall does. Directories shared with other sub-packages are kept by
/// [`remove_stored_version_dir`].
fn remove_remaining_versions(
    package_dir: &std::path::Path,
    sub_package: Option<&str>,
    quiet: bool
) {
    for (stored_version, _) in
        list_stored_version_manifests(package_dir, sub_package)
    {
        if let Err(e) = remove_stored_version_dir(
            package_dir,
            &stored_version,
            sub_package,
            quiet
        ) && !quiet
        {
            eprintln!(
                "{} failed to remove stored version '{stored_version}': {}",
                "Warning:".yellow(),
                e
            );
        }
    }
    relink_dangling_latest(package_dir);
    cleanup_package_dir(package_dir, quiet);
}

/// Points `latest` at the newest version that still holds an installed
/// manifest when the version it pointed at is gone: a split package's other
/// sub-packages can be installed at an older version than the one just
/// removed.
fn relink_dangling_latest(package_dir: &std::path::Path) {
    let latest = package_dir.join("latest");
    if latest.is_dir() {
        return;
    }
    let Some(version) = local::installed_manifest_paths(package_dir)
        .iter()
        .filter_map(|path| path.parent()?.file_name()?.to_str())
        .map(ToString::to_string)
        .next()
    else {
        return;
    };
    let _ = core_utils::link_latest(package_dir, &version);
}

/// Whether a package directory entry is a stored version: a directory other
/// than `latest`, `dependents` and Zoi's own temporary directories
/// (`.tmp-install-*`, `.tmp-previous-*`). Saved configuration files
/// (`*.zoisave`) and other plain files are not.
fn is_version_entry(entry: &fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().to_string();
    name != "latest"
        && name != "dependents"
        && !name.starts_with('.')
        && entry.file_type().is_ok_and(|t| t.is_dir())
}

/// Removes a package directory that holds no stored version anymore: its
/// `latest` link and `dependents` go, and the directory itself unless saved
/// configuration files (`*.zoisave`) are left in it.
fn cleanup_package_dir(package_dir: &std::path::Path, quiet: bool) {
    let Ok(entries) = fs::read_dir(package_dir) else {
        return;
    };
    let entries: Vec<fs::DirEntry> = entries.flatten().collect();
    if entries.iter().any(is_version_entry) {
        return;
    }
    let saved: Vec<PathBuf> = entries
        .iter()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".zoisave"))
        .map(fs::DirEntry::path)
        .collect();
    if saved.is_empty() {
        if tells(quiet) {
            println!("Removing package store: {}", package_dir.display());
        }
        let _ = fs::remove_dir_all(package_dir);
        return;
    }
    for entry in &entries {
        if entry.file_name().to_string_lossy().ends_with(".zoisave") {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = core_utils::remove_link(&path);
        }
    }
    if !quiet {
        println!(
            "Kept saved configuration in {}.",
            package_dir.display().to_string().cyan()
        );
    }
}

/// Saves the configuration files (`backup`) the user changed before the
/// package's files are removed: `<file>.zoisave` next to a file outside the
/// store, `<package dir>/<name>.zoisave` for one inside the store. A file
/// still as the package installed it (its pristine copy in `.zoiorig`, or
/// its recorded digest) is not saved. A `<file>.zoinew` left by an install
/// that kept a changed file is the package's own version and goes.
///
/// A file another package owns (`others`) stays, and its `.zoinew` too. When
/// the package was replaced, so does one outside the store that no package
/// owns any more. Returns where those are.
///
/// # Errors
///
/// Returns an error if a changed file cannot be saved, so it is not removed
/// with the rest.
fn save_changed_backups(
    manifest: &types::InstallManifest,
    package_dir: &std::path::Path,
    version_dir: &std::path::Path,
    others: &OtherFiles<'_>,
    removal: Removal,
    quiet: bool
) -> anyhow::Result<HashSet<PathBuf>> {
    let mut kept = HashSet::new();
    let Some(backup_files) = &manifest.backup else {
        return Ok(kept);
    };
    for entry in backup_files {
        let expanded = PathBuf::from(core_utils::expand_placeholders(
            entry,
            version_dir,
            manifest.scope
        )?);
        // Relative entries are paths in the store, as install reads them.
        let path = if expanded.is_absolute() {
            expanded
        } else {
            version_dir.join(expanded)
        };
        let in_store = path.starts_with(version_dir);
        if !in_store && others.have(&path) {
            continue;
        }
        let zoinew = core_utils::zoinew_path(&path);
        if fs::symlink_metadata(&zoinew).is_ok_and(|m| m.is_file()) {
            let _ = fs::remove_file(&zoinew);
        }
        let stays = removal == Removal::Replaced && !in_store;
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            // A link the user put in the place of the package's file.
            if stays && meta.is_symlink() && is_recorded_file(manifest, entry) {
                kept.insert(path);
            }
            continue;
        }
        if backup_unchanged(manifest, entry, &path, version_dir) {
            continue;
        }
        if stays {
            if !quiet {
                println!(
                    "{} Kept {}: changed, and no longer part of a package",
                    "::".bold().yellow(),
                    path.display()
                );
            }
            kept.insert(path);
            continue;
        }
        let dest = if in_store {
            saved_config_path(backup_files, package_dir, version_dir, &path)
        } else {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(".zoisave");
            path.with_file_name(name)
        };
        if !quiet {
            println!("Saving {} to {}", path.display(), dest.display());
        }
        // Copy and remove: the store may be on another filesystem.
        if let Err(e) = fs::copy(&path, &dest) {
            return Err(anyhow!(
                "Could not save the configuration file {} to {}: {e}",
                path.display(),
                dest.display()
            ));
        }
        let _ = fs::remove_file(&path);
    }
    Ok(kept)
}

/// Whether `manifest` installed a regular file as `entry`: it recorded its
/// digest.
fn is_recorded_file(manifest: &types::InstallManifest, entry: &str) -> bool {
    let digests = manifest.file_digests.as_ref();
    digests.is_some_and(|digests| digests.contains_key(entry))
}

/// Where the changed configuration file `path`, in the store directory
/// `version_dir`, is saved: `<name>.zoisave` in `package_dir`. When several
/// of the package's `backup_files` have that name, its directories are part
/// of it (`etc-a-config.toml.zoisave`). When that is the name of another one
/// too (`etc/a-b/x` and `etc/a/b/x`), a `-` that was in the path before is
/// `%2D` (`etc-a%2Db-x.zoisave`). So is one in a name with a `%`, which could
/// otherwise be the same as such a one.
#[must_use]
pub fn saved_config_path(
    backup_files: &[String],
    package_dir: &std::path::Path,
    version_dir: &std::path::Path,
    path: &std::path::Path
) -> PathBuf {
    let short_name = |file: &std::path::Path| {
        let name = file.file_name().unwrap_or_default();
        let same_name = backup_files
            .iter()
            .filter(|file| std::path::Path::new(file).file_name() == Some(name))
            .count();
        if same_name > 1 {
            joined_name(file, ToString::to_string)
        } else {
            name.to_string_lossy().into_owned()
        }
    };
    let saved = match path.strip_prefix(version_dir) {
        Ok(relative) => {
            let short = short_name(relative);
            let is_taken = backup_files.iter().any(|file| {
                let file = file.trim_start_matches("${pkgstore}");
                let other: PathBuf = std::path::Path::new(file)
                    .components()
                    .filter(|part| {
                        matches!(part, std::path::Component::Normal(_))
                    })
                    .collect();
                // Files outside the store are saved elsewhere.
                !file.starts_with("${")
                    && other != relative
                    && short_name(&other) == short
            });
            if is_taken || short.contains('%') {
                joined_name(relative, |part| {
                    part.replace('%', "%25").replace('-', "%2D")
                })
            } else {
                short
            }
        }
        Err(_) => path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    package_dir.join(format!("{saved}.zoisave"))
}

/// The parts of the path `file`, each changed by `change`, with `-` between
/// them.
fn joined_name(
    file: &std::path::Path,
    change: impl Fn(&str) -> String
) -> String {
    file.components()
        .map(|part| change(&part.as_os_str().to_string_lossy()))
        .collect::<Vec<_>>()
        .join("-")
}

/// Whether the configuration file `path` (manifest entry `entry`) is still
/// what the package installed: equal to its pristine copy, or else to the
/// digest recorded at install.
fn backup_unchanged(
    manifest: &types::InstallManifest,
    entry: &str,
    path: &std::path::Path,
    version_dir: &std::path::Path
) -> bool {
    let original = core_utils::backup_original_path(version_dir, path);
    if original.is_file() {
        return fs::read(&original).ok() == fs::read(path).ok();
    }
    let tracked = if entry.starts_with("${") || entry.starts_with('/') {
        entry.to_string()
    } else {
        format!("${{pkgstore}}/{}", entry.trim_start_matches("./"))
    };
    manifest
        .file_digests
        .as_ref()
        .and_then(|digests| digests.get(&tracked))
        .is_some_and(|digest| {
            zoi_core::hash::file_digest(path).is_ok_and(|now| &now == digest)
        })
}

/// Removes the shims of `manifest`'s `bins` that are still this package's:
/// links to a Zoi executable (or into the package's store) that no other
/// installed package provides. Anything else at that path, such as a program
/// another package or the system put there, is left alone. The package in one
/// piece it was split off is no other one (`replaced_whole`, see
/// [`has_replaced_whole`]).
fn remove_shims(
    manifest: &types::InstallManifest,
    package_dir: &std::path::Path,
    replaced_whole: bool,
    quiet: bool
) -> anyhow::Result<()> {
    let Some(bins) = &manifest.bins else {
        return Ok(());
    };
    let scope = manifest.scope;
    let db_conn = db::open_connection("local").ok();
    let bin_root = get_bin_root(scope)?;
    for bin in bins {
        let link = bin_root.join(bin);
        let ours = core_utils::is_zoi_shim(&link)
            || fs::read_link(&link)
                .is_ok_and(|target| target.starts_with(package_dir));
        if !ours {
            continue;
        }
        let provided_by_others = db_conn.as_ref().is_some_and(|conn| {
            db::find_exact_bin_providers(conn, bin, Some(scope)).is_ok_and(
                |providers| {
                    providers.iter().any(|p| {
                        !(p.name == manifest.name
                            && (p.sub_package == manifest.sub_package
                                || replaced_whole && p.sub_package.is_none())
                            && p.repo == manifest.repo
                            && p.registry.as_deref()
                                == Some(manifest.registry_handle.as_str()))
                    })
                }
            )
        });
        if provided_by_others {
            if tells(quiet) {
                println!(
                    "Keeping shim for {} as it is still provided by other \
                     packages.",
                    bin.cyan()
                );
            }
            continue;
        }
        if tells(quiet) {
            println!(
                "Removing shim for {} from {}...",
                bin.cyan(),
                link.display()
            );
        }
        core_utils::remove_link(&link)?;
    }
    Ok(())
}

/// The files outside the store of the packages installed in a scope, and the
/// directories they are in, to find by name.
struct OutsideFiles {
    /// The packages.
    installed: Vec<Arc<types::InstallManifest>>,
    /// The hash of the name of each file, the position of its package in
    /// `installed` and its own in that; sorted.
    by_name: Vec<(u64, usize, usize)>,
    /// The hash of the name of each directory that a package has or has a
    /// file in, the position of the package in `installed`, and the recorded
    /// path; sorted. Made when it is first needed.
    dirs: OnceLock<Vec<(u64, usize, String)>>,
    /// For each of `installed`, whether it was removed since.
    is_gone: Vec<AtomicBool>,
    /// Where those asked for so far are.
    places: Mutex<Places>
}

/// Where files outside the store really are. Removing files does not change
/// that for others; what can change it is followed by [`forget_places`].
#[derive(Default)]
struct Places {
    /// By name, the places of the files called so, and the positions in
    /// [`OutsideFiles::installed`] of the packages that have one there.
    of_name: HashMap<String, HashMap<PathBuf, Vec<usize>>>,
    /// The same for directories.
    of_dir: HashMap<String, HashMap<PathBuf, Vec<usize>>>,
    /// Where their directories are, which are few.
    locations: core_utils::RealLocations
}

impl OutsideFiles {
    /// Those of the packages installed in `scope` now.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed packages cannot be read.
    fn read(scope: types::Scope) -> anyhow::Result<Self> {
        let installed = local::installed_in_scope(scope)?;
        let mut by_name = Vec::new();
        for (package, manifest) in installed.iter().enumerate() {
            for (file, path) in manifest.installed_files.iter().enumerate() {
                if !path.starts_with("${pkgstore}")
                    && let Some(name) = file_name(path)
                {
                    by_name.push((hash_of(name), package, file));
                }
            }
        }
        by_name.sort_unstable();
        Ok(Self {
            is_gone: installed.iter().map(|_| AtomicBool::new(false)).collect(),
            installed,
            by_name,
            dirs: OnceLock::new(),
            places: Mutex::default()
        })
    }

    /// Whether a package other than `manifest` that is still installed has
    /// the file at `path`, whatever links lead to its directory.
    fn has_other(
        &self,
        path: &std::path::Path,
        manifest: &types::InstallManifest
    ) -> bool {
        let text = path.to_string_lossy();
        let Some(name) = file_name(&text) else {
            return false;
        };
        let mut places = self.lock_places();
        let Places {
            of_name, locations, ..
        } = &mut *places;
        let found = of_name
            .entry(name.to_string())
            .or_insert_with(|| places_of(self.named(name), locations));
        found
            .get(&locations.of(path))
            .is_some_and(|packages| self.is_other_among(packages, manifest))
    }

    /// Whether a package other than `manifest` that is still installed has
    /// the directory at `path` or a file below it, whatever links lead there.
    fn has_other_in(
        &self,
        path: &std::path::Path,
        manifest: &types::InstallManifest
    ) -> bool {
        let text = path.to_string_lossy();
        let Some(name) = file_name(&text) else {
            return false;
        };
        let mut places = self.lock_places();
        let Places {
            of_dir, locations, ..
        } = &mut *places;
        let found = of_dir
            .entry(name.to_string())
            .or_insert_with(|| places_of(self.dirs_named(name), locations));
        found
            .get(&locations.of(path))
            .is_some_and(|packages| self.is_other_among(packages, manifest))
    }

    /// Whether one of `packages`, by their position in [`Self::installed`], is
    /// still installed and not the one of `manifest`.
    fn is_other_among(
        &self,
        packages: &[usize],
        manifest: &types::InstallManifest
    ) -> bool {
        packages.iter().any(|package| {
            let is_there = self
                .is_gone
                .get(*package)
                .is_some_and(|gone| !gone.load(Ordering::Relaxed));
            is_there
                && self
                    .installed
                    .get(*package)
                    .is_some_and(|other| !plan::same_package(other, manifest))
        })
    }

    /// The directories called `name`, as [`Self::named`].
    fn dirs_named<'a>(
        &'a self,
        name: &'a str
    ) -> impl Iterator<Item = (usize, types::Scope, &'a str)> {
        let dirs = self.dirs.get_or_init(|| self.read_dirs());
        let hash = hash_of(name);
        let start = dirs.partition_point(|(other, ..)| *other < hash);
        dirs.iter()
            .skip(start)
            .take_while(move |(other, ..)| *other == hash)
            .filter(move |(.., dir)| file_name(dir) == Some(name))
            .filter_map(|(_, package, dir)| {
                let scope = self.installed.get(*package)?.scope;
                Some((*package, scope, dir.as_str()))
            })
    }

    /// Makes [`Self::dirs`].
    fn read_dirs(&self) -> Vec<(u64, usize, String)> {
        let mut dirs = Vec::new();
        for (package, manifest) in self.installed.iter().enumerate() {
            let mut seen: HashSet<&str> = HashSet::new();
            for (dir, _) in package_dirs::recorded(manifest) {
                seen.insert(dir);
            }
            let recorded: Vec<&str> = seen.iter().copied().collect();
            let mut add_above = |path| {
                for dir in package_dirs::above(path) {
                    if !seen.insert(dir) {
                        break;
                    }
                }
            };
            for file in &manifest.installed_files {
                if !file.starts_with("${pkgstore}") {
                    add_above(file.as_str());
                }
            }
            recorded.into_iter().for_each(add_above);
            dirs.extend(seen.into_iter().filter_map(|dir| {
                Some((hash_of(file_name(dir)?), package, dir.to_string()))
            }));
        }
        dirs.sort_unstable();
        dirs
    }

    /// Locks [`Self::places`]. What a panic left behind is not used.
    fn lock_places(&self) -> MutexGuard<'_, Places> {
        self.places.lock().unwrap_or_else(|poisoned| {
            let mut places = poisoned.into_inner();
            *places = Places::default();
            places
        })
    }

    /// The files called `name`: the position of the package of each in
    /// [`Self::installed`], its scope, and the recorded path.
    fn named<'a>(
        &'a self,
        name: &'a str
    ) -> impl Iterator<Item = (usize, types::Scope, &'a str)> {
        let hash = hash_of(name);
        let start = self.by_name.partition_point(|(other, ..)| *other < hash);
        self.by_name
            .iter()
            .skip(start)
            .take_while(move |(other, ..)| *other == hash)
            .filter_map(|(_, package, file)| {
                let manifest = self.installed.get(*package)?;
                let path = manifest.installed_files.get(*file)?.as_str();
                Some((*package, manifest.scope, path))
            })
            .filter(move |(.., path)| {
                file_name(path).is_some_and(|other| other == name)
            })
    }
}

/// Where the recorded paths `named` really are, each with the packages that
/// have it.
fn places_of<'a>(
    named: impl Iterator<Item = (usize, types::Scope, &'a str)>,
    locations: &mut core_utils::RealLocations
) -> HashMap<PathBuf, Vec<usize>> {
    let mut found: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (package, scope, path) in named {
        let Ok(path) = core_utils::expand_placeholders(
            path,
            std::path::Path::new(""),
            scope
        ) else {
            continue;
        };
        let place = locations.of(std::path::Path::new(&path));
        found.entry(place).or_default().push(package);
    }
    found
}

/// A number for `name`, which another name can have as well.
fn hash_of(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

/// What [`keep_outside_files`] keeps, by scope.
static OUTSIDE: Mutex<Option<HashMap<types::Scope, Arc<OutsideFiles>>>> =
    Mutex::new(None);

/// While it exists, the files of the installed packages are not read again
/// for each package that is removed (see [`keep_outside_files`]).
#[must_use = "what was read is dropped with it"]
pub struct KeptOutsideFiles(());

/// Has what the installed packages have outside the store read once for all
/// packages removed until the returned guard is dropped, not for each. To be
/// held only by the one who holds the package lock, and while packages are
/// only removed: what this crate removes is noted, and nobody else can change
/// what is installed.
pub fn keep_outside_files() -> KeptOutsideFiles {
    *lock_outside() = Some(HashMap::new());
    KeptOutsideFiles(())
}

impl Drop for KeptOutsideFiles {
    fn drop(&mut self) {
        *lock_outside() = None;
    }
}

/// Locks [`OUTSIDE`]. Every change to it is one step, so one that a panic
/// left behind is whole.
fn lock_outside()
-> MutexGuard<'static, Option<HashMap<types::Scope, Arc<OutsideFiles>>>> {
    OUTSIDE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The files outside the store of what is installed in `scope`.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn outside_files(scope: types::Scope) -> anyhow::Result<Arc<OutsideFiles>> {
    let mut kept = lock_outside();
    let Some(kept) = kept.as_mut() else {
        return Ok(Arc::new(OutsideFiles::read(scope)?));
    };
    if let Some(files) = kept.get(&scope) {
        return Ok(files.clone());
    }
    let files = Arc::new(OutsideFiles::read(scope)?);
    kept.insert(scope, files.clone());
    Ok(files)
}

/// Has the places of files looked for again: a link to a directory went, or
/// code of a package ran, which may have moved some.
fn forget_places() {
    for files in lock_outside().iter().flat_map(HashMap::values) {
        *files.lock_places() = Places::default();
    }
}

/// Notes that the package of `manifest` is not installed any more. With
/// `is_replaced`, another version of it is there now, so all is read again.
fn note_removed(manifest: &types::InstallManifest, is_replaced: bool) {
    let mut kept = lock_outside();
    let Some(kept) = kept.as_mut() else {
        return;
    };
    if is_replaced {
        kept.remove(&manifest.scope);
    } else if let Some(files) = kept.get(&manifest.scope) {
        for (other, is_gone) in files.installed.iter().zip(&files.is_gone) {
            if plan::same_package(other, manifest) {
                is_gone.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// The files outside the store that other installed packages have. Their
/// manifests say so: the database may know the package that is removed and
/// not the others.
#[derive(Default)]
struct OtherFiles<'a> {
    /// The package that is removed, and the files of all.
    of: Option<(&'a types::InstallManifest, Arc<OutsideFiles>)>
}

impl<'a> OtherFiles<'a> {
    /// Those of the packages in the scope of `manifest`.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed packages cannot be read.
    fn of(manifest: &'a types::InstallManifest) -> anyhow::Result<Self> {
        let has_outside = manifest
            .installed_files
            .iter()
            .any(|file| !file.starts_with("${pkgstore}"))
            || package_dirs::recorded(manifest).next().is_some();
        if !has_outside {
            return Ok(Self::default());
        }
        Ok(Self {
            of: Some((manifest, outside_files(manifest.scope)?))
        })
    }

    /// Whether another package has the file at `path`, whatever links lead
    /// to its directory.
    fn have(&self, path: &std::path::Path) -> bool {
        self.of
            .as_ref()
            .is_some_and(|(manifest, files)| files.has_other(path, manifest))
    }

    /// Whether another package has the directory at `path` or a file below
    /// it, whatever links lead there.
    fn have_in(&self, path: &std::path::Path) -> bool {
        self.of
            .as_ref()
            .is_some_and(|(manifest, files)| files.has_other_in(path, manifest))
    }
}

/// The name of the recorded path `file`, without its directory.
fn file_name(file: &str) -> Option<&str> {
    file.rsplit(['/', '\\']).next()
}

/// Whether `manifest` is a sub-package that took the place of the package in
/// one piece. That one stays on record while something that stands for all of
/// it is missing, but is not installed.
fn has_replaced_whole(
    manifest: &types::InstallManifest,
    package_dir: &std::path::Path
) -> bool {
    manifest.sub_package.is_some()
        && local::find_store_manifest(&package_dir.join("latest"), None)
            .is_none()
}

/// Removes the files of the active version of an installed package (see
/// [`remove_installed`]), up to and including its `post_remove` hook.
fn remove_active_version(
    manifest: &types::InstallManifest,
    loaded: &LoadedPackage,
    package_dir: &std::path::Path,
    removal: Removal,
    quiet: bool
) -> anyhow::Result<()> {
    let scope = manifest.scope;
    let pkg = &loaded.pkg;
    let version_dir = package_dir.join(manifest.store_version());
    let sub_package = manifest.sub_package.as_deref();

    let replaced = removal == Removal::Replaced;

    if replaced {
        deactivate_replaced_services(manifest)?;
    } else {
        deactivate_services(manifest, &version_dir);
    }

    let run_hooks = pkg.hooks.as_ref().filter(|_| !replaced);
    if let Some(hooks) = run_hooks
        && let Err(e) =
            hooks::run_hooks(hooks, hooks::HookType::PreRemove, scope)
    {
        return Err(anyhow::anyhow!("Pre-remove hook failed: {e}"));
    }
    if run_hooks.is_some() {
        forget_places();
    }

    if let Some(pkg_lua_path) = &loaded.lua_path
        && !replaced
    {
        run_lua_uninstall(
            pkg_lua_path,
            loaded.from_store,
            manifest,
            &version_dir,
            scope,
            quiet
        )?;
    }

    let others = OtherFiles::of(manifest)?;
    let kept = save_changed_backups(
        manifest,
        package_dir,
        &version_dir,
        &others,
        removal,
        quiet
    )?;

    if tells(quiet) {
        println!(
            "Uninstalling '{}'...",
            sub_package
                .map_or_else(
                    || manifest.name.clone(),
                    |sub| format!("{}:{sub}", manifest.name)
                )
                .bold()
        );
    }

    // One connection for every ownership query below instead of one per
    // shim/file.
    let db_conn = match db::open_connection("local") {
        Ok(conn) => Some(conn),
        Err(e) => {
            if !quiet {
                eprintln!(
                    "{} could not open the package database ({e}); shims are \
                     removed without checking for other owners.",
                    "Warning:".yellow()
                );
            }
            None
        }
    };

    let replaced_whole = has_replaced_whole(manifest, package_dir);
    remove_shims(manifest, package_dir, replaced_whole, quiet)?;
    remove_completion_links(manifest, &version_dir, quiet)?;

    let id_of = |sub_package: Option<&str>| {
        db_conn.as_ref().and_then(|conn| {
            db::get_package_id_scoped(
                conn,
                &manifest.name,
                sub_package,
                &manifest.repo,
                &manifest.registry_handle,
                Some(scope)
            )
            .ok()
        })
    };
    // The whole package this one was split off is no other owner.
    let own_ids: Vec<i64> = id_of(sub_package)
        .into_iter()
        .chain(replaced_whole.then(|| id_of(None)).flatten())
        .collect();

    // Tried once each, when their files are gone.
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for file_path_str in &manifest.installed_files {
        let expanded = core_utils::expand_placeholders(
            file_path_str,
            &version_dir,
            scope
        )?;
        let file_path = PathBuf::from(&expanded);

        // Use symlink_metadata so links are removed even when they dangle
        // or point to a non-empty directory; only the link is deleted.
        let Ok(meta) = fs::symlink_metadata(&file_path) else {
            continue;
        };

        if kept.contains(&file_path) {
            continue;
        }

        // The database may know packages whose manifest cannot be read.
        let shared = !file_path.starts_with(&version_dir)
            && (others.have(&file_path)
                || db_conn.as_ref().is_some_and(|conn| {
                    !own_ids.is_empty()
                        && db::has_owner_besides(conn, file_path_str, &own_ids)
                            .unwrap_or(false)
                }));
        if shared {
            if tells(quiet) {
                println!(
                    "Keeping {} as it is still owned by other packages.",
                    file_path.display().to_string().dimmed()
                );
            }
            continue;
        }

        if meta.file_type().is_symlink() {
            let leads_on = file_path.is_dir();
            let _ = core_utils::remove_link(&file_path);
            if leads_on {
                forget_places();
            }
        } else if meta.is_dir() {
            // Only remove if empty to be safe
            if fs::read_dir(&file_path).is_ok_and(|mut e| e.next().is_none()) {
                let _ = fs::remove_dir(&file_path);
            }
        } else {
            let _ = fs::remove_file(&file_path);
        }
        dirs.extend(file_path.parent().map(std::path::Path::to_path_buf));
    }
    // Those packages made go wherever they are (see `package_dirs`).
    let mut made: HashSet<PathBuf> = HashSet::new();
    for (dir, _) in package_dirs::recorded(manifest) {
        made.insert(PathBuf::from(core_utils::expand_placeholders(
            dir,
            &version_dir,
            scope
        )?));
    }
    dirs.extend(made.iter().cloned());
    // The deepest first.
    for dir in dirs.iter().rev() {
        let is_gone = made.contains(dir)
            && core_utils::is_empty_dir(dir)
            && !others.have_in(dir)
            && package_dirs::remove_empty(dir);
        let inside = dir.join("file");
        core_utils::remove_empty_package_dirs(
            if is_gone { dir } else { &inside },
            |dir| others.have_in(dir)
        );
    }

    let manifest_path = version_dir.join(local::manifest_filename(sub_package));
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    let record = version_dir.join(local::archive_record_filename(sub_package));
    let _ = fs::remove_file(record);
    if let Some(package_dir) = version_dir.parent() {
        local::forget_installed(package_dir);
    }
    note_removed(manifest, false);

    // Another sub-package of the same build keeps the version directory,
    // with the package definition they share.
    if version_dir.exists() && !has_store_manifests(&version_dir) {
        if tells(quiet) {
            println!(
                "Removing empty version directory: {}",
                version_dir.display()
            );
        }
        fs::remove_dir_all(&version_dir)?;
    }

    unlink_from_dependencies(manifest, quiet);

    if let Some(hooks) = run_hooks
        && let Err(e) =
            hooks::run_hooks(hooks, hooks::HookType::PostRemove, scope)
        && !quiet
    {
        eprintln!("{} post-remove hook failed: {}", "Warning:".yellow(), e);
    }
    if run_hooks.is_some() {
        forget_places();
    }
    Ok(())
}

/// Removes the dependent links `manifest` recorded on the packages it
/// depends on.
fn unlink_from_dependencies(manifest: &types::InstallManifest, quiet: bool) {
    // `remove_dependent` also matches the install-graph shape
    // (`#handle@repo/name@version`, without the sub-package), so links
    // recorded in either format are cleaned up.
    let parent_id = local::installed_manifest_source(manifest);
    for dep_str in &manifest.installed_dependencies {
        if let Some(dep_source) = zoi_dependency_source(dep_str)
            && let Some(dep_manifest) =
                find_dependency_manifest(dep_source, manifest.scope)
        {
            match local::get_package_dir(
                dep_manifest.scope,
                &dep_manifest.registry_handle,
                &dep_manifest.repo,
                &dep_manifest.name
            ) {
                Ok(dep_pkg_dir) => {
                    if let Err(e) =
                        local::remove_dependent(&dep_pkg_dir, &parent_id)
                        && !quiet
                    {
                        eprintln!(
                            "Warning: failed to remove dependent link for \
                             {dep_source}: {e}"
                        );
                    }
                }
                Err(e) => {
                    if !quiet {
                        eprintln!(
                            "Warning: failed to get package dir for \
                             {dep_source}: {e}"
                        );
                    }
                }
            }
        }
    }
}

/// Whether a version directory still holds an install manifest (of another
/// sub-package).
#[must_use]
pub fn has_store_manifests(version_dir: &std::path::Path) -> bool {
    !store_manifest_paths(version_dir).is_empty()
}

/// The install manifests in a version directory, one per installed
/// sub-package.
fn store_manifest_paths(version_dir: &std::path::Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(version_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| local::is_store_manifest(path))
        .collect()
}
