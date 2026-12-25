//! Rollback logic for Zoi transactions.

use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::{types, utils as core_utils};
use zoi_resolver::{local, resolve};
use zoi_uninstall as uninstall;

/// Rolls back a package to its previous version.
///
/// The previous version is the highest version that is still kept in the
/// store, has a valid install manifest for the same package (and
/// sub-package), and is lower than the active version. The active version is
/// removed through the regular uninstall path and the previous one is
/// re-activated from the store: `latest`, shims, completions, dependent
/// links, database row, file index and lockfile all move to it.
///
/// Nothing is changed when the previous version cannot be restored from the
/// store alone (for example because it installed files under `${usrroot}`
/// or `${usrhome}`, which the store does not keep).
///
/// The package is looked up in every scope; a name installed in more than
/// one (or matching several packages) is ambiguous. Use [`run_installed`]
/// with the manifest of the installation to roll back instead.
///
/// # Errors
///
/// Returns an error if the package is not installed or ambiguous, no older
/// stored version exists, the previous version cannot be restored from the
/// store, or the uninstall/activation fails.
pub fn run(package_name: &str, yes: bool) -> Result<()> {
    let request = resolve::parse_source_string(package_name)?;

    let mut matches = Vec::new();
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        matches
            .extend(local::find_installed_manifests_matching(&request, scope)?);
    }
    match matches.len() {
        0 => Err(anyhow!("Package '{package_name}' is not installed.")),
        1 => {
            let current = matches.remove(0);
            run_installed(&current, yes)
        }
        _ => Err(anyhow!(
            "Ambiguous package name '{package_name}' matches multiple \
             installed packages: {}.",
            matches
                .iter()
                .map(|m| format!(
                    "{} ({:?})",
                    local::installed_manifest_source(m),
                    m.scope
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Rolls back the installed package `current_manifest` describes (in its
/// own scope) to its previous version; see [`run`].
///
/// The rollback is recorded as a transaction (and in the audit history),
/// so `zoi transaction undo` can return to the version rolled back from.
/// Configuration files the active version saved when it was removed
/// (`*.zoisave`, for the package's `backup` files) are restored into the
/// version rolled back to.
///
/// # Errors
///
/// Returns an error if no older stored version exists, the previous version
/// cannot be restored from the store, or the uninstall/activation fails.
pub fn run_installed(
    current_manifest: &types::InstallManifest,
    yes: bool
) -> Result<()> {
    run_to(current_manifest, None, yes)
}

/// [`run_installed`], to the stored build `version` (a full version,
/// `[epoch_]version-revision`) instead of the previous one if it is given.
///
/// # Errors
///
/// Returns an error if that build is not in the store or not an older one, it
/// cannot be restored from the store, or the uninstall/activation fails.
pub fn run_to(
    current_manifest: &types::InstallManifest,
    version: Option<&str>,
    yes: bool
) -> Result<()> {
    let current_manifest = current_manifest.clone();
    println!(
        "Attempting to roll back '{}'...",
        local::installed_manifest_source(&current_manifest).cyan()
    );

    let package_dir = local::get_package_dir(
        current_manifest.scope,
        &current_manifest.registry_handle,
        &current_manifest.repo,
        &current_manifest.name
    )?;

    let Some((previous_version, previous_manifest)) =
        find_previous_version(&package_dir, &current_manifest, version)
    else {
        if let Some(version) = version {
            return Err(anyhow!(
                "Version {version} of '{}' is not an older version in the \
                 store.",
                current_manifest.name
            ));
        }
        return Err(anyhow!(
            "No previous version older than {} found in the store for package \
             '{}'.",
            current_manifest.version,
            current_manifest.name
        ));
    };

    println!(
        "Rolling back from version {} to {}...",
        current_manifest.version.yellow(),
        previous_version.green()
    );

    if !yes
        && !core_utils::ask_for_confirmation("Do you want to proceed?", false)
    {
        return Err(anyhow!("Rollback aborted by user."));
    }

    let mut transaction = crate::begin()?;
    crate::record_pending(
        &mut transaction,
        crate::removal_pending(&current_manifest)?
    )?;
    let missing = crate::undo::missing_files(&current_manifest);
    zoi_core::process::note_install_started();
    if let Err(e) = uninstall::rollback_to_stored_version(
        &current_manifest,
        &previous_version,
        yes,
        false
    ) {
        if crate::undo::missing_files(&current_manifest) == missing {
            // It was refused before anything was removed.
            let _ = crate::delete_log(&transaction.id);
            return Err(e);
        }
        return Err(put_back(&transaction.id, &current_manifest, e));
    }

    // The manifest as activated (the version directory is the same).
    let previous_manifest = local::find_store_manifest(
        &package_dir.join(&previous_version),
        current_manifest.sub_package.as_deref()
    )
    .and_then(|path| local::read_store_manifest(&path).ok())
    .unwrap_or(previous_manifest);
    restore_saved_configs(&previous_manifest);

    // Recorded as moving from the version rolled back from to the one
    // rolled back to: undoing it returns to the former.
    let recorded = crate::record_operation(
        &mut transaction,
        types::TransactionOperation::Upgrade {
            old_manifest: Box::new(current_manifest.clone()),
            new_manifest: Box::new(previous_manifest)
        }
    )
    .and_then(|()| crate::commit(&transaction.id));
    if let Err(e) = recorded {
        eprintln!(
            "{} The rollback was not recorded as a transaction: {e}",
            "Warning:".yellow()
        );
    }

    println!(
        "{} Successfully rolled back {} to version {}.",
        "::".bold().green(),
        current_manifest.name.cyan(),
        previous_version.green()
    );

    Ok(())
}

/// Puts `current` back after its rollback, the transaction `id`, failed with
/// `error`. Returns the error to end with.
fn put_back(
    id: &str,
    current: &types::InstallManifest,
    error: anyhow::Error
) -> anyhow::Error {
    match crate::rollback(id) {
        Ok(()) => error.context(format!(
            "The rollback failed, and {} {} was put back",
            current.name,
            current.store_version()
        )),
        Err(e) => error.context(format!(
            "The rollback failed, and {} {} could not be put back ({e:#})",
            current.name,
            current.store_version()
        ))
    }
}

/// The build [`run_installed`] would restore in place of `current`, if an
/// older one is kept in the store.
///
/// # Errors
///
/// Returns an error if the location of the store cannot be determined.
pub fn previous_build(
    current: &types::InstallManifest
) -> Result<Option<types::InstallManifest>> {
    let package_dir = local::get_package_dir(
        current.scope,
        &current.registry_handle,
        &current.repo,
        &current.name
    )?;
    Ok(find_previous_version(&package_dir, current, None)
        .map(|(_, manifest)| manifest))
}

/// Restores the configuration files a removed version of the package saved
/// (`<file>.zoisave` in the package directory, written for each of its
/// `backup` files when it was uninstalled) into the version `manifest`
/// describes, which was just activated in its place: the changes made to
/// the configuration are kept across a rollback, as across an upgrade.
///
/// A saved file is moved into the store version directory, replacing that
/// version's own copy. One whose path is outside the store is only put back
/// when nothing is there; otherwise it is left as `.zoisave` for the
/// administrator.
pub(crate) fn restore_saved_configs(manifest: &types::InstallManifest) {
    let Some(backup_files) = &manifest.backup else {
        return;
    };
    let Ok(version_dir) = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    ) else {
        return;
    };
    let Some(package_dir) = version_dir.parent() else {
        return;
    };
    for backup_file in backup_files {
        let Ok(expanded) = core_utils::expand_placeholders(
            backup_file,
            &version_dir,
            manifest.scope
        ) else {
            continue;
        };
        let path = {
            let path = std::path::PathBuf::from(expanded);
            if path.is_absolute() {
                path
            } else {
                version_dir.join(path)
            }
        };
        let saved = uninstall::saved_config_path(
            backup_files,
            package_dir,
            &version_dir,
            &path
        );
        if !saved.is_file() {
            continue;
        }
        if !path.starts_with(&version_dir) && path.exists() {
            println!(
                "{} {} was kept; the configuration saved before the rollback \
                 is in {}.",
                "::".bold().yellow(),
                path.display(),
                saved.display()
            );
            continue;
        }
        if let Some(parent) = path.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            eprintln!(
                "{} could not restore {}: {e}",
                "Warning:".yellow(),
                path.display()
            );
            continue;
        }
        let moved = fs::rename(&saved, &path).or_else(|_| {
            fs::copy(&saved, &path).and_then(|_| fs::remove_file(&saved))
        });
        match moved {
            Ok(()) => println!("Restored configuration {}", path.display()),
            Err(e) => eprintln!(
                "{} could not restore {} from {}: {e}",
                "Warning:".yellow(),
                path.display(),
                saved.display()
            )
        }
    }
}

/// The full version (epoch, version, revision) a manifest records.
fn full_version(
    manifest: &types::InstallManifest
) -> zoi_core::version::FullVersion<'_> {
    zoi_core::version::FullVersion::new(
        manifest.epoch,
        &manifest.version,
        &manifest.revision
    )
}

/// Finds the build to roll back to: the newest stored build (by epoch,
/// version and revision) older than the active one, so an earlier revision
/// of the same version counts too. With `wanted`, only that build does.
///
/// Only real version directories are considered: entries that are not
/// directories (such as `*.zoisave` backups), hidden directories (such as
/// leftover `.tmp-install-*` staging directories), and directories without a
/// readable install manifest for the same package, sub-package, repository
/// and registry are skipped. The manifest's full version must match its
/// directory name.
fn find_previous_version(
    package_dir: &Path,
    current: &types::InstallManifest,
    wanted: Option<&str>
) -> Option<(String, types::InstallManifest)> {
    let entries = fs::read_dir(package_dir).ok()?;
    let mut candidates: Vec<(String, types::InstallManifest)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "latest" || name == "dependents" || name.starts_with('.') {
            continue;
        }
        if wanted.is_some_and(|wanted| wanted != name) {
            continue;
        }
        let version_dir = entry.path();
        // `latest` is a symlink; real version directories are not.
        if version_dir.is_symlink() || !version_dir.is_dir() {
            continue;
        }
        let Some(manifest_path) = local::find_store_manifest(
            &version_dir,
            current.sub_package.as_deref()
        ) else {
            continue;
        };
        let Ok(manifest) = local::read_store_manifest(&manifest_path) else {
            continue;
        };
        if manifest.store_version() != name
            || !manifest.name.eq_ignore_ascii_case(&current.name)
            || manifest.sub_package != current.sub_package
            || !manifest.repo.eq_ignore_ascii_case(&current.repo)
            || !manifest
                .registry_handle
                .eq_ignore_ascii_case(&current.registry_handle)
        {
            continue;
        }
        if full_version(&manifest) >= full_version(current) {
            continue;
        }
        candidates.push((name, manifest));
    }
    candidates
        .into_iter()
        .max_by(|a, b| full_version(&a.1).cmp(&full_version(&b.1)))
}
