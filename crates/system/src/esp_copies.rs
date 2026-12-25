//! Copies of the EFI system partition on the other disks of a mirror, so
//! the system starts when its first disk is gone.
//!
//! `bootloader({ esp_copies = {...} })` lists the FAT partitions. The kernel
//! pipeline and the snapshots' boot entries end with [`sync`], which mounts
//! each and makes its files those of the ESP. Files on a copy that did not
//! come from the ESP stay: what did is recorded in [`MANIFEST`] there.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write as _};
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

/// A file being written, before it replaces the one it is for; with a number
/// after it when there are several.
const PARTIAL: &str = "zoi-esp-copy.new";

/// Where systemd-boot finds unified kernel images, each a menu entry by
/// itself. In lower case, as FAT ignores it.
const IMAGES: &str = "efi/linux/";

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
        mirror(esp, mount, &Mounted, &|file| write_stages(root, file))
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
        } else if ![RANDOM_SEED, MANIFEST].contains(&name.as_str())
            && !name.starts_with(PARTIAL)
        {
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

/// What changes the files of a copy. The tests fill it up and stop it.
trait Disk {
    /// Copies the file `from` to `to`, with its time, and waits until it is
    /// on the disk.
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Writes `data` to the file `to`, and waits until it is on the disk.
    fn write(&self, to: &Path, data: &[u8]) -> io::Result<()>;

    /// Gives the file `from` the name `to`, in place of the one there.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Deletes the file `path`.
    fn remove(&self, path: &Path) -> io::Result<()>;
}

/// The files of a mounted copy.
struct Mounted;

impl Disk for Mounted {
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut source = fs::File::open(from)?;
        // Not fs::copy, which sets permissions: FAT has none.
        let mut file = fs::File::create(to)?;
        io::copy(&mut source, &mut file)?;
        file.set_modified(source.metadata()?.modified()?)?;
        // The menu must not name a kernel that is only half there.
        file.sync_all()
    }

    fn write(&self, to: &Path, data: &[u8]) -> io::Result<()> {
        let mut file = fs::File::create(to)?;
        file.write_all(data)?;
        file.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

/// Deletes the files at `to` that were being written.
fn remove_partial(to: &Path, disk: &dyn Disk) {
    for entry in fs::read_dir(to).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PARTIAL) {
            let _ = disk.remove(&entry.path());
        }
    }
}

/// Whether `error` is that the disk is full.
fn is_full(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull)
    })
}

/// Copies `files` (their names on the copy at `to`, and where they are) and
/// puts them in place together once all are on the disk: what only works
/// with the others of them is there as briefly as can be.
fn replace_together(
    files: &[(&String, &PathBuf)],
    to: &Path,
    disk: &dyn Disk
) -> Result<()> {
    let partial = |number: usize| to.join(format!("{PARTIAL}.{number}"));
    for (number, (name, from)) in files.iter().enumerate() {
        if let Some(dir) = to.join(name).parent() {
            fs::create_dir_all(dir)?;
        }
        disk.copy(from, &partial(number))
            .with_context(|| format!("copying {name}"))?;
    }
    for (number, (name, _)) in files.iter().enumerate() {
        disk.rename(&partial(number), &to.join(name))
            .with_context(|| format!("replacing {name}"))?;
    }
    for (name, _) in files {
        zoi_core::atomic::sync_renamed(&to.join(name));
    }
    Ok(())
}

/// Writes the list of the files that came from the ESP to the copy at `to`,
/// unless it is there already.
fn write_manifest<'a>(
    to: &Path,
    names: impl Iterator<Item = &'a String>,
    disk: &dyn Disk
) -> Result<()> {
    let mut text = String::from(
        "# Zoi keeps these files the same as on the EFI system partition.\n"
    );
    for name in names {
        text.push_str(name);
        text.push('\n');
    }
    let list = to.join(MANIFEST);
    if fs::read_to_string(&list).is_ok_and(|there| there == text) {
        return Ok(());
    }
    let partial = to.join(PARTIAL);
    disk.write(&partial, text.as_bytes())
        .and_then(|()| disk.rename(&partial, &list))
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

/// Whether the file `name` of a copy is a kernel image that needs no menu.
fn is_image(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(IMAGES)
        && Path::new(&name)
            .extension()
            .is_some_and(|end| end.eq_ignore_ascii_case("efi"))
}

/// A way to start the system: the files a menu entry needs, by their path
/// from the partition, in lower case.
type BootPath = BTreeSet<String>;

/// The files the line `line` of a boot menu (Limine's, GRUB's or an entry of
/// systemd-boot) has the bootloader read to start a kernel.
fn files_of_line(line: &str) -> Vec<String> {
    let mut words = line.split_whitespace();
    let key = words.next().unwrap_or_default().to_ascii_lowercase();
    // After the kernel comes its command line, which can have paths too.
    let count = match key.as_str() {
        "linux" | "linuxefi" | "efi" | "uki" | "chainloader" | "path:"
        | "kernel_path:" | "image_path:" => 1,
        "initrd" | "initrdefi" | "module_path:" => usize::MAX,
        _ => return Vec::new()
    };
    words
        .take(count)
        .filter_map(|word| {
            let word = word.trim_matches(['"', '\'']);
            // Limine's `boot():/path#hash`.
            let path = word.strip_prefix("boot():").unwrap_or(word);
            let path = path.split('#').next().unwrap_or(path);
            let path = path.replace('\\', "/").to_ascii_lowercase();
            path.strip_prefix('/').map(str::to_string)
        })
        .collect()
}

/// The ways to start the system in the boot menu `text`. Entries that start
/// something else (Windows, a tool) are left out.
fn boot_paths(text: &str) -> Vec<BootPath> {
    let mut found = vec![BootPath::new()];
    for line in text.lines() {
        let line = line.trim_start();
        // An entry of systemd-boot is a file of its own.
        if line.starts_with('/') || line.starts_with("menuentry") {
            found.push(BootPath::new());
        }
        if let Some(entry) = found.last_mut() {
            entry.extend(files_of_line(line));
        }
    }
    found.retain(|entry| {
        entry
            .iter()
            .any(|file| !file.starts_with("efi/") || file.starts_with(IMAGES))
    });
    found
}

/// A copy of the ESP being brought up to date.
struct Mirror<'a> {
    /// Where the copy is mounted.
    to: &'a Path,
    /// The files of the ESP: their names on the copy, and where they are.
    files: BTreeMap<String, PathBuf>,
    /// What the copy has from the ESP and the ESP no longer has.
    stale: Vec<String>,
    /// What writes to it.
    disk: &'a dyn Disk,
    /// Called with a new `limine-bios.sys`.
    stages: &'a dyn Fn(&Path) -> Result<()>
}

impl Mirror<'_> {
    /// The ways to start the system the copy has now, each with the file its
    /// menu entry is alone in, if it is.
    fn ways(&self) -> Vec<(Option<&String>, BootPath)> {
        let mut ways = Vec::new();
        for name in self.files.keys().chain(&self.stale) {
            let path = self.to.join(name);
            if is_image(name) && path.is_file() {
                ways.push((None, BootPath::from([name.to_ascii_lowercase()])));
            }
            if !is_menu(name) {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap_or_default();
            let alone = name.to_ascii_lowercase().starts_with("loader/");
            ways.extend(
                boot_paths(&text)
                    .into_iter()
                    .map(|way| (alone.then_some(name), way))
            );
        }
        ways
    }

    /// The name on the copy of its file `path` (in lower case).
    fn name_of(&self, path: &str) -> Option<&String> {
        self.files
            .keys()
            .chain(&self.stale)
            .find(|name| name.eq_ignore_ascii_case(path))
    }

    /// Whether the copy has every file of `way`.
    fn is_whole(&self, way: &BootPath) -> bool {
        way.iter().all(|path| {
            self.name_of(path)
                .is_some_and(|name| self.to.join(name).is_file())
        })
    }

    /// Whether every file of `way` is on the copy as it is on the ESP.
    fn is_ready(&self, way: &BootPath) -> Result<bool> {
        for path in way {
            let file = self
                .files
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(path));
            let Some((name, from)) = file else {
                return Ok(false);
            };
            if !is_same(from, &self.to.join(name))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Deletes the file `name` of the copy.
    fn remove(&self, name: &str) -> Result<()> {
        match self.disk.remove(&self.to.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("deleting {name} there"))
            }
            _ => Ok(())
        }
    }

    /// Makes room on a full copy. Of what the ESP no longer has, first what
    /// no menu there names goes, and with `entries` also the kernels of its
    /// menu, all but those of one entry that starts: the copy has to start
    /// the system until the new files are complete. Returns whether anything
    /// was deleted.
    fn make_room(&self, entries: bool) -> Result<bool> {
        let ways = self.ways();
        let is_stale = |path: &String| {
            self.stale.iter().any(|s| s.eq_ignore_ascii_case(path))
        };
        // Loaders and menus take no room, and what is there needs them.
        let is_large = |name: &str| {
            is_image(name)
                || !(is_menu(name)
                    || [".efi", ".sys"]
                        .iter()
                        .any(|end| name.to_ascii_lowercase().ends_with(end)))
        };
        let mut kept = BTreeSet::new();
        if entries {
            let whole = || ways.iter().filter(|(_, way)| self.is_whole(way));
            let Some((_, way)) = whole()
                .find(|(_, way)| !way.iter().any(is_stale))
                .or_else(|| whole().next())
            else {
                return Ok(false);
            };
            kept.extend(way);
            // An entry goes before its kernel.
            for (alone, way) in &ways {
                if let Some(menu) = alone
                    && is_stale(menu)
                    && !way
                        .is_subset(&kept.iter().map(|p| (*p).clone()).collect())
                {
                    self.remove(menu)?;
                }
            }
        } else {
            kept.extend(ways.iter().flat_map(|(_, way)| way));
        }
        let mut removed = false;
        for name in &self.stale {
            if is_large(name)
                && !kept.contains(&name.to_ascii_lowercase())
                && self.to.join(name).is_file()
            {
                self.remove(name)?;
                removed = true;
            }
        }
        Ok(removed)
    }

    /// Copies what is new or changed, so that at every moment the menu there
    /// has an entry with complete files, if only one can have them: first
    /// the files with new names, which the menu there does not name, then
    /// the menus and loaders, and then the kernels that changed under their
    /// name, one after the other.
    ///
    /// Without a kernel in the new menu that is complete before those are
    /// replaced (no earlier kernel is kept, say), they are all put in place
    /// together with the menu.
    fn bring(&self) -> Result<()> {
        // Stopped half way, the next run still knows what to delete.
        write_manifest(
            self.to,
            self.files.keys().chain(&self.stale),
            self.disk
        )?;
        let mut changed = Vec::new();
        for (name, from) in &self.files {
            let target = self.to.join(name);
            if !is_menu(name) && !target.exists() {
                if name.ends_with("limine-bios.sys") {
                    self.place_stages(name, from)?;
                } else {
                    replace_together(&[(name, from)], self.to, self.disk)?;
                }
            } else if !is_same(from, &target)? {
                changed.push((name, from));
            }
        }

        let mut ways = Vec::new();
        for (name, from) in &self.files {
            if is_image(name) {
                ways.push(BootPath::from([name.to_ascii_lowercase()]));
            } else if is_menu(name) {
                let text = fs::read_to_string(from).unwrap_or_default();
                ways.extend(boot_paths(&text));
            }
        }
        let (kernels, mut first): (Vec<_>, Vec<_>) =
            changed.into_iter().partition(|(name, _)| {
                let name = name.to_ascii_lowercase();
                ways.iter().any(|way| way.contains(&name))
            });
        let stages = first
            .iter()
            .position(|(name, _)| name.ends_with("limine-bios.sys"))
            .map(|at| first.remove(at));
        let mut ready = false;
        for way in &ways {
            ready = ready || self.is_ready(way)?;
        }
        if ready {
            replace_together(&first, self.to, self.disk)?;
            for kernel in kernels {
                replace_together(&[kernel], self.to, self.disk)?;
            }
        } else {
            first.extend(kernels);
            replace_together(&first, self.to, self.disk)?;
        }
        stages.map_or(Ok(()), |(name, from)| self.place_stages(name, from))
    }

    /// Copies `limine-bios.sys` (`name`, from `from`) and has the first
    /// stages of the disk follow. When they cannot, the file they were
    /// written with comes back, as they read no other, and it is tried again
    /// the next time.
    fn place_stages(&self, name: &String, from: &PathBuf) -> Result<()> {
        let target = self.to.join(name);
        let old = fs::read(&target).ok();
        replace_together(&[(name, from)], self.to, self.disk)?;
        let Err(e) = (self.stages)(&target) else {
            return Ok(());
        };
        let Some(old) = old else {
            self.remove(name)?;
            return Err(e);
        };
        let partial = self.to.join(PARTIAL);
        self.disk
            .write(&partial, &old)
            .and_then(|()| self.disk.rename(&partial, &target))
            .with_context(|| format!("{e:#}, and putting {name} back"))?;
        zoi_core::atomic::sync_renamed(&target);
        Err(e)
    }
}

/// Makes the files of the copy mounted at `to` those of the ESP at `esp`,
/// changing them with `disk`. What the ESP no longer has goes last, or, when
/// the copy is full, what the copy does not need to start the system until
/// then. `stages` is called with a new `limine-bios.sys`.
///
/// Stopped at any point, or without the room, the copy still starts the
/// system: see [`Mirror::bring`] and [`Mirror::make_room`].
fn mirror(
    esp: &Path,
    to: &Path,
    disk: &dyn Disk,
    stages: &dyn Fn(&Path) -> Result<()>
) -> Result<()> {
    let mut files = BTreeMap::new();
    list(esp, "", &mut files)?;
    if files.is_empty() {
        bail!("the EFI system partition is empty");
    }
    remove_partial(to, disk);
    // FAT ignores case.
    let stale: Vec<String> = read_manifest(to)
        .into_iter()
        .filter(|old| !files.keys().any(|new| new.eq_ignore_ascii_case(old)))
        .collect();
    let mirror = Mirror {
        to,
        files,
        stale,
        disk,
        stages
    };
    let mut done = mirror.bring();
    for entries in [false, true] {
        let Err(e) = &done else { break };
        // Anything else is not mended by deleting files.
        if !is_full(e) {
            break;
        }
        remove_partial(to, disk);
        if mirror.make_room(entries)? {
            done = mirror.bring();
        }
    }
    if let Err(e) = done {
        remove_partial(to, disk);
        return Err(if is_full(&e) {
            e.context(
                "it is too small for the new files beside a kernel that \
                 starts. What it had before is still there"
            )
        } else {
            e
        });
    }
    for name in &mirror.stale {
        mirror.remove(name)?;
    }
    write_manifest(to, mirror.files.keys(), disk)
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
        mirror(esp, copy, &Mounted, &no_stages).expect("copied");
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
        mirror(esp, copy, &Mounted, &no_stages).expect("copied");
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
        mirror(esp.path(), copy.path(), &Mounted, &no_stages).expect("copied");
        fs::remove_file(esp.path().join("vmlinuz-1")).expect("remove");
        assert!(mirror(esp.path(), copy.path(), &Mounted, &no_stages).is_err());
        assert_eq!(names(copy.path()), ["vmlinuz-1"]);
    }

    #[test]
    fn limines_stages_are_written_with_their_file() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        let file = "limine/limine-bios.sys";
        write(esp.path(), file, "new");
        let fails = |_: &Path| -> Result<()> { bail!("no limine") };
        assert!(mirror(esp.path(), copy.path(), &Mounted, &fails).is_err());
        assert!(!copy.path().join(file).exists(), "tried again next time");
        let calls = std::cell::Cell::new(0);
        let counts = |path: &Path| -> Result<()> {
            assert!(path.ends_with(file));
            calls.set(calls.get() + 1);
            Ok(())
        };
        mirror(esp.path(), copy.path(), &Mounted, &counts).expect("copied");
        mirror(esp.path(), copy.path(), &Mounted, &counts).expect("as it is");
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn limines_file_stays_that_of_its_stages() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        let file = "limine/limine-bios.sys";
        write(esp.path(), file, "old");
        mirror(esp.path(), copy.path(), &Mounted, &no_stages).expect("copied");
        write(esp.path(), file, "new");
        let fails = |_: &Path| -> Result<()> { bail!("no limine") };
        assert!(mirror(esp.path(), copy.path(), &Mounted, &fails).is_err());
        let there = fs::read_to_string(copy.path().join(file));
        assert_eq!(there.expect("still there"), "old");
    }

    /// A small disk that can lose its power.
    struct Small {
        /// Its files.
        dir: PathBuf,
        /// How many bytes they may have.
        size: u64,
        /// How many changes it still makes.
        left: std::cell::Cell<usize>
    }

    impl Small {
        /// Counts a change, which fails without power.
        fn change(&self) -> io::Result<()> {
            let left = self.left.get().checked_sub(1);
            self.left.set(left.unwrap_or(0));
            left.map(|_| ()).ok_or_else(|| io::Error::other("no power"))
        }

        /// The bytes of the files in `dir`.
        fn used(dir: &Path) -> u64 {
            fs::read_dir(dir)
                .expect("dir")
                .map(|entry| {
                    let path = entry.expect("entry").path();
                    if path.is_dir() {
                        Self::used(&path)
                    } else if path.ends_with(MANIFEST) {
                        0
                    } else {
                        fs::metadata(&path).expect("file").len()
                    }
                })
                .sum()
        }
    }

    impl Disk for Small {
        fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.change()?;
            let full = Self::used(&self.dir) + fs::metadata(from)?.len();
            if full > self.size {
                fs::write(to, "ha")?;
                return Err(io::ErrorKind::StorageFull.into());
            }
            Mounted.copy(from, to)
        }

        fn write(&self, to: &Path, data: &[u8]) -> io::Result<()> {
            self.change()?;
            Mounted.write(to, data)
        }

        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.change()?;
            Mounted.rename(from, to)
        }

        fn remove(&self, path: &Path) -> io::Result<()> {
            self.change()?;
            Mounted.remove(path)
        }
    }

    /// The kernels the copy at `dir` starts: the entries of its menus whose
    /// kernel and initramfs are there and of one version.
    fn starts(dir: &Path) -> Vec<String> {
        let mut files = BTreeMap::new();
        list(dir, "", &mut files).expect("list");
        let mut found = Vec::new();
        for (name, path) in &files {
            if !is_menu(name) {
                continue;
            }
            for way in boot_paths(&fs::read_to_string(path).expect("menu")) {
                let contents: Vec<String> = way
                    .iter()
                    .filter_map(|file| fs::read_to_string(dir.join(file)).ok())
                    .collect();
                if let [a, b] = contents.as_slice()
                    && a == b
                {
                    found.push(a.clone());
                }
            }
        }
        found
    }

    /// Puts the kernels `kernels` (a directory, and the text of its files) on
    /// the ESP `esp`, with a menu: one of Limine, or entries of systemd-boot.
    fn put_kernels(esp: &Path, kernels: &[(&str, &str)], limine: bool) {
        use std::fmt::Write as _;

        for entry in fs::read_dir(esp).expect("esp").flatten() {
            fs::remove_dir_all(entry.path()).expect("rm");
        }
        let mut menu = String::from("timeout: 5\n");
        for (dir, text) in kernels {
            write(esp, &format!("{dir}/vmlinuz"), text);
            write(esp, &format!("{dir}/initramfs.img"), text);
            let _ = write!(
                menu,
                "\n/Parlex {dir}\n  path: boot():/{dir}/vmlinuz\n  \
                 module_path: boot():/{dir}/initramfs.img\n"
            );
            if !limine {
                write(
                    esp,
                    &format!("loader/entries/{dir}.conf"),
                    &format!(
                        "linux /{dir}/vmlinuz\ninitrd /{dir}/initramfs.img\n"
                    )
                );
            }
        }
        if limine {
            write(esp, "limine/limine.conf", &menu);
        }
    }

    /// Brings a copy of `size` bytes from `old` to `new`, once for each
    /// change after which the power can go. It has to start the system then,
    /// and be complete after the next run, unless that `fits` not.
    fn survives(
        old: &[(&str, &str)],
        new: &[(&str, &str)],
        size: u64,
        limine: bool,
        fits: bool
    ) {
        for changes in 0.. {
            let esp = tempfile::tempdir().expect("dir");
            let copy = tempfile::tempdir().expect("dir");
            put_kernels(esp.path(), old, limine);
            mirror(esp.path(), copy.path(), &Mounted, &no_stages)
                .expect("the first copy");
            put_kernels(esp.path(), new, limine);
            let disk = Small {
                dir: copy.path().to_path_buf(),
                size,
                left: std::cell::Cell::new(changes)
            };
            let result = mirror(esp.path(), copy.path(), &disk, &no_stages);
            let left = starts(copy.path());
            assert!(!left.is_empty(), "nothing starts after {changes}");
            let cut = disk.left.get() == 0;
            disk.left.set(usize::MAX);
            let again = mirror(esp.path(), copy.path(), &disk, &no_stages);
            assert_eq!(again.is_ok(), fits, "{changes}: {again:?}");
            if fits {
                assert_eq!(names(copy.path()), names(esp.path()), "{changes}");
            } else {
                assert!(!starts(copy.path()).is_empty(), "{changes}");
            }
            if !cut {
                assert_eq!(result.is_ok(), fits, "{result:?}");
                return;
            }
        }
    }

    /// 1000 bytes of a kernel or an initramfs, starting with `version`.
    fn thousand(version: &str) -> String {
        format!("{version:-<1000}")
    }

    #[test]
    fn a_copy_starts_whenever_the_power_goes() {
        let (one, two, three) = (thousand("1"), thousand("2"), thousand("3"));
        for limine in [true, false] {
            // Named by version.
            survives(
                &[("k1", &one), ("k2", &two)],
                &[("k2", &two), ("k3", &three)],
                10_000,
                limine,
                true
            );
            // Named after the package: the old one is kept beside it.
            survives(
                &[("linux", &one)],
                &[("linux", &two), ("zoi-retained/1", &one)],
                10_000,
                limine,
                true
            );
        }
    }

    #[test]
    fn a_full_copy_keeps_a_kernel_until_the_next_one_is_there() {
        let (one, two) = (thousand("1"), thousand("2"));
        let (three, four) = (thousand("3"), thousand("4"));
        for limine in [true, false] {
            // Room for three kernels, or not, and both are replaced.
            for fits in [true, false] {
                let size = if fits { 6500 } else { 5000 };
                survives(
                    &[("k1", &one), ("k2", &two)],
                    &[("k3", &three), ("k4", &four)],
                    size,
                    limine,
                    fits
                );
            }
            // The one that stays is enough to delete the other.
            survives(
                &[("k1", &one), ("k2", &two)],
                &[("k2", &two), ("k3", &three)],
                5000,
                limine,
                true
            );
        }
    }

    #[test]
    fn only_a_full_disk_has_files_deleted_early() {
        let esp = tempfile::tempdir().expect("dir");
        let copy = tempfile::tempdir().expect("dir");
        write(esp.path(), "old", "1");
        mirror(esp.path(), copy.path(), &Mounted, &no_stages).expect("copied");
        fs::remove_file(esp.path().join("old")).expect("rm");
        write(esp.path(), "new", "2");
        let disk = Small {
            dir: copy.path().to_path_buf(),
            size: 1,
            // The list of files is written, the copy fails.
            left: std::cell::Cell::new(2)
        };
        assert!(mirror(esp.path(), copy.path(), &disk, &no_stages).is_err());
        assert!(copy.path().join("old").exists());
    }

    #[test]
    fn menus_name_the_files_they_start() {
        let paths = |text: &str| -> Vec<Vec<String>> {
            boot_paths(text)
                .into_iter()
                .map(|way| way.into_iter().collect())
                .collect()
        };
        assert_eq!(
            paths(
                "wallpaper: boot():/limine/a.png\n\n/Parlex\n  path: \
                 boot():/vmlinuz#ab12\n  module_path: boot():/Init.img#cd\n  \
                 cmdline: init=/x\n/Windows\n  path: \
                 boot():/EFI/Microsoft/Boot/bootmgfw.efi\n"
            ),
            [["init.img", "vmlinuz"]]
        );
        assert_eq!(
            paths("title A\nlinux /a/linux root=/dev/sda\ninitrd /a/initrd\n"),
            [["a/initrd", "a/linux"]]
        );
        assert_eq!(
            paths(
                "menuentry 'A' {\n  linux /k root=/x\n  initrd /u \
                 /i\n}\nmenuentry 'B' {\n  chainloader '/EFI/Linux/b.efi'\n}\n"
            ),
            [vec!["i", "k", "u"], vec!["efi/linux/b.efi"]]
        );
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
