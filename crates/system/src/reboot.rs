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

#[cfg(test)]
mod tests {
    use super::*;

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
