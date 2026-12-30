//! The `protect` and `unprotect` commands: which packages of the system are
//! only removed when someone insists (see [`zoi_uninstall::protected`]).
//!
//! They edit two lists in the system's `config.yaml`: `protected_packages`,
//! and `unprotected_packages` for those whose recipe protects them. What a
//! user's own configuration protects, that user can take back.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use colored::Colorize;
use serde_json::{Value, json};
use zoi_core::config_settings::{self as settings, Setting};
use zoi_resolver::resolve::PackageRequest;
use zoi_uninstall::plan::{Installed, asks_for};
use zoi_uninstall::protected::{Protection, Why, short_name};

use crate::pkg::types::{Config, InstallManifest, InstallReason, Scope};
use crate::pkg::{config, local, resolve};

/// The setting with what is protected.
const PROTECTED: &str = "protected_packages";

/// The setting with what is not, although a recipe says so.
const UNPROTECTED: &str = "unprotected_packages";

/// A package as it was named, and what it stands for.
struct Named<'a> {
    /// The request.
    request: PackageRequest,
    /// The packages of the system it asks for.
    installed: Vec<&'a InstallManifest>,
    /// How a setting names it.
    entry: String
}

/// Reads `source`, which stands for some of the packages `system`.
fn named<'a>(source: &str, system: &'a [InstallManifest]) -> Result<Named<'a>> {
    let request = resolve::parse_source_string(source)?;
    if request.version_spec.is_some() {
        bail!(
            "Name '{source}' without a version: every version is protected. \
             To keep a version, use 'zoi pin'."
        );
    }
    let installed: Vec<_> =
        system.iter().filter(|m| asks_for(&request, m)).collect();
    // With the repository, so that it does not mean another one later.
    let repo = request
        .repo
        .clone()
        .or_else(|| installed.first().map(|m| m.repo.clone()));
    let name = installed.first().map_or(&request.name, |m| &m.name);
    let mut entry = repo.map_or_else(
        || name.clone(),
        |repo| {
            let handle = request
                .handle
                .as_ref()
                .map_or_else(String::new, |handle| format!("#{handle}"));
            format!("{handle}@{repo}/{name}")
        }
    );
    if let Some(sub) = &request.sub_package {
        entry.push(':');
        entry.push_str(sub);
    }
    Ok(Named {
        request,
        installed,
        entry
    })
}

/// Whether `entry` of a setting names the same package as `request`.
fn is_entry(entry: &str, request: &PackageRequest) -> bool {
    /// Whether both say the same, or one says nothing.
    fn fits(a: Option<&String>, b: Option<&String>) -> bool {
        a.zip(b).is_none_or(|(a, b)| a.eq_ignore_ascii_case(b))
    }
    let sub = |request: &PackageRequest| {
        request.sub_package.clone().filter(|sub| sub != "main")
    };
    resolve::parse_source_string(entry).is_ok_and(|known| {
        known.name.eq_ignore_ascii_case(&request.name)
            && fits(known.repo.as_ref(), request.repo.as_ref())
            && fits(known.handle.as_ref(), request.handle.as_ref())
            && sub(&known) == sub(request)
    })
}

/// The setting `key`.
fn setting(key: &str) -> Result<&'static Setting> {
    Setting::find(key).ok_or_else(|| anyhow!("There is no setting '{key}'"))
}

/// What the file at `path` lists under `key`.
fn read_list(path: &Path, key: &str) -> Result<Vec<String>> {
    Ok(settings::own_value(path, setting(key)?)?
        .map(serde_yaml::from_value)
        .transpose()?
        .unwrap_or_default())
}

/// A list of a configuration file, as the setting takes it: none when empty.
fn as_value(list: &[String]) -> Option<serde_yaml::Value> {
    (!list.is_empty()).then(|| {
        list.iter()
            .map(|entry| serde_yaml::Value::from(entry.as_str()))
            .collect::<Vec<_>>()
            .into()
    })
}

/// The lists that are changed.
struct Lists {
    /// The system's `protected_packages`.
    protected: Vec<String>,
    /// The system's `unprotected_packages`.
    unprotected: Vec<String>,
    /// The `protected_packages` of who runs this.
    own: Vec<String>,
    /// The settings in force.
    config: Config
}

impl Lists {
    /// Reads them.
    fn read() -> Result<Self> {
        let system = settings::path(true)?;
        Ok(Self {
            protected: read_list(&system, PROTECTED)?,
            unprotected: read_list(&system, UNPROTECTED)?,
            own: read_list(&settings::path(false)?, PROTECTED)?,
            config: config::read_config()?
        })
    }

    /// What is protected with them.
    fn protection(&self) -> Protection {
        let mut config = self.config.clone();
        config.protected_packages =
            self.protected.iter().chain(&self.own).cloned().collect();
        config.unprotected_packages.clone_from(&self.unprotected);
        Protection::of(&config)
    }

    /// Writes those that are not as in the files; `command` is what was run.
    fn write(&self, command: &str) -> Result<()> {
        let before = Self::read()?;
        let mut changes = Vec::new();
        for (key, old, new) in [
            (PROTECTED, &before.protected, &self.protected),
            (UNPROTECTED, &before.unprotected, &self.unprotected)
        ] {
            if old != new {
                changes.push((setting(key)?, as_value(new)));
            }
        }
        if !changes.is_empty() {
            if !zoi_core::utils::is_effective_root()
                && zoi_core::sysroot::get_sysroot().is_none()
            {
                bail!(
                    "This is about the whole system, so it needs root: sudo \
                     zoi {command}"
                );
            }
            settings::change(&settings::path(true)?, &changes)?;
        }
        if before.own != self.own {
            let change = (setting(PROTECTED)?, as_value(&self.own));
            settings::change(&settings::path(false)?, &[change])?;
        }
        Ok(())
    }
}

/// The installed packages of the system.
fn of_the_system(all: &[InstallManifest]) -> Vec<InstallManifest> {
    let is_of = |m: &&InstallManifest| m.scope == Scope::System;
    all.iter().filter(is_of).cloned().collect()
}

/// Protects the packages `sources`.
///
/// # Errors
///
/// Returns an error if a name cannot be read, or the configuration cannot be
/// read or written.
pub fn protect(sources: &[String]) -> Result<()> {
    let all = local::get_installed_packages()?;
    let system = of_the_system(&all);
    let mut lists = Lists::read()?;
    let mut said = Vec::new();
    for source in sources {
        let Named {
            request,
            installed,
            entry
        } = named(source, &system)?;
        let before = lists.unprotected.len();
        lists.unprotected.retain(|known| !is_entry(known, &request));
        let is_taken_back = lists.unprotected.len() < before;
        let protection = lists.protection();
        let why: Option<Vec<Why>> =
            installed.iter().map(|m| protection.why(m)).collect();
        match why.as_deref().and_then(<[Why]>::first) {
            Some(why) if is_taken_back => {
                said.push(format!(
                    "{} is protected again: {why}.",
                    entry.green()
                ));
                continue;
            }
            Some(why) => {
                said.push(format!(
                    "{} is protected already: {why}.",
                    entry.green()
                ));
                continue;
            }
            None => {}
        }
        if lists
            .protected
            .iter()
            .any(|known| is_entry(known, &request))
        {
            said.push(format!("{} is in the list already.", entry.green()));
            continue;
        }
        said.push(format!("Protected {}.", entry.green()));
        if installed.is_empty() {
            let is_other = all.iter().any(|m| asks_for(&request, m));
            said.push(format!(
                "{} {}",
                "Note:".yellow(),
                if is_other {
                    "it is not installed for the system, and only packages of \
                     the system are protected."
                } else {
                    "it is not installed. It is protected once it is, for the \
                     system."
                }
            ));
        }
        lists.protected.push(entry);
    }
    lists.write(&format!("protect {}", sources.join(" ")))?;
    for line in said {
        println!("{line}");
    }
    Ok(())
}

/// The names of `packages`, but for a few those of the first.
fn join_names(packages: &[InstallManifest]) -> String {
    /// How many are named.
    const SHOWN: usize = 8;
    let names: Vec<String> =
        packages.iter().take(SHOWN).map(short_name).collect();
    let more = packages.len().saturating_sub(SHOWN);
    if more == 0 {
        names.join(", ")
    } else {
        format!("{} and {more} more", names.join(", "))
    }
}

/// What it means that `package` of `all` is not protected any more.
fn warn(all: &Installed, package: &InstallManifest) -> String {
    let needed_by = all.needed_by(package, &[]);
    let what = if !needed_by.is_empty() {
        format!("These need it: {}.", join_names(&needed_by))
    } else if matches!(package.reason, InstallReason::Dependency { .. })
        && all.recommended_by(package).is_empty()
    {
        "Nothing installed needs it, so 'zoi autoremove' and updates remove it \
         now."
            .to_string()
    } else {
        "Nothing installed needs it.".to_string()
    };
    let held = match all.count_held(package) {
        0 => String::new(),
        1 => " One package was kept because of it.".to_string(),
        held => format!(" {held} packages were kept because of it.")
    };
    format!(
        "{} {} can be removed like any other package now. {what}{held}",
        "Warning:".yellow(),
        short_name(package)
    )
}

/// Protects the packages `sources` no longer, whatever their recipes say.
///
/// # Errors
///
/// Returns an error if a name cannot be read, the policy does not let anyone
/// do this, a package is Zoi or the running kernel, no package or setting has
/// the name, or the configuration cannot be read or written.
pub fn unprotect(sources: &[String]) -> Result<()> {
    let manifests = local::get_installed_packages()?;
    let system = of_the_system(&manifests);
    let all = Installed::new(manifests.clone())?;
    let mut lists = Lists::read()?;
    if lists.config.policy.protected_packages_unoverridable {
        bail!("The policy of this system does not let anyone do this.");
    }
    let mut said = Vec::new();
    for source in sources {
        let Named {
            request,
            installed,
            entry
        } = named(source, &system)?;
        let before = lists.protection();
        if let Some(why) = installed
            .iter()
            .filter_map(|m| before.why(m))
            .find(|why| !why.can_end())
        {
            bail!(
                "{entry} is always protected: {why}. Only 'zoi uninstall \
                 --remove-protected' removes it."
            );
        }
        let count = lists.protected.len() + lists.own.len();
        lists.protected.retain(|known| !is_entry(known, &request));
        lists.own.retain(|known| !is_entry(known, &request));
        let is_named = lists.protected.len() + lists.own.len() < count;
        if installed.is_empty() && !is_named {
            bail!(
                "'{source}' is not protected: it is not installed for the \
                 system, and no setting names it."
            );
        }
        let after = lists.protection();
        if installed.iter().any(|m| after.why(m) == Some(Why::Setting)) {
            bail!(
                "Another entry of '{PROTECTED}' protects {entry} too: see \
                 'zoi config get {PROTECTED}'."
            );
        }
        let by_recipe =
            installed.iter().any(|m| after.why(m) == Some(Why::Recipe));
        if by_recipe {
            lists.unprotected.push(entry.clone());
        }
        if !by_recipe && !is_named {
            said.push(format!("{} is not protected.", entry.green()));
            continue;
        }
        said.push(format!("Unprotected {}.", entry.green()));
        said.extend(installed.iter().map(|package| warn(&all, package)));
    }
    lists.write(&format!("unprotect {}", sources.join(" ")))?;
    for line in said {
        println!("{line}");
    }
    Ok(())
}

/// What is protected, as JSON (schema `zoi.protect.v1`).
///
/// # Errors
///
/// Returns an error if the installed packages or the configuration cannot be
/// read.
pub fn report() -> Result<Value> {
    let manifests = local::get_installed_packages()?;
    let config = config::read_config()?;
    let all = Installed::new(manifests.clone())?;
    let mut packages: Vec<_> = manifests
        .iter()
        .filter_map(|m| Some((m, all.protection().why(m)?)))
        .collect();
    packages.sort_by_key(|(m, _)| short_name(m));
    let packages: Vec<Value> = packages
        .into_iter()
        .map(|(manifest, why)| {
            let mut package = super::package_json::installed(manifest);
            if let Some(fields) = package.as_object_mut() {
                fields.insert("protected_by".to_string(), why.id().into());
                fields.insert(
                    "keeps".to_string(),
                    all.count_held(manifest).into()
                );
            }
            package
        })
        .collect();
    let system = of_the_system(&manifests);
    let not_installed: Vec<&String> = config
        .protected_packages
        .iter()
        .filter(|entry| {
            resolve::parse_source_string(entry).is_ok_and(|request| {
                !system.iter().any(|m| asks_for(&request, m))
            })
        })
        .collect();
    let is_locked = config.policy.protected_packages_unoverridable;
    Ok(json!({
        "schema": "zoi.protect.v1",
        "locked": is_locked,
        "packages": packages,
        "not_installed": not_installed,
        "unprotected": config.unprotected_packages
    }))
}

/// Lists what is protected and why.
///
/// # Errors
///
/// Returns an error if the installed packages or the configuration cannot be
/// read.
pub fn list() -> Result<()> {
    let manifests = local::get_installed_packages()?;
    let all = Installed::new(manifests.clone())?;
    let mut rows: Vec<(String, String)> = manifests
        .iter()
        .filter_map(|manifest| {
            let why = all.protection().why(manifest)?;
            let held = match all.count_held(manifest) {
                0 => String::new(),
                1 => "; keeps 1 package it needs".to_string(),
                held => format!("; keeps {held} packages it needs")
            };
            Some((short_name(manifest), format!("{why}{held}")))
        })
        .collect();
    rows.sort();
    let report = report()?;
    let entries = |key: &str| -> Vec<String> {
        report
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.as_str()?.to_string()))
            .collect()
    };
    rows.extend(entries("not_installed").into_iter().map(|entry| {
        (entry, format!("not installed; '{PROTECTED}' names it"))
    }));
    let is_locked = report.get("locked").and_then(Value::as_bool) == Some(true);
    rows.extend(entries("unprotected").into_iter().map(|entry| {
        let what = if is_locked {
            "no effect: the policy of this system is above it"
        } else {
            "not protected"
        };
        (entry, format!("{what}; '{UNPROTECTED}' names it"))
    }));
    if rows.is_empty() {
        println!("No packages are protected.");
        return Ok(());
    }
    let width = rows.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, why) in rows {
        println!("{:width$}  {why}", name.green());
    }
    Ok(())
}
