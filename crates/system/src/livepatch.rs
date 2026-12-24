//! Kernel live patches: fixing the running kernel without a reboot.
//!
//! A live patch is a kernel module that redirects the functions a fix changes
//! to their fixed versions. It only fits the exact kernel build it was made
//! for, and two builds can share a version (`uname -r`), so a package of live
//! patches keeps them by the kernel's build ID:
//!
//! ```text
//! /usr/lib/livepatch/<build ID>/livepatch.json
//! /usr/lib/livepatch/<build ID>/<module>.ko.zst
//! ```
//!
//! Zoi loads the running kernel's after a transaction that changed them, and
//! `zoi system livepatch load --boot` does at every boot. A live patch holds
//! every fix of the earlier ones for its kernel and replaces them, so one is
//! active at a time.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use colored::Colorize;
use serde::{Deserialize, Serialize};

/// Where packages put live patches, relative to the system root.
pub const PATCHES_DIR: &str = "usr/lib/livepatch";

/// The description of a kernel build's live patch, in its directory.
const DESCRIPTION: &str = "livepatch.json";

/// The file that keeps live patches off (`zoi system livepatch disable`),
/// relative to the system root.
const DISABLED_MARKER: &str = "var/lib/zoi/livepatch-disabled";

/// How often to look whether every task runs the patched functions.
const POLL: Duration = Duration::from_millis(500);

/// How many times to look before leaving the kernel to finish by itself.
const POLLS: u32 = 120;

/// A problem a live patch fixes, or one it cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fix {
    /// Its identifier, such as a CVE.
    pub id: String,
    /// What it is about, in a few words.
    #[serde(default)]
    pub summary: String
}

/// What a package says about the live patch for one kernel build
/// (`livepatch.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// The kernel's version, as `uname -r` prints it.
    pub kernel: String,
    /// The live patch module, as the kernel names it. Absent when nothing
    /// can be patched and [`Self::needs_reboot`] says why.
    #[serde(default)]
    pub module: Option<String>,
    /// What the live patch fixes.
    #[serde(default)]
    pub fixes: Vec<Fix>,
    /// What only a newer kernel fixes.
    #[serde(default)]
    pub needs_reboot: Vec<Fix>
}

/// A live patch the kernel holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The module's name.
    pub module: String,
    /// Whether its functions are used.
    pub enabled: bool,
    /// Whether some tasks still run the previous functions.
    pub transition: bool
}

/// The state of live patching on the running system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Whether the running kernel supports live patches.
    pub supported: bool,
    /// The running kernel's version.
    pub kernel: String,
    /// The running kernel's build ID.
    pub build_id: Option<String>,
    /// Whether `disable` keeps live patches off.
    pub disabled: bool,
    /// The installed live patch for this kernel build.
    pub available: Option<Description>,
    /// What the kernel has loaded.
    pub loaded: Vec<Loaded>
}

impl Status {
    /// Whether the installed live patch is the one in use.
    #[must_use]
    pub fn active(&self) -> bool {
        let module = self.available.as_ref().and_then(|d| d.module.as_ref());
        module.is_some_and(|module| {
            self.loaded.iter().any(|l| l.enabled && &l.module == module)
        })
    }
}

/// What [`load`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No live patch is installed for the running kernel build.
    NothingInstalled,
    /// The installed description has fixes, but none can be live patched.
    OnlyReboot(Description),
    /// Live patches are turned off.
    Disabled,
    /// The live patch was already in use.
    AlreadyActive(Description),
    /// The live patch was loaded. `finished` is false while some tasks still
    /// run the previous functions; the kernel moves them over by itself.
    Loaded {
        /// The live patch.
        patch: Description,
        /// Whether every task uses it.
        finished: bool
    }
}

/// The build ID in `notes`, the ELF notes of a kernel
/// (`/sys/kernel/notes`), in hexadecimal.
#[must_use]
pub fn build_id_of(notes: &[u8]) -> Option<String> {
    /// The type of the note holding a build ID (`NT_GNU_BUILD_ID`).
    const BUILD_ID_NOTE: u32 = 3;
    let word = |at: usize| -> Option<u32> {
        let bytes = notes.get(at..at.checked_add(4)?)?;
        Some(u32::from_ne_bytes(bytes.try_into().ok()?))
    };
    let mut at = 0_usize;
    loop {
        let name_size = usize::try_from(word(at)?).ok()?;
        let desc_size = usize::try_from(word(at.checked_add(4)?)?).ok()?;
        let kind = word(at.checked_add(8)?)?;
        let name = at.checked_add(12)?;
        let desc = name.checked_add(name_size.checked_next_multiple_of(4)?)?;
        if kind == BUILD_ID_NOTE
            && notes.get(name..name.checked_add(name_size)?)? == b"GNU\0"
        {
            let id = notes.get(desc..desc.checked_add(desc_size)?)?;
            let mut hex = String::with_capacity(id.len() * 2);
            for byte in id {
                let _ = write!(hex, "{byte:02x}");
            }
            return Some(hex);
        }
        at = desc.checked_add(desc_size.checked_next_multiple_of(4)?)?;
    }
}

/// The text of `path` without the line end, or `None` if it cannot be read.
fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// The live patches the kernel of `root` holds, sorted by name.
fn loaded_patches(root: &Path) -> Vec<Loaded> {
    let flag = |dir: &Path, name: &str| {
        read_trimmed(&dir.join(name)).as_deref() == Some("1")
    };
    let mut loaded: Vec<Loaded> =
        fs::read_dir(root.join("sys/kernel/livepatch"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| Loaded {
                module: entry.file_name().to_string_lossy().into_owned(),
                enabled: flag(&entry.path(), "enabled"),
                transition: flag(&entry.path(), "transition")
            })
            .collect();
    loaded.sort_by(|a, b| a.module.cmp(&b.module));
    loaded
}

/// Reads the live patching state of the running system, whose files are
/// under `root`.
///
/// # Errors
///
/// Returns an error if the running kernel's version cannot be read, or the
/// installed live patch's description is invalid or for another kernel.
pub fn status(root: &Path) -> Result<Status> {
    let kernel = read_trimmed(&root.join("proc/sys/kernel/osrelease"))
        .context("Cannot read the running kernel's version")?;
    let build_id = fs::read(root.join("sys/kernel/notes"))
        .ok()
        .and_then(|notes| build_id_of(&notes));
    let available = match &build_id {
        Some(id) => describe(root, id, &kernel)?,
        None => None
    };
    Ok(Status {
        supported: root.join("sys/kernel/livepatch").is_dir(),
        kernel,
        build_id,
        disabled: root.join(DISABLED_MARKER).exists(),
        available,
        loaded: loaded_patches(root)
    })
}

/// The installed description for the kernel build `build_id`, whose version
/// must be `kernel`.
fn describe(
    root: &Path,
    build_id: &str,
    kernel: &str
) -> Result<Option<Description>> {
    let path = root.join(PATCHES_DIR).join(build_id).join(DESCRIPTION);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    let description: Description = serde_json::from_str(&text)
        .with_context(|| format!("{} is invalid", path.display()))?;
    if description.kernel != kernel {
        bail!(
            "{} is for kernel {}, but {kernel} is running: not loading it",
            path.display(),
            description.kernel
        );
    }
    if let Some(module) = &description.module
        && (module.is_empty()
            || !module
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        bail!("{} names an invalid module '{module}'", path.display());
    }
    Ok(Some(description))
}

/// Runs `program` with `args`, returning what it printed as the error when it
/// fails.
fn run_tool(program: &str, args: &[&std::ffi::OsStr]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Cannot run {program}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(anyhow!(
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

/// Waits until no live patch is switching tasks over. Returns false if some
/// still are after a minute (a task sleeping in a patched function delays
/// it).
fn wait_for_transition(root: &Path) -> bool {
    for _ in 0..POLLS {
        if !loaded_patches(root).iter().any(|l| l.transition) {
            return true;
        }
        std::thread::sleep(POLL);
    }
    false
}

/// Removes the modules of `before` that the kernel no longer uses as live
/// patches. One still in use stays: the kernel refuses to remove it, and it
/// does nothing.
fn remove_unused(root: &Path, before: &[Loaded]) {
    let now = loaded_patches(root);
    for old in before {
        if !now.iter().any(|l| l.module == old.module)
            && root.join("sys/module").join(&old.module).exists()
        {
            let _ = run_tool("rmmod", &[old.module.as_ref()]);
        }
    }
}

/// Loads the live patch installed for the running kernel build and waits for
/// it to take over. With `respect_disabled`, does nothing after
/// `zoi system livepatch disable`; otherwise turns live patches on again.
///
/// # Errors
///
/// Returns an error if the live patch is for another kernel, or the kernel
/// refuses it (its signature, under Secure Boot).
pub fn load(root: &Path, respect_disabled: bool) -> Result<Outcome> {
    let status = status(root)?;
    if status.disabled {
        if respect_disabled {
            return Ok(Outcome::Disabled);
        }
        fs::remove_file(root.join(DISABLED_MARKER))
            .context("Cannot turn live patches on again")?;
    }
    let active = status.active();
    let (Some(patch), Some(id)) = (status.available, status.build_id) else {
        return Ok(Outcome::NothingInstalled);
    };
    let Some(module) = patch.module.clone() else {
        return Ok(Outcome::OnlyReboot(patch));
    };
    if active {
        return Ok(Outcome::AlreadyActive(patch));
    }
    if !status.supported {
        bail!("The running kernel was built without live patching");
    }
    // The kernel does not enable a patch again: a module left from before
    // has to go first.
    if root.join("sys/module").join(&module).exists() {
        run_tool("rmmod", &[module.as_ref()])?;
    }
    let file = module_file(root, &id, &module)?;
    run_tool("insmod", &[file.as_os_str()])?;
    let finished = wait_for_transition(root);
    if finished {
        remove_unused(root, &status.loaded);
    }
    Ok(Outcome::Loaded { patch, finished })
}

/// The file of the live patch `module` for the kernel build `build_id`.
fn module_file(root: &Path, build_id: &str, module: &str) -> Result<PathBuf> {
    let dir = root.join(PATCHES_DIR).join(build_id);
    ["ko.zst", "ko.xz", "ko"]
        .iter()
        .map(|extension| dir.join(format!("{module}.{extension}")))
        .find(|path| path.is_file())
        .ok_or_else(|| anyhow!("{} has no module {module}", dir.display()))
}

/// Turns the loaded live patches off, and keeps them off at the next boots
/// and updates until [`load`] is asked for. Returns the modules turned off.
///
/// # Errors
///
/// Returns an error if the marker cannot be written, or the kernel refuses to
/// turn a live patch off.
pub fn disable(root: &Path) -> Result<Vec<String>> {
    let marker = root.join(DISABLED_MARKER);
    if let Some(dir) = marker.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("Cannot create {}", dir.display()))?;
    }
    fs::write(&marker, "")
        .with_context(|| format!("Cannot write {}", marker.display()))?;
    let before = loaded_patches(root);
    let mut turned_off = Vec::new();
    for patch in before.iter().filter(|l| l.enabled) {
        let switch = root
            .join("sys/kernel/livepatch")
            .join(&patch.module)
            .join("enabled");
        fs::write(&switch, "0")
            .with_context(|| format!("Cannot turn {} off", patch.module))?;
        turned_off.push(patch.module.clone());
    }
    if wait_for_transition(root) {
        remove_unused(root, &before);
    }
    Ok(turned_off)
}

/// Whether a transaction that changed `modified_files` changed live patches.
#[must_use]
pub fn transaction_touched_livepatches(modified_files: &[String]) -> bool {
    modified_files
        .iter()
        .any(|f| f.contains(&format!("/{PATCHES_DIR}/")))
}

/// The identifiers of `fixes`, separated by commas.
fn ids(fixes: &[Fix]) -> String {
    fixes
        .iter()
        .map(|f| f.id.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

impl Outcome {
    /// What to tell the user, or nothing when there is nothing new.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        let reboot = |patch: &Description| {
            if patch.needs_reboot.is_empty() {
                String::new()
            } else {
                format!(" Reboot to also fix {}.", ids(&patch.needs_reboot))
            }
        };
        match self {
            Self::NothingInstalled
            | Self::Disabled
            | Self::AlreadyActive(_) => None,
            Self::OnlyReboot(patch) if patch.needs_reboot.is_empty() => None,
            Self::OnlyReboot(patch) => Some(format!(
                "Reboot recommended: only a newer kernel fixes {}.",
                ids(&patch.needs_reboot)
            )),
            Self::Loaded { patch, finished } => {
                let state = if *finished {
                    "Patched the running kernel"
                } else {
                    "Patching the running kernel, once its busy tasks allow it"
                };
                Some(format!(
                    "{state}: {}.{}",
                    ids(&patch.fixes),
                    reboot(patch)
                ))
            }
        }
    }

    /// Prints [`Self::message`].
    pub fn print(&self) {
        if let Some(message) = self.message() {
            println!("{} {message}", "::".bold().blue());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ELF note as the kernel lays it out.
    fn note(name: &[u8], kind: u32, desc: &[u8]) -> Vec<u8> {
        let size = |bytes: &[u8]| {
            u32::try_from(bytes.len()).expect("small").to_ne_bytes()
        };
        let mut out = Vec::new();
        out.extend(size(name));
        out.extend(size(desc));
        out.extend(kind.to_ne_bytes());
        for part in [name, desc] {
            out.extend(part);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out
    }

    /// A root with the running kernel `7.3.10-parlex.1` of build ID `abcd`.
    fn running_system() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("temp dir");
        let write = |path: &str, data: &[u8]| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, data).expect("write");
        };
        write("proc/sys/kernel/osrelease", b"7.3.10-parlex.1\n");
        write("sys/kernel/notes", &note(b"GNU\0", 3, &[0xab, 0xcd]));
        fs::create_dir_all(root.path().join("sys/kernel/livepatch"))
            .expect("dir");
        root
    }

    /// Installs `description` for the build `abcd` under `root`.
    fn install(root: &Path, description: &str) {
        let dir = root.join(PATCHES_DIR).join("abcd");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join(DESCRIPTION), description).expect("write");
    }

    #[test]
    fn the_build_id_is_found_after_other_notes() {
        let mut notes = note(b"Linux\0", 0, &[1, 2, 3]);
        notes.extend(note(b"Xen\0", 3, &[9]));
        notes.extend(note(b"GNU\0", 3, &[0x0f, 0xa0, 0x33]));
        assert_eq!(build_id_of(&notes).as_deref(), Some("0fa033"));
        assert_eq!(build_id_of(&note(b"Linux\0", 0, &[1])), None);
        // Cut short, or sizes past the end.
        assert_eq!(
            build_id_of(notes.get(..notes.len() - 4).expect("cut")),
            None
        );
        assert_eq!(build_id_of(&[0xff; 24]), None);
    }

    #[test]
    fn a_kernel_without_a_live_patch_loads_nothing() {
        let root = running_system();
        let status = status(root.path()).expect("status");
        assert_eq!(status.build_id.as_deref(), Some("abcd"));
        assert!(status.supported && status.available.is_none());
        assert_eq!(
            load(root.path(), true).expect("load"),
            Outcome::NothingInstalled
        );
    }

    #[test]
    fn a_live_patch_for_another_kernel_is_refused() {
        let root = running_system();
        install(
            root.path(),
            r#"{"kernel": "7.3.9-parlex.1", "module": "livepatch_1"}"#
        );
        let error = load(root.path(), true).expect_err("refused").to_string();
        assert!(error.contains("7.3.9-parlex.1"), "{error}");
        install(
            root.path(),
            r#"{"kernel": "7.3.10-parlex.1", "module": "../x"}"#
        );
        assert!(load(root.path(), true).is_err());
    }

    #[test]
    fn an_active_live_patch_is_not_loaded_again() {
        let root = running_system();
        install(
            root.path(),
            r#"{"kernel": "7.3.10-parlex.1", "module": "livepatch_1",
                "fixes": [{"id": "CVE-1"}]}"#
        );
        let dir = root.path().join("sys/kernel/livepatch/livepatch_1");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("enabled"), "1\n").expect("write");
        fs::write(dir.join("transition"), "0\n").expect("write");
        assert!(status(root.path()).expect("status").active());
        let outcome = load(root.path(), true).expect("load");
        assert!(matches!(outcome, Outcome::AlreadyActive(_)));
        assert_eq!(outcome.message(), None);
    }

    #[test]
    fn disabling_lasts_until_loading_is_asked_for() {
        let root = running_system();
        install(
            root.path(),
            r#"{"kernel": "7.3.10-parlex.1",
                "needs_reboot": [{"id": "CVE-2"}]}"#
        );
        assert_eq!(
            disable(root.path()).expect("disable"),
            Vec::<String>::new()
        );
        assert_eq!(load(root.path(), true).expect("boot"), Outcome::Disabled);
        let outcome = load(root.path(), false).expect("load");
        assert_eq!(
            outcome.message().as_deref(),
            Some("Reboot recommended: only a newer kernel fixes CVE-2.")
        );
        assert!(!status(root.path()).expect("status").disabled);
    }

    #[test]
    fn only_live_patch_files_trigger_loading() {
        let touched =
            |file: &str| transaction_touched_livepatches(&[file.to_string()]);
        assert!(touched("${usrroot}/usr/lib/livepatch/abcd/livepatch.json"));
        assert!(!touched("${usrroot}/usr/lib/modules/7.3.10/vmlinuz"));
    }
}
