//! Kernel modules built on this machine with DKMS.
//!
//! A package such as `nouveau-dkms` installs the source of a module in
//! `/usr/src/<name>-<version>` with a `dkms.conf`. The kernel pipeline
//! ([`crate::kernel::regenerate_all_in`]) has `dkms` build it for every
//! installed kernel, with that kernel's headers, before the initramfs is
//! made.
//!
//! - A new version is built before the old one is removed, which is put back
//!   when the new one cannot be installed: a failure leaves the module that
//!   works.
//! - The modules go into `updates/dkms` of the kernel's module tree, which
//!   `depmod` prefers. `dkms` moves the kernel's own module of the same name
//!   away; it is put back, as it is a file of the kernel's package and what is
//!   left when the built one goes.
//! - Zoi removes modules itself: `dkms` needs their source for that, which is
//!   gone when a package was removed or replaced.
//! - Kernels kept from earlier updates are left as they were when they last
//!   started.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use blake2::{Blake2b512, Digest as _};
use colored::Colorize;

use crate::kernel::MODULES_DIR;
use crate::secure_boot::SigningKey;

/// Where packages install module sources, relative to the system root.
const SOURCE_DIR: &str = "usr/src";

/// Where `dkms` keeps what it built, relative to the system root.
const TREE: &str = "var/lib/dkms";

/// Where the built modules go in a kernel's module tree.
const ADDON_DIR: &str = "updates/dkms";

/// The file beside a built module with the hash of what it was built from.
const INPUTS_FILE: &str = ".zoi-inputs";

/// `dkms`'s directory of the kernel's own modules it moved away.
const ORIGINALS: &str = "original_module";

/// Where the installed version is kept while another one replaces it,
/// relative to the system root.
const SET_ASIDE: &str = "var/lib/zoi/dkms-before";

/// What `dkms` exits with when a module is not meant for a kernel.
const NOT_FOR_KERNEL: i32 = 77;

/// The option of a kernel that accepts modules signed with a key from the
/// firmware's `db`. Linux itself does not.
const TRUSTS_FIRMWARE_KEYS: &str = "CONFIG_MODULE_SIG_PLATFORM_KEYRING=y";

/// The options of a kernel that under Secure Boot refuses modules without a
/// signature it trusts, whatever its command line says.
const LOCKED_BY_FIRMWARE: [&str; 2] =
    [crate::security::LOCKS_ITSELF, "CONFIG_IMA_ARCH_POLICY=y"];

/// Runs `dkms` with an action, a module and a kernel version, and returns
/// its exit code.
type Runner<'a> = &'a mut dyn FnMut(&str, &Source, &str) -> Result<Option<i32>>;

/// What [`sync`] did.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// The kernels whose module trees changed: they need `depmod`.
    pub(crate) changed: BTreeSet<String>,
    /// What was built, in words.
    pub(crate) built: Vec<String>,
    /// What went wrong. No kernel stops starting for it.
    pub(crate) warnings: Vec<String>
}

/// The source of a module.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    /// Its name (`PACKAGE_NAME`).
    name: String,
    /// Its version.
    version: String,
    /// Its directory (a host path).
    dir: PathBuf,
    /// The modules it needs built first.
    depends: Vec<String>,
    /// It is built for new kernels by itself (`AUTOINSTALL`).
    automatic: bool
}

/// A module `dkms` built for a kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Built {
    /// The module's name.
    name: String,
    /// Its version.
    version: String,
    /// The kernel it is for.
    kernel: String,
    /// The architecture it is for.
    arch: String,
    /// The directory of the build (a host path).
    dir: PathBuf,
    /// It is the version installed for that kernel.
    active: bool
}

/// Whether a transaction that changed `files` changed the source of a
/// module, or `dkms` or its settings.
pub(crate) fn transaction_touched(files: &[String]) -> bool {
    files.iter().any(|file| {
        (file.contains("/usr/src/") && file.ends_with("/dkms.conf"))
            || file.ends_with("/usr/bin/dkms")
            || file.ends_with("/usr/sbin/dkms")
            || file.contains("/etc/dkms/")
    })
}

/// Builds the DKMS modules of the system under `root` for its `kernels`
/// where they are missing or out of date, and removes those whose package is
/// gone. They are signed with `key`.
///
/// `cmdline` is the kernel command line and `secure_boot` whether the system
/// starts under Secure Boot: under lockdown Linux only loads modules signed
/// with a key it trusts itself, so there a module it would refuse is left
/// out, rather than used in place of the kernel's own.
pub(crate) fn sync(
    root: &Path,
    kernels: &[String],
    cmdline: &str,
    secure_boot: bool,
    key: Option<&SigningKey>
) -> Outcome {
    if !root.join(TREE).is_dir() && sources(root).is_empty() {
        return Outcome::default();
    }
    let available = crate::kernel::has_binary(root, "dkms");
    sync_with(
        root,
        kernels,
        cmdline,
        secure_boot,
        key,
        available,
        &mut |action, source, kernel| {
            let mut command = dkms_command(action, source, kernel, key);
            crate::kernel::exit_code_in_root(root, &mut command)
        }
    )
}

/// The `dkms` command doing `action` with `source` for `kernel`.
///
/// Its directories are given, so a setting in `/etc/dkms` does not move them.
/// The key is only a default: one set in `/etc/dkms` is used instead.
/// `try_sign_modules` as dkms takes a service's own mounts for a chroot,
/// where it does not sign.
fn dkms_command(
    action: &str,
    source: &Source,
    kernel: &str,
    key: Option<&SigningKey>
) -> Command {
    let mut command = Command::new("dkms");
    command
        .arg(action)
        .args(["-m", &source.name, "-v", &source.version, "-k"])
        .arg(format!("{kernel}/{}", std::env::consts::ARCH))
        .args(["--sourcetree", "/usr/src"])
        .args(["--dkmstree", "/var/lib/dkms"])
        .args(["--installtree", "/usr/lib/modules"])
        .args(["--no-depmod", "--force"])
        .env("ADDON_MODULES_DIR", ADDON_DIR);
    if let Some(key) = key {
        command
            .env("try_sign_modules", "true")
            .env("mok_signing_key", &key.key)
            .env("mok_certificate", &key.cert);
    }
    command
}

/// [`sync`], with `run` as `dkms`, which is installed if `available`.
fn sync_with(
    root: &Path,
    kernels: &[String],
    cmdline: &str,
    secure_boot: bool,
    key: Option<&SigningKey>,
    available: bool,
    run: Runner<'_>
) -> Outcome {
    let mut outcome = Outcome::default();
    let sources = sources(root);
    let by_cmdline = locks_modules(cmdline);
    let by_firmware = |kernel: &str| {
        secure_boot
            && LOCKED_BY_FIRMWARE
                .iter()
                .any(|option| crate::kernel::has_option(root, kernel, option))
    };
    let is_locked_out = |kernel: &str| {
        (by_cmdline || by_firmware(kernel))
            && !trusts_modules(root, kernel, key)
    };

    // --- What goes ---
    for built in all_built(root) {
        let has_kernel = kernels.contains(&built.kernel)
            && crate::kernel::kernel_image_of(root, &built.kernel).is_some();
        let kept = is_kept(root, &built.kernel);
        let source_gone = !sources.iter().any(|s| s.name == built.name)
            && !version_dir(root, &built).join("source").is_dir();
        let refused = is_locked_out(&built.kernel);
        if source_gone || refused || !(has_kernel || kept) {
            remove(root, &built, &mut outcome);
        }
    }

    // --- What is built ---
    let disabled = root.join("etc/dkms/no-autoinstall").exists();
    let wanted: Vec<&Source> = sources
        .iter()
        .filter(|source| source.automatic && !disabled)
        .collect();
    let mut without_dkms = BTreeSet::new();
    for kernel in kernels {
        if wanted.is_empty()
            || is_kept(root, kernel)
            || crate::kernel::kernel_image_of(root, kernel).is_none()
        {
            continue;
        }
        if is_locked_out(kernel) {
            let names = names(&wanted);
            outcome.warnings.push(if by_firmware(kernel) {
                format!(
                    "Secure Boot is on, so kernel {kernel} only loads modules \
                     signed with a key it trusts, which this machine's is \
                     not: {names} is not used with it. To use it, take a \
                     kernel that accepts the machine's key \
                     ({TRUSTS_FIRMWARE_KEYS}, as @core/linux has since \
                     7.3.10.parlex.2), or turn Secure Boot off in the \
                     firmware's settings"
                )
            } else {
                format!(
                    "kernel {kernel} runs locked down (lockdown= or \
                     module.sig_enforce on its command line) and only loads \
                     modules signed with a key built into it, so {names} is \
                     not used with it. To use it, set lockdown = \"off\" in \
                     security({{...}}) in system.lua"
                )
            });
            continue;
        }
        let outdated: Vec<(&Source, Option<String>)> = wanted
            .iter()
            .map(|source| (*source, inputs(root, kernel, source, key).ok()))
            .filter(|(source, inputs)| {
                !is_current(root, kernel, source, inputs.as_deref())
            })
            .collect();
        if outdated.is_empty() {
            continue;
        }
        if !available {
            without_dkms.extend(outdated.iter().map(|(s, _)| s.name.clone()));
            continue;
        }
        if !root
            .join(MODULES_DIR)
            .join(kernel)
            .join("build/include")
            .exists()
        {
            let sources: Vec<&Source> =
                outdated.iter().map(|(source, _)| *source).collect();
            outcome.warnings.push(format!(
                "{} could not be built for kernel {kernel}, which has no \
                 headers: install its headers package (@core/linux:headers \
                 for @core/linux). {}",
                names(&sources),
                left_with(root, kernel, &sources)
            ));
            continue;
        }
        for (source, inputs) in &outdated {
            build(root, kernel, source, inputs.as_deref(), run, &mut outcome);
        }
    }
    if !without_dkms.is_empty() {
        let names: Vec<String> = without_dkms.into_iter().collect();
        outcome.warnings.push(format!(
            "{} could not be built: dkms is not installed",
            names.join(", ")
        ));
    }
    prune_tree(root);
    outcome
}

/// Builds `source` for `kernel` and installs it, in place of the one there.
fn build(
    root: &Path,
    kernel: &str,
    source: &Source,
    inputs: Option<&str>,
    run: Runner<'_>,
    outcome: &mut Outcome
) {
    println!(
        "{} Building {} {} for kernel {kernel}...",
        "::".bold().blue(),
        source.name,
        source.version
    );
    let same_kernel: Vec<Built> = all_built(root)
        .into_iter()
        .filter(|b| b.name == source.name && b.kernel == kernel)
        .collect();
    // dkms does not build a version again that it has. It is out of date, so
    // it may not fit the kernel: the kernel's own is better.
    for built in same_kernel.iter().filter(|b| b.version == source.version) {
        remove(root, built, outcome);
    }
    let failed = |what: &str| {
        let log = PathBuf::from("/")
            .join(TREE)
            .join(format!("{}/{}/build/make.log", source.name, source.version));
        format!(
            "{} {} could not be built for kernel {kernel} ({what}). {} The \
             log is {}; 'sudo zoi system boot regenerate' tries again",
            source.name,
            source.version,
            left_with(root, kernel, &[source]),
            log.display()
        )
    };
    match run("build", source, kernel) {
        Ok(Some(0)) => {}
        Ok(Some(NOT_FOR_KERNEL)) => {
            println!(
                "{} {} is not meant for kernel {kernel}",
                "::".dimmed(),
                source.name
            );
            return;
        }
        Ok(code) => {
            let what = match code {
                Some(code) => format!("dkms exited with {code}"),
                None => "dkms was stopped".to_string()
            };
            outcome.warnings.push(failed(&what));
            return;
        }
        Err(e) => {
            outcome.warnings.push(failed(&format!("{e:#}")));
            return;
        }
    }
    let there = || {
        all_built(root).into_iter().find(|b| {
            b.name == source.name
                && b.version == source.version
                && b.kernel == kernel
        })
    };
    let active = same_kernel
        .iter()
        .find(|b| b.active && b.version != source.version);
    let before = match active.map(|b| SetAside::new(root, b)).transpose() {
        Ok(before) => before,
        Err(e) => {
            if let Some(built) = there() {
                remove(root, &built, outcome);
            }
            outcome.warnings.push(failed(&format!("{e:#}")));
            return;
        }
    };
    // The new one is there: the old one goes, or dkms looks for its source.
    for built in same_kernel.iter().filter(|b| b.version != source.version) {
        remove(root, built, outcome);
    }
    outcome.changed.insert(kernel.to_string());
    let installed = run("install", source, kernel);
    let originals = put_back_originals(root, &source.name, kernel, false);
    let built = there();
    let problem = match (&installed, &originals, &built) {
        (Ok(Some(0)), Ok(()), Some(built)) if is_installed(root, built) => {
            // Without a record it is built again the next time.
            if let Some(inputs) = inputs {
                let _ = fs::write(built.dir.join(INPUTS_FILE), inputs);
            }
            outcome.built.push(format!(
                "{} {} for kernel {kernel}",
                source.name, source.version
            ));
            return;
        }
        (Err(e), ..) | (_, Err(e), _) => format!("{e:#}"),
        _ => "dkms install failed".to_string()
    };
    // Half of a module's files are worse than none.
    if let Some(built) = &built {
        remove(root, built, outcome);
    }
    if let Some(before) = &before
        && let Err(e) = before.put_back()
    {
        outcome.warnings.push(format!(
            "the version of {} before could not be put back: {e:#}",
            source.name
        ));
    }
    outcome.warnings.push(failed(&problem));
}

/// An installed version, kept until the one replacing it works. It is
/// deleted when this is dropped.
struct SetAside {
    /// Where it is.
    dir: PathBuf,
    /// Its directories and files, and where they are in `dir`.
    items: Vec<(PathBuf, PathBuf)>,
    /// The link that says which version is installed, and its target.
    link: (PathBuf, PathBuf)
}

impl SetAside {
    /// Links (or copies) the installed `built`, its modules in the kernel's
    /// tree and those of the kernel `dkms` moved away for it.
    ///
    /// # Errors
    ///
    /// Returns an error if that fails: nothing should replace it then.
    fn new(root: &Path, built: &Built) -> Result<Self> {
        let module = root.join(TREE).join(&built.name);
        let link =
            module.join(format!("kernel-{}-{}", built.kernel, built.arch));
        let mut from = vec![
            built.dir.clone(),
            module.join(ORIGINALS).join(&built.kernel),
        ];
        for file in module_files(built) {
            from.extend(installed_copies(root, built, &file));
        }
        let failed =
            || format!("Failed to keep {} {}", built.name, built.version);
        let target = fs::read_link(&link).with_context(failed)?;
        let dir = root.join(SET_ASIDE);
        // What an interrupted run left.
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).with_context(failed)?;
        let mut kept = Self {
            dir,
            items: Vec::new(),
            link: (link, target)
        };
        for (index, path) in from.into_iter().enumerate() {
            let copy = kept.dir.join(index.to_string());
            if path.is_dir() {
                crate::kernel::link_tree(&path, &copy)
            } else if path.is_file() {
                fs::hard_link(&path, &copy)
                    .or_else(|_| fs::copy(&path, &copy).map(|_| ()))
            } else {
                continue;
            }
            .with_context(failed)?;
            kept.items.push((path, copy));
        }
        Ok(kept)
    }

    /// Puts all of it back.
    ///
    /// # Errors
    ///
    /// Returns an error if something cannot be; the link is made last, so it
    /// does not count as installed then.
    fn put_back(&self) -> Result<()> {
        for (path, copy) in &self.items {
            let failed = || format!("Failed to restore {}", path.display());
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir).with_context(failed)?;
            }
            if copy.is_dir() {
                if path.is_dir() {
                    fs::remove_dir_all(path).with_context(failed)?;
                }
                crate::kernel::link_tree(copy, path).with_context(failed)?;
            } else {
                // Not ending in `.ko*`, which depmod would take for a module.
                let partial = path.with_extension("zoi-new");
                let _ = fs::remove_file(&partial);
                fs::hard_link(copy, &partial)
                    .or_else(|_| fs::copy(copy, &partial).map(|_| ()))
                    .with_context(failed)?;
                crate::kernel::place_file(&partial, path)?;
            }
        }
        let (link, target) = &self.link;
        let _ = fs::remove_file(link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link)
            .with_context(|| format!("Failed to restore {}", link.display()))?;
        #[cfg(not(unix))]
        let _ = target;
        Ok(())
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// What `kernel` has in place of the modules of `sources`, in words.
fn left_with(root: &Path, kernel: &str, sources: &[&Source]) -> String {
    let older = all_built(root).into_iter().any(|built| {
        built.active
            && built.kernel == kernel
            && sources.iter().any(|source| source.name == built.name)
    });
    if older {
        "The version built before stays in use.".to_string()
    } else {
        "This kernel starts without it, with its own modules.".to_string()
    }
}

/// The names of `sources`, for a message.
fn names(sources: &[&Source]) -> String {
    let names: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
    names.join(", ")
}

/// Whether `kernel` is one kept from an earlier update.
fn is_kept(root: &Path, kernel: &str) -> bool {
    crate::kernel::is_restored_tree(&root.join(MODULES_DIR).join(kernel))
}

/// Whether a kernel started with `cmdline` refuses modules without a
/// signature it trusts.
fn locks_modules(cmdline: &str) -> bool {
    let lockdown = cmdline
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("lockdown="))
        .next_back();
    matches!(lockdown, Some("integrity" | "confidentiality"))
        || cmdline.split_whitespace().any(|word| {
            word == "module.sig_enforce" || word == "module.sig_enforce=1"
        })
}

/// Whether `kernel` accepts the modules built here: signed with `key`, when
/// it takes the firmware's keys, or with one set in `/etc/dkms`, whose owner
/// has seen to it that the kernel trusts it.
fn trusts_modules(root: &Path, kernel: &str, key: Option<&SigningKey>) -> bool {
    let has_line = |path: &Path, wanted: &dyn Fn(&str) -> bool| {
        fs::read_to_string(path)
            .is_ok_and(|text| text.lines().any(|line| wanted(line.trim())))
    };
    let own_key = |line: &str| line.starts_with("mok_signing_key=");
    let settings = root.join("etc/dkms");
    let own = has_line(&settings.join("framework.conf"), &own_key)
        || fs::read_dir(settings.join("framework.conf.d"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|file| has_line(&file.path(), &own_key));
    own || (key.is_some()
        && crate::kernel::has_option(root, kernel, TRUSTS_FIRMWARE_KEYS))
}

/// The module sources of the system under `root`, the newest version of
/// each, one that others need before those.
fn sources(root: &Path) -> Vec<Source> {
    let mut found: Vec<Source> = Vec::new();
    for entry in fs::read_dir(root.join(SOURCE_DIR))
        .into_iter()
        .flatten()
        .flatten()
    {
        let dir = entry.path();
        let Ok(text) = fs::read_to_string(dir.join("dkms.conf")) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(source) = parse_source(&name, dir, &text) else {
            continue;
        };
        match found.iter_mut().find(|s| s.name == source.name) {
            Some(other) => {
                if crate::kernel::compare_kernel_versions(
                    &source.version,
                    &other.version
                )
                .is_gt()
                {
                    *other = source;
                }
            }
            None => found.push(source)
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));

    let mut ordered: Vec<Source> = Vec::new();
    while !found.is_empty() {
        // With a circle there is no right order: any will do.
        let next = found
            .iter()
            .position(|source| {
                !source
                    .depends
                    .iter()
                    .any(|d| found.iter().any(|s| s.name == *d))
            })
            .unwrap_or(0);
        ordered.push(found.remove(next));
    }
    ordered
}

/// The source in the directory `dir` named `dir_name`, with `text` as its
/// `dkms.conf`. dkms finds it by that name, `<name>-<version>`.
fn parse_source(dir_name: &str, dir: PathBuf, text: &str) -> Option<Source> {
    // A name or version may be made with other variables of the shell.
    let named = directives(text, "PACKAGE_NAME")
        .pop()
        .filter(|name| !name.contains('$'))
        .and_then(|name| {
            let version = dir_name.strip_prefix(&name)?.strip_prefix('-')?;
            Some((name.clone(), version.to_string()))
        });
    let (name, version) = named.or_else(|| {
        dir_name
            .rsplit_once('-')
            .map(|(name, version)| (name.to_string(), version.to_string()))
    })?;
    if name.is_empty() || version.is_empty() {
        return None;
    }
    Some(Source {
        name,
        version,
        dir,
        depends: directives(text, "BUILD_DEPENDS"),
        automatic: directives(text, "AUTOINSTALL")
            .pop()
            .is_some_and(|value| !value.eq_ignore_ascii_case("no"))
    })
}

/// The values the `dkms.conf` `text` gives `key`, or its elements
/// (`key[0]=`), without empty ones.
fn directives(text: &str, key: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix(key)?;
            let (index, value) = rest.split_once('=')?;
            let element = index.starts_with('[') && index.ends_with(']');
            if !index.is_empty() && !element {
                return None;
            }
            let value = value.trim();
            let value = match value.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    value.split(quote).nth(1).unwrap_or_default()
                }
                _ => value.split_whitespace().next().unwrap_or_default()
            };
            (!value.is_empty()).then(|| value.to_string())
        })
        .collect()
}

/// The names of the directories in `dir` (not links to one).
fn directories(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Every module `dkms` has built in the system under `root`.
fn all_built(root: &Path) -> Vec<Built> {
    let tree = root.join(TREE);
    let mut all = Vec::new();
    for name in directories(&tree) {
        let module = tree.join(&name);
        for version in directories(&module) {
            if version == ORIGINALS {
                continue;
            }
            for kernel in directories(&module.join(&version)) {
                let builds = module.join(&version).join(&kernel);
                for arch in directories(&builds) {
                    let dir = builds.join(&arch);
                    if !dir.join("module").is_dir() {
                        continue;
                    }
                    let link = module.join(format!("kernel-{kernel}-{arch}"));
                    let target = Path::new(&version).join(&kernel).join(&arch);
                    all.push(Built {
                        active: fs::read_link(link)
                            .is_ok_and(|to| to.ends_with(target)),
                        name: name.clone(),
                        version: version.clone(),
                        kernel: kernel.clone(),
                        arch,
                        dir
                    });
                }
            }
        }
    }
    all
}

/// The directory (a host path) of the version `built` is of.
fn version_dir(root: &Path, built: &Built) -> PathBuf {
    root.join(TREE).join(&built.name).join(&built.version)
}

/// The kernel modules of `built`, as built.
fn module_files(built: &Built) -> Vec<PathBuf> {
    fs::read_dir(built.dir.join("module"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains(".ko"))
        })
        .collect()
}

/// The copies of the module `file` of `built` in its kernel's module tree.
/// One of the same name with other content is not one: the kernel's own.
fn installed_copies(root: &Path, built: &Built, file: &Path) -> Vec<PathBuf> {
    let Some(name) = file.file_name() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let tree = root.join(MODULES_DIR).join(&built.kernel);
    let _ = files_under(&tree, &mut found);
    found.retain(|path| {
        path.file_name() == Some(name)
            && crate::kernel::same_content(path, file)
    });
    found
}

/// Whether all modules of `built` are installed.
fn is_installed(root: &Path, built: &Built) -> bool {
    let files = module_files(built);
    built.active
        && !files.is_empty()
        && files
            .iter()
            .all(|file| !installed_copies(root, built, file).is_empty())
}

/// Whether `source` is installed for `kernel`, built from `inputs`.
fn is_current(
    root: &Path,
    kernel: &str,
    source: &Source,
    inputs: Option<&str>
) -> bool {
    let Some(inputs) = inputs else { return false };
    all_built(root).iter().any(|built| {
        built.name == source.name
            && built.version == source.version
            && built.kernel == kernel
            && fs::read_to_string(built.dir.join(INPUTS_FILE))
                .is_ok_and(|built_from| built_from == inputs)
            && is_installed(root, built)
    })
}

/// Removes `built` from its kernel, puts back the module it replaced, and
/// deletes the build. A step that fails leaves the record of it, so it is
/// done the next time.
fn remove(root: &Path, built: &Built, outcome: &mut Outcome) {
    let removed = (|| -> Result<()> {
        if built.active {
            for file in module_files(built) {
                for copy in installed_copies(root, built, &file) {
                    fs::remove_file(&copy).with_context(|| {
                        format!("Failed to remove {}", copy.display())
                    })?;
                }
            }
            outcome.changed.insert(built.kernel.clone());
            put_back_originals(root, &built.name, &built.kernel, true)?;
            // Only when they are empty.
            let tree = root.join(MODULES_DIR).join(&built.kernel);
            let _ = fs::remove_dir(tree.join(ADDON_DIR));
            let _ = fs::remove_dir(tree.join("updates"));
            let link = root
                .join(TREE)
                .join(&built.name)
                .join(format!("kernel-{}-{}", built.kernel, built.arch));
            fs::remove_file(&link).with_context(|| {
                format!("Failed to remove {}", link.display())
            })?;
        }
        fs::remove_dir_all(&built.dir).with_context(|| {
            format!("Failed to remove {}", built.dir.display())
        })?;
        if let Some(kernel) = built.dir.parent() {
            let _ = fs::remove_dir(kernel);
        }
        Ok(())
    })();
    match removed {
        Ok(()) => println!(
            "{} Removed {} {} from kernel {}",
            "::".dimmed(),
            built.name,
            built.version,
            built.kernel
        ),
        Err(e) => outcome.warnings.push(format!(
            "{} {} could not be removed from kernel {}: {e:#}",
            built.name, built.version, built.kernel
        ))
    }
}

/// Copies the kernel's own modules that `dkms` moved away for the module
/// `name` back to where they were in the tree of `kernel`, where there is
/// none now. With `forget` its copies are deleted then.
fn put_back_originals(
    root: &Path,
    name: &str,
    kernel: &str,
    forget: bool
) -> Result<()> {
    let store = root.join(TREE).join(name).join(ORIGINALS).join(kernel);
    let tree = root.join(MODULES_DIR).join(kernel);
    if !store.is_dir() {
        return Ok(());
    }
    // A tree the kernel package has left gets nothing back.
    if crate::kernel::kernel_image_of(root, kernel).is_some()
        || is_kept(root, kernel)
    {
        let mut files = Vec::new();
        files_under(&store, &mut files)
            .with_context(|| format!("Failed to read {}", store.display()))?;
        for origin in &files {
            let is_origin = origin.extension().is_some_and(|e| e == "origin");
            // `<module>.origin` holds the path of `<module>`.
            let module = origin.with_extension("");
            if !is_origin || !module.is_file() {
                continue;
            }
            let text = fs::read_to_string(origin).with_context(|| {
                format!("Failed to read {}", origin.display())
            })?;
            let Some(inside) = path_in_tree(&text, kernel) else {
                continue;
            };
            let target = tree.join(inside);
            if target.symlink_metadata().is_ok() {
                continue;
            }
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            // Not ending in `.ko*`, which depmod would take for a module.
            let partial = target.with_extension("zoi-new");
            fs::copy(&module, &partial).with_context(|| {
                format!("Failed to restore {}", target.display())
            })?;
            crate::kernel::place_file(&partial, &target)?;
        }
    }
    if forget {
        fs::remove_dir_all(&store)
            .with_context(|| format!("Failed to remove {}", store.display()))?;
        if let Some(all) = store.parent() {
            let _ = fs::remove_dir(all);
        }
    }
    Ok(())
}

/// The path inside the module tree of `kernel` that `text` (the content of
/// an `.origin` file) names, `None` when it is another place.
fn path_in_tree(text: &str, kernel: &str) -> Option<PathBuf> {
    let path = text.lines().next()?;
    let inside = path
        .split_once("lib/modules/")?
        .1
        .strip_prefix(kernel)?
        .strip_prefix('/')?;
    let inside = PathBuf::from(inside);
    inside
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then_some(inside)
}

/// Deletes the versions in `dkms`'s tree without a source or a build.
fn prune_tree(root: &Path) {
    let tree = root.join(TREE);
    let built = all_built(root);
    for name in directories(&tree) {
        let module = tree.join(&name);
        for version in directories(&module) {
            let dir = module.join(&version);
            let in_use = version == ORIGINALS
                || dir.join("source").is_dir()
                || built.iter().any(|b| b.name == name && b.version == version);
            // Only a version `dkms` added: others are not known.
            if !in_use && dir.join("source").symlink_metadata().is_ok() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        let _ = fs::remove_dir(&module);
    }
}

/// Adds the files under `dir` (and links, which are not followed) to
/// `files`, but not those of a kernel's headers.
fn files_under(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            let headers = path.join("Module.symvers").is_file();
            if !headers {
                files_under(&path, files)?;
            }
        } else {
            files.push(path);
        }
    }
    Ok(())
}

/// The hash of everything `source` is built from for `kernel` and signed
/// with: a kernel, its headers, a source or a certificate that changed
/// without a new version builds it again.
fn inputs(
    root: &Path,
    kernel: &str,
    source: &Source,
    key: Option<&SigningKey>
) -> io::Result<String> {
    let mut hasher = Blake2b512::new();
    let mut files = Vec::new();
    files_under(&source.dir, &mut files)?;
    let settings = root.join("etc/dkms");
    if settings.is_dir() {
        files_under(&settings, &mut files)?;
    }
    files.sort();
    files.extend(crate::kernel::kernel_image_of(root, kernel));
    let headers = root.join(MODULES_DIR).join(kernel).join("build");
    for name in ["Module.symvers", ".config"] {
        let file = headers.join(name);
        if file.is_file() {
            files.push(file);
        }
    }
    if let Some(key) = key {
        files.push(root.join(key.cert.strip_prefix("/").unwrap_or(&key.cert)));
    }
    for path in files {
        let name = path.to_string_lossy();
        hasher.update(name.as_bytes());
        hasher.update([0]);
        if path.is_symlink() {
            let target = fs::read_link(&path)?;
            hasher.update(target.to_string_lossy().as_bytes());
        } else {
            let mut content = Vec::new();
            fs::File::open(&path)?.read_to_end(&mut content)?;
            hasher.update(content.len().to_le_bytes());
            hasher.update(&content);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// Writes `text` to `path` in `root`, with its directories.
    fn put(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// The text of `path` in `root`.
    fn read(root: &Path, path: &str) -> Option<String> {
        fs::read_to_string(root.join(path)).ok()
    }

    /// Where the kernel `K` has its own nouveau.
    const OWN: &str =
        "usr/lib/modules/K/kernel/drivers/gpu/drm/nouveau/nouveau.ko.zst";

    /// Where the one built here goes.
    const ADDED: &str = "usr/lib/modules/K/updates/dkms/nouveau.ko.zst";

    /// A system with kernel `K`, its headers and version `version` of
    /// nouveau-dkms.
    fn system(version: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("tempdir");
        put(root.path(), "usr/lib/modules/K/vmlinuz", "kernel");
        put(root.path(), "usr/lib/modules/K/build/include/x.h", "");
        put(root.path(), OWN, "own");
        add_source(root.path(), version);
        root
    }

    /// Installs the source of nouveau-dkms `version`.
    fn add_source(root: &Path, version: &str) {
        let conf = [
            "PACKAGE_NAME=\"nouveau-dkms\"".to_string(),
            format!("PACKAGE_VERSION=\"{version}\""),
            "BUILT_MODULE_NAME[0]=\"nouveau\"".to_string(),
            "AUTOINSTALL=\"yes\"".to_string()
        ]
        .join("\n");
        put(
            root,
            &format!("usr/src/nouveau-dkms-{version}/dkms.conf"),
            &conf
        );
    }

    /// What `dkms` does to the files of `root`.
    fn dkms(root: &Path, action: &str, source: &Source, kernel: &str) {
        let arch = std::env::consts::ARCH;
        let module = root.join(TREE).join(&source.name);
        let target = format!("{}/{kernel}/{arch}", source.version);
        if action == "build" {
            let version = module.join(&source.version);
            fs::create_dir_all(&version).expect("mkdir");
            let _ = symlink(&source.dir, version.join("source"));
            let built = module.join(&target).join("module");
            fs::create_dir_all(&built).expect("mkdir");
            fs::write(built.join("nouveau.ko.zst"), &source.version)
                .expect("module");
            return;
        }
        let store = format!(
            "var/lib/dkms/{}/{ORIGINALS}/{kernel}/{arch}/nouveau.ko.zst",
            source.name
        );
        if let Some(own) = read(root, OWN) {
            put(root, &store, &own);
            put(root, &format!("{store}.origin"), &format!("/{OWN}\n"));
            fs::remove_file(root.join(OWN)).expect("moved");
        }
        put(root, ADDED, &source.version);
        symlink(&target, module.join(format!("kernel-{kernel}-{arch}")))
            .expect("link");
    }

    /// Runs [`sync_with`] for kernel `K`, with builds failing when `fail`.
    /// Returns what it did and the actions `dkms` was run with.
    fn run(root: &Path, cmdline: &str, fail: bool) -> (Outcome, Vec<String>) {
        run_with(root, cmdline, false, None, fail)
    }

    /// [`run`], under Secure Boot or not and with the machine's `key`.
    fn run_with(
        root: &Path,
        cmdline: &str,
        secure_boot: bool,
        key: Option<&SigningKey>,
        fail: bool
    ) -> (Outcome, Vec<String>) {
        let mut ran = Vec::new();
        let outcome = sync_with(
            root,
            &["K".to_string()],
            cmdline,
            secure_boot,
            key,
            true,
            &mut |action, source, kernel| {
                ran.push(format!("{action} {}", source.version));
                if fail {
                    return Ok(Some(10));
                }
                dkms(root, action, source, kernel);
                Ok(Some(0))
            }
        );
        (outcome, ran)
    }

    #[test]
    fn a_module_is_built_once_and_the_kernels_own_stays() {
        let root = system("3.1.1");
        let (outcome, ran) = run(root.path(), "", false);
        assert_eq!(ran, ["build 3.1.1", "install 3.1.1"], "{outcome:?}");
        assert!(outcome.warnings.is_empty(), "{outcome:?}");
        assert!(outcome.changed.contains("K"));
        assert_eq!(read(root.path(), ADDED).as_deref(), Some("3.1.1"));
        assert_eq!(read(root.path(), OWN).as_deref(), Some("own"));

        let (outcome, ran) = run(root.path(), "", false);
        assert!(ran.is_empty() && outcome.changed.is_empty(), "{ran:?}");

        // The same versions, from another build of the kernel or package.
        put(root.path(), "usr/lib/modules/K/vmlinuz", "kernel 2");
        assert_eq!(run(root.path(), "", false).1.len(), 2);
        put(root.path(), "usr/src/nouveau-dkms-3.1.1/a.c", "fix");
        assert_eq!(run(root.path(), "", false).1.len(), 2);
        // Another program removed the module.
        fs::remove_file(root.path().join(ADDED)).expect("remove");
        assert_eq!(run(root.path(), "", false).1.len(), 2);
    }

    #[test]
    fn a_failed_build_leaves_what_worked() {
        let root = system("3.1.1");
        let (outcome, ran) = run(root.path(), "", true);
        assert_eq!(ran, ["build 3.1.1"]);
        assert_eq!(outcome.warnings.len(), 1, "{outcome:?}");
        assert_eq!(read(root.path(), OWN).as_deref(), Some("own"));
        assert_eq!(read(root.path(), ADDED), None);

        // An update whose build fails keeps the version before.
        run(root.path(), "", false);
        let old = root.path().join("usr/src/nouveau-dkms-3.1.1");
        fs::remove_dir_all(old).expect("old source");
        add_source(root.path(), "3.1.2");
        let (outcome, _) = run(root.path(), "", true);
        assert!(
            outcome.warnings.iter().any(|w| w.contains("stays in use")),
            "{outcome:?}"
        );
        assert_eq!(read(root.path(), ADDED).as_deref(), Some("3.1.1"));

        // Once it builds, it replaces that one, which leaves nothing.
        let (outcome, _) = run(root.path(), "", false);
        assert!(outcome.warnings.is_empty(), "{outcome:?}");
        assert_eq!(read(root.path(), ADDED).as_deref(), Some("3.1.2"));
        assert_eq!(read(root.path(), OWN).as_deref(), Some("own"));
        let old = root.path().join("var/lib/dkms/nouveau-dkms/3.1.1");
        assert!(old.symlink_metadata().is_err());
    }

    #[test]
    fn a_failed_install_puts_the_version_before_back() {
        // It fails before it does something, or half way.
        for half in [false, true] {
            let root = system("3.1.1");
            let root = root.path();
            run(root, "", false);
            fs::remove_dir_all(root.join("usr/src")).expect("old source");
            add_source(root, "3.1.2");
            let try_it = |fails: bool| {
                sync_with(
                    root,
                    &["K".to_string()],
                    "",
                    false,
                    None,
                    true,
                    &mut |action, source, kernel| {
                        let fails = fails && action == "install";
                        if !fails || half {
                            dkms(root, action, source, kernel);
                        }
                        Ok(Some(if fails { 6 } else { 0 }))
                    }
                )
            };
            let outcome = try_it(true);
            assert!(
                outcome.warnings.iter().any(|w| w.contains("stays in use")),
                "{outcome:?}"
            );
            assert!(outcome.changed.contains("K"), "it needs depmod");
            assert_eq!(read(root, ADDED).as_deref(), Some("3.1.1"));
            assert_eq!(read(root, OWN).as_deref(), Some("own"));
            let built = all_built(root);
            assert_eq!(built.len(), 1, "{built:?}");
            assert!(
                built
                    .iter()
                    .all(|b| { b.version == "3.1.1" && is_installed(root, b) })
            );
            assert!(!root.join(SET_ASIDE).exists());

            // The next one works, and what it replaced goes for good.
            let outcome = try_it(false);
            assert!(outcome.warnings.is_empty(), "{outcome:?}");
            assert_eq!(read(root, ADDED).as_deref(), Some("3.1.2"));
            assert_eq!(all_built(root).len(), 1);
            fs::remove_dir_all(root.join("usr/src")).expect("source");
            run(root, "", false);
            assert_eq!(read(root, OWN).as_deref(), Some("own"));
            assert_eq!(directories(&root.join(TREE)), Vec::<String>::new());
        }
    }

    #[test]
    fn a_removed_package_leaves_nothing_behind() {
        let root = system("3.1.1");
        run(root.path(), "", false);
        // The kernel's own is missing, as after a crash.
        fs::remove_file(root.path().join(OWN)).expect("remove");
        fs::remove_dir_all(root.path().join("usr/src")).expect("source");
        let (outcome, ran) = run(root.path(), "", false);
        assert!(ran.is_empty() && outcome.warnings.is_empty(), "{outcome:?}");
        assert!(outcome.changed.contains("K"));
        assert_eq!(read(root.path(), OWN).as_deref(), Some("own"));
        assert!(!root.path().join("usr/lib/modules/K/updates").exists());
        assert_eq!(directories(&root.path().join(TREE)), Vec::<String>::new());
    }

    #[test]
    fn a_kept_kernel_is_not_changed_by_an_update() {
        let root = system("3.1.1");
        run(root.path(), "", false);
        fs::remove_file(root.path().join("usr/lib/modules/K/vmlinuz"))
            .expect("package gone");
        put(root.path(), "usr/lib/modules/K/.zoi-retained", "");
        fs::remove_dir_all(root.path().join("usr/src")).expect("source");
        add_source(root.path(), "3.1.2");
        let (outcome, ran) = run(root.path(), "", false);
        assert!(ran.is_empty() && outcome.changed.is_empty(), "{outcome:?}");
        assert_eq!(read(root.path(), ADDED).as_deref(), Some("3.1.1"));
        // Without the package it goes from there, too.
        fs::remove_dir_all(root.path().join("usr/src")).expect("source");
        run(root.path(), "", false);
        assert_eq!(read(root.path(), ADDED), None);
        assert_eq!(read(root.path(), OWN).as_deref(), Some("own"));
    }

    #[test]
    fn a_locked_kernel_keeps_its_own_module() {
        let root = system("3.1.1");
        run(root.path(), "", false);
        let (outcome, ran) = run(root.path(), "lockdown=integrity", false);
        assert_eq!(ran, Vec::<String>::new());
        assert_eq!(outcome.warnings.len(), 1, "{outcome:?}");
        assert_eq!(read(root.path(), ADDED), None);
        // A key of the owner's, which the kernel was made to trust.
        put(
            root.path(),
            "etc/dkms/framework.conf",
            "mok_signing_key=/k\n"
        );
        let (_, ran) = run(root.path(), "lockdown=integrity", false);
        assert_eq!(ran.len(), 2);

        assert!(!locks_modules("quiet lockdown=integrity lockdown=none"));
        assert!(locks_modules("module.sig_enforce=1"));
    }

    #[test]
    fn under_secure_boot_only_the_kernels_configuration_counts() {
        let key = SigningKey {
            key: PathBuf::from("/k"),
            cert: PathBuf::from("/c")
        };
        let built = ["build 3.1.1", "install 3.1.1"];
        for locks in LOCKED_BY_FIRMWARE {
            let root = system("3.1.1");
            let root = root.path();
            let config = "usr/lib/modules/K/config";
            put(root, config, &format!("{locks}\n"));
            // It locks itself down, and does not take the machine's key.
            let (outcome, ran) = run_with(root, "", true, Some(&key), false);
            assert_eq!(ran, Vec::<String>::new());
            assert!(
                outcome.warnings.iter().any(|w| w.contains("firmware")),
                "{outcome:?}"
            );
            // Without Secure Boot any module loads.
            let (outcome, ran) = run_with(root, "", false, Some(&key), false);
            assert_eq!(ran, built);
            assert!(outcome.warnings.is_empty(), "{outcome:?}");
            // It goes when Secure Boot is turned on...
            run_with(root, "", true, Some(&key), false);
            assert_eq!(read(root, ADDED), None);
            // ...unless the kernel takes the machine's key.
            put(root, config, &format!("{locks}\n{TRUSTS_FIRMWARE_KEYS}\n"));
            let (outcome, ran) = run_with(root, "", true, Some(&key), false);
            assert_eq!(ran, built);
            assert!(outcome.warnings.is_empty(), "{outcome:?}");
            // Not signed at all it is refused all the same.
            run_with(root, "", true, None, false);
            assert_eq!(read(root, ADDED), None);
        }
    }

    #[test]
    fn missing_headers_are_told() {
        let root = system("3.1.1");
        fs::remove_dir_all(root.path().join("usr/lib/modules/K/build"))
            .expect("headers");
        let (outcome, ran) = run(root.path(), "", false);
        assert_eq!(ran, Vec::<String>::new());
        assert!(
            outcome.warnings.iter().any(|w| w.contains("headers")),
            "{outcome:?}"
        );
    }

    #[test]
    fn sources_are_read_and_ordered() {
        let root = tempfile::tempdir().expect("tempdir");
        put(
            root.path(),
            "usr/src/a-1/dkms.conf",
            "PACKAGE_NAME=a\nBUILD_DEPENDS[0]=\"b\"\nAUTOINSTALL=yes\n"
        );
        put(root.path(), "usr/src/b-1.9/dkms.conf", "PACKAGE_NAME='b'\n");
        put(
            root.path(),
            "usr/src/b-1.10/dkms.conf",
            "PACKAGE_NAME='b'\n"
        );
        put(
            root.path(),
            "usr/src/c-d-2/dkms.conf",
            "PACKAGE_NAME=\"$x\" # c\n"
        );
        put(root.path(), "usr/src/linux/Makefile", "");
        let found: Vec<(String, String, bool)> = sources(root.path())
            .into_iter()
            .map(|s| (s.name, s.version, s.automatic))
            .collect();
        let expected =
            [("b", "1.10", false), ("a", "1", true), ("c-d", "2", false)]
                .map(|(n, v, a)| (n.to_string(), v.to_string(), a));
        assert_eq!(found, expected);
    }

    #[test]
    fn originals_only_go_into_their_tree() {
        let inside = |text: &str| path_in_tree(text, "K");
        assert_eq!(
            inside("/usr/lib/modules/K/kernel/a.ko\n"),
            Some(PathBuf::from("kernel/a.ko"))
        );
        assert_eq!(inside("/lib/modules/K/a.ko"), Some("a.ko".into()));
        assert_eq!(inside("/usr/lib/modules/K/../J/a.ko"), None);
        assert_eq!(inside("/usr/lib/modules/K2/a.ko"), None);
        assert_eq!(inside("/etc/passwd"), None);
    }
}
