//! Whether an initramfs or a unified kernel image is made from what there is
//! now, so the kernel pipeline ([`crate::kernel::regenerate_all_in`]) does not
//! make the same one again.
//!
//! Beside each one it made, Zoi records a hash of its inputs and one of the
//! file. It is kept when both are the same. Whatever cannot be told counts as
//! changed, as a file too many costs a minute and an outdated one may cost the
//! boot:
//!
//! - An initramfs is made from almost anything: programs and their libraries,
//!   modules, firmware, configuration. Its inputs are the size, times, inode
//!   and mode of every file in `/etc` and `/usr`, but for documentation,
//!   headers and other kernels, with the hardware, the command line and the
//!   mounted disks. Only the running system's is kept.
//! - A unified kernel image has few inputs: their content is hashed.

use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use blake2::{Blake2b512, Digest as _};

use crate::kernel::MODULES_DIR;
use crate::secure_boot::{SigningKey, blake2b_hex};

/// Where the records of initramfs images are, relative to the system root.
pub(crate) const INITRAMFS: &str = "var/lib/zoi/initramfs";

/// Where the records of unified kernel images are.
pub(crate) const IMAGES: &str = "var/lib/zoi/uki";

/// What is never part of an initramfs, relative to the system root.
const NOT_IN_INITRAMFS: &[&str] = &[
    "usr/include",
    "usr/lib/debug",
    "usr/share/doc",
    "usr/share/gtk-doc",
    "usr/share/help",
    "usr/share/icons",
    "usr/share/info",
    "usr/share/man",
    "usr/src"
];

/// Directories whose files change by themselves.
const VOLATILE: &[&str] = &["/dev", "/proc", "/run", "/sys", "/tmp"];

/// The configuration of the initramfs tools and of the encrypted disks, which
/// may name files anywhere: files, or directories of them.
const CONFIGURATION: &[&str] = &[
    "etc/booster.yaml",
    "etc/crypttab",
    "etc/dracut.conf",
    "etc/dracut.conf.d",
    "etc/mkinitcpio.conf",
    "etc/mkinitcpio.conf.d",
    "usr/lib/dracut/dracut.conf.d"
];

/// Where `ukify` looks for its configuration.
const UKIFY_CONFIGURATION: &[&str] = &[
    "etc/systemd/ukify.conf",
    "run/systemd/ukify.conf",
    "usr/lib/systemd/ukify.conf",
    "usr/local/lib/systemd/ukify.conf"
];

/// Where `ukify` is.
pub(crate) const UKIFY: &[&str] = &["usr/bin/ukify", "usr/lib/systemd/ukify"];

/// What else goes into a unified kernel image or signs it.
const IMAGE_PARTS: &[&str] = &[
    "etc/os-release",
    "usr/lib/os-release",
    "usr/bin/sbsign",
    "usr/lib/systemd/systemd-measure",
    "usr/lib/systemd/systemd-sbsign"
];

/// The directory of the stubs unified kernel images start with.
const STUBS: &str = "usr/lib/systemd/boot/efi";

/// The hash of everything the initramfs of kernel `version` is made from by
/// `tool`; `None` when that cannot be told, or `root` is not the running
/// system.
pub(crate) fn initramfs_inputs(
    root: &Path,
    version: &str,
    tool: &str
) -> Option<String> {
    if root != Path::new("/") {
        return None;
    }
    let machine = machine().ok()?;
    system_inputs(root, version, tool, &machine).ok().flatten()
}

/// [`initramfs_inputs`] of the system under `root` on `machine`.
fn system_inputs(
    root: &Path,
    version: &str,
    tool: &str,
    machine: &str
) -> io::Result<Option<String>> {
    let Some(named) = configured_files(root)? else {
        return Ok(None);
    };
    let mut lines = named;
    for dir in ["etc", "usr"] {
        list_files(root, Path::new(dir), version, &mut lines)?;
    }
    lines.sort_unstable();
    let mut hasher = Blake2b512::new();
    for part in [version, tool, machine] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    for line in &lines {
        hasher.update(line.as_bytes());
        hasher.update([0]);
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

/// Adds a line for each file under `dir` (relative to `root`) that may go
/// into the initramfs of kernel `version`.
fn list_files(
    root: &Path,
    dir: &Path,
    version: &str,
    lines: &mut Vec<String>
) -> io::Result<()> {
    let modules = Path::new(MODULES_DIR);
    let tree = modules.join(version);
    let entries = match fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        // A system without `/etc` or `/usr` is a test's.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e)
    };
    for entry in entries {
        let entry = entry?;
        let path = dir.join(entry.file_name());
        let other_kernel = dir == modules && path != tree;
        let headers = dir == tree
            && (path.ends_with("build") || path.ends_with("source"));
        if other_kernel
            || headers
            || NOT_IN_INITRAMFS.iter().any(|skip| path == Path::new(skip))
        {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            list_files(root, &path, version, lines)?;
            continue;
        }
        // depmod writes its index anew each time.
        let index = dir == tree
            && kind.is_file()
            && entry.file_name().to_string_lossy().starts_with("modules.");
        let state = if index {
            blake2b_hex(&entry.path()).map_err(io::Error::other)?
        } else {
            file_state(&entry.path())?
        };
        lines.push(format!("{} {state}", path.display()));
    }
    Ok(())
}

/// What changes when the file `path`, or the one a link leads to, does.
fn file_state(path: &Path) -> io::Result<String> {
    let own = fs::symlink_metadata(path)?;
    let mut state = metadata_state(&own);
    if own.is_symlink()
        && let Ok(target) = fs::canonicalize(path)
        && !is_volatile(&target)
        && let Ok(metadata) = fs::metadata(&target)
        && metadata.is_file()
    {
        state.push(' ');
        state.push_str(&metadata_state(&metadata));
    }
    Ok(state)
}

/// What `metadata` says about a file's content.
fn metadata_state(metadata: &Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        format!(
            "{} {}.{} {}.{} {} {:o} {}:{}",
            metadata.size(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
            metadata.ino(),
            metadata.mode(),
            metadata.uid(),
            metadata.gid()
        )
    }
    #[cfg(not(unix))]
    {
        format!("{} {:?}", metadata.len(), metadata.modified().ok())
    }
}

/// Whether `path` is where files change by themselves.
fn is_volatile(path: &Path) -> bool {
    VOLATILE.iter().any(|dir| path.starts_with(dir))
}

/// The state of the files the configuration of the initramfs tools names,
/// a line each. `None` when it names something that cannot be followed: a
/// directory elsewhere, or what a command prints.
fn configured_files(root: &Path) -> io::Result<Option<Vec<String>>> {
    let mut lines = Vec::new();
    for path in CONFIGURATION {
        let path = root.join(path);
        let files = if path.is_dir() {
            fs::read_dir(&path)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<PathBuf>>>()?
        } else {
            vec![path]
        };
        for file in files {
            let text = match fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e)
            };
            let Some(named) = named_paths(&text) else {
                return Ok(None);
            };
            for name in named.iter().filter(|name| !is_volatile(name)) {
                let host = root.join(name.strip_prefix("/").unwrap_or(name));
                let state = match fs::metadata(&host) {
                    Ok(found) if found.is_dir() => {
                        if !is_listed(name) {
                            return Ok(None);
                        }
                        continue;
                    }
                    Ok(_) => file_state(&host)?,
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        "missing".to_string()
                    }
                    Err(e) => return Err(e)
                };
                lines.push(format!("named {} {state}", name.display()));
            }
        }
    }
    Ok(Some(lines))
}

/// Whether [`list_files`] lists the files in the directory `dir`.
fn is_listed(dir: &Path) -> bool {
    let inside = dir.strip_prefix("/").unwrap_or(dir);
    (inside.starts_with("etc") || inside.starts_with("usr"))
        && !inside.starts_with(MODULES_DIR)
        && !NOT_IN_INITRAMFS.iter().any(|skip| inside.starts_with(skip))
}

/// The absolute paths the configuration `text` names. `None` when only a
/// shell can tell them.
fn named_paths(text: &str) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        let command = line.split_whitespace().next().unwrap_or_default();
        if line.contains("$(")
            || line.contains('`')
            || matches!(command, "source" | ".")
        {
            return None;
        }
        let words = line
            .split(|c: char| c.is_whitespace() || "\"'=(),;:|&<>".contains(c));
        for word in words.filter(|word| word.starts_with('/')) {
            if word.contains(['*', '?', '[', '$', '{', '\\']) {
                return None;
            }
            paths.push(PathBuf::from(word));
        }
    }
    Some(paths)
}

/// What an initramfs made for this machine depends on besides files: the
/// command line, the disks in use and the hardware.
fn machine() -> io::Result<String> {
    let mut lines = vec![fs::read_to_string("/proc/cmdline")?];
    // Not how much of the swap is used.
    lines.extend(
        fs::read_to_string("/proc/swaps")?
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_string)
    );
    lines.extend(
        fs::read_to_string("/proc/mounts")?
            .lines()
            .filter(|line| line.starts_with("/dev/"))
            .map(str::to_string)
    );
    // Encrypted disks and logical volumes, then the devices with drivers.
    for (dir, file) in [
        ("/sys/class/block", "dm/uuid"),
        ("/sys/bus/pci/devices", "modalias")
    ] {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e)
        };
        for entry in entries {
            match fs::read_to_string(entry?.path().join(file)) {
                Ok(text) => lines.push(text),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e)
            }
        }
    }
    lines.sort_unstable();
    Ok(lines.join("\n"))
}

/// The hash of everything `ukify` makes a unified kernel image from in the
/// system under `root`: `kernel` and `initrd` (host paths), its arguments
/// `args`, and the key that signs it. `None` when that cannot be told.
pub(crate) fn image_inputs(
    root: &Path,
    kernel: &Path,
    initrd: &Path,
    args: &[String],
    signing: Option<&SigningKey>
) -> Option<String> {
    let in_root =
        |path: &Path| root.join(path.strip_prefix("/").unwrap_or(path));
    // Its configuration may name any file.
    if UKIFY_CONFIGURATION
        .iter()
        .any(|file| root.join(file).symlink_metadata().is_ok())
    {
        return None;
    }
    let mut files = vec![kernel.to_path_buf(), initrd.to_path_buf()];
    if let Some(key) = signing {
        files.push(in_root(&key.key));
        files.push(in_root(&key.cert));
    }
    let present = |names: &[&str]| -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| root.join(name))
            .filter(|path| path.symlink_metadata().is_ok())
            .collect()
    };
    let ukify = present(UKIFY);
    if ukify.is_empty() {
        return None;
    }
    files.extend(ukify);
    files.extend(present(IMAGE_PARTS));
    let mut stubs: Vec<PathBuf> = fs::read_dir(root.join(STUBS))
        .ok()?
        .collect::<io::Result<Vec<_>>>()
        .ok()?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "stub"))
        .collect();
    stubs.sort();
    files.extend(stubs);

    let mut hasher = Blake2b512::new();
    for arg in args {
        hasher.update(arg.as_bytes());
        hasher.update([0]);
    }
    for file in files {
        hasher.update(file.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(blake2b_hex(&file).ok()?.as_bytes());
    }
    Some(hex::encode(hasher.finalize()))
}

/// Whether `output` (a host path), the file of kernel `version`, is as it was
/// recorded in `records`, made from `inputs`.
pub(crate) fn is_current(
    root: &Path,
    records: &str,
    version: &str,
    inputs: Option<&str>,
    output: &Path
) -> bool {
    let Some(inputs) = inputs else { return false };
    let Ok(record) = fs::read_to_string(root.join(records).join(version))
    else {
        return false;
    };
    let mut lines = record.lines();
    lines.next() == Some(inputs)
        && lines.next().is_some_and(|hash| {
            blake2b_hex(output).is_ok_and(|current| current == hash)
        })
}

/// Whether `output` (a host path), the file of kernel `version`, is the one
/// recorded in `records`; `None` without a record.
pub(crate) fn is_recorded(
    root: &Path,
    records: &str,
    version: &str,
    output: &Path
) -> Option<bool> {
    let record = fs::read_to_string(root.join(records).join(version)).ok()?;
    let hash = record.lines().nth(1)?;
    Some(blake2b_hex(output).is_ok_and(|current| current == hash))
}

/// Records in `records` that `output`, the file of kernel `version`, was made
/// from `inputs`. Without a record it is made again the next time.
pub(crate) fn record(
    root: &Path,
    records: &str,
    version: &str,
    inputs: Option<&str>,
    output: &Path
) {
    let path = root.join(records).join(version);
    let written =
        inputs
            .zip(blake2b_hex(output).ok())
            .is_some_and(|(inputs, hash)| {
                let text = format!("{inputs}\n{hash}\n");
                zoi_core::atomic::write(&path, text, 0o644).is_ok()
            });
    if !written {
        let _ = fs::remove_file(&path);
    }
}

/// Deletes the records of kernels not in `keep`.
pub(crate) fn prune(root: &Path, keep: &[&str]) {
    for records in [INITRAMFS, IMAGES] {
        for entry in fs::read_dir(root.join(records))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            if !keep.iter().any(|version| name == **version) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Deletes every record, so each file is made again.
///
/// # Errors
///
/// Returns an error if they cannot be deleted.
pub(crate) fn forget(root: &Path) -> Result<()> {
    for records in [INITRAMFS, IMAGES] {
        let dir = root.join(records);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(e).with_context(|| {
                    format!("Failed to delete {}", dir.display())
                });
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Writes `text` to `path` in `root`, with its directories.
    fn put(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// The inputs of the initramfs of kernel `K` in `root`.
    fn inputs(root: &Path) -> Option<String> {
        system_inputs(root, "K", "dracut", "machine").expect("readable")
    }

    #[test]
    fn only_what_an_initramfs_is_made_from_changes_its_inputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        put(root, "usr/lib/modules/K/modules.dep", "a");
        put(root, "usr/lib/modules/K/kernel/a.ko", "a");
        put(root, "etc/dracut.conf", "hostonly=\"yes\"\n");
        let first = inputs(root);
        assert!(first.is_some());
        assert_eq!(inputs(root), first);
        assert_ne!(
            system_inputs(root, "K", "dracut", "other").expect("readable"),
            first
        );

        // The same index again, another kernel, headers and manuals.
        put(root, "usr/lib/modules/K/modules.dep", "a");
        put(root, "usr/lib/modules/L/kernel/a.ko", "a");
        put(root, "usr/lib/modules/K/build/Makefile", "a");
        put(root, "usr/share/man/man1/a.1", "a");
        assert_eq!(inputs(root), first);

        let mut last = first;
        for path in [
            "usr/lib/modules/K/modules.dep",
            "usr/lib/modules/K/updates/dkms/b.ko",
            "usr/lib/firmware/b.bin",
            "etc/vconsole.conf"
        ] {
            put(root, path, "changed");
            let now = inputs(root);
            assert_ne!(now, last, "{path}");
            last = now;
        }
    }

    #[test]
    fn files_named_in_the_configuration_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        put(root, "opt/key", "a");
        put(
            root,
            "etc/dracut.conf.d/a.conf",
            "# $(comment)\ninstall_items+=\" /opt/key /usr/bin/a \"\n"
        );
        let first = inputs(root);
        assert!(first.is_some());
        put(root, "opt/key", "changed");
        assert_ne!(inputs(root), first);

        // A directory elsewhere, and what a program says, are not followed.
        put(root, "etc/dracut.conf", "add_drivers+=\"$(drivers)\"\n");
        assert_eq!(inputs(root), None);
        put(root, "etc/dracut.conf", "install_items+=\" /opt \"\n");
        assert_eq!(inputs(root), None);
        put(root, "etc/dracut.conf", "install_items+=\" /etc \"\n");
        assert!(inputs(root).is_some());
    }

    #[test]
    fn a_file_is_current_until_it_or_its_inputs_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        put(root, "boot/i.img", "image");
        let output = root.join("boot/i.img");
        let current = |inputs: Option<&str>| {
            is_current(root, INITRAMFS, "K", inputs, &output)
        };
        assert!(!current(Some("a")));
        record(root, INITRAMFS, "K", Some("a"), &output);
        assert!(current(Some("a")));
        assert!(!current(Some("b")));
        assert!(!current(None));
        put(root, "boot/i.img", "damaged");
        assert!(!current(Some("a")));

        record(root, INITRAMFS, "K", Some("a"), &output);
        prune(root, &["K"]);
        assert!(current(Some("a")));
        prune(root, &["L"]);
        assert!(!current(Some("a")));

        record(root, INITRAMFS, "K", Some("a"), &output);
        record(root, INITRAMFS, "K", None, &output);
        assert!(!current(Some("a")), "made from something unknown");

        record(root, INITRAMFS, "K", Some("a"), &output);
        forget(root).expect("forget");
        assert!(!current(Some("a")));
        forget(root).expect("nothing to forget");
    }

    #[test]
    fn an_images_inputs_are_its_parts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        put(root, "boot/k", "kernel");
        put(root, "boot/i", "initramfs");
        let (kernel, initrd) = (root.join("boot/k"), root.join("boot/i"));
        let inputs = |args: &[&str]| {
            let args: Vec<String> =
                args.iter().map(|arg| (*arg).to_string()).collect();
            image_inputs(root, &kernel, &initrd, &args, None)
        };
        assert_eq!(inputs(&[]), None, "no ukify");
        put(root, "usr/bin/ukify", "1");
        put(root, "usr/lib/systemd/boot/efi/linuxx64.efi.stub", "1");
        let first = inputs(&["--cmdline=a"]);
        assert!(first.is_some());
        // Written again with the same content.
        put(root, "boot/k", "kernel");
        assert_eq!(inputs(&["--cmdline=a"]), first);
        assert_ne!(inputs(&["--cmdline=b"]), first);
        put(root, "usr/lib/systemd/boot/efi/linuxx64.efi.stub", "2");
        assert_ne!(inputs(&["--cmdline=a"]), first);
        put(root, "etc/systemd/ukify.conf", "[UKI]\nSplash=/a.bmp\n");
        assert_eq!(inputs(&["--cmdline=a"]), None);
    }
}
