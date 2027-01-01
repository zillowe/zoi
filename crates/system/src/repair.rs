//! What a system starts with, checked and put in order again: the files of
//! its kernels in `/boot`, the boot menu, the bootloader's own files and the
//! firmware's entry for it.
//!
//! [`check_boot`] only looks, [`repair_boot`] repairs what it found. Kernel
//! images, initramfs images, unified kernel images, the menu and signatures
//! are the kernel pipeline's work ([`crate::kernel`]); this adds the
//! bootloader's own files, which it takes as given. Every file is replaced by
//! a complete one at once, and nothing that is whole is made again: what it
//! would be made from may be what is damaged.
//!
//! It works on another system's root as on the running one: tools run inside
//! that root, for the disks it is on.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use zoi_core::utils::command_exists;

use crate::boot::{BootloaderManager, Grub2, Limine};
use crate::kernel::{self, BootSettings};
use crate::menu_check::Stops;
use crate::secure_boot::{
    self, LIMINE_SHARE_DIR, Loader, Policy, SYSTEMD_BOOT_DIR, Signature
};
use crate::shim;
use crate::uki::guest_path;

/// The mount points a system starts from or keeps its packages on.
const SYSTEM_MOUNTS: &[&str] = &[
    "/boot",
    "/boot/efi",
    "/efi",
    "/opt",
    "/usr",
    "/var",
    "/var/lib"
];

/// How a [`Fault`] is repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fix {
    /// The kernel pipeline does.
    Pipeline,
    /// The file is copied from its package.
    Copy {
        /// The packaged file.
        from: PathBuf,
        /// The one that is damaged.
        to: PathBuf
    },
    /// Limine's file for BIOS is copied, with the disk's first stages if they
    /// may be another version's.
    LimineStage {
        /// The packaged file.
        stage: PathBuf,
        /// The one on the boot partition.
        installed: PathBuf
    },
    /// `grub-install` runs with each of these arguments.
    Grub(Vec<Vec<String>>),
    /// `grub-mkconfig` writes this file (a host path).
    GrubMenu(PathBuf),
    /// The firmware gets an entry.
    Entry(FirmwareEntry)
}

impl Fix {
    /// What it does, for the user.
    fn describe(&self) -> String {
        match self {
            Self::Pipeline | Self::GrubMenu(_) => {
                "write the damaged boot files and the boot menu again"
                    .to_string()
            }
            Self::Copy { .. } | Self::LimineStage { .. } => {
                "copy the bootloader's files from its package".to_string()
            }
            Self::Grub(_) => "install GRUB again (grub-install)".to_string(),
            Self::Entry(entry) => format!(
                "add the boot entry '{}' to the computer's firmware",
                entry.label
            )
        }
    }
}

/// An entry of the firmware's boot menu.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FirmwareEntry {
    /// The disk with the EFI system partition.
    disk: String,
    /// The number of that partition.
    partition: String,
    /// The name of the entry.
    label: String,
    /// The bootloader, as the firmware names files.
    loader: String
}

/// Something wrong with what a system starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// What, for the user.
    pub text: String,
    /// How it is repaired; `None` when only the user can.
    fix: Option<Fix>
}

impl Fault {
    /// The fault `text`, which `fix` repairs.
    fn new(text: impl Into<String>, fix: Fix) -> Self {
        Self {
            text: text.into(),
            fix: Some(fix)
        }
    }

    /// The fault `text`, which cannot be repaired here.
    fn lasting(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            fix: None
        }
    }

    /// Whether [`repair_boot`] can do something about it.
    #[must_use]
    pub fn can_be_repaired(&self) -> bool {
        self.fix.is_some()
    }
}

/// What [`check_boot`] found.
#[derive(Debug, Default)]
pub struct BootCheck {
    /// What is wrong.
    pub faults: Vec<Fault>,
    /// What is worth telling, but nothing to repair.
    pub notes: Vec<String>,
    /// The kernels whose initramfs is damaged.
    broken: Vec<String>
}

impl BootCheck {
    /// What [`repair_boot`] would do, for the user.
    #[must_use]
    pub fn steps(&self) -> Vec<String> {
        let mut steps: Vec<String> = Vec::new();
        for fix in self.faults.iter().filter_map(|f| f.fix.as_ref()) {
            let step = fix.describe();
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
        steps
    }
}

/// The bootloader of a system, and where it is.
struct Place<'a> {
    /// The root of the system.
    root: &'a Path,
    /// The `efi_dir` of its `bootloader({...})`.
    efi_dir: Option<&'a str>,
    /// Its EFI system partition (a host path).
    esp: Option<PathBuf>,
    /// Whether its boot files are signed for Secure Boot.
    signed: bool,
    /// Whether `secure_boot({ shim = true })` has it start through shim. It
    /// also does where shim is set up already.
    shim: bool
}

/// Checks what the system under `root` starts with. `None` when nothing does:
/// a container.
#[must_use]
pub fn check_boot(root: &Path) -> Option<BootCheck> {
    if root == Path::new("/") && crate::security::in_container() {
        return None;
    }
    let mut check = BootCheck::default();
    let kernels = match kernel::installed_kernels(root) {
        Ok(kernels) => kernels,
        Err(e) => {
            check.faults.push(Fault::lasting(format!(
                "The installed kernels cannot be read: {e:#}"
            )));
            return Some(check);
        }
    };
    let boot = kernel::configured_boot(root);
    let bootloader =
        crate::boot::detect_bootloader_in(root, boot.bootloader.as_ref());
    if kernels.is_empty() && bootloader.is_err() {
        return None;
    }
    if let Some(problem) = &boot.problem {
        check.faults.push(Fault::lasting(problem.clone()));
        return Some(check);
    }
    let policy = Policy::for_root(root, boot.secure_boot.as_ref());
    if let Err(e) = policy.signing_key() {
        check.faults.push(Fault::lasting(format!("{e:#}")));
        return Some(check);
    }
    if kernels.is_empty() {
        check.faults.push(Fault::lasting(
            "No kernel is installed: install one, such as @core/linux"
        ));
    }
    for damage in kernel::kernel_damage(root, &kernels) {
        if damage.initramfs {
            check.broken.push(damage.version);
        }
        check.faults.push(Fault::new(damage.text, Fix::Pipeline));
    }
    match bootloader {
        Ok(bootloader) => {
            check_menu(
                root,
                &boot,
                &policy,
                &kernels,
                bootloader.as_ref(),
                &mut check
            );
            let efi_dir =
                boot.bootloader.as_ref().and_then(|b| b.efi_dir.as_deref());
            let place = Place {
                root,
                efi_dir,
                esp: secure_boot::esp_dir(root, efi_dir)
                    .or_else(|| mounted_esp(root)),
                signed: policy.sign,
                shim: policy.sign
                    && boot.secure_boot.as_ref().and_then(|s| s.shim)
                        == Some(true)
            };
            check_loader(
                &place,
                Loader::from_name(bootloader.name()),
                &mut check
            );
        }
        Err(e) => check.faults.push(Fault::lasting(format!(
            "The bootloader cannot be found: {e:#}"
        )))
    }
    Some(check)
}

/// Adds what is wrong with the menu of `bootloader`, and the unified kernel
/// images it starts, to `check`.
fn check_menu(
    root: &Path,
    boot: &BootSettings,
    policy: &Policy,
    kernels: &[String],
    bootloader: &dyn BootloaderManager,
    check: &mut BootCheck
) {
    for problem in crate::menu_check::problems(root, boot, policy.sign) {
        // The snapshots' entries are only written on the running system.
        if problem.stops == Stops::Snapshot && root != Path::new("/") {
            check.notes.push(problem.text);
        } else {
            check.faults.push(Fault::new(problem.text, Fix::Pipeline));
        }
    }
    let images = bootloader
        .uki_dir()
        .filter(|_| kernel::boots_images(bootloader, boot, policy.sign));
    if let Some(dir) = images {
        for version in kernels {
            let stem = format!("{}{version}", crate::uki::UKI_PREFIX);
            for image in crate::boot::counted_files(&dir, &stem, "efi") {
                let is_other = crate::unchanged::is_recorded(
                    root,
                    crate::unchanged::IMAGES,
                    version,
                    &image
                ) == Some(false);
                if is_other || image_damage(&image, b"").is_some() {
                    check.faults.push(Fault::new(
                        format!(
                            "{}, the unified kernel image of kernel \
                             {version}, is not the one Zoi made",
                            guest_path(root, &image).display()
                        ),
                        Fix::Pipeline
                    ));
                }
            }
        }
    }
    // What cannot be read is a problem of the menu already.
    let Ok(listed) = bootloader.listed() else {
        return;
    };
    for version in kernels {
        let is_listed = listed
            .iter()
            .any(|entry| !entry.snapshot && entry.version == *version);
        if !is_listed {
            check.faults.push(Fault::new(
                format!("The boot menu does not list kernel {version}"),
                Fix::Pipeline
            ));
        }
    }
}

/// Adds what is wrong with the files of `loader` itself, and with the
/// firmware's entry for it, to `check`.
fn check_loader(place: &Place<'_>, loader: Loader, check: &mut BootCheck) {
    let (started, marker) = match loader {
        Loader::SystemdBoot => {
            (check_systemd_boot(place, check), &b"systemd-boot"[..])
        }
        Loader::Limine => (check_limine(place, check), &b"Limine"[..]),
        Loader::Grub => (check_grub(place, check), &b"GRUB"[..]),
        Loader::Other => return
    };
    let (Some(esp), Some(started)) = (&place.esp, started) else {
        return;
    };
    let with_shim = shim::why_not(loader).is_none()
        && (place.shim || shim::is_beside(&started));
    let Some(started) = program_for_entry(esp, &started, with_shim) else {
        return;
    };
    // The firmware starts the default loader without an entry, unless it has
    // one for another system. The running system has just been started, so
    // only another one is taken to need it for that.
    if place.root == Path::new("/")
        && has_default_loader(esp, marker, with_shim)
    {
        return;
    }
    if let Some(entry) = missing_entry(place, loader, esp, &started) {
        check.faults.push(Fault::new(
            format!(
                "The computer's firmware has no boot entry for {}",
                guest_path(place.root, &started).display()
            ),
            Fix::Entry(entry)
        ));
    }
}

/// The program on the EFI system partition `esp` the firmware needs an entry
/// for to start the loader `own`: with `with_shim` shim beside it, as the
/// firmware may not know the key `own` is signed with. `None` when it needs
/// none, as it starts what is in `EFI/BOOT` by itself.
fn program_for_entry(
    esp: &Path,
    own: &Path,
    with_shim: bool
) -> Option<PathBuf> {
    if !with_shim {
        let default = esp.join("EFI/BOOT").join(efi_name("BOOT"));
        return (own != default).then(|| own.to_path_buf());
    }
    let dir = own.parent()?;
    (!shim::is_default_directory(esp, dir)).then(|| dir.join(shim::SHIM))
}

/// Whether what the firmware starts from `EFI/BOOT` on the EFI system
/// partition `esp` is the loader with `marker` in it: with `with_shim`, shim
/// with that loader beside it.
fn has_default_loader(esp: &Path, marker: &[u8], with_shim: bool) -> bool {
    let default = esp.join("EFI/BOOT").join(efi_name("BOOT"));
    if !with_shim {
        return image_damage(&default, marker).is_none();
    }
    let behind = default.with_file_name(shim::SECOND_STAGE);
    shim::is_beside(&behind)
        && image_damage(&default, b"").is_none()
        && image_damage(&behind, marker).is_none()
}

/// How files on an EFI system partition name this computer's architecture.
fn efi_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aa64",
        "x86" => "ia32",
        _ => "x64"
    }
}

/// The name of a default loader starting with `prefix`: `BOOTX64.EFI`.
fn efi_name(prefix: &str) -> String {
    format!("{prefix}{}.EFI", efi_arch().to_ascii_uppercase())
}

/// What is wrong with the EFI program at `path`, if anything: it has to be
/// complete and have `marker` in it.
fn image_damage(path: &Path, marker: &[u8]) -> Option<&'static str> {
    let Ok(bytes) = fs::read(path) else {
        return Some("is missing");
    };
    let is_whole = secure_boot::pe_certificate_table(&bytes).is_some_and(
        |(start, size)| {
            // The signature is the last part of a file.
            size == 0
                || usize::try_from(u64::from(start) + u64::from(size))
                    .is_ok_and(|end| end <= bytes.len())
        }
    );
    let is_marked = marker.is_empty()
        || bytes.windows(marker.len()).any(|part| part == marker);
    (!is_whole || !is_marked).then_some("is damaged")
}

/// The version systemd-boot says it is in its program, `bytes`.
fn loader_info(bytes: &[u8]) -> Option<&[u8]> {
    const START: &[u8] = b"#### LoaderInfo: ";
    const END: &[u8] = b" ####";

    let start = bytes.windows(START.len()).position(|part| part == START)?;
    let info = bytes.get(start + START.len()..)?;
    let end = info.windows(END.len()).position(|part| part == END)?;
    info.get(..end)
}

/// Whether the unsigned systemd-boot at `installed` says it is the version
/// of the packaged one, `source`, but is another file. An older or newer one
/// may be `bootctl`'s or another system's, and is left alone.
fn differs_from(source: &Path, installed: &Path) -> bool {
    let (Ok(source), Ok(installed)) = (fs::read(source), fs::read(installed))
    else {
        return false;
    };
    let is_unsigned = |bytes: &[u8]| {
        secure_boot::pe_certificate_table(bytes).is_some_and(|t| t.1 == 0)
    };
    source != installed
        && is_unsigned(&source)
        && is_unsigned(&installed)
        && loader_info(&source).is_some()
        && loader_info(&source) == loader_info(&installed)
}

/// Checks systemd-boot, and returns the program the firmware starts.
fn check_systemd_boot(
    place: &Place<'_>,
    check: &mut BootCheck
) -> Option<PathBuf> {
    let Some(esp) = &place.esp else {
        check.faults.push(no_esp());
        return None;
    };
    let name = format!("systemd-boot{}.efi", efi_arch());
    let packaged = in_root(place.root, SYSTEMD_BOOT_DIR).join(&name);
    let signed = packaged.with_file_name(format!("{name}.signed"));
    let source = if place.signed
        && secure_boot::file_signature(&signed) == Signature::Signed
    {
        signed
    } else {
        packaged
    };
    let marker = b"systemd-boot";
    let damage = |file: &Path| {
        image_damage(file, marker).or_else(|| {
            differs_from(&source, file)
                .then_some("is not the one of its package")
        })
    };
    let own = esp.join("EFI/systemd").join(&name);
    let default = esp.join("EFI/BOOT").join(efi_name("BOOT"));
    let own_damage = damage(&own);
    if let Some(wrong) = own_damage {
        check
            .faults
            .push(copied(place, &source, &own, "systemd-boot", wrong));
    }
    // Another system's is not touched, and it may never have been there.
    let is_ours = secure_boot::file_contains(&default, marker);
    if let Some(wrong) = damage(&default)
        && (is_ours || (own_damage.is_some() && !default.exists()))
    {
        check.faults.push(copied(
            place,
            &source,
            &default,
            "systemd-boot",
            wrong
        ));
    }
    check_signatures(place, std::slice::from_ref(&own), check);
    Some(own)
}

/// Checks Limine, and returns the program the firmware starts, unless it
/// starts from BIOS.
fn check_limine(place: &Place<'_>, check: &mut BootCheck) -> Option<PathBuf> {
    let root = place.root;
    let config = Limine::detect_in(root, place.efi_dir)
        .map(|limine| limine.config_path().to_path_buf())
        .or_else(|| {
            place.esp.as_ref().map(|esp| esp.join("limine/limine.conf"))
        })?;
    let bios = check_limine_stage(root, &config, check);
    let Some(esp) = &place.esp else {
        if !bios {
            check.faults.push(no_esp());
        }
        return None;
    };
    let mut programs = secure_boot::limine_binaries(esp);
    let own = esp.join("EFI/limine").join(efi_name("BOOT"));
    if programs.is_empty() {
        let is_efi =
            root == Path::new("/") && Path::new("/sys/firmware/efi").is_dir();
        if bios && !is_efi {
            return None;
        }
        // Beside its configuration, where the installer puts both.
        programs.push(
            config
                .parent()
                .filter(|dir| dir.starts_with(esp.join("EFI")))
                .map_or_else(|| own.clone(), |dir| dir.join(efi_name("BOOT")))
        );
    }
    let share = in_root(root, LIMINE_SHARE_DIR);
    for program in &programs {
        let name = program
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_uppercase())
            .unwrap_or_default();
        let source = share.join(name);
        // A signed one has the hash of its configuration in it.
        let wrong = image_damage(program, b"Limine").or_else(|| {
            (!place.signed
                && source.is_file()
                && !kernel::same_content(&source, program))
            .then_some("is not the one of its package")
        });
        if let Some(wrong) = wrong {
            check
                .faults
                .push(copied(place, &source, program, "Limine", wrong));
        }
    }
    programs
        .iter()
        .find(|program| **program == own)
        .or_else(|| programs.first())
        .cloned()
}

/// Checks the file Limine starts from BIOS with, beside `config`; returns
/// whether it does.
fn check_limine_stage(
    root: &Path,
    config: &Path,
    check: &mut BootCheck
) -> bool {
    let Some((stage, installed)) = crate::limine::bios_stage(root, config)
    else {
        return false;
    };
    check.notes.push(
        "Limine's boot code in the first sectors of the disk cannot be \
         checked. If the computer does not get to its menu, write it again \
         with 'limine bios-install' and the disk"
            .to_string()
    );
    if !kernel::same_content(&stage, &installed) {
        let shown = guest_path(root, &installed);
        let shown = shown.display();
        check.faults.push(if stage.is_file() {
            Fault::new(
                format!("{shown} is not the one of Limine's package"),
                Fix::LimineStage { stage, installed }
            )
        } else {
            Fault::lasting(format!(
                "{} is missing: install the limine package again",
                guest_path(root, &stage).display()
            ))
        });
    }
    true
}

/// Checks GRUB, and returns the program the firmware starts, unless it
/// starts from BIOS.
fn check_grub(place: &Place<'_>, check: &mut BootCheck) -> Option<PathBuf> {
    let root = place.root;
    let dir = if root.join("boot/grub2").is_dir() {
        root.join("boot/grub2")
    } else {
        root.join("boot/grub")
    };
    if Grub2::detect_in(root).is_none() && root != Path::new("/") {
        let menu = dir.join("grub.cfg");
        check.faults.push(Fault::new(
            format!("{} is missing", guest_path(root, &menu).display()),
            Fix::GrubMenu(menu)
        ));
    }
    if !starts_by_efi(root, &dir) {
        check_grub_bios(root, &dir, check);
        return None;
    }
    let Some(esp) = &place.esp else {
        check.faults.push(no_esp());
        return None;
    };
    let images = secure_boot::grub_images(root, esp);
    let id = zoi_core::utils::os_release_in(root)
        .and_then(|mut fields| fields.remove("ID"))
        .filter(|id| !id.is_empty() && !id.contains(['/', '\\']))
        .unwrap_or_else(|| "zoios".to_string());
    let own = esp.join("EFI").join(&id).join("grubx64.efi");
    let started = images.first().cloned().unwrap_or_else(|| own.clone());
    if place.signed {
        // Built with the menu in it, by the kernel pipeline.
        if images.is_empty() {
            check.faults.push(Fault::lasting(
                "GRUB's signed image is not on the EFI system partition, and \
                 it is not known where it was"
            ));
        }
        for image in &images {
            if let Some(wrong) = image_damage(image, b"GRUB") {
                let shown = guest_path(root, image);
                check.faults.push(Fault::new(
                    format!("GRUB: {} {wrong}", shown.display()),
                    Fix::Pipeline
                ));
            }
        }
        check_signatures(place, &images, check);
        return Some(started);
    }
    let mut args = vec![
        "--target=x86_64-efi".to_string(),
        format!("--efi-directory={}", guest_path(root, esp).display()),
        format!("--bootloader-id={id}"),
        "--no-nvram".to_string(),
    ];
    if started.starts_with(esp.join("EFI/BOOT")) {
        args.push("--removable".to_string());
    }
    let fix = Fix::Grub(vec![args]);
    let programs = if images.is_empty() { vec![own] } else { images };
    for program in &programs {
        if let Some(wrong) = image_damage(program, b"GRUB") {
            let shown = guest_path(root, program);
            check.faults.push(Fault::new(
                format!("GRUB: {} {wrong}", shown.display()),
                fix.clone()
            ));
        }
    }
    check_grub_modules(root, &dir.join("x86_64-efi"), fix, check);
    Some(started)
}

/// Whether GRUB, whose directory is `dir`, starts the system under `root` by
/// UEFI rather than BIOS.
fn starts_by_efi(root: &Path, dir: &Path) -> bool {
    if root == Path::new("/") {
        return Path::new("/sys/firmware/efi").is_dir();
    }
    dir.join("x86_64-efi").is_dir() || !dir.join("i386-pc").is_dir()
}

/// Checks the modules GRUB loads its menu with, in `dir`, which `fix` puts
/// there.
fn check_grub_modules(
    root: &Path,
    dir: &Path,
    fix: Fix,
    check: &mut BootCheck
) {
    let module = dir.join("normal.mod");
    if !fs::metadata(&module).is_ok_and(|module| module.len() > 0) {
        check.faults.push(Fault::new(
            format!(
                "GRUB: {} is missing or empty",
                guest_path(root, &module).display()
            ),
            fix
        ));
    }
}

/// Checks a GRUB that starts from BIOS, whose directory is `dir`.
fn check_grub_bios(root: &Path, dir: &Path, check: &mut BootCheck) {
    let disks = disks_of(&root.join("boot"));
    let sectors: Vec<(&String, bool)> = disks
        .iter()
        .filter_map(|disk| Some((disk, has_grub(disk)?)))
        .collect();
    if sectors.is_empty() {
        check.notes.push(
            "It cannot be told which disk GRUB starts from, so its boot code \
             there is not checked"
                .to_string()
        );
        return;
    }
    // A mirror's other disks may never have had it.
    let with_grub: Vec<&String> = sectors
        .iter()
        .filter(|(_, has)| *has)
        .map(|(disk, _)| *disk)
        .collect();
    let install = |disks: &[&String]| {
        Fix::Grub(
            disks
                .iter()
                .map(|disk| {
                    vec!["--target=i386-pc".to_string(), (*disk).clone()]
                })
                .collect()
        )
    };
    if with_grub.is_empty() {
        let all: Vec<&String> = sectors.iter().map(|(disk, _)| *disk).collect();
        let named: Vec<&str> = all.iter().map(|disk| disk.as_str()).collect();
        check.faults.push(Fault::new(
            format!("GRUB is not in the first sector of {}", named.join(", ")),
            install(&all)
        ));
        return;
    }
    check_grub_modules(root, &dir.join("i386-pc"), install(&with_grub), check);
}

/// Whether the first sector of `disk` has GRUB's boot code; `None` when it
/// cannot be read.
fn has_grub(disk: &str) -> Option<bool> {
    let mut sector = [0_u8; 512];
    fs::File::open(disk).ok()?.read_exact(&mut sector).ok()?;
    Some(sector.windows(4).any(|part| part == b"GRUB"))
}

/// Adds those of `programs` that have to be signed and are not to `check`.
fn check_signatures(
    place: &Place<'_>,
    programs: &[PathBuf],
    check: &mut BootCheck
) {
    if !place.signed {
        return;
    }
    for program in programs {
        if secure_boot::file_signature(program) == Signature::Unsigned {
            check.faults.push(Fault::new(
                format!(
                    "{} is not signed for Secure Boot",
                    guest_path(place.root, program).display()
                ),
                Fix::Pipeline
            ));
        }
    }
}

/// The fault of a system that needs an EFI system partition and has none.
fn no_esp() -> Fault {
    Fault::lasting(
        "The EFI system partition is not found: mount it where /etc/fstab or \
         efi_dir in system.lua has it"
    )
}

/// The fault that `file` of `loader` `wrong`, which copying the packaged file
/// `source` repairs.
fn copied(
    place: &Place<'_>,
    source: &Path,
    file: &Path,
    loader: &str,
    wrong: &str
) -> Fault {
    let shown = guest_path(place.root, file);
    let text = format!("{loader}: {} {wrong}", shown.display());
    if source.is_file() {
        Fault::new(
            text,
            Fix::Copy {
                from: source.to_path_buf(),
                to: file.to_path_buf()
            }
        )
    } else {
        Fault::lasting(format!(
            "{text}, and so is {} to copy it from",
            guest_path(place.root, source).display()
        ))
    }
}

/// `guest` (an absolute path inside the system) on the host.
fn in_root(root: &Path, guest: &str) -> PathBuf {
    root.join(guest.trim_start_matches('/'))
}

/// What `program` prints with `args`; `None` when it fails.
fn printed(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The value of `key` in a line of `lsblk --pairs` (`KEY="value"`), unless it
/// is empty.
fn pair<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split("\" ").find_map(|field| {
        let (name, value) = field.split_once("=\"")?;
        let value = value.trim_end_matches('"');
        (name.trim() == key && !value.is_empty()).then_some(value)
    })
}

/// The disks that the filesystem `dir` is on is made of.
fn disks_of(dir: &Path) -> Vec<String> {
    let dir = dir.to_string_lossy();
    let Some(source) = printed("findmnt", &["-nvo", "SOURCE", "-T", &dir])
    else {
        return Vec::new();
    };
    let args = ["-nlso", "NAME,TYPE", &source];
    let mut disks = Vec::new();
    for line in printed("lsblk", &args).unwrap_or_default().lines() {
        let mut fields = line.split_whitespace();
        if let (Some(name), Some("disk")) = (fields.next(), fields.next()) {
            let disk = format!("/dev/{name}");
            if !disks.contains(&disk) {
                disks.push(disk);
            }
        }
    }
    disks
}

/// The entry this computer's firmware misses to start the program `started`
/// of `loader` on the EFI system partition `esp`. `None` when it has one, or
/// needs none: the disk is one to carry around, or it cannot be told.
fn missing_entry(
    place: &Place<'_>,
    loader: Loader,
    esp: &Path,
    started: &Path
) -> Option<FirmwareEntry> {
    crate::limine::LoaderVariables::of_this_machine()?;
    if !command_exists("efibootmgr") {
        return None;
    }
    let mounted = esp.to_string_lossy();
    let source = printed("findmnt", &["-nvo", "SOURCE", "-M", &mounted])?;
    let about =
        printed("lsblk", &["-ndPo", "PKNAME,PARTN,PARTUUID,PTTYPE", &source])?;
    if pair(&about, "PTTYPE") != Some("gpt") {
        return None;
    }
    let disk = format!("/dev/{}", pair(&about, "PKNAME")?);
    let carried = printed("lsblk", &["-ndPo", "RM,TRAN", &disk])?;
    if pair(&carried, "RM") == Some("1")
        || pair(&carried, "TRAN") == Some("usb")
    {
        return None;
    }
    let path = started.strip_prefix(esp).ok()?.to_string_lossy();
    let program = format!("\\{}", path.replace('/', "\\"));
    let listing = printed("efibootmgr", &["-v"])?;
    if has_entry(&listing, pair(&about, "PARTUUID")?, &program) {
        return None;
    }
    let label = if loader == Loader::SystemdBoot {
        "Linux Boot Manager".to_string()
    } else {
        zoi_core::utils::os_release_in(place.root)
            .and_then(|mut fields| fields.remove("NAME"))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "ZoiOS".to_string())
    };
    Some(FirmwareEntry {
        disk,
        partition: pair(&about, "PARTN")?.to_string(),
        label,
        loader: program
    })
}

/// Whether `listing` (what `efibootmgr -v` prints) has an entry for a program
/// in the directory of `program` on the partition `uuid`. For shim it has to
/// be shim itself: the firmware may refuse the loader beside it.
fn has_entry(listing: &str, uuid: &str, program: &str) -> bool {
    let program = program.to_ascii_lowercase();
    let dir = program.rfind('\\').and_then(|end| program.get(..=end));
    let wanted = if program.ends_with(&format!("\\{}", shim::SHIM)) {
        Some(program.as_str())
    } else {
        dir
    };
    let uuid = uuid.to_ascii_lowercase();
    listing.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        let is_entry = line
            .strip_prefix("boot")
            .and_then(|rest| rest.get(..4))
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_hexdigit()));
        is_entry
            && line.contains(&uuid)
            && wanted.is_some_and(|wanted| line.contains(wanted))
    })
}

/// Repairs what `check` found in the system under `root`, as far as it can:
/// what fails does not stop the rest. The bootloader's files come first, as
/// the kernel pipeline signs them, and the firmware's entry last, when there
/// is something to start. Returns what failed. Whether it is repaired says
/// another [`check_boot`].
#[must_use]
pub fn repair_boot(root: &Path, check: &BootCheck) -> Vec<String> {
    let mut errors = Vec::new();
    let mut fixes: Vec<&Fix> = Vec::new();
    for fix in check.faults.iter().filter_map(|fault| fault.fix.as_ref()) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    for fix in &fixes {
        let done = match fix {
            Fix::Copy { from, to } => {
                crate::limine::copy_if_changed(from, to).map(|_| ())
            }
            Fix::LimineStage { stage, installed } => {
                crate::limine::repair_stage(root, stage, installed)
            }
            Fix::Grub(runs) => {
                runs.iter().try_for_each(|args| install_grub(root, args))
            }
            // Another root's menu is only written over an existing one.
            Fix::GrubMenu(menu) => zoi_core::atomic::write(menu, "", 0o600),
            Fix::Pipeline | Fix::Entry(_) => Ok(())
        };
        if let Err(e) = done {
            errors.push(format!("Failed to {}: {e:#}", fix.describe()));
        }
    }
    if fixes.iter().any(|fix| !matches!(fix, Fix::Entry(_))) {
        errors.extend(run_pipeline(root, &check.broken));
    }
    for fix in fixes {
        match fix {
            // It was not written after all.
            Fix::GrubMenu(menu)
                if fs::metadata(menu).is_ok_and(|menu| menu.len() == 0) =>
            {
                let _ = fs::remove_file(menu);
            }
            Fix::Entry(entry) => {
                if let Err(e) = add_entry(entry) {
                    errors.push(format!("Failed to {}: {e:#}", fix.describe()));
                }
            }
            _ => {}
        }
    }
    errors
}

/// Runs the kernel pipeline in the system under `root`, making the initramfs
/// images of the kernels `broken` again, and returns what failed. What it did
/// is printed.
fn run_pipeline(root: &Path, broken: &[String]) -> Vec<String> {
    let boot = kernel::configured_boot(root);
    let report = match kernel::repair_all_in(root, &boot, broken) {
        Ok(report) => report,
        Err(e) => return vec![format!("{e:#}")]
    };
    report.print();
    let mut errors = report.errors;
    if errors.is_empty()
        && root == Path::new("/")
        && let Ok(snapshots) = crate::snapshot::SnapshotManager::detect(
            &crate::snapshot::SystemRunner
        )
        && let Err(e) = snapshots.boot_files_written()
    {
        errors.push(format!("{e:#}"));
    }
    errors
}

/// Runs `grub-install` with `args` in the system under `root`.
fn install_grub(root: &Path, args: &[String]) -> Result<()> {
    let mut command = Command::new("grub-install");
    command.args(args);
    if !kernel::run_in_root(root, &mut command)? {
        bail!("grub-install failed");
    }
    Ok(())
}

/// Adds `entry` to this computer's firmware, as the first one.
fn add_entry(entry: &FirmwareEntry) -> Result<()> {
    let output = Command::new("efibootmgr")
        .args(["--quiet", "--create", "--disk", &entry.disk])
        .args(["--part", &entry.partition, "--label", &entry.label])
        .args(["--loader", &entry.loader])
        .output()
        .context("running efibootmgr")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// A filesystem in a `/proc/mounts` or `/etc/fstab`.
struct Mount {
    /// Where it is mounted.
    target: PathBuf,
    /// Its type.
    kind: String,
    /// Its options.
    options: String
}

/// The filesystems `text`, a `/proc/mounts` or `/etc/fstab`, names.
fn mounts_of(text: &str) -> Vec<Mount> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            Some(Mount {
                target: fields.next()?.replace("\\040", " ").into(),
                kind: fields.next()?.to_string(),
                options: fields.next().unwrap_or_default().to_string()
            })
        })
        .collect()
}

/// The EFI system partition that is mounted in the system under `root` where
/// one usually is, also when it is empty.
fn mounted_esp(root: &Path) -> Option<PathBuf> {
    let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
    let mounts = mounts_of(&mounts);
    ["/efi", "/boot/efi", "/boot"]
        .into_iter()
        .map(|dir| in_root(root, dir))
        .find(|dir| {
            mounts
                .iter()
                .any(|mount| mount.target == *dir && mount.kind == "vfat")
        })
}

/// Why the system under `root` cannot be checked and repaired as it is: a
/// partition of it is not mounted, so that its files would be missed and
/// written to a place where they are hidden later, or it cannot be written,
/// which does not matter to `only_look`.
#[must_use]
pub fn obstacles(root: &Path, only_look: bool) -> Vec<String> {
    let boot = kernel::configured_boot(root).bootloader;
    let mut places: Vec<String> = SYSTEM_MOUNTS
        .iter()
        .map(|place| (*place).to_string())
        .collect();
    if let Some(boot) = boot {
        places.extend(boot.efi_dir);
        places.extend(boot.xbootldr_dir);
    }
    for place in &places {
        // Mounts it, if it is mounted when it is needed.
        let _ = fs::read_dir(in_root(root, place));
    }
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let fstab = fs::read_to_string(root.join("etc/fstab")).unwrap_or_default();
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut found = not_mounted(&root, &places, &fstab, &mounts);
    if !only_look && is_read_only(&root, &mounts) {
        found.push(format!(
            "{} is mounted read-only. Mount it again to write to it: mount -o \
             remount,rw {}",
            root.display(),
            root.display()
        ));
    }
    found
}

/// Those of `places` that `fstab` has a filesystem for, but `mounts` has not
/// in the system under `root`, as messages.
fn not_mounted(
    root: &Path,
    places: &[String],
    fstab: &str,
    mounts: &str
) -> Vec<String> {
    let mounts = mounts_of(mounts);
    mounts_of(fstab)
        .into_iter()
        .filter(|wanted| {
            places.iter().any(|place| wanted.target == Path::new(place))
        })
        .filter_map(|wanted| {
            let here = in_root(root, &wanted.target.to_string_lossy());
            let is_mounted = mounts
                .iter()
                .any(|mount| mount.target == here && mount.kind != "autofs");
            (!is_mounted).then(|| {
                format!(
                    "The partition or subvolume for {} (in /etc/fstab) is not \
                     mounted. Mount it at {}",
                    wanted.target.display(),
                    here.display()
                )
            })
        })
        .collect()
}

/// Whether the filesystem `root` is on is read-only in `mounts`.
fn is_read_only(root: &Path, mounts: &str) -> bool {
    mounts_of(mounts)
        .iter()
        .filter(|mount| root.starts_with(&mount.target))
        // The last one at a place covers those before.
        .max_by_key(|mount| mount.target.components().count())
        .is_some_and(|mount| mount.options.split(',').any(|o| o == "ro"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// An EFI program with `text` in it, and a signature of `size` bytes at
    /// `start`.
    fn program(text: &str, (start, size): (u32, u32)) -> Vec<u8> {
        let mut bytes = vec![0_u8; 1024];
        let mut put = |at: usize, value: &[u8]| {
            if let Some(slot) = bytes.get_mut(at..at + value.len()) {
                slot.copy_from_slice(value);
            }
        };
        let optional = 0x80 + 24;
        put(0, b"MZ");
        put(0x3c, &0x80_u32.to_le_bytes());
        put(0x80, b"PE\0\0");
        put(optional, &0x20b_u16.to_le_bytes());
        put(optional + 108, &16_u32.to_le_bytes());
        put(optional + 144, &start.to_le_bytes());
        put(optional + 148, &size.to_le_bytes());
        put(600, text.as_bytes());
        bytes
    }

    /// Writes `content` to `file` below `root`.
    fn write(root: &Path, file: &str, content: impl AsRef<[u8]>) {
        let file = root.join(file);
        fs::create_dir_all(file.parent().expect("a directory"))
            .expect("directory");
        fs::write(file, content).expect("write");
    }

    /// The system under `root`, with its EFI system partition at `/boot`.
    fn place(root: &Path) -> Place<'_> {
        Place {
            root,
            efi_dir: Some("/boot"),
            esp: Some(root.join("boot")),
            signed: false,
            shim: false
        }
    }

    #[test]
    fn programs_cut_short_or_of_another_loader_are_damaged() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("loader.efi");
        let damage = |bytes: &[u8]| {
            fs::write(&file, bytes).expect("write");
            image_damage(&file, b"Limine")
        };
        assert_eq!(damage(&program("Limine 9", (0, 0))), None);
        assert_eq!(damage(&program("Limine 9", (1000, 24))), None);
        for bytes in [
            Vec::new(),
            b"Limine".to_vec(),
            program("GRUB", (0, 0)),
            program("Limine 9", (1000, 25))
        ] {
            assert_eq!(damage(&bytes), Some("is damaged"));
        }
        fs::remove_file(&file).expect("remove");
        assert_eq!(image_damage(&file, b"Limine"), Some("is missing"));
    }

    #[test]
    fn systemd_boot_is_copied_from_its_package() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let packaged =
            program("#### LoaderInfo: systemd-boot 259 ####", (0, 0));
        let name = format!("systemd-boot{}.efi", efi_arch());
        let own = format!("boot/EFI/systemd/{name}");
        let default = format!("boot/EFI/BOOT/{}", efi_name("BOOT"));
        write(root, &format!("usr/lib/systemd/boot/efi/{name}"), &packaged);
        let faults = || {
            let mut check = BootCheck::default();
            check_systemd_boot(&place(root), &mut check);
            check.faults
        };
        // Both are gone, as after the partition was formatted.
        assert_eq!(faults().len(), 2, "{:?}", faults());
        let mut check = BootCheck::default();
        check_systemd_boot(&place(root), &mut check);
        for fault in &check.faults {
            let Some(Fix::Copy { from, to }) = &fault.fix else {
                panic!("{fault:?}");
            };
            crate::limine::copy_if_changed(from, to).expect("copied");
        }
        assert_eq!(fs::read(root.join(&own)).expect("own"), packaged);
        assert_eq!(fs::read(root.join(&default)).expect("default"), packaged);
        assert_eq!(faults(), Vec::new());

        // Another system's default loader stays, and so does an older one.
        write(root, &default, program("GRUB", (0, 0)));
        let older = program("#### LoaderInfo: systemd-boot 258 ####", (0, 0));
        write(root, &own, older);
        assert_eq!(faults(), Vec::new());

        let mut changed = packaged.clone();
        if let Some(last) = changed.last_mut() {
            *last = 1;
        }
        write(root, &own, changed);
        let found = faults();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found.iter().all(Fault::can_be_repaired), "{found:?}");

        fs::remove_dir_all(root.join("usr")).expect("remove");
        fs::remove_file(root.join(&own)).expect("remove");
        let found = faults();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!found.iter().any(Fault::can_be_repaired), "{found:?}");
    }

    #[test]
    fn limine_is_looked_for_where_it_starts_from() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let share = "usr/share/limine";
        let name = efi_name("BOOT");
        let packaged = program("Limine 9", (0, 0));
        write(root, &format!("{share}/{name}"), &packaged);
        write(root, &format!("{share}/limine-bios.sys"), "stage");
        write(root, "boot/EFI/limine/limine.conf", "timeout: 3\n");
        let look = || {
            let mut check = BootCheck::default();
            let started = check_limine(&place(root), &mut check);
            (check.faults, started)
        };
        let own = root.join("boot/EFI/limine").join(&name);
        let (faults, started) = look();
        assert_eq!(started, Some(own.clone()));
        assert_eq!(faults.len(), 1, "{faults:?}");
        fs::write(&own, &packaged).expect("write");
        assert_eq!(look(), (Vec::new(), Some(own.clone())));

        // Another one starts from BIOS, and misses only its own file.
        fs::remove_dir_all(root.join("boot/EFI")).expect("remove");
        write(root, "boot/limine/limine.conf", "timeout: 3\n");
        let stage = root.join(share).join("limine-bios.sys");
        crate::limine::record_current(root, &stage).expect("record");
        let (faults, started) = look();
        assert_eq!(started, None);
        assert_eq!(faults.len(), 1, "{faults:?}");
        // The code on the disk is of this version, so it is left alone.
        let installed = root.join("boot/limine/limine-bios.sys");
        crate::limine::repair_stage(root, &stage, &installed)
            .expect("repaired");
        assert_eq!(look(), (Vec::new(), None));
    }

    #[test]
    fn a_grub_that_lost_its_files_is_installed_again() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "etc/os-release", "ID=parlex\n");
        write(root, "boot/grub/grub.cfg", "menu");
        let look = || {
            let mut check = BootCheck::default();
            check_grub(&place(root), &mut check);
            check.faults
        };
        let found = look();
        assert_eq!(found.len(), 2, "{found:?}");
        let args = [
            "--target=x86_64-efi",
            "--efi-directory=/boot",
            "--bootloader-id=parlex",
            "--no-nvram"
        ]
        .map(String::from)
        .to_vec();
        for fault in found {
            assert_eq!(fault.fix, Some(Fix::Grub(vec![args.clone()])));
        }
        write(root, "boot/grub/x86_64-efi/normal.mod", "module");
        write(root, "boot/EFI/parlex/grubx64.efi", program("GRUB", (0, 0)));
        assert_eq!(look(), Vec::new());
        fs::remove_file(root.join("boot/grub/grub.cfg")).expect("remove");
        let found = look();
        assert!(
            matches!(
                found.as_slice(),
                [Fault {
                    fix: Some(Fix::GrubMenu(_)),
                    ..
                }]
            ),
            "{found:?}"
        );
    }

    #[test]
    fn a_firmware_entry_is_known_by_its_partition_and_directory() {
        let uuid = "0fc63daf-8483-4772-8e79-3d69d8477de4";
        let listing =
            "BootCurrent: 0001\nBootOrder: 0001,0002\nBoot0001* Linux Boot \
             Manager\tHD(1,GPT,0FC63DAF-8483-4772-8E79-3D69D8477DE4,0x800,\
             0x100000)/\\EFI\\systemd\\systemd-bootx64.efi\nBoot0002* \
             Other\tHD(1,GPT,11111111-8483-4772-8e79-3d69d8477de4,0x800,\
             0x1000)/File(\\EFI\\limine\\BOOTX64.EFI)\n";
        let own = "\\EFI\\systemd\\systemd-bootx64.efi";
        assert!(has_entry(listing, uuid, own));
        assert!(!has_entry(listing, uuid, "\\EFI\\limine\\BOOTX64.EFI"));
        assert!(!has_entry("", uuid, own));
        // The firmware may not start the loader beside shim.
        let shim = "\\EFI\\systemd\\shimx64.efi";
        assert!(!has_entry(listing, uuid, shim));
        let listing =
            listing.replace("systemd\\systemd-bootx64", "systemd\\shimx64");
        assert!(has_entry(&listing, uuid, shim));
    }

    /// The program that needs an entry of the firmware to start `loader` of
    /// the system under `root`, whose `EFI/BOOT` can start it if `default`.
    fn needed(root: &Path, loader: Loader, default: bool) -> Option<PathBuf> {
        let mut check = BootCheck::default();
        let (place, esp) = (place(root), root.join("boot"));
        let (own, marker) = if loader == Loader::Grub {
            (check_grub(&place, &mut check), &b"GRUB"[..])
        } else {
            (check_systemd_boot(&place, &mut check), &b"systemd-boot"[..])
        };
        let own = own.expect("a loader");
        let with_shim = shim::is_beside(&own);
        assert_eq!(has_default_loader(&esp, marker, with_shim), default);
        let program = program_for_entry(&esp, &own, with_shim)?;
        Some(program.strip_prefix(esp).expect("on it").to_path_buf())
    }

    // shim and GRUB are only known by their x86-64 names.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn systemd_boot_behind_shim_is_started_by_shim() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let loader = program("systemd-boot", (0, 0));
        let other = program("shim", (0, 0));
        let own = "boot/EFI/systemd";
        write(root, &format!("{own}/systemd-bootx64.efi"), &loader);
        let needed = |default| needed(root, Loader::SystemdBoot, default);
        let plain = Some(PathBuf::from("EFI/systemd/systemd-bootx64.efi"));
        assert_eq!(needed(false), plain);
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &loader);
        assert_eq!(needed(true), plain);

        // The firmware may refuse a default loader without shim.
        write(root, &format!("{own}/mmx64.efi"), &other);
        let shim = Some(PathBuf::from("EFI/systemd/shimx64.efi"));
        assert_eq!(needed(false), shim);
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &other);
        write(root, "boot/EFI/BOOT/mmx64.efi", &other);
        // Another system's.
        write(root, "boot/EFI/BOOT/grubx64.efi", program("GRUB", (0, 0)));
        assert_eq!(needed(false), shim);
        write(root, "boot/EFI/BOOT/grubx64.efi", &loader);
        assert_eq!(needed(true), shim);

        // It is set up here, even when the loader is gone.
        fs::remove_file(root.join(own).join("systemd-bootx64.efi"))
            .expect("remove");
        assert_eq!(needed(true), shim);
    }

    #[test]
    fn grub_behind_shim_is_started_by_shim() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "etc/os-release", "ID=parlex\n");
        write(root, "boot/grub/x86_64-efi/normal.mod", "module");
        let grub = program("GRUB", (0, 0));
        write(root, "boot/EFI/parlex/grubx64.efi", &grub);
        let needed = |default| needed(root, Loader::Grub, default);
        assert_eq!(
            needed(false),
            Some(PathBuf::from("EFI/parlex/grubx64.efi"))
        );
        write(root, "boot/EFI/parlex/mmx64.efi", "MokManager");
        assert_eq!(
            needed(false),
            Some(PathBuf::from("EFI/parlex/shimx64.efi"))
        );
    }

    // shim and GRUB are only known by their x86-64 names.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_removable_grub_needs_no_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(root, "etc/os-release", "ID=parlex\n");
        write(root, "boot/grub/x86_64-efi/normal.mod", "module");
        let grub = program("GRUB", (0, 0));
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &grub);
        let needed = |default| needed(root, Loader::Grub, default);
        assert_eq!(needed(true), None);

        // shim is the default loader, and GRUB, which Zoi built, beside it.
        write(root, "boot/EFI/BOOT/grubx64.efi", &grub);
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", program("shim", (0, 0)));
        write(root, "boot/EFI/BOOT/mmx64.efi", "MokManager");
        let record = "image /boot/EFI/BOOT/grubx64.efi\n";
        write(root, "var/lib/zoi/secure-boot/grub-images", record);
        assert_eq!(needed(true), None);
    }

    #[test]
    fn pairs_of_lsblk_are_read() {
        let line =
            "PKNAME=\"nvme0n1\" PARTN=\"1\" PARTUUID=\"\" PTTYPE=\"gpt\"";
        assert_eq!(pair(line, "PKNAME"), Some("nvme0n1"));
        assert_eq!(pair(line, "PARTN"), Some("1"));
        assert_eq!(pair(line, "PARTUUID"), None);
        assert_eq!(pair(line, "PTTYPE"), Some("gpt"));
        assert_eq!(pair(line, "TRAN"), None);
    }

    #[test]
    fn partitions_that_are_not_mounted_are_named() {
        let places = ["/boot".to_string(), "/var".to_string()];
        let fstab = "# <device> <dir>\nUUID=1 / btrfs subvol=@ 0 0\nUUID=2 \
                     /boot vfat umask=0077 0 2\nUUID=1 /home btrfs \
                     subvol=@home 0 0\n";
        let root = Path::new("/mnt");
        let mounts = "/dev/sda2 /mnt btrfs rw,subvol=/@ 0 0\n";
        let found = not_mounted(root, &places, fstab, mounts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found.iter().all(|text| text.contains("/mnt/boot")));
        let waiting = format!("{mounts}systemd-1 /mnt/boot autofs rw 0 0\n");
        assert_eq!(not_mounted(root, &places, fstab, &waiting).len(), 1);
        let mounted = format!("{waiting}/dev/sda1 /mnt/boot vfat rw 0 0\n");
        assert_eq!(
            not_mounted(root, &places, fstab, &mounted),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_read_only_root_is_told_from_what_is_around_it() {
        let mounts =
            "overlay / overlay rw 0 0\n/dev/sda2 /mnt ext4 ro,relatime 0 0\n";
        assert!(is_read_only(Path::new("/mnt"), mounts));
        assert!(!is_read_only(Path::new("/"), mounts));
        assert!(!is_read_only(Path::new("/other"), mounts));
        let again = format!("{mounts}/dev/sda2 /mnt ext4 rw 0 0\n");
        assert!(!is_read_only(Path::new("/mnt"), &again));
    }
}
