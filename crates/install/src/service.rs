//! `zoi service`: acts on the services of installed packages.
//!
//! The service managers themselves are driven by `zoi_core::service`;
//! this module finds the services a name stands for, and lists those of
//! installed packages.

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use zoi_core::service::{self, Services, Shipped, Target, Unit, UnitStatus};
use zoi_core::types::{self, InstallManifest, Scope};
use zoi_resolver::local;
use zoi_resolver::resolve::parse_source_string;

/// What a name given to `zoi service` stands for.
#[derive(Debug, Clone)]
pub struct Found {
    /// The name as it was given.
    pub name: String,
    /// The package it was found through, or that owns the unit.
    pub package: Option<String>,
    /// Where the services are.
    pub target: Target,
    /// The services.
    pub services: Services
}

/// A service in a list.
#[derive(Debug, Clone, Serialize)]
pub struct Listed {
    /// The installed package it belongs to.
    pub package: Option<String>,
    /// Whether it is a service of the user, not of the system.
    pub user: bool,
    /// Its state.
    #[serde(flatten)]
    pub status: UnitStatus
}

/// A package as messages name it.
#[must_use]
pub fn label(manifest: &InstallManifest) -> String {
    manifest.sub_package.as_ref().map_or_else(
        || manifest.name.clone(),
        |sub| format!("{}:{sub}", manifest.name)
    )
}

/// Finds what `name` stands for: an installed package's services, else a
/// unit the service manager knows. With `user` only the services of this
/// user are looked at.
///
/// # Errors
///
/// Returns an error if there is no such package or unit, if the package
/// has no service or several that could be meant, or if the installed
/// packages or the service manager cannot be read.
pub fn resolve(name: &str, user: bool) -> Result<Found> {
    resolve_in(name, user, &local::get_installed_packages()?)
}

/// [`resolve`] among the given installed packages.
///
/// # Errors
///
/// As [`resolve`].
pub fn resolve_in(
    name: &str,
    user: bool,
    installed: &[InstallManifest]
) -> Result<Found> {
    if name.is_empty() || name.starts_with('-') {
        bail!("'{name}' is not a valid service name");
    }
    let named = matching(name, installed)?;
    // A package installed for the user has its services there, so those
    // need no --user.
    let mut reason = None;
    let managers: &[bool] = if user { &[true] } else { &[false, true] };
    for &own in managers {
        let packages: Vec<&InstallManifest> = named
            .iter()
            .copied()
            .filter(|m| user || own != (m.scope == Scope::System))
            .collect();
        let target = match Target::detect(own) {
            Ok(target) => target,
            // Users have no services here, which only matters to a package
            // installed for one.
            Err(e) if own && !user => {
                if !packages.is_empty() {
                    reason = reason.or(Some(e));
                }
                continue;
            }
            Err(e) => return Err(e)
        };
        match from_packages(name, &packages, &target) {
            Ok(Some(services)) => {
                return Ok(Found {
                    name: name.to_string(),
                    package: packages.first().map(|m| m.name.clone()),
                    target,
                    services
                });
            }
            Ok(None) => {}
            // Several to choose from ends the search; a declaration that
            // has nothing for this system does not.
            Err(e) if e.is::<Ambiguous>() => return Err(e),
            Err(e) => reason = reason.or(Some(e))
        }
    }

    let is_source = name.starts_with(['@', '#']) || name.contains(':');
    let target = Target::detect(user)?;
    if !is_source && let Some(unit) = service::find(&target, name)? {
        let package = owner(installed, &target, &unit.name).map(label);
        return Ok(Found {
            name: name.to_string(),
            package,
            target,
            services: Services {
                units: vec![unit],
                manifest: None
            }
        });
    }
    if let Some(reason) = reason {
        return Err(reason);
    }
    if !named.is_empty() {
        let for_users = !user
            && Target::detect(true).is_ok_and(|target| {
                named.iter().any(|m| service::ships_units(m, &target))
            });
        if for_users {
            bail!(
                "The services of '{name}' run for each user, not for the \
                 system: add --user"
            );
        }
        bail!("Package '{name}' is installed, but has no service");
    }
    let known = known_names(installed, &target);
    let close = closest(name, &known);
    if close.is_empty() {
        bail!("There is no package or service '{name}'");
    }
    bail!(
        "There is no package or service '{name}'. Did you mean {}?",
        close.join(", ")
    )
}

/// The installed packages `name` can mean: a bare name, `name:sub`, or a
/// full source (`@repo/name`). A bare name with an `@` is that of a unit
/// (`getty@tty1`), not of a package's version.
fn matching<'a>(
    name: &str,
    installed: &'a [InstallManifest]
) -> Result<Vec<&'a InstallManifest>> {
    if !name.starts_with(['@', '#']) {
        let (package, sub) = name
            .split_once(':')
            .map_or((name, None), |(package, sub)| (package, Some(sub)));
        return Ok(installed
            .iter()
            .filter(|m| {
                m.name == package
                    && (sub.is_none() || m.sub_package.as_deref() == sub)
            })
            .collect());
    }
    let request = parse_source_string(name)?;
    let same = |wanted: &Option<String>, has: &str| {
        wanted
            .as_ref()
            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(has))
    };
    Ok(installed
        .iter()
        .filter(|m| {
            m.name.eq_ignore_ascii_case(&request.name)
                && same(&request.handle, &m.registry_handle)
                && same(&request.repo, &m.repo)
                && (request.sub_package.is_none()
                    || m.sub_package == request.sub_package)
        })
        .collect())
}

/// A package ships several services, and none of them is the obvious one.
#[derive(Debug)]
struct Ambiguous {
    /// The package.
    package: String,
    /// Its services.
    units: Vec<String>
}

impl std::fmt::Display for Ambiguous {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "'{}' has several services: {}. Give the name of the one you mean",
            self.package,
            self.units.join(", ")
        )
    }
}

impl std::error::Error for Ambiguous {}

/// The services the (sub-)packages found under one name have for `target`:
/// the declared ones, else the obvious one of those they ship.
fn from_packages(
    name: &str,
    packages: &[&InstallManifest],
    target: &Target
) -> Result<Option<Services>> {
    let mut units: Vec<Unit> = Vec::new();
    let mut declaring = None;
    let mut reason = None;
    for manifest in packages {
        match service::declared_units(manifest, target) {
            Ok(declared) => {
                for unit in declared.into_iter().flatten() {
                    if !units.contains(&unit) {
                        units.push(unit);
                    }
                    declaring.get_or_insert_with(|| (*manifest).clone());
                }
            }
            Err(e) => reason = Some(e)
        }
    }
    if !units.is_empty() {
        return Ok(Some(Services {
            units,
            manifest: declaring
        }));
    }
    let shipped: Vec<Shipped> = packages
        .iter()
        .flat_map(|manifest| service::shipped_units(manifest, target))
        .collect();
    let package = packages.first().map_or(name, |m| m.name.as_str());
    if let Some(unit) = choose(package, &shipped)? {
        return Ok(Some(Services {
            units: vec![Unit {
                name: unit,
                generated: false
            }],
            manifest: None
        }));
    }
    reason.map_or(Ok(None), Err)
}

/// A unit's name without its type.
fn stem(unit: &str) -> &str {
    [".service", ".socket", ".timer", ".path"]
        .iter()
        .find_map(|ending| unit.strip_suffix(ending))
        .unwrap_or(unit)
}

/// The one of a package's undeclared units that its name stands for: the
/// one named like it, else the only one there is to enable, else the only
/// one. Of a service and its socket or timer that is the one that can be
/// enabled, and the service if both can.
///
/// # Errors
///
/// Returns an error that lists them if several could be meant, or if there
/// are only templates.
pub fn choose(package: &str, shipped: &[Shipped]) -> Result<Option<String>> {
    let units: Vec<&Shipped> =
        shipped.iter().filter(|unit| !unit.template).collect();
    let named: Vec<&Shipped> = units
        .iter()
        .copied()
        .filter(|unit| stem(&unit.name) == package)
        .collect();
    let enableable: Vec<&Shipped> =
        units.iter().copied().filter(|u| u.enableable).collect();
    // The first group that has any decides.
    let Some(group) = [&named, &enableable, &units]
        .into_iter()
        .find(|group| !group.is_empty())
    else {
        let Some(template) = shipped.first() else {
            return Ok(None);
        };
        let name = stem(&template.name);
        bail!(
            "'{package}' has only the template {}, which runs as an instance: \
             use '{name}NAME'",
            template.name
        );
    };
    let mut candidates: Vec<&Shipped> =
        group.iter().copied().filter(|u| u.enableable).collect();
    if candidates.is_empty() {
        candidates.clone_from(group);
    }
    let one_family = candidates.iter().all(|unit| {
        candidates
            .first()
            .is_some_and(|first| stem(&first.name) == stem(&unit.name))
    });
    let service = candidates
        .iter()
        .find(|unit| one_family && unit.name.ends_with(".service"));
    match (candidates.as_slice(), service) {
        ([only], _) => Ok(Some(only.name.clone())),
        (_, Some(service)) => Ok(Some(service.name.clone())),
        _ => Err(Ambiguous {
            package: package.to_string(),
            units: candidates.iter().map(|u| u.name.clone()).collect()
        }
        .into())
    }
}

/// The installed package that has the file of a unit, or the template it is
/// an instance of.
fn owner<'a>(
    installed: &'a [InstallManifest],
    target: &Target,
    unit: &str
) -> Option<&'a InstallManifest> {
    let template = unit.split_once('@').and_then(|(name, instance)| {
        let (_, kind) = instance.rsplit_once('.')?;
        Some(format!("{name}@.{kind}"))
    });
    installed
        .iter()
        .filter(|m| target.is_user() || m.scope == Scope::System)
        .find(|manifest| {
            service::unit_files(manifest, target)
                .any(|name| name == unit || Some(name) == template.as_deref())
                || service::declared_units(manifest, target)
                    .ok()
                    .flatten()
                    .is_some_and(|units| units.iter().any(|u| u.name == unit))
        })
}

/// The names that can be given to `zoi service`: installed packages with
/// services, and units (services without their ending).
#[must_use]
pub fn known_names(
    installed: &[InstallManifest],
    target: &Target
) -> Vec<String> {
    let mut names: Vec<String> = installed
        .iter()
        .filter(|m| target.is_user() || m.scope == Scope::System)
        .filter(|m| m.service.is_some() || service::ships_units(m, target))
        .map(|m| m.name.clone())
        .chain(service::names(target).into_iter().map(|unit| {
            unit.strip_suffix(".service")
                .map_or(unit.clone(), ToString::to_string)
        }))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The names most like the one that was given, the closest first.
#[must_use]
pub fn closest(name: &str, known: &[String]) -> Vec<String> {
    let wanted = stem(name).to_lowercase();
    let mut close: Vec<(usize, &String)> = known
        .iter()
        .filter_map(|known| {
            let candidate = stem(known).to_lowercase();
            let distance = distance(&wanted, &candidate);
            let contains = wanted.len() >= 3 && candidate.contains(&wanted);
            (contains || distance <= (wanted.len() / 3).max(1))
                .then_some((distance, known))
        })
        .collect();
    close.sort();
    close
        .into_iter()
        .take(3)
        .map(|(_, name)| name.clone())
        .collect()
}

/// How many letters must be added, removed or changed to turn `a` into `b`.
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for (i, from) in a.chars().enumerate() {
        let mut next = vec![i + 1];
        let mut left = i + 1;
        for (to, pair) in b.chars().zip(row.windows(2)) {
            let [diagonal, above] = pair else {
                continue;
            };
            left = (diagonal + usize::from(from != to))
                .min(above + 1)
                .min(left + 1);
            next.push(left);
        }
        row = next;
    }
    row.last().copied().unwrap_or_default()
}

/// Lists services: those of installed packages, declared or found, or
/// (`all`) every one the service manager knows. With `user` only those of
/// this user; without it, the services of packages installed for the user
/// are listed with the system's.
///
/// # Errors
///
/// Returns an error if the installed packages or the service manager cannot
/// be read.
pub fn list(user: bool, all: bool) -> Result<Vec<Listed>> {
    let installed = local::get_installed_packages()?;
    let target = Target::detect(user)?;
    if all {
        let owners = owners(&installed, &target);
        return Ok(service::all(&target)?
            .into_iter()
            .map(|status| Listed {
                package: owners.get(&status.unit).cloned(),
                user,
                status
            })
            .collect());
    }
    let mut listed = list_packages(&installed, &target)?;
    // Not every manager has services of users.
    if !user && let Ok(target) = Target::detect(true) {
        let own: Vec<InstallManifest> = installed
            .into_iter()
            .filter(|m| m.scope != Scope::System)
            .collect();
        match list_packages(&own, &target) {
            Ok(services) => listed.extend(services),
            // Root, or a login without a session, has no such manager.
            Err(e) => eprintln!("Warning: your own services: {e:#}")
        }
    }
    Ok(listed)
}

/// The names of the units of a package: what it declares for `target`, and
/// what else it ships that can be enabled.
fn units_of_package(manifest: &InstallManifest, target: &Target) -> Vec<Unit> {
    // One without a service for this system has none to list.
    let mut units = service::declared_units(manifest, target)
        .ok()
        .flatten()
        .unwrap_or_default();
    for shipped in service::shipped_units(manifest, target) {
        let known = units.iter().any(|unit| unit.name == shipped.name);
        if shipped.enableable && !shipped.template && !known {
            units.push(Unit {
                name: shipped.name,
                generated: false
            });
        }
    }
    units
}

/// The services of the given packages, with their state.
fn list_packages(
    installed: &[InstallManifest],
    target: &Target
) -> Result<Vec<Listed>> {
    let mut units: Vec<Unit> = Vec::new();
    let mut packages = Vec::new();
    for manifest in installed
        .iter()
        .filter(|m| target.is_user() || m.scope == Scope::System)
    {
        for unit in units_of_package(manifest, target) {
            if !units.contains(&unit) {
                units.push(unit);
                packages.push(label(manifest));
            }
        }
    }
    let statuses = service::statuses(target, &units)?;
    Ok(packages
        .into_iter()
        .zip(statuses)
        .map(|(package, status)| Listed {
            package: Some(package),
            user: target.is_user(),
            status
        })
        .collect())
}

/// Which package each unit belongs to.
fn owners(
    installed: &[InstallManifest],
    target: &Target
) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    for manifest in installed
        .iter()
        .filter(|m| target.is_user() || m.scope == Scope::System)
    {
        let declared = service::declared_units(manifest, target)
            .ok()
            .flatten()
            .unwrap_or_default();
        for unit in service::unit_files(manifest, target)
            .map(ToString::to_string)
            .chain(declared.into_iter().map(|unit| unit.name))
        {
            owners.entry(unit).or_insert_with(|| label(manifest));
        }
    }
    owners
}

/// What a package that is installed takes the place of.
#[derive(Default, Serialize, Deserialize)]
pub struct Before {
    /// Its version that was installed.
    pub previous: Option<InstallManifest>,
    /// The packages it replaces, which are still installed.
    pub replaced: Vec<InstallManifest>
}

/// Sets up an installed package's services: `zoi_core::service::upgrade` when
/// there was a version of it, else `activate`, or `activate_in_place` when it
/// replaces packages.
///
/// # Errors
///
/// Returns an error if a service cannot be set up.
pub fn activate(
    manifest: &InstallManifest,
    before: &Before,
    fresh: bool
) -> Result<()> {
    if let Some(previous) = &before.previous {
        service::upgrade(manifest, previous)
    } else if fresh {
        service::activate_in_place(manifest, &before.replaced)
    } else {
        service::activate(manifest, false)
    }
}

/// Sets up an installed package's services (see [`activate`]), reporting a
/// failure as a warning: the package is installed either way.
pub fn activate_or_warn(
    manifest: &types::InstallManifest,
    before: &Before,
    fresh: bool
) {
    if let Err(e) = activate(manifest, before, fresh) {
        eprintln!(
            "Warning: could not set up the service of '{}': {e}",
            manifest.name
        );
    }
}
