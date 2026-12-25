//! Whether the boot menu starts what it lists.
//!
//! The menu is read back as the bootloader will read it, after the kernel
//! pipeline ([`crate::kernel::regenerate_all_in`]) wrote it and in
//! `zoi doctor`: every file it names has to be there, not empty, and the one
//! it was written for.

use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::BootSettings;
use crate::secure_boot::{Policy, Signature, blake2b_hex, file_signature};

/// What a [`Problem`] stops from starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stops {
    /// A kernel.
    Kernel,
    /// A kernel, when Secure Boot is on.
    SecureBoot,
    /// Only a snapshot.
    Snapshot
}

/// Something wrong with the boot menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What, for the user.
    pub text: String,
    /// What does not start for it.
    pub stops: Stops
}

impl Problem {
    /// The problem `text`, which stops `stops` from starting.
    pub(crate) fn new(stops: Stops, text: String) -> Self {
        Self { text, stops }
    }
}

/// An entry of the boot menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    /// Its title.
    pub title: String,
    /// The version of its kernel, as far as the entry says it.
    pub version: String,
    /// Whether it starts a snapshot.
    pub snapshot: bool,
    /// What it loads: a kernel and an initramfs, or an image of both.
    pub files: Vec<ListedFile>
}

/// A file an entry of the boot menu loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    /// Where the bootloader looks for it (a host path).
    pub path: PathBuf,
    /// The BLAKE2B hash it must have, when the menu has one.
    pub hash: Option<String>
}

/// The problems of the boot menu of the system under `root`, with its
/// configured settings. `None` when it has none to check: no kernel, or no
/// bootloader, as in a container.
#[must_use]
pub fn check(root: &Path) -> Option<Vec<Problem>> {
    if crate::kernel::discover_kernels(root).ok()?.is_empty() {
        return None;
    }
    let boot = crate::kernel::configured_boot(root);
    if let Some(problem) = boot.problem {
        return Some(vec![Problem::new(Stops::Kernel, problem)]);
    }
    crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref()).ok()?;
    let signed = Policy::for_root(root, boot.secure_boot.as_ref()).sign;
    Some(problems(root, &boot, signed))
}

/// The problems of the boot menu of the system under `root`, with `boot`, its
/// settings. With `signed` its images have to be signed.
pub(crate) fn problems(
    root: &Path,
    boot: &BootSettings,
    signed: bool
) -> Vec<Problem> {
    let Ok(bootloader) =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref())
    else {
        return Vec::new();
    };
    let entries = match bootloader.listed() {
        Ok(entries) => entries,
        Err(e) => {
            let text = format!("The boot menu cannot be read: {e:#}");
            return vec![Problem::new(Stops::Kernel, text)];
        }
    };
    let mut problems = entry_problems(root, &entries, signed);
    problems.extend(bootloader.menu_problems(&entries));
    problems
}

/// The problems of the files `entries` load.
fn entry_problems(
    root: &Path,
    entries: &[ListedEntry],
    signed: bool
) -> Vec<Problem> {
    let mut problems = Vec::new();
    if entries.iter().all(|entry| entry.snapshot) {
        problems.push(Problem::new(
            Stops::Kernel,
            "The boot menu lists no kernel".to_string()
        ));
    }
    for entry in entries {
        for file in &entry.files {
            let shown = crate::uki::guest_path(root, &file.path);
            let shown = shown.display();
            if let Some(wrong) = file_problem(file) {
                let text = format!(
                    "The boot entry '{}' does not start: {shown} {wrong}",
                    entry.title
                );
                let stops = if entry.snapshot {
                    Stops::Snapshot
                } else {
                    Stops::Kernel
                };
                problems.push(Problem::new(stops, text));
            } else if signed
                && file.path.extension().is_some_and(|e| e == "efi")
                && file_signature(&file.path) != Signature::Signed
            {
                let text = format!(
                    "The boot entry '{}' does not start with Secure Boot: \
                     {shown} is not signed",
                    entry.title
                );
                problems.push(Problem::new(Stops::SecureBoot, text));
            }
        }
    }
    problems
}

/// What is wrong with `file`, if anything.
fn file_problem(file: &ListedFile) -> Option<&'static str> {
    let Ok(metadata) = fs::metadata(&file.path) else {
        return Some("is not on the partition the bootloader reads");
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return Some("is empty");
    }
    let hash = file.hash.as_ref()?;
    match blake2b_hex(&file.path) {
        Ok(found) if found == *hash => None,
        Ok(_) => Some("is not the file the menu was signed for"),
        Err(_) => Some("cannot be read")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::boot::{BootEntry, BootloaderManager, Limine, SystemdBoot};

    /// A root with the files of kernel 6.12.1, and its entry.
    fn system() -> (tempfile::TempDir, BootEntry) {
        let dir = tempfile::tempdir().expect("tempdir");
        let boot = dir.path().join("boot");
        fs::create_dir_all(&boot).expect("boot");
        let entry = BootEntry {
            version: "6.12.1".to_string(),
            kernel: boot.join("vmlinuz-6.12.1"),
            initrd: boot.join("initramfs-6.12.1.img"),
            cmdline: "rw".to_string(),
            label: None
        };
        fs::write(&entry.kernel, "kernel").expect("kernel");
        fs::write(&entry.initrd, "initramfs").expect("initramfs");
        (dir, entry)
    }

    /// The problems of the entries of `bootloader`.
    fn found(root: &Path, bootloader: &dyn BootloaderManager) -> Vec<Problem> {
        let entries = bootloader.listed().expect("menu");
        let mut problems = entry_problems(root, &entries, false);
        problems.extend(bootloader.menu_problems(&entries));
        problems
    }

    #[test]
    fn missing_and_empty_files_are_found() {
        let (dir, entry) = system();
        let entries = dir.path().join("boot/loader/entries");
        let manager = SystemdBoot::new(&entries).with_root(dir.path());
        let none = found(dir.path(), &manager);
        assert!(
            none.iter().any(|p| p.text.contains("no kernel")),
            "{none:?}"
        );

        manager
            .install_entries(std::slice::from_ref(&entry))
            .expect("menu");
        assert_eq!(found(dir.path(), &manager), Vec::<Problem>::new());
        fs::write(&entry.initrd, "").expect("empty");
        fs::remove_file(&entry.kernel).expect("remove");
        let broken = found(dir.path(), &manager);
        assert_eq!(broken.len(), 2, "{broken:?}");
        assert!(broken.iter().all(|p| p.stops == Stops::Kernel));
        assert!(
            broken.iter().any(|p| p.text.contains("vmlinuz-6.12.1")),
            "{broken:?}"
        );
    }

    #[test]
    fn a_snapshot_that_does_not_start_is_no_error() {
        let (dir, entry) = system();
        let entries = dir.path().join("boot/loader/entries");
        let manager = SystemdBoot::new(&entries).with_root(dir.path());
        manager.install_entries(&[entry]).expect("menu");
        manager
            .install_snapshot_entries(&[crate::boot::SnapshotBootEntry {
                number: 1,
                label: "Snapshot_1".to_string(),
                kernel: "/boot/vmlinuz-6.11.0".into(),
                initrd: "/boot/initramfs-6.12.1.img".into(),
                cmdline: "rw".to_string()
            }])
            .expect("snapshots");
        let problems = found(dir.path(), &manager);
        let stops: Vec<Stops> = problems.iter().map(|p| p.stops).collect();
        assert_eq!(stops, [Stops::Snapshot], "{problems:?}");
    }

    #[test]
    fn a_file_limine_would_refuse_is_found() {
        let (dir, entry) = system();
        let config = dir.path().join("boot/limine/limine.conf");
        let manager = Limine::new(&config, None)
            .with_root(dir.path())
            .with_signing(Some(crate::secure_boot::SigningKey {
                key: "/k/db.key".into(),
                cert: "/k/db.pem".into()
            }));
        manager
            .install_entries(std::slice::from_ref(&entry))
            .expect("menu");
        assert_eq!(found(dir.path(), &manager), Vec::<Problem>::new());
        fs::write(&entry.initrd, "rebuilt").expect("rebuild");
        let problems = found(dir.path(), &manager);
        let stops: Vec<Stops> = problems.iter().map(|p| p.stops).collect();
        assert_eq!(stops, [Stops::Kernel], "{problems:?}");
        assert!(
            problems.iter().any(|p| p.text.contains("signed for")),
            "{problems:?}"
        );
    }
}
