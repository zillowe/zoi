//! Telling people (and tools) that an update needs a reboot.
//!
//! Some packages only take effect at the next boot: a kernel (and its
//! modules), firmware and CPU microcode, and the userspace pieces every
//! running process holds on to (the C library, systemd as PID 1, the D-Bus
//! broker). After a transaction that installed or upgraded one, Zoi prints a
//! hint and writes `/run/reboot-required` (with the packages in
//! `/run/reboot-required.pkgs`), the Debian convention desktop notifiers,
//! `needrestart`-style tools and monitoring already read. Both live in
//! `/run`, so a reboot clears them.
//!
//! When only userspace changed, `systemctl soft-reboot` (systemd 254+)
//! restarts everything above the kernel, which is enough and faster.
//!
//! Other programs only have to be started again. Which ones still use a file
//! that an update replaced is asked of the kernel ([`StillRunning`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use colored::Colorize;

/// Packages whose new version only takes effect after a reboot.
pub const REBOOT_PACKAGES: &[&str] = &[
    "linux",
    "linux-lts",
    "linux-zen",
    "linux-hardened",
    "linux-firmware",
    "intel-ucode",
    "amd-ucode",
    "systemd",
    "glibc",
    "dbus",
    "dbus-broker"
];

/// Of [`REBOOT_PACKAGES`], those loaded by the firmware or the kernel at boot
/// (besides kernels, found by their files): a soft reboot, which keeps the
/// running kernel, does not apply them.
const BOOT_TIME_PACKAGES: &[&str] =
    &["linux-firmware", "intel-ucode", "amd-ucode"];

/// The file whose presence says a reboot is required.
pub const MARKER: &str = "reboot-required";

/// The file listing the packages that require it, one per line.
pub const MARKER_PACKAGES: &str = "reboot-required.pkgs";

/// What the marker says, as Debian's `update-notifier-common` writes it.
const MARKER_TEXT: &str = "*** System restart required ***\n";

/// Whether a package's files hold a kernel: a module tree, or a kernel
/// image or initramfs in `/boot`.
#[must_use]
pub fn files_hold_kernel(files: &[String]) -> bool {
    crate::kernel::transaction_touched_kernel(files)
}

/// Whether a package's files hold device firmware, which drivers load when
/// they start.
#[must_use]
pub fn files_hold_firmware(files: &[String]) -> bool {
    files.iter().any(|f| f.contains("/usr/lib/firmware/"))
}

/// Whether installing or upgrading the package `name` (with `files`, its
/// recorded files) needs a reboot to take effect.
#[must_use]
pub fn package_needs_reboot(name: &str, files: &[String]) -> bool {
    REBOOT_PACKAGES.contains(&name)
        || files_hold_kernel(files)
        || files_hold_firmware(files)
}

/// What needs a reboot after a transaction.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RebootNeed {
    /// The packages that need it, sorted.
    pub packages: Vec<String>,
    /// A kernel (or kernel modules) was installed or upgraded.
    pub kernel: bool,
    /// Device firmware was installed or upgraded.
    pub firmware: bool
}

impl RebootNeed {
    /// What `packages` (installed or upgraded) and `files` (the files they
    /// installed) need.
    #[must_use]
    pub fn of(packages: &[String], files: &[String]) -> Self {
        let mut needing: Vec<String> = packages
            .iter()
            .filter(|p| REBOOT_PACKAGES.contains(&p.as_str()))
            .cloned()
            .collect();
        needing.sort();
        needing.dedup();
        Self {
            packages: needing,
            kernel: files_hold_kernel(files),
            firmware: files_hold_firmware(files)
        }
    }

    /// Whether nothing needs a reboot.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty() && !self.kernel && !self.firmware
    }

    /// Whether `systemctl soft-reboot` applies everything: no kernel,
    /// firmware or microcode changed.
    #[must_use]
    pub fn soft_reboot_suffices(&self) -> bool {
        !self.kernel
            && !self.firmware
            && !self
                .packages
                .iter()
                .any(|p| BOOT_TIME_PACKAGES.contains(&p.as_str()))
    }

    /// The names written to [`MARKER_PACKAGES`]: the packages, and `kernel`
    /// or `firmware` for a kernel or firmware no listed package accounts for.
    #[must_use]
    pub fn marker_names(&self) -> Vec<String> {
        let mut names = self.packages.clone();
        if self.kernel && !names.iter().any(|p| p.starts_with("linux")) {
            names.push("kernel".to_string());
        }
        if self.firmware && !names.iter().any(|p| p == "linux-firmware") {
            names.push("firmware".to_string());
        }
        names
    }

    /// The hint printed after the transaction.
    #[must_use]
    pub fn hint(&self) -> String {
        let what = self.marker_names().join(", ");
        if self.soft_reboot_suffices() {
            format!(
                "Restart to use the updated {what}: 'systemctl soft-reboot' \
                 restarts userspace only, which is enough (or reboot)."
            )
        } else {
            format!("Reboot to use the updated {what}.")
        }
    }

    /// Prints [`Self::hint`], when anything needs a reboot.
    pub fn print(&self) {
        if !self.is_empty() {
            println!("{} {}", "::".bold().yellow(), self.hint());
        }
    }
}

/// The directory holding the marker for the system under `root`.
#[must_use]
pub fn marker_dir(root: &Path) -> PathBuf {
    root.join("run")
}

/// Writes [`MARKER`] and adds `need`'s packages to [`MARKER_PACKAGES`] in
/// `run_dir` (each listed once, as earlier transactions left them).
/// Nothing is written when nothing needs a reboot.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub fn write_marker(run_dir: &Path, need: &RebootNeed) -> Result<()> {
    if need.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(run_dir)
        .with_context(|| format!("Failed to create {}", run_dir.display()))?;
    let marker = run_dir.join(MARKER);
    fs::write(&marker, MARKER_TEXT)
        .with_context(|| format!("Failed to write {}", marker.display()))?;
    let list = run_dir.join(MARKER_PACKAGES);
    let mut names: Vec<String> = fs::read_to_string(&list)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    for name in need.marker_names() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut content = names.join("\n");
    content.push('\n');
    fs::write(&list, content)
        .with_context(|| format!("Failed to write {}", list.display()))?;
    Ok(())
}

/// Whether the marker says a reboot is pending on the system under `root`.
#[must_use]
pub fn reboot_pending(root: &Path) -> bool {
    marker_dir(root).join(MARKER).is_file()
}

/// Who has to start a running program again.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RunsAs {
    /// The system's service manager: a service, such as `sshd.service`.
    Service(String),
    /// The user's service manager: a service of the user with this number.
    UserService(u32, String),
    /// The user who started it, by the name of the program.
    Program(String),
    /// Nobody can while the system runs: the service manager itself, and
    /// the message bus, which everything is connected to.
    System(String)
}

/// The services that cannot be started again without ending what uses them.
const HELD_SERVICES: &[&str] =
    &["dbus.service", "dbus-broker.service", "init.scope"];

/// How a control group path (`/system.slice/sshd.service`) and a program's
/// name say who runs it. `None` for what runs in a container, which has its
/// own files.
fn runs_as(cgroup: &str, program: &str) -> Option<RunsAs> {
    let parts: Vec<&str> = cgroup.split('/').collect();
    let is_container = |part: &&str| {
        *part == "machine.slice"
            || ["docker-", "libpod-", "crio-", "lxc."]
                .iter()
                .any(|start| part.starts_with(start))
    };
    if parts.iter().any(is_container) {
        return None;
    }
    let is_unit = |part: &&&str| {
        part.strip_suffix(".service").is_some() || **part == "init.scope"
    };
    let manager = parts.iter().position(|part| part.starts_with("user@"));
    if let Some(at) = manager {
        let uid = parts.get(at).and_then(|part| {
            part.strip_prefix("user@")?
                .strip_suffix(".service")?
                .parse()
                .ok()
        });
        let unit = parts.get(at + 1..).unwrap_or_default().iter().find(is_unit);
        return Some(match (uid, unit) {
            (Some(uid), Some(unit)) => {
                RunsAs::UserService(uid, (*unit).to_string())
            }
            _ => RunsAs::Program(program.to_string())
        });
    }
    Some(match parts.iter().find(is_unit) {
        Some(unit) if HELD_SERVICES.contains(unit) => {
            RunsAs::System(program.to_string())
        }
        Some(unit) => RunsAs::Service((*unit).to_string()),
        // A login session (`session-2.scope`), or no service manager.
        None => RunsAs::Program(program.to_string())
    })
}

/// The files in the text of `/proc/<pid>/maps`, and whether each is gone from
/// the disk (another may have its name by now).
fn mapped_files(maps: &str) -> impl Iterator<Item = (&Path, bool)> {
    let mut last = "";
    maps.lines().filter_map(move |line| {
        // `address perms offset dev inode      path`
        let path = line.find('/').and_then(|at| line.get(at..))?;
        // Each part of a file has a line.
        if std::mem::replace(&mut last, path) == path {
            return None;
        }
        Some(match path.strip_suffix(" (deleted)") {
            Some(path) => (Path::new(path), true),
            None => (Path::new(path), false)
        })
    })
}

/// What an update did not take out of use itself: `zoi`, which is about to
/// end, and what gave it its rights.
const ON_THEIR_WAY_OUT: &[&str] = &["zoi", "sudo", "doas"];

/// The programs that still use the old version of a replaced file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StillRunning(BTreeSet<RunsAs>);

impl StillRunning {
    /// Those that use a file `is_old` says is one: it gets its path, and
    /// whether that file is gone from the disk. Root sees all programs,
    /// others only their own.
    #[must_use]
    pub fn using(is_old: impl Fn(&Path, bool) -> bool) -> Self {
        Self::under(Path::new("/proc"), is_old)
    }

    /// [`Self::using`], with the processes under `proc`.
    fn under(proc: &Path, is_old: impl Fn(&Path, bool) -> bool) -> Self {
        let mut found = BTreeSet::new();
        let own = std::process::id();
        for entry in fs::read_dir(proc).into_iter().flatten().flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == own {
                continue;
            }
            // The program itself is in there too. Another user's process, or
            // one that ended just now, cannot be read.
            let dir = entry.path();
            let Ok(maps) = fs::read(dir.join("maps")) else {
                continue;
            };
            let maps = String::from_utf8_lossy(&maps);
            if !mapped_files(&maps).any(|(file, gone)| is_old(file, gone)) {
                continue;
            }
            let program = fs::read_to_string(dir.join("comm"))
                .unwrap_or_default()
                .trim()
                .to_string();
            if ON_THEIR_WAY_OUT.contains(&program.as_str()) {
                continue;
            }
            let cgroups =
                fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
            let cgroup = cgroups
                .lines()
                .find_map(|line| line.strip_prefix("0::"))
                .unwrap_or_default();
            found.extend(runs_as(cgroup, &program));
        }
        Self(found)
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the system's service `unit` is among them.
    #[must_use]
    pub fn has_service(&self, unit: &str) -> bool {
        self.0.contains(&RunsAs::Service(unit.to_string()))
    }

    /// What to do about them, a line each. `ends_session` tells of a service
    /// (and whether it is the user's own) that starting it again ends the
    /// user's session, and `me` is the user asking.
    #[must_use]
    pub fn hints(
        &self,
        me: u32,
        ends_session: impl Fn(&str, bool) -> bool
    ) -> Vec<String> {
        let mut services = Vec::new();
        let mut own_services = Vec::new();
        let mut others: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
        let mut programs = Vec::new();
        let mut session = Vec::new();
        let mut system = Vec::new();
        for run in &self.0 {
            match run {
                RunsAs::Service(unit) if ends_session(unit, false) => {
                    session.push(short(unit));
                }
                RunsAs::Service(unit) => services.push(short(unit)),
                // The user's own service manager and message bus.
                RunsAs::UserService(_, unit)
                    if HELD_SERVICES.contains(&unit.as_str())
                        || ends_session(unit, true) =>
                {
                    session.push(short(unit));
                }
                RunsAs::UserService(uid, unit) if *uid == me => {
                    own_services.push(short(unit));
                }
                RunsAs::UserService(uid, unit) => {
                    others.entry(*uid).or_default().push(short(unit));
                }
                RunsAs::Program(name) => programs.push(name.as_str()),
                RunsAs::System(name) => system.push(name.as_str())
            }
        }
        session.dedup();
        let mut hints = Vec::new();
        if !services.is_empty() {
            hints.push(format!(
                "services: zoi service restart {}",
                services.join(" ")
            ));
        }
        if !own_services.is_empty() {
            hints.push(format!(
                "your services: zoi service restart --user {}",
                own_services.join(" ")
            ));
        }
        for (uid, units) in others {
            hints.push(format!(
                "services of {}: {} (until they log in again)",
                zoi_core::accounts::user_name(uid),
                units.join(", ")
            ));
        }
        if !programs.is_empty() {
            hints.push(format!(
                "programs: close and start again: {}",
                programs.join(", ")
            ));
        }
        if !session.is_empty() {
            hints.push(format!("log out and in for: {}", session.join(", ")));
        }
        if !system.is_empty() {
            hints.push(format!("reboot for: {}", system.join(", ")));
        }
        hints
    }
}

/// The name of a service as people write it.
fn short(unit: &str) -> &str {
    unit.strip_suffix(".service").unwrap_or(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_group_says_who_runs_a_program() {
        let service = |unit: &str| Some(RunsAs::Service(unit.to_string()));
        let program = Some(RunsAs::Program("app".to_string()));
        let user = "/user.slice/user-1000.slice";
        for (cgroup, expected) in [
            ("/system.slice/sshd.service", service("sshd.service")),
            (
                "/system.slice/system-getty.slice/getty@tty1.service",
                service("getty@tty1.service")
            ),
            (
                "/system.slice/dbus-broker.service",
                Some(RunsAs::System("app".to_string()))
            ),
            ("/init.scope", Some(RunsAs::System("app".to_string()))),
            (&format!("{user}/session-2.scope"), program.clone()),
            (
                &format!("{user}/user@1000.service/app.slice/a.service"),
                Some(RunsAs::UserService(1000, "a.service".to_string()))
            ),
            (
                &format!("{user}/user@1000.service/app.slice/app-b-1.scope"),
                program.clone()
            ),
            ("/machine.slice/libpod-1.scope", None),
            ("/system.slice/docker-abc.scope", None),
            ("", program.clone())
        ] {
            assert_eq!(runs_as(cgroup, "app"), expected, "{cgroup}");
        }
    }

    #[test]
    fn programs_with_replaced_files_are_found() {
        let proc = tempfile::tempdir().expect("tempdir");
        let process = |pid: &str, comm: &str, cgroup: &str, maps: &str| {
            let dir = proc.path().join(pid);
            fs::create_dir(&dir).expect("mkdir");
            fs::write(dir.join("comm"), format!("{comm}\n")).expect("write");
            fs::write(dir.join("cgroup"), format!("0::{cgroup}\n"))
                .expect("write");
            fs::write(dir.join("maps"), maps).expect("write");
        };
        let line = |path: &str| {
            format!("7f00-7f01 r-xp 00000000 fe:00 42      {path}\n")
        };
        let old = line("/usr/lib/libssl.so.3 (deleted)");
        process("10", "sshd", "/system.slice/sshd.service", &old);
        process("11", "sshd", "/system.slice/sshd.service", &old);
        // It has the new one already.
        process(
            "12",
            "cupsd",
            "/system.slice/cups.service",
            &line("/usr/lib/libssl.so.3")
        );
        // Not a file of the update.
        process(
            "13",
            "app",
            "/user.slice/user-1000.slice/session-2.scope",
            &line("/memfd:x (deleted)")
        );
        process(
            "14",
            "firefox",
            "/user.slice/user-1000.slice/session-2.scope",
            &old
        );
        let user = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        process("15", "mpd", &format!("{user}/mpd.service"), &old);
        process("16", "sddm", "/system.slice/sddm.service", &old);

        process("17", "zoi", "/user.slice/session-2.scope", &old);
        let still = StillRunning::under(proc.path(), |file, gone| {
            gone && file == Path::new("/usr/lib/libssl.so.3")
        });
        assert!(still.has_service("sshd.service"));
        assert!(!still.has_service("cups.service"));
        let login = |unit: &str, _: bool| unit == "sddm.service";
        assert_eq!(
            still.hints(1000, login),
            [
                "services: zoi service restart sshd",
                "your services: zoi service restart --user mpd",
                "programs: close and start again: firefox",
                "log out and in for: sddm"
            ]
        );
        assert!(StillRunning::under(proc.path(), |_, _| false).is_empty());
    }

    /// `names` as owned strings.
    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn a_kernel_is_found_by_its_files() {
        let need = RebootNeed::of(
            &strings(&["linux-custom", "bash"]),
            &strings(&["${usrroot}/usr/lib/modules/6.12.1/kernel/a.ko"])
        );
        assert!(need.kernel);
        assert_eq!(need.packages, Vec::<String>::new());
        assert!(!need.soft_reboot_suffices());
        assert_eq!(need.marker_names(), strings(&["kernel"]));
        assert!(need.hint().starts_with("Reboot"));
    }

    #[test]
    fn firmware_is_found_by_its_files() {
        // `@core/linux/firmware` is called `firmware`.
        let files = strings(&["${usrroot}/usr/lib/firmware/i915/a.bin.zst"]);
        let need = RebootNeed::of(&strings(&["firmware"]), &files);
        assert!(!need.is_empty());
        assert!(!need.soft_reboot_suffices());
        assert_eq!(need.marker_names(), strings(&["firmware"]));
        assert!(package_needs_reboot("firmware", &files));
        assert!(!package_needs_reboot("firmware", &[]));
    }

    #[test]
    fn userspace_only_changes_suggest_a_soft_reboot() {
        let need = RebootNeed::of(
            &strings(&["glibc", "bash", "systemd", "glibc"]),
            &strings(&["${usrroot}/usr/lib/libc.so.6"])
        );
        assert_eq!(need.packages, strings(&["glibc", "systemd"]));
        assert!(need.soft_reboot_suffices());
        assert!(need.hint().contains("systemctl soft-reboot"));
    }

    #[test]
    fn microcode_needs_a_full_reboot() {
        let need = RebootNeed::of(&strings(&["intel-ucode"]), &[]);
        assert!(!need.soft_reboot_suffices());
    }

    #[test]
    fn nothing_to_reboot_for() {
        let need = RebootNeed::of(
            &strings(&["bash"]),
            &strings(&["${usrroot}/usr/bin/bash"])
        );
        assert!(need.is_empty());
        let dir = tempfile::tempdir().expect("temp dir");
        write_marker(dir.path(), &need).expect("write");
        assert!(!dir.path().join(MARKER).exists());
    }

    #[test]
    fn the_marker_accumulates_packages_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let run = dir.path().join("run");
        write_marker(&run, &RebootNeed::of(&strings(&["systemd"]), &[]))
            .expect("first");
        write_marker(
            &run,
            &RebootNeed::of(&strings(&["glibc", "systemd"]), &[])
        )
        .expect("second");
        assert_eq!(
            fs::read_to_string(run.join(MARKER)).expect("marker"),
            MARKER_TEXT
        );
        assert_eq!(
            fs::read_to_string(run.join(MARKER_PACKAGES)).expect("pkgs"),
            "systemd\nglibc\n"
        );
        assert!(reboot_pending(dir.path()));
    }
}
