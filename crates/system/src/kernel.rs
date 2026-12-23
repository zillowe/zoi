//! Kernel and boot artifact orchestration for `ZoiOS`.
//!
//! Installing a kernel package drops files into `/usr/lib/modules/<kver>` and
//! `/boot`. That is not enough to produce a bootable system: the module
//! dependency index has to be rebuilt, an initramfs has to be generated, the
//! kernel may need signing for Secure Boot, and the bootloader needs an entry
//! pointing at the result.
//!
//! Historically this lived only in the `zoid` daemon, which meant a plain
//! `zoi install linux` from a script updated the filesystem but left the
//! machine unbootable. The logic now lives here, keyed off the files a
//! transaction actually touched, and runs from the normal install/update paths.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use colored::Colorize;

use crate::account::RetainedKernel;

/// Directory, relative to the system root, where installed kernels land.
///
/// Arch and Fedora both use `/boot`, which is what a bootloader configured with
/// a sane default looks for.
const BOOT_DIR: &str = "boot";

/// Module tree location, relative to the system root.
const MODULES_DIR: &str = "usr/lib/modules";

/// Filename prefixes that identify an installed kernel image.
const KERNEL_PREFIXES: &[&str] =
    &["vmlinuz-", "bzImage-", "vmlinux-", "Image-"];

/// Filename prefixes that identify an initramfs image.
const INITRD_PREFIXES: &[&str] = &["initramfs-", "initrd-", "initrd.img-"];

/// Returns the effective system root for kernel operations.
///
/// Kernel work happens against the live root during a normal transaction, and
/// against `--target` during `zoi system distro build`. The sysroot is already
/// set by both callers, so honouring it here is what makes the same code path
/// serve a running machine and an image being assembled.
pub fn system_root() -> PathBuf {
    zoi_core::sysroot::get_sysroot().unwrap_or_else(|| PathBuf::from("/"))
}

/// Whether the kernel command line `cmdline` started a live system: one
/// dracut's `dmsquash-live` or `livenet` found, in an image it cannot
/// change.
fn starts_live_system(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|word| {
        word == "rd.live.image"
            || word.starts_with("rd.live.image=")
            || word.starts_with("root=live:")
    })
}

/// A kernel discovered on the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelImage {
    /// Kernel version string, e.g. `6.11.4-arch1-1`.
    pub version: String,
    /// Absolute path to the compressed kernel image.
    pub image: PathBuf,
    /// Absolute path to the initramfs, when one exists.
    pub initrd: Option<PathBuf>,
    /// Absolute path to the matching module tree.
    pub modules: Option<PathBuf>
}

/// The initramfs generator available in a given root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitramfsTool {
    /// `dracut`, the generator used by Fedora and derivatives.
    Dracut,
    /// `mkinitcpio`, the generator used by Arch.
    Mkinitcpio,
    /// `booster`, the generator used by some Nix and systemd-based
    /// distributions.
    Booster
}

impl InitramfsTool {
    /// Returns the binary name used to probe for this tool.
    fn binary(self) -> &'static str {
        match self {
            Self::Dracut => "dracut",
            Self::Mkinitcpio => "mkinitcpio",
            Self::Booster => "booster"
        }
    }
}

/// Lists the kernel versions that have a module tree installed.
///
/// The module tree is the authority rather than `/boot`, because a module tree
/// with no matching kernel image means an incomplete install (the kernel file
/// was removed, or the package shipped only headers).
///
/// # Errors
///
/// Returns an error if the module directory cannot be read.
pub fn installed_versions(root: &Path) -> Result<Vec<String>> {
    let modules_root = root.join(MODULES_DIR);
    if !modules_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut versions = BTreeSet::new();
    for entry in fs::read_dir(&modules_root)? {
        let entry = entry?;
        if !entry.path().is_dir() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            versions.insert(name.to_string());
        }
    }
    Ok(versions.into_iter().collect())
}

/// Finds the kernel images present in `<root>/boot`.
///
/// Sorted by version so callers that pick "the newest kernel" get a
/// deterministic answer.
///
/// # Errors
///
/// Returns an error if the boot directory cannot be read.
pub fn discover_kernels(root: &Path) -> Result<Vec<KernelImage>> {
    let versions = installed_versions(root)?;
    let mut kernels = Vec::new();

    for version in versions {
        let modules = root.join(MODULES_DIR).join(&version);
        let image = find_kernel_image(root, &version);

        // A module tree with no bootable image is not a kernel we can boot, so
        // it is skipped rather than reported as a broken entry.
        let Some(image) = image else {
            continue;
        };

        kernels.push(KernelImage {
            initrd: find_initrd(root, &version),
            version,
            image,
            modules: Some(modules)
        });
    }

    // Oldest first, so a boot menu reads chronologically and the
    // `max_by` in `latest_kernel` picks the genuinely newest one.
    kernels.sort_by(|a, b| compare_kernel_versions(&a.version, &b.version));

    Ok(kernels)
}

/// Compares two kernel version strings the way a package manager would.
///
/// Kernel versions are not `SemVer`. Arch ships `6.11.4.arch1-1`, Fedora ships
/// `6.11.4-300.fc41`, and both need to order correctly against `6.9.0`. A plain
/// string comparison gets this catastrophically wrong: `"6.9.0" > "6.11.0"`
/// because `'9' > '1'` at the second digit, so the newest kernel would be
/// reported as the oldest.
///
/// The comparison splits each version into alternating numeric and
/// non-numeric runs and compares run by run. Numeric runs compare as numbers,
/// which fixes the `6.9` vs `6.11` case; everything else compares
/// lexicographically, which is what makes `arch1` sort before `arch2`. This is
/// the same shape as RPM's `rpmvercmp`, reduced to what version strings
/// actually use.
///
/// Returns `Ordering::Equal` for versions that are genuinely indistinguishable,
/// which keeps the sort stable and therefore deterministic.
pub fn compare_kernel_versions(a: &str, b: &str) -> Ordering {
    let mut left = VersionRuns::new(a);
    let mut right = VersionRuns::new(b);

    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(l), Some(r)) => {
                let ord = compare_run(&l, &r);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Splits a version into its numeric and non-numeric runs.
struct VersionRuns {
    /// The version string being scanned, as characters.
    chars: Vec<char>,
    /// Cursor into `chars`.
    position: usize
}

impl VersionRuns {
    /// Starts a scanner positioned at the beginning of `version`.
    fn new(version: &str) -> Self {
        Self {
            chars: version.chars().collect(),
            position: 0
        }
    }
}

impl Iterator for VersionRuns {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        if self.position >= self.chars.len() {
            return None;
        }

        let start = self.position;

        // The cursor has already been bounds-checked above, so this read is
        // guaranteed to hit a character.
        let numeric = self
            .chars
            .get(self.position)
            .is_some_and(char::is_ascii_digit);

        // Walking with `get` rather than an index makes the end of input the
        // loop's own terminating condition: `None` ends the run instead of
        // needing a separate length comparison first.
        while self
            .chars
            .get(self.position)
            .is_some_and(|c| c.is_ascii_digit() == numeric)
        {
            self.position += 1;
        }

        // `position` only ever moved forward from `start`, and stopped at
        // either the end of the input or the first character of a different
        // kind, so the range is always well formed.
        Some(self.chars.get(start..self.position)?.iter().collect())
    }
}

/// Compares a single run from each version.
fn compare_run(left: &str, right: &str) -> Ordering {
    let left_num = left.parse::<u128>();
    let right_num = right.parse::<u128>();

    match (left_num, right_num) {
        (Ok(l), Ok(r)) => {
            // Compare numerically. Leading zeros are stripped first so `1.007`
            // and `1.7` are treated as equal rather than as 7 vs 1007.
            let l_trim = l;
            let r_trim = r;
            l_trim.cmp(&r_trim)
        }
        _ => left.cmp(right)
    }
}

/// Returns the newest discovered kernel, if any.
///
/// # Errors
///
/// Returns an error if the boot directory cannot be read.
pub fn latest_kernel(root: &Path) -> Result<Option<KernelImage>> {
    Ok(discover_kernels(root)?
        .into_iter()
        .max_by(|a, b| compare_kernel_versions(&a.version, &b.version)))
}

/// The package name of the kernel `version` (`linux`, `linux-lts`), from
/// its module tree's `pkgbase` file. Kernel packages that write it install
/// their image and initramfs as `/boot/vmlinuz-<pkgbase>` and
/// `/boot/initramfs-<pkgbase>.img`, as Arch Linux does, so the names carry
/// no version.
fn kernel_pkgbase(root: &Path, version: &str) -> Option<String> {
    let pkgbase = fs::read_to_string(
        root.join(MODULES_DIR).join(version).join("pkgbase")
    )
    .ok()?;
    let pkgbase = pkgbase.trim();
    let valid = !pkgbase.is_empty()
        && pkgbase
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    valid.then(|| pkgbase.to_string())
}

/// Searches `/boot` for a kernel image matching `version`.
fn find_kernel_image(root: &Path, version: &str) -> Option<PathBuf> {
    let boot = root.join(BOOT_DIR);
    if !boot.is_dir() {
        return None;
    }

    // A kernel named after its package (`vmlinuz-linux`).
    if let Some(pkgbase) = kernel_pkgbase(root, version) {
        let image = boot.join(format!("vmlinuz-{pkgbase}"));
        if image.is_file() {
            return Some(image);
        }
    }

    // Exact `<prefix><version>` first, because a distro may ship both a
    // generic and a vendor-suffixed image and the plain name is the one the
    // bootloader should boot.
    let candidates: Vec<PathBuf> = KERNEL_PREFIXES
        .iter()
        .map(|p| boot.join(format!("{p}{version}")))
        .filter(|p| p.is_file())
        .collect();

    if !candidates.is_empty() {
        return Some(candidates.into_iter().next().expect("non-empty"));
    }

    // Fall back to a prefix scan, tolerating a packaging scheme that encodes
    // the version differently (`Image-`, `vmlinux-`, a vendor suffix).
    //
    // The version must still appear in the filename. Without that check a
    // headers-only module tree for 6.11.0 would be matched against the 6.10.0
    // image lying next to it, and the boot entry would pair the wrong kernel
    // with the wrong initramfs.
    fs::read_dir(&boot)
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_file() {
                return false;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            KERNEL_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && name.contains(version)
        })
        .min()
}

/// Searches `/boot` for an initramfs matching `version`.
fn find_initrd(root: &Path, version: &str) -> Option<PathBuf> {
    let boot = root.join(BOOT_DIR);
    if !boot.is_dir() {
        return None;
    }

    // An initramfs named after its kernel's package
    // (`initramfs-linux.img`).
    if let Some(pkgbase) = kernel_pkgbase(root, version) {
        let initrd = boot.join(format!("initramfs-{pkgbase}.img"));
        if initrd.is_file() {
            return Some(initrd);
        }
    }

    // Prefer the exact name, then the shortest match. Shortest matters when
    // both `initramfs-<version>.img` and `initramfs-<version>-fallback.img`
    // exist: the fallback is the larger, emergency variant.
    let mut matches: Vec<PathBuf> = fs::read_dir(&boot)
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_file() {
                return false;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            if !INITRD_PREFIXES.iter().any(|p| name.starts_with(p)) {
                return false;
            }
            // Require the version to appear in the name so two installed
            // kernels do not borrow each other's initramfs.
            name.contains(version)
        })
        .collect();

    matches.sort_by_key(|p| {
        p.file_name().map_or(usize::MAX, std::ffi::OsStr::len)
    });
    matches.into_iter().next()
}

/// Detects which initramfs generator is installed in `root`.
///
/// Order matters. `dracut` is checked first because it is the most common and
/// because a system with both installed is overwhelmingly configured for
/// dracut.
pub fn detect_initramfs_tool(root: &Path) -> Option<InitramfsTool> {
    // Probing for the binary under the root. On a live system the binary is
    // on PATH, but during a build the root is a directory tree, so the common
    // bin directories are checked directly.
    let candidates = [
        InitramfsTool::Dracut,
        InitramfsTool::Mkinitcpio,
        InitramfsTool::Booster
    ];

    for tool in candidates {
        for dir in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            if root
                .join(dir.trim_start_matches('/'))
                .join(tool.binary())
                .is_file()
            {
                return Some(tool);
            }
        }
    }

    // Nothing under the root. Fall back to the host PATH, which is the correct
    // answer when applying to the live system and the generator was installed
    // before this package was.
    candidates
        .into_iter()
        .find(|&tool| which_on_path(tool.binary()))
}

/// Returns true when `binary` is resolvable on the current `PATH`.
fn which_on_path(binary: &str) -> bool {
    find_on_path(binary).is_some()
}

/// Where `binary` is on the current `PATH`.
fn find_on_path(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var("PATH").ok()?;
    path.split(':')
        .map(|dir| Path::new(dir).join(binary))
        .find(|candidate| candidate.is_file())
}

/// Rebuilds the module dependency index with `depmod`.
///
/// `depmod -a <version>` rather than plain `-a`, because `-a` scans every tree
/// present and would spend minutes rebuilding module trees for kernels that are
/// no longer installed.
///
/// # Errors
///
/// Returns an error if `depmod` is not installed or exits non-zero.
pub fn run_depmod(root: &Path, versions: &[String]) -> Result<()> {
    if !has_binary(root, "depmod") && !which_on_path("depmod") {
        println!("depmod not available, skipping module index rebuild");
        return Ok(());
    }

    for version in versions {
        // Only rebuild for trees that actually exist.
        if !root.join(MODULES_DIR).join(version).is_dir() {
            continue;
        }

        println!(
            "{} Rebuilding module index for {version}...",
            "::".bold().blue()
        );

        let mut cmd = Command::new("depmod");
        cmd.arg("-a").arg(version);

        let status = run_in_root(root, &mut cmd)
            .with_context(|| format!("depmod failed for kernel {version}"))?;

        if !status {
            bail!("depmod exited with a failure status for kernel {version}");
        }
    }

    Ok(())
}

/// The initramfs of kernel `version` in `root`, as a path inside that root:
/// `/boot/initramfs-<package>.img`, named after the kernel's package as
/// Zoidberg's kernels are (`initramfs-linux.img`), else after the version.
/// This is where `find_initrd` (and so the boot entries) look.
///
/// dracut must be given it: left to choose, dracut writes into
/// `<ESP>/<machine-id>/<version>/` when the ESP has a `<machine-id>`
/// directory (which systemd tools or an earlier installation may leave), and
/// fails when that version directory is missing.
#[must_use]
pub fn initramfs_path(root: &Path, version: &str) -> String {
    let name =
        kernel_pkgbase(root, version).unwrap_or_else(|| version.to_string());
    format!("/{BOOT_DIR}/initramfs-{name}.img")
}

/// Copies the image a kernel package ships in its module tree
/// (`/usr/lib/modules/<version>/vmlinuz`, Arch Linux's layout) to
/// `/boot/vmlinuz-<package>` (or `/boot/vmlinuz-<version>` without a
/// `pkgbase`), where the boot entries look, when it differs. A tree
/// restored by retention ([`RETAINED_MARKER`]) is skipped.
///
/// # Errors
///
/// Returns an error if an image cannot be copied.
pub fn install_kernel_images(root: &Path, versions: &[String]) -> Result<()> {
    for version in versions {
        let modules = root.join(MODULES_DIR).join(version);
        let shipped = modules.join("vmlinuz");
        if !shipped.is_file() || modules.join(RETAINED_MARKER).exists() {
            continue;
        }
        let name =
            kernel_pkgbase(root, version).unwrap_or_else(|| version.clone());
        let boot = root.join(BOOT_DIR);
        let target = boot.join(format!("vmlinuz-{name}"));
        let same = match (fs::read(&shipped), fs::read(&target)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false
        };
        if same {
            continue;
        }
        fs::create_dir_all(&boot)
            .with_context(|| format!("Failed to create {}", boot.display()))?;
        let partial = boot.join(format!(".vmlinuz-{name}.zoi-new"));
        fs::copy(&shipped, &partial)
            .with_context(|| format!("Failed to copy {}", shipped.display()))?;
        fs::rename(&partial, &target).with_context(|| {
            format!("Failed to install {}", target.display())
        })?;
    }
    Ok(())
}

/// Generates an initramfs for `version` using whichever tool is installed.
///
/// Returns the path to the generated initramfs so the caller can hand it
/// straight to the bootloader. When no generator is available the existing
/// initramfs (if any) is returned unchanged, so a distro that ships a
/// prebuilt one still gets a boot entry.
///
/// # Errors
///
/// Returns an error if the initramfs generator is not installed, exits
/// non-zero, or its output cannot be written.
pub fn generate_initramfs(
    root: &Path,
    version: &str
) -> Result<Option<PathBuf>> {
    let Some(tool) = detect_initramfs_tool(root) else {
        println!(
            "No initramfs generator found (looked for dracut, mkinitcpio, \
             booster). Using the shipped initramfs if present."
        );
        return Ok(find_initrd(root, version));
    };

    println!(
        "{} Generating initramfs for {version} with {}...",
        "::".bold().blue(),
        tool.binary()
    );

    let mut cmd = match tool {
        InitramfsTool::Dracut => {
            let mut c = Command::new("dracut");
            // --force so an update replaces the previous image rather than
            // being skipped as up to date.
            c.arg("--force").arg("--kver").arg(version);
            // Where find_initrd looks (see initramfs_path).
            c.arg(initramfs_path(root, version));
            // dracut defaults to host-only, tailoring the image to the
            // machine it runs on; building into another root (an image or
            // an install target) would tailor it to the build machine.
            if root != Path::new("/") {
                c.arg("--no-hostonly");
            }
            c
        }
        InitramfsTool::Mkinitcpio => {
            let mut c = Command::new("mkinitcpio");
            c.arg("-k").arg(version).arg("-g").arg("-P");
            c
        }
        InitramfsTool::Booster => {
            let mut c = Command::new("booster");
            c.arg("build").arg("-k").arg(version);
            c
        }
    };

    let status = run_in_root(root, &mut cmd).with_context(|| {
        format!("{} failed for kernel {version}", tool.binary())
    })?;

    if !status {
        bail!(
            "{} exited with a failure status for kernel {version}",
            tool.binary()
        );
    }

    Ok(find_initrd(root, version))
}

// ---------------------------------------------------------------------------
// Kernel retention
// ---------------------------------------------------------------------------
//
// An upgrade replaces a kernel package, which deletes the previous kernel's
// image, initramfs and module tree. Retention keeps that kernel bootable:
//
// - its image and initramfs are copied into `/boot/zoi-retained/<version>/`,
//   beside the live kernels, so they are on the filesystem the bootloader reads
//   kernels from (the ESP or XBOOTLDR when `/boot` is one, which systemd-boot
//   and Limine need; GRUB reads `/boot` wherever it is);
// - its module tree is staged in `/var/lib/zoi/kernels/<version>/modules`
//   before the upgrade (hard links where possible, so it costs no space), and
//   moved back to `/usr/lib/modules/<version>` once the upgrade removed the
//   package's files, marked with [`RETAINED_MARKER`]. A real directory at the
//   place the kernel looks is the only form that works from the first moment of
//   every boot: the initramfs, udev's coldplug and `modprobe` all read
//   `/usr/lib/modules/$(uname -r)` before `/var` (often another subvolume or
//   partition) is mounted, and a btrfs snapshot of `/` then has the modules of
//   every kernel its menu offers.

/// Directory, relative to the system root, holding the retention index and
/// the module trees staged before an upgrade.
///
/// Outside `/usr/lib/modules` on purpose: that is owned by kernel packages,
/// so anything staged inside it would be deleted by the very uninstall that
/// retention is meant to survive.
const RETENTION_DIR: &str = "var/lib/zoi/kernels";

/// Directory, relative to the system root, holding the retained kernels'
/// images and initramfs images, one directory per version.
pub const RETAINED_BOOT_DIR: &str = "boot/zoi-retained";

/// File recording which kernels are retained and why.
const RETENTION_INDEX: &str = "index.json";

/// File marking a module tree in `/usr/lib/modules` as restored by
/// retention (owned by no package), so pruning knows it may delete it.
pub const RETAINED_MARKER: &str = ".zoi-retained";

/// Files of a module tree that are not restored: `pkgbase` and `vmlinuz`
/// identify the tree as an installed kernel package's (to `find_kernel_image`
/// and to the distribution's initramfs hooks), which a retained kernel is
/// not.
const NOT_RESTORED: &[&str] = &["pkgbase", "vmlinuz"];

/// Reads the retention index.
fn read_retention_index(root: &Path) -> Vec<RetainedKernel> {
    let path = root.join(RETENTION_DIR).join(RETENTION_INDEX);
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    // A corrupt index must not block a kernel update, so a parse failure is
    // treated as "nothing retained" rather than propagated.
    serde_json::from_str(&content).unwrap_or_default()
}

/// Writes the retention index.
fn write_retention_index(
    root: &Path,
    entries: &[RetainedKernel]
) -> Result<()> {
    let dir = root.join(RETENTION_DIR);
    fs::create_dir_all(&dir)?;
    let path = dir.join(RETENTION_INDEX);
    fs::write(&path, serde_json::to_string_pretty(entries)?)?;
    Ok(())
}

/// Lists retained kernels, oldest first.
pub fn retained_kernels(root: &Path) -> Vec<RetainedKernel> {
    read_retention_index(root)
}

/// The directory (a host path) holding the image and initramfs of retained
/// kernel `version`.
fn retained_boot_dir(root: &Path, version: &str) -> PathBuf {
    root.join(RETAINED_BOOT_DIR).join(version)
}

/// The directory (a host path) where retained kernel `version` was kept
/// before its files moved: its staged module tree, and (retained by an
/// older Zoi) its image and initramfs.
fn retention_stage(root: &Path, version: &str) -> PathBuf {
    root.join(RETENTION_DIR).join(version)
}

/// The first of the file `name` in `version`'s boot directory and, for
/// kernels retained by an older Zoi, its retention directory.
fn retained_file(
    root: &Path,
    version: &str,
    names: &[&str]
) -> Option<PathBuf> {
    [
        retained_boot_dir(root, version),
        retention_stage(root, version)
    ]
    .iter()
    .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
    .find(|path| path.is_file())
}

/// Builds a [`KernelImage`] describing a retained kernel.
///
/// The paths are computed from `root` rather than read from the index, so
/// a kernel retained while building a system into another directory still
/// resolves once that system boots.
fn retained_as_kernel_image(
    root: &Path,
    retained: &RetainedKernel
) -> Option<KernelImage> {
    let version = &retained.version;
    let image = retained_file(root, version, &["vmlinuz"])?;
    let modules = root.join(MODULES_DIR).join(version);
    Some(KernelImage {
        version: version.clone(),
        image,
        initrd: retained_file(root, version, &["initramfs.img", "initramfs"]),
        modules: modules.is_dir().then_some(modules)
    })
}

/// Preserves the currently installed kernels before an upgrade removes them.
///
/// Must run *before* the uninstall of the old kernel version. Kernels that are
/// still present in the normal locations are skipped, so calling this on every
/// transaction is cheap and idempotent.
///
/// Returns the kernels that were newly retained.
///
/// # Errors
///
/// Returns an error if a retained snapshot cannot be written.
pub fn retain_current_kernels(limit: u32) -> Result<Vec<String>> {
    let root = system_root();
    retain_current_kernels_in(&root, limit)
}

/// The root-explicit form of [`retain_current_kernels`].
///
/// # Errors
///
/// Returns an error if a retained snapshot cannot be written under
/// `root`.
pub fn retain_current_kernels_in(
    root: &Path,
    limit: u32
) -> Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    let mut index = read_retention_index(root);

    // `limit` is the total number kept, and the newly installed kernel is not
    // yet in the retention area, so `limit - 1` previous kernels survive. With
    // the default of 3 that means two fallbacks, which is what Fedora's
    // effective behaviour amounts to in practice.
    let capacity = limit.saturating_sub(1) as usize;

    let kernels = discover_kernels(root)?;
    let mut newly_retained = Vec::new();

    for kernel in kernels {
        if index.iter().any(|k| k.version == kernel.version) {
            continue;
        }
        retain_one(root, &kernel)?;
        let guest = |path: PathBuf| crate::uki::guest_path(root, &path);
        let boot_dir = retained_boot_dir(root, &kernel.version);
        index.push(RetainedKernel {
            version: kernel.version.clone(),
            image: guest(boot_dir.join("vmlinuz")),
            initrd: kernel
                .initrd
                .as_ref()
                .map(|_| guest(boot_dir.join("initramfs.img"))),
            modules: kernel
                .modules
                .as_ref()
                .map(|_| guest(root.join(MODULES_DIR).join(&kernel.version))),
            retained_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        });

        newly_retained.push(kernel.version.clone());
    }

    // Oldest retained kernels are dropped first.
    index.sort_by(|a, b| compare_kernel_versions(&a.version, &b.version));

    let mut pruned = Vec::new();
    while index.len() > capacity {
        let victim = index.remove(0);
        remove_retained_files(root, &victim.version);
        pruned.push(victim.version);
    }

    if !newly_retained.is_empty() || !pruned.is_empty() {
        write_retention_index(root, &index)?;
    }

    for version in &pruned {
        println!("{} Pruned retained kernel {version}", "::".dimmed());
    }

    Ok(newly_retained)
}

/// Copies `kernel`'s image and initramfs into its retained boot directory,
/// and stages its module tree.
fn retain_one(root: &Path, kernel: &KernelImage) -> Result<()> {
    let boot_dir = retained_boot_dir(root, &kernel.version);
    fs::create_dir_all(&boot_dir)
        .with_context(|| format!("Failed to create {}", boot_dir.display()))?;
    fs::copy(&kernel.image, boot_dir.join("vmlinuz")).with_context(|| {
        format!("Failed to retain kernel image {}", kernel.image.display())
    })?;
    // The initramfs is copied too, and it is large. Retaining it is still
    // the right trade: a fallback kernel without its initramfs cannot mount
    // a root filesystem, so it would be useless precisely when needed.
    if let Some(initrd) = kernel.initrd.as_ref().filter(|i| i.is_file()) {
        fs::copy(initrd, boot_dir.join("initramfs.img")).with_context(
            || format!("Failed to retain initramfs {}", initrd.display())
        )?;
    }
    if let Some(modules) = kernel.modules.as_ref().filter(|m| m.is_dir()) {
        let stage = retention_stage(root, &kernel.version).join("modules");
        if stage.exists() {
            fs::remove_dir_all(&stage).with_context(|| {
                format!("Failed to remove {}", stage.display())
            })?;
        }
        // Still in use until the upgrade removes it: linked, or copied.
        link_tree(modules, &stage).with_context(|| {
            format!("Failed to retain the module tree {}", modules.display())
        })?;
    }
    Ok(())
}

/// Recreates the tree `src` at `dst`: directories are created, symbolic
/// links copied as links (a module tree's `build` link usually points at
/// sources that are not installed), and files hard-linked, or copied when
/// `dst` is on another filesystem.
fn link_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            link_tree(&from, &to)?;
        } else if kind.is_symlink() {
            copy_symlink(&from, &to)?;
        } else if fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Copies the symbolic link `from` to `to`, as a link.
fn copy_symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    let target = fs::read_link(from)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, to)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, to);
        Ok(())
    }
}

/// Moves the tree `src` into `dst`, merging with what `dst` already holds
/// (what is there is kept), and leaves `src` removed. Entries named in
/// `skip` at the top level are not moved. A rename is tried first; across
/// filesystems the tree is copied.
fn move_tree_into(
    src: &Path,
    dst: &Path,
    skip: &[&str]
) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip.iter().any(|s| name == *s) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let kind = entry.file_type()?;
        if to.symlink_metadata().is_ok() {
            if kind.is_dir() && to.is_dir() {
                move_tree_into(&from, &to, &[])?;
            }
            continue;
        }
        if fs::rename(&from, &to).is_ok() {
            continue;
        }
        if kind.is_dir() {
            move_tree_into(&from, &to, &[])?;
        } else if kind.is_symlink() {
            copy_symlink(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    fs::remove_dir_all(src)
}

/// Deletes the files of retained kernel `version`: its boot directory, its
/// staging directory and the module tree retention restored (only when it
/// carries [`RETAINED_MARKER`] and no installed kernel uses it).
fn remove_retained_files(root: &Path, version: &str) {
    let _ = fs::remove_dir_all(retained_boot_dir(root, version));
    let _ = fs::remove_dir_all(retention_stage(root, version));
    let modules = root.join(MODULES_DIR).join(version);
    let marker = modules.join(RETAINED_MARKER);
    if marker.is_file() {
        if find_kernel_image(root, version).is_some() {
            // Installed again: the tree is the package's now.
            let _ = fs::remove_file(&marker);
        } else {
            let _ = fs::remove_dir_all(&modules);
        }
    }
}

/// Puts the retained kernels' files where they boot from, after a
/// transaction: a staged module tree moves back to
/// `/usr/lib/modules/<version>` (marked with [`RETAINED_MARKER`]), and an
/// image or initramfs an older Zoi kept in `/var/lib/zoi/kernels` moves to
/// `/boot/zoi-retained/<version>`, which the bootloader can read.
///
/// Returns the versions whose files moved.
///
/// # Errors
///
/// Returns an error if a tree cannot be moved.
pub fn settle_retained_kernels(root: &Path) -> Result<Vec<String>> {
    let mut settled = Vec::new();
    for retained in read_retention_index(root) {
        let version = &retained.version;
        let stage = retention_stage(root, version);
        let mut moved = false;

        let boot_dir = retained_boot_dir(root, version);
        for (old, new) in
            [("vmlinuz", "vmlinuz"), ("initramfs", "initramfs.img")]
        {
            let from = stage.join(old);
            let to = boot_dir.join(new);
            if from.is_file() && !to.exists() {
                fs::create_dir_all(&boot_dir).with_context(|| {
                    format!("Failed to create {}", boot_dir.display())
                })?;
                if fs::rename(&from, &to).is_err() {
                    fs::copy(&from, &to).with_context(|| {
                        format!("Failed to move {}", from.display())
                    })?;
                    let _ = fs::remove_file(&from);
                }
                moved = true;
            }
        }

        let staged = stage.join("modules");
        let modules = root.join(MODULES_DIR).join(version);
        // While the package still has its tree (before the upgrade, or a
        // version installed again) there is nothing to restore.
        if staged.is_dir() && find_kernel_image(root, version).is_none() {
            move_tree_into(&staged, &modules, NOT_RESTORED).with_context(
                || format!("Failed to restore {}", modules.display())
            )?;
            fs::write(
                modules.join(RETAINED_MARKER),
                "Restored by Zoi's kernel retention: a previous kernel kept \
                 bootable.\n"
            )
            .with_context(|| format!("Failed to mark {}", modules.display()))?;
            moved = true;
        }
        // Gone once nothing is left in it.
        let _ = fs::remove_dir(&stage);
        if moved {
            settled.push(version.clone());
        }
    }
    Ok(settled)
}

/// Drops a retained kernel, for when a user explicitly prunes kernels.
///
/// # Errors
///
/// Returns an error if the retained directory cannot be removed.
pub fn prune_retained_kernel(version: &str) -> Result<()> {
    let root = system_root();
    let mut index = read_retention_index(&root);

    let before = index.len();
    index.retain(|k| k.version != version);
    if index.len() == before {
        return Ok(());
    }

    remove_retained_files(&root, version);
    write_retention_index(&root, &index)?;

    // Take the menu entry with it, otherwise the bootloader keeps offering a
    // kernel whose files were just deleted.
    let boot = configured_boot(&root);
    if let Ok(bootloader) =
        crate::boot::detect_bootloader_in(&root, boot.bootloader.as_ref())
    {
        let _ = bootloader.remove_entry(version);
    }

    println!("Pruned retained kernel {version}");

    Ok(())
}

/// Drops retained kernels whose version is installed again.
///
/// Retention snapshots whatever is on disk at upgrade time. If a version later
/// comes back (a downgrade, or a kernel reinstalled without removal) its
/// retained copy is pure waste: an image plus initramfs plus module tree runs
/// to hundreds of megabytes, and the live install already provides the boot
/// entry.
///
/// Returns the versions whose retained copies were reclaimed.
///
/// # Errors
///
/// Returns an error if a redundant retained directory cannot be removed.
pub fn prune_redundant_retention(root: &Path) -> Result<Vec<String>> {
    let mut index = read_retention_index(root);
    if index.is_empty() {
        return Ok(Vec::new());
    }

    let live: BTreeSet<String> = discover_kernels(root)?
        .into_iter()
        .map(|k| k.version)
        .collect();

    // Collect the versions being dropped before mutating, so their directories
    // can be reclaimed afterwards.
    let reclaimed: Vec<String> = index
        .iter()
        .filter(|k| live.contains(&k.version))
        .map(|k| k.version.clone())
        .collect();

    if reclaimed.is_empty() {
        return Ok(Vec::new());
    }

    index.retain(|k| !live.contains(&k.version));

    for version in &reclaimed {
        remove_retained_files(root, version);
        println!(
            "{} Reclaimed redundant retained kernel {version}",
            "::".dimmed()
        );
    }

    write_retention_index(root, &index)?;

    Ok(reclaimed)
}

/// Every kernel that can be booted: installed ones plus retained ones.
///
/// The bootloader menu is built from this list, which is what produces a Fedora
/// style menu where several kernels are selectable after an update.
///
/// # Errors
///
/// Returns an error if the boot or retention directory cannot be read.
pub fn all_bootable_kernels(root: &Path) -> Result<Vec<KernelImage>> {
    let mut kernels = discover_kernels(root)?;

    for retained in read_retention_index(root) {
        let Some(image) = retained_as_kernel_image(root, &retained) else {
            continue;
        };

        // A retained kernel that has since been reinstalled is not a separate
        // entry; the live one already covers that version.
        if kernels.iter().any(|k| k.version == image.version) {
            continue;
        }

        kernels.push(image);
    }

    kernels.sort_by(|a, b| compare_kernel_versions(&a.version, &b.version));
    Ok(kernels)
}

/// Returns true when `binary` exists under `root` or on the host `PATH`.
pub(crate) fn has_binary(root: &Path, binary: &str) -> bool {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .any(|dir| {
            root.join(dir.trim_start_matches('/'))
                .join(binary)
                .is_file()
        })
        || which_on_path(binary)
}

/// Runs a command inside `root` when it is not the live `/`.
///
/// Running inside the target is what makes this correct for image builds:
/// `dracut` run against a target directory has to see the target's modules
/// and configuration, not the build host's. The command runs through
/// Bubblewrap, as package hooks do, so the `/dev`, `/proc` and `/sys` these
/// tools insist on opening are mounted in a private mount namespace and
/// vanish with it. Bind-mounting them on the host instead left `/proc`
/// mounted in the target whenever unmounting failed ("target is busy"), and
/// removing the target then reached into the host's own `/dev`.
pub(crate) fn run_in_root(root: &Path, cmd: &mut Command) -> Result<bool> {
    let is_live_root = root == Path::new("/");

    if is_live_root {
        let status = cmd.status().with_context(|| {
            format!("Failed to run {}", cmd.get_program().to_string_lossy())
        })?;
        return Ok(status.success());
    }

    let program = cmd.get_program().to_string_lossy().into_owned();
    let exe = program_in_root(root, &program);
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    // The command gets the target's standard `PATH`, not the host's: a host
    // such as NixOS has no `/usr/bin` in its `PATH`, and `depmod`,
    // `locale-gen` or `rm` would not be found. Variables set on `cmd` are
    // carried over.
    let mut env = std::collections::HashMap::new();
    env.insert(
        "PATH".to_string(),
        "/usr/local/sbin:/usr/local/bin:/usr/bin:/usr/sbin:/bin:/sbin"
            .to_string()
    );
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            env.insert(
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned()
            );
        }
    }

    let mut wrapped =
        zoi_sandbox::wrap_command_in_root(root, &exe, &args, &env, &[], false)?;
    let status = wrapped.status().with_context(|| {
        format!("Failed to run {program} in {}", root.display())
    })?;
    Ok(status.success())
}

/// The path inside `root` of `program`: itself when it is a path, otherwise
/// where the target's standard directories have it (`/usr/bin/depmod`), or
/// the bare name when it has none.
#[must_use]
pub fn program_in_root(root: &Path, program: &str) -> PathBuf {
    if program.contains('/') {
        return PathBuf::from(program);
    }
    [
        "usr/local/sbin",
        "usr/local/bin",
        "usr/bin",
        "usr/sbin",
        "bin",
        "sbin"
    ]
    .iter()
    .find(|dir| root.join(dir).join(program).is_file())
    .map_or_else(
        || PathBuf::from(program),
        |dir| Path::new("/").join(dir).join(program)
    )
}

/// What a post-transaction kernel sync did, for reporting.
#[derive(Debug, Default)]
pub struct SyncReport {
    /// Kernels whose initramfs was regenerated.
    pub initramfs_rebuilt: Vec<String>,
    /// Kernels whose module index was rebuilt.
    pub depmod_rebuilt: Vec<String>,
    /// Boot files signed for Secure Boot (paths inside the system).
    pub signed: Vec<String>,
    /// Kernels a bootloader entry was installed for.
    pub boot_entries: Vec<String>,
    /// Bootloader that received the entries, when one was found.
    pub bootloader: Option<String>,
    /// Failures that may leave a kernel unbootable: the module index, an
    /// initramfs or the boot entries could not be written. Commands fail
    /// with them.
    pub errors: Vec<String>,
    /// Problems worth surfacing that do not stop a kernel booting (no
    /// bootloader found, as in a container or chroot; old kernels not
    /// pruned).
    pub warnings: Vec<String>
}

impl SyncReport {
    /// Returns true when nothing needed doing.
    pub fn is_empty(&self) -> bool {
        self.initramfs_rebuilt.is_empty()
            && self.depmod_rebuilt.is_empty()
            && self.signed.is_empty()
            && self.boot_entries.is_empty()
    }

    /// Prints the report, one line per action taken.
    pub fn print(&self) {
        for version in &self.depmod_rebuilt {
            println!("{} Module index rebuilt for {version}", "::".blue());
        }
        for version in &self.initramfs_rebuilt {
            println!("{} Initramfs generated for {version}", "::".blue());
        }
        for file in &self.signed {
            println!("{} Signed {file} for Secure Boot", "::".blue());
        }
        for version in &self.boot_entries {
            println!("{} Boot entry installed for {version}", "::".blue());
        }
        for error in &self.errors {
            eprintln!("{} {error}", "Error:".red().bold());
        }
        for warning in &self.warnings {
            eprintln!("{} {warning}", "Warning:".yellow().bold());
        }
    }
}

/// Returns true when a transaction touched kernel or initramfs files.
///
/// This is the trigger for the whole kernel sync, and it is deliberately based
/// on the paths a transaction actually recorded rather than on "a package named
/// linux was installed". Path-based detection is what makes a kernel arriving
/// as a dependency, a renamed sub-package, or a bundled tarball all behave the
/// same way.
pub fn transaction_touched_kernel(modified_files: &[String]) -> bool {
    modified_files.iter().any(|file| {
        let normalized = file.replace("${usrroot}", "");
        normalized.contains("/boot/vmlinuz")
            || normalized.contains("/boot/bzImage")
            || normalized.contains("/boot/initramfs")
            || normalized.contains("/boot/initrd")
            || normalized.contains("/usr/lib/modules/")
    })
}

/// Returns true when a transaction touched what goes into an initramfs
/// besides the kernel: dracut and its configuration, firmware, the console
/// keymap and locale, and Plymouth's splash (its themes and the chosen
/// one). Each makes the kernel pipeline rebuild every initramfs, which is
/// the only place they are rebuilt (see `ZOI_KERNEL_PIPELINE` in
/// `zoi_hooks::global`).
pub fn transaction_touched_initramfs_inputs(modified_files: &[String]) -> bool {
    const INPUTS: &[&str] = &[
        "/usr/lib/dracut/",
        "/etc/dracut.conf",
        "/usr/lib/firmware/",
        "/etc/vconsole.conf",
        "/etc/locale.conf",
        "/usr/share/plymouth/themes/",
        "/usr/share/plymouth/plymouthd.defaults",
        "/etc/plymouth/plymouthd.conf"
    ];
    modified_files.iter().any(|file| {
        let normalized = file.replace("${usrroot}", "");
        INPUTS.iter().any(|input| normalized.contains(input))
    })
}

/// Runs the full kernel pipeline: depmod, initramfs, signing, bootloader entry.
///
/// Called after any transaction that touched kernel paths. Every step is
/// best-effort with respect to *fatality* but strict about correctness: a
/// failure is recorded in the report and the remaining steps still run, because
/// a system with a stale module index but a valid initramfs is far more
/// recoverable than one where an early failure skipped everything after it.
///
/// # Errors
///
/// Returns an error only when no step at all could be completed.
/// Individual step failures are recorded in the returned
/// [`SyncReport`], because a system with a stale module index but a valid
/// initramfs is far more recoverable than one where an early failure
/// skipped everything after it.
pub fn sync_after_transaction(modified_files: &[String]) -> Result<SyncReport> {
    let kernel = transaction_touched_kernel(modified_files)
        || transaction_touched_initramfs_inputs(modified_files);
    let binaries =
        crate::secure_boot::transaction_touched_boot_binaries(modified_files);
    if !kernel && !binaries {
        return Ok(SyncReport::default());
    }
    let root = system_root();
    // A live system starts from its medium: it has no initramfs or boot menu
    // to update, and modules added to it only have to be found.
    if root == Path::new("/")
        && std::fs::read_to_string("/proc/cmdline")
            .is_ok_and(|c| starts_live_system(&c))
    {
        let versions = installed_versions(&root)?;
        run_depmod(&root, &versions)?;
        return Ok(SyncReport {
            depmod_rebuilt: versions,
            ..SyncReport::default()
        });
    }
    let boot = configured_boot(&root);
    if kernel {
        return regenerate_all_in(&root, &boot);
    }
    // Only a boot binary changed (systemd-boot, fwupd's or Limine's), or
    // Limine's theme: it is written or signed again, the kernels are as they
    // were.
    let mut report = SyncReport::default();
    // A container has none, and nothing to write then.
    if let Ok(bootloader) =
        crate::boot::detect_bootloader_in(&root, boot.bootloader.as_ref())
    {
        if let Err(e) = bootloader.refresh() {
            report.errors.push(format!(
                "Failed to update the boot menu's configuration: {e:#}"
            ));
        }
        update_limine(&root, &boot, bootloader.name(), &mut report);
    }
    sign_boot_chain(&root, &boot, &mut report);
    Ok(report)
}

/// The boot settings of a system: its kernel command line, its
/// `bootloader({...})` and its `secure_boot({...})` blocks.
#[derive(Debug, Default, Clone)]
pub struct BootSettings {
    /// The kernel command line: `kernel_params` with the parameters of
    /// `security({...})` ([`crate::security::cmdline_for`]).
    pub cmdline: String,
    /// The `bootloader({...})` block, when the configuration has one.
    pub bootloader: Option<crate::config::BootloaderConfig>,
    /// The `secure_boot({...})` block, when the configuration has one.
    pub secure_boot: Option<crate::config::SecureBootConfig>
}

impl BootSettings {
    /// The boot settings `config` gives the system under `root`.
    #[must_use]
    pub fn for_config(
        root: &Path,
        config: &crate::config::SystemConfig
    ) -> Self {
        Self {
            cmdline: crate::security::cmdline_for(root, config),
            bootloader: config.bootloader.clone(),
            secure_boot: config.secure_boot.clone()
        }
    }
}

/// The boot settings of the system under `root`: those of the configuration
/// last applied to it (`zoi system apply`, a rollback, or
/// `zoi system distro build`), else those of its `/etc/zoi/system.lua`.
///
/// Read back rather than passed down from the caller, because the
/// transaction hooks fire from `zoi install` and `zoi update` where no
/// `system.lua` is in hand. A kernel installed by hand must still get the
/// parameters and bootloader the administrator configured.
#[must_use]
pub fn configured_boot(root: &Path) -> BootSettings {
    if let Some(config) = crate::apply::read_applied_state(root).config {
        return BootSettings::for_config(root, &config);
    }
    let path = root.join("etc/zoi/system.lua");
    let Ok(content) = fs::read_to_string(&path) else {
        return BootSettings::default();
    };

    match crate::config::load_system_lua(&path) {
        Ok(config) => BootSettings::for_config(root, &config),
        // `load_system_lua` re-reads the file; on a parse error fall back to a
        // regex-free scan so a partially broken config still yields params
        // rather than silently booting with none.
        Err(_) => BootSettings {
            cmdline: extract_kernel_params(&content).unwrap_or_default(),
            ..BootSettings::default()
        }
    }
}

/// Pulls `kernel_params` out of a `system()` block with a simple scan.
///
/// Only used as a fallback when the Lua parse failed, which means the config is
/// already broken; extracting what we can is better than nothing.
fn extract_kernel_params(content: &str) -> Option<String> {
    let idx = content.find("kernel_params")?;
    let rest = &content[idx + "kernel_params".len()..];
    let quote = rest.find(['"', '\''])?;
    // `find` returned this offset, so the byte is present; `find` also only
    // matches on character boundaries.
    let quote_char = *rest.as_bytes().get(quote)? as char;
    let tail = &rest[quote + 1..];
    let end = tail.find(quote_char)?;
    Some(tail[..end].to_string())
}

/// Whether the `bootloader({...})` block asks for unified kernel images.
fn bootloader_wants_uki(
    config: Option<&crate::config::BootloaderConfig>
) -> bool {
    config.is_some_and(|c| c.uki)
}

/// Runs the full kernel pipeline unconditionally: depmod, initramfs,
/// bootloader entries (or unified kernel images) and Secure Boot signing.
///
/// Unlike [`sync_after_transaction`] this does not inspect modified files. It
/// is the entry point for `zoi system apply` and `zoi system distro build`,
/// where the caller knows a kernel is being installed and a re-check would be
/// redundant.
///
/// # Errors
///
/// Returns an error only when no step at all could be completed.
/// Individual step failures are recorded in the returned
/// [`SyncReport`].
pub fn regenerate_all(boot: &BootSettings) -> Result<SyncReport> {
    regenerate_all_in(&system_root(), boot)
}

/// [`regenerate_all`] for the system under `root`. Everything happens
/// inside it: the tools run in it, and the boot entries go to its
/// bootloader (from `boot`, its settings), never the host's.
///
/// When the boot chain is signed for Secure Boot
/// ([`crate::secure_boot::Policy`]), systemd-boot and GRUB boot signed
/// unified kernel images only (whatever `uki` says), and the bootloader's
/// own files are signed; when Secure Boot requires it, every signing
/// failure is an error.
///
/// # Errors
///
/// Returns an error only when no step at all could be completed.
pub fn regenerate_all_in(
    root: &Path,
    boot: &BootSettings
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let root = root.to_path_buf();
    let bootloader_config = boot.bootloader.as_ref();
    let policy =
        crate::secure_boot::Policy::for_root(&root, boot.secure_boot.as_ref());
    let signing = match policy.signing_key() {
        Ok(key) => key.cloned(),
        Err(e) => {
            report.errors.push(format!("{e:#}"));
            None
        }
    };

    let versions = installed_versions(&root)?;
    if versions.is_empty() {
        return Ok(report);
    }

    // --- kernel images ---
    //
    // Kernels that ship their image in the module tree (Arch's layout) get
    // it copied into /boot here, where the bootloader entries point.
    if let Err(e) = install_kernel_images(&root, &versions) {
        report
            .errors
            .push(format!("Failed to copy a kernel image into /boot: {e:#}"));
    }

    // --- depmod ---
    if let Err(e) = run_depmod(&root, &versions) {
        report
            .errors
            .push(format!("Failed to rebuild the module index: {e}"));
    } else {
        // Reuses the existing allocation rather than allocating a second
        // identical vector.
        report.depmod_rebuilt.clone_from(&versions);
    }

    // --- initramfs, per version ---
    let mut booted: Vec<KernelImage> = Vec::new();

    for version in &versions {
        // A module tree with no kernel image cannot be booted, so it needs no
        // initramfs. Building one for it would waste minutes per transaction.
        let Some(kernel) = discover_kernels(&root)?
            .into_iter()
            .find(|k| &k.version == version)
        else {
            continue;
        };

        match generate_initramfs(&root, version) {
            Ok(Some(initrd)) => {
                report.initramfs_rebuilt.push(version.clone());
                // Re-read the kernel so the entry points at the initramfs that
                // was just generated rather than one found before it existed.
                booted.push(KernelImage {
                    initrd: Some(initrd),
                    ..kernel
                });
            }
            Ok(None) => report.errors.push(format!(
                "No initramfs could be generated or found for kernel {version}"
            )),
            Err(e) => report.errors.push(format!(
                "Failed to generate an initramfs for {version}: {e}"
            ))
        }
    }

    // --- bootloader ---
    //
    // The menu is built from *all* bootable kernels, not just the one that was
    // just installed. That is what produces a Fedora-style menu where the
    // previous kernels stay selectable, so a bad update is recoverable by
    // rebooting into the kernel you were already running.
    //
    // Redundant retention is reclaimed first: a version that is installed again
    // does not need its preserved copy, and keeping it would duplicate hundreds
    // of megabytes on disk for nothing.
    if let Err(e) = prune_redundant_retention(&root) {
        report
            .warnings
            .push(format!("Failed to prune redundant retained kernels: {e}"));
    }
    // The kernels the transaction replaced get their modules back where
    // they boot from.
    if let Err(e) = settle_retained_kernels(&root) {
        report
            .warnings
            .push(format!("Failed to restore retained kernels: {e:#}"));
    }

    let menu = all_bootable_kernels(&root)?;
    if !menu.is_empty() {
        match crate::boot::detect_bootloader_in(&root, bootloader_config) {
            Ok(bootloader) => {
                write_menu(
                    &root,
                    bootloader.as_ref(),
                    &menu,
                    boot,
                    signing.as_ref(),
                    policy.required,
                    &mut report
                );
                update_limine(&root, boot, bootloader.name(), &mut report);
            }
            Err(e) => report
                .warnings
                .push(format!("No bootloader available: {e}"))
        }
    }

    // --- Secure Boot ---
    if let Some(key) = &signing {
        sign_boot_chain_with(&root, boot, key, policy.required, &mut report);
    }

    // The boot setup is this Zoi's now: a later Zoi with a newer one
    // regenerates it once (see [`boot_setup_outdated`]).
    if report.errors.is_empty()
        && let Err(e) = record_boot_setup(&root)
    {
        report
            .warnings
            .push(format!("Failed to record the boot setup version: {e:#}"));
    }

    Ok(report)
}

/// The version of the boot setup [`regenerate_all_in`] writes: the
/// bootloader entries and their names (boot counting), GRUB's script and
/// boot state (`/etc/zoi/grub-boot-state`, `zoi-grub-boot-success.service`,
/// the `grubenv` variables), `loader.conf`. Raised whenever a Zoi release
/// changes any of them, so a machine updated to it gets them even when the
/// update does not touch a kernel.
///
/// 1: boot counting, GRUB's boot state and one-shot entry, menu ids.
/// 2: Limine's newest kernel first, its theme and hidden menu.
pub const BOOT_SETUP_VERSION: u32 = 2;

/// The file, relative to the system root, recording the
/// [`BOOT_SETUP_VERSION`] the boot files were last written with.
pub const BOOT_SETUP_STAMP: &str = "var/lib/zoi/boot-setup-version";

/// The [`BOOT_SETUP_VERSION`] the boot files of the system under `root`
/// were last written with; `0` when never recorded (written by a Zoi
/// before the stamp existed).
#[must_use]
pub fn recorded_boot_setup(root: &Path) -> u32 {
    fs::read_to_string(root.join(BOOT_SETUP_STAMP))
        .ok()
        .and_then(|content| content.trim().parse().ok())
        .unwrap_or(0)
}

/// Records that the boot files of the system under `root` are written with
/// this Zoi's [`BOOT_SETUP_VERSION`].
///
/// # Errors
///
/// Returns an error if the stamp cannot be written.
pub fn record_boot_setup(root: &Path) -> Result<()> {
    let path = root.join(BOOT_SETUP_STAMP);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create {}", parent.display())
        })?;
    }
    fs::write(&path, format!("{BOOT_SETUP_VERSION}\n"))
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Whether the system under `root` has kernels whose boot files were
/// written by an older boot setup than this Zoi's ([`BOOT_SETUP_VERSION`]):
/// the first run of a newer Zoi then regenerates them once, kernel update
/// or not ([`refresh_boot_setup`]).
#[must_use]
pub fn boot_setup_outdated(root: &Path) -> bool {
    recorded_boot_setup(root) < BOOT_SETUP_VERSION
        && discover_kernels(root).is_ok_and(|kernels| !kernels.is_empty())
}

/// Regenerates the boot files of the system under `root` with its
/// configured boot settings ([`configured_boot`]) when its boot setup is
/// outdated ([`boot_setup_outdated`]); `None` when it is current.
#[must_use]
pub fn refresh_boot_setup(root: &Path) -> Option<Result<SyncReport>> {
    if !boot_setup_outdated(root) {
        return None;
    }
    println!(
        "{} Updating the boot setup to this version of Zoi...",
        "::".bold().blue()
    );
    Some(regenerate_all_in(root, &configured_boot(root)))
}

/// Brings Limine's own files up to its package
/// ([`crate::limine::update_files`]), when `bootloader` is Limine.
fn update_limine(
    root: &Path,
    boot: &BootSettings,
    bootloader: &str,
    report: &mut SyncReport
) {
    if bootloader != "limine" {
        return;
    }
    let efi_dir = boot.bootloader.as_ref().and_then(|b| b.efi_dir.as_deref());
    let Some(limine) = crate::boot::Limine::detect_in(root, efi_dir) else {
        return;
    };
    let signed =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
            .signing_key()
            .is_ok_and(|key| key.is_some());
    let esp = crate::secure_boot::esp_dir(root, efi_dir);
    if let Err(e) = crate::limine::update_files(
        root,
        esp.as_deref(),
        limine.config_path(),
        signed
    ) {
        report
            .errors
            .push(format!("Failed to update Limine: {e:#}"));
    }
}

/// Writes the boot menu of `menu` (the bootable kernels) into
/// `bootloader`: a unified kernel image per kernel when the configuration
/// asks for them or when they are signed with `signing` for Secure Boot
/// (systemd-boot and GRUB), else an entry per kernel. Failures go into
/// `report` (as errors when `required`, Secure Boot needing the images).
fn write_menu(
    root: &Path,
    bootloader: &dyn crate::boot::BootloaderManager,
    menu: &[KernelImage],
    boot: &BootSettings,
    signing: Option<&crate::secure_boot::SigningKey>,
    required: bool,
    report: &mut SyncReport
) {
    let cmdline = boot.cmdline.as_str();
    report.bootloader = Some(bootloader.name().to_string());
    let configured = bootloader_wants_uki(boot.bootloader.as_ref());
    let loader = crate::secure_boot::Loader::from_name(bootloader.name());
    let secure = signing.is_some() && loader.boots_ukis();
    if secure && !configured {
        report.warnings.push(format!(
            "the boot chain is signed for Secure Boot, so {} boots signed \
             unified kernel images (entries with a separate kernel and \
             initramfs would boot unverified): set uki = true in \
             bootloader({{...}}) to say so",
            bootloader.name()
        ));
    }
    let wants_uki = configured || secure;
    let uki_dir = bootloader.uki_dir();
    if wants_uki && uki_dir.is_none() {
        report.warnings.push(format!(
            "uki = true needs systemd-boot or GRUB on UEFI; {} gets its usual \
             entries",
            bootloader.name()
        ));
    }
    let ukis = match uki_dir.as_deref().filter(|_| wants_uki) {
        Some(dir) => {
            match crate::uki::build_ukis(
                root,
                menu,
                cmdline,
                dir,
                signing,
                bootloader.boot_tries()
            ) {
                Ok(built) => Some(built),
                Err(e) => {
                    report.errors.push(if required {
                        format!(
                            "Failed to build the signed unified kernel images \
                             ({e:#}): under Secure Boot the kernels cannot \
                             boot without them"
                        )
                    } else {
                        format!(
                            "Failed to build the unified kernel images \
                             ({e:#}); writing boot entries instead"
                        )
                    });
                    None
                }
            }
        }
        None => None
    };
    // Only Zoi's images of kernels still there stay (none when they are
    // turned off).
    if let Some(dir) = &uki_dir
        && let Err(e) =
            crate::uki::prune_ukis(dir, ukis.as_deref().unwrap_or_default())
    {
        report
            .warnings
            .push(format!("Failed to remove old unified kernel images: {e}"));
    }
    if let Some(built) = ukis {
        // Each kernel is listed once: by its image.
        if let Err(e) = bootloader.install_uki_entries(&built) {
            report.errors.push(format!(
                "Failed to list the unified kernel images in the boot menu: \
                 {e:#}"
            ));
        }
        report.boot_entries = built;
    } else {
        let entries: Vec<crate::boot::BootEntry> = menu
            .iter()
            .filter_map(|k| {
                crate::boot::BootEntry::from_kernel(k, cmdline).ok()
            })
            .collect();

        match bootloader.install_entries(&entries) {
            Ok(installed) => report.boot_entries = installed,
            Err(e) => report
                .errors
                .push(format!("Failed to write boot entries: {e:#}"))
        }
    }
    // The snapshots' entries boot kernels by version: one that was just
    // removed takes its entries with it.
    if root == Path::new("/") {
        let runner = crate::snapshot::SystemRunner;
        if let Ok(snapshots) = crate::snapshot::SnapshotManager::detect(&runner)
            && let Err(e) = snapshots.sync_boot_entries()
        {
            report.warnings.push(format!(
                "Failed to write the snapshots' boot entries: {e}"
            ));
        }
    }
}

/// Signs the boot chain of the system under `root` (with `boot`, its
/// settings) when its Secure Boot policy says so: see
/// [`sign_boot_chain_with`].
fn sign_boot_chain(root: &Path, boot: &BootSettings, report: &mut SyncReport) {
    let policy =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref());
    match policy.signing_key() {
        Ok(Some(key)) => {
            let key = key.clone();
            sign_boot_chain_with(root, boot, &key, policy.required, report);
        }
        Ok(None) => {}
        Err(e) => report.errors.push(format!("{e:#}"))
    }
}

/// Signs the bootloader's files and fwupd's with `key`
/// ([`crate::secure_boot::signing_plan`]), enrolls and signs Limine's
/// configuration, and on the running system has `bootctl` install a newly
/// signed systemd-boot. Failures are errors when `required` (Secure Boot
/// enforced), warnings otherwise.
fn sign_boot_chain_with(
    root: &Path,
    boot: &BootSettings,
    key: &crate::secure_boot::SigningKey,
    required: bool,
    report: &mut SyncReport
) {
    use crate::secure_boot::{self, Loader};

    let mut problem = |message: String| {
        if required {
            report.errors.push(message);
        } else {
            report.warnings.push(message);
        }
    };
    let efi_dir = boot.bootloader.as_ref().and_then(|b| b.efi_dir.as_deref());
    let bootloader =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref()).ok();
    let loader = bootloader
        .as_ref()
        .map_or(Loader::Other, |b| Loader::from_name(b.name()));
    let esp = secure_boot::esp_dir(root, efi_dir);
    let plan = secure_boot::signing_plan(root, loader, esp.as_deref());
    let signed = secure_boot::sign_targets(root, key, &plan);
    for error in signed.errors {
        problem(format!("Secure Boot: {error}"));
    }
    let new_systemd_boot = signed
        .signed
        .iter()
        .any(|f| f.contains("systemd-boot") && f.ends_with(".efi.signed"));
    let mut files = signed.signed;
    if loader == Loader::Limine
        && let (Some(esp), Some(config)) = (
            esp.as_deref(),
            crate::boot::Limine::detect_in(root, efi_dir)
                .map(|l| l.config_path().to_path_buf())
        )
    {
        match secure_boot::enroll_limine(root, key, &config, esp) {
            Ok(enrolled) => files.extend(enrolled),
            Err(e) => problem(format!("Secure Boot: Limine: {e:#}"))
        }
    }
    report.signed.extend(files);
    if new_systemd_boot && root == Path::new("/") {
        // `bootctl update` installs the newer `.signed` binary; one already
        // current is left as it is.
        let installed = Command::new("bootctl")
            .args(["--graceful", "update"])
            .status()
            .is_ok_and(|s| s.success());
        if !installed {
            problem(
                "bootctl update could not install the signed systemd-boot"
                    .to_string()
            );
        }
    }
}

/// Signs the boot chain of the system under `root` again, for
/// `zoi system secure-boot sign`: the whole kernel pipeline runs (the
/// unified kernel images are rebuilt, and signed), then the bootloader's
/// files are signed.
///
/// # Errors
///
/// Returns an error when signing is required but there is no key, or no
/// step could be completed.
pub fn resign_all_in(root: &Path) -> Result<SyncReport> {
    let boot = configured_boot(root);
    let policy =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref());
    if policy.signing_key()?.is_none() {
        bail!(
            "nothing to sign with: no key in {} (create one with `sbctl \
             create-keys`), or secure_boot({{ enabled = false }}) in \
             system.lua",
            policy.source.label()
        );
    }
    regenerate_all_in(root, &boot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    /// Builds a fake root with a module tree and a matching kernel image.
    fn seeded_root(version: &str, image: &str) -> tempfile::TempDir {
        let root = temp_root();
        fs::create_dir_all(root.path().join(MODULES_DIR).join(version))
            .expect("create fixture directory");
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        fs::write(root.path().join(BOOT_DIR).join(image), "kernel")
            .expect("write fixture file");
        root
    }

    #[test]
    fn finds_kernels_named_after_their_package() {
        // Zoidberg's linux and dracut: /boot/vmlinuz-linux and
        // /boot/initramfs-linux.img, named by the module tree's pkgbase.
        let root = seeded_root("6.18.1-1", "vmlinuz-linux");
        let modules = root.path().join(MODULES_DIR).join("6.18.1-1");
        fs::write(modules.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(root.path().join("boot/initramfs-linux.img"), "initrd")
            .expect("initramfs");

        let kernels = discover_kernels(root.path()).expect("discover");
        let only = kernels.first().expect("the kernel is found");
        assert_eq!(only.version, "6.18.1-1");
        assert!(only.image.ends_with("boot/vmlinuz-linux"));
        assert!(
            only.initrd
                .as_ref()
                .is_some_and(|i| i.ends_with("boot/initramfs-linux.img"))
        );
    }

    #[test]
    fn an_older_boot_setup_is_regenerated_once() {
        // No kernel: nothing to set up (a container, a chroot).
        let empty = temp_root();
        assert!(!boot_setup_outdated(empty.path()));

        // Written by a Zoi before the stamp: outdated.
        let root = seeded_root("6.12.1", "vmlinuz-6.12.1");
        assert_eq!(recorded_boot_setup(root.path()), 0);
        assert!(boot_setup_outdated(root.path()));

        // An older stamp is outdated; the current one is not.
        let stamp = root.path().join(BOOT_SETUP_STAMP);
        fs::create_dir_all(stamp.parent().expect("parent")).expect("dir");
        fs::write(&stamp, format!("{}\n", BOOT_SETUP_VERSION - 1))
            .expect("stamp");
        assert!(boot_setup_outdated(root.path()));
        record_boot_setup(root.path()).expect("record");
        assert_eq!(recorded_boot_setup(root.path()), BOOT_SETUP_VERSION);
        assert!(!boot_setup_outdated(root.path()));
        assert!(refresh_boot_setup(root.path()).is_none());

        // A newer Zoi's stamp is left alone by an older one.
        fs::write(&stamp, format!("{}\n", BOOT_SETUP_VERSION + 1))
            .expect("stamp");
        assert!(!boot_setup_outdated(root.path()));
    }

    #[test]
    fn lists_installed_module_versions() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.11.1"))
            .expect("create fixture directory");
        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.10.0"))
            .expect("create fixture directory");

        let versions = installed_versions(root.path()).expect("versions");
        // Sorted, so the caller gets a deterministic ordering.
        assert_eq!(versions, vec!["6.10.0".to_string(), "6.11.1".to_string()]);
    }

    #[test]
    fn empty_root_has_no_versions() {
        let root = temp_root();
        assert_eq!(installed_versions(root.path()).expect("versions").len(), 0);
    }

    #[test]
    fn discovers_kernel_with_matching_image() {
        let root = seeded_root("6.11.1", "vmlinuz-6.11.1");
        let kernels = discover_kernels(root.path()).expect("kernels");

        assert_eq!(kernels.len(), 1);
        let only = kernels.first().expect("one kernel");
        assert_eq!(only.version, "6.11.1");
        assert!(only.image.ends_with("boot/vmlinuz-6.11.1"));
        assert!(only.initrd.is_none());
    }

    #[test]
    fn module_tree_without_image_is_not_a_bootable_kernel() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.11.1"))
            .expect("create fixture directory");

        assert_eq!(discover_kernels(root.path()).expect("kernels").len(), 0);
    }

    #[test]
    fn finds_initrd_matching_the_same_version_only() {
        let root = seeded_root("6.11.1", "vmlinuz-6.11.1");
        // An initramfs for a different kernel must not be borrowed.
        fs::write(root.path().join("boot/initramfs-6.10.0.img"), "old")
            .expect("write fixture file");

        assert!(find_initrd(root.path(), "6.11.1").is_none());

        fs::write(root.path().join("boot/initramfs-6.11.1.img"), "new")
            .expect("write fixture file");
        assert!(find_initrd(root.path(), "6.11.1").is_some());
    }

    #[test]
    fn shorter_initrd_name_wins_over_fallback_variant() {
        let root = seeded_root("6.11.1", "vmlinuz-6.11.1");
        fs::write(root.path().join("boot/initramfs-6.11.1-fallback.img"), "fb")
            .expect("write fixture file");
        fs::write(root.path().join("boot/initramfs-6.11.1.img"), "std")
            .expect("write fixture file");

        let found = find_initrd(root.path(), "6.11.1").expect("initrd");
        assert!(
            found.ends_with("initramfs-6.11.1.img"),
            "expected the standard image, got {}",
            found.display()
        );
    }

    #[test]
    fn kernels_are_discovered_in_version_order() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        for version in ["6.9.0", "6.10.0", "6.11.0"] {
            fs::create_dir_all(root.path().join(MODULES_DIR).join(version))
                .expect("create fixture directory");
            fs::write(
                root.path()
                    .join(BOOT_DIR)
                    .join(format!("vmlinuz-{version}")),
                "k"
            )
            .expect("write fixture file");
        }

        let kernels = discover_kernels(root.path()).expect("kernels");
        assert_eq!(kernels.len(), 3);

        // Sorted, so "the newest" is well defined rather than dependent on
        // directory iteration order.
        let latest = latest_kernel(root.path())
            .expect("latest")
            .expect("a kernel");
        assert_eq!(latest.version, "6.11.0");
    }

    #[test]
    fn module_tree_alone_does_not_appear_in_booted_kernels() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.11.0"))
            .expect("create fixture directory");
        // A headers-only or modules-only install has no image to boot.
        fs::write(root.path().join(BOOT_DIR).join("vmlinuz-6.10.0"), "k")
            .expect("write fixture file");

        let kernels = discover_kernels(root.path()).expect("kernels");
        assert_eq!(kernels.len(), 0, "kernels: {kernels:?}");
    }

    #[test]
    fn live_systems_are_told_by_their_command_line() {
        assert!(starts_live_system(
            "BOOT_IMAGE=/boot/vmlinuz root=live:CDLABEL=PARLEX quiet"
        ));
        assert!(starts_live_system("root=/dev/sr0 rd.live.image"));
        assert!(!starts_live_system("root=UUID=1 rd.live.check=0 rw"));
    }

    #[test]
    fn transaction_touching_modules_triggers_a_sync() {
        assert!(transaction_touched_kernel(&["${usrroot}/usr/lib/modules/\
                                              6.11.1/kernel/fs/x.ko"
            .to_string()]));
        assert!(transaction_touched_kernel(&["${usrroot}/boot/vmlinuz-6.\
                                              11.1"
            .to_string()]));
        assert!(transaction_touched_kernel(&["${usrroot}/boot/\
                                              initramfs-6.11.1.img"
            .to_string()]));
    }

    #[test]
    fn initramfs_inputs_trigger_a_rebuild() {
        for file in [
            "${usrroot}/usr/share/plymouth/themes/parlex/parlex.plymouth",
            "${usrroot}/usr/share/plymouth/plymouthd.defaults",
            "/etc/plymouth/plymouthd.conf",
            "${usrroot}/etc/dracut.conf.d/50-zoios-luks-unlock.conf",
            "${usrroot}/usr/lib/firmware/amdgpu/x.bin.zst",
            "/etc/vconsole.conf"
        ] {
            assert!(
                transaction_touched_initramfs_inputs(&[file.to_string()]),
                "{file}"
            );
        }
        assert!(!transaction_touched_initramfs_inputs(&["${usrroot}/usr/\
                                                         share/plymouth-extra/\
                                                         readme"
            .to_string()]));
    }

    #[test]
    fn transaction_touching_unrelated_paths_does_not_trigger() {
        assert!(!transaction_touched_kernel(&[
            "${usrroot}/usr/bin/firefox".to_string()
        ]));
        assert!(!transaction_touched_kernel(&[]));
    }

    #[test]
    fn sync_is_a_noop_for_unrelated_transactions() {
        let report =
            sync_after_transaction(&["${usrroot}/usr/bin/ls".to_string()])
                .expect("sync");
        assert!(report.is_empty(), "report: {report:?}");
    }

    #[test]
    fn version_comparison_is_numeric_not_lexicographic() {
        // The bug this guards: a plain string sort makes 6.9.0 look newer than
        // 6.11.0, which would boot the oldest kernel on the machine.
        assert_eq!(
            compare_kernel_versions("6.11.0", "6.9.0"),
            Ordering::Greater
        );
        assert_eq!(compare_kernel_versions("6.9.0", "6.11.0"), Ordering::Less);
        assert_eq!(
            compare_kernel_versions("6.10.1", "6.10.0"),
            Ordering::Greater
        );
    }

    #[test]
    fn version_comparison_handles_distro_suffixes() {
        // Arch-style and Fedora-style suffixes, plus a plain release.
        assert_eq!(
            compare_kernel_versions("6.11.4.arch2-1", "6.11.4.arch1-1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_kernel_versions("6.11.4-300.fc41", "6.11.4-200.fc41"),
            Ordering::Greater
        );
        assert_eq!(
            compare_kernel_versions("6.11.4", "6.11.4.arch1-1"),
            Ordering::Less,
            "a plain release precedes its distribution-patched rebuilds"
        );
    }

    #[test]
    fn version_comparison_treats_leading_zeros_as_equal() {
        assert_eq!(compare_kernel_versions("6.01.0", "6.1.0"), Ordering::Equal);
    }

    #[test]
    fn version_comparison_handles_different_length_versions() {
        assert_eq!(compare_kernel_versions("6.11", "6.11.1"), Ordering::Less);
        assert_eq!(compare_kernel_versions("6", "6.0"), Ordering::Less);
    }

    #[test]
    fn version_comparison_is_reflexive() {
        for v in ["6.11.4", "6.11.4.arch1-1", "0.0.0"] {
            assert_eq!(
                compare_kernel_versions(v, v),
                Ordering::Equal,
                "{v} must equal itself"
            );
        }
    }

    #[test]
    fn newest_kernel_is_chosen_by_version_not_by_directory_order() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        // Installed in an order where the lexicographically-last entry is the
        // oldest kernel.
        for version in ["6.11.0", "6.9.0", "6.10.0"] {
            fs::create_dir_all(root.path().join(MODULES_DIR).join(version))
                .expect("create fixture directory");
            fs::write(
                root.path()
                    .join(BOOT_DIR)
                    .join(format!("vmlinuz-{version}")),
                "k"
            )
            .expect("write fixture file");
        }

        let latest = latest_kernel(root.path())
            .expect("latest")
            .expect("a kernel");
        assert_eq!(latest.version, "6.11.0");
    }

    // --- retention ---

    /// Builds a root containing a fully installed kernel.
    fn root_with_kernel(version: &str) -> tempfile::TempDir {
        let root = temp_root();
        fs::create_dir_all(root.path().join(MODULES_DIR).join(version))
            .expect("create fixture directory");
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        fs::write(
            root.path()
                .join(BOOT_DIR)
                .join(format!("vmlinuz-{version}")),
            "kernel"
        )
        .expect("write fixture file");
        fs::write(
            root.path()
                .join(BOOT_DIR)
                .join(format!("initramfs-{version}.img")),
            "initrd"
        )
        .expect("write fixture file");
        fs::write(
            root.path()
                .join(MODULES_DIR)
                .join(version)
                .join("kernel.ko"),
            "module"
        )
        .expect("write fixture file");
        root
    }

    #[test]
    fn retention_copies_kernel_image_initramfs_and_modules() {
        let root = root_with_kernel("6.11.0");

        let retained =
            retain_current_kernels_in(root.path(), 3).expect("retain");
        assert_eq!(retained, vec!["6.11.0".to_string()]);

        let boot = root.path().join(RETAINED_BOOT_DIR).join("6.11.0");
        assert!(boot.join("vmlinuz").is_file(), "kernel image");
        assert!(boot.join("initramfs.img").is_file(), "initramfs");
        let stage = root.path().join(RETENTION_DIR).join("6.11.0");
        assert!(stage.join("modules/kernel.ko").is_file(), "module tree");
    }

    /// Simulates the upgrade from `old` to `new`: the old package's files
    /// go, the new kernel's arrive.
    fn upgrade(root: &Path, old: &str, new: &str) {
        fs::remove_dir_all(root.join(MODULES_DIR).join(old))
            .expect("remove the old module tree");
        fs::remove_file(root.join(BOOT_DIR).join(format!("vmlinuz-{old}")))
            .expect("remove the old image");
        fs::remove_file(
            root.join(BOOT_DIR).join(format!("initramfs-{old}.img"))
        )
        .expect("remove the old initramfs");
        fs::create_dir_all(root.join(MODULES_DIR).join(new))
            .expect("new module tree");
        fs::write(root.join(BOOT_DIR).join(format!("vmlinuz-{new}")), "k")
            .expect("new image");
        fs::write(
            root.join(BOOT_DIR).join(format!("initramfs-{new}.img")),
            "i"
        )
        .expect("new initramfs");
    }

    #[test]
    fn retained_modules_are_restored_where_the_kernel_loads_them() {
        let root = root_with_kernel("6.11.0");
        let tree = root.path().join(MODULES_DIR).join("6.11.0");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(tree.join("vmlinuz"), "kernel").expect("shipped image");
        fs::write(tree.join("modules.dep"), "dep").expect("index");
        // A module tree's `build` link points at sources rarely installed.
        #[cfg(unix)]
        std::os::unix::fs::symlink("/usr/src/missing", tree.join("build"))
            .expect("dangling link");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        upgrade(root.path(), "6.11.0", "6.12.0");

        let settled = settle_retained_kernels(root.path()).expect("settle");
        assert_eq!(settled, vec!["6.11.0".to_string()]);
        assert!(tree.join("kernel.ko").is_file(), "modules restored");
        assert!(tree.join("modules.dep").is_file(), "index restored");
        assert!(tree.join(RETAINED_MARKER).is_file(), "marked");
        #[cfg(unix)]
        assert!(tree.join("build").is_symlink(), "links stay links");
        // Not an installed package's tree: no pkgbase, no image.
        assert!(!tree.join("pkgbase").exists());
        assert!(!tree.join("vmlinuz").exists());
        assert!(!root.path().join(RETENTION_DIR).join("6.11.0").exists());
        // Settling again changes nothing.
        let again = settle_retained_kernels(root.path()).expect("again");
        assert_eq!(again, Vec::<String>::new());

        // The restored tree is not mistaken for an installed kernel, and
        // the retained one boots from /boot, with its modules in place.
        let live = discover_kernels(root.path()).expect("discover");
        assert_eq!(live.len(), 1, "{live:?}");
        let bootable = all_bootable_kernels(root.path()).expect("bootable");
        let old = bootable
            .iter()
            .find(|k| k.version == "6.11.0")
            .expect("the retained kernel");
        assert!(old.image.starts_with(root.path().join(RETAINED_BOOT_DIR)));
        assert!(
            old.initrd
                .as_ref()
                .is_some_and(|i| i.ends_with("6.11.0/initramfs.img"))
        );
        assert_eq!(old.modules.as_deref(), Some(tree.as_path()));
    }

    #[test]
    fn pruning_a_retained_kernel_removes_its_restored_tree() {
        let root = root_with_kernel("6.10.0");
        retain_current_kernels_in(root.path(), 2).expect("retain 6.10");
        upgrade(root.path(), "6.10.0", "6.11.0");
        settle_retained_kernels(root.path()).expect("settle");
        let tree = root.path().join(MODULES_DIR).join("6.10.0");
        assert!(tree.join(RETAINED_MARKER).is_file());

        // Another upgrade: with one fallback, 6.10 makes room for 6.11.
        retain_current_kernels_in(root.path(), 2).expect("retain 6.11");
        assert!(!tree.exists(), "the restored tree goes with it");
        assert!(
            !root.path().join(RETAINED_BOOT_DIR).join("6.10.0").exists(),
            "and its image"
        );
        // The installed kernel's own tree is never touched.
        assert!(root.path().join(MODULES_DIR).join("6.11.0").is_dir());
    }

    #[test]
    fn images_retained_by_an_older_zoi_move_to_boot() {
        let root = temp_root();
        let stage = root.path().join(RETENTION_DIR).join("6.9.0");
        fs::create_dir_all(&stage).expect("stage");
        fs::write(stage.join("vmlinuz"), "k").expect("image");
        fs::write(stage.join("initramfs"), "i").expect("initramfs");
        write_retention_index(
            root.path(),
            &[RetainedKernel {
                version: "6.9.0".to_string(),
                image: stage.join("vmlinuz"),
                initrd: Some(stage.join("initramfs")),
                modules: None,
                retained_at: 0
            }]
        )
        .expect("index");
        // Still bootable before it moves.
        let before = all_bootable_kernels(root.path()).expect("bootable");
        assert_eq!(before.len(), 1);

        settle_retained_kernels(root.path()).expect("settle");
        let boot = root.path().join(RETAINED_BOOT_DIR).join("6.9.0");
        assert!(boot.join("vmlinuz").is_file());
        assert!(boot.join("initramfs.img").is_file());
        let after = all_bootable_kernels(root.path()).expect("bootable");
        let only = after.first().expect("one kernel");
        assert!(only.image.starts_with(&boot), "{only:?}");
    }

    #[test]
    fn shipped_kernel_images_are_copied_into_boot() {
        let root = temp_root();
        let tree = root.path().join(MODULES_DIR).join("6.18.1-1");
        fs::create_dir_all(&tree).expect("tree");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(tree.join("vmlinuz"), "new kernel").expect("image");
        let versions = vec!["6.18.1-1".to_string()];
        install_kernel_images(root.path(), &versions).expect("install");
        let image = root.path().join("boot/vmlinuz-linux");
        assert_eq!(fs::read_to_string(&image).expect("copied"), "new kernel");
        // A tree retention restored is not installed again.
        fs::write(tree.join(RETAINED_MARKER), "").expect("marker");
        fs::write(tree.join("vmlinuz"), "old kernel").expect("old");
        install_kernel_images(root.path(), &versions).expect("skip");
        assert_eq!(fs::read_to_string(&image).expect("kept"), "new kernel");
    }

    #[test]
    fn retention_index_is_readable_after_a_restart() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");

        let listed = retained_kernels(root.path());
        assert_eq!(listed.len(), 1);
        let only = listed.first().expect("one retained kernel");
        assert_eq!(only.version, "6.11.0");
    }

    #[test]
    fn retention_is_idempotent() {
        let root = root_with_kernel("6.11.0");

        let first = retain_current_kernels_in(root.path(), 3).expect("first");
        let second = retain_current_kernels_in(root.path(), 3).expect("second");

        assert_eq!(first, vec!["6.11.0".to_string()]);
        assert!(second.is_empty(), "second run must retain nothing new");
        assert_eq!(retained_kernels(root.path()).len(), 1);
    }

    #[test]
    fn retention_of_zero_disables_itself() {
        let root = root_with_kernel("6.11.0");
        let retained =
            retain_current_kernels_in(root.path(), 0).expect("retain");
        assert_eq!(retained.len(), 0, "retained: {retained:?}");
        assert_eq!(retained_kernels(root.path()).len(), 0);
    }

    #[test]
    fn retention_keeps_only_the_configured_number_of_fallbacks() {
        let root = temp_root();
        fs::create_dir_all(root.path().join(BOOT_DIR))
            .expect("create fixture directory");
        for version in ["6.9.0", "6.10.0", "6.11.0", "6.12.0"] {
            fs::create_dir_all(root.path().join(MODULES_DIR).join(version))
                .expect("create fixture directory");
            fs::write(
                root.path()
                    .join(BOOT_DIR)
                    .join(format!("vmlinuz-{version}")),
                "k"
            )
            .expect("write fixture file");
        }

        // limit 3 means 2 fallbacks alongside the one currently installed.
        retain_current_kernels_in(root.path(), 3).expect("retain");

        let kept: Vec<String> = retained_kernels(root.path())
            .iter()
            .map(|k| k.version.clone())
            .collect();
        assert_eq!(kept, vec!["6.11.0".to_string(), "6.12.0".to_string()]);

        // The pruned kernel's files are gone too, not just its index entry.
        assert!(
            !root.path().join(RETENTION_DIR).join("6.9.0").exists(),
            "pruned kernel files must be reclaimed"
        );
    }

    #[test]
    fn redundant_retention_is_reclaimed() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        assert_eq!(retained_kernels(root.path()).len(), 1);

        // The retained kernel is still installed, so its preserved copy is
        // pure waste.
        let reclaimed = prune_redundant_retention(root.path()).expect("prune");
        assert_eq!(reclaimed, vec!["6.11.0".to_string()]);
        assert_eq!(retained_kernels(root.path()).len(), 0);
        assert!(!root.path().join(RETENTION_DIR).join("6.11.0").exists());
    }

    #[test]
    fn redundant_retention_prune_keeps_orphaned_kernels() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");

        // The upgrade completed: the old version's files are gone.
        fs::remove_dir_all(root.path().join(MODULES_DIR).join("6.11.0"))
            .expect("remove fixture directory");
        fs::remove_file(root.path().join(BOOT_DIR).join("vmlinuz-6.11.0"))
            .expect("remove fixture file");

        // Now nothing is installed, so nothing is redundant and the fallback
        // must survive.
        let reclaimed = prune_redundant_retention(root.path()).expect("prune");
        assert_eq!(reclaimed.len(), 0, "reclaimed: {reclaimed:?}");
        assert_eq!(retained_kernels(root.path()).len(), 1);
    }

    #[test]
    fn bootable_kernels_include_retained_ones() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");

        // Simulate an upgrade: the new kernel is installed and the old one's
        // package files are gone.
        fs::remove_dir_all(root.path().join(MODULES_DIR).join("6.11.0"))
            .expect("remove fixture directory");
        fs::remove_file(root.path().join(BOOT_DIR).join("vmlinuz-6.11.0"))
            .expect("remove fixture file");
        fs::remove_file(
            root.path().join(BOOT_DIR).join("initramfs-6.11.0.img")
        )
        .expect("remove fixture file");

        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.12.0"))
            .expect("create fixture directory");
        fs::write(root.path().join(BOOT_DIR).join("vmlinuz-6.12.0"), "k")
            .expect("write fixture file");

        let bootable = all_bootable_kernels(root.path()).expect("bootable");
        let versions: Vec<&str> =
            bootable.iter().map(|k| k.version.as_str()).collect();

        // The old kernel survives only because retention preserved it. This is
        // what makes a bad update recoverable.
        assert!(versions.contains(&"6.11.0"), "fallback lost: {versions:?}");
        assert!(
            versions.contains(&"6.12.0"),
            "new kernel missing: {versions:?}"
        );

        // Oldest first, so the menu reads chronologically.
        assert_eq!(versions, vec!["6.11.0", "6.12.0"]);
    }

    #[test]
    fn reinstalled_kernel_is_not_duplicated_in_the_menu() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");

        // Retention happened, then the same version was installed again.
        let bootable = all_bootable_kernels(root.path()).expect("bootable");
        assert_eq!(bootable.len(), 1);
        let only = bootable.first().expect("one bootable kernel");
        assert_eq!(only.version, "6.11.0");
        // The live entry must win, so it points at the real /boot path.
        assert!(only.image.to_string_lossy().contains("/boot/"));
    }

    #[test]
    fn corrupt_retention_index_is_treated_as_empty() {
        let root = root_with_kernel("6.11.0");
        fs::create_dir_all(root.path().join(RETENTION_DIR))
            .expect("create fixture directory");
        fs::write(
            root.path().join(RETENTION_DIR).join(RETENTION_INDEX),
            "{ not json"
        )
        .expect("write fixture file");

        // Must not panic, and must be recoverable by retaining again.
        assert_eq!(retained_kernels(root.path()).len(), 0);
        retain_current_kernels_in(root.path(), 3).expect("recover");
        assert_eq!(retained_kernels(root.path()).len(), 1);
    }
}
