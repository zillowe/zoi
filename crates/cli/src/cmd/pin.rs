//! Pinning packages to specific versions.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::{config, db, local, pin, resolve, types};

/// The versions of a package a pin may name.
struct KnownVersions {
    /// What the registry offers: its index's versions, the recipe's
    /// version and its channels' versions.
    registry: Vec<String>,
    /// The builds installed or kept in a store (full versions).
    installed: Vec<String>
}

impl KnownVersions {
    /// Whether `version` (`1.2.0`, or a full `1.2.0-2`) is one of them.
    fn contains(&self, version: &str) -> bool {
        self.registry.iter().chain(&self.installed).any(|known| {
            known == version || {
                let (_, rest) = zoi_core::version::split_epoch(known);
                zoi_core::version::split_revision(rest).0 == version
            }
        })
    }

    /// Every known version, sorted and without repeats.
    fn all(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .registry
            .iter()
            .chain(&self.installed)
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

/// The versions of `pkg` the registry offers and the stores hold.
fn known_versions(
    pkg: &types::Package,
    registry_handle: Option<&str>
) -> KnownVersions {
    let mut registry = Vec::new();
    if let Some(handle) = registry_handle
        && let Ok(versions) = db::get_all_versions(handle, &pkg.name, &pkg.repo)
    {
        registry.extend(versions);
    }
    if let Some(version) = &pkg.version {
        registry.push(version.clone());
    }
    if let Some(channels) = &pkg.versions {
        for channel in channels.keys() {
            if let Ok(version) = resolve::resolve_channel(channels, channel) {
                registry.push(version);
            }
        }
    }

    let mut installed = Vec::new();
    for scope in [
        types::Scope::Project,
        types::Scope::User,
        types::Scope::System
    ] {
        let Ok(store) = local::get_store_base_dir(scope) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(store) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(&format!("-{}", pkg.name)) {
                continue;
            }
            let Ok(versions) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            for version in versions.flatten() {
                let v = version.file_name().to_string_lossy().to_string();
                if v != "latest"
                    && v != "dependents"
                    && !v.starts_with('.')
                    && version.path().is_dir()
                {
                    installed.push(v);
                }
            }
        }
    }
    KnownVersions {
        registry,
        installed
    }
}

/// Pins a package to a specific version.
///
/// This prevents the package from being updated to a newer version during
/// general upgrades, and records the version as the preferred global version
/// for the binaries the package provides.
///
/// Pinning touches two different stores, because they answer different
/// questions:
/// - `pinned.json` answers "may this package be upgraded?", which is what keeps
///   a general `zoi update` from moving it off the pinned version.
/// - The `versions:` map in `config.yaml` answers "which version should the
///   shim launch?", and is the last fallback in shim resolution after the env
///   var, plugin hook, `zoi.lua` and `.tool-versions` are consulted.
///
/// Pinning both keeps the two consistent. Setting only the first would let the
/// package stay installed at the old version while the shim still preferred a
/// newer one.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, or if the pinned
/// packages file or the user config cannot be read or written.
pub fn run(source: &str, version: &str, yes: bool) -> Result<()> {
    let (pkg, _, _, _, registry_handle, _, _) =
        resolve::resolve_package_and_version(source, None, false, yes)?;
    let mut pinned_packages = pin::get_pinned_packages()?;

    if pinned_packages.iter().any(|p| p.source == pkg.name) {
        return Err(anyhow!(
            "Package '{}' is already pinned. Unpin it first to change the \
             version.",
            pkg.name
        ));
    }

    let known = known_versions(&pkg, registry_handle.as_deref());
    if known.registry.is_empty() {
        eprintln!(
            "{} Cannot check that {} {} exists: the registry offers no \
             versions of it here (offline, or not synced). Pinning anyway.",
            "Warning:".yellow(),
            pkg.name,
            version
        );
    } else if !known.contains(version) {
        return Err(anyhow!(
            "'{}' has no version {version}. Known versions: {}.",
            pkg.name,
            known.all().join(", ")
        ));
    }

    let new_pin = pin::PinnedPackage {
        source: pkg.name.clone(),
        version: version.to_string()
    };
    pinned_packages.push(new_pin);
    pin::write_pinned_packages(&pinned_packages)?;

    // Record the preferred version for every binary the package provides. The
    // map is keyed by binary name because that is what the shim looks up. A
    // package with no declared `bins` still gets an entry under its own name,
    // which covers the common case where the binary and the package share a
    // name.
    let mut versions: HashMap<String, String> = pkg
        .bins
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|bin| (bin, version.to_string()))
        .collect();
    if versions.is_empty() {
        versions.insert(pkg.name.clone(), version.to_string());
    }
    config::update_global_versions(versions)?;

    println!("Pinned {}@{}", pkg.name.green(), version.yellow());
    Ok(())
}
