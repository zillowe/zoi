//! What the computer starts by itself when the system does not start.
//!
//! The menu's entries it may start are its *steps*, in this order: the normal
//! kernel, the fallback kernel (without one, the previous kernel), and the
//! newest snapshots. Every start of a step is counted, and a start that ends
//! with a working system forgets the count. A step whose tries are used up is
//! left out, so the next one starts. After the last one the menu stays open.
//! With a single step nothing is counted: there is nothing to go back to, and
//! it always starts.
//!
//! The rule for everything that restarts the computer by itself: only a start
//! that took one of its step's tries is restarted. Then each restart uses one
//! up, and only a start that works, the user or a new kernel gives them back.
//! `boot-watch` applies it: the parameters of an entry ([`watch_params`])
//! only say what it does after it found out that a try was taken.
//!
//! Each bootloader keeps the counts where it can: systemd-boot in the names of
//! its entries, GRUB in its environment file, and for Limine, which cannot
//! count, `/usr/lib/zoi/boot-watch` does in the initramfs ([`limine`]). See
//! [`crate::boot::BootloaderManager::counts`].

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::BootloaderConfig;

pub mod grub;
pub mod limine;
mod stop;

pub(crate) use stop::image as stop_image;

/// Where the settings the boot files were written with are, relative to the
/// system root: what is asked for while a configuration is applied is not yet
/// what [`crate::kernel::configured_boot`] reads.
pub const SETTINGS_FILE: &str = "var/lib/zoi/boot-steps.json";

/// The id of the entry at which the computer stops.
pub const STOP_ID: &str = "zoios-stop";

/// The kernel parameter with the seconds after which a start that makes no
/// progress counts as failed. Entries without it are never restarted.
pub const TIMEOUT_OPTION: &str = "zoi.boot.timeout=";

/// Seconds a frozen kernel is left alone before the hardware's watchdog
/// restarts the computer.
const WATCHDOG_SECONDS: u32 = 60;

/// Seconds a kernel panic is shown.
const PANIC_SECONDS: u32 = 30;

/// What makes a snapshot one that can be a step: its own system tells that it
/// started well.
const GOOD_UNIT: &str = "usr/lib/systemd/system/zoi-boot-good.service";

/// The settings of `bootloader({...})` about what starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The fallback kernel's package.
    pub fallback: Option<String>,
    /// How often each step is tried; 0 when nothing is counted.
    pub tries: u32,
    /// How many snapshots are steps.
    pub snapshots: u32,
    /// Seconds without progress after which a start counts as failed; 0
    /// leaves it alone.
    pub timeout: u32
}

impl Settings {
    /// Those of a `bootloader({...})` block.
    #[must_use]
    pub fn from_config(config: Option<&BootloaderConfig>) -> Self {
        let default = BootloaderConfig::default();
        let config = config.unwrap_or(&default);
        Self {
            fallback: config.fallback_package().map(str::to_string),
            tries: config.boot_tries().unwrap_or(0),
            snapshots: config
                .fallback_snapshots
                .unwrap_or(crate::config::DEFAULT_FALLBACK_SNAPSHOTS),
            timeout: config
                .start_timeout
                .unwrap_or(crate::config::DEFAULT_START_TIMEOUT)
        }
    }
}

/// The settings the boot files of the system under `root` are written with.
#[must_use]
pub fn settings(root: &Path) -> Settings {
    fs::read_to_string(root.join(SETTINGS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| {
            let boot = crate::kernel::configured_boot(root);
            Settings::from_config(boot.bootloader.as_ref())
        })
}

/// Records the settings of `config` as those the boot files of the system
/// under `root` are written with from now on.
///
/// # Errors
///
/// Returns an error if they cannot be written.
pub fn record_settings(
    root: &Path,
    config: Option<&BootloaderConfig>
) -> Result<()> {
    let text = serde_json::to_string(&Settings::from_config(config))?;
    let path = root.join(SETTINGS_FILE);
    if fs::read_to_string(&path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    zoi_core::atomic::write(&path, text, 0o644)
}

/// Whether the kernel package `package` (`@core/linux/lts`) is the one that
/// calls itself `pkgbase` (`linux-lts`) in its module tree: by its name, or
/// with that of the package or folder it belongs to in front.
#[must_use]
pub fn is_package(package: &str, pkgbase: &str) -> bool {
    let package = package.trim_start_matches('@');
    // Without a version (`@core/linux/lts@6.18`).
    let package = package.split('@').next().unwrap_or(package);
    let (path, sub) = match package.split_once(':') {
        Some((path, sub)) => (path, Some(sub)),
        None => (package, None)
    };
    let mut parts = path.rsplit('/').chain([""]);
    let name = parts.next().unwrap_or_default();
    let parent = parts.next().unwrap_or_default();
    let (whole, own) = match sub {
        Some(sub) => (format!("{name}-{sub}"), sub),
        None => (format!("{parent}-{name}"), name)
    };
    pkgbase == own || pkgbase == whole
}

/// Whether kernel `version` of the system under `root` is one of the
/// fallback kernel's package, installed or kept from before an update.
#[must_use]
pub fn is_fallback(root: &Path, settings: &Settings, version: &str) -> bool {
    settings.fallback.as_deref().is_some_and(|package| {
        crate::kernel::pkgbase_of(root, version)
            .is_some_and(|pkgbase| is_package(package, &pkgbase))
    })
}

/// Moves the item of `list` at `from` to `to`, which comes after it.
fn move_up<T>(list: &mut [T], from: usize, to: usize) {
    if let Some(part) = list.get_mut(from..=to) {
        part.rotate_left(1);
    }
}

/// Puts `kernels` of the system under `root` in the order of its menu, read
/// from the bottom: last the one it starts, before it the steps after that
/// ([`kernel_steps`]), and then the others, newest first.
///
/// The one it starts is the newest that is installed and not the fallback
/// kernel, whatever its version. After a downgrade, the newer kernel that is
/// kept from before is not it.
pub fn order_kernels<T>(
    root: &Path,
    kernels: &mut [T],
    version: impl Fn(&T) -> &str
) {
    let settings = settings(root);
    kernels.sort_by(|a, b| {
        crate::kernel::compare_kernel_versions(version(a), version(b))
    });
    let Some(last) = kernels.len().checked_sub(1) else {
        return;
    };
    let installed = |k: &T| crate::kernel::is_installed(root, version(k));
    let fallback = |k: &T| is_fallback(root, &settings, version(k));
    let default = kernels
        .iter()
        .rposition(|k| installed(k) && !fallback(k))
        .or_else(|| kernels.iter().rposition(installed))
        .or_else(|| kernels.iter().rposition(|k| !fallback(k)))
        .unwrap_or(last);
    move_up(kernels, default, last);
    let Some(mut end) = last.checked_sub(1) else {
        return;
    };
    let others = kernels.get(..=end).unwrap_or_default();
    let second = others
        .iter()
        .rposition(|k| fallback(k) && installed(k))
        .or_else(|| others.iter().rposition(fallback));
    if let Some(second) = second {
        move_up(kernels, second, end);
        let Some(before) = end.checked_sub(1) else {
            return;
        };
        end = before;
    }
    // Then the newest other one, before older copies of the fallback kernel.
    let others = kernels.get(..=end).unwrap_or_default();
    if let Some(previous) = others.iter().rposition(|k| !fallback(k)) {
        move_up(kernels, previous, end);
    }
}

/// The kernels of the menu `versions` (in [`order_kernels`]' order) that the
/// computer starts by itself, one after the other. None when nothing is
/// counted.
///
/// The previous kernel is one without a fallback kernel, and also while an
/// update of the fallback kernel has not been followed by a good start: its
/// version from before is still kept then.
#[must_use]
pub fn kernel_steps(root: &Path, versions: &[&str]) -> Vec<String> {
    let settings = settings(root);
    if settings.tries == 0 {
        return Vec::new();
    }
    let mut steps = Vec::new();
    let mut rest = versions.iter().rev();
    steps.extend(rest.next().map(ToString::to_string));
    let mut rest = rest.peekable();
    let mut certain = false;
    if let Some(second) = rest.peek()
        && is_fallback(root, &settings, second)
    {
        steps.push((**second).to_string());
        rest.next();
        certain = !crate::kernel::retained_kernels(root).iter().any(|k| {
            is_fallback(root, &settings, &k.version)
                && !steps.contains(&k.version)
        });
    }
    if !certain
        && let Some(previous) = rest.peek()
        && !is_fallback(root, &settings, previous)
    {
        steps.push((**previous).to_string());
    }
    steps
}

/// The `sort-key` of the entry of the kernel `version` in a menu of
/// `versions`, the default one last: the steps come first, in their order.
/// Those with the same one are listed newest first.
#[must_use]
pub fn kernel_sort_key(
    root: &Path,
    version: &str,
    versions: &[&str]
) -> &'static str {
    if versions.last() == Some(&version) {
        return "zoios";
    }
    let steps = kernel_steps(root, versions);
    match steps.iter().position(|step| step == version) {
        Some(1) => "zoios-1",
        Some(2) => "zoios-2",
        _ if is_fallback(root, &settings(root), version)
            && versions.iter().rev().nth(1) == Some(&version) =>
        {
            "zoios-1"
        }
        _ => OTHER_KERNEL_KEY
    }
}

/// The `sort-key` of the snapshots that are steps.
pub(crate) const SNAPSHOT_STEP_KEY: &str = "zoios-3";

/// The `sort-key` of the entry at which the computer stops.
pub(crate) const STOP_KEY: &str = "zoios-4";

/// The `sort-key` of the kernels that are only started by hand.
pub(crate) const OTHER_KERNEL_KEY: &str = "zoios-5";

/// The `sort-key` of the other snapshots.
pub(crate) const OTHER_SNAPSHOT_KEY: &str = "zoios-6";

/// Every `sort-key`, in the menu's order.
pub(crate) const SORT_KEYS: [&str; 7] = [
    "zoios",
    "zoios-1",
    "zoios-2",
    SNAPSHOT_STEP_KEY,
    STOP_KEY,
    OTHER_KERNEL_KEY,
    OTHER_SNAPSHOT_KEY
];

/// Those of the snapshots `numbers` that are steps, newest first. One whose
/// system cannot tell that it started well would only use up its tries.
#[must_use]
pub fn snapshot_steps(root: &Path, numbers: &[u32]) -> Vec<u32> {
    let settings = settings(root);
    if settings.tries == 0 {
        return Vec::new();
    }
    let dir = root.join(crate::snapshot::SNAPSHOTS_DIR.trim_start_matches('/'));
    let mut numbers: Vec<u32> = numbers
        .iter()
        .copied()
        .filter(|number| {
            dir.join(format!("{number}/snapshot/{GOOD_UNIT}"))
                .symlink_metadata()
                .is_ok()
        })
        .collect();
    numbers.sort_unstable_by(|a, b| b.cmp(a));
    numbers.truncate(settings.snapshots as usize);
    numbers
}

/// What the title of kernel `version` ends with in the menu.
#[must_use]
pub fn title_suffix(root: &Path, version: &str) -> &'static str {
    if is_fallback(root, &settings(root), version) {
        " (fallback kernel)"
    } else {
        ""
    }
}

/// The title of the entry at which the computer stops.
#[must_use]
pub fn stop_title(system: &str) -> String {
    format!("{system} did not start? Choose another entry")
}

/// Whether the user has set up the hardware's watchdog of the system under
/// `root`, on the kernel command line `cmdline` or in systemd's settings.
fn has_own_watchdog(root: &Path, cmdline: &str) -> bool {
    let set = |text: &str| {
        text.lines()
            .any(|line| line.trim().starts_with("RuntimeWatchdogSec="))
    };
    cmdline
        .split_whitespace()
        .any(|o| o.starts_with("systemd.watchdog_sec="))
        || ["etc/systemd/system.conf", "etc/systemd/system.conf.d"]
            .iter()
            .map(|path| root.join(path))
            .flat_map(|path| {
                let inside = fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|file| file.path());
                inside.chain([path.clone()]).collect::<Vec<_>>()
            })
            .filter_map(|path| fs::read_to_string(path).ok())
            .any(|text| set(&text))
}

/// Whether the user's kernel parameters `cmdline` say what a panic does.
fn has_own_panic(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|o| o.starts_with("panic="))
}

/// The kernel parameters of a step, besides `cmdline`, that tell `boot-watch`
/// how to restart the computer when it hangs: none when that is turned off.
/// They do nothing by themselves, and a kernel panic stops until `boot-watch`
/// knows that this start took a try. The user's own `panic=` and watchdog
/// stay.
#[must_use]
pub fn watch_params(root: &Path, cmdline: &str) -> String {
    let settings = settings(root);
    if settings.tries == 0 || settings.timeout == 0 {
        return String::new();
    }
    let mut params = vec![
        format!("zoi.boot.tries={}", settings.tries),
        format!("{TIMEOUT_OPTION}{}", settings.timeout),
    ];
    if !has_own_watchdog(root, cmdline) {
        params.push(format!("zoi.boot.watchdog={WATCHDOG_SECONDS}"));
    }
    if !has_own_panic(cmdline) {
        params.push(format!("panic=0 zoi.boot.panic={PANIC_SECONDS}"));
    }
    params.join(" ")
}

/// [`watch_params`] for GRUB, which adds them when it has counted the start:
/// they say that, and a panic restarts the computer from the beginning.
#[must_use]
pub fn counted_params(root: &Path, cmdline: &str) -> String {
    let params = watch_params(root, cmdline);
    if params.is_empty() {
        return params;
    }
    let params = params.replace("panic=0 ", &format!("panic={PANIC_SECONDS} "));
    format!("{COUNTED_OPTION} {params}")
}

/// The kernel parameter of a start that GRUB has counted.
const COUNTED_OPTION: &str = "zoi.boot.counted";

/// `cmdline` with `params` at its end.
#[must_use]
pub(crate) fn with_params(cmdline: &str, params: &str) -> String {
    format!("{} {params}", cmdline.trim()).trim().to_string()
}

/// How often a step was started since it last started well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Count {
    /// Its entry's id ([`crate::boot::entry_id`]).
    pub id: String,
    /// The starts.
    pub used: u32
}

/// The id of the step that runs with the kernel command line `cmdline` and
/// the kernel `kernel`.
#[must_use]
pub fn running_step(cmdline: &str, kernel: &str) -> String {
    if let Some(number) = crate::snapshot::booted_snapshot_in(cmdline) {
        return format!("zoios-snapshot-{number}");
    }
    if cmdline
        .split_whitespace()
        .any(|o| o == crate::kernel::PREVIOUS_OPTION)
    {
        return previous_id(kernel);
    }
    crate::boot::entry_id(kernel)
}

/// The id of the entry starting kernel `version` with its previous initramfs.
#[must_use]
pub fn previous_id(version: &str) -> String {
    format!("{}.previous", crate::boot::entry_id(version))
}

/// The step `id` in words, for people.
#[must_use]
pub fn describe(root: &Path, id: &str) -> String {
    let id = id.strip_prefix("zoios-").unwrap_or(id);
    if let Some(number) = id.strip_prefix("snapshot-") {
        return format!("snapshot {number}");
    }
    if let Some(version) = id.strip_suffix(".previous") {
        return format!("kernel {version} with its previous initramfs");
    }
    if is_fallback(root, &settings(root), id) {
        return format!("the fallback kernel {id}");
    }
    format!("kernel {id}")
}

/// Where the last failure is recorded, relative to the system root.
pub const FAILURE_FILE: &str = "var/lib/zoi/boot-failed.json";

/// What did not start, for the notice about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The id of the first step.
    pub wanted: String,
    /// The steps that used up their tries, by id, with their starts.
    pub failed: Vec<(String, u32)>,
    /// The id of the step that runs instead.
    pub runs: String,
    /// When that was found out, in seconds since the Unix epoch.
    pub time: u64,
    /// The last error in the journal of the start before.
    #[serde(default)]
    pub error: Option<String>,
    /// The first step is a new kernel that was not seen starting, and is
    /// tried once more: it stopped at once, or something else was started.
    #[serde(default)]
    pub unseen: bool
}

/// What failed before the step `runs` started, by the `counts` of the steps
/// in their order: those before it that have been started without success.
/// `None` when it is the first, or no other was started: the user chose it.
#[must_use]
pub fn failure(
    counts: &[Count],
    runs: &str,
    time: u64,
    error: Option<String>
) -> Option<Failure> {
    let wanted = counts.first()?.id.clone();
    if wanted == runs {
        return None;
    }
    let failed: Vec<(String, u32)> = counts
        .iter()
        .take_while(|count| count.id != runs)
        .filter(|count| count.used > 0)
        .map(|count| (count.id.clone(), count.used))
        .collect();
    (!failed.is_empty()).then(|| Failure {
        wanted,
        failed,
        runs: runs.to_string(),
        time,
        error,
        unseen: false
    })
}

/// The recorded failure of the system under `root`.
#[must_use]
pub fn recorded_failure(root: &Path) -> Option<Failure> {
    let text = fs::read_to_string(root.join(FAILURE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Records `failure`, or that there is none.
///
/// # Errors
///
/// Returns an error if the file cannot be written or removed.
pub fn record_failure(root: &Path, failure: Option<&Failure>) -> Result<()> {
    let path = root.join(FAILURE_FILE);
    if let Some(failure) = failure {
        return zoi_core::atomic::write(
            &path,
            serde_json::to_string(failure)?,
            0o644
        );
    }
    match fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(())
    }
}

/// Whether this start of the system under `root` goes back to something older
/// by itself, and why: recorded for `zoi system boot status` and the desktop's
/// notification, which cannot read the counts.
///
/// # Errors
///
/// Returns an error if the counts cannot be read, or the record written.
pub fn note_failure(root: &Path) -> Result<Option<Failure>> {
    let runs = this_start();
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let bootloader = running_bootloader(root)?;
    let mut found = failure(&bootloader.counts()?, &runs, time, None);
    if let Some(found) = &mut found {
        found.unseen = bootloader.waits_for(&found.wanted);
        // At a restart of the service, it stays the same one.
        match recorded_failure(root) {
            Some(known)
                if known.runs == found.runs && known.failed == found.failed =>
            {
                found.time = known.time;
                found.error = known.error;
            }
            _ => found.error = last_error()
        }
    }
    record_failure(root, found.as_ref())?;
    Ok(found)
}

/// The id of the step that runs now.
fn this_start() -> String {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let kernel = crate::limine::running_kernel().unwrap_or_default();
    running_step(&cmdline, &kernel)
}

/// How often each step of the system under `root` was started without success,
/// in their order.
///
/// # Errors
///
/// Returns an error if the bootloader's files cannot be read.
pub fn counts(root: &Path) -> Result<Vec<Count>> {
    running_bootloader(root)?.counts()
}

/// This start of the system under `root` works: the running step's count is
/// forgotten, and with it goes what was only kept until now, the previous
/// version of the fallback kernel and the previous initramfs. The latter only
/// with `tidy`: it changes the boot files, which needs the lock. Returns what
/// is worth telling.
///
/// # Errors
///
/// Returns an error if the count cannot be changed.
pub fn started_well(root: &Path, tidy: bool) -> Result<Vec<String>> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let kernel = crate::limine::running_kernel().unwrap_or_default();
    let mut notes = Vec::new();
    let bootloader = running_bootloader(root)?;
    // A computer that hibernated, and then started instead.
    bootloader.set_asleep(false)?;
    bootloader.forget_counts(Some(&[this_start()]))?;
    // In a snapshot `/boot` is that of the normal system.
    if tidy && crate::snapshot::booted_snapshot_in(&cmdline).is_none() {
        let boot = crate::limine::boot_id();
        match crate::kernel::confirm_new_initramfs(
            root, &kernel, &cmdline, &boot
        ) {
            Ok((_, more)) => notes.extend(more),
            Err(e) => notes.push(format!(
                "the previous initramfs could not be removed: {e:#}"
            ))
        }
        match crate::kernel::settle_fallback(root, &kernel) {
            Ok(more) => notes.extend(more),
            Err(e) => notes.push(format!(
                "the fallback kernel's previous version could not be removed: \
                 {e:#}"
            ))
        }
    }
    Ok(notes)
}

/// The computer under `root` hibernates now, or with `asleep` false it woke
/// up: until then its bootloader counts nothing, as it would write on a
/// partition the sleeping system has mounted, and waking up is not a start.
/// When it starts instead, that ends with the next good start.
///
/// # Errors
///
/// Returns an error if the bootloader's files cannot be changed.
pub fn sleep(root: &Path, asleep: bool) -> Result<()> {
    running_bootloader(root)?.set_asleep(asleep)
}

/// Forgets every count of the system under `root`: the next start is one of
/// the newest system again.
///
/// # Errors
///
/// Returns an error if they cannot be changed.
pub fn try_again(root: &Path) -> Result<()> {
    let bootloader = running_bootloader(root)?;
    bootloader.set_asleep(false)?;
    bootloader.forget_counts(None)?;
    record_failure(root, None)
}

/// This start does not count: it only installs updates or labels files, or
/// the user asked for a rescue shell.
///
/// # Errors
///
/// Returns an error if the count cannot be changed.
pub fn uncounted(root: &Path) -> Result<()> {
    running_bootloader(root)?.forget_counts(Some(&[this_start()]))
}

/// Removes what another way of finding out whether a start worked has left in
/// the system under `root`: its units, and the record of a kernel on trial,
/// with the EFI variables that go with it.
///
/// # Errors
///
/// Returns an error if a file or variable cannot be removed.
pub(crate) fn remove_leftovers(root: &Path) -> Result<()> {
    let units = root.join("etc/systemd/system");
    let trial = root.join("var/lib/zoi/limine-trial");
    if trial.exists()
        && root == Path::new("/")
        && let Some(variables) =
            crate::limine::LoaderVariables::of_this_machine()
    {
        variables.clear("LoaderEntryOneShot")?;
        variables.clear("LoaderEntryDefault")?;
    }
    let mut files = vec![trial];
    for unit in [
        "zoi-grub-boot-success.service",
        "zoi-limine-boot-success.service"
    ] {
        files.push(units.join("multi-user.target.wants").join(unit));
        files.push(units.join(unit));
    }
    for file in files {
        // A link to a file that is gone, too.
        if file.symlink_metadata().is_ok() {
            fs::remove_file(&file)
                .with_context(|| format!("removing {}", file.display()))?;
        }
    }
    Ok(())
}

/// The bootloader of the system under `root`, with its settings.
pub(crate) fn running_bootloader(
    root: &Path
) -> Result<Box<dyn crate::boot::BootloaderManager>> {
    let boot = crate::kernel::configured_boot(root);
    crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
}

/// The last error in the journal of the start before this one.
fn last_error() -> Option<String> {
    let out = std::process::Command::new("journalctl")
        .args(["-b", "-1", "-p", "err", "-n", "1", "-o", "cat"])
        .args(["--no-pager", "-q"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|line| line.trim().chars().take(200).collect::<String>())
        .filter(|line| !line.is_empty())
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;

    /// A system with the kernels `installed` and `kept`, each a version and
    /// its package's name for itself.
    fn system(
        config: &BootloaderConfig,
        installed: &[(&str, &str)],
        kept: &[(&str, &str)]
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (version, pkgbase) in installed {
            let tree = root.join("usr/lib/modules").join(version);
            fs::create_dir_all(tree.join("kernel")).expect("tree");
            fs::write(tree.join("pkgbase"), pkgbase).expect("pkgbase");
            fs::create_dir_all(root.join("boot")).expect("boot");
            for file in ["vmlinuz", "initramfs"] {
                let end = if file == "vmlinuz" { "" } else { ".img" };
                fs::write(
                    root.join(format!("boot/{file}-{pkgbase}{end}")),
                    version
                )
                .expect("file");
            }
        }
        for (version, pkgbase) in kept {
            let dir = root.join("boot/zoi-retained").join(version);
            fs::create_dir_all(&dir).expect("kept");
            for (file, text) in [
                ("vmlinuz", version),
                ("initramfs.img", version),
                ("pkgbase", pkgbase)
            ] {
                fs::write(dir.join(file), text).expect("file");
            }
        }
        record_settings(root, Some(config)).expect("settings");
        dir
    }

    /// Makes the snapshots `numbers` of the system under `root` ones that can
    /// tell that they started well.
    pub(crate) fn with_snapshots(root: &Path, numbers: &[u32]) {
        for number in numbers {
            let unit =
                root.join(format!(".snapshots/{number}/snapshot/{GOOD_UNIT}"));
            fs::create_dir_all(unit.parent().expect("parent")).expect("dir");
            fs::write(unit, "").expect("unit");
        }
    }

    /// `linux-lts` as the fallback kernel.
    fn with_lts() -> BootloaderConfig {
        BootloaderConfig {
            fallback: Some("@core/linux/lts".to_string()),
            ..Default::default()
        }
    }

    /// The menu of `versions`, the default first, and its steps.
    fn menu(root: &Path, versions: &[&str]) -> (Vec<String>, Vec<String>) {
        let mut sorted = versions.to_vec();
        order_kernels(root, &mut sorted, |v| v);
        let steps = kernel_steps(root, &sorted);
        sorted.reverse();
        (sorted.iter().map(ToString::to_string).collect(), steps)
    }

    #[test]
    fn a_package_is_known_by_its_kernels_name() {
        for (package, pkgbase) in [
            ("@core/linux/lts", "linux-lts"),
            ("@core/linux/lts@6.18.2-1", "linux-lts"),
            ("@core/linux-lts", "linux-lts"),
            ("@core/linux:lts", "linux-lts"),
            ("@core/linux", "linux"),
            ("linux", "linux")
        ] {
            assert!(is_package(package, pkgbase), "{package} {pkgbase}");
        }
        assert!(!is_package("@core/linux/lts", "linux"));
        assert!(!is_package("@core/linux", "linux-lts"));
        assert!(!is_package("@core/linux/lts", "linux-hardened"));
    }

    #[test]
    fn the_fallback_kernel_is_second_whatever_its_version() {
        for lts in ["6.18.2-1", "9.1.0-1"] {
            let dir = system(
                &with_lts(),
                &[("7.3.1-1", "linux"), (lts, "linux-lts")],
                &[("7.3.0-1", "linux")]
            );
            let (menu, steps) = menu(dir.path(), &["7.3.0-1", "7.3.1-1", lts]);
            assert_eq!(menu, ["7.3.1-1", lts, "7.3.0-1"]);
            assert_eq!(steps, ["7.3.1-1", lts]);
        }
    }

    #[test]
    fn the_previous_kernel_is_a_step_until_the_new_fallback_is_known_good() {
        let dir = system(
            &with_lts(),
            &[("7.3.1-1", "linux"), ("6.18.3-1", "linux-lts")],
            &[("7.3.0-1", "linux"), ("6.18.2-1", "linux-lts")]
        );
        let all = ["6.18.2-1", "6.18.3-1", "7.3.0-1", "7.3.1-1"];
        let (menu, steps) = menu(dir.path(), &all);
        assert_eq!(menu, ["7.3.1-1", "6.18.3-1", "7.3.0-1", "6.18.2-1"]);
        assert_eq!(steps, ["7.3.1-1", "6.18.3-1", "7.3.0-1"]);
    }

    #[test]
    fn without_a_fallback_the_previous_kernel_is_the_second_step() {
        let config = BootloaderConfig::default();
        let dir = system(
            &config,
            &[("7.3.1-1", "linux")],
            &[("7.2.9-1", "linux"), ("7.3.0-1", "linux")]
        );
        let versions = ["7.2.9-1", "7.3.0-1", "7.3.1-1"];
        let (_, steps) = menu(dir.path(), &versions);
        assert_eq!(steps, ["7.3.1-1", "7.3.0-1"]);

        // Nothing is started by itself when it is turned off.
        let off = BootloaderConfig {
            tries: Some(0),
            ..Default::default()
        };
        record_settings(dir.path(), Some(&off)).expect("settings");
        assert_eq!(menu(dir.path(), &versions).1, Vec::<String>::new());
        assert_eq!(watch_params(dir.path(), ""), "");
        assert_eq!(snapshot_steps(dir.path(), &[1, 2]), Vec::<u32>::new());
    }

    #[test]
    fn the_fallback_starts_when_it_is_the_only_kernel() {
        let dir = system(&with_lts(), &[("6.18.2-1", "linux-lts")], &[]);
        let (menu, steps) = menu(dir.path(), &["6.18.2-1"]);
        assert_eq!((menu.len(), steps.len()), (1, 1));
        assert_eq!(kernel_sort_key(dir.path(), "6.18.2-1", &["6.18.2-1"]), {
            "zoios"
        });
    }

    #[test]
    fn the_newest_snapshots_are_steps() {
        let dir = system(&BootloaderConfig::default(), &[], &[]);
        with_snapshots(dir.path(), &[1, 3, 7, 9, 10]);
        // 11 is from before starts were counted.
        let all = [3, 9, 11, 10, 1, 7];
        assert_eq!(snapshot_steps(dir.path(), &all), [10, 9, 7]);
        let none = BootloaderConfig {
            fallback_snapshots: Some(0),
            ..Default::default()
        };
        record_settings(dir.path(), Some(&none)).expect("settings");
        assert_eq!(snapshot_steps(dir.path(), &[3]), Vec::<u32>::new());
    }

    #[test]
    fn the_users_own_parameters_stay() {
        let dir = system(&BootloaderConfig::default(), &[], &[]);
        let root = dir.path();
        assert_eq!(
            watch_params(root, "quiet"),
            "zoi.boot.tries=2 zoi.boot.timeout=180 zoi.boot.watchdog=60 \
             panic=0 zoi.boot.panic=30"
        );
        assert_eq!(
            counted_params(root, ""),
            "zoi.boot.counted zoi.boot.tries=2 zoi.boot.timeout=180 \
             zoi.boot.watchdog=60 panic=30 zoi.boot.panic=30"
        );
        let own = "panic=5 systemd.watchdog_sec=10";
        let kept = "zoi.boot.tries=2 zoi.boot.timeout=180";
        assert_eq!(watch_params(root, own), kept);
        assert_eq!(
            counted_params(root, own),
            format!("zoi.boot.counted {kept}")
        );
        let conf = root.join("etc/systemd/system.conf.d");
        fs::create_dir_all(&conf).expect("dir");
        fs::write(conf.join("a.conf"), "[Manager]\nRuntimeWatchdogSec=20\n")
            .expect("conf");
        assert_eq!(
            watch_params(root, ""),
            "zoi.boot.tries=2 zoi.boot.timeout=180 panic=0 zoi.boot.panic=30"
        );
    }

    #[test]
    fn what_another_way_of_counting_left_goes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let units = root.join("etc/systemd/system");
        fs::create_dir_all(units.join("multi-user.target.wants")).expect("dir");
        fs::create_dir_all(root.join("var/lib/zoi")).expect("dir");
        fs::write(root.join("var/lib/zoi/limine-trial"), "7.3.1-1\n")
            .expect("trial");
        fs::write(units.join("mine.service"), "").expect("unit");
        for unit in ["zoi-grub-boot-success", "zoi-limine-boot-success"] {
            let name = format!("{unit}.service");
            fs::write(units.join(&name), "").expect("unit");
            std::os::unix::fs::symlink(
                format!("/etc/systemd/system/{name}"),
                units.join("multi-user.target.wants").join(&name)
            )
            .expect("link");
        }
        remove_leftovers(root).expect("remove");
        remove_leftovers(root).expect("nothing left");
        assert!(units.join("mine.service").is_file());
        assert!(!root.join("var/lib/zoi/limine-trial").exists());
        let left = fs::read_dir(units.join("multi-user.target.wants"));
        assert_eq!(left.expect("dir").count(), 0);
        assert_eq!(fs::read_dir(&units).expect("dir").count(), 2);
    }

    #[test]
    fn what_failed_is_what_came_before() {
        let count = |id: &str, used| Count {
            id: id.to_string(),
            used
        };
        let counts = [
            count("zoios-7.3.1-1", 2),
            count("zoios-6.18.2-1", 1),
            count("zoios-snapshot-4", 0)
        ];
        let found = failure(&counts, "zoios-6.18.2-1", 7, None).expect("one");
        assert_eq!(found.wanted, "zoios-7.3.1-1");
        assert_eq!(found.failed, [("zoios-7.3.1-1".to_string(), 2)]);
        assert_eq!(failure(&counts, "zoios-7.3.1-1", 7, None), None);
        // Chosen in the menu: nothing had failed.
        let fresh = [count("zoios-7.3.1-1", 0), count("zoios-6.18.2-1", 1)];
        assert_eq!(failure(&fresh, "zoios-6.18.2-1", 7, None), None);
    }

    #[test]
    fn the_running_step_is_known_by_its_command_line() {
        assert_eq!(running_step("quiet", "7.3.1-1"), "zoios-7.3.1-1");
        assert_eq!(
            running_step("quiet zoi.initramfs=previous", "7.3.1-1"),
            "zoios-7.3.1-1.previous"
        );
        assert_eq!(
            running_step(
                "rootflags=subvol=@snapshots/12/snapshot ro \
                 systemd.volatile=overlay",
                "7.3.1-1"
            ),
            "zoios-snapshot-12"
        );
    }
}
