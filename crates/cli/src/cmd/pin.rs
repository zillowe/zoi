//! Pinning packages to specific versions.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::{config, db, install, local, pin, resolve, types};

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

/// What `zoi pin` was asked for, besides the package.
#[derive(Debug, Clone, Copy, Default)]
pub struct LockRequest<'a> {
    /// The version to keep (`zoi pin foo 1.2`).
    pub version: Option<&'a str>,
    /// The newest version allowed (`--max`).
    pub max: Option<&'a str>,
    /// Never install the package (`--forbid`).
    pub forbid: bool,
    /// Keep the version installed in this scope (`--scope`).
    pub scope: Option<types::Scope>
}

/// The different versions of `name` that are installed, in the scope `only` or
/// in any.
fn installed_versions(name: &str, only: Option<types::Scope>) -> Vec<String> {
    let mut versions: Vec<String> = local::get_installed_packages()
        .unwrap_or_default()
        .into_iter()
        .filter(|pkg| {
            pkg.name.eq_ignore_ascii_case(name)
                && only.is_none_or(|scope| pkg.scope == scope)
        })
        .map(|pkg| pkg.version)
        .collect();
    versions.sort();
    versions.dedup();
    versions
}

/// Locks a package (see [`LockRequest`]): `zoi pin foo [version]` keeps a
/// version (the installed one by default), `zoi pin foo@<range>` or
/// `--max <version>` allows only a range, and `--forbid` allows nothing.
/// A version written after `@` that is a plain version keeps that version.
/// An existing lock on the package is replaced.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, a version or range
/// is not valid, no version is given for a package that is not installed,
/// or the locks cannot be written.
pub fn run_lock(source: &str, request: &LockRequest, yes: bool) -> Result<()> {
    let spec = resolve::parse_source_string(source)
        .ok()
        .and_then(|req| req.version_spec);
    let base = spec
        .as_deref()
        .and_then(|spec| source.strip_suffix(&format!("@{spec}")))
        .unwrap_or(source);

    if request.forbid {
        if spec.is_some() {
            return Err(anyhow!(
                "--forbid locks out every version: name the package without \
                 one."
            ));
        }
        let name = resolve::resolve_package_and_version(base, None, true, yes)
            .map(|(pkg, ..)| pkg.name)
            .or_else(|_| resolve::parse_source_string(base).map(|r| r.name))?;
        if !installed_versions(&name, None).is_empty() {
            eprintln!(
                "{} {name} is installed: it stays, but nothing may install, \
                 update or depend on it. Remove it with: zoi uninstall {name}",
                "Note:".yellow()
            );
        }
        let bins = resolve::resolve_package_and_version(base, None, true, yes)
            .ok()
            .and_then(|(pkg, ..)| pkg.bins);
        return save_lock(
            pin::PinnedPackage {
                source: name.clone(),
                version: String::new(),
                kind: pin::LockKind::Forbid
            },
            bins.as_deref()
        )
        .map(|()| println!("Forbade {}", name.green()));
    }

    let range = match (request.max, spec.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(anyhow!(
                "Give either a version range after '@' or --max, not both."
            ));
        }
        (Some(max), None) => Some(format!("<={max}")),
        (None, Some(spec))
            if install::pubgrub::SemVersion::parse(spec).is_err() =>
        {
            Some(spec.to_string())
        }
        _ => None
    };
    if let Some(range) = range {
        install::pubgrub::requirement_range(&range)
            .map_err(|e| anyhow!("'{range}' is not a version range: {e}"))?;
        let (pkg, _, _, _, registry_handle, _, _) =
            resolve::resolve_package_and_version(base, None, false, yes)?;
        let known = known_versions(&pkg, registry_handle.as_deref());
        if !known.registry.is_empty()
            && !known.all().iter().any(|v| {
                install::pubgrub::build_in_range(v, pkg.epoch, Some(&range))
            })
        {
            eprintln!(
                "{} No known version of {} is in {range} (known: {}): nothing \
                 will be able to install it.",
                "Warning:".yellow(),
                pkg.name,
                known.all().join(", ")
            );
        }
        save_lock(
            pin::PinnedPackage {
                source: pkg.name.clone(),
                version: range.clone(),
                kind: pin::LockKind::Range
            },
            pkg.bins.as_deref()
        )?;
        println!("Held {} to {}", pkg.name.green(), range.yellow());
        return Ok(());
    }

    let version = match (request.version, spec.as_deref()) {
        (Some(v), _) | (None, Some(v)) => v.to_string(),
        (None, None) => {
            let name =
                resolve::resolve_package_and_version(base, None, true, yes)
                    .map(|(pkg, ..)| pkg.name)
                    .or_else(|_| {
                        resolve::parse_source_string(base).map(|r| r.name)
                    })?;
            match installed_versions(&name, request.scope).as_slice() {
                [version] => version.clone(),
                [] => {
                    let place = request
                        .scope
                        .map(|scope| format!(" in {scope:?} scope"))
                        .unwrap_or_default()
                        .to_lowercase();
                    return Err(anyhow!(
                        "{name} is not installed{place}, so there is no \
                         version to keep: name one (zoi pin {name} <version>)."
                    ));
                }
                several => {
                    return Err(anyhow!(
                        "Several versions of {name} are installed ({}): name \
                         the one to keep, or the scope it is in with --scope.",
                        several.join(", ")
                    ));
                }
            }
        }
    };
    run_keep(base, &version, yes, true)
}

/// Lists the locks with their kinds.
///
/// # Errors
///
/// Returns an error if the locks cannot be read.
pub fn list() -> Result<()> {
    let own = pin::get_pinned_packages()?;
    let system = pin::get_system_pinned_packages()?;
    if own.is_empty() && system.is_empty() {
        println!("No packages are pinned.");
        return Ok(());
    }
    let width = own
        .iter()
        .chain(&system)
        .map(|l| l.source.len())
        .max()
        .unwrap_or(0);
    // Root's hold the packages of the system, also when a user updates them.
    let all = own
        .iter()
        .map(|lock| (lock, ""))
        .chain(system.iter().map(|lock| (lock, "  (system)")));
    for (lock, whose) in all {
        let what = match lock.kind {
            pin::LockKind::Keep => format!("keep {}", lock.version),
            pin::LockKind::Range => format!("range {}", lock.version),
            pin::LockKind::Forbid => "forbid".to_string()
        };
        println!("{:width$}  {}{whose}", lock.source.green(), what.yellow());
    }
    Ok(())
}

/// Drops the preferred versions `zoi pin` wrote to `config.yaml` when it kept
/// a version of `name`, whose recipe declares `bins`. Without this its shims
/// would point at the old version forever.
///
/// Only the keys the package owns are removed, so another package's
/// preference stays.
///
/// # Errors
///
/// Returns an error if the user configuration cannot be read or written.
pub(crate) fn forget_kept_version(
    name: &str,
    bins: Option<&[String]>
) -> Result<()> {
    let mut config = config::read_user_config()?;
    let mut changed = false;
    match bins {
        Some(bins) if !bins.is_empty() => {
            for bin in bins {
                changed |= config.versions.remove(bin).is_some();
            }
        }
        // A package without `bins` was written under its own name.
        _ => changed = config.versions.remove(name).is_some()
    }
    if changed {
        config::write_user_config(&config)?;
    }
    Ok(())
}

/// Saves `lock`, a range or a ban, replacing the package's previous lock.
/// `bins` are the binaries its recipe declares: the version the previous
/// lock kept is no longer preferred for them.
///
/// # Errors
///
/// Returns an error if the locks or the user configuration cannot be read or
/// written.
fn save_lock(lock: pin::PinnedPackage, bins: Option<&[String]>) -> Result<()> {
    let mut locks = pin::get_pinned_packages()?;
    if locks
        .iter()
        .any(|l| l.is_for(&lock.source) && l.kind == pin::LockKind::Keep)
    {
        forget_kept_version(&lock.source, bins)?;
    }
    locks.retain(|l| !l.is_for(&lock.source));
    locks.push(lock);
    pin::write_pinned_packages(&locks)?;
    Ok(())
}

/// Pins a package to a specific version.
///
/// This keeps the package at that version for every operation that
/// resolves packages, and records the version as the preferred global
/// version for the binaries the package provides.
///
/// # Errors
///
/// Returns an error if the package cannot be resolved, or if the pinned
/// packages file or the user config cannot be read or written.
pub fn run(source: &str, version: &str, yes: bool) -> Result<()> {
    run_keep(source, version, yes, false)
}

/// Pins a package to a specific version (see [`run`]); `replace` allows
/// replacing an existing lock.
///
/// Pinning touches two different stores, because they answer different
/// questions:
/// - `pinned.json` answers "which versions may be installed?", which every
///   resolution respects (and keeps a general `zoi update` from moving it).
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
/// Returns an error if the package cannot be resolved, it is already pinned
/// and `replace` is false, the version is unknown, or the stores cannot be
/// read or written.
fn run_keep(
    source: &str,
    version: &str,
    yes: bool,
    replace: bool
) -> Result<()> {
    let (pkg, _, _, _, registry_handle, _, _) =
        resolve::resolve_package_and_version(source, None, false, yes)?;
    let mut pinned_packages = pin::get_pinned_packages()?;

    if !replace && pinned_packages.iter().any(|p| p.is_for(&pkg.name)) {
        return Err(anyhow!(
            "Package '{}' is already pinned. Unpin it first to change the \
             version.",
            pkg.name
        ));
    }
    pinned_packages.retain(|p| !p.is_for(&pkg.name));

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
        version: version.to_string(),
        kind: pin::LockKind::Keep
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
