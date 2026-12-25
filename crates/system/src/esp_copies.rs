//! Copies of the EFI system partition on the other disks of a mirror, so
//! the system starts when its first disk is gone.
//!
//! `bootloader({ esp_copies = {...} })` lists the FAT partitions. The kernel
//! pipeline and the snapshots' boot entries end with [`sync`], which mounts
//! each and makes its files those of the ESP. Files on a copy that did not
//! come from the ESP stay: what did is recorded in [`MANIFEST`] there.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::config::BootloaderConfig;

/// Where a copy is mounted while it is written.
const MOUNT: &str = "/run/zoi/esp-copy";

/// Held while copies are written.
const LOCK: &str = "/run/zoi/esp-copy.lock";

/// The file on a copy listing the files that came from the ESP.
const MANIFEST: &str = "zoi-esp-copy.txt";

/// A file being written, before it replaces the one it is for.
const PARTIAL: &str = "zoi-esp-copy.new";

/// systemd-boot's random seed, which no two ESPs may share.
const RANDOM_SEED: &str = "loader/random-seed";

/// Files up to this size are compared byte by byte, larger ones (kernels
/// with their initramfs) by size and time.
const COMPARED: u64 = 32 << 20;

/// Makes the partitions `config` lists copies of the ESP of the system under
/// `root`. Returns what went wrong, for a warning: the ESP itself is in
/// order then.
#[must_use]
pub fn sync(root: &Path, config: Option<&BootloaderConfig>) -> Vec<String> {
    let Some(config) = config.filter(|c| !c.esp_copies.is_empty()) else {
        return Vec::new();
    };
    let failed = |e: &anyhow::Error| {
        vec![format!(
            "the copies of the EFI system partition are not up to date: {e:#}"
        )]
    };
    let esp = crate::secure_boot::esp_dir(root, config.efi_dir.as_deref());
    let Some(esp) = esp.filter(|dir| is_mounted_fat(dir)) else {
        // Its empty directory must not replace the copy the system was
        // started from.
        return failed(&anyhow!(
            "the EFI system partition is not mounted. If its disk failed, \
             mount a copy in its place, in /etc/fstab and system.lua"
        ));
    };
    let _lock = match lock() {
        Ok(lock) => lock,
        Err(e) => return failed(&e)
    };
    config
        .esp_copies
        .iter()
        .filter_map(|device| {
            update(root, &esp, device).err().map(|e| {
                format!(
                    "the copy of the EFI system partition on {device} is not \
                     up to date: {e:#}"
                )
            })
        })
        .collect()
}

/// Waits until no other process writes copies.
fn lock() -> Result<fs::File> {
    if let Some(dir) = Path::new(LOCK).parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(LOCK)
        .with_context(|| format!("opening {LOCK}"))?;
    file.lock().with_context(|| format!("locking {LOCK}"))?;
    Ok(file)
}

/// Whether a FAT filesystem is mounted at `dir`.
fn is_mounted_fat(dir: &Path) -> bool {
    // One mounted on first use is mounted by this.
    let _ = fs::read_dir(dir);
    Command::new("findmnt")
        .args(["-n", "-o", "FSTYPE", "--mountpoint"])
        .arg(dir)
        .output()
        .is_ok_and(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|fstype| fstype.trim() == "vfat")
        })
}

/// Runs `program` with `args`; what it says when it fails.
fn run(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("starting {program}"))?;
    if out.status.success() {
        return Ok(());
    }
    bail!(
        "{program} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

/// Whether `device` names a block device as `mount` takes it.
fn is_device(device: &str) -> bool {
    ["UUID=", "PARTUUID=", "/dev/"].iter().any(|start| {
        device
            .strip_prefix(start)
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// Makes `device` a copy of the ESP mounted at `esp`.
fn update(root: &Path, esp: &Path, device: &str) -> Result<()> {
    if !is_device(device) {
        bail!("it has to be UUID=..., PARTUUID=... or a path in /dev");
    }
    let mount = Path::new(MOUNT);
    fs::create_dir_all(mount).with_context(|| format!("creating {MOUNT}"))?;
    if is_mounted_fat(mount) {
        // Left by a run that was stopped.
        run("umount", &[MOUNT])?;
    }
    run(
        "mount",
        &[
            "-t",
            "vfat",
            "-o",
            "umask=0077,nosuid,nodev,noexec",
            device,
            MOUNT
        ]
    )?;
    let done = if same_filesystem(esp, mount) {
        Err(anyhow!("it is the EFI system partition itself"))
    } else {
        mirror(esp, mount, &|file| write_stages(root, file))
    };
    // Also writes what is still in memory.
    let unmounted = run("umount", &[MOUNT]);
    done.and(unmounted)
}

/// Whether the directories `a` and `b` are on the same filesystem.
#[cfg(unix)]
fn same_filesystem(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        // What cannot be told apart is not written to.
        _ => true
    }
}

/// Only Linux mounts copies.
#[cfg(not(unix))]
fn same_filesystem(_a: &Path, _b: &Path) -> bool {
    true
}

/// On the running system, has the disk that `file` (a new
/// `limine-bios.sys`) is on start with the same version of Limine: its first
/// stages only read their own.
fn write_stages(root: &Path, file: &Path) -> Result<()> {
    if root == Path::new("/") {
        crate::limine::install_stages(file)?;
    }
    Ok(())
}

/// The name a file of the ESP, `name`, has on a copy: without a boot
/// counter, as only the ESP that is mounted at `/boot` learns that a boot
/// succeeded.
fn copy_name(name: &str) -> String {
    let counted =
        name.starts_with("loader/entries/") || name.starts_with("EFI/Linux/");
    match name.rsplit_once('.') {
        Some((stem, extension)) if counted => {
            format!("{}.{extension}", crate::boot::strip_boot_counter(stem))
        }
        _ => name.to_string()
    }
}

/// Adds the files below `dir`, whose path from the ESP is `below`, to
/// `files`: the names they get on a copy, and where they are.
fn list(
    dir: &Path,
    below: &str,
    files: &mut BTreeMap<String, PathBuf>
) -> Result<()> {
    for entry in fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
    {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_str().ok_or_else(|| {
            anyhow!("a file in {} has no name", dir.display())
        })?;
        let name = format!("{below}{file}");
        if entry.file_type()?.is_dir() {
            list(&entry.path(), &format!("{name}/"), files)?;
        } else if ![RANDOM_SEED, MANIFEST, PARTIAL].contains(&name.as_str()) {
            files.insert(copy_name(&name), entry.path());
        }
    }
    Ok(())
}

/// Whether `name` is part of a boot menu: written after the kernels it
/// names.
fn is_menu(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        ["conf", "cfg"]
            .iter()
            .any(|e| extension.eq_ignore_ascii_case(e))
    })
}

/// Whether the files `a` and `b` hold the same.
fn is_same(a: &Path, b: &Path) -> Result<bool> {
    let (Ok(of_a), Ok(of_b)) = (fs::metadata(a), fs::metadata(b)) else {
        return Ok(false);
    };
    if of_a.len() != of_b.len() {
        return Ok(false);
    }
    if of_a.len() > COMPARED {
        // FAT keeps times to two seconds.
        let (a, b) = (of_a.modified()?, of_b.modified()?);
        let apart = a.duration_since(b).or_else(|_| b.duration_since(a));
        return Ok(apart.is_ok_and(|t| t < Duration::from_secs(2)));
    }
    let read = |path: &Path| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|mut file| file.read_to_end(&mut bytes))
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(bytes)
    };
    Ok(read(a)? == read(b)?)
}

/// Copies `from` to `name` on the copy at `to`, replacing it in one step.
fn copy_file(from: &Path, to: &Path, name: &str) -> Result<()> {
    let target = to.join(name);
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = to.join(PARTIAL);
    let mut source = fs::File::open(from)?;
    // Not fs::copy, which sets permissions: FAT has none.
    let mut file = fs::File::create(&partial)?;
    io::copy(&mut source, &mut file)?;
    file.set_modified(source.metadata()?.modified()?)?;
    // The menu must not name a kernel that is only half there.
    file.sync_all()?;
    drop(file);
    fs::rename(&partial, &target)?;
    zoi_core::atomic::sync_renamed(&target);
    Ok(())
}

/// Writes the list of the files that came from the ESP to the copy at `to`.
fn write_manifest<'a>(
    to: &Path,
    names: impl Iterator<Item = &'a String>
) -> Result<()> {
    let mut text = String::from(
        "# Zoi keeps these files the same as on the EFI system partition.\n"
    );
    for name in names {
        text.push_str(name);
        text.push('\n');
    }
    let partial = to.join(PARTIAL);
    fs::write(&partial, text)
        .and_then(|()| fs::rename(&partial, to.join(MANIFEST)))
        .context("writing the list of files")
}

/// The files the copy at `to` got from the ESP before.
fn read_manifest(to: &Path) -> Vec<String> {
    fs::read_to_string(to.join(MANIFEST))
        .unwrap_or_default()
        .lines()
        .filter(|name| {
            !name.starts_with('#')
                && !name.is_empty()
                && Path::new(name)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
        .map(str::to_string)
        .collect()
}

/// Makes the files of the copy mounted at `to` those of the ESP at `esp`:
/// kernels first, then the menus naming them, and last what the ESP no
/// longer has goes. `stages` is called with a new `limine-bios.sys`.
fn mirror(
    esp: &Path,
    to: &Path,
    stages: &dyn Fn(&Path) -> Result<()>
) -> Result<()> {
    let mut files = BTreeMap::new();
    list(esp, "", &mut files)?;
    if files.is_empty() {
        bail!("the EFI system partition is empty");
    }
    let _ = fs::remove_file(to.join(PARTIAL));
    let before = read_manifest(to);
    // FAT ignores case.
    let stale: Vec<&String> = before
        .iter()
        .filter(|old| !files.keys().any(|new| new.eq_ignore_ascii_case(old)))
        .collect();
    let remove_stale = || -> Result<()> {
        for name in &stale {
            match fs::remove_file(to.join(name.as_str())) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(e)
                        .with_context(|| format!("deleting {name} there"));
                }
                _ => {}
            }
        }
        Ok(())
    };
    // Stopped half way, the next run still knows what to delete.
    write_manifest(to, files.keys().chain(stale.iter().copied()))?;
    let copy_all = || -> Result<()> {
        for menus in [false, true] {
            for (name, from) in &files {
                if is_menu(name) != menus || is_same(from, &to.join(name))? {
                    continue;
                }
                copy_file(from, to, name)
                    .with_context(|| format!("copying {name}"))?;
                if name.ends_with("limine-bios.sys")
                    && let Err(e) = stages(&to.join(name))
                {
                    // Tried again the next time.
                    let _ = fs::remove_file(to.join(name));
                    return Err(e);
                }
            }
        }
        Ok(())
    };
    if let Err(e) = copy_all() {
        if stale.is_empty() {
            return Err(e);
        }
        // What is no longer needed may take the room.
        remove_stale()?;
        copy_all()?;
    }
    remove_stale()?;
    write_manifest(to, files.keys())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Writes `text` to `name` in `dir`.
    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// The files in `dir` but the manifest.
    fn names(dir: &Path) -> Vec<String> {
        let mut files = BTreeMap::new();
        list(dir, "", &mut files).expect("list");
        files.into_keys().collect()
    }

    /// No boot stages to write.
    #[allow(
        clippy::unnecessary_wraps,
        reason = "has the signature of what writes them"
    )]
    fn no_stages(_: &Path) -> Result<()> {
        Ok(())
    }

    #[test]
    fn a_copy_follows_the_esp_and_keeps_other_files() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        let (esp, copy) = (esp.path(), copy.path());
        write(esp, "vmlinuz-1", "one");
        write(esp, "loader/entries/zoios-1.conf", "linux /vmlinuz-1");
        write(esp, "loader/entries/zoios-2+3.conf", "linux /vmlinuz-2");
        write(esp, "EFI/Linux/zoios-2+2-1.efi", "image");
        write(esp, RANDOM_SEED, "secret");
        write(copy, "EFI/other/tool.efi", "mine");
        mirror(esp, copy, &no_stages).expect("copied");
        assert_eq!(
            names(copy),
            [
                "EFI/Linux/zoios-2.efi",
                "EFI/other/tool.efi",
                "loader/entries/zoios-1.conf",
                "loader/entries/zoios-2.conf",
                "vmlinuz-1"
            ]
        );
        assert!(!copy.join(RANDOM_SEED).exists());

        // The first kernel goes, the second changes but not its size.
        fs::remove_file(esp.join("vmlinuz-1")).expect("remove");
        fs::remove_file(esp.join("loader/entries/zoios-1.conf"))
            .expect("remove");
        write(esp, "EFI/Linux/zoios-2+2-1.efi", "IMAGE");
        mirror(esp, copy, &no_stages).expect("copied");
        assert_eq!(
            names(copy),
            [
                "EFI/Linux/zoios-2.efi",
                "EFI/other/tool.efi",
                "loader/entries/zoios-2.conf"
            ]
        );
        let image = fs::read_to_string(copy.join("EFI/Linux/zoios-2.efi"));
        assert_eq!(image.expect("image"), "IMAGE");
    }

    #[test]
    fn an_empty_esp_leaves_the_copy_alone() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        write(esp.path(), "vmlinuz-1", "one");
        mirror(esp.path(), copy.path(), &no_stages).expect("copied");
        fs::remove_file(esp.path().join("vmlinuz-1")).expect("remove");
        assert!(mirror(esp.path(), copy.path(), &no_stages).is_err());
        assert_eq!(names(copy.path()), ["vmlinuz-1"]);
    }

    #[test]
    fn limines_stages_are_written_with_their_file() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        let file = "limine/limine-bios.sys";
        write(esp.path(), file, "new");
        let fails = |_: &Path| -> Result<()> { bail!("no limine") };
        assert!(mirror(esp.path(), copy.path(), &fails).is_err());
        assert!(!copy.path().join(file).exists(), "tried again next time");
        let calls = std::cell::Cell::new(0);
        let counts = |path: &Path| -> Result<()> {
            assert!(path.ends_with(file));
            calls.set(calls.get() + 1);
            Ok(())
        };
        mirror(esp.path(), copy.path(), &counts).expect("copied");
        mirror(esp.path(), copy.path(), &counts).expect("as it is");
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_manifest_cannot_name_files_elsewhere() {
        let copy = tempfile::tempdir().expect("dir");
        write(
            copy.path(),
            MANIFEST,
            "# list\n../out\n/etc/passwd\nkernel\n"
        );
        assert_eq!(read_manifest(copy.path()), ["kernel"]);
    }

    #[test]
    fn copies_are_devices_and_need_a_mounted_esp() {
        assert!(is_device("UUID=ABCD-1234"));
        assert!(is_device("/dev/sdb1"));
        for bad in ["UUID=", "sdb1", "--bind", ""] {
            assert!(!is_device(bad), "{bad}");
        }
        let root = tempfile::tempdir().expect("dir");
        assert_eq!(sync(root.path(), None), Vec::<String>::new());
        let none = BootloaderConfig::default();
        assert_eq!(sync(root.path(), Some(&none)), Vec::<String>::new());
        let config = BootloaderConfig {
            efi_dir: Some("/boot".to_string()),
            esp_copies: vec!["UUID=ABCD-1234".to_string()],
            ..none
        };
        let problems = sync(root.path(), Some(&config)).join("\n");
        assert!(problems.contains("not mounted"), "{problems}");
    }
}
