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
use zoi_core::process::outlive_terminal;
use zoi_core::utils::{command_exists, is_executable_file};

use crate::account::RetainedKernel;
use crate::menu_check::Stops;

/// Directory, relative to the system root, where installed kernels land.
///
/// Arch and Fedora both use `/boot`, which is what a bootloader configured with
/// a sane default looks for.
const BOOT_DIR: &str = "boot";

/// Module tree location, relative to the system root.
pub(crate) const MODULES_DIR: &str = "usr/lib/modules";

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

/// Whether the running system is a live one: it starts from its medium, and
/// has no initramfs or boot menu of its own.
#[must_use]
pub fn runs_live_system() -> bool {
    fs::read_to_string("/proc/cmdline").is_ok_and(|c| starts_live_system(&c))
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

/// Whether kernel `version` is installed in the system under `root`, not only
/// kept from before an update. Its `/boot` can be a partition that is mounted
/// elsewhere (`root` is a snapshot): the module tree says so then.
pub(crate) fn is_installed(root: &Path, version: &str) -> bool {
    kernel_image_of(root, version).is_some()
        || (has_modules(root, version)
            && !is_restored_tree(&root.join(MODULES_DIR).join(version)))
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

/// Whether the file name `name` has `version` in it as a whole: not as the
/// start of a longer number (`6.1.1` in `vmlinuz-6.1.10`) or the end of one.
fn names_version(name: &str, version: &str) -> bool {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    !version.is_empty()
        && name.match_indices(version).any(|(at, found)| {
            let before = name.get(..at).and_then(|s| s.chars().next_back());
            let after =
                name.get(at + found.len()..).and_then(|s| s.chars().next());
            !digit(before) && !digit(after)
        })
}

/// Whether the module tree `modules` is one retention restored, not (again)
/// a kernel package's.
pub(crate) fn is_restored_tree(modules: &Path) -> bool {
    modules.join(RETAINED_MARKER).is_file()
        && NOT_RESTORED.iter().all(|file| !modules.join(file).exists())
}

/// Searches `/boot` for a kernel image matching `version`.
fn find_kernel_image(root: &Path, version: &str) -> Option<PathBuf> {
    let boot = root.join(BOOT_DIR);
    if !boot.is_dir() || is_restored_tree(&root.join(MODULES_DIR).join(version))
    {
        return None;
    }

    // A kernel named after its package (`vmlinuz-linux`). The name says
    // nothing about the version: until an update has put the new image
    // there, or when `/boot` belongs to another root than the module tree
    // (a restored snapshot), it is another kernel's.
    if let Some(pkgbase) = kernel_pkgbase(root, version) {
        let image = boot.join(format!("vmlinuz-{pkgbase}"));
        if image.is_file()
            && crate::snapshot::image_version(&image)
                .is_none_or(|found| found == version)
        {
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
                && names_version(name, version)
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
            names_version(name, version)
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
            if is_executable_file(
                &root.join(dir.trim_start_matches('/')).join(tool.binary())
            ) {
                return Some(tool);
            }
        }
    }

    // Nothing under the root. Fall back to the host PATH, which is the correct
    // answer when applying to the live system and the generator was installed
    // before this package was.
    candidates
        .into_iter()
        .find(|&tool| command_exists(tool.binary()))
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
    if !has_binary(root, "depmod") {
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

/// The ending of a file being written in `/boot`, renamed over the real one
/// once it is complete.
const PARTIAL_SUFFIX: &str = ".zoi-new";

/// Whether the files `a` and `b` have the same content.
pub(crate) fn same_content(a: &Path, b: &Path) -> bool {
    let size = |path: &Path| fs::metadata(path).map(|m| m.len()).ok();
    size(a).is_some()
        && size(a) == size(b)
        && matches!((fs::read(a), fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

/// Waits until the file `path` is on the disk, and fails if it is empty: a
/// boot file that lost its content is worse than none.
pub(crate) fn sync_file(path: &Path) -> Result<()> {
    // Windows only syncs files opened for writing.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(cfg!(not(unix)))
        .open(path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("Failed to write {}", path.display()))?;
    if file.metadata().is_ok_and(|m| m.len() == 0) {
        bail!("{} is empty", path.display());
    }
    Ok(())
}

/// Puts the finished file `partial` in the place of `target`: after a power
/// loss at any moment, `target` is the old file or the new one.
///
/// # Errors
///
/// Returns an error if it cannot be put in place; `target` is then as
/// before.
pub(crate) fn place_file(partial: &Path, target: &Path) -> Result<()> {
    sync_file(partial)?;
    fs::rename(partial, target)
        .with_context(|| format!("Failed to install {}", target.display()))?;
    zoi_core::atomic::sync_renamed(target);
    Ok(())
}

/// The image kernel `version`'s package ships in its module tree (Arch
/// Linux's layout), unless the tree is one retention restored.
fn shipped_image(root: &Path, version: &str) -> Option<PathBuf> {
    let modules = root.join(MODULES_DIR).join(version);
    let shipped = modules.join("vmlinuz");
    (shipped.is_file() && !modules.join(RETAINED_MARKER).exists())
        .then_some(shipped)
}

/// The image of the installed kernel `version`: the one its package ships, or
/// one in `/boot`. `None` for a module tree without a kernel, or one retention
/// restored.
pub(crate) fn kernel_image_of(root: &Path, version: &str) -> Option<PathBuf> {
    shipped_image(root, version).or_else(|| find_kernel_image(root, version))
}

/// Where the image shipped by kernel `version` goes: `/boot/vmlinuz-<name>`,
/// named after the package, else the version (a host path).
fn installed_image(root: &Path, version: &str) -> PathBuf {
    let name =
        kernel_pkgbase(root, version).unwrap_or_else(|| version.to_string());
    root.join(BOOT_DIR).join(format!("vmlinuz-{name}"))
}

/// Whether the image and initramfs in `/boot` are those of kernel
/// `version`, so its menu entry works as it is.
fn has_own_files(root: &Path, version: &str) -> bool {
    let Some(initrd) = find_initrd(root, version) else {
        return false;
    };
    match shipped_image(root, version) {
        // Both are put in place together, the image last.
        Some(shipped) => {
            same_content(&shipped, &installed_image(root, version))
        }
        None => {
            find_kernel_image(root, version).is_some()
                && initrd
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| names_version(name, version))
        }
    }
}

/// Where a kernel's initramfs comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InitramfsStep {
    /// The one in `/boot` is made from what there is now.
    Keep,
    /// This tool generates it, from inputs with this hash (`None` when they
    /// cannot all be told).
    Generate(InitramfsTool, Option<String>),
    /// There is no tool to generate it: a package ships it.
    Shipped
}

/// How kernel `version` gets its initramfs: it is only generated when
/// something it is made from has changed ([`crate::unchanged`]).
fn initramfs_step(root: &Path, version: &str) -> InitramfsStep {
    // A tree without a kernel gets none.
    if kernel_image_of(root, version).is_none() {
        return InitramfsStep::Shipped;
    }
    let Some(tool) = detect_initramfs_tool(root) else {
        return InitramfsStep::Shipped;
    };
    let inputs =
        crate::unchanged::initramfs_inputs(root, version, tool.binary());
    let initrd =
        root.join(initramfs_path(root, version).trim_start_matches('/'));
    if crate::unchanged::is_current(
        root,
        crate::unchanged::INITRAMFS,
        version,
        inputs.as_deref(),
        &initrd
    ) {
        InitramfsStep::Keep
    } else {
        InitramfsStep::Generate(tool, inputs)
    }
}

/// What [`update_kernel_files`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KernelFiles {
    /// Nothing: a module tree without an image is no kernel to boot.
    NoKernel,
    /// They were up to date.
    Kept,
    /// The initramfs, or both, were written.
    Written
}

/// Brings the files of kernel `version` in `/boot` up to date: the image its
/// package ships in its module tree is copied there, and its initramfs is
/// generated when `step` says so. Both are written beside the old ones, which
/// they replace once they are complete.
///
/// `snapshots` are the kernel versions btrfs snapshots boot with: the
/// initramfs they were taken with is kept for them.
///
/// # Errors
///
/// Returns an error if a file cannot be written or generated; those in
/// `/boot` are then as before.
fn update_kernel_files(
    root: &Path,
    version: &str,
    step: &InitramfsStep,
    snapshots: &BTreeSet<String>
) -> Result<KernelFiles> {
    let image = installed_image(root, version);
    let new_image = shipped_image(root, version)
        .filter(|shipped| !same_content(shipped, &image));
    if new_image.is_none() && find_kernel_image(root, version).is_none() {
        return Ok(KernelFiles::NoKernel);
    }
    let initrd =
        root.join(initramfs_path(root, version).trim_start_matches('/'));
    let partial = |target: &Path| {
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        target.with_file_name(format!(".{name}{PARTIAL_SUFFIX}"))
    };
    let (image_partial, initrd_partial) = (partial(&image), partial(&initrd));
    let updated = (|| -> Result<KernelFiles> {
        fs::create_dir_all(root.join(BOOT_DIR))
            .context("Failed to create /boot")?;
        if let Some(shipped) = &new_image {
            fs::copy(shipped, &image_partial).with_context(|| {
                format!("Failed to copy {}", shipped.display())
            })?;
            sync_file(&image_partial)?;
        }
        match step {
            InitramfsStep::Keep => println!(
                "{} The initramfs of {version} is up to date",
                "::".bold().blue()
            ),
            InitramfsStep::Generate(tool, inputs) => {
                generate_initramfs(root, version, *tool, &initrd_partial)?;
                sync_file(&initrd_partial)?;
                if new_image.is_none() && snapshots.contains(version) {
                    keep_snapshot_initramfs(root, version, &initrd);
                }
                place_file(&initrd_partial, &initrd)?;
                crate::unchanged::record(
                    root,
                    crate::unchanged::INITRAMFS,
                    version,
                    inputs.as_deref(),
                    &initrd
                );
            }
            InitramfsStep::Shipped => {
                println!(
                    "No initramfs generator found (looked for dracut, \
                     mkinitcpio, booster). Using the shipped initramfs if \
                     present."
                );
                if find_initrd(root, version).is_none() {
                    bail!("No initramfs could be generated or found");
                }
            }
        }
        // Last: an image in place says that its initramfs is, too.
        if new_image.is_some() {
            place_file(&image_partial, &image)?;
        }
        Ok(if new_image.is_none() && *step == InitramfsStep::Keep {
            KernelFiles::Kept
        } else {
            KernelFiles::Written
        })
    })();
    if updated.is_err() {
        let _ = fs::remove_file(&image_partial);
        let _ = fs::remove_file(&initrd_partial);
    }
    updated
}

/// The arguments with which `tool` writes the initramfs of kernel `version`
/// to `output` (a path inside the system): for this machine, or for any when
/// `generic`.
fn initramfs_args(
    tool: InitramfsTool,
    version: &str,
    output: &Path,
    generic: bool
) -> Vec<String> {
    let output = output.display().to_string();
    let mut args: Vec<&str> = match tool {
        // --force: an existing file is written again.
        InitramfsTool::Dracut => {
            vec!["--force", "--kver", version, output.as_str()]
        }
        InitramfsTool::Mkinitcpio => {
            vec!["-k", version, "-g", output.as_str()]
        }
        InitramfsTool::Booster => {
            vec!["build", "--force", "--kernel-version", version]
        }
    };
    match tool {
        InitramfsTool::Dracut if generic => args.push("--no-hostonly"),
        InitramfsTool::Booster => {
            if generic {
                args.push("--universal");
            }
            args.push(output.as_str());
        }
        _ => {}
    }
    args.into_iter().map(str::to_string).collect()
}

/// Generates the initramfs of kernel `version` with `tool` into `output` (a
/// host path under `root`).
///
/// # Errors
///
/// Returns an error if the generator cannot be started, exits non-zero, or
/// writes nothing.
fn generate_initramfs(
    root: &Path,
    version: &str,
    tool: InitramfsTool,
    output: &Path
) -> Result<()> {
    println!(
        "{} Generating initramfs for {version} with {}...",
        "::".bold().blue(),
        tool.binary()
    );
    let mut cmd = Command::new(tool.binary());
    // Building into another root (an image or an install target) must not
    // tailor the initramfs to the machine it is built on.
    cmd.args(initramfs_args(
        tool,
        version,
        &crate::uki::guest_path(root, output),
        root != Path::new("/")
    ));
    let status = run_in_root(root, &mut cmd).with_context(|| {
        format!("{} failed for kernel {version}", tool.binary())
    })?;
    if !status {
        bail!(
            "{} exited with a failure status for kernel {version}",
            tool.binary()
        );
    }
    if !output.is_file() {
        bail!("{} wrote no initramfs for {version}", tool.binary());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The initramfs of snapshots
// ---------------------------------------------------------------------------

/// Directory, relative to the system root, holding the initramfs images kept
/// for btrfs snapshots: `<version>.img`.
const SNAPSHOT_BOOT_DIR: &str = "boot/zoi-snapshots";

/// The initramfs kept for the snapshots booting kernel `version` (a host
/// path), when there is one: a later one, with another dracut or driver, may
/// be what a snapshot is started to recover from.
#[must_use]
pub fn snapshot_initramfs(root: &Path, version: &str) -> Option<PathBuf> {
    let kept = root.join(SNAPSHOT_BOOT_DIR).join(format!("{version}.img"));
    kept.is_file().then_some(kept)
}

/// Keeps `initrd`, about to be replaced, for the snapshots booting kernel
/// `version`, unless an older one is kept already or there is no room for
/// it. They then share the new one.
fn keep_snapshot_initramfs(root: &Path, version: &str, initrd: &Path) {
    let Ok(size) = fs::metadata(initrd).map(|m| m.len()) else {
        return;
    };
    if snapshot_initramfs(root, version).is_some() {
        return;
    }
    let dir = root.join(SNAPSHOT_BOOT_DIR);
    let kept = dir.join(format!("{version}.img"));
    let partial = dir.join(format!("{version}{PARTIAL_SUFFIX}"));
    let copied = fs::create_dir_all(&dir)
        .map_err(anyhow::Error::from)
        .and_then(|()| {
            let free = zoi_core::utils::available_space(&dir)?;
            if free < size.saturating_add(SPACE_MARGIN) {
                bail!("not enough space in /boot");
            }
            fs::copy(initrd, &partial)?;
            place_file(&partial, &kept)
        });
    if let Err(e) = copied {
        let _ = fs::remove_file(&partial);
        eprintln!(
            "{} the snapshots of kernel {version} will start with its new \
             initramfs, as the old one could not be kept: {e:#}",
            "Warning:".yellow().bold()
        );
    }
}

/// Deletes the initramfs images kept for kernel versions not in
/// `snapshots`.
fn prune_snapshot_initramfs(root: &Path, snapshots: &BTreeSet<String>) {
    let dir = root.join(SNAPSHOT_BOOT_DIR);
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_suffix(".img")
            .is_some_and(|version| snapshots.contains(version))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    // Gone once nothing is left in it.
    let _ = fs::remove_dir(&dir);
}

/// The kernel versions the snapshots of the running system boot with; `None`
/// when that cannot be told, or `root` is not the running system.
fn snapshot_kernel_versions(root: &Path) -> Option<BTreeSet<String>> {
    if root != Path::new("/") {
        return None;
    }
    let runner = crate::snapshot::SystemRunner;
    let snapshots = crate::snapshot::SnapshotManager::detect(&runner)
        .ok()?
        .list()
        .ok()?;
    Some(snapshots.into_iter().filter_map(|s| s.kernel).collect())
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
//   and Limine need; GRUB reads `/boot` wherever it is). These directories are
//   the list of retained kernels: a record elsewhere would not follow `/boot`
//   when a snapshot of `/` is restored;
// - its module tree is staged in `/var/lib/zoi/kernels/<version>/modules`
//   before the upgrade (hard links where possible, so it costs no space), and
//   moved back to `/usr/lib/modules/<version>` once the upgrade removed the
//   package's files, marked with [`RETAINED_MARKER`]. A real directory at the
//   place the kernel looks is the only form that works from the first moment of
//   every boot: the initramfs, udev's coldplug and `modprobe` all read
//   `/usr/lib/modules/$(uname -r)` before `/var` (often another subvolume or
//   partition) is mounted, and a btrfs snapshot of `/` then has the modules of
//   every kernel its menu offers.

/// Directory, relative to the system root, holding the module trees staged
/// before an upgrade.
///
/// Outside `/usr/lib/modules` on purpose: that is owned by kernel packages,
/// so anything staged inside it would be deleted by the very uninstall that
/// retention is meant to survive.
const RETENTION_DIR: &str = "var/lib/zoi/kernels";

/// Directory, relative to the system root, holding the retained kernels'
/// images and initramfs images, one directory per version.
pub const RETAINED_BOOT_DIR: &str = "boot/zoi-retained";

/// File marking a module tree in `/usr/lib/modules` as restored by
/// retention (owned by no package), so pruning knows it may delete it.
pub const RETAINED_MARKER: &str = ".zoi-retained";

/// Files of a module tree that are not restored: `pkgbase` and `vmlinuz`
/// identify the tree as an installed kernel package's (to `find_kernel_image`
/// and to the distribution's initramfs hooks), which a retained kernel is
/// not.
const NOT_RESTORED: &[&str] = &["pkgbase", "vmlinuz"];

/// The file beside a retained kernel's image with the `pkgbase` it had.
const RETAINED_PKGBASE: &str = "pkgbase";

/// What the package of kernel `version` calls itself (`linux-lts`), also when
/// the kernel is only kept from before an update.
pub(crate) fn pkgbase_of(root: &Path, version: &str) -> Option<String> {
    kernel_pkgbase(root, version).or_else(|| {
        let file = retained_boot_dir(root, version).join(RETAINED_PKGBASE);
        let pkgbase = fs::read_to_string(file).ok()?.trim().to_string();
        (!pkgbase.is_empty()).then_some(pkgbase)
    })
}

/// The modification time of `path`, in seconds since the Unix epoch.
fn modified_at(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// Lists retained kernels, oldest first.
pub fn retained_kernels(root: &Path) -> Vec<RetainedKernel> {
    let mut kernels = Vec::new();
    let dirs = fs::read_dir(root.join(RETAINED_BOOT_DIR));
    for entry in dirs.into_iter().flatten().flatten() {
        let dir = entry.path();
        let Ok(version) = entry.file_name().into_string() else {
            continue;
        };
        let image = dir.join("vmlinuz");
        // One without an image, or still being copied, is no kernel.
        if version.ends_with(PARTIAL_SUFFIX) || !image.is_file() {
            continue;
        }
        let guest = |path: &Path| crate::uki::guest_path(root, path);
        let initrd = dir.join("initramfs.img");
        let modules = root.join(MODULES_DIR).join(&version);
        kernels.push(RetainedKernel {
            image: guest(&image),
            initrd: initrd.is_file().then(|| guest(&initrd)),
            modules: modules.is_dir().then(|| guest(&modules)),
            retained_at: modified_at(&dir),
            version
        });
    }
    kernels.sort_by(|a, b| compare_kernel_versions(&a.version, &b.version));
    kernels
}

/// The directory (a host path) holding the image and initramfs of retained
/// kernel `version`.
fn retained_boot_dir(root: &Path, version: &str) -> PathBuf {
    root.join(RETAINED_BOOT_DIR).join(version)
}

/// The directory (a host path) of the module tree of retained kernel
/// `version` staged before an upgrade.
fn retention_stage(root: &Path, version: &str) -> PathBuf {
    root.join(RETENTION_DIR).join(version)
}

/// Builds a [`KernelImage`] describing a retained kernel (host paths).
fn retained_as_kernel_image(
    root: &Path,
    retained: &RetainedKernel
) -> KernelImage {
    let dir = retained_boot_dir(root, &retained.version);
    KernelImage {
        version: retained.version.clone(),
        image: dir.join("vmlinuz"),
        initrd: retained.initrd.is_some().then(|| dir.join("initramfs.img")),
        modules: retained
            .modules
            .is_some()
            .then(|| root.join(MODULES_DIR).join(&retained.version))
    }
}

/// Deletes the previous version of the fallback kernel once the kernel
/// `running` has started well, when it is the installed version of that or of
/// the normal kernel: until then, an update that breaks both would leave none
/// that is known to start. Returns what else is worth telling.
///
/// # Errors
///
/// Returns an error if the menu cannot be written: it is still kept then.
pub fn settle_fallback(root: &Path, running: &str) -> Result<Vec<String>> {
    let settings = crate::steps::settings(root);
    if settings.fallback.is_none() || !is_installed(root, running) {
        return Ok(Vec::new());
    }
    let kept = previous_initramfs(root).map(|kept| kept.version);
    let old: Vec<String> = retained_kernels(root)
        .into_iter()
        .map(|kernel| kernel.version)
        .filter(|version| {
            crate::steps::is_fallback(root, &settings, version)
                && Some(version) != kept.as_ref()
                && !is_installed(root, version)
        })
        .collect();
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let boot = menu_settings(root)?;
    drop_kernels(root, &boot, &old)?;
    Ok(copy_checked_esp(root, &boot))
}

/// Prepares an upgrade of the kernel, before any file is removed: checks
/// that `/boot` (and the EFI partition) has room for it, copies the installed
/// kernels to where the upgrade does not reach them, has the boot menu start
/// those copies, and only then drops the kernels over `limit`, never the
/// running one. Whatever happens to the upgrade, a power loss included, the
/// menu then starts a kernel whose files are complete.
///
/// `limit` is the number of kernels kept, the new one included; `0` keeps no
/// other.
///
/// Returns the kernels that were newly retained.
///
/// # Errors
///
/// Returns an error if there is no room, or a copy or the menu cannot be
/// written. The kernels and the menu are then as before, and the upgrade must
/// not go on.
pub fn retain_current_kernels(limit: u32) -> Result<Vec<String>> {
    let root = system_root();
    let root = root.as_path();
    refuse_in_snapshot(root)?;
    let boot = configured_boot(root);
    check_menu_can_be_written(root, &boot)?;
    let to_copy: Vec<KernelImage> = if limit == 0 {
        Vec::new()
    } else {
        kernels_to_copy(root)?
    };
    let fits = || {
        check_boot_space(root, &boot, &to_copy).context(
            "There is no room for an update of the kernel. Nothing was changed"
        )
    };
    if let Err(e) = fits() {
        // The kernels over the limit go anyway: now rather than later when
        // that makes the room.
        let victims = retention_victims(root, limit);
        if limit == 0 || victims.is_empty() {
            return Err(e);
        }
        drop_kernels(root, &boot, &victims)?;
        fits()?;
    }
    if limit == 0 {
        return Ok(Vec::new());
    }
    let retained = copy_current_kernels(root)?;
    let victims = retention_victims(root, limit);
    // Without a bootloader, that may not work, and there is no menu.
    if let Ok(settings) = menu_settings(root) {
        let menu = menu_of_copies(root, &victims)?;
        // A container has kernels to update but nothing that boots them.
        if menu.iter().any(|k| k.initrd.is_some())
            && let Ok(bootloader) = crate::boot::detect_bootloader_in(
                root,
                boot.bootloader.as_ref()
            )
        {
            forget_previous(root, &victims);
            list_kernels(root, bootloader.as_ref(), &settings, &menu)
                .context("Failed to add the kept kernels to the boot menu")?;
        }
        for version in &victims {
            remove_retained_files(root, version);
            println!("{} Pruned retained kernel {version}", "::".dimmed());
        }
    }
    Ok(retained)
}

/// Checks that the boot menu can be written with the settings `boot` of the
/// system, if it has a bootloader and a kernel: after an update of the kernel,
/// a menu left as it is names files that were replaced or deleted.
///
/// # Errors
///
/// Returns an error if [`menu_settings`] does.
fn check_menu_can_be_written(root: &Path, boot: &BootSettings) -> Result<()> {
    if discover_kernels(root)?.is_empty()
        || crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
            .is_err()
    {
        return Ok(());
    }
    menu_settings(root).map(|_| ()).context(
        "The boot menu could not be written after an update of the kernel. \
         Nothing was changed"
    )
}

/// Copies the installed kernels of `root` to where an upgrade does not reach
/// them, and deletes the retained kernels over `limit`: those of
/// [`retain_current_kernels`]'s steps that do not involve a bootloader.
///
/// # Errors
///
/// Returns an error if a kernel cannot be copied.
pub fn retain_current_kernels_in(
    root: &Path,
    limit: u32
) -> Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let retained = copy_current_kernels(root)?;
    for version in retention_victims(root, limit) {
        remove_retained_files(root, &version);
        println!("{} Pruned retained kernel {version}", "::".dimmed());
    }
    Ok(retained)
}

/// The version of the kernel that runs, when `root` is the running system.
fn running_kernel_of(root: &Path) -> Option<String> {
    (root == Path::new("/"))
        .then(crate::limine::running_kernel)
        .flatten()
}

/// The retained kernels of the system under `root` to drop during an update,
/// so `limit` kernels stay, the one about to be installed included: the
/// oldest, but never the running one, which is known to boot this machine.
///
/// The fallback kernel does not take their place. Of its earlier versions the
/// oldest stays, the one installed when the system last started well: whatever
/// was installed since has not proved itself ([`settle_fallback`]).
fn retention_victims(root: &Path, limit: u32) -> Vec<String> {
    let settings = crate::steps::settings(root);
    let running = running_kernel_of(root);
    let (fallbacks, others): (Vec<_>, Vec<_>) = retained_kernels(root)
        .into_iter()
        .partition(|k| crate::steps::is_fallback(root, &settings, &k.version));
    let mut victims = victims_over(&others, limit, &running);
    victims.extend(
        fallbacks
            .into_iter()
            .map(|kernel| kernel.version)
            .skip(1)
            .filter(|version| Some(version) != running.as_ref())
    );
    victims
}

/// The versions of `retained` (oldest first) over `limit`, without `running`:
/// see [`retention_victims`].
fn victims_over(
    retained: &[RetainedKernel],
    limit: u32,
    running: &Option<String>
) -> Vec<String> {
    let capacity = limit.saturating_sub(1) as usize;
    retained
        .iter()
        .map(|kernel| &kernel.version)
        .filter(|version| Some(*version) != running.as_ref())
        .take(retained.len().saturating_sub(capacity))
        .cloned()
        .collect()
}

/// The installed kernels without a copy in `/boot/zoi-retained`.
fn kernels_to_copy(root: &Path) -> Result<Vec<KernelImage>> {
    let retained = retained_kernels(root);
    let mut kernels = discover_kernels(root)?;
    kernels.retain(|k| !retained.iter().any(|r| r.version == k.version));
    Ok(kernels)
}

/// Copies the installed kernels to the retention area: images and initramfs
/// into `/boot/zoi-retained`, module trees into the stage. What is there
/// already is left alone. Returns the versions copied into `/boot`.
fn copy_current_kernels(root: &Path) -> Result<Vec<String>> {
    // What an interrupted copy left.
    let dirs = fs::read_dir(root.join(RETAINED_BOOT_DIR));
    for entry in dirs.into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(PARTIAL_SUFFIX)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    for kernel in discover_kernels(root)? {
        stage_modules(root, &kernel)?;
    }
    let mut copied = Vec::new();
    for kernel in kernels_to_copy(root)? {
        let dir = retained_boot_dir(root, &kernel.version);
        let partial = root
            .join(RETAINED_BOOT_DIR)
            .join(format!("{}{PARTIAL_SUFFIX}", kernel.version));
        if let Err(e) = copy_boot_files(&kernel, &partial, &dir) {
            let _ = fs::remove_dir_all(&partial);
            let _ = fs::remove_dir_all(retention_stage(root, &kernel.version));
            return Err(e.context(format!(
                "Failed to keep kernel {} bootable",
                kernel.version
            )));
        }
        copied.push(kernel.version);
    }
    Ok(copied)
}

/// Copies the image and initramfs of `kernel` into the directory `partial`,
/// and gives it the name `dir` once both are on the disk.
fn copy_boot_files(
    kernel: &KernelImage,
    partial: &Path,
    dir: &Path
) -> Result<()> {
    // Without its image (it would be listed), whatever is there is useless.
    if dir.exists() {
        fs::remove_dir_all(dir)
            .with_context(|| format!("Failed to remove {}", dir.display()))?;
    }
    fs::create_dir_all(partial)
        .with_context(|| format!("Failed to create {}", partial.display()))?;
    // The initramfs is copied too, and it is large. Retaining it is still
    // the right trade: a fallback kernel without its initramfs cannot mount
    // a root filesystem, so it would be useless precisely when needed.
    let pkgbase = kernel.modules.as_ref().map(|tree| tree.join("pkgbase"));
    let files = [
        (Some(&kernel.image), "vmlinuz"),
        (kernel.initrd.as_ref(), "initramfs.img"),
        (pkgbase.as_ref().filter(|p| p.is_file()), RETAINED_PKGBASE)
    ];
    for (from, name) in files {
        let Some(from) = from else { continue };
        let to = partial.join(name);
        fs::copy(from, &to)
            .with_context(|| format!("Failed to copy {}", from.display()))?;
        sync_file(&to)?;
    }
    fs::rename(partial, dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    zoi_core::atomic::sync_renamed(dir);
    Ok(())
}

/// Stages the module tree of `kernel` for [`settle_retained_kernels`],
/// unless it is staged already.
fn stage_modules(root: &Path, kernel: &KernelImage) -> Result<()> {
    let Some(modules) = kernel.modules.as_ref().filter(|m| m.is_dir()) else {
        return Ok(());
    };
    let stage = retention_stage(root, &kernel.version);
    let (staged, partial) =
        (stage.join("modules"), stage.join("modules.zoi-new"));
    if staged.is_dir() {
        return Ok(());
    }
    let _ = fs::remove_dir_all(&partial);
    // Still in use until the upgrade removes it: linked, or copied.
    // On the disk before the upgrade removes the package's.
    let linked = link_tree(modules, &partial).and_then(|()| {
        zoi_core::atomic::sync_filesystems(std::slice::from_ref(&partial));
        fs::rename(&partial, &staged)
    });
    if let Err(e) = linked {
        let _ = fs::remove_dir_all(&stage);
        return Err(anyhow::Error::from(e).context(format!(
            "Failed to retain the module tree {}",
            modules.display()
        )));
    }
    zoi_core::atomic::sync_renamed(&staged);
    Ok(())
}

/// The record, relative to the system root, of the kernel whose previous
/// initramfs is kept: its version, `boot <id>` of the boot in which an
/// initramfs was last replaced, and `new <version>` of each kernel that got a
/// new one since.
pub(crate) const PREVIOUS_FILE: &str = "var/lib/zoi/previous-initramfs";

/// The kernel parameter by which a start with the previous initramfs is
/// known: the kernel is the same.
pub(crate) const PREVIOUS_OPTION: &str = "zoi.initramfs=previous";

/// A kernel in `/boot/zoi-retained` with the initramfs it had before that was
/// generated again (host paths).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviousInitramfs {
    /// The version of the kernel, which is still installed.
    pub(crate) version: String,
    /// The copy of its image.
    pub(crate) image: PathBuf,
    /// Its previous initramfs.
    pub(crate) initrd: PathBuf
}

/// The kernel whose previous initramfs is kept until a new one has started
/// ([`confirm_new_initramfs`]), if its files are there.
pub(crate) fn previous_initramfs(root: &Path) -> Option<PreviousInitramfs> {
    let text = fs::read_to_string(root.join(PREVIOUS_FILE)).ok()?;
    let version = text.lines().next()?.to_string();
    let dir = retained_boot_dir(root, &version);
    let (image, initrd) = (dir.join("vmlinuz"), dir.join("initramfs.img"));
    (!version.is_empty() && image.is_file() && initrd.is_file()).then_some(
        PreviousInitramfs {
            version,
            image,
            initrd
        }
    )
}

/// Records that the copy of kernel `version` has the initramfs from before
/// those of the kernels `replaced` are generated again.
fn record_previous(
    root: &Path,
    version: &str,
    replaced: &[&str]
) -> Result<()> {
    let record = root.join(PREVIOUS_FILE);
    // Several times before the next start: any of them may be the one that
    // starts then.
    let mut new: BTreeSet<String> = fs::read_to_string(&record)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("new "))
        .map(str::to_string)
        .collect();
    new.extend(replaced.iter().map(|version| (*version).to_string()));
    let mut lines = vec![
        version.to_string(),
        format!("boot {}", crate::limine::boot_id()),
    ];
    lines.extend(new.iter().map(|version| format!("new {version}")));
    zoi_core::atomic::write(&record, lines.join("\n") + "\n", 0o644)
}

/// Forgets the previous initramfs when it is of one of the kernels
/// `versions`: the menu no longer lists it. Its files are for the caller to
/// delete.
fn forget_previous(root: &Path, versions: &[String]) {
    let record = root.join(PREVIOUS_FILE);
    if fs::read_to_string(&record).is_ok_and(|text| {
        text.lines()
            .next()
            .is_some_and(|kept| versions.iter().any(|v| v == kept))
    }) {
        let _ = fs::remove_file(&record);
    }
}

/// Which of the kernels `replaced`, about to get a new initramfs, keeps its
/// previous one: the kernel it is kept of already, as that one started this
/// machine, else the running one, else the newest.
fn previous_to_keep(root: &Path, replaced: &[&str]) -> Option<String> {
    let newest = replaced
        .iter()
        .max_by(|a, b| compare_kernel_versions(a, b))?
        .to_string();
    Some(previous_initramfs(root).map_or_else(
        || {
            running_kernel_of(root)
                .filter(|running| replaced.contains(&running.as_str()))
                .unwrap_or(newest)
        },
        |kept| kept.version
    ))
}

/// What this start says about the new initramfs ([`confirm_new_initramfs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewInitramfs {
    /// None was generated since the last one that started.
    None,
    /// Nothing yet: the system has not started with one.
    Waiting,
    /// The system started with the previous one of this kernel.
    PreviousStarted(String),
    /// It started, and the previous one of this kernel is deleted.
    Works(String)
}

/// Deletes the previous initramfs once `running` has started with a new one,
/// going by `cmdline`, the kernel's command line, and `boot`, this start's id:
/// first its menu entry, then its files. Returns also what else is worth
/// telling.
///
/// # Errors
///
/// Returns an error if the menu cannot be written: it is still kept then, and
/// the next start tries again.
pub fn confirm_new_initramfs(
    root: &Path,
    running: &str,
    cmdline: &str,
    boot: &str
) -> Result<(NewInitramfs, Vec<String>)> {
    let Some(kept) = previous_initramfs(root) else {
        // Its files are gone: nothing is left to wait for.
        let _ = fs::remove_file(root.join(PREVIOUS_FILE));
        return Ok((NewInitramfs::None, Vec::new()));
    };
    let version = kept.version;
    if cmdline.split_whitespace().any(|o| o == PREVIOUS_OPTION) {
        return Ok((NewInitramfs::PreviousStarted(version), Vec::new()));
    }
    let record = root.join(PREVIOUS_FILE);
    let text = fs::read_to_string(&record)
        .with_context(|| format!("reading {}", record.display()))?;
    let has = |wanted: String| text.lines().any(|line| line == wanted);
    if has(format!("boot {boot}")) || !has(format!("new {running}")) {
        return Ok((NewInitramfs::Waiting, Vec::new()));
    }
    let settings = menu_settings(root)?;
    let versions = [version.clone()];
    if let Err(e) = unlist_kernels(root, &settings, &versions) {
        zoi_core::atomic::write(&record, text, 0o644)?;
        return Err(e);
    }
    remove_retained_files(root, &version);
    let notes = copy_checked_esp(root, &settings);
    Ok((NewInitramfs::Works(version), notes))
}

/// Space left free on `/boot` and the EFI partition: for the menu's own
/// files, and because sizes are rounded up to the filesystem's blocks.
const SPACE_MARGIN: u64 = 8 * 1024 * 1024;

/// The size of `kernel`'s image and initramfs.
fn boot_size(kernel: &KernelImage) -> u64 {
    let size =
        |path: &Path| fs::metadata(path).map_or(0, |metadata| metadata.len());
    size(&kernel.image) + kernel.initrd.as_deref().map_or(0, size)
}

/// Whether `a` and `b` are on the same filesystem, as far as can be told.
fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let device = |path: &Path| fs::metadata(path).map(|m| m.dev()).ok();
        device(a) == device(b)
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Checks that an upgrade of the kernel fits on `/boot`: the copies of
/// `to_copy`, and a new image and initramfs beside the old ones (as large as
/// the largest there is). With unified kernel images, their partition needs
/// room for a new one.
fn check_boot_space(
    root: &Path,
    boot: &BootSettings,
    to_copy: &[KernelImage]
) -> Result<()> {
    let newest = discover_kernels(root)?
        .iter()
        .map(boot_size)
        .max()
        .unwrap_or(0);
    if newest == 0 {
        return Ok(());
    }
    let boot_dir = root.join(BOOT_DIR);
    let mut needed = newest + to_copy.iter().map(boot_size).sum::<u64>();
    // Its directory may not be there yet, but its partition is.
    let images = uki_bootloader(root, boot)
        .and_then(|bootloader| bootloader.uki_dir())
        .and_then(|dir| {
            dir.ancestors()
                .find(|dir| dir.is_dir())
                .map(Path::to_path_buf)
        });
    if let Some(dir) = images {
        if same_filesystem(&dir, &boot_dir) {
            needed += newest;
        } else {
            has_space(root, &dir, newest)?;
        }
    }
    has_space(root, &boot_dir, needed)
}

/// Checks that `needed` bytes are free in `dir`; passes when the system
/// cannot tell.
fn has_space(root: &Path, dir: &Path, needed: u64) -> Result<()> {
    zoi_core::utils::available_space(dir).map_or(Ok(()), |free| {
        fits(&crate::uki::guest_path(root, dir), needed, free)
    })
}

/// Checks that `needed` bytes and [`SPACE_MARGIN`] fit in the `free` ones of
/// `dir`.
fn fits(dir: &Path, needed: u64, free: u64) -> Result<()> {
    let needed = needed.saturating_add(SPACE_MARGIN);
    if free >= needed {
        return Ok(());
    }
    let shown = zoi_core::utils::format_bytes;
    bail!(
        "{} has {} free, and about {} are needed. 'zoi system kernel list' \
         shows the kernels there, and 'sudo zoi system kernel prune \
         <version>' removes one.",
        dir.display(),
        shown(free),
        shown(needed)
    )
}

/// Recreates the tree `src` at `dst`: directories are created, symbolic
/// links copied as links (a module tree's `build` link usually points at
/// sources that are not installed), and files hard-linked, or copied when
/// `dst` is on another filesystem.
pub(crate) fn link_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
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
/// (its files are replaced). `src` is left, with what was copied, for the
/// caller to delete once `dst` is on the disk. Entries named in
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
        if let Ok(there) = to.symlink_metadata() {
            if kind.is_dir() && there.is_dir() {
                move_tree_into(&from, &to, &[])?;
                continue;
            }
            if kind.is_dir() || there.is_dir() {
                continue;
            }
        }
        // Replaces what an upgrade left in the old tree: its modules, which
        // are there at every moment, and `depmod`'s files, which may have
        // been made again without them.
        if fs::rename(&from, &to).is_ok() {
            continue;
        }
        if kind.is_dir() {
            move_tree_into(&from, &to, &[])?;
            continue;
        }
        // Not ending in `.ko*`, which `depmod` would take for a module.
        let mut partial = name;
        partial.push(PARTIAL_SUFFIX);
        let partial = dst.join(partial);
        let _ = fs::remove_file(&partial);
        if kind.is_symlink() {
            copy_symlink(&from, &partial)?;
        } else {
            fs::copy(&from, &partial)?;
        }
        fs::rename(&partial, &to)?;
    }
    Ok(())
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

/// Puts the retained kernels' module trees where they are loaded from, after
/// a transaction: a staged one moves back to `/usr/lib/modules/<version>`,
/// marked with [`RETAINED_MARKER`].
///
/// Returns the versions whose trees moved.
///
/// # Errors
///
/// Returns an error if a tree cannot be moved.
pub fn settle_retained_kernels(root: &Path) -> Result<Vec<String>> {
    let mut settled = Vec::new();
    for retained in retained_kernels(root) {
        let version = &retained.version;
        let stage = retention_stage(root, version);
        let staged = stage.join("modules");
        let modules = root.join(MODULES_DIR).join(version);
        let packaged =
            NOT_RESTORED.iter().any(|file| modules.join(file).exists());
        // While the package still has its tree (before the upgrade, or a
        // version installed again) there is nothing to restore.
        if staged.is_dir()
            && !packaged
            && find_kernel_image(root, version).is_none()
        {
            // Marked first: interrupted later, it is known what it is.
            fs::create_dir_all(&modules)
                .and_then(|()| {
                    fs::write(
                        modules.join(RETAINED_MARKER),
                        "Restored by Zoi's kernel retention: a previous \
                         kernel kept bootable.\n"
                    )
                })
                .with_context(|| {
                    format!("Failed to mark {}", modules.display())
                })?;
            move_tree_into(&staged, &modules, NOT_RESTORED).with_context(
                || format!("Failed to restore {}", modules.display())
            )?;
            // Copied, when /var is another filesystem or subvolume.
            zoi_core::atomic::sync_filesystems(&[modules]);
            fs::remove_dir_all(&staged).with_context(|| {
                format!("Failed to remove {}", staged.display())
            })?;
            settled.push(version.clone());
        }
        // Gone once nothing is left in it.
        let _ = fs::remove_dir(&stage);
    }
    Ok(settled)
}

/// Deletes the retained kernels `versions`, after taking them out of the
/// boot menu ([`unlist_kernels`]).
fn drop_kernels(
    root: &Path,
    boot: &BootSettings,
    versions: &[String]
) -> Result<()> {
    unlist_kernels(root, boot, versions)?;
    for version in versions {
        remove_retained_files(root, version);
        println!("{} Pruned retained kernel {version}", "::".dimmed());
    }
    Ok(())
}

/// Takes the retained kernels `versions` out of the boot menu: one that lists
/// a kernel without files does not start it.
fn unlist_kernels(
    root: &Path,
    boot: &BootSettings,
    versions: &[String]
) -> Result<()> {
    forget_previous(root, versions);
    if let Ok(bootloader) =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
    {
        let settings = menu_settings(root)?;
        let live: Vec<String> = discover_kernels(root)?
            .into_iter()
            .map(|k| k.version)
            .collect();
        let mut menu = all_bootable_kernels(root)?;
        menu.retain(|k| {
            live.contains(&k.version) || !versions.contains(&k.version)
        });
        let menu = those_with_modules(root, menu);
        list_kernels(root, bootloader.as_ref(), &settings, &menu)
            .context("Failed to rewrite the boot menu")?;
    }
    Ok(())
}

/// Whether retained kernel `version` may be pruned from the `bootable`
/// kernels, with `running` the kernel the system runs (`None` for another
/// root than `/`). That one started this machine, so it is known to work: it
/// stays, and has to be there to go back to before another goes.
fn check_prunable(
    version: &str,
    running: Option<&str>,
    bootable: &[KernelImage]
) -> Result<()> {
    if running == Some(version) {
        bail!("kernel {version} is running: start another one first");
    }
    let complete = |kernel: &KernelImage| {
        kernel.version != version
            && kernel.initrd.is_some()
            && running.is_none_or(|running| running == kernel.version)
    };
    if bootable.iter().any(complete) {
        return Ok(());
    }
    match running {
        Some(running) => bail!(
            "the running kernel {running} is not in /boot with an initramfs, \
             so no other kernel there is known to start this machine. Run \
             'sudo zoi system boot regenerate' or restart first"
        ),
        None => bail!("{version} is the only kernel that can boot")
    }
}

/// Deletes retained kernel `version` of the system under `root`, for
/// `zoi system kernel prune`: its menu entry first, then its files.
///
/// # Errors
///
/// Returns an error, with nothing changed, if it is not a retained kernel,
/// if it is running or the only one known to boot, or if the boot menu
/// cannot be written.
pub fn prune_kernel(root: &Path, version: &str) -> Result<()> {
    refuse_in_snapshot(root)?;
    if !retained_kernels(root).iter().any(|k| k.version == version) {
        if discover_kernels(root)?.iter().any(|k| k.version == version) {
            bail!(
                "kernel {version} is an installed package's: only kernels \
                 kept from earlier updates are pruned"
            );
        }
        bail!("no kernel {version} is kept: see 'zoi system kernel list'");
    }
    // The copy with the previous initramfs is not what makes it start.
    if previous_initramfs(root).is_none_or(|kept| kept.version != version) {
        let running = running_kernel_of(root);
        let bootable = all_bootable_kernels(root)?;
        check_prunable(version, running.as_deref(), &bootable)?;
    }
    let boot = configured_boot(root);
    drop_kernels(root, &boot, &[version.to_string()])?;
    let mut problems = Vec::from_iter(sync_snapshot_entries(root));
    problems.extend(copy_checked_esp(root, &boot));
    for problem in problems {
        eprintln!("{} {problem}", "Warning:".yellow().bold());
    }
    Ok(())
}

/// A kernel of the system, for `zoi system kernel list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelStatus {
    /// Its version, as `uname -r` prints it.
    pub version: String,
    /// It is the running one.
    pub running: bool,
    /// A package has it installed; otherwise it is kept from an earlier
    /// update.
    pub installed: bool,
    /// Its modules are there.
    pub modules: bool,
    /// The size of its image and initramfs, in bytes.
    pub size: u64
}

/// The kernels in the `/boot` of the system under `root`: the one the menu
/// starts, then the others, newest first.
///
/// # Errors
///
/// Returns an error if they cannot be read.
pub fn kernel_status(root: &Path) -> Result<Vec<KernelStatus>> {
    let running = running_kernel_of(root);
    let installed = discover_kernels(root)?;
    Ok(all_bootable_kernels(root)?
        .iter()
        .rev()
        .map(|kernel| KernelStatus {
            version: kernel.version.clone(),
            running: running.as_ref() == Some(&kernel.version),
            installed: installed.iter().any(|k| k.version == kernel.version),
            modules: has_modules(root, &kernel.version),
            size: boot_size(kernel)
        })
        .collect())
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
/// Returns an error if the installed kernels cannot be read.
pub fn prune_redundant_retention(root: &Path) -> Result<Vec<String>> {
    prune_redundant_except(root, &[])
}

/// [`prune_redundant_retention`], keeping the copies of `failed`: versions
/// whose files in `/boot` could not be brought up to date.
fn prune_redundant_except(
    root: &Path,
    failed: &[String]
) -> Result<Vec<String>> {
    let live = discover_kernels(root)?;
    let previous = previous_initramfs(root).map(|kept| kept.version);
    let mut reclaimed = Vec::new();
    for retained in retained_kernels(root) {
        let version = retained.version;
        if failed.contains(&version)
            || previous.as_ref() == Some(&version)
            || !live.iter().any(|k| k.version == version)
        {
            continue;
        }
        remove_retained_files(root, &version);
        println!(
            "{} Reclaimed redundant retained kernel {version}",
            "::".dimmed()
        );
        reclaimed.push(version);
    }
    Ok(reclaimed)
}

/// Every kernel that can be booted: installed ones plus retained ones, the
/// one the menu starts last: the newest that is installed.
///
/// The bootloader menu is built from this list, which is what produces a Fedora
/// style menu where several kernels are selectable after an update.
///
/// # Errors
///
/// Returns an error if the boot or retention directory cannot be read.
pub fn all_bootable_kernels(root: &Path) -> Result<Vec<KernelImage>> {
    bootable_kernels_except(root, &[])
}

/// [`all_bootable_kernels`] without the installed kernels `failed`, whose
/// files in `/boot` are not theirs. One that was retained as well is listed
/// with its copy.
fn bootable_kernels_except(
    root: &Path,
    failed: &[String]
) -> Result<Vec<KernelImage>> {
    let mut kernels = discover_kernels(root)?;
    kernels.retain(|k| !failed.contains(&k.version));

    for retained in retained_kernels(root) {
        // A retained kernel that has since been reinstalled is not a separate
        // entry; the live one already covers that version.
        if kernels.iter().any(|k| k.version == retained.version) {
            continue;
        }
        kernels.push(retained_as_kernel_image(root, &retained));
    }

    crate::steps::order_kernels(root, &mut kernels, |k| &k.version);
    Ok(kernels)
}

/// Those of `kernels` whose modules `root` has, or all when it has none: one
/// kept in `/boot` for a snapshot of another root would start this one
/// without its drivers.
fn those_with_modules(
    root: &Path,
    mut kernels: Vec<KernelImage>
) -> Vec<KernelImage> {
    if kernels.iter().any(|k| has_modules(root, &k.version)) {
        kernels.retain(|k| has_modules(root, &k.version));
    }
    kernels
}

/// The bootable kernels, without the retained ones in `victims`, each with
/// its retained copy when that is complete: the menu during an upgrade, which
/// replaces the installed files.
fn menu_of_copies(root: &Path, victims: &[String]) -> Result<Vec<KernelImage>> {
    let copies: Vec<KernelImage> = retained_kernels(root)
        .iter()
        .filter(|k| !victims.contains(&k.version))
        .map(|k| retained_as_kernel_image(root, k))
        .filter(|k| k.initrd.is_some())
        .collect();
    let live = discover_kernels(root)?;
    let mut menu = all_bootable_kernels(root)?;
    menu.retain(|k| {
        !victims.contains(&k.version)
            || live.iter().any(|l| l.version == k.version)
    });
    for kernel in &mut menu {
        if let Some(copy) = copies.iter().find(|c| c.version == kernel.version)
        {
            kernel.clone_from(copy);
        }
    }
    Ok(those_with_modules(root, menu))
}

/// Whether the module tree of kernel `version` is installed in `root`: with
/// the files a kernel package ships, not only the index `depmod` leaves
/// behind when the package goes.
#[must_use]
pub fn has_modules(root: &Path, version: &str) -> bool {
    let tree = root.join(MODULES_DIR).join(version);
    tree.join("kernel").is_dir()
        || ["modules.builtin", "modules.order"]
            .iter()
            .any(|file| tree.join(file).is_file())
}

/// Whether `root` has the modules of kernel `version` only as a fallback
/// ([`settle_retained_kernels`]), not from an installed package.
#[must_use]
pub fn only_retains(root: &Path, version: &str) -> bool {
    root.join(MODULES_DIR)
        .join(version)
        .join(RETAINED_MARKER)
        .is_file()
}

/// The bootable kernels of the system under `root` whose modules it has
/// ([`has_modules`]), in the order of [`all_bootable_kernels`]. A kernel
/// without them starts, but with no network, graphics or file system driver it
/// has to load.
///
/// # Errors
///
/// Returns an error if the boot or retention directory cannot be read.
pub fn kernels_with_modules(root: &Path) -> Result<Vec<KernelImage>> {
    let mut kernels = all_bootable_kernels(root)?;
    kernels.retain(|kernel| has_modules(root, &kernel.version));
    Ok(kernels)
}

/// Whether kernel `version` was built with the line `option` in its
/// configuration, which its package or its headers' has.
pub(crate) fn has_option(root: &Path, version: &str, option: &str) -> bool {
    let tree = root.join(MODULES_DIR).join(version);
    ["config", "build/.config"].iter().any(|file| {
        fs::read_to_string(tree.join(file))
            .is_ok_and(|text| text.lines().any(|line| line.trim() == option))
    })
}

/// Returns true when the program `binary` exists under `root` or on the host
/// `PATH`.
pub(crate) fn has_binary(root: &Path, binary: &str) -> bool {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .any(|dir| {
            is_executable_file(
                &root.join(dir.trim_start_matches('/')).join(binary)
            )
        })
        || command_exists(binary)
}

/// Runs a command inside `root` when it is not the live `/`. It outlives the
/// terminal and Ctrl+C (see [`outlive_terminal`]).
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
    Ok(exit_code_in_root(root, cmd)? == Some(0))
}

/// [`run_in_root`], returning the exit code: `None` when a signal stopped the
/// command.
pub(crate) fn exit_code_in_root(
    root: &Path,
    cmd: &mut Command
) -> Result<Option<i32>> {
    let is_live_root = root == Path::new("/");

    if is_live_root {
        let status = zoi_core::screen::status(outlive_terminal(cmd))
            .with_context(|| {
                format!("Failed to run {}", cmd.get_program().to_string_lossy())
            })?;
        return Ok(status.code());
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

    let mut wrapped = if zoi_core::utils::is_effective_root()
        && !zoi_core::utils::command_exists("bwrap")
    {
        chroot_command(root, &exe, &args, &env)
    } else {
        zoi_sandbox::wrap_command_in_root(root, &exe, &args, &env, &[], false)?
    };
    let status = zoi_core::screen::status(outlive_terminal(&mut wrapped))
        .with_context(|| {
            format!("Failed to run {program} in {}", root.display())
        })?;
    Ok(status.code())
}

/// Enters the system `$0` and runs `$@` there, in a mount namespace of its
/// own. Bound onto itself, the root is a mount, as `grub-probe` needs it.
const ENTER_ROOT: &str = r#"
mount --rbind "$0" "$0" || exit
for dir in dev proc sys; do
    mount --rbind "/$dir" "$0/$dir" || exit
done
mount -t tmpfs tmpfs "$0/run" && mount -t tmpfs tmpfs "$0/tmp" || exit
exec chroot "$0" "$@"
"#;

/// Runs `exe` with `args` and only the variables `env` in the system at
/// `root`, as [`zoi_sandbox::wrap_command_in_root`] does, but with util-linux
/// and coreutils: Bubblewrap is an optional package, and a rollback must be
/// able to write the menu of the root it starts without it. Needs root.
fn chroot_command(
    root: &Path,
    exe: &Path,
    args: &[String],
    env: &std::collections::HashMap<String, String>
) -> Command {
    let mut command = Command::new("unshare");
    command
        .args(["--mount", "--", "/bin/sh", "-c", ENTER_ROOT])
        .arg(root)
        .arg(exe)
        .args(args)
        .current_dir("/")
        .env_clear()
        .envs(env)
        .env("USER", "root")
        .env("HOME", "/root");
    command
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
    .find(|dir| is_executable_file(&root.join(dir).join(program)))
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
    /// Modules built with DKMS, each with its kernel.
    pub modules_built: Vec<String>,
    /// Boot files signed for Secure Boot (paths inside the system).
    pub signed: Vec<String>,
    /// Files put on the EFI partition for shim (paths inside the system).
    pub shim: Vec<String>,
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
            && self.modules_built.is_empty()
            && self.signed.is_empty()
            && self.shim.is_empty()
            && self.boot_entries.is_empty()
    }

    /// Prints the report, one line per action taken.
    pub fn print(&self) {
        for version in &self.depmod_rebuilt {
            println!("{} Module index rebuilt for {version}", "::".blue());
        }
        for module in &self.modules_built {
            println!("{} Built {module}", "::".blue());
        }
        for version in &self.initramfs_rebuilt {
            println!("{} Initramfs generated for {version}", "::".blue());
        }
        for file in &self.signed {
            println!("{} Signed {file} for Secure Boot", "::".blue());
        }
        for file in &self.shim {
            println!("{} Wrote {file} for shim", "::".blue());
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
/// keymap and locale, Plymouth's splash (its themes and the chosen one) and
/// Bootvine (the program, its units and its settings). Each makes the kernel
/// pipeline rebuild every initramfs, which is the only place they are rebuilt
/// (see `ZOI_KERNEL_PIPELINE` in `zoi_hooks::global`).
pub fn transaction_touched_initramfs_inputs(modified_files: &[String]) -> bool {
    const INPUTS: &[&str] = &[
        "/usr/lib/dracut/",
        "/etc/dracut.conf",
        "/usr/lib/firmware/",
        "/etc/vconsole.conf",
        "/etc/locale.conf",
        "/usr/share/plymouth/themes/",
        "/usr/share/plymouth/plymouthd.defaults",
        "/etc/plymouth/plymouthd.conf",
        "/usr/bin/bootvine",
        "/usr/lib/systemd/system/bootvine",
        "/etc/bootvine.toml"
    ];
    modified_files.iter().any(|file| {
        let normalized = file.replace("${usrroot}", "");
        INPUTS.iter().any(|input| normalized.contains(input))
    })
}

/// Whether Zoi writes the boot files of a system: of `ZoiOS`, and of a
/// system it builds in another directory. Another distribution that is
/// running (`live`) has its own tools for them, and Zoi knows neither its
/// command line nor its bootloader.
fn manages_boot(live: bool, zoios: bool) -> bool {
    !live || zoios
}

/// The kernel versions whose module trees `modified_files` are in.
fn touched_module_trees(modified_files: &[String]) -> Vec<String> {
    let versions: BTreeSet<String> = modified_files
        .iter()
        .filter_map(|file| {
            let (_, inside) = file.split_once("/usr/lib/modules/")?;
            let (version, _) = inside.split_once('/')?;
            (!version.is_empty()).then(|| version.to_string())
        })
        .collect();
    versions.into_iter().collect()
}

/// Runs the full kernel pipeline: depmod, initramfs, signing, bootloader entry.
///
/// On another distribution than `ZoiOS` only the module index of the trees
/// the transaction changed is rebuilt.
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
        || transaction_touched_initramfs_inputs(modified_files)
        || crate::dkms::transaction_touched(modified_files);
    let binaries =
        crate::secure_boot::transaction_touched_boot_binaries(modified_files);
    if !kernel && !binaries {
        return Ok(SyncReport::default());
    }
    let root = system_root();
    // Modules added to a live system only have to be found.
    if root == Path::new("/") && runs_live_system() {
        let versions = installed_versions(&root)?;
        run_depmod(&root, &versions)?;
        return Ok(SyncReport {
            depmod_rebuilt: versions,
            ..SyncReport::default()
        });
    }
    if !manages_boot(root == Path::new("/"), zoi_core::utils::is_zoios()) {
        let versions = touched_module_trees(modified_files);
        if versions.is_empty() {
            return Ok(SyncReport::default());
        }
        run_depmod(&root, &versions)?;
        return Ok(SyncReport {
            depmod_rebuilt: versions,
            ..SyncReport::default()
        });
    }
    refuse_in_snapshot(&root)?;
    let boot = configured_boot(&root);
    if kernel {
        return regenerate_all_in(&root, &boot);
    }
    // Only a boot binary changed (systemd-boot, fwupd's or Limine's), or
    // Limine's theme: it is written or signed again, the kernels are as they
    // were.
    let mut report = SyncReport::default();
    if let Some(problem) = &boot.problem {
        report.errors.push(problem.clone());
        return Ok(report);
    }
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
    // A system being built may not have its menu yet.
    let has_menu = root == Path::new("/")
        && discover_kernels(&root).is_ok_and(|kernels| !kernels.is_empty())
        && crate::boot::detect_bootloader_in(&root, boot.bootloader.as_ref())
            .is_ok();
    let starts = !has_menu || check_menu(&root, &boot, &mut report);
    copy_esp(&root, &boot, starts, &mut report);
    Ok(report)
}

/// Fails when `root` is a running system that was started from a snapshot:
/// `/boot` is that of the normal system, whose kernels are others.
fn refuse_in_snapshot(root: &Path) -> Result<()> {
    if root == Path::new("/") {
        crate::snapshot::refuse_in_snapshot()?;
    }
    Ok(())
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
    pub secure_boot: Option<crate::config::SecureBootConfig>,
    /// The `lockdown` of `security({...})`.
    pub lockdown: crate::config::Lockdown,
    /// Why these are not the system's settings, when they cannot be read:
    /// the boot files must stay as they are then, as a menu written without
    /// them does not start the system.
    pub problem: Option<String>,
    /// Whether the problem is that only root can read them.
    pub denied: bool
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
            secure_boot: config.secure_boot.clone(),
            lockdown: crate::security::lockdown_setting(config),
            problem: None,
            denied: false
        }
    }

    /// No settings, because `file` (from the root) cannot be read for `e`.
    fn unreadable(file: &str, e: &std::io::Error) -> Self {
        Self {
            denied: e.kind() == std::io::ErrorKind::PermissionDenied,
            ..Self::unknown(&format!("/{file} cannot be read ({e})"))
        }
    }

    /// No settings, because of `problem`.
    fn unknown(problem: &str) -> Self {
        Self {
            problem: Some(format!(
                "{problem}. The boot menu, the initramfs images and the \
                 kernels in /boot stay as they are"
            )),
            ..Self::default()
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
/// parameters and bootloader the administrator configured. When they cannot
/// be read, [`BootSettings::problem`] says why.
#[must_use]
pub fn configured_boot(root: &Path) -> BootSettings {
    match crate::apply::load_applied_state(root) {
        Ok(state) => {
            if let Some(config) = state.and_then(|state| state.config) {
                return BootSettings::for_config(root, &config);
            }
        }
        // system.lua may say something else than what was applied.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return BootSettings::unreadable(crate::apply::APPLIED_STATE, &e);
        }
        Err(_) => {}
    }
    let path = root.join("etc/zoi/system.lua");
    match fs::File::open(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Entries written with a `root=` would lose it.
            return if crate::boot::has_configured_entries(root) {
                BootSettings::unknown(
                    "there is no /etc/zoi/system.lua to take the kernel \
                     parameters of the boot menu from"
                )
            } else {
                BootSettings::default()
            };
        }
        Err(e) => {
            return BootSettings::unreadable("etc/zoi/system.lua", &e);
        }
    }
    match crate::config::load_system_lua(&path) {
        Ok(config) => BootSettings::for_config(root, &config),
        Err(e) => BootSettings::unknown(&format!(
            "/etc/zoi/system.lua has an error ({e:#})"
        ))
    }
}

/// [`configured_boot`], to write a boot menu with.
///
/// # Errors
///
/// Returns an error when the menu must stay as it is: the settings cannot be
/// read, or Secure Boot needs signed files and there is no key.
pub fn menu_settings(root: &Path) -> Result<BootSettings> {
    let boot = configured_boot(root);
    if let Some(problem) = &boot.problem {
        bail!("{problem}");
    }
    crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
        .signing_key()?;
    Ok(boot)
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
    refuse_in_snapshot(root)?;
    let policy =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref());
    regenerate_with(root, boot, &policy, None)
}

/// [`regenerate_all_in`], for [`crate::repair`]: only the initramfs images of
/// the kernels `broken` are made again, and those that are missing or another
/// kernel's. One that is whole is known to start, and what a new one would be
/// made from may be damaged.
///
/// # Errors
///
/// As [`regenerate_all_in`].
pub(crate) fn repair_all_in(
    root: &Path,
    boot: &BootSettings,
    broken: &[String]
) -> Result<SyncReport> {
    refuse_in_snapshot(root)?;
    let policy =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref());
    regenerate_with(root, boot, &policy, Some(broken))
}

/// What is wrong with the files of an installed kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KernelDamage {
    /// The version of the kernel.
    pub(crate) version: String,
    /// What, for the user.
    pub(crate) text: String,
    /// Whether it is its initramfs that is damaged.
    pub(crate) initramfs: bool
}

/// The installed kernels of the system under `root`, also those whose image
/// is not in `/boot`.
///
/// # Errors
///
/// Returns an error if the module directory cannot be read.
pub(crate) fn installed_kernels(root: &Path) -> Result<Vec<String>> {
    let mut versions = installed_versions(root)?;
    versions.retain(|version| kernel_image_of(root, version).is_some());
    Ok(versions)
}

/// What is wrong with the files of the kernels `versions` of the system under
/// `root`: their images and initramfs images in `/boot`, and the index of
/// their modules.
pub(crate) fn kernel_damage(
    root: &Path,
    versions: &[String]
) -> Vec<KernelDamage> {
    let mut found = Vec::new();
    for version in versions {
        let mut wrong = |text: String, initramfs: bool| {
            found.push(KernelDamage {
                version: version.clone(),
                text,
                initramfs
            });
        };
        if let Some(shipped) = shipped_image(root, version) {
            let image = installed_image(root, version);
            if !same_content(&shipped, &image) {
                wrong(
                    format!(
                        "{} is not the image of kernel {version}",
                        crate::uki::guest_path(root, &image).display()
                    ),
                    false
                );
            }
        }
        match find_initrd(root, version) {
            None => wrong(
                format!("Kernel {version} has no initramfs in /boot"),
                false
            ),
            Some(initrd) if !is_sound(root, version, &initrd) => wrong(
                format!(
                    "{}, the initramfs of kernel {version}, is damaged",
                    crate::uki::guest_path(root, &initrd).display()
                ),
                true
            ),
            Some(_) => {}
        }
        let tree = root.join(MODULES_DIR).join(version);
        let index = tree.join("modules.dep");
        if tree.join("kernel").is_dir()
            && !fs::metadata(index).is_ok_and(|index| index.len() > 0)
        {
            wrong(
                format!("Kernel {version} has no index of its modules"),
                false
            );
        }
    }
    found
}

/// Whether the initramfs `initrd` of kernel `version` is the one Zoi made, or
/// at least a whole one.
fn is_sound(root: &Path, version: &str, initrd: &Path) -> bool {
    crate::unchanged::is_recorded(
        root,
        crate::unchanged::INITRAMFS,
        version,
        initrd
    ) == Some(true)
        || is_whole_initramfs(initrd)
}

/// Whether the initramfs `image` can be read to its end.
fn is_whole_initramfs(image: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::initramfs_scan::is_whole(image)
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs::metadata(image).is_ok_and(|image| image.len() > 0)
    }
}

/// [`regenerate_all_in`], building every initramfs and unified kernel image
/// again, also those whose inputs have not changed.
///
/// # Errors
///
/// Returns an error if the records of what they were made from cannot be
/// deleted, or as [`regenerate_all_in`].
pub fn rebuild_all_in(root: &Path, boot: &BootSettings) -> Result<SyncReport> {
    refuse_in_snapshot(root)?;
    crate::unchanged::forget(root)?;
    regenerate_all_in(root, boot)
}

/// Keeps Limine's menu working while the initramfs images of the
/// kernels `replaced` are generated again, and records the one of the kernel
/// `previous` as the previous initramfs, which the menu lists until a new one
/// has started ([`confirm_new_initramfs`]).
///
/// A signed Limine stops at a file whose hash
/// is not the one in its configuration, and at a configuration that is not
/// enrolled into it: were enrolling the new one to fail after the files were
/// replaced, these kernels would not start. So they are copied, as for an
/// upgrade, and the menu starts the copies until the final one is written.
/// Without signatures, only `previous` needs to be.
///
/// # Errors
///
/// Returns an error if there is no room, or the copies or the menu cannot be
/// written. The files the menu names are then as before.
fn protect_menu(
    root: &Path,
    boot: &BootSettings,
    replaced: &[&str],
    previous: Option<&str>
) -> Result<()> {
    if replaced.is_empty() {
        return Ok(());
    }
    let Ok(bootloader) =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
    else {
        return Ok(());
    };
    if bootloader.name() != "limine" {
        return Ok(());
    }
    let copied: Vec<String> = retained_kernels(root)
        .into_iter()
        .filter(|kernel| kernel.initrd.is_some())
        .map(|kernel| kernel.version)
        .collect();
    let mut kernels = discover_kernels(root)?;
    let signed =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
            .sign;
    kernels.retain(|kernel| {
        let version = kernel.version.as_str();
        (previous == Some(version) || (signed && replaced.contains(&version)))
            && kernel.initrd.is_some()
            && !copied.contains(&kernel.version)
    });
    let dir = root.join(RETAINED_BOOT_DIR);
    if !kernels.is_empty() {
        fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
        // The copies, and one new initramfs beside the old at a time.
        let sizes: Vec<u64> = kernels.iter().map(boot_size).collect();
        let needed = sizes.iter().sum::<u64>()
            + sizes.iter().max().copied().unwrap_or_default();
        has_space(root, &dir, needed)?;
    }
    for kernel in &kernels {
        let partial = dir.join(format!("{}{PARTIAL_SUFFIX}", kernel.version));
        let _ = fs::remove_dir_all(&partial);
        let kept = retained_boot_dir(root, &kernel.version);
        if let Err(e) = copy_boot_files(kernel, &partial, &kept) {
            let _ = fs::remove_dir_all(&partial);
            return Err(e);
        }
    }
    if let Some(previous) = previous {
        record_previous(root, previous, replaced)?;
    }
    let mut menu = menu_of_copies(root, &[])?;
    // A new kernel is listed once its files are there.
    menu.retain(|kernel| {
        kernel.image.starts_with(&dir) || has_own_files(root, &kernel.version)
    });
    list_kernels(root, bootloader.as_ref(), boot, &menu)
}

/// [`regenerate_all_in`] with the Secure Boot policy `policy`. With `broken`,
/// as [`repair_all_in`].
fn regenerate_with(
    root: &Path,
    boot: &BootSettings,
    policy: &crate::secure_boot::Policy,
    broken: Option<&[String]>
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    if boot.problem.is_none() {
        crate::steps::record_settings(root, boot.bootloader.as_ref())?;
    }
    // The kernels the transaction replaced get their modules back where
    // they boot from. Before `depmod`: what it left of the old tree is
    // still there, and it would index that as a kernel without modules.
    if let Err(e) = settle_retained_kernels(root) {
        report
            .warnings
            .push(format!("Failed to restore retained kernels: {e:#}"));
    }
    let versions = installed_versions(root)?;
    if versions.is_empty() {
        return Ok(report);
    }

    // --- depmod ---
    if let Err(e) = run_depmod(root, &versions) {
        report
            .errors
            .push(format!("Failed to rebuild the module index: {e}"));
    } else {
        // Reuses the existing allocation rather than allocating a second
        // identical vector.
        report.depmod_rebuilt.clone_from(&versions);
    }

    // Without the settings or the key, whatever is written now would not
    // start: the files that did stay.
    if let Some(problem) = &boot.problem {
        report.errors.push(problem.clone());
        return Ok(report);
    }
    let signing = match policy.signing_key() {
        Ok(key) => key.cloned(),
        Err(e) => {
            report
                .errors
                .push(format!("{e:#}. The boot files stay as they are"));
            return Ok(report);
        }
    };

    // --- modules built on this machine ---
    let modules = crate::dkms::sync(
        root,
        &versions,
        &boot.cmdline,
        policy.starts_secured(root),
        signing.as_ref()
    );
    report.modules_built = modules.built;
    report.warnings.extend(modules.warnings);
    let changed: Vec<String> = modules.changed.into_iter().collect();
    if let Err(e) = run_depmod(root, &changed) {
        report
            .errors
            .push(format!("Failed to rebuild the module index: {e:#}"));
    }

    // --- kernel image and initramfs, per version ---
    let steps: Vec<(&String, InitramfsStep)> = versions
        .iter()
        .map(|version| {
            let is_kept = broken.is_some_and(|broken| {
                !broken.contains(version)
                    && !changed.contains(version)
                    && has_own_files(root, version)
            });
            let step = if is_kept {
                InitramfsStep::Keep
            } else {
                initramfs_step(root, version)
            };
            (version, step)
        })
        .collect();
    let replaced: Vec<&str> = steps
        .iter()
        .filter(|(_, step)| matches!(step, InitramfsStep::Generate(..)))
        .map(|(version, _)| version.as_str())
        .filter(|version| has_own_files(root, version))
        .collect();
    // Only the running system starts with what is made now, and can tell.
    let had_previous = previous_initramfs(root).is_some();
    // One that is broken is not worth keeping.
    let previous = previous_to_keep(root, &replaced)
        .filter(|_| root == Path::new("/") && broken.is_none());
    if (signing.is_some() || previous.is_some())
        && let Err(e) = protect_menu(root, boot, &replaced, previous.as_deref())
    {
        if signing.is_some() {
            report.errors.push(format!(
                "Failed to keep the boot menu working while the initramfs \
                 images are replaced: {e:#}. The boot files stay as they are"
            ));
            return Ok(report);
        }
        if previous_initramfs(root).is_none() {
            report.warnings.push(format!(
                "The previous initramfs is not kept, so if the new one does \
                 not start, only another kernel in the boot menu or a live \
                 system helps: {e:#}"
            ));
        }
    }
    let snapshots = snapshot_kernel_versions(root);
    let in_snapshots = snapshots.clone().unwrap_or_default();
    // Kernels whose files in `/boot` are missing or another version's.
    let mut failed: Vec<String> = Vec::new();
    for (version, step) in &steps {
        let version = *version;
        let usable = has_own_files(root, version);
        match update_kernel_files(root, version, step, &in_snapshots) {
            Ok(KernelFiles::Written) => {
                report.initramfs_rebuilt.push(version.clone());
            }
            Ok(KernelFiles::Kept | KernelFiles::NoKernel) => {}
            Err(e) => {
                report.errors.push(format!(
                    "Failed to prepare kernel {version}: {e:#}. {}",
                    if usable {
                        "It keeps the initramfs it has"
                    } else {
                        "It is left out of the boot menu"
                    }
                ));
                if !usable {
                    failed.push(version.clone());
                }
            }
        }
    }

    // Kept for nothing: it was not replaced after all, or the kernel is
    // another package's now, or gone.
    let kept = previous_initramfs(root).map(|kept| kept.version);
    let mut orphan = None;
    if let Some(kept) = kept {
        let installed =
            discover_kernels(root)?.iter().any(|k| k.version == kept);
        if !installed
            || (!had_previous && !report.initramfs_rebuilt.contains(&kept))
        {
            forget_previous(root, std::slice::from_ref(&kept));
        }
        // An earlier kernel then, unless it has no modules.
        if !installed && !has_modules(root, &kept) {
            orphan = Some(kept);
        }
    }

    // --- bootloader ---
    //
    // The menu is built from *all* bootable kernels, not just the one that was
    // just installed. That is what produces a Fedora-style menu where the
    // previous kernels stay selectable, so a bad update is recoverable by
    // rebooting into the kernel you were already running.
    let menu =
        those_with_modules(root, bootable_kernels_except(root, &failed)?);
    let mut written = true;
    if !menu.is_empty() || !failed.is_empty() {
        match crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
        {
            Ok(bootloader) => {
                // The menu must not get to the disk before what it names,
                // also what packages and their hooks wrote.
                zoi_core::atomic::sync_filesystems(&[root.join(BOOT_DIR)]);
                if let Err(e) =
                    bootloader.kernels_changed(&report.initramfs_rebuilt)
                {
                    report.warnings.push(format!(
                        "The starts of the changed kernels that failed are \
                         not forgotten: {e:#}"
                    ));
                }
                written = write_menu(
                    root,
                    bootloader.as_ref(),
                    &menu,
                    boot,
                    signing.as_ref(),
                    // One of a kernel left out may still start it.
                    !failed.is_empty(),
                    &mut report
                );
                update_limine(root, boot, bootloader.name(), &mut report);
            }
            Err(e) => report
                .warnings
                .push(format!("No bootloader available: {e}"))
        }
    }

    // What the menu no longer names goes now, and only now: copies of
    // kernels that are installed again (hundreds of megabytes for nothing),
    // and the initramfs images of deleted snapshots.
    if written {
        if let Some(version) = orphan
            && !menu.iter().any(|kernel| kernel.version == version)
        {
            remove_retained_files(root, &version);
        }
        if let Err(e) = prune_redundant_except(root, &failed) {
            report.warnings.push(format!(
                "Failed to prune redundant retained kernels: {e}"
            ));
        }
        if let Some(snapshots) = &snapshots {
            prune_snapshot_initramfs(root, snapshots);
        }
        let listed: Vec<&str> =
            menu.iter().map(|kernel| kernel.version.as_str()).collect();
        crate::unchanged::prune(root, &listed);
    }

    // --- Secure Boot ---
    if let Some(key) = &signing {
        sign_boot_chain_with(root, boot, key, policy.required, &mut report);
    }

    // --- what the bootloader will read ---
    let starts =
        report.bootloader.is_none() || check_menu(root, boot, &mut report);

    // The boot setup is this Zoi's now: a later Zoi with a newer one
    // regenerates it once (see [`boot_setup_outdated`]).
    if report.errors.is_empty()
        && let Err(e) = record_boot_setup(root)
    {
        report
            .warnings
            .push(format!("Failed to record the boot setup version: {e:#}"));
    }
    copy_esp(root, boot, starts, &mut report);

    Ok(report)
}

/// Reads the boot menu of the system under `root` (with `boot`, its settings)
/// back as the bootloader will, and puts what would not start into `report`.
/// Returns whether its kernels start.
fn check_menu(
    root: &Path,
    boot: &BootSettings,
    report: &mut SyncReport
) -> bool {
    let policy =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref());
    let mut starts = true;
    for problem in crate::menu_check::problems(root, boot, policy.sign) {
        let error = match problem.stops {
            Stops::Kernel => true,
            Stops::SecureBoot => policy.required,
            Stops::Snapshot => false
        };
        if error {
            starts = false;
            report.errors.push(problem.text);
        } else {
            report.warnings.push(problem.text);
        }
    }
    starts
}

/// Brings the copies of the ESP up to date after the menu of the system under
/// `root` (with `boot`, its settings) changed outside the kernel pipeline,
/// when that menu starts. Returns what is worth telling.
pub(crate) fn copy_checked_esp(
    root: &Path,
    boot: &BootSettings
) -> Vec<String> {
    let copies = boot.bootloader.as_ref().map(|c| &c.esp_copies);
    if copies.is_none_or(Vec::is_empty) {
        return Vec::new();
    }
    let mut report = SyncReport::default();
    let starts = check_menu(root, boot, &mut report);
    copy_esp(root, boot, starts, &mut report);
    let mut notes = report.errors;
    notes.extend(report.warnings);
    notes
}

/// Brings the copies of the ESP up to date ([`crate::esp_copies::sync`]) when
/// the ESP `starts` its kernels: otherwise they may be what still does.
fn copy_esp(
    root: &Path,
    boot: &BootSettings,
    starts: bool,
    report: &mut SyncReport
) {
    let config = boot.bootloader.as_ref();
    if starts {
        report
            .warnings
            .extend(crate::esp_copies::sync(root, config));
    } else if config.is_some_and(|c| !c.esp_copies.is_empty()) {
        report.warnings.push(
            "the copies of the EFI system partition stay as they are, as the \
             boot menu does not start"
                .to_string()
        );
    }
}

/// The version of the boot setup [`regenerate_all_in`] writes: the
/// bootloader entries, their names and order, how their starts are counted
/// ([`crate::steps`]), GRUB's script and `loader.conf`. Raised whenever a Zoi
/// release changes any of them, so a machine updated to it gets them even when
/// the update does not touch a kernel.
///
/// 1: boot counting, GRUB's boot state and one-shot entry, menu ids.
/// 2: Limine's newest kernel first, its theme and hidden menu.
/// 3: every start is counted, with every bootloader.
pub const BOOT_SETUP_VERSION: u32 = 3;

/// The file, relative to the system root, recording the
/// [`BOOT_SETUP_VERSION`] the boot files were last written with.
pub const BOOT_SETUP_STAMP: &str = "var/lib/zoi/boot-setup-version";

/// The [`BOOT_SETUP_VERSION`] the boot files of the system under `root`
/// were last written with; `0` when never recorded.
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
    Some(rebuild_all_in(root, &configured_boot(root)))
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

/// Whether `bootloader`, with `boot`'s settings and the boot chain signed or
/// not, starts unified kernel images rather than a kernel and initramfs.
pub(crate) fn boots_images(
    bootloader: &dyn crate::boot::BootloaderManager,
    boot: &BootSettings,
    signed: bool
) -> bool {
    let loader = crate::secure_boot::Loader::from_name(bootloader.name());
    (bootloader_wants_uki(boot.bootloader.as_ref())
        || (signed && loader.boots_ukis()))
        && bootloader.uki_dir().is_some()
}

/// The bootloader of the system under `root` when it starts unified kernel
/// images.
fn uki_bootloader(
    root: &Path,
    boot: &BootSettings
) -> Option<Box<dyn crate::boot::BootloaderManager>> {
    let bootloader =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
            .ok()?;
    let signed =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
            .sign;
    boots_images(bootloader.as_ref(), boot, signed).then_some(bootloader)
}

/// The boot entries of `menu` with the command line `cmdline`: of the
/// kernels with an initramfs.
///
/// # Errors
///
/// Returns an error if there are none: a boot menu without a kernel is never
/// written.
fn boot_entries(
    menu: &[KernelImage],
    cmdline: &str
) -> Result<Vec<crate::boot::BootEntry>> {
    let entries: Vec<crate::boot::BootEntry> = menu
        .iter()
        .filter_map(|k| crate::boot::BootEntry::from_kernel(k, cmdline).ok())
        .collect();
    if entries.is_empty() {
        bail!(
            "no kernel in /boot has its image and an initramfs, so the boot \
             menu stays as it is"
        );
    }
    Ok(entries)
}

/// Makes the boot menu list the kernels of `menu` with the files there are:
/// no unified kernel image is built. Images of other kernels are deleted
/// once the menu is written.
fn list_kernels(
    root: &Path,
    bootloader: &dyn crate::boot::BootloaderManager,
    boot: &BootSettings,
    menu: &[KernelImage]
) -> Result<()> {
    let signed =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
            .sign;
    let secure = signed
        && crate::secure_boot::Loader::from_name(bootloader.name())
            .boots_ukis();
    let versions: Vec<String> =
        menu.iter().map(|k| k.version.clone()).collect();
    let dir = bootloader.uki_dir();
    let mut images = Vec::new();
    if let Some(dir) = &dir
        && boots_images(bootloader, boot, signed)
    {
        images.clone_from(&versions);
        images.retain(|version| crate::uki::has_image(dir, version));
    }
    if secure || (!images.is_empty() && images.len() == menu.len()) {
        if images.is_empty() {
            bail!(
                "there is no unified kernel image of a kernel that stays, so \
                 the boot menu stays as it is"
            );
        }
        bootloader.install_uki_entries(&images)?;
    } else {
        bootloader.install_entries(&boot_entries(menu, &boot.cmdline)?)?;
    }
    if let Some(dir) = &dir {
        crate::uki::prune_ukis(dir, &versions)?;
    }
    Ok(())
}

/// Writes the boot menu of `menu` (the bootable kernels) into
/// `bootloader`: a unified kernel image per kernel when the configuration
/// asks for them or when they are signed with `signing` for Secure Boot
/// (systemd-boot and GRUB), else an entry per kernel. Failures go into
/// `report`. Images of kernels not in `menu` are deleted once the new menu
/// is there, unless `keep_images`. Returns whether it is.
pub(crate) fn write_menu(
    root: &Path,
    bootloader: &dyn crate::boot::BootloaderManager,
    menu: &[KernelImage],
    boot: &BootSettings,
    signing: Option<&crate::secure_boot::SigningKey>,
    keep_images: bool,
    report: &mut SyncReport
) -> bool {
    let cmdline = boot.cmdline.as_str();
    report.bootloader = Some(bootloader.name().to_string());
    if let Err(e) = crate::steps::remove_leftovers(root) {
        report.warnings.push(format!("{e:#}"));
    }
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
    let mut images = None;
    if let Some(dir) = uki_dir.as_deref().filter(|_| wants_uki) {
        let built = crate::uki::build_ukis(
            root,
            menu,
            cmdline,
            dir,
            signing,
            &bootloader.image_steps(cmdline)
        )
        .and_then(|built| {
            if built.is_empty() {
                bail!("no kernel has an initramfs");
            }
            Ok(built)
        });
        match built {
            Ok(built) => images = Some(built),
            Err(e) if secure => {
                report.errors.push(format!(
                    "Failed to build the signed unified kernel images \
                     ({e:#}): the boot menu and the images there stay as they \
                     are, as the kernels do not boot verified without them"
                ));
                return false;
            }
            Err(e) => report.errors.push(format!(
                "Failed to build the unified kernel images ({e:#}); writing \
                 boot entries instead"
            ))
        }
    }
    let complete =
        !keep_images && (!wants_uki || uki_dir.is_none() || images.is_some());
    let installed = if let Some(built) = images {
        // Each kernel is listed once: by its image.
        bootloader
            .install_uki_entries(&built)
            .map(|()| built)
            .context(
                "Failed to list the unified kernel images in the boot menu"
            )
    } else {
        boot_entries(menu, cmdline)
            .and_then(|entries| bootloader.install_entries(&entries))
            .context("Failed to write boot entries")
    };
    match installed {
        Ok(installed) => report.boot_entries = installed,
        Err(e) => {
            report.errors.push(format!("{e:#}"));
            return false;
        }
    }
    // Only Zoi's images of kernels still there stay (none when they are
    // turned off). After a failed build they are all left: they may be what
    // still boots.
    if let Some(dir) = uki_dir.filter(|_| complete) {
        let keep: Vec<String> = if wants_uki {
            menu.iter().map(|k| k.version.clone()).collect()
        } else {
            Vec::new()
        };
        if let Err(e) = crate::uki::prune_ukis(&dir, &keep) {
            report.warnings.push(format!(
                "Failed to remove old unified kernel images: {e}"
            ));
        }
    }
    if let Some(problem) = sync_snapshot_entries(root) {
        report.warnings.push(problem);
    }
    true
}

/// Writes the snapshots' boot entries of the running system again: they boot
/// kernels by version, so one that was just removed takes its entries with
/// it. Returns what went wrong.
fn sync_snapshot_entries(root: &Path) -> Option<String> {
    if root != Path::new("/") {
        return None;
    }
    let runner = crate::snapshot::SystemRunner;
    let snapshots = crate::snapshot::SnapshotManager::detect(&runner).ok()?;
    snapshots
        .write_boot_entries()
        .err()
        .map(|e| format!("Failed to write the snapshots' boot entries: {e:#}"))
}

/// Makes `menu` the boot menu of the system under `root`, with `boot`, its
/// settings: [`regenerate_all_in`]'s last step, for kernels that are ready.
/// A rollback lists those the restored root can use with it.
///
/// # Errors
///
/// Returns an error if `boot` has a problem, there is no bootloader, or its
/// signing key cannot be read. Entries that could not be written are in the
/// report's errors, and the menu is then as before.
pub fn write_menu_of(
    root: &Path,
    boot: &BootSettings,
    menu: &[KernelImage]
) -> Result<SyncReport> {
    if let Some(problem) = &boot.problem {
        bail!("{problem}");
    }
    let mut report = SyncReport::default();
    let signing =
        crate::secure_boot::Policy::for_root(root, boot.secure_boot.as_ref())
            .signing_key()?
            .cloned();
    let bootloader =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())?;
    write_menu(
        root,
        bootloader.as_ref(),
        menu,
        boot,
        signing.as_ref(),
        false,
        &mut report
    );
    Ok(report)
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
/// signed systemd-boot, and brings what shim starts up to date
/// ([`crate::shim`]). Failures are errors when `required` (Secure Boot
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
    // Last: shim starts a copy of what is on the EFI partition now.
    let wanted = boot.secure_boot.as_ref().and_then(|s| s.shim) == Some(true);
    match crate::shim::refresh(root, loader, esp.as_deref(), key, wanted) {
        Ok(Some(placed)) => {
            report.shim.extend(placed.written);
            if root == Path::new("/") {
                report.warnings.extend(crate::shim::missing_key_warning(
                    secure_boot::firmware_state(),
                    key
                ));
            }
        }
        Ok(None) => {}
        Err(e) => problem(format!("Secure Boot: shim: {e:#}"))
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
    let boot = menu_settings(root)?;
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
    rebuild_all_in(root, &boot)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_enters_a_root_without_bubblewrap() {
        let command = chroot_command(
            Path::new("/mnt"),
            Path::new("/usr/bin/grub-mkconfig"),
            &["-o".to_string(), "/boot/grub/grub.cfg".to_string()],
            &std::collections::HashMap::from([(
                "PATH".to_string(),
                "/usr/bin".to_string()
            )])
        );
        let args: Vec<_> = command.get_args().skip(5).collect();
        assert_eq!(
            args,
            [
                "/mnt",
                "/usr/bin/grub-mkconfig",
                "-o",
                "/boot/grub/grub.cfg"
            ]
        );
        assert_eq!(command.get_program(), "unshare");
        assert_eq!(command.get_envs().count(), 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn boot_tools_outlive_the_terminal() {
        let mut cat = Command::new("cat");
        cat.arg("/proc/self/status");
        let output = outlive_terminal(&mut cat).output().expect("cat runs");
        let status = String::from_utf8_lossy(&output.stdout);
        let ignored = status
            .lines()
            .find_map(|line| line.strip_prefix("SigIgn:"))
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .expect("the ignored signals");
        // SIGHUP and SIGINT are signals 1 and 2.
        assert_eq!(ignored & 0b11, 0b11);
    }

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

        // Without a stamp: outdated.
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
            "/etc/vconsole.conf",
            "${usrroot}/usr/bin/bootvine",
            "${usrroot}/usr/lib/systemd/system/bootvine.service",
            "/etc/bootvine.toml"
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
        for file in [
            "${usrroot}/usr/share/doc/bootvine/usage.md",
            "${usrroot}/usr/share/bash-completion/completions/bootvine"
        ] {
            assert!(
                !transaction_touched_initramfs_inputs(&[file.to_string()]),
                "{file}"
            );
        }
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
    fn a_version_is_not_found_inside_another() {
        assert!(names_version("vmlinuz-6.1.1", "6.1.1"));
        assert!(names_version("initramfs-6.1.1-fallback.img", "6.1.1"));
        assert!(!names_version("vmlinuz-6.1.10", "6.1.1"));
        assert!(!names_version("vmlinuz-16.1.1", "6.1.1"));

        // A retained 6.1.1 beside an installed 6.1.10.
        let root = seeded_root("6.1.10", "vmlinuz-6.1.10");
        fs::create_dir_all(root.path().join(MODULES_DIR).join("6.1.1"))
            .expect("tree");
        assert_eq!(find_kernel_image(root.path(), "6.1.1"), None);
        assert!(find_kernel_image(root.path(), "6.1.10").is_some());
    }

    /// An x86 kernel image whose header names `version`.
    fn bz_image(version: &str) -> Vec<u8> {
        let mut image = vec![0_u8; 0x300];
        let mut put = |at: usize, bytes: &[u8]| {
            image
                .get_mut(at..at + bytes.len())
                .expect("in the image")
                .copy_from_slice(bytes);
        };
        put(0x202, b"HdrS");
        put(0x20e, &0x40_u16.to_le_bytes());
        put(0x240, format!("{version} (builder) #1").as_bytes());
        image
    }

    #[test]
    fn an_image_of_another_version_is_not_taken() {
        // A restored root with 6.12's modules, and a `/boot` that was
        // updated to 6.13 since.
        let root = seeded_root("6.12.1", "vmlinuz-linux");
        let modules = root.path().join(MODULES_DIR).join("6.12.1");
        fs::write(modules.join("pkgbase"), "linux\n").expect("pkgbase");
        let image = root.path().join("boot/vmlinuz-linux");
        fs::write(&image, bz_image("6.13.0")).expect("image");
        assert_eq!(find_kernel_image(root.path(), "6.12.1"), None);
        fs::write(&image, bz_image("6.12.1")).expect("image");
        assert_eq!(find_kernel_image(root.path(), "6.12.1"), Some(image));
    }

    #[test]
    fn generators_are_told_the_kernel_and_the_file() {
        let args = |tool, generic| {
            initramfs_args(tool, "6.12.1", Path::new("/boot/i.img"), generic)
                .join(" ")
        };
        assert_eq!(
            args(InitramfsTool::Dracut, false),
            "--force --kver 6.12.1 /boot/i.img"
        );
        assert_eq!(
            args(InitramfsTool::Dracut, true),
            "--force --kver 6.12.1 /boot/i.img --no-hostonly"
        );
        assert_eq!(
            args(InitramfsTool::Mkinitcpio, false),
            "-k 6.12.1 -g /boot/i.img"
        );
        assert_eq!(
            args(InitramfsTool::Booster, true),
            "build --force --kernel-version 6.12.1 --universal /boot/i.img"
        );
    }

    #[test]
    fn another_distribution_keeps_its_boot_files() {
        assert!(!manages_boot(true, false));
        assert!(manages_boot(true, true));
        assert!(manages_boot(false, false), "a system being built");
        assert_eq!(
            touched_module_trees(&[
                "${usrroot}/usr/lib/modules/6.12.1/extra/a.ko".to_string(),
                "/usr/lib/modules/6.12.1/extra/b.ko".to_string(),
                "/usr/lib/firmware/x.bin".to_string()
            ]),
            ["6.12.1"]
        );
    }

    #[test]
    fn space_is_checked_with_a_margin() {
        let dir = Path::new("/boot");
        assert!(fits(dir, 100, 100 + SPACE_MARGIN).is_ok());
        let error = fits(dir, 100, 99 + SPACE_MARGIN).expect_err("full");
        assert!(error.to_string().contains("zoi system kernel prune"));
    }

    /// A retained kernel `version`.
    fn retained(version: &str) -> RetainedKernel {
        RetainedKernel {
            version: version.to_string(),
            image: PathBuf::new(),
            initrd: None,
            modules: None,
            retained_at: 0
        }
    }

    #[test]
    fn the_running_kernel_is_never_a_victim() {
        let kernels = [retained("6.1"), retained("6.2"), retained("6.3")];
        assert_eq!(victims_over(&kernels, 3, &None), ["6.1"]);
        let running = Some("6.1".to_string());
        assert_eq!(victims_over(&kernels, 3, &running), ["6.2"]);
        assert_eq!(victims_over(&kernels, 1, &running), ["6.2", "6.3"]);
        assert_eq!(
            victims_over(&kernels, 4, &running),
            [] as [std::string::String; 0]
        );
    }

    /// A bootable kernel `version`, with an initramfs if `complete`.
    fn bootable(version: &str, complete: bool) -> KernelImage {
        KernelImage {
            version: version.to_string(),
            image: PathBuf::from("/boot/vmlinuz"),
            initrd: complete.then(|| PathBuf::from("/boot/initramfs.img")),
            modules: None
        }
    }

    #[test]
    fn a_kernel_known_to_boot_is_never_pruned() {
        let kernels = [bootable("6.1", true), bootable("6.2", true)];
        assert!(check_prunable("6.1", Some("6.1"), &kernels).is_err());
        assert!(check_prunable("6.1", Some("6.2"), &kernels).is_ok());
        // Started from elsewhere, or with a kernel that is gone: which of
        // these boots is unknown.
        assert!(check_prunable("6.1", Some("6.0"), &kernels).is_err());
        let broken = [bootable("6.1", true), bootable("6.2", false)];
        assert!(check_prunable("6.1", Some("6.2"), &broken).is_err());
        assert!(check_prunable("6.1", None, &broken).is_err());
        assert!(check_prunable("6.1", None, &kernels).is_ok());
    }

    #[test]
    fn pruning_takes_a_kept_kernel_out_of_the_menu() {
        let root = root_with_kernel("6.11.0");
        fs::create_dir_all(root.path().join("boot/loader/entries"))
            .expect("systemd-boot");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        upgrade(root.path(), "6.11.0", "6.12.0");
        settle_retained_kernels(root.path()).expect("settle");

        assert!(prune_kernel(root.path(), "6.12.0").is_err(), "installed");
        assert!(prune_kernel(root.path(), "6.10.0").is_err(), "unknown");
        prune_kernel(root.path(), "6.11.0").expect("prune");
        assert_eq!(retained_kernels(root.path()).len(), 0);
        let names = entry_names(root.path());
        assert_eq!(names, ["zoios-6.12.0.conf"]);
    }

    /// The copies may be what still starts when the menu does not.
    #[test]
    fn a_menu_that_does_not_start_is_not_copied() {
        let root = root_with_kernel("6.12.0");
        let entries = root.path().join("boot/loader/entries");
        fs::create_dir_all(&entries).expect("systemd-boot");
        let mut boot = BootSettings::default();
        assert_eq!(copy_checked_esp(root.path(), &boot), Vec::<String>::new());

        boot.bootloader = Some(crate::config::BootloaderConfig {
            boot_type: "systemd-boot".to_string(),
            esp_copies: vec!["/dev/null".to_string()],
            ..Default::default()
        });
        // It lists no kernel.
        let kept = |notes: &[String]| {
            notes.iter().any(|note| note.contains("stay as they are"))
        };
        let notes = copy_checked_esp(root.path(), &boot);
        assert!(kept(&notes), "{notes:?}");

        fs::write(
            entries.join("zoios-6.12.0.conf"),
            "title ZoiOS\nversion 6.12.0\nlinux /vmlinuz-6.12.0\n"
        )
        .expect("entry");
        let notes = copy_checked_esp(root.path(), &boot);
        assert!(!kept(&notes), "{notes:?}");
        // The copy was tried, without a mounted partition to copy.
        assert!(
            notes.iter().any(|note| note.contains("not mounted")),
            "{notes:?}"
        );
    }

    /// The names of the systemd-boot entries in `root`.
    fn entry_names(root: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(root.join("boot/loader/entries"))
                .expect("entries")
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name != "zoios-stop.conf")
                .collect();
        names.sort();
        names
    }

    #[test]
    fn the_menu_starts_the_copies_during_an_upgrade() {
        let root = root_with_kernel("6.11.0");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        let menu = menu_of_copies(root.path(), &[]).expect("menu");
        let only = menu.first().expect("one kernel");
        let copies = root.path().join(RETAINED_BOOT_DIR);
        assert!(only.image.starts_with(&copies), "{only:?}");
        assert!(
            only.initrd.as_ref().is_some_and(|i| i.starts_with(&copies)),
            "{only:?}"
        );
    }

    #[test]
    fn kernels_without_modules_are_not_offered() {
        // Rolled back from 6.13, which stays in /boot for the snapshot of
        // the replaced root.
        let root = root_with_kernel("6.12.1");
        let order = |version: &str| {
            let tree = root.path().join(MODULES_DIR).join(version);
            fs::create_dir_all(&tree).expect("tree");
            fs::write(tree.join("modules.order"), "").expect("modules");
        };
        let newer = root.path().join(RETAINED_BOOT_DIR).join("6.13.0");
        fs::create_dir_all(&newer).expect("dir");
        fs::write(newer.join("vmlinuz"), "k").expect("image");
        fs::write(newer.join("initramfs.img"), "i").expect("initramfs");
        let versions = || {
            menu_of_copies(root.path(), &[])
                .expect("menu")
                .into_iter()
                .map(|k| k.version)
                .collect::<Vec<_>>()
        };
        order("6.12.1");
        assert_eq!(versions(), ["6.12.1"]);
        order("6.13.0");
        assert_eq!(versions(), ["6.12.1", "6.13.0"]);
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let root = root_with_kernel("6.11.0");
        let mut kernel = discover_kernels(root.path())
            .expect("kernels")
            .pop()
            .expect("one");
        kernel.initrd = Some(root.path().join("boot/missing.img"));
        let dir = retained_boot_dir(root.path(), "6.11.0");
        let partial = root.path().join("boot/zoi-retained/6.11.0.zoi-new");
        assert!(copy_boot_files(&kernel, &partial, &dir).is_err());
        assert!(!dir.exists());
        // What it copied so far is no kernel, and the next copy removes it.
        assert_eq!(retained_kernels(root.path()).len(), 0);
        retain_current_kernels_in(root.path(), 3).expect("retain");
        assert!(!partial.exists());
        assert_eq!(retained_kernels(root.path()).len(), 1);
    }

    /// A program `name` in `root` that cannot run there.
    #[cfg(unix)]
    fn broken_program(root: &Path, name: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let path = root.join("usr/bin").join(name);
        fs::create_dir_all(root.join("usr/bin")).expect("dir");
        fs::write(&path, "#!/nonexistent\n").expect("program");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }

    /// A policy that signs with `key`, or needs a key it does not have.
    #[cfg(unix)]
    fn policy(sign: bool) -> crate::secure_boot::Policy {
        crate::secure_boot::Policy {
            state: crate::secure_boot::SecureBootState::Disabled,
            source: crate::secure_boot::KeySource::Sbctl,
            key: None,
            sign,
            enforced: sign,
            required: sign
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn damaged_files_of_a_kernel_are_found() {
        use crate::initramfs_scan::samples::{CAPABLE, archive};

        let root = temp_root();
        let root = root.path();
        let tree = root.join(MODULES_DIR).join("6.12.1");
        let boot = root.join(BOOT_DIR);
        fs::create_dir_all(tree.join("kernel")).expect("tree");
        fs::create_dir_all(&boot).expect("boot");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(tree.join("vmlinuz"), bz_image("6.12.1")).expect("image");
        let versions = installed_kernels(root).expect("kernels");
        assert_eq!(versions, ["6.12.1"]);
        let found = || {
            kernel_damage(root, &versions)
                .into_iter()
                .map(|damage| (damage.text, damage.initramfs))
                .collect::<Vec<_>>()
        };
        // Nothing of it is in `/boot`, and it was never indexed.
        assert_eq!(found().len(), 3, "{:?}", found());

        fs::write(tree.join("modules.dep"), "a.ko:").expect("index");
        fs::copy(tree.join("vmlinuz"), boot.join("vmlinuz-linux"))
            .expect("copy");
        let initrd = boot.join("initramfs-linux.img");
        let whole = archive(&CAPABLE);
        fs::write(&initrd, &whole).expect("initramfs");
        assert_eq!(found(), Vec::new());

        fs::write(&initrd, whole.get(..512).expect("longer")).expect("cut");
        let damaged = found();
        assert_eq!(damaged.len(), 1, "{damaged:?}");
        assert!(damaged.iter().all(|(text, initramfs)| {
            *initramfs && text.starts_with("/boot/initramfs-linux.img")
        }));
        // The one Zoi made is not read through.
        crate::unchanged::record(
            root,
            crate::unchanged::INITRAMFS,
            "6.12.1",
            Some("inputs"),
            &initrd
        );
        assert_eq!(found(), Vec::new());
    }

    #[test]
    #[cfg(unix)]
    fn a_kernel_without_its_initramfs_is_left_out_of_the_menu() {
        // `linux` was upgraded from 6.11 to 6.12, and dracut fails: the
        // initramfs in /boot is still 6.11's.
        let root = root_with_kernel("6.11.0");
        let boot = root.path().join(BOOT_DIR);
        retain_current_kernels_in(root.path(), 3).expect("retain");
        fs::remove_dir_all(root.path().join(MODULES_DIR).join("6.11.0"))
            .expect("old tree");
        fs::remove_file(boot.join("vmlinuz-6.11.0")).expect("old image");
        fs::remove_file(boot.join("initramfs-6.11.0.img")).expect("initramfs");
        let tree = root.path().join(MODULES_DIR).join("6.12.0");
        fs::create_dir_all(&tree).expect("tree");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(tree.join("vmlinuz"), "new").expect("shipped");
        fs::write(boot.join("vmlinuz-linux"), "old").expect("image");
        fs::write(boot.join("initramfs-linux.img"), "old").expect("initramfs");
        fs::create_dir_all(boot.join("loader/entries")).expect("menu");
        broken_program(root.path(), "dracut");

        let report = regenerate_with(
            root.path(),
            &BootSettings::default(),
            &policy(false),
            None
        )
        .expect("runs");
        assert!(
            report.errors.iter().any(|e| e.contains("6.12.0")),
            "{report:?}"
        );
        assert_eq!(report.boot_entries, ["6.11.0"]);
        assert_eq!(entry_names(root.path()), ["zoios-6.11.0.conf"]);
        // Neither file changed, and nothing half-written stays.
        for file in ["vmlinuz-linux", "initramfs-linux.img"] {
            assert_eq!(
                fs::read_to_string(boot.join(file)).expect("kept"),
                "old"
            );
        }
        assert!(!boot.join(".vmlinuz-linux.zoi-new").exists());
    }

    #[test]
    #[cfg(unix)]
    fn a_failed_image_build_keeps_the_images_there() {
        let root = root_with_kernel("6.11.0");
        let images = root.path().join("boot/EFI/Linux");
        fs::create_dir_all(&images).expect("images");
        fs::create_dir_all(root.path().join("boot/loader/entries"))
            .expect("menu");
        fs::write(images.join("zoios-6.10.0.efi"), "works").expect("image");
        broken_program(root.path(), "ukify");
        let boot = BootSettings {
            bootloader: Some(crate::config::BootloaderConfig {
                boot_type: "systemd-boot".to_string(),
                uki: true,
                ..Default::default()
            }),
            ..BootSettings::default()
        };
        let menu = all_bootable_kernels(root.path()).expect("kernels");
        let bootloader = crate::boot::detect_bootloader_in(
            root.path(),
            boot.bootloader.as_ref()
        )
        .expect("systemd-boot");
        let write = |signing: Option<&crate::secure_boot::SigningKey>| {
            let mut report = SyncReport::default();
            let written = write_menu(
                root.path(),
                bootloader.as_ref(),
                &menu,
                &boot,
                signing,
                false,
                &mut report
            );
            assert!(!report.errors.is_empty(), "{report:?}");
            assert!(images.join("zoios-6.10.0.efi").is_file());
            written
        };
        // With Secure Boot nothing else would start: the menu stays.
        let key = crate::secure_boot::SigningKey {
            key: "/k/db.key".into(),
            cert: "/k/db.pem".into()
        };
        assert!(!write(Some(&key)));
        assert_eq!(entry_names(root.path()), Vec::<String>::new());
        // Without, the kernel gets a usual entry.
        assert!(write(None));
        assert_eq!(entry_names(root.path()), ["zoios-6.11.0.conf"]);
    }

    #[test]
    #[cfg(unix)]
    fn without_a_key_or_settings_the_boot_files_stay() {
        let root = root_with_kernel("6.11.0");
        let images = root.path().join("boot/EFI/Linux");
        fs::create_dir_all(&images).expect("images");
        fs::create_dir_all(root.path().join("boot/loader/entries"))
            .expect("menu");
        let image = images.join("zoios-6.11.0.efi");
        fs::write(&image, "signed").expect("image");
        let unknown = BootSettings::unknown("broken");
        for (boot, policy) in [
            (&BootSettings::default(), policy(true)),
            (&unknown, policy(false))
        ] {
            let report = regenerate_with(root.path(), boot, &policy, None)
                .expect("runs");
            assert!(
                report.errors.iter().any(|e| e.contains("stay as they are")),
                "{report:?}"
            );
            assert_eq!(report.initramfs_rebuilt, Vec::<String>::new());
            assert_eq!(fs::read_to_string(&image).expect("kept"), "signed");
            assert_eq!(entry_names(root.path()), Vec::<String>::new());
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_signed_limine_menu_starts_copies_while_files_are_replaced() {
        let root = root_with_kernel("6.11.0");
        let config = root.path().join("boot/limine/limine.conf");
        fs::create_dir_all(config.parent().expect("parent")).expect("dir");
        fs::write(&config, "timeout: 5\n").expect("limine.conf");
        let keys = root.path().join("var/lib/sbctl/keys/db");
        fs::create_dir_all(&keys).expect("keys");
        fs::write(keys.join("db.key"), "key").expect("key");
        fs::write(keys.join("db.pem"), "certificate").expect("certificate");
        let boot = BootSettings::default();
        let read = || fs::read_to_string(&config).expect("limine.conf");

        protect_menu(root.path(), &boot, &[], None).expect("nothing to do");
        assert_eq!(read(), "timeout: 5\n");
        protect_menu(root.path(), &boot, &["6.11.0"], None).expect("menu");
        assert!(read().contains("zoi-retained/6.11.0/initramfs.img#"));

        // The menu written for the new file fails: this one still works.
        fs::write(root.path().join("boot/initramfs-6.11.0.img"), "new")
            .expect("rebuild");
        assert_eq!(
            crate::menu_check::problems(root.path(), &boot, true),
            Vec::new()
        );
    }

    /// A new initramfs is started first, and the one before stays in the menu
    /// until it has, also with one kernel.
    #[test]
    #[cfg(unix)]
    fn the_previous_initramfs_stays_until_the_new_one_started() {
        let dir = root_with_kernel("6.11.0");
        let root = dir.path();
        let config = root.join("boot/limine/limine.conf");
        fs::create_dir_all(config.parent().expect("parent")).expect("dir");
        fs::write(&config, "timeout: 5\n").expect("limine.conf");
        let boot = BootSettings::default();
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
        let initrd = root.join("boot/initramfs-6.11.0.img");
        let copy = root.join("boot/zoi-retained/6.11.0/initramfs.img");
        let judge = |running: &str, cmdline: &str, id: &str| {
            confirm_new_initramfs(root, running, cmdline, id)
                .expect("judged")
                .0
        };
        let write = || {
            let menu = all_bootable_kernels(root).expect("kernels");
            write_menu_of(root, &boot, &menu).expect("menu");
        };
        assert_eq!(judge("6.11.0", "quiet", "a"), NewInitramfs::None);
        let version = previous_to_keep(root, &["6.11.0"]);
        assert_eq!(version.as_deref(), Some("6.11.0"));
        assert_eq!(previous_to_keep(root, &[]), None);

        // While it is replaced, the menu only starts the copy.
        protect_menu(root, &boot, &["6.11.0"], version.as_deref())
            .expect("kept");
        let entry = "\n/ZoiOS 6.11.0 (previous initramfs)\n";
        assert!(read(&config).contains(entry), "{}", read(&config));
        assert!(!read(&config).contains("/initramfs-6.11.0.img"));
        fs::write(&initrd, "second").expect("rebuild");
        write();
        let menu = read(&config);
        let place = |part: &str| menu.find(part).expect("listed");
        assert!(place("/initramfs-6.11.0.img") < place(entry), "{menu}");
        assert_eq!(menu.matches(PREVIOUS_OPTION).count(), 1, "{menu}");

        // Replaced again before a start: the one that is known to work stays.
        protect_menu(root, &boot, &["6.11.0"], version.as_deref())
            .expect("kept");
        fs::write(&initrd, "third").expect("rebuild");
        write();
        assert_eq!(read(&copy), "initrd");
        prune_redundant_retention(root).expect("prune");
        assert_eq!(read(&copy), "initrd");

        let now = crate::limine::boot_id();
        assert_eq!(judge("6.11.0", "quiet", &now), NewInitramfs::Waiting);
        assert_eq!(judge("6.10.0", "quiet", "later"), NewInitramfs::Waiting);
        let option = format!("quiet {PREVIOUS_OPTION}");
        assert_eq!(
            judge("6.11.0", &option, "later"),
            NewInitramfs::PreviousStarted("6.11.0".to_string())
        );
        assert_eq!(read(&copy), "initrd");
        assert_eq!(
            judge("6.11.0", "quiet", "later"),
            NewInitramfs::Works("6.11.0".to_string())
        );
        let menu = read(&config);
        assert!(!menu.contains("previous"), "{menu}");
        assert!(menu.contains("/initramfs-6.11.0.img"), "{menu}");
        assert!(!copy.exists() && !root.join(PREVIOUS_FILE).exists());
        assert_eq!(read(&initrd), "third");
    }

    /// Pruning it frees the room at once, also of the only kernel.
    #[test]
    #[cfg(unix)]
    fn the_previous_initramfs_can_be_pruned() {
        let dir = root_with_kernel("6.11.0");
        let root = dir.path();
        let config = root.join("boot/limine/limine.conf");
        fs::create_dir_all(config.parent().expect("parent")).expect("dir");
        fs::write(&config, "").expect("limine.conf");
        let boot = BootSettings::default();
        protect_menu(root, &boot, &["6.11.0"], Some("6.11.0")).expect("kept");
        prune_kernel(root, "6.11.0").expect("pruned");
        let menu = fs::read_to_string(&config).expect("menu");
        assert!(menu.contains("/initramfs-6.11.0.img"), "{menu}");
        assert!(!menu.contains("zoi-retained"), "{menu}");
        assert_eq!(previous_initramfs(root), None);
        assert_eq!(retained_kernels(root).len(), 0);
    }

    #[test]
    fn entries_with_a_root_need_a_readable_configuration() {
        let root = temp_root();
        assert_eq!(configured_boot(root.path()).problem, None);
        let entries = root.path().join("boot/loader/entries");
        fs::create_dir_all(&entries).expect("entries");
        fs::write(
            entries.join("zoios-6.12.1.conf"),
            "linux /vmlinuz\noptions root=UUID=1 rw\n"
        )
        .expect("entry");
        assert!(configured_boot(root.path()).problem.is_some());
        assert!(menu_settings(root.path()).is_err());

        let lua = root.path().join("etc/zoi/system.lua");
        fs::create_dir_all(lua.parent().expect("parent")).expect("dir");
        fs::write(&lua, "system({ kernel_params = \"root=UUID=1\"")
            .expect("system.lua");
        let broken = configured_boot(root.path());
        assert!(broken.problem.is_some(), "{broken:?}");
        assert_eq!(broken.cmdline, "");
    }

    #[test]
    #[cfg(unix)]
    fn a_snapshots_initramfs_is_kept_until_the_snapshot_goes() {
        let root = root_with_kernel("6.11.0");
        let initrd = root.path().join("boot/initramfs-6.11.0.img");
        assert_eq!(snapshot_initramfs(root.path(), "6.11.0"), None);
        keep_snapshot_initramfs(root.path(), "6.11.0", &initrd);
        // A later one does not replace what the snapshot was taken with.
        fs::write(&initrd, "rebuilt").expect("rebuild");
        keep_snapshot_initramfs(root.path(), "6.11.0", &initrd);
        let kept =
            snapshot_initramfs(root.path(), "6.11.0").expect("kept copy");
        assert_eq!(fs::read_to_string(&kept).expect("read"), "initrd");

        let used = BTreeSet::from(["6.11.0".to_string()]);
        prune_snapshot_initramfs(root.path(), &used);
        assert!(kept.is_file());
        prune_snapshot_initramfs(root.path(), &BTreeSet::new());
        assert!(!kept.exists());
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

    /// The system whose `linux` package went from 7.3.10-parlex.4 back to
    /// 7.3.10-parlex.3, with an even older kernel kept, and the pipeline's
    /// steps before the menu done.
    fn downgraded_root() -> tempfile::TempDir {
        let root = temp_root();
        let boot = root.path().join(BOOT_DIR);
        fs::create_dir_all(&boot).expect("boot");
        let install = |version: &str| {
            let tree = root.path().join(MODULES_DIR).join(version);
            fs::create_dir_all(tree.join("kernel")).expect("tree");
            fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
            fs::write(tree.join("vmlinuz"), bz_image(version)).expect("image");
            fs::write(boot.join("initramfs-linux.img"), version)
                .expect("initramfs");
            update_kernel_files(
                root.path(),
                version,
                &InitramfsStep::Shipped,
                &BTreeSet::new()
            )
            .expect("image in /boot");
        };
        let mut installed: Option<&str> = None;
        for version in ["7.3.9-parlex.1", "7.3.10-parlex.4", "7.3.10-parlex.3"]
        {
            if let Some(old) = installed.replace(version) {
                retain_current_kernels_in(root.path(), 3).expect("retain");
                fs::remove_dir_all(root.path().join(MODULES_DIR).join(old))
                    .expect("the package's files go");
            }
            install(version);
            settle_retained_kernels(root.path()).expect("settle");
        }
        root
    }

    #[test]
    fn a_downgraded_kernel_is_what_the_menu_starts() {
        let root = downgraded_root();
        let image = root.path().join("boot/vmlinuz-linux");
        assert_eq!(
            crate::snapshot::image_version(&image).as_deref(),
            Some("7.3.10-parlex.3")
        );
        let menu = all_bootable_kernels(root.path()).expect("menu");
        let versions: Vec<&str> =
            menu.iter().map(|k| k.version.as_str()).collect();
        assert_eq!(
            versions,
            ["7.3.9-parlex.1", "7.3.10-parlex.4", "7.3.10-parlex.3"]
        );
        let default = menu.last().expect("a kernel");
        assert_eq!(default.image, image);
        // The newer one has its own files.
        assert!(menu.iter().rev().skip(1).all(|kernel| {
            kernel
                .image
                .starts_with(root.path().join(RETAINED_BOOT_DIR))
                && has_modules(root.path(), &kernel.version)
        }));
        let status = kernel_status(root.path()).expect("status");
        assert_eq!(
            status.iter().map(|k| k.installed).collect::<Vec<_>>(),
            [true, false, false]
        );

        // The next update keeps both, and starts the installed one until its
        // own kernel is there.
        retain_current_kernels_in(root.path(), 3).expect("retain");
        let during = menu_of_copies(root.path(), &[]).expect("menu");
        assert_eq!(
            during.last().map(|k| k.version.as_str()),
            Some("7.3.10-parlex.3")
        );
    }

    /// Every bootloader starts the kernel that was gone back to, and has the
    /// newer one next.
    #[test]
    fn every_menu_starts_a_downgraded_kernel() {
        use crate::boot::{BootloaderManager, Limine, SystemdBoot};

        let root = downgraded_root();
        let menu = all_bootable_kernels(root.path()).expect("menu");
        let entries = boot_entries(&menu, "quiet").expect("entries");
        let order = ["7.3.10-parlex.3", "7.3.10-parlex.4", "7.3.9-parlex.1"];

        let config = root.path().join("boot/limine.conf");
        let limine = Limine::new(&config, None).with_root(root.path());
        limine.install_entries(&entries).expect("limine.conf");
        let listed: Vec<String> = crate::boot::read_limine_entries(&config)
            .into_iter()
            .map(|entry| entry.version)
            .collect();
        assert_eq!(listed, order);

        // systemd-boot sorts by these keys, then the newest version first.
        let dir = root.path().join("boot/loader/entries");
        let keys = || {
            order.map(|version| {
                fs::read_to_string(dir.join(format!("zoios-{version}.conf")))
                    .expect("entry")
                    .lines()
                    .find_map(|l| l.strip_prefix("sort-key ").map(String::from))
                    .expect("a key")
            })
        };
        let systemd = SystemdBoot::new(&dir).with_root(root.path());
        systemd.install_entries(&entries).expect("entries");
        assert_eq!(keys(), ["zoios", "zoios-1", "zoios-5"]);
        // GRUB's script lists them in that order too.
        let out = Command::new("sh")
            .arg("-c")
            .arg(
                crate::boot::grub_script()
                    .replace("/boot/loader/entries", &dir.to_string_lossy())
            )
            .output()
            .expect("sh runs");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let places: Vec<Option<usize>> = order
            .iter()
            .map(|version| text.find(&format!("'zoios-{version}'")))
            .collect();
        assert!(places.iter().all(Option::is_some), "{text}");
        assert!(places.is_sorted(), "{text}");

        // An update later, everything is as usual again.
        let usual: Vec<_> = entries
            .iter()
            .filter(|entry| entry.version != "7.3.10-parlex.3")
            .cloned()
            .collect();
        systemd.install_entries(&usual).expect("entries");
        let entry = dir.join("zoios-7.3.9-parlex.1.conf");
        let text = fs::read_to_string(entry).expect("entry");
        assert!(text.contains("sort-key zoios-1\n"), "{text}");
    }

    /// No package owns `depmod`'s files, so they outlive the upgrade, and a
    /// `depmod` meanwhile finds no modules there.
    #[test]
    fn a_restored_tree_has_the_index_of_its_modules() {
        let root = root_with_kernel("6.11.0");
        let tree = root.path().join(MODULES_DIR).join("6.11.0");
        fs::write(tree.join("modules.dep"), "kernel.ko:").expect("index");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        upgrade(root.path(), "6.11.0", "6.12.0");
        fs::create_dir_all(&tree).expect("what is left of the tree");
        fs::write(tree.join("modules.dep"), "").expect("an empty index");

        settle_retained_kernels(root.path()).expect("settle");
        assert!(tree.join("kernel.ko").is_file(), "modules restored");
        assert_eq!(
            fs::read_to_string(tree.join("modules.dep")).expect("index"),
            "kernel.ko:"
        );
    }

    #[test]
    fn a_kept_kernel_has_its_modules_at_every_moment() {
        let root = root_with_kernel("6.11.0");
        let tree = root.path().join(MODULES_DIR).join("6.11.0");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        retain_current_kernels_in(root.path(), 3).expect("retain");
        assert!(
            root.path()
                .join(RETENTION_DIR)
                .join("6.11.0/modules")
                .is_dir()
        );

        // The upgrade leaves the modules (`zoi-install`'s `stale_files`), and
        // power goes while they are replaced by the staged ones: the next
        // start goes on.
        for file in ["vmlinuz-6.11.0", "initramfs-6.11.0.img"] {
            fs::remove_file(root.path().join(BOOT_DIR).join(file))
                .expect("the old package's");
        }
        fs::remove_file(tree.join("pkgbase")).expect("the old package's");
        fs::write(tree.join(RETAINED_MARKER), "").expect("marker");
        let settled = settle_retained_kernels(root.path()).expect("settle");
        assert_eq!(settled, ["6.11.0"]);
        assert!(tree.join("kernel.ko").is_file());
        assert!(is_restored_tree(&tree));
    }

    #[test]
    fn a_kernel_is_not_updated_without_a_menu_for_it() {
        let root = root_with_kernel("6.11.0");
        let check = || {
            let boot = configured_boot(root.path());
            check_menu_can_be_written(root.path(), &boot)
        };
        let lua = root.path().join("etc/zoi/system.lua");
        fs::create_dir_all(lua.parent().expect("parent")).expect("dir");
        fs::write(&lua, "system({ kernel_params = ").expect("system.lua");
        // As in a container, which nothing boots.
        check().expect("no bootloader");
        fs::create_dir_all(root.path().join("boot/loader/entries"))
            .expect("systemd-boot");
        let error = check().expect_err("a broken system.lua");
        assert!(error.to_string().contains("Nothing was changed"), "{error}");
        fs::write(&lua, "system({})").expect("system.lua");
        check().expect("readable");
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
    fn a_shipped_image_is_not_taken_from_a_restored_tree() {
        let root = temp_root();
        let tree = root.path().join(MODULES_DIR).join("6.18.1-1");
        fs::create_dir_all(&tree).expect("tree");
        fs::write(tree.join("pkgbase"), "linux\n").expect("pkgbase");
        fs::write(tree.join("vmlinuz"), "new kernel").expect("image");
        assert_eq!(
            shipped_image(root.path(), "6.18.1-1"),
            Some(tree.join("vmlinuz"))
        );
        assert!(
            installed_image(root.path(), "6.18.1-1")
                .ends_with("boot/vmlinuz-linux")
        );
        fs::write(tree.join(RETAINED_MARKER), "").expect("marker");
        assert_eq!(shipped_image(root.path(), "6.18.1-1"), None);
    }

    #[test]
    fn retained_kernels_are_read_from_boot() {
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
    fn the_fallbacks_last_good_version_stays_until_a_good_start() {
        let root = root_with_kernel("7.3.0");
        let root = root.path();
        let install = |version: &str, pkgbase: &str| {
            let tree = root.join(MODULES_DIR).join(version);
            fs::create_dir_all(&tree).expect("tree");
            fs::write(tree.join("pkgbase"), pkgbase).expect("pkgbase");
            for file in [
                format!("vmlinuz-{version}"),
                format!("initramfs-{version}.img")
            ] {
                fs::write(root.join(BOOT_DIR).join(file), "k").expect("file");
            }
        };
        install("7.3.0", "linux");
        install("6.18.1", "linux-lts");
        fs::create_dir_all(root.join("boot/loader/entries")).expect("menu");
        let config = crate::config::BootloaderConfig {
            fallback: Some("@core/linux/lts".to_string()),
            ..Default::default()
        };
        crate::steps::record_settings(root, Some(&config)).expect("settings");
        let kept = || -> Vec<String> {
            retained_kernels(root)
                .into_iter()
                .map(|k| k.version)
                .collect()
        };
        // Two updates of both kernels, without a good start in between.
        for (old, new) in [("1", "2"), ("2", "3")] {
            retain_current_kernels_in(root, 2).expect("retain");
            let (lts, linux) = (format!("6.18.{new}"), format!("7.3.{new}"));
            upgrade(root, &format!("6.18.{old}"), &lts);
            install(&lts, "linux-lts");
            let old = if old == "1" { "0" } else { old };
            upgrade(root, &format!("7.3.{old}"), &linux);
            install(&linux, "linux");
            settle_retained_kernels(root).expect("settle");
        }
        assert_eq!(kept(), ["6.18.1", "7.3.2"]);

        // A kernel from before says nothing about the new ones.
        settle_fallback(root, "7.3.2").expect("old");
        assert_eq!(kept(), ["6.18.1", "7.3.2"]);
        settle_fallback(root, "7.3.3").expect("new");
        assert_eq!(kept(), ["7.3.2"]);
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
}
