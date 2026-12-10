//! Uninstallation logic for Zoi packages.
//!
//! This crate handles the safe removal of packages, including cleaning up
//! binaries, completion scripts, service units, and dependency management.

/// Logic for automatically removing unused dependencies.
pub mod autoremove;

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use anyhow::anyhow;
use colored::Colorize;
use mlua::Lua;
use zoi_core::{recorder, types, utils as core_utils};
use zoi_db as db;
use zoi_deps as dependencies;
use zoi_hooks as hooks;
use zoi_resolver::{local, resolve};
use zoi_telemetry as telemetry;

/// Gets the root directory for binaries based on the installation scope.
fn get_bin_root(scope: types::Scope) -> anyhow::Result<PathBuf> {
    match scope {
        types::Scope::User => core_utils::get_user_bin_dir(),
        types::Scope::System => Ok(core_utils::get_system_bin_dir()),
        types::Scope::Project => {
            let current_dir = std::env::current_dir()?;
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
    let mut matches =
        local::find_installed_manifests_matching(&request, scope).ok()?;
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

/// Returns the source string of an installed manifest without its version
/// pin (`#handle@repo/name[:sub]`).
fn unversioned_manifest_source(manifest: &types::InstallManifest) -> String {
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

/// Handles a collection's dependencies before the collection itself is
/// removed.
///
/// With `cascade` (a normal uninstall) the collection's `zoi:` dependencies
/// are uninstalled, except those other packages still need. Without it
/// (transaction rollback) only the collection's own dependent links are
/// dropped: rollback removes exactly the packages the transaction installed,
/// each as its own step, and must never remove one installed before it.
///
/// The collection itself is then removed like any other package, so its
/// other sub-packages and stored versions are left alone.
fn remove_collection_dependencies(
    manifest: &types::InstallManifest,
    scope: types::Scope,
    yes: bool,
    quiet: bool,
    cascade: bool
) {
    let dependencies_to_uninstall = &manifest.installed_dependencies;

    if !cascade {
        drop_collection_links(manifest, scope, quiet);
    } else if dependencies_to_uninstall.is_empty() {
        if !quiet {
            println!("Collection has no dependencies to uninstall.");
        }
    } else {
        if !quiet {
            println!("Uninstalling dependencies of the collection...");
        }
        let collection_id = local::installed_manifest_source(manifest);
        for dep_str in dependencies_to_uninstall {
            let Ok(dep) = dependencies::parse_dependency_string(dep_str) else {
                continue;
            };

            if dep.manager != "zoi" {
                // The install manifest does not record whether Zoi installed
                // a native package or it was already present on the host, so
                // removing it could take out a package the user (or another
                // program) relies on. Leave native packages alone.
                if !quiet {
                    println!(
                        "{} Keeping native dependency {} ({}): Zoi does not \
                         record whether it installed it, so it is not \
                         removed. Remove it with your system package manager \
                         if it is no longer needed.",
                        "Note:".yellow(),
                        dep.package.cyan(),
                        dep.manager.yellow()
                    );
                }
                continue;
            }

            if !quiet {
                println!(
                    "\n{} Uninstalling zoi dependency: {}...",
                    "::".bold().blue(),
                    dep_str.bold()
                );
            }

            let dep_source = zoi_dependency_source(dep_str).unwrap_or(dep_str);
            let dep_manifest = find_dependency_manifest(dep_source, scope);

            // Drop the collection's own dependent link first, otherwise the
            // dependency always looks "in use" (by this collection) and the
            // uninstall below is refused. Links held by other packages stay,
            // so shared dependencies are still protected.
            if let Some(dep_manifest) = &dep_manifest
                && let Err(e) = local::get_package_dir(
                    dep_manifest.scope,
                    &dep_manifest.registry_handle,
                    &dep_manifest.repo,
                    &dep_manifest.name
                )
                .and_then(|dep_dir| {
                    local::remove_dependent(&dep_dir, &collection_id)
                })
                && !quiet
            {
                eprintln!(
                    "{} failed to remove dependent link for {}: {}",
                    "Warning:".yellow(),
                    dep_source,
                    e
                );
            }

            // Uninstall by identity without the version pin: a pinned
            // uninstall of the active version would re-activate an older
            // stored version instead of removing the dependency.
            let target = dep_manifest.as_ref().map_or_else(
                || dep_source.to_string(),
                unversioned_manifest_source
            );
            if let Err(e) = run(&target, Some(scope), yes, quiet, false)
                && !quiet
            {
                eprintln!(
                    "{} Could not uninstall dependency '{dep_str}': {e}",
                    "Warning:".yellow()
                );
            }
        }
    }
}

/// Removes the dependent links a collection holds on its `zoi:`
/// dependencies, without uninstalling them.
fn drop_collection_links(
    manifest: &types::InstallManifest,
    scope: types::Scope,
    quiet: bool
) {
    let collection_id = local::installed_manifest_source(manifest);
    for dep_str in &manifest.installed_dependencies {
        let Some(dep_source) = zoi_dependency_source(dep_str) else {
            continue;
        };
        let Some(dep_manifest) = find_dependency_manifest(dep_source, scope)
        else {
            continue;
        };
        if let Err(e) = local::get_package_dir(
            dep_manifest.scope,
            &dep_manifest.registry_handle,
            &dep_manifest.repo,
            &dep_manifest.name
        )
        .and_then(|dep_dir| local::remove_dependent(&dep_dir, &collection_id))
            && !quiet
        {
            eprintln!(
                "{} failed to remove dependent link for {}: {}",
                "Warning:".yellow(),
                dep_source,
                e
            );
        }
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
/// - It is idempotent: a package that is no longer installed, or now active at
///   another version, counts as already rolled back. Re-running an incomplete
///   rollback therefore converges instead of failing again.
///
/// # Errors
///
/// Returns an error if the package is still installed at this version and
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
    if active.version != manifest.version
        || active.sub_package != manifest.sub_package
    {
        return Ok(());
    }

    run_with_options(
        &local::installed_manifest_source(manifest),
        Some(manifest.scope),
        true,
        quiet,
        false,
        &RunOptions {
            keep_dependents: true,
            activate_version: None
        }
    )
    .map(|_| ())
}

/// Removes the version an upgrade installed, as the first half of rolling
/// the upgrade back; the caller then restores the previous version.
///
/// Dependents do not block it: they depended on the package before the
/// upgrade too and are served again once the old version is restored.
/// Idempotent like [`rollback_install`].
///
/// # Errors
///
/// Returns an error if the new version is still active and cannot be
/// removed.
pub fn rollback_upgrade_removal(
    new_manifest: &types::InstallManifest,
    quiet: bool
) -> anyhow::Result<()> {
    rollback_install(new_manifest, quiet)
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
        if name == "latest" || name == "dependents" {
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
            for (stored_version, manifest) in list_stored_version_manifests(
                &package_dir,
                request.sub_package.as_deref()
            ) {
                if stored_version != version {
                    continue;
                }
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
                return Some((manifest, scope));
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

/// Removes a non-active stored version directory without touching the active
/// install (shims, database, lockfile).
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
    let legacy_path = version_dir.join(format!(
        "manifest{}.yaml",
        sub_package.map_or_else(String::new, |sub| format!("-{sub}"))
    ));
    if legacy_path != manifest_path && legacy_path.exists() {
        fs::remove_file(&legacy_path)?;
    }
    // Remove the stored source snapshot for this version as well, unless
    // another sub-package of the build still uses it.
    let source_path = version_dir.join("package.pkg.lua");
    if source_path.exists() && !has_store_manifests(&version_dir) {
        let _ = fs::remove_file(&source_path);
    }
    if version_dir.exists() {
        let is_empty =
            fs::read_dir(&version_dir).is_ok_and(|mut e| e.next().is_none());
        if is_empty {
            fs::remove_dir_all(&version_dir)?;
        } else if !quiet {
            println!(
                "Keeping non-empty version directory: {}",
                version_dir.display()
            );
        }
    }
    Ok(manifest)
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
        } else if !quiet {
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
/// [`staged_completions`]) that point into `version_dir`: the links in the
/// shells' directories (`<completions dir>/<file>`), and those of the layout
/// older versions of Zoi used (`<completions dir>/<package>/<file>`), whose
/// directory goes when left empty. Links of other sub-packages and other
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
        let mut links =
            vec![core_utils::get_completions_dir(scope, &shell)?.join(&file)];
        let legacy_dirs: Vec<PathBuf> =
            core_utils::legacy_completions_dirs(scope, &shell)
                .into_iter()
                .map(|dir| dir.join(&manifest.name))
                .collect();
        links.extend(legacy_dirs.iter().map(|dir| dir.join(&file)));
        for link in links {
            if !points_here(&link) {
                continue;
            }
            if !quiet {
                println!(
                    "Removing {} completion {}...",
                    shell.cyan(),
                    link.display()
                );
            }
            fs::remove_file(&link)?;
        }
        for dir in legacy_dirs {
            if fs::read_dir(&dir).is_ok_and(|mut e| e.next().is_none()) {
                let _ = fs::remove_dir(&dir);
            }
        }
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
        // Current archives stage completions under `<version>/shell/<shell>/`,
        // older ones under `<version>/data/shell/<shell>/`; try both.
        let candidates = [
            version_dir.join("shell").join(&shell).join(&file),
            version_dir
                .join("data")
                .join("shell")
                .join(&shell)
                .join(&file)
        ];
        let Some(store_path) = candidates.iter().find(|p| p.is_file()) else {
            if !quiet {
                eprintln!(
                    "{} completion source for {} not found in store, skipping.",
                    "Warning:".yellow(),
                    file.cyan()
                );
            }
            continue;
        };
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
                core_utils::symlink_file(store_path, &link_path)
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
    // Persist through the canonical writer as well so JSON/legacy twins and
    // symlink handling stay consistent with installs.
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

/// Records an activated stored version (see [`activate_stored_files`]) in
/// the database and the lockfile, so it becomes the recorded install.
fn record_activated_version(
    scope: types::Scope,
    version: &str,
    manifest: &types::InstallManifest,
    quiet: bool
) {
    let version_dir = local::get_package_dir(
        scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name
    )
    .map(|dir| dir.join(version))
    .unwrap_or_default();
    let pkg = load_stored_package(&version_dir, manifest);
    if let Ok(conn) = db::open_connection("local")
        && let Ok(pkg_id) = db::update_package(
            &conn,
            &pkg,
            &manifest.registry_handle,
            Some(scope),
            manifest.sub_package.as_deref(),
            Some(&manifest.reason)
        )
    {
        let _ = db::clear_package_files(&conn, pkg_id);
        let _ =
            db::index_package_files(&conn, pkg_id, &manifest.installed_files);
    }
    if let Err(e) = recorder::record_package(
        &pkg,
        &manifest.reason,
        &manifest.installed_dependencies,
        &manifest.registry_handle,
        &manifest.repo_type,
        &manifest.chosen_options,
        &manifest.chosen_optionals,
        manifest.sub_package.as_deref(),
        "",
        None
    ) && !quiet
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
            keep_dependents: true,
            activate_version: Some(target_version)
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
    run_with_options(
        &local::installed_manifest_source(manifest),
        Some(manifest.scope),
        yes,
        quiet,
        false,
        &RunOptions {
            keep_dependents: true,
            activate_version: None
        }
    )
    .map(|_| ())
}

/// Internal knobs for [`run_with_options`].
#[derive(Debug, Default)]
struct RunOptions<'a> {
    /// Do not refuse when other packages depend on this one. Used by
    /// rollback, where the package stays installed.
    keep_dependents: bool,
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
                    "Package '{}' is ambiguous in {:?} scope. Use an explicit \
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

    if let Ok(uninstall_fn) = lua.globals().get::<mlua::Function>("uninstall") {
        if !quiet {
            println!("Running uninstall() script...");
        }
        uninstall_fn
            .call::<()>(())
            .map_err(|e| anyhow!(e.to_string()))?;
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
                    if !quiet {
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
            let dependents = local::get_dependents(&package_dir)?;
            if !dependents.is_empty() {
                return Err(anyhow::anyhow!(
                    "Cannot uninstall '{}' because other packages depend on \
                     it:\n  -{}\n\nPlease uninstall these packages first.",
                    manifest.name,
                    dependents.join("\n  - ")
                ));
            }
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
    // The removal itself loads it again where it runs (as root for a
    // system package).
    let LoadedPackage { pkg, .. } =
        load_installed_package(&manifest, yes, quiet)?;

    let is_collection = pkg.package_type == types::PackageType::Collection;
    if is_collection && !quiet {
        println!("Uninstalling collection '{}'...", pkg.name.bold());
    }

    if dry_run {
        return Ok(manifest);
    }

    let handle = manifest.registry_handle.as_str();
    let package_dir =
        local::get_package_dir(scope, handle, &pkg.repo, &pkg.name)?;

    // Checked before a collection touches its dependencies, so a refused
    // uninstall leaves everything as it was.
    // A link left by an install that failed before its package was
    // installed names nothing and does not count.
    let dependents: Vec<String> = local::get_dependents(&package_dir)?
        .into_iter()
        .filter(|id| local::dependent_is_installed(id, scope))
        .collect();
    if !opts.keep_dependents && !dependents.is_empty() {
        return Err(anyhow::anyhow!(
            "Cannot uninstall '{}' because other packages depend on it:\n  \
             -{}\n\nPlease uninstall these packages first.",
            pkg.name,
            dependents.join("\n  - ")
        ));
    }

    // A collection installs no files of its own. After its dependencies are
    // handled it goes through the same removal as any package, which keeps
    // its other sub-packages and stored versions (it used to delete the
    // whole package directory).
    if is_collection {
        remove_collection_dependencies(
            &manifest,
            scope,
            yes,
            quiet,
            !opts.keep_dependents
        );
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

    if core_utils::system_scope_needs_escalation(scope) {
        remove_escalated(&manifest, activate, yes, quiet)?;
    } else {
        remove_installed(&manifest, activate, yes, quiet)?;
    }

    if let Some((version, activated)) = &activation {
        record_activated_version(scope, version, activated, quiet);
        if let Ok(true) = telemetry::posthog_capture_event(
            "uninstall",
            &pkg,
            env!("CARGO_PKG_VERSION"),
            &manifest.registry_handle,
            None
        ) && !quiet
        {
            println!("{} telemetry queued", "Info:".green());
        }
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

    if !quiet {
        println!("Removed manifest for '{}'.", pkg.name);
    }

    if let Ok(true) = telemetry::posthog_capture_event(
        "uninstall",
        &pkg,
        env!("CARGO_PKG_VERSION"),
        &manifest.registry_handle,
        None
    ) && !quiet
    {
        println!("{} telemetry queued", "Info:".green());
    }

    Ok(manifest)
}

/// The stored version to activate once the active version of `manifest` is
/// removed: `requested` (rollback), or with a version-pinned uninstall
/// (`pinned`) the newest other stored version. `None` removes the package
/// completely.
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
    Ok(if pinned { remaining.pop() } else { None })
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
    yes: bool,
    quiet: bool
) -> anyhow::Result<()> {
    let escalator = core_utils::get_privilege_escalator().ok_or_else(|| {
        anyhow!(
            "Root privileges required to remove system package, but neither \
             'sudo' nor 'doas' was found."
        )
    })?;
    if !quiet {
        println!(
            "{} Escalating to root via {} to remove system package...",
            "::".bold().blue(),
            escalator
        );
    }
    let mut temp_file = tempfile::NamedTempFile::new()?;
    temp_file.write_all(serde_json::to_string(manifest)?.as_bytes())?;

    let mut cmd = std::process::Command::new(escalator);
    cmd.arg(std::env::current_exe()?);
    // The helper removes from the same root as this process.
    if let Some(root) = zoi_core::sysroot::get_sysroot() {
        cmd.arg("--root").arg(root);
    }
    cmd.arg("helper").arg("elevate-uninstall");
    cmd.arg("--manifest-json").arg(temp_file.path());
    if let Some(version) = activate {
        cmd.arg("--activate").arg(version);
    }
    if yes {
        cmd.arg("--yes");
    }
    if quiet {
        cmd.arg("--quiet");
    }
    let status = cmd
        .status()
        .map_err(|e| anyhow!("Failed to spawn privilege escalator: {e}"))?;
    if !status.success() {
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
/// links, and the `post_remove` hook. The database and the lockfile are left
/// to the caller. It never escalates: `zoi helper elevate-uninstall` runs it
/// as root for a system package.
///
/// # Errors
///
/// Returns an error if the `pre_remove` hook or the `uninstall()` script
/// fails, a file cannot be removed, or `activate` is not in the store.
pub fn remove_installed(
    manifest: &types::InstallManifest,
    activate: Option<&str>,
    yes: bool,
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
    let loaded = load_installed_package(manifest, yes, quiet)?;
    remove_active_version(manifest, &loaded, &package_dir, quiet)?;

    let Some((version, stored)) = target else {
        remove_remaining_versions(
            &package_dir,
            manifest.sub_package.as_deref(),
            quiet
        );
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
    activate_stored_files(&package_dir, scope, &version, &stored, quiet)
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
        if !quiet {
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
            let _ = fs::remove_file(&path);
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
fn save_changed_backups(
    manifest: &types::InstallManifest,
    package_dir: &std::path::Path,
    version_dir: &std::path::Path,
    quiet: bool
) -> anyhow::Result<()> {
    let Some(backup_files) = &manifest.backup else {
        return Ok(());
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
        let zoinew = core_utils::zoinew_path(&path);
        if fs::symlink_metadata(&zoinew).is_ok_and(|m| m.is_file()) {
            let _ = fs::remove_file(&zoinew);
        }
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            continue;
        }
        if backup_unchanged(manifest, entry, &path, version_dir) {
            continue;
        }
        let in_store = path.starts_with(version_dir);
        let dest = if in_store {
            let name = path
                .file_name()
                .ok_or_else(|| anyhow!("Invalid backup source name"))?
                .to_string_lossy();
            package_dir.join(format!("{name}.zoisave"))
        } else {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(".zoisave");
            path.with_file_name(name)
        };
        if !quiet {
            println!("Saving {} to {}", path.display(), dest.display());
        }
        // Copy and remove: the store may be on another filesystem.
        match fs::copy(&path, &dest) {
            Ok(_) => {
                let _ = fs::remove_file(&path);
            }
            Err(e) => {
                if !quiet {
                    eprintln!(
                        "Warning: failed to save {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }
    Ok(())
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
    let pristine = core_utils::backup_original_path(version_dir, path);
    let legacy = core_utils::legacy_backup_original_path(path);
    for original in [pristine, legacy] {
        if original.is_file() {
            return fs::read(&original).ok() == fs::read(path).ok();
        }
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
/// another package or the system put there, is left alone.
fn remove_shims(
    manifest: &types::InstallManifest,
    package_dir: &std::path::Path,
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
                            && p.sub_package == manifest.sub_package
                            && p.repo == manifest.repo
                            && p.registry.as_deref()
                                == Some(manifest.registry_handle.as_str()))
                    })
                }
            )
        });
        if provided_by_others {
            if !quiet {
                println!(
                    "Keeping shim for {} as it is still provided by other \
                     packages.",
                    bin.cyan()
                );
            }
            continue;
        }
        if !quiet {
            println!(
                "Removing shim for {} from {}...",
                bin.cyan(),
                link.display()
            );
        }
        fs::remove_file(&link)?;
    }
    Ok(())
}

/// Removes the files of the active version of an installed package (see
/// [`remove_installed`]), up to and including its `post_remove` hook.
fn remove_active_version(
    manifest: &types::InstallManifest,
    loaded: &LoadedPackage,
    package_dir: &std::path::Path,
    quiet: bool
) -> anyhow::Result<()> {
    let scope = manifest.scope;
    let pkg = &loaded.pkg;
    let version_dir = package_dir.join(manifest.store_version());
    let sub_package = manifest.sub_package.as_deref();

    deactivate_services(manifest, &version_dir);

    if let Some(hooks) = &pkg.hooks
        && let Err(e) =
            hooks::run_hooks(hooks, hooks::HookType::PreRemove, scope)
    {
        return Err(anyhow::anyhow!("Pre-remove hook failed: {e}"));
    }

    if let Some(pkg_lua_path) = &loaded.lua_path {
        run_lua_uninstall(
            pkg_lua_path,
            loaded.from_store,
            manifest,
            &version_dir,
            scope,
            quiet
        )?;
    }

    save_changed_backups(manifest, package_dir, &version_dir, quiet)?;

    if !quiet {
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
                    "{} could not open the package database ({e}); shims and \
                     files are removed without checking for other owners.",
                    "Warning:".yellow()
                );
            }
            None
        }
    };

    remove_shims(manifest, package_dir, quiet)?;
    remove_completion_links(manifest, &version_dir, quiet)?;

    let pkg_id = db_conn.as_ref().and_then(|conn| {
        db::get_package_id_scoped(
            conn,
            &manifest.name,
            sub_package,
            &manifest.repo,
            &manifest.registry_handle,
            Some(scope)
        )
        .ok()
    });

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

        if let (Some(conn), Some(pkg_id)) = (db_conn.as_ref(), pkg_id)
            && let Ok(true) = db::has_other_owners(conn, file_path_str, pkg_id)
        {
            if !quiet {
                println!(
                    "Keeping {} as it is still owned by other packages.",
                    file_path.display().to_string().dimmed()
                );
            }
            continue;
        }

        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&file_path);
        } else if meta.is_dir() {
            // Only remove if empty to be safe
            if fs::read_dir(&file_path).is_ok_and(|mut e| e.next().is_none()) {
                let _ = fs::remove_dir(&file_path);
            }
        } else {
            let _ = fs::remove_file(&file_path);
        }
    }

    let manifest_path = version_dir.join(local::manifest_filename(sub_package));
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    // Remove the legacy YAML twin if an old install left one behind.
    let legacy_path = version_dir.join(format!(
        "manifest{}.yaml",
        sub_package.map_or_else(String::new, |sub| format!("-{sub}"))
    ));
    if legacy_path != manifest_path && legacy_path.exists() {
        fs::remove_file(legacy_path)?;
    }
    if let Some(package_dir) = version_dir.parent() {
        local::forget_installed(package_dir);
    }

    // Another sub-package of the same build keeps the version directory,
    // with the package definition they share.
    if version_dir.exists() && !has_store_manifests(&version_dir) {
        if !quiet {
            println!(
                "Removing empty version directory: {}",
                version_dir.display()
            );
        }
        fs::remove_dir_all(&version_dir)?;
    }

    // `remove_dependent` also matches the install-graph shape
    // (`#handle@repo/name@version`, without the sub-package), so links
    // recorded in either format are cleaned up.
    let parent_id = local::installed_manifest_source(manifest);
    for dep_str in &manifest.installed_dependencies {
        if let Some(dep_source) = zoi_dependency_source(dep_str)
            && let Some(dep_manifest) =
                find_dependency_manifest(dep_source, scope)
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

    if let Some(hooks) = &pkg.hooks
        && let Err(e) =
            hooks::run_hooks(hooks, hooks::HookType::PostRemove, scope)
        && !quiet
    {
        eprintln!("{} post-remove hook failed: {}", "Warning:".yellow(), e);
    }
    Ok(())
}

/// Whether a version directory still holds an install manifest (of another
/// sub-package).
fn has_store_manifests(version_dir: &std::path::Path) -> bool {
    fs::read_dir(version_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with("manifest")
                && std::path::Path::new(&name).extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("json")
                        || ext.eq_ignore_ascii_case("yaml")
                })
        })
    })
}
