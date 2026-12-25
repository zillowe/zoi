//! What the tabs of Maintenance show: what takes up the disk and what runs in
//! the background. It takes a moment to find out, so it is read when a tab is
//! opened, and again after every change.

use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::Value;
use zoi_core::service::{AtBoot, State};
use zoi_core::types::Scope;

use crate::app::Load;
use crate::inside::{self, Linked};
use crate::pages::maintenance::Tab;
use crate::zoi;

/// What was read, each once its tab was opened.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Upkeep {
    /// What takes up the disk.
    pub space: Option<Space>,
    /// The services of installed packages.
    pub services: Option<Load<Vec<Service>>>
}

/// What was read for one tab.
#[derive(Debug)]
pub enum Found {
    /// What takes up the disk.
    Space(Space),
    /// The services, or why they cannot be told.
    Services(Load<Vec<Service>>)
}

impl Upkeep {
    /// Takes in what was `found`.
    pub fn take(&mut self, found: Found) {
        match found {
            Found::Space(space) => self.space = Some(space),
            Found::Services(services) => self.services = Some(services)
        }
    }
}

/// Reads what `tab` shows; nothing for a tab that needs nothing.
#[must_use]
pub fn read(tab: Tab) -> Option<Found> {
    match tab {
        Tab::Space => Some(Found::Space(space())),
        Tab::Services => Some(Found::Services(match services() {
            Ok(services) => Load::Ready(services),
            Err(e) => Load::Failed(format!("{e:#}"))
        })),
        Tab::Health | Tab::Snapshots | Tab::Startup => None
    }
}

// MARK: space

/// What takes up the disk and is not needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Space {
    /// What Zoi keeps for the user.
    pub mine: Kept,
    /// What it keeps for everyone.
    pub everyones: Kept,
    /// The packages nothing needs any more, or why that cannot be told.
    pub unused: Result<Vec<Unused>, String>,
    /// What stopped installs left among the user's packages, or why that
    /// cannot be told. Only the administrator can look at the system's.
    pub left: Result<Option<Left>, String>
}

/// What Zoi keeps to be quicker the next time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Kept {
    /// How many downloaded packages.
    pub packages: usize,
    /// Their bytes.
    pub bytes: u64,
    /// The bytes of everything else.
    pub other: u64
}

/// A package nothing needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unused {
    /// The package.
    pub package: Linked,
    /// Where it is installed.
    pub scope: Scope
}

/// What stopped installs left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    /// How many folders.
    pub count: usize,
    /// Their size, as Zoi writes it.
    pub size: String
}

/// Reads what takes up the disk.
fn space() -> Space {
    let kept = |all: Option<&Path>, archives: Option<&Path>| {
        let (packages, bytes) = archives.map(downloads).unwrap_or_default();
        Kept {
            packages,
            bytes,
            other: all.map(size_of).unwrap_or_default().saturating_sub(bytes)
        }
    };
    let everyones = zoi_core::cache::system_archive_cache_root();
    Space {
        mine: kept(
            zoi_core::cache::get_cache_root().ok().as_deref(),
            zoi_core::cache::get_archive_cache_root().ok().as_deref()
        ),
        everyones: kept(everyones.parent(), Some(&everyones)),
        unused: zoi::ask(&["autoremove", "--dry-run"])
            .map(|printed| unused(&printed))
            .map_err(|e| format!("{e:#}")),
        left: zoi::ask(&["cache", "clear", "--store", "--dry-run"])
            .map(|printed| left(&printed))
            .map_err(|e| format!("{e:#}"))
    }
}

/// The bytes of the files under `dir`, without following links.
fn size_of(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => size_of(&entry.path()),
            Ok(kind) if kind.is_file() => {
                entry.metadata().map_or(0, |meta| meta.len())
            }
            _ => 0
        })
        .sum()
}

/// How many packages were downloaded to `dir`, and the bytes of all its
/// files: there are notes beside them, and downloads that were stopped.
fn downloads(dir: &Path) -> (usize, u64) {
    let packages = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|end| end.eq_ignore_ascii_case("zpa"))
        })
        .count();
    (packages, size_of(dir))
}

/// The packages in what `zoi autoremove --dry-run` prints: a line for each,
/// `- #zoidberg@core/foo@1.0 (User)`.
fn unused(printed: &str) -> Vec<Unused> {
    printed
        .lines()
        .filter_map(|line| {
            let (source, scope) = line
                .trim()
                .strip_prefix("- ")?
                .strip_suffix(')')?
                .rsplit_once(" (")?;
            Some(Unused {
                package: inside::linked(source),
                scope: match scope {
                    "User" => Scope::User,
                    "System" => Scope::System,
                    _ => return None
                }
            })
        })
        .collect()
}

/// What `zoi cache clear --store --dry-run` counts in its last line:
/// `:: 2 leftover directories, 1.50 MiB`.
fn left(printed: &str) -> Option<Left> {
    printed.lines().rev().find_map(|line| {
        let (count, size) = line
            .trim()
            .strip_prefix(":: ")?
            .split_once(" leftover directories, ")?;
        Some(Left {
            count: count.parse().ok()?,
            size: size.to_string()
        })
    })
}

// MARK: services

/// A service of an installed package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// What the service manager names it.
    pub unit: String,
    /// What it says about itself.
    pub about: String,
    /// The package it belongs to.
    pub package: String,
    /// The user's own, or the system's.
    pub scope: Scope,
    /// What it does now.
    pub state: State,
    /// Whether it starts by itself.
    pub at_boot: AtBoot
}

/// Reads the services of the installed packages.
fn services() -> Result<Vec<Service>> {
    let printed = zoi::ask(&["service", "list", "--json"])?;
    listed(&printed).context("Zoi did not say which services there are")
}

/// The services in what `zoi service list --json` prints: those that failed
/// first, then by name.
fn listed(printed: &str) -> Result<Vec<Service>> {
    let all: Vec<Value> = serde_json::from_str(printed)?;
    let mut services: Vec<Service> = all
        .iter()
        .filter_map(|service| {
            let field = |name| {
                service
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let own = service.get("user").and_then(Value::as_bool);
            Some(Service {
                unit: Some(field("unit")).filter(|unit| !unit.is_empty())?,
                about: field("description"),
                package: field("package"),
                scope: if own == Some(true) {
                    Scope::User
                } else {
                    Scope::System
                },
                state: match field("state").as_str() {
                    "running" => State::Running,
                    "starting" => State::Starting,
                    "stopping" => State::Stopping,
                    "stopped" => State::Stopped,
                    "failed" => State::Failed,
                    _ => State::Unknown
                },
                at_boot: match field("enabled").as_str() {
                    "enabled" => AtBoot::Enabled,
                    "disabled" => AtBoot::Disabled,
                    "on-demand" => AtBoot::OnDemand,
                    "blocked" => AtBoot::Blocked,
                    _ => AtBoot::Unknown
                }
            })
        })
        .collect();
    services.sort_by(|a, b| {
        (a.state != State::Failed, &a.unit)
            .cmp(&(b.state != State::Failed, &b.unit))
    });
    Ok(services)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unused_packages_are_read() {
        let printed = ":: Autoremoving unused packages (Dry-run)...\n\nThe \
                       following packages WOULD BE REMOVED (Dry-run):\n    - \
                       #zoidberg@core/gcc:libs@15.2.0 (System)\n    - \
                       #zoidberg@main/six@1.17 (User)\n    - \
                       #zoidberg@main/x@1 (Project)\n";
        let found: Vec<(String, Scope)> = unused(printed)
            .into_iter()
            .map(|unused| (unused.package.name, unused.scope))
            .collect();
        assert_eq!(
            found,
            [
                ("gcc:libs".to_string(), Scope::System),
                ("six".to_string(), Scope::User)
            ]
        );
        assert_eq!(unused("No unused dependencies to remove."), []);
    }

    #[test]
    fn leftovers_are_read() {
        let some = left("Would remove /a\n:: 2 leftover directories, 1.50 MiB");
        assert_eq!(
            some,
            Some(Left {
                count: 2,
                size: "1.50 MiB".to_string()
            })
        );
        assert_eq!(left("Nothing is left over in the store."), None);
    }

    #[test]
    fn downloads_are_counted_without_the_notes_beside_them() {
        let dir = tempfile::tempdir().expect("a directory");
        for (name, bytes) in
            [("a.zpa", 10), ("a.zpa.hash", 3), ("b.zpa.part", 5)]
        {
            fs::write(dir.path().join(name), vec![0; bytes]).expect("a file");
        }
        assert_eq!(downloads(dir.path()), (1, 18));
        assert_eq!(downloads(&dir.path().join("none")), (0, 0));
    }

    #[test]
    fn services_that_failed_come_first() {
        let printed = r#"[
            {"package": "a", "user": true, "unit": "a.service",
             "description": "A", "state": "running", "enabled": "on-demand"},
            {"package": "b", "user": false, "unit": "b.service",
             "description": "", "state": "failed", "enabled": "enabled"}]"#;
        let services = listed(printed).expect("a list");
        let units: Vec<&str> =
            services.iter().map(|s| s.unit.as_str()).collect();
        assert_eq!(units, ["b.service", "a.service"]);
        let own = services.get(1).expect("the second");
        assert_eq!(own.scope, Scope::User);
        assert_eq!(own.at_boot, AtBoot::OnDemand);
        assert!(listed("no").is_err());
    }
}
