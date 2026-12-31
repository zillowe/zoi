//! What the tabs of Maintenance and the System page show: what takes up the
//! disk, what runs in the background, the copies and earlier states of the
//! system, and what the computer starts with. None of it needs the
//! administrator. It takes a moment to find out, so it is read when its page
//! is opened, and again after every change.

use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use jiff::Timestamp;
use serde_json::Value;
use zoi_core::service::{AtBoot, State};
use zoi_core::types::Scope;
use zoi_core::utils;
use zoi_system::generation::{Generation, GenerationManager};
use zoi_system::kernel::{self, KernelStatus};
use zoi_system::secure_boot::{self, SecureBootState};
use zoi_system::snapshot::{self, BtrfsLayout, SnapshotInfo};

use crate::app::Load;
use crate::flatpak::Flatpak;
use crate::flatpak::care::Care;
use crate::flatpak::leftovers::{Leftovers, data_dir};
use crate::inside::{self, Linked};
use crate::pages::maintenance::Tab;
use crate::{flatpak, zoi};

/// What was read, each once its tab was opened.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Upkeep {
    /// What takes up the disk.
    pub space: Option<Space>,
    /// What Flatpak left, where there is one.
    pub leftovers: Option<Leftovers>,
    /// What there is to look after of Flatpak.
    pub care: Option<Care>,
    /// The services of installed packages.
    pub services: Option<Load<Vec<Service>>>,
    /// The copies of the system.
    pub snapshots: Option<Snapshots>,
    /// What the computer starts with.
    pub startup: Option<Startup>,
    /// The earlier states of the system, the latest first.
    pub states: Option<Load<Vec<Earlier>>>
}

/// Where something is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A tab of Maintenance.
    Tab(Tab),
    /// The part of the tab about space that Flatpak has to be asked for,
    /// which can take longer.
    Flatpak,
    /// The System page.
    System
}

/// What was read for one tab.
#[derive(Debug)]
pub enum Found {
    /// What takes up the disk.
    Space(Space),
    /// What Flatpak left; `None` without Flatpak.
    Leftovers(Option<Leftovers>),
    /// What there is to look after of Flatpak; `None` without it.
    Care(Option<Care>),
    /// The services, or why they cannot be told.
    Services(Load<Vec<Service>>),
    /// The copies of the system.
    Snapshots(Snapshots),
    /// What the computer starts with.
    Startup(Startup),
    /// The earlier states, or why they cannot be told.
    States(Load<Vec<Earlier>>)
}

impl Upkeep {
    /// Takes in what was `found`.
    pub fn take(&mut self, found: Found) {
        match found {
            Found::Space(space) => self.space = Some(space),
            Found::Leftovers(leftovers) => self.leftovers = leftovers,
            Found::Care(care) => self.care = care,
            Found::Services(services) => self.services = Some(services),
            Found::Snapshots(snapshots) => self.snapshots = Some(snapshots),
            Found::Startup(startup) => self.startup = Some(startup),
            Found::States(states) => self.states = Some(states)
        }
    }
}

/// Reads what `place` shows; nothing for one that needs nothing.
#[must_use]
pub fn read(place: Place) -> Option<Found> {
    Some(match place {
        Place::Tab(Tab::Health) => return None,
        Place::Tab(Tab::Space) => Found::Space(space()),
        Place::Flatpak => Found::Leftovers(
            flatpak::find()
                .ready()
                .map(|flatpak| flatpak.leftovers(data_dir().as_deref()))
        ),
        Place::Tab(Tab::Flatpak) => {
            Found::Care(flatpak::find().ready().map(Flatpak::care))
        }
        Place::Tab(Tab::Services) => Found::Services(load(services())),
        Place::Tab(Tab::Snapshots) => Found::Snapshots(Snapshots {
            all: snapshots(Path::new(snapshot::SNAPSHOTS_DIR)),
            running: BtrfsLayout::detect()
                .and_then(|layout| layout.booted_snapshot()),
            hidden: fs::read_dir(snapshot::SNAPSHOTS_DIR).is_err()
        }),
        Place::Tab(Tab::Startup) => Found::Startup(startup()),
        Place::System => Found::States(load(states()))
    })
}

/// What was read, or why it could not be.
fn load<T>(read: Result<T>) -> Load<T> {
    match read {
        Ok(value) => Load::Ready(value),
        Err(e) => Load::Failed(format!("{e:#}"))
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
        unused: zoi::ask(&["autoremove", "--dry-run", "--json"])
            .and_then(|printed| unused(&printed))
            .map_err(|e| format!("{e:#}")),
        left: zoi::ask(&["cache", "clear", "--store", "--dry-run", "--json"])
            .and_then(|printed| left(&printed))
            .map_err(|e| format!("{e:#}"))
    }
}

/// The bytes of the files under `dir`, without following links.
pub(crate) fn size_of(dir: &Path) -> u64 {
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
    let packages = zoi_core::cache::cached_files(dir)
        .iter()
        .filter(|file| {
            Path::new(&file.name)
                .extension()
                .is_some_and(|end| end.eq_ignore_ascii_case("zpa"))
        })
        .count();
    (packages, size_of(dir))
}

/// The packages in what `zoi autoremove --dry-run --json` prints.
fn unused(printed: &str) -> Result<Vec<Unused>> {
    let plan: Value = serde_json::from_str(printed)
        .context("Zoi did not say what nothing needs")?;
    let packages = plan.get("packages").and_then(Value::as_array);
    Ok(packages
        .into_iter()
        .flatten()
        .filter_map(|package| {
            let field = |name| package.get(name).and_then(Value::as_str);
            Some(Unused {
                package: inside::linked(field("source")?),
                scope: match field("scope")? {
                    "user" => Scope::User,
                    "system" => Scope::System,
                    _ => return None
                }
            })
        })
        .collect())
}

/// What `zoi cache clear --store --dry-run --json` counts.
fn left(printed: &str) -> Result<Option<Left>> {
    let plan: Value = serde_json::from_str(printed)
        .context("Zoi did not say what is left over")?;
    let count = plan
        .get("leftovers")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let bytes = plan.get("total").and_then(Value::as_u64);
    Ok((count > 0).then(|| Left {
        count,
        size: utils::format_bytes(bytes.unwrap_or_default())
    }))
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

// MARK: snapshots

/// The copies of the system.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshots {
    /// All of them, the latest first.
    pub all: Vec<SnapshotInfo>,
    /// The one the computer was started from, if it was.
    pub running: Option<u32>,
    /// Whether only the administrator can see which there are.
    pub hidden: bool
}

/// The snapshots in `dir`, the latest first.
#[must_use]
pub fn snapshots(dir: &Path) -> Vec<SnapshotInfo> {
    let mut all: Vec<SnapshotInfo> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let text = fs::read_to_string(entry.path().join("info.json"));
            serde_json::from_str(&text.ok()?).ok()
        })
        .collect();
    all.sort_by_key(|one| std::cmp::Reverse(one.number));
    all
}

// MARK: states

/// Where the records of the system's states are.
const STATES: &str = "/var/lib/zoi/generations";

/// The system as it was after `system.lua` was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is told on the page, and they come in every mix"
)]
pub struct Earlier {
    /// Its number.
    pub id: u32,
    /// Since when.
    pub time: Timestamp,
    /// The packages it was about.
    pub packages: Vec<String>,
    /// Whether it is the one of now.
    pub now: bool,
    /// Whether the system can go back to it: it is older than that.
    pub is_before: bool,
    /// Whether it is kept when old ones are deleted.
    pub kept: bool,
    /// Whether going back undid it.
    pub undone: bool,
    /// Whether the startup files could not be made for it.
    pub cannot_start: bool,
    /// Whether a snapshot holds it.
    pub in_snapshot: bool
}

/// Reads the states of the system.
fn states() -> Result<Vec<Earlier>> {
    let root = Path::new(STATES);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    // Not `new`, which would make the directory.
    let manager = GenerationManager {
        root: root.to_path_buf()
    };
    let snapshots: Vec<u32> = snapshots(Path::new(snapshot::SNAPSHOTS_DIR))
        .iter()
        .map(|one| one.number)
        .collect();
    Ok(earlier(
        manager.list_generations()?,
        manager.get_current_generation_id()?,
        &snapshots
    ))
}

/// The states `all`, the latest first, where number `now` is the one of now
/// and `snapshots` are there.
fn earlier(
    all: Vec<Generation>,
    now: Option<u32>,
    snapshots: &[u32]
) -> Vec<Earlier> {
    // A snapshot is taken before the next state is made.
    let held: Vec<u32> = all
        .iter()
        .filter(|one| one.snapshot.is_some_and(|n| snapshots.contains(&n)))
        .filter_map(|one| one.id.checked_sub(1))
        .collect();
    let mut states: Vec<Earlier> = all
        .into_iter()
        .map(|one| Earlier {
            id: one.id,
            time: one.created_at,
            packages: one.packages,
            now: now == Some(one.id),
            is_before: now.is_some_and(|now| one.id < now),
            kept: one.pinned,
            undone: one.rolled_back,
            cannot_start: one.boot_failed,
            in_snapshot: held.contains(&one.id)
        })
        .collect();
    states.sort_by_key(|one| std::cmp::Reverse(one.id));
    states
}

// MARK: startup

/// What the computer starts with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Startup {
    /// The kernels, the newest first. None when only the administrator can
    /// see them.
    pub kernels: Vec<KernelStatus>,
    /// The state of Secure Boot.
    pub secure_boot: SecureBootState,
    /// Fixing the running kernel, where it can be.
    pub live: Option<Live>,
    /// Whether an update counts only after a restart.
    pub restart: bool
}

/// The live patch of the running kernel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Live {
    /// Whether they are turned off.
    pub off: bool,
    /// Whether it is in use.
    pub used: bool,
    /// What it fixes: an identifier and a line for each.
    pub fixes: Vec<String>,
    /// What only a restart with a newer kernel fixes.
    pub restart: Vec<String>
}

/// Reads what the computer starts with.
fn startup() -> Startup {
    let root = Path::new("/");
    Startup {
        kernels: kernel::kernel_status(root).unwrap_or_default(),
        secure_boot: secure_boot::firmware_state(),
        live: live(root),
        restart: zoi_system::reboot::reboot_pending(root)
    }
}

/// The live patch of the kernel that runs the system under `root`, when that
/// kernel can be patched.
#[cfg(target_os = "linux")]
fn live(root: &Path) -> Option<Live> {
    use zoi_system::livepatch::{self, Fix};

    let status = livepatch::status(root).ok().filter(|s| s.supported)?;
    let lines = |fixes: &[Fix]| -> Vec<String> {
        fixes
            .iter()
            .map(|fix| format!("{} {}", fix.id, fix.summary).trim().to_string())
            .collect()
    };
    let patch = status.available.as_ref();
    Some(Live {
        off: status.disabled,
        used: status.active(),
        fixes: patch.map(|p| lines(&p.fixes)).unwrap_or_default(),
        restart: patch.map(|p| lines(&p.needs_reboot)).unwrap_or_default()
    })
}

/// Only Linux has live patches.
#[cfg(not(target_os = "linux"))]
fn live(_: &Path) -> Option<Live> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_before_the_one_of_now_can_be_gone_back_to() {
        let generation = |id: u32, snapshot: Option<u32>| -> Generation {
            serde_json::from_value(serde_json::json!({
                "id": id, "created_at": "2026-05-19T14:20:00Z",
                "packages": [], "snapshot": snapshot
            }))
            .expect("a record")
        };
        let all = vec![
            generation(1, None),
            generation(2, Some(40)),
            generation(3, Some(41)),
            generation(4, None),
        ];
        // Snapshot 40 was deleted, and going back undid number 4.
        let states = earlier(all, Some(3), &[41]);
        let told: Vec<_> = states
            .iter()
            .map(|one| (one.id, one.now, one.is_before, one.in_snapshot))
            .collect();
        assert_eq!(
            told,
            [
                (4, false, false, false),
                (3, true, false, false),
                (2, false, true, true),
                (1, false, true, false)
            ]
        );
    }

    #[test]
    fn snapshots_are_read_the_latest_first() {
        let dir = tempfile::tempdir().expect("a directory");
        for number in [2, 10, 9] {
            let one = dir.path().join(number.to_string());
            fs::create_dir(&one).expect("a directory");
            let info = format!(
                r#"{{"number": {number}, "kind": "manual", "description": "",
                    "created_at": "2026-05-19T14:20:00Z"}}"#
            );
            fs::write(one.join("info.json"), info).expect("a record");
        }
        fs::create_dir(dir.path().join("11")).expect("a directory");
        let numbers: Vec<u32> =
            snapshots(dir.path()).iter().map(|one| one.number).collect();
        assert_eq!(numbers, [10, 9, 2]);
    }

    #[test]
    fn downloads_are_counted_in_their_folders() {
        let dir = tempfile::tempdir().expect("a directory");
        let folder = zoi_core::cache::archive_folder("reg", "main/python");
        fs::create_dir_all(dir.path().join(&folder)).expect("a folder");
        for file in ["a-1-1.zpa", "a-1-1.zpa.hash"] {
            fs::write(dir.path().join(&folder).join(file), "12345")
                .expect("a file");
        }
        fs::write(dir.path().join("b-1-1.zpa"), "12345").expect("a file");
        assert_eq!(downloads(dir.path()), (2, 15));
    }

    #[test]
    fn unused_packages_are_read() {
        let printed = r##"{"schema": "zoi.autoremove.v1", "packages": [
            {"source": "#zoidberg@core/gcc:libs", "version": "15.2.0-1",
             "scope": "system", "bytes": 5},
            {"source": "#zoidberg@main/six", "version": "1.17-1",
             "scope": "user"},
            {"source": "#zoidberg@main/x", "version": "1-1",
             "scope": "project"}]}"##;
        let found: Vec<(String, Scope)> = unused(printed)
            .expect("a plan")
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
        assert_eq!(unused(r#"{"packages": []}"#).expect("a plan"), []);
        assert!(unused("No unused dependencies to remove.").is_err());
    }

    #[test]
    fn leftovers_are_read() {
        let some = left(
            r#"{"leftovers": [{"path": "/a", "scope": "user", "bytes": 1},
                {"path": "/b", "scope": "user", "bytes": 2}],
                "total": 1572864}"#
        );
        assert_eq!(
            some.expect("a plan"),
            Some(Left {
                count: 2,
                size: utils::format_bytes(1_572_864)
            })
        );
        let none = left(r#"{"leftovers": [], "total": 0}"#);
        assert_eq!(none.expect("a plan"), None);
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
