//! Whether applying a `system.lua` would break the system: it would not
//! start, nobody could log in or become root, or a computer used over SSH
//! could not be reached any more.
//!
//! [`check`] looks at the configuration, at the one applied before and at the
//! system, before anything is changed. It says which setting it is about, why
//! that breaks the system and how to correct it, and leaves the decision to
//! the user. Only what can be shown from these is [`Severity::Breaks`]; what
//! may be meant, or depends on something that is not known, is a
//! [`Severity::Warning`].

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::apply::{AppliedState, read_applied_state, services_after};
use crate::config::SystemConfig;

mod boot;
mod disks;
mod login;
mod network;

/// How bad a [`Finding`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Applying the configuration breaks the system.
    Breaks,
    /// It may, or it breaks something the system can do without.
    Warning
}

/// Something wrong with a configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The setting, or settings, as `system.lua` has them.
    pub setting: String,
    /// How bad it is.
    pub severity: Severity,
    /// What happens and why, in whole sentences.
    pub why: String,
    /// How to correct it, in whole sentences.
    pub fix: String
}

impl Finding {
    /// A finding about `setting`.
    fn new(setting: &str, severity: Severity, why: &str, fix: &str) -> Self {
        Self {
            setting: setting.to_string(),
            severity,
            why: why.to_string(),
            fix: fix.to_string()
        }
    }

    /// All of it on one line.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}: {} {}", self.setting, self.why, self.fix)
    }
}

/// The subvolumes of the btrfs filesystem `/` is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subvolumes {
    /// Their paths from the top of the filesystem, such as `@home`.
    pub names: Vec<String>,
    /// Whether the top of the filesystem is mounted when none is named.
    pub top_is_default: bool
}

/// What [`check`] cannot find out from the configuration and the files of the
/// system.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Whether packages are installed that are not there yet. What is missing
    /// now may come with them.
    pub installs: bool,
    /// The files of the packages that are removed, from the root without the
    /// first slash (`usr/bin/fish`).
    pub removed: HashSet<String>,
    /// Whether the computer is used over SSH.
    pub over_ssh: bool,
    /// The subvolumes of a btrfs root, when they are known.
    pub subvolumes: Option<Subvolumes>
}

impl Facts {
    /// Those of the running system, when applying `installs` packages that
    /// are not there and takes the files `removed` away.
    #[must_use]
    pub fn of_this_system(installs: bool, removed: HashSet<String>) -> Self {
        Self {
            installs,
            removed,
            over_ssh: is_used_over_ssh(Path::new("/"), std::process::id()),
            subvolumes: read_subvolumes()
        }
    }
}

/// What `program` prints with `args`, when it succeeds.
fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The subvolumes of the filesystem of `/`, `None` when it is not btrfs or
/// they cannot be listed.
fn read_subvolumes() -> Option<Subvolumes> {
    let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
    let is_btrfs = mounts.lines().any(|line| {
        let mut fields = line.split_whitespace().skip(1);
        fields.next() == Some("/") && fields.next() == Some("btrfs")
    });
    if !is_btrfs {
        return None;
    }
    let list = output_of("btrfs", &["subvolume", "list", "/"])?;
    let default = output_of("btrfs", &["subvolume", "get-default", "/"])?;
    Some(Subvolumes {
        names: subvolume_names(&list),
        top_is_default: default.contains("FS_TREE")
            || default.trim_start().starts_with("ID 5 ")
    })
}

/// The paths in what `btrfs subvolume list` prints.
fn subvolume_names(list: &str) -> Vec<String> {
    list.lines()
        .filter_map(|line| line.split_once(" path "))
        .map(|(_, path)| path.to_string())
        .collect()
}

/// Whether the process `pid` of the system under `root` was started over SSH,
/// or everybody who is logged in there is. The second is for terminals that
/// outlive their connection, such as tmux's.
fn is_used_over_ssh(root: &Path, pid: u32) -> bool {
    let mut next = Some(pid);
    // A chain is never that long: it only keeps a damaged one from going on.
    for _ in 0..100 {
        let Some(pid) = next.filter(|pid| *pid > 1) else {
            break;
        };
        let Ok(stat) =
            fs::read_to_string(root.join(format!("proc/{pid}/stat")))
        else {
            break;
        };
        // `pid (name) state parent ...`, and the name can hold anything.
        let Some((known, rest)) = stat.rsplit_once(')') else {
            break;
        };
        let name = known.split_once('(').map_or("", |(_, name)| name);
        if name.starts_with("sshd") || name == "dropbear" {
            return true;
        }
        next = rest
            .split_whitespace()
            .nth(1)
            .and_then(|parent| parent.parse().ok());
    }
    let (mut remote, mut local) = (false, false);
    let sessions = fs::read_dir(root.join("run/systemd/sessions"));
    for session in sessions.into_iter().flatten().flatten() {
        // Beside each session is a pipe, which nobody may ever write to.
        if !session.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let text = fs::read_to_string(session.path()).unwrap_or_default();
        let has = |line: &str| text.lines().any(|l| l == line);
        if has("CLASS=user") {
            remote |= has("REMOTE=1");
            local |= !has("REMOTE=1");
        }
    }
    remote && !local
}

/// The value of `key` on the kernel command line `cmdline`: the last one
/// wins.
fn param<'a>(cmdline: &'a str, key: &str) -> Option<&'a str> {
    cmdline
        .split_whitespace()
        .filter_map(|word| word.split_once('='))
        .filter(|(name, _)| *name == key)
        .map(|(_, value)| value)
        .next_back()
}

/// The value of the option `key` in the mount options `options`.
fn mount_option<'a>(options: &'a str, key: &str) -> Option<&'a str> {
    options
        .split(',')
        .filter_map(|option| option.split_once('='))
        .filter(|(name, _)| *name == key)
        .map(|(_, value)| value)
        .next_back()
}

/// The system a configuration is checked against.
struct System<'a> {
    /// Where it is.
    root: &'a Path,
    /// The configuration.
    config: &'a SystemConfig,
    /// What else is known.
    facts: &'a Facts,
    /// What was applied before.
    applied: AppliedState,
    /// The services that are enabled or disabled, by their whole names.
    services: BTreeMap<String, bool>,
    /// The kernel command line it gets.
    cmdline: String,
    /// The kernel command line it runs with.
    running: String
}

impl<'a> System<'a> {
    /// Reads what the checks need of the system under `root`.
    fn read(
        root: &'a Path,
        config: &'a SystemConfig,
        facts: &'a Facts
    ) -> Self {
        let applied = read_applied_state(root);
        // Writes nothing. What it finds wrong is said when it is applied.
        let asked = crate::settings::apply_settings(root, config, true);
        let (services, _) = services_after(root, &applied, &asked.services);
        let services = services
            .iter()
            .filter_map(|(name, on)| Some((full_name(name)?, *on)))
            .collect();
        Self {
            root,
            config,
            facts,
            applied,
            services,
            cmdline: crate::security::cmdline_for(root, config),
            running: fs::read_to_string(root.join("proc/cmdline"))
                .unwrap_or_default()
        }
    }

    /// How bad it is that something is missing which a new package may bring.
    fn unless_installed(&self) -> Severity {
        if self.facts.installs {
            Severity::Warning
        } else {
            Severity::Breaks
        }
    }

    /// How bad it is when the computer cannot be reached over the network.
    fn unless_local(&self) -> Severity {
        if self.facts.over_ssh {
            Severity::Breaks
        } else {
            Severity::Warning
        }
    }

    /// The text of the file `path`, empty when there is none.
    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap_or_default()
    }

    /// Whether the file `path` is there and stays: no package that goes has
    /// it. Links lead where they do in that system.
    fn keeps(&self, path: &str) -> bool {
        let path = path.trim_start_matches('/');
        let Some(place) = crate::account::place_in(self.root, Path::new(path))
        else {
            return false;
        };
        let goes = |path: &str| self.facts.removed.contains(path);
        place.is_file()
            && !goes(path)
            && !place
                .strip_prefix(self.root)
                .ok()
                .and_then(Path::to_str)
                .is_some_and(goes)
    }

    /// Whether the unit `unit` is there and stays.
    fn keeps_unit(&self, unit: &str) -> bool {
        [
            "etc/systemd/system",
            "usr/local/lib/systemd/system",
            "usr/lib/systemd/system"
        ]
        .iter()
        .any(|dir| self.keeps(&format!("{dir}/{unit}")))
    }

    /// The units that a target in `dir` starts by a link.
    fn linked_in(&self, dir: &str) -> HashSet<String> {
        fs::read_dir(self.root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.ends_with(".wants") || name.ends_with(".requires")
            })
            .filter_map(|entry| fs::read_dir(entry.path()).ok())
            .flat_map(Iterator::flatten)
            .filter_map(|link| link.file_name().into_string().ok())
            .collect()
    }

    /// Whether the unit `unit` starts with the system now.
    fn starts_now(&self, unit: &str) -> bool {
        // A link can outlive its unit.
        crate::service::unit_exists(self.root, unit)
            && (self.linked_in("etc/systemd/system").contains(unit)
                || self.linked_in("usr/lib/systemd/system").contains(unit))
    }

    /// Whether the unit `unit` starts with the system afterwards.
    fn starts_after(&self, unit: &str) -> bool {
        let asked = self.services.get(unit).copied();
        if !self.keeps_unit(unit) {
            return self.facts.installs && asked == Some(true);
        }
        // Disabling one that its package links does nothing.
        self.linked_in("usr/lib/systemd/system").contains(unit)
            || asked.unwrap_or_else(|| {
                self.linked_in("etc/systemd/system").contains(unit)
            })
    }

    /// Whether one of `units` starts with the system now, and none does
    /// afterwards.
    fn loses_all(&self, units: &[&str]) -> bool {
        units.iter().any(|unit| self.starts_now(unit))
            && !units.iter().any(|unit| self.starts_after(unit))
    }

    /// What of `system.lua` takes the unit `unit` away.
    fn cause(&self, unit: &str) -> String {
        if self.keeps_unit(unit) {
            format!("services[\"{unit}\"]")
        } else {
            "packages".to_string()
        }
    }

    /// [`Self::cause`] for the ones of `units` that start now.
    fn cause_of_all(&self, units: &[&str]) -> String {
        let mut causes: Vec<String> = units
            .iter()
            .filter(|unit| self.starts_now(unit))
            .map(|unit| self.cause(unit))
            .collect();
        causes.dedup();
        causes.join(", ")
    }
}

/// The whole name of the unit `name`, which `systemctl` takes without its
/// ending for a service.
fn full_name(name: &str) -> Option<String> {
    crate::service::unit_files(name).into_iter().next()
}

/// What applying `config` would break in the system under `root` (`/` for the
/// running one), what breaks it first. Changes nothing.
#[must_use]
pub fn check(
    root: &Path,
    config: &SystemConfig,
    facts: &Facts
) -> Vec<Finding> {
    let system = System::read(root, config, facts);
    let mut findings = boot::check(&system);
    findings.extend(disks::check(&system));
    findings.extend(login::check(&system));
    findings.extend(network::check(&system));
    findings.sort_by_key(|finding| finding.severity == Severity::Warning);
    findings
}

/// What of `config` is wrong on every system, for one that is not there yet.
#[must_use]
pub fn check_alone(config: &SystemConfig) -> Vec<Finding> {
    let params = config.system.kernel_params.as_deref().unwrap_or_default();
    boot::shell_instead(params, "")
        .into_iter()
        .chain(network::resolver_conflict(config))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::apply::write_applied_state;
    use crate::config::parse_system_lua;

    /// A system in a directory.
    pub(super) struct Machine {
        /// The directory.
        dir: tempfile::TempDir,
        /// What else is known of it.
        pub(super) facts: Facts
    }

    impl Machine {
        /// One with the kernel command line `cmdline` and nothing else.
        pub(super) fn new(cmdline: &str) -> Self {
            let machine = Self {
                dir: tempfile::tempdir().expect("root"),
                facts: Facts::default()
            };
            machine.put("proc/cmdline", cmdline);
            machine
        }

        /// Where it is.
        pub(super) fn root(&self) -> &Path {
            self.dir.path()
        }

        /// Writes the file `path`.
        pub(super) fn put(&self, path: &str, text: &str) {
            let path = self.root().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, text).expect("file");
        }

        /// Writes the program `path`.
        pub(super) fn program(&self, path: &str) {
            use std::os::unix::fs::PermissionsExt as _;

            self.put(path, "");
            fs::set_permissions(
                self.root().join(path),
                fs::Permissions::from_mode(0o755)
            )
            .expect("mode");
        }

        /// Installs the unit `unit`, and with `on` enables it.
        pub(super) fn unit(&self, unit: &str, on: bool) {
            self.put(&format!("usr/lib/systemd/system/{unit}"), "");
            if on {
                let wants = "etc/systemd/system/multi-user.target.wants";
                let wants = self.root().join(wants);
                fs::create_dir_all(&wants).expect("wants");
                symlink(
                    format!("/usr/lib/systemd/system/{unit}"),
                    wants.join(unit)
                )
                .expect("link");
            }
        }

        /// Records `lua` as what was applied before.
        pub(super) fn applied(&self, lua: &str, services: &[(&str, bool)]) {
            let state = AppliedState {
                config: Some(parse_system_lua(lua).expect("lua")),
                services: services
                    .iter()
                    .map(|(name, on)| ((*name).to_string(), *on))
                    .collect(),
                ..AppliedState::default()
            };
            write_applied_state(self.root(), &state).expect("state");
        }

        /// What `lua` breaks, by the settings and severities.
        pub(super) fn check(&self, lua: &str) -> Vec<(String, Severity)> {
            self.findings(lua)
                .into_iter()
                .map(|finding| (finding.setting, finding.severity))
                .collect()
        }

        /// What is found about `lua`.
        pub(super) fn findings(&self, lua: &str) -> Vec<Finding> {
            let config = parse_system_lua(lua).expect("lua");
            check(self.root(), &config, &self.facts)
        }
    }

    /// The finding that `setting` breaks the system, as [`Machine::check`]
    /// has it.
    pub(super) fn breaks(setting: &str) -> Vec<(String, Severity)> {
        vec![(setting.to_string(), Severity::Breaks)]
    }

    /// The same for a warning.
    pub(super) fn warns(setting: &str) -> Vec<(String, Severity)> {
        vec![(setting.to_string(), Severity::Warning)]
    }

    /// No finding.
    pub(super) const NOTHING: Vec<(String, Severity)> = Vec::new();

    #[test]
    fn an_empty_system_and_configuration_are_fine() {
        assert_eq!(Machine::new("").check(""), NOTHING);
    }

    #[test]
    fn ssh_is_found_above_a_process_and_by_the_sessions() {
        let machine = Machine::new("");
        let root = machine.root();
        machine.put("proc/30/stat", "30 (zoi) S 20 30");
        machine.put("proc/20/stat", "20 (a) b (c) S 10 20");
        machine.put("proc/10/stat", "10 (bash) S 1 10");
        assert!(!is_used_over_ssh(root, 30));
        machine.put("proc/10/stat", "10 (sshd-session) S 1 10");
        assert!(is_used_over_ssh(root, 30));

        machine.put("proc/10/stat", "10 (tmux: server) S 1 10");
        machine.put("run/systemd/sessions/1", "CLASS=user\nREMOTE=1\n");
        machine.put("run/systemd/sessions/2", "CLASS=greeter\nREMOTE=0\n");
        assert!(is_used_over_ssh(root, 30));
        machine.put("run/systemd/sessions/3", "CLASS=user\nREMOTE=0\n");
        assert!(!is_used_over_ssh(root, 30));
    }

    #[test]
    fn subvolumes_are_read_with_their_whole_path() {
        let list = "ID 256 gen 9 top level 5 path @\nID 257 gen 9 top level 5 \
                    path @home\nID 258 gen 9 top level 256 path @/var/lib/a \
                    b\n";
        assert_eq!(subvolume_names(list), ["@", "@home", "@/var/lib/a b"]);
    }

    #[test]
    fn a_configuration_can_be_checked_alone() {
        let config = parse_system_lua(
            "system({ network = \"networkd\", kernel_params = \"rw single\" \
             })\nservices({ [\"systemd-resolved\"] = { enable = false } })"
        )
        .expect("lua");
        assert_eq!(check_alone(&config).len(), 2);
        assert_eq!(check_alone(&SystemConfig::default()), Vec::new());
    }
}
