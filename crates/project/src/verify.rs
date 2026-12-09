//! Project verification and integrity checks.
//!
//! This module provides functionality to verify that the local project
//! environment matches the state defined in `zoi.lock`. It ensures that all
//! installed packages are present, have the correct versions, and that their
//! file integrity (SHA-512) is maintained.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use zoi_core::{hash, types};
use zoi_resolver::local;

/// Verifies the cryptographic integrity of the project's local environment.
///
/// This is a critical security and reproducibility check in Specification v2.
/// It performs a three-way cross-reference between:
/// - `zoi.lock`: The record of what SHOULD be installed and its SHA-512 hash.
/// - `manifest.json`: The record of what IS recorded as installed in the store.
/// - Filesystem: The actual presence and content of files on disk.
///
/// If any file in the store has been tampered with or if a manual change was
/// made that isn't reflected in the lockfile, this function will return an
/// error.
///
/// # Errors
///
/// Returns an error if there is an integrity mismatch, a package is missing,
/// or if an installed package is not present in the lockfile.
pub fn run() -> Result<()> {
    run_with(true)
}

/// Verifies the project's store against `zoi.lock`, as [`run`] does, with
/// the per-package file hashes compared only when `check_hashes` is set.
///
/// The hashes cover each package's whole version directory, including the
/// manifest written by the install, so they only match in the store they
/// were recorded in. A lockfile brought from another checkout (as
/// `--frozen` uses it) is checked for packages and versions only.
///
/// # Errors
///
/// Returns an error if a package is missing, has another version, is not in
/// the lockfile, or (with `check_hashes`) its files do not match.
pub fn run_with(check_hashes: bool) -> Result<()> {
    println!("Verifying project integrity with zoi.lock...");

    let lockfile = crate::lockfile::read_zoi_lock()?;
    let installed_packages = local::get_installed_packages()?
        .into_iter()
        .filter(|p| p.scope == types::Scope::Project)
        .collect::<Vec<_>>();

    let mut lockfile_pkgs_map = HashMap::new();
    for (pkg_key, detail) in &lockfile.installed_packages {
        lockfile_pkgs_map.insert(pkg_key.clone(), detail);
    }

    let mut installed_pkgs_map = HashMap::new();
    for installed_pkg in &installed_packages {
        let pkg_key = if let Some(sub) = &installed_pkg.sub_package {
            format!(
                "@{}/{}:{}",
                installed_pkg.repo.trim(),
                installed_pkg.name.trim(),
                sub.trim()
            )
        } else {
            format!(
                "@{}/{}",
                installed_pkg.repo.trim(),
                installed_pkg.name.trim()
            )
        };
        installed_pkgs_map.insert(pkg_key, installed_pkg);
    }

    for (pkg_key, lock_detail) in &lockfile_pkgs_map {
        if let Some(installed_pkg) = installed_pkgs_map.get(pkg_key) {
            if installed_pkg.version != lock_detail.version {
                return Err(anyhow!(
                    "Version mismatch for '{}': lockfile requires v{}, but \
                     v{} is installed.",
                    pkg_key,
                    lock_detail.version,
                    installed_pkg.version
                ));
            }

            let package_dir = local::get_package_dir(
                types::Scope::Project,
                &lock_detail.registry,
                &lock_detail.repo,
                &installed_pkg.name
            )?;
            let version_dir =
                package_dir.join(zoi_core::version::file_version(
                    lock_detail.epoch,
                    &lock_detail.version,
                    &lock_detail.revision
                ));
            if !version_dir.exists() {
                return Err(anyhow!(
                    "Package '{pkg_key}' is missing from the project's .zoi \
                     directory, though it is in the manifest."
                ));
            }
            if !check_hashes {
                continue;
            }
            let integrity = hash::calculate_dir_hash(&version_dir)?;
            let lock_hash_only = lock_detail
                .hash
                .strip_prefix("sha512-")
                .unwrap_or(&lock_detail.hash);
            // The sub-packages of a split package share one version
            // directory, and each install records the hash the directory has
            // at that point: only the last one recorded still matches, so
            // any of them matching is enough.
            let sibling_matches =
                lockfile.installed_packages.values().any(|other| {
                    other.name == lock_detail.name
                        && other.repo == lock_detail.repo
                        && other.registry == lock_detail.registry
                        && other.epoch == lock_detail.epoch
                        && other.version == lock_detail.version
                        && other.revision == lock_detail.revision
                        && other
                            .hash
                            .strip_prefix("sha512-")
                            .unwrap_or(&other.hash)
                            == integrity
                });
            // An entry recorded without a hash has nothing to compare.
            if !lock_hash_only.is_empty()
                && integrity != lock_hash_only
                && !sibling_matches
            {
                let manifest_path = version_dir.join(local::manifest_filename(
                    lock_detail.sub_package.as_deref()
                ));

                return Err(anyhow!(
                        "Integrity check failed for '{}'. The installed files \
                         do not match the lockfile.\nExpected hash: \
                         {}\nActual hash:   {}\nManifest path: {}\nYour \
                         project is in an inconsistent state.",
                        pkg_key,
                        lock_hash_only,
                        integrity,
                        manifest_path.display()
                    ));
            }
        } else {
            use std::fmt::Write;
            let hex_key =
                pkg_key.as_bytes().iter().fold(String::new(), |mut acc, b| {
                    let _ = write!(acc, "{b:02x}");
                    acc
                });
            return Err(anyhow!(
                "Package '{pkg_key}' (hex: {hex_key}) from zoi.lock is not \
                 installed."
            ));
        }
    }

    for pkg_key in installed_pkgs_map.keys() {
        if !lockfile_pkgs_map.contains_key(pkg_key) {
            return Err(anyhow!(
                "Package '{pkg_key}' is installed in the project but is not \
                 in zoi.lock."
            ));
        }
    }

    println!("Project is consistent with zoi.lock.");
    Ok(())
}
