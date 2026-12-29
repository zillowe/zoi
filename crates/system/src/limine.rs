//! Limine beyond its boot entries: its theme, the EFI variables naming what
//! the next boots start, and its own files on the boot partition.
//!
//! The entries themselves are written by [`crate::boot::Limine`].

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use crate::secure_boot::{LIMINE_SHARE_DIR, blake2b_hex};

/// Where themes are installed, each in a directory with a [`THEME_FILE`].
pub const THEMES_DIR: &str = "/usr/share/limine/themes";

/// A theme's options, as in `limine.conf`. Its files are named relative to
/// it.
pub const THEME_FILE: &str = "theme.conf";

/// The directory beside `limine.conf` a theme's files are copied to, as
/// Limine only reads the boot partition.
pub const THEME_COPY_DIR: &str = "theme";

/// The options of a theme that name a file.
const FILE_OPTIONS: [&str; 2] = ["wallpaper", "term_font"];

/// The kernel being tried, and the title of the one to go back to: a line
/// each.
const TRIAL_FILE: &str = "var/lib/zoi/limine-trial";

/// The line added to it once the kernel is known not to have booted.
const TRIAL_FAILED: &str = "failed";

/// The line of a kernel for which the hidden menu is shown until it has
/// started, where Limine has no variables to try it once (BIOS).
const MENU_SHOWN: &str = "menu shown";

/// The BLAKE2B hashes of the Limine files the boot partition's were made
/// from.
const FILES_STAMP: &str = "var/lib/zoi/limine-files";

/// The unit confirming that a kernel on trial booted.
pub const CONFIRM_UNIT: &str = "zoi-limine-boot-success.service";

/// The vendor GUID of the Boot Loader Interface's variables.
const LOADER_GUID: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// Non-volatile, readable by the bootloader and the running system.
const EFI_ATTRIBUTES: u32 = 0x7;

/// An installed theme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Its directory (a host path).
    pub dir: PathBuf,
    /// Its options, in order.
    pub options: Vec<(String, String)>
}

/// The theme `name` of the system under `root`: when unset the first
/// installed one by name, when empty none.
///
/// # Errors
///
/// Returns an error if `name` is not installed, or a theme cannot be read.
pub fn theme(root: &Path, name: Option<&str>) -> Result<Option<Theme>> {
    let themes = root.join(THEMES_DIR.trim_start_matches('/'));
    let dir = match name {
        Some("") => return Ok(None),
        Some(name) if name.contains('/') || name.starts_with('.') => {
            bail!("'{name}' is not the name of a Limine theme")
        }
        Some(name) => {
            let dir = themes.join(name);
            if !dir.join(THEME_FILE).is_file() {
                bail!("the Limine theme '{name}' is not in {THEMES_DIR}");
            }
            dir
        }
        None => {
            let mut installed: Vec<PathBuf> = fs::read_dir(&themes)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|dir| dir.join(THEME_FILE).is_file())
                .collect();
            installed.sort();
            match installed.into_iter().next() {
                Some(dir) => dir,
                None => return Ok(None)
            }
        }
    };
    let file = dir.join(THEME_FILE);
    let text = fs::read_to_string(&file)
        .with_context(|| format!("reading {}", file.display()))?;
    Ok(Some(Theme {
        options: global_options(&text),
        dir
    }))
}

/// The global options of a `limine.conf`: the `name: value` lines before
/// its first entry.
#[must_use]
pub fn global_options(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .take_while(|line| !line.starts_with('/'))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| {
            (name.trim().to_ascii_lowercase(), value.trim().to_string())
        })
        .collect()
}

impl Theme {
    /// Its options as `limine.conf` lines, without those in `set` (the
    /// user's own). Its files are copied beside the configuration, into
    /// `dir`, and named by `path`. A copy has a hash of its content in its
    /// name: the configuration in use keeps the files it names until the new
    /// one is in place (then see [`prune_copies`]).
    ///
    /// # Errors
    ///
    /// Returns an error if a file is missing or cannot be copied.
    pub fn install(
        &self,
        dir: &Path,
        set: &[(String, String)],
        path: impl Fn(&Path) -> Result<String>
    ) -> Result<String> {
        let mut lines = String::new();
        for (name, value) in &self.options {
            if set.iter().any(|(own, _)| own == name) {
                continue;
            }
            // `boot():/...` names a file that is already in place.
            if !FILE_OPTIONS.contains(&name.as_str()) || value.contains(':') {
                let _ = writeln!(lines, "{name}: {value}");
                continue;
            }
            let file = Path::new(value)
                .file_name()
                .ok_or_else(|| anyhow!("{name}: '{value}' is not a file"))?;
            let from = self.dir.join(value);
            let copy = dir.join(copy_name(file, &blake2b_hex(&from)?));
            copy_if_changed(&from, &copy)?;
            let _ = writeln!(lines, "{name}: {}", path(&copy)?);
        }
        Ok(lines)
    }
}

/// The name of the copy of a theme's file named `file` with the content
/// `hash`: `parlex-0123456789abcdef.png`.
fn copy_name(file: &std::ffi::OsStr, hash: &str) -> String {
    let file = Path::new(file);
    let hash = hash.get(..16).unwrap_or(hash);
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    match file.extension() {
        Some(ext) => format!("{stem}-{hash}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{hash}")
    }
}

/// Deletes the copies of theme files in `dir` which the configuration `text`,
/// now in place, does not name: they would pile up on a small partition.
pub(crate) fn prune_copies(dir: &Path, text: &str) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !text.contains(&name) && entry.path().is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Copies `from` to `to` unless they are the same, never leaving half a
/// file at `to`. Returns whether it was copied.
fn copy_if_changed(from: &Path, to: &Path) -> Result<bool> {
    if crate::kernel::same_content(from, to) {
        return Ok(false);
    }
    let staged = copy_beside(from, to)?;
    fs::rename(&staged, to)
        .with_context(|| format!("writing {}", to.display()))?;
    zoi_core::atomic::sync_renamed(to);
    Ok(true)
}

/// Copies `from` beside `to`, onto the disk, and returns the copy.
fn copy_beside(from: &Path, to: &Path) -> Result<PathBuf> {
    let new = fs::read(from)
        .with_context(|| format!("reading {}", from.display()))?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut staged = to.as_os_str().to_owned();
    staged.push(".zoi-new");
    let staged = PathBuf::from(staged);
    fs::write(&staged, new)
        .and_then(|()| fs::File::open(&staged)?.sync_all())
        .with_context(|| format!("writing {}", staged.display()))?;
    Ok(staged)
}

/// The Boot Loader Interface's EFI variables, which Limine reads.
#[derive(Debug, Clone)]
pub struct LoaderVariables {
    /// Where efivarfs is mounted.
    dir: PathBuf
}

impl LoaderVariables {
    /// Those of this machine, when it booted with UEFI.
    #[must_use]
    pub fn of_this_machine() -> Option<Self> {
        let dir = PathBuf::from("/sys/firmware/efi/efivars");
        fs::read_dir(&dir)
            .ok()?
            .next()
            .is_some()
            .then_some(Self { dir })
    }

    /// Those in `dir`.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The file of the variable `name`.
    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}-{LOADER_GUID}"))
    }

    /// Makes `file` changeable: the kernel protects variables it does not
    /// know from being changed by accident.
    fn unprotect(file: &Path) {
        if file.exists() {
            let _ = Command::new("chattr")
                .arg("-i")
                .arg(file)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    /// Sets the variable `name` to the text `value`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be written.
    pub fn set(&self, name: &str, value: &str) -> Result<()> {
        use std::io::Write as _;

        let file = self.file(name);
        let mut data = EFI_ATTRIBUTES.to_le_bytes().to_vec();
        for unit in value.encode_utf16().chain([0]) {
            data.extend(unit.to_le_bytes());
        }
        Self::unprotect(&file);
        // A variable is set by a single write of all of it.
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&file)
            .and_then(|mut f| f.write_all(&data))
            .with_context(|| format!("setting the EFI variable {name}"))
    }

    /// Removes the variable `name`, if it is set.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be removed.
    pub fn clear(&self, name: &str) -> Result<()> {
        let file = self.file(name);
        Self::unprotect(&file);
        match fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e)
                .with_context(|| format!("removing the EFI variable {name}")),
            _ => Ok(())
        }
    }

    /// Makes only the next boot start the entry titled `title`.
    ///
    /// # Errors
    ///
    /// Returns an error if Limine cannot find such a title through the
    /// variable, or it cannot be set.
    pub fn boot_once(&self, title: &str) -> Result<()> {
        self.set("LoaderEntryOneShot", &entry_path(title)?)
    }
}

/// How Limine's variables name the top-level entry titled `title`: `/`,
/// `\` and `#` are escaped. Limine only takes ASCII there.
///
/// # Errors
///
/// Returns an error if `title` has other characters or is too long.
pub fn entry_path(title: &str) -> Result<String> {
    if !title.is_ascii() || title.len() > 200 {
        bail!("Limine cannot be told to start '{title}'");
    }
    let mut path = String::new();
    for c in title.chars() {
        if matches!(c, '/' | '\\' | '#') {
            path.push('\\');
        }
        path.push(c);
    }
    Ok(path)
}

/// The version the running kernel names itself (`uname -r`).
#[must_use]
pub fn running_kernel() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Whether the first of `titles` (version and menu title), the default, is
/// new since `before` (versions) and gets a trial, with the `running`
/// kernel to go back to. Returns the titles to try and to go back to.
#[must_use]
pub fn trial<'a>(
    before: &[String],
    titles: &'a [(String, String)],
    running: &str
) -> Option<(&'a str, &'a str)> {
    let (default, title) = titles.first()?;
    if default == running || before.is_empty() || before.contains(default) {
        return None;
    }
    let (_, fallback) = titles.iter().find(|(v, _)| v == running)?;
    Some((title, fallback))
}

/// Tries the kernel `version` titled `title` at the next boot: the boots
/// after it start `fallback`, unless [`confirm`] finds that it booted.
///
/// # Errors
///
/// Returns an error if a variable or file cannot be written.
pub fn start_trial(
    root: &Path,
    variables: &LoaderVariables,
    version: &str,
    title: &str,
    fallback: &str
) -> Result<()> {
    let record = root.join(TRIAL_FILE);
    if let Some(parent) = record.parent() {
        fs::create_dir_all(parent)?;
    }
    install_confirm_unit(root)?;
    // On the disk before the variables: without it, a kernel that boots
    // would never become the default.
    zoi_core::atomic::write(
        &record,
        format!("{version}\n{fallback}\n"),
        0o644
    )?;
    // The way back comes first: a failure in between is harmless.
    variables.set("LoaderEntryDefault", &entry_path(fallback)?)?;
    variables.boot_once(title)
}

/// Whether kernel `version` was tried and is known not to have booted.
#[must_use]
pub fn trial_failed(root: &Path, version: &str) -> bool {
    fs::read_to_string(root.join(TRIAL_FILE)).is_ok_and(|text| {
        text.lines().next() == Some(version)
            && text.lines().any(|line| line == TRIAL_FAILED)
    })
}

/// What became of a kernel on trial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trial {
    /// None was on trial, or its failure was already told.
    None,
    /// It booted, and is the default now.
    Booted(String),
    /// It is not the running one: this kernel stays the default.
    Failed(String)
}

/// Judges a trial by `running`, the kernel that booted. A failed one is
/// told once, and stays recorded: started again and booting, it becomes the
/// default after all.
///
/// # Errors
///
/// Returns an error if the variable or the record cannot be changed.
pub fn confirm(
    root: &Path,
    variables: &LoaderVariables,
    running: &str
) -> Result<Trial> {
    let record = root.join(TRIAL_FILE);
    let Ok(text) = fs::read_to_string(&record) else {
        return Ok(Trial::None);
    };
    let version = text.lines().next().unwrap_or_default().to_string();
    if version == running {
        variables.clear("LoaderEntryDefault")?;
        fs::remove_file(&record)
            .with_context(|| format!("removing {}", record.display()))?;
        return Ok(Trial::Booted(version));
    }
    if text.lines().any(|line| line == TRIAL_FAILED) {
        return Ok(Trial::None);
    }
    zoi_core::atomic::write(&record, format!("{text}{TRIAL_FAILED}\n"), 0o644)?;
    Ok(Trial::Failed(version))
}

/// This boot, as the kernel names it.
pub(crate) fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_string())
        .unwrap_or_default()
}

/// Has the hidden menu shown until the kernel `version`, whose files changed
/// during the boot `boot`, has started ([`confirm_shown`]). `limine.conf` is
/// for the caller to write.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub(crate) fn show_menu_until(
    root: &Path,
    version: &str,
    boot: &str
) -> Result<()> {
    install_confirm_unit(root)?;
    zoi_core::atomic::write(
        &root.join(TRIAL_FILE),
        format!("{version}\n{MENU_SHOWN}\nboot {boot}\n"),
        0o644
    )
}

/// The kernel the hidden menu is shown for, if it is.
#[must_use]
pub fn menu_shown_for(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(TRIAL_FILE)).ok()?;
    let mut lines = text.lines();
    let version = lines.next()?.to_string();
    lines.any(|line| line == MENU_SHOWN).then_some(version)
}

/// Hides the menu again at the next write of `limine.conf`.
///
/// # Errors
///
/// Returns an error if the record cannot be removed.
pub(crate) fn hide_menu(root: &Path) -> Result<()> {
    let record = root.join(TRIAL_FILE);
    fs::remove_file(&record)
        .with_context(|| format!("removing {}", record.display()))
}

/// Judges a kernel the menu is shown for by `running`, the kernel that
/// started in the boot `boot`, as [`confirm`] does. The boot in which its
/// files changed says nothing about them. [`Trial::Booted`] leaves the record
/// for [`hide_menu`].
///
/// # Errors
///
/// Returns an error if the record cannot be changed.
pub(crate) fn confirm_shown(
    root: &Path,
    running: &str,
    boot: &str
) -> Result<Trial> {
    let Some(version) = menu_shown_for(root) else {
        return Ok(Trial::None);
    };
    let record = root.join(TRIAL_FILE);
    let text = fs::read_to_string(&record)
        .with_context(|| format!("reading {}", record.display()))?;
    if text.lines().any(|line| line == format!("boot {boot}")) {
        return Ok(Trial::None);
    }
    if version == running {
        return Ok(Trial::Booted(version));
    }
    if text.lines().any(|line| line == TRIAL_FAILED) {
        return Ok(Trial::None);
    }
    zoi_core::atomic::write(&record, format!("{text}{TRIAL_FAILED}\n"), 0o644)?;
    Ok(Trial::Failed(version))
}

/// The unit running `zoi system boot confirm` once the system is up.
#[must_use]
pub fn confirm_unit() -> String {
    // One string a line: a formatter that wraps them must not split a "\n".
    [
        "# Written by Zoi: makes a new kernel the default once it has booted.",
        "[Unit]",
        "Description=Confirm that the new kernel booted",
        "After=multi-user.target graphical.target boot-complete.target",
        // One of them.
        &format!("ConditionPathExists=|/{TRIAL_FILE}"),
        &format!("ConditionPathExists=|/{}", crate::kernel::PREVIOUS_FILE),
        "",
        "[Service]",
        "Type=oneshot",
        "ExecStart=/usr/bin/zoi system boot confirm",
        "",
        "[Install]",
        "WantedBy=multi-user.target",
        ""
    ]
    .join("\n")
}

/// Writes and enables [`CONFIRM_UNIT`] in the system under `root`.
pub(crate) fn install_confirm_unit(root: &Path) -> Result<()> {
    let units = root.join("etc/systemd/system");
    let wants = units.join("multi-user.target.wants");
    fs::create_dir_all(&wants)
        .with_context(|| format!("creating {}", wants.display()))?;
    let unit = units.join(CONFIRM_UNIT);
    zoi_core::atomic::write(&unit, confirm_unit(), 0o644)?;
    let link = wants.join(CONFIRM_UNIT);
    if link.symlink_metadata().is_err() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            Path::new("/etc/systemd/system").join(CONFIRM_UNIT),
            &link
        )
        .with_context(|| format!("enabling {CONFIRM_UNIT}"))?;
    }
    Ok(())
}

/// Whether the boot partition's copy of the packaged file `pristine` is
/// recorded as made from it.
#[must_use]
pub fn is_current(root: &Path, pristine: &Path) -> bool {
    let Some(line) = stamp_line(pristine) else {
        return false;
    };
    fs::read_to_string(root.join(FILES_STAMP))
        .is_ok_and(|stamp| stamp.lines().any(|l| l == line))
}

/// The record of `pristine`: its name and hash.
fn stamp_line(pristine: &Path) -> Option<String> {
    let name = pristine.file_name()?.to_string_lossy().into_owned();
    Some(format!("{name} {}", blake2b_hex(pristine).ok()?))
}

/// Records that the boot partition's copy of `pristine` is made from it.
///
/// # Errors
///
/// Returns an error if the record cannot be written.
pub fn record_current(root: &Path, pristine: &Path) -> Result<()> {
    let line = stamp_line(pristine)
        .ok_or_else(|| anyhow!("reading {}", pristine.display()))?;
    let name = line.split(' ').next().unwrap_or_default().to_string();
    let path = root.join(FILES_STAMP);
    let mut stamp: String = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.split(' ').next() != Some(name.as_str()))
        .fold(String::new(), |all, l| all + l + "\n");
    stamp.push_str(&line);
    stamp.push('\n');
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, stamp)
        .with_context(|| format!("writing {}", path.display()))
}

/// Brings Limine's own files on the boot partition up to the installed
/// package: its EFI executables on the ESP at `esp`, unless `signed` (then
/// [`crate::secure_boot::enroll_limine`] does), and on the running system
/// its BIOS stages, beside `config`. Returns what was replaced.
///
/// # Errors
///
/// Returns an error if a file cannot be replaced, or `limine bios-install`
/// fails.
pub fn update_files(
    root: &Path,
    esp: Option<&Path>,
    config: &Path,
    signed: bool
) -> Result<Vec<String>> {
    let share = root.join(LIMINE_SHARE_DIR.trim_start_matches('/'));
    let mut updated = Vec::new();
    if let Some(esp) = esp.filter(|_| !signed) {
        for binary in crate::secure_boot::limine_binaries(esp) {
            let name = binary
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_uppercase())
                .unwrap_or_default();
            let pristine = share.join(&name);
            if pristine.is_file() && copy_if_changed(&pristine, &binary)? {
                updated.push(binary.display().to_string());
            }
        }
    }
    let stage = share.join("limine-bios.sys");
    let Some(installed) = config
        .parent()
        .map(|dir| dir.join("limine-bios.sys"))
        .filter(|file| file.is_file() && stage.is_file())
    else {
        return Ok(updated);
    };
    // The stages in the disk's first sectors only read their own version of
    // this file: both are replaced, or neither.
    if root != Path::new("/") || is_current(root, &stage) {
        return Ok(updated);
    }
    // Before anything is replaced.
    bios_disk(&installed)?;
    let disk = replace_stages(&stage, &installed, write_stages)?;
    record_current(root, &stage)?;
    updated.push(format!("{} and {disk}", installed.display()));
    Ok(updated)
}

/// Replaces `installed` with `stage`, both a `limine-bios.sys`, and has
/// `write` write the disk's first stages, which only read their own version
/// of it, on whatever path: a power cut between the two leaves a disk that
/// does not start. So the new file is on the disk before, only its name
/// changes after `write`, and then both are synced at once. When `write`
/// fails, `installed` is as before.
fn replace_stages(
    stage: &Path,
    installed: &Path,
    write: impl FnOnce(&Path) -> Result<String>
) -> Result<String> {
    let staged = copy_beside(stage, installed)?;
    let disk = write(installed).inspect_err(|_| {
        let _ = fs::remove_file(&staged);
    })?;
    fs::rename(&staged, installed).with_context(|| {
        format!(
            "Limine's boot code on {disk} is new, but {} is not: copy {} \
             there before the next boot",
            installed.display(),
            stage.display()
        )
    })?;
    sync_disk(&disk);
    zoi_core::atomic::sync_renamed(installed);
    Ok(disk)
}

/// Waits until what was written to `disk` itself is on it. Failing is not
/// reported: it is written, and `limine-bios.sys` has to follow.
fn sync_disk(disk: &str) {
    let _ = fs::File::open(disk).and_then(|file| file.sync_all());
}

/// [`write_stages`], and waits until they are on the disk.
///
/// # Errors
///
/// Returns an error if [`write_stages`] does.
pub(crate) fn install_stages(installed: &Path) -> Result<String> {
    let disk = write_stages(installed)?;
    sync_disk(&disk);
    Ok(disk)
}

/// Writes Limine's BIOS stages to the disk `installed` (its
/// `limine-bios.sys`) is on, and returns that disk.
///
/// # Errors
///
/// Returns an error if the disk cannot be told, or `limine bios-install`
/// fails.
fn write_stages(installed: &Path) -> Result<String> {
    let (disk, partition) = bios_disk(installed)?;
    let mut command = Command::new("limine");
    command.arg("bios-install").arg(&disk);
    if let Some(number) = partition {
        command.arg(number.to_string());
    }
    if !zoi_core::process::outlive_terminal(&mut command)
        .status()
        .context("running limine")?
        .success()
    {
        bail!(
            "limine bios-install {disk} failed: run it again before the next \
             boot"
        );
    }
    Ok(disk)
}

/// The disk `file` is on, and the number of its BIOS boot partition when it
/// has one.
fn bios_disk(file: &Path) -> Result<(String, Option<u32>)> {
    let query = |program: &str, args: &[&str]| -> Result<String> {
        let out = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("running {program}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let file = file.to_string_lossy();
    let source = query("findmnt", &["-n", "-o", "SOURCE", "-T", &file])?;
    let parent = query("lsblk", &["-n", "-d", "-o", "PKNAME", &source])?;
    if parent.is_empty() {
        bail!("cannot tell which disk {file} is on");
    }
    let disk = format!("/dev/{parent}");
    let table = query("lsblk", &["-n", "-l", "-o", "PARTN,PARTTYPE", &disk])?;
    Ok((disk, bios_boot_partition(&table)))
}

/// The number of the BIOS boot partition in `lsblk -nlo PARTN,PARTTYPE`
/// output.
fn bios_boot_partition(table: &str) -> Option<u32> {
    table.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let number = fields.next()?.parse().ok()?;
        fields
            .next()?
            .eq_ignore_ascii_case("21686148-6449-6e6f-744e-656564454649")
            .then_some(number)
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A root with the theme `parlex`.
    fn themed() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("usr/share/limine/themes/parlex");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            dir.join(THEME_FILE),
            "# Colours\nwallpaper: parlex.png\nBackdrop: \
             232530\nterm_font_scale: 2x2\n/Entry\nquiet: yes\n"
        )
        .expect("theme.conf");
        fs::write(dir.join("parlex.png"), "image").expect("image");
        root
    }

    #[test]
    fn a_theme_is_found_named_or_turned_off() {
        let root = themed();
        let found = theme(root.path(), None).expect("theme").expect("one");
        assert_eq!(found.options.len(), 3, "{found:?}");
        assert_eq!(
            theme(root.path(), Some("parlex")).expect("theme"),
            Some(found)
        );
        assert_eq!(theme(root.path(), Some("")).expect("none"), None);
        assert!(theme(root.path(), Some("other")).is_err());
        assert!(theme(root.path(), Some("../parlex")).is_err());
        let empty = tempfile::tempdir().expect("temp dir");
        assert_eq!(theme(empty.path(), None).expect("none"), None);
    }

    #[test]
    fn a_themes_files_are_copied_and_the_users_options_win() {
        let root = themed();
        let found = theme(root.path(), None).expect("theme").expect("one");
        let dir = root.path().join("boot/theme");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("old.png"), "old").expect("old");
        let own = global_options("backdrop: 000000\n");
        let lines = found
            .install(&dir, &own, |p| {
                Ok(format!(
                    "boot():/theme/{}",
                    p.file_name().unwrap_or_default().to_string_lossy()
                ))
            })
            .expect("install");
        let hash = blake2b_hex(&found.dir.join("parlex.png")).expect("hash");
        let copy = copy_name("parlex.png".as_ref(), &hash);
        assert!(copy.len() == 27 && copy.starts_with("parlex-"), "{copy}");
        assert_eq!(
            lines,
            format!("wallpaper: boot():/theme/{copy}\nterm_font_scale: 2x2\n")
        );
        assert_eq!(fs::read_to_string(dir.join(&copy)).expect("copy"), "image");
        // The configuration in use may still name the old one.
        assert!(dir.join("old.png").exists());
        prune_copies(&dir, &lines);
        assert!(!dir.join("old.png").exists());
        assert!(dir.join(&copy).exists());
    }

    #[test]
    fn variables_hold_attributes_and_utf16() {
        let dir = tempfile::tempdir().expect("temp dir");
        let variables = LoaderVariables::in_dir(dir.path());
        variables.boot_once("A #1").expect("set");
        let data =
            fs::read(variables.file("LoaderEntryOneShot")).expect("file");
        assert_eq!(
            data, b"\x07\0\0\0A\0 \0\\\0#\x001\0\0\0",
            "attributes, then the escaped title"
        );
        variables.clear("LoaderEntryOneShot").expect("clear");
        variables.clear("LoaderEntryOneShot").expect("clear again");
        assert!(variables.boot_once("Pärlex").is_err());
    }

    #[test]
    fn only_a_new_kernel_is_tried_with_the_running_one_to_go_back_to() {
        let titles = [("7.2-1", "P 7.2-1"), ("7.1-1", "P 7.1-1")]
            .map(|(v, t)| (v.to_string(), t.to_string()));
        let before = ["7.1-1".to_string()];
        assert_eq!(
            trial(&before, &titles, "7.1-1"),
            Some(("P 7.2-1", "P 7.1-1"))
        );
        // Not new, no way back, the first installation.
        assert_eq!(trial(&["7.2-1".to_string()], &titles, "7.1-1"), None);
        assert_eq!(trial(&before, &titles, "7.2-1"), None);
        assert_eq!(trial(&before, &titles, "6.0-1"), None);
        assert_eq!(trial(&[], &titles, "7.1-1"), None);
    }

    #[test]
    fn a_trial_ends_with_the_kernel_that_booted() {
        let root = tempfile::tempdir().expect("temp dir");
        let vars = tempfile::tempdir().expect("temp dir");
        let variables = LoaderVariables::in_dir(vars.path());
        let start = || {
            start_trial(root.path(), &variables, "7.2-1", "P 7.2", "P 7.1")
                .expect("trial");
        };
        assert_eq!(
            confirm(root.path(), &variables, "7.1-1").expect("none"),
            Trial::None
        );
        start();
        assert!(variables.file("LoaderEntryOneShot").is_file());
        assert_eq!(
            confirm(root.path(), &variables, "7.2-1").expect("booted"),
            Trial::Booted("7.2-1".to_string())
        );
        assert!(!variables.file("LoaderEntryDefault").exists());
        start();
        assert_eq!(
            confirm(root.path(), &variables, "7.1-1").expect("failed"),
            Trial::Failed("7.2-1".to_string())
        );
        // It is not tried again by itself.
        assert!(trial_failed(root.path(), "7.2-1"));
        assert!(!trial_failed(root.path(), "7.3-1"));
        // The kernel that works stays the default.
        assert!(variables.file("LoaderEntryDefault").is_file());
        // Told once; started again and booting, it is the default.
        assert_eq!(
            confirm(root.path(), &variables, "7.1-1").expect("told"),
            Trial::None
        );
        assert_eq!(
            confirm(root.path(), &variables, "7.2-1").expect("later"),
            Trial::Booted("7.2-1".to_string())
        );
        assert!(!variables.file("LoaderEntryDefault").exists());
        assert!(!root.path().join(TRIAL_FILE).exists());
        let unit = root.path().join("etc/systemd/system").join(CONFIRM_UNIT);
        let unit = fs::read_to_string(unit).expect("unit");
        assert!(
            unit.contains("ConditionPathExists=|/var/lib/zoi/limine-trial\n"),
            "{unit}"
        );
        assert!(unit.contains("\n\n[Service]\nType=oneshot\n"), "{unit}");
    }

    #[test]
    fn a_shown_menu_waits_for_its_kernel_to_start() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let judge = |running: &str, boot: &str| {
            confirm_shown(root, running, boot).expect("judged")
        };
        assert_eq!(judge("7.2-1", "a"), Trial::None);
        show_menu_until(root, "7.2-1", "a").expect("shown");
        assert_eq!(menu_shown_for(root).as_deref(), Some("7.2-1"));
        let unit = root.join("etc/systemd/system").join(CONFIRM_UNIT);
        assert!(unit.is_file());
        // Only its initramfs changed: it runs, but did not start with it.
        assert_eq!(judge("7.2-1", "a"), Trial::None);
        // Another one started. Told once, and the menu stays.
        assert_eq!(judge("7.1-1", "b"), Trial::Failed("7.2-1".to_string()));
        assert_eq!(judge("7.1-1", "c"), Trial::None);
        assert_eq!(menu_shown_for(root).as_deref(), Some("7.2-1"));
        assert_eq!(judge("7.2-1", "d"), Trial::Booted("7.2-1".to_string()));
        hide_menu(root).expect("hidden");
        assert_eq!(menu_shown_for(root), None);

        // A trial with EFI variables is none of these.
        let vars = tempfile::tempdir().expect("temp dir");
        let variables = LoaderVariables::in_dir(vars.path());
        start_trial(root, &variables, "7.3-1", "P 7.3", "P 7.2")
            .expect("trial");
        assert_eq!(menu_shown_for(root), None);
        assert_eq!(judge("7.3-1", "e"), Trial::None);
    }

    #[test]
    fn the_executable_follows_the_package() {
        let root = tempfile::tempdir().expect("temp dir");
        let share = root.path().join("usr/share/limine");
        let esp = root.path().join("boot");
        fs::create_dir_all(&share).expect("mkdir");
        fs::create_dir_all(esp.join("EFI/limine")).expect("mkdir");
        fs::write(share.join("BOOTX64.EFI"), "Limine 2").expect("new");
        let installed = esp.join("EFI/limine/BOOTX64.EFI");
        fs::write(&installed, "Limine 1").expect("old");
        let config = esp.join("EFI/limine/limine.conf");
        let update = |signed| {
            update_files(root.path(), Some(&esp), &config, signed)
                .expect("update")
        };
        assert_eq!(update(true).len(), 0, "enrolling replaces a signed one");
        assert_eq!(update(false).len(), 1);
        assert_eq!(fs::read_to_string(&installed).expect("file"), "Limine 2");
        assert_eq!(update(false), Vec::<String>::new());

        let pristine = share.join("BOOTX64.EFI");
        assert!(!is_current(root.path(), &pristine));
        record_current(root.path(), &pristine).expect("record");
        assert!(is_current(root.path(), &pristine));
        fs::write(&pristine, "Limine 3").expect("newer");
        assert!(!is_current(root.path(), &pristine));
    }

    #[test]
    fn a_failed_bios_install_keeps_the_file_its_stages_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (stage, installed) = (
            dir.path().join("new.sys"),
            dir.path().join("limine-bios.sys")
        );
        fs::write(&stage, "Limine 2").expect("new");
        fs::write(&installed, "Limine 1").expect("old");
        let read = || fs::read_to_string(&installed).expect("file");
        let failed = replace_stages(&stage, &installed, |_| {
            assert_eq!(read(), "Limine 1");
            bail!("no room")
        });
        assert_eq!(failed.expect_err("failed").to_string(), "no room");
        assert_eq!(read(), "Limine 1");
        let new = dir.path().join("limine-bios.sys.zoi-new");
        assert!(!new.exists());
        let disk = replace_stages(&stage, &installed, |_| {
            // Ready: only its name is still to change.
            assert_eq!(fs::read_to_string(&new).expect("new"), "Limine 2");
            Ok(dir.path().join("disk").display().to_string())
        });
        disk.expect("installed");
        assert_eq!(read(), "Limine 2");
        assert!(!new.exists());
    }

    #[test]
    fn the_bios_boot_partition_is_found() {
        let table = "\n1 21686148-6449-6E6F-744E-656564454649\n2 \
                     c12a7328-f81f-11d2-ba4b-00a0c93ec93b\n";
        assert_eq!(bios_boot_partition(table), Some(1));
        assert_eq!(bios_boot_partition("1 0x83\n"), None);
    }
}
