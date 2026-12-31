//! Secure Boot through shim: for firmware that keeps its own keys.
//!
//! shim is a small loader Microsoft signed, so firmware with the keys of its
//! manufacturer starts it. It then starts what is signed with a key the
//! machine's owner enrolled in shim's own list (the Machine Owner Key, MOK).
//! `mokutil --import` asks for that, and shim's `MokManager` confirms it at
//! the next start, in front of the computer, with a one-time password. The
//! key is the one the boot chain is signed with anyway
//! ([`crate::secure_boot`]), so kernels and modules need nothing else.
//!
//! shim starts `grubx64.efi` beside it, whatever loader that is, and refuses
//! one without a `.sbat` section. GRUB and systemd-boot have one, Limine does
//! not ([`why_not`]).
//!
//! On the EFI partition ([`place`]):
//!
//! - systemd-boot: `EFI/systemd/shimx64.efi`, with `grubx64.efi` a copy of the
//!   signed `systemd-bootx64.efi`; the same in `EFI/BOOT`, where the default
//!   loader was systemd-boot;
//! - GRUB: shim beside its image `grubx64.efi`; in `EFI/BOOT` (removable media)
//!   shim is `BOOTX64.EFI` itself;
//! - `MokManager` (`mmx64.efi`) beside each shim, and the certificate as
//!   [`ESP_CERTIFICATE`], so `MokManager` can also enroll it from the disk.
//!
//! The kernel pipeline does this again after every change, so an update of
//! the loader reaches the copy shim starts.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;

use crate::secure_boot::{
    Loader, SecureBootState, Signature, SigningKey, file_contains,
    file_signature
};

/// Where the shim package keeps its files, inside the system.
pub(crate) const SHARE_DIR: &str = "/usr/share/shim-signed";

/// shim, in the package and beside the loader it starts.
pub const SHIM: &str = "shimx64.efi";

/// `MokManager`, which shim starts from its own directory.
const MOK_MANAGER: &str = "mmx64.efi";

/// The loader shim starts from its own directory.
pub const SECOND_STAGE: &str = "grubx64.efi";

/// The loader firmware starts without a boot entry.
const DEFAULT_LOADER: &str = "BOOTX64.EFI";

/// shim's `fallback`: with it in `EFI/BOOT`, shim makes boot entries instead
/// of starting [`SECOND_STAGE`].
const FALLBACK: &str = "fbx64.efi";

/// The certificate shim has to know, inside the system, as `mokutil` takes it
/// (DER).
pub const CERTIFICATE: &str = "/var/lib/zoi/secure-boot/mok.cer";

/// The certificate on the EFI partition, for `MokManager`'s "Enroll key from
/// disk".
const ESP_CERTIFICATE: &str = "MOK.cer";

/// The GUID of shim's variables.
const SHIM_GUID: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";

/// The GUID of the firmware's key databases (`db`).
const DATABASE_GUID: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";

/// fwupd's settings that override those of its package, inside the system.
const FWUPD_CONFIG: &str = "/var/etc/fwupd/fwupd.conf";

/// The section of [`FWUPD_CONFIG`] for updates the firmware installs.
const FWUPD_SECTION: &str = "[uefi_capsule]";

/// The setting that keeps fwupd from starting its application with shim.
const FWUPD_SETTING: &str = "DisableShimForSecureBoot";

/// Why shim cannot start `loader`; `None` when it can.
#[must_use]
pub fn why_not(loader: Loader) -> Option<&'static str> {
    match loader {
        Loader::SystemdBoot | Loader::Grub => None,
        Loader::Limine => Some(
            "shim cannot start Limine: it only starts a loader with an .sbat \
             section, by which it recognizes versions with a known hole, and \
             Limine has none"
        ),
        Loader::Other => Some("shim is only set up with systemd-boot and GRUB")
    }
}

/// The key a loader needs, as shim sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    /// shim or the firmware knows it.
    Enrolled,
    /// `MokManager` asks for it at the next start.
    Waiting,
    /// Neither: what it signs does not start under Secure Boot.
    Missing
}

impl KeyState {
    /// The state, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Enrolled => "enrolled",
            Self::Waiting => {
                "waiting to be confirmed in MokManager at the next start"
            }
            Self::Missing => "not enrolled"
        }
    }
}

/// The certificate in `pem`, as the bytes it encodes (DER).
fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "-----BEGIN CERTIFICATE-----")
        .skip(1)
        .take_while(|line| *line != "-----END CERTIFICATE-----")
        .collect();
    if body.is_empty() {
        bail!("it has no certificate");
    }
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .context("its certificate is damaged")
}

/// The certificate of `key` in the system under `root`, as DER.
///
/// # Errors
///
/// Returns an error if it cannot be read or is no certificate.
pub fn certificate(root: &Path, key: &SigningKey) -> Result<Vec<u8>> {
    let path = root.join(key.cert.strip_prefix("/").unwrap_or(&key.cert));
    let shown = || format!("reading {}", key.cert.display());
    let bytes = fs::read(&path).with_context(shown)?;
    // `db.crt` may be in that form already.
    if bytes.first() == Some(&0x30) {
        return Ok(bytes);
    }
    let pem = String::from_utf8(bytes).with_context(shown)?;
    pem_to_der(&pem).with_context(shown)
}

/// The files in `dir` whose name starts with `prefix` and, after digits only,
/// ends with `suffix`: shim splits long lists into `MokListRT`,
/// `MokListRT1`...
fn numbered(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(prefix))
                .and_then(|rest| rest.strip_suffix(suffix))
                .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|entry| entry.path())
        .collect()
}

/// Whether the machine whose EFI directory (`/sys/firmware/efi`) is `efi_dir`
/// knows the certificate `der`.
#[must_use]
pub fn key_state_in(efi_dir: &Path, der: &[u8]) -> KeyState {
    let variables = efi_dir.join("efivars");
    let has = |files: Vec<PathBuf>| files.iter().any(|f| file_contains(f, der));
    let shim = format!("-{SHIM_GUID}");
    let database = variables.join(format!("db-{DATABASE_GUID}"));
    if has(numbered(&efi_dir.join("mok-variables"), "MokListRT", ""))
        || has(numbered(&variables, "MokListRT", &shim))
        || has(vec![database])
    {
        KeyState::Enrolled
    } else if has(numbered(&variables, "MokNew", &shim)) {
        KeyState::Waiting
    } else {
        KeyState::Missing
    }
}

/// [`key_state_in`] this machine, for `key` of the system under `root`.
///
/// # Errors
///
/// Returns an error if the certificate cannot be read.
pub fn key_state(root: &Path, key: &SigningKey) -> Result<KeyState> {
    let der = certificate(root, key)?;
    Ok(key_state_in(Path::new("/sys/firmware/efi"), &der))
}

/// How the owner has the key enrolled.
#[must_use]
pub fn enroll_advice() -> String {
    format!(
        "run `sudo mokutil --import {CERTIFICATE}`, choose a one-time \
         password, restart, and confirm it in MokManager (\"Enroll MOK\")"
    )
}

/// Why the running system would not start again, when the firmware checks
/// signatures and knows nothing of `key`.
#[must_use]
pub fn missing_key_warning(
    state: SecureBootState,
    key: &SigningKey
) -> Option<String> {
    if state != SecureBootState::Enabled
        || key_state(Path::new("/"), key).ok()? != KeyState::Missing
    {
        return None;
    }
    Some(format!(
        "Secure Boot is on, and the key that signs this system is not \
         enrolled, so it may not start again: {}, or turn Secure Boot off in \
         the firmware's settings",
        enroll_advice()
    ))
}

/// A file to put on the EFI partition.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    /// Where it comes from.
    source: PathBuf,
    /// Where it goes.
    output: PathBuf
}

/// Whether the last part of `path` is `name`, in any case, as FAT has it.
fn is_named(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(name))
}

/// Whether `dir` is `EFI/BOOT` of the EFI partition `esp`.
pub(crate) fn is_default_directory(esp: &Path, dir: &Path) -> bool {
    is_named(dir, "BOOT")
        && dir.parent().is_some_and(|parent| parent == esp.join("EFI"))
}

/// The directories of the EFI partition `esp` shim is set up in for `loader`
/// (whose images are `grub_images`, for GRUB), with a note for one that is
/// left out.
///
/// # Errors
///
/// Returns an error if the loader is not where shim can start it.
fn directories(
    loader: Loader,
    esp: &Path,
    grub_images: &[PathBuf]
) -> Result<(Vec<PathBuf>, Option<String>)> {
    let default = esp.join("EFI/BOOT");
    let has_fallback = default.join(FALLBACK).is_file();
    match loader {
        Loader::SystemdBoot => {
            let own = esp.join("EFI/systemd");
            if !own.join("systemd-bootx64.efi").is_file() {
                bail!("systemd-boot is not installed on the EFI partition");
            }
            let marker = b"systemd-boot";
            let ours = file_contains(&default.join(DEFAULT_LOADER), marker)
                || file_contains(&default.join(SECOND_STAGE), marker);
            Ok(match (ours, has_fallback) {
                (true, false) => (vec![own, default], None),
                (true, true) => (
                    vec![own],
                    Some(format!(
                        "EFI/BOOT stays as it is: another system's {FALLBACK} \
                         is there"
                    ))
                ),
                (false, _) => (vec![own], None)
            })
        }
        Loader::Grub => {
            if grub_images.is_empty() {
                bail!("GRUB is not installed on the EFI partition");
            }
            let mut dirs = Vec::new();
            for image in grub_images {
                let dir = image.parent().unwrap_or(esp).to_path_buf();
                if !is_named(image, SECOND_STAGE) {
                    bail!(
                        "shim only starts a GRUB image named {SECOND_STAGE}, \
                         and {} is not: install GRUB again",
                        image.display()
                    );
                }
                if is_default_directory(esp, &dir) && has_fallback {
                    bail!(
                        "shim would not start GRUB from EFI/BOOT: another \
                         system's {FALLBACK} is there"
                    );
                }
                dirs.push(dir);
            }
            Ok((dirs, None))
        }
        Loader::Limine | Loader::Other => {
            bail!("{}", why_not(loader).unwrap_or_default())
        }
    }
}

/// The files of shim in `dir` on the EFI partition `esp`, in the order they
/// are written: shim last, once what it starts is there.
fn placements(
    root: &Path,
    loader: Loader,
    esp: &Path,
    dir: &Path
) -> Vec<Placement> {
    let share = root.join(SHARE_DIR.trim_start_matches('/'));
    let mut files = vec![Placement {
        source: share.join(MOK_MANAGER),
        output: dir.join(MOK_MANAGER)
    }];
    if loader == Loader::SystemdBoot {
        files.push(Placement {
            source: esp.join("EFI/systemd/systemd-bootx64.efi"),
            output: dir.join(SECOND_STAGE)
        });
    }
    let name = if is_default_directory(esp, dir) {
        DEFAULT_LOADER
    } else {
        SHIM
    };
    files.push(Placement {
        source: share.join(SHIM),
        output: dir.join(name)
    });
    files
}

/// Whether shim is set up on the EFI partition `esp` to start `loader`.
#[must_use]
pub fn is_placed(root: &Path, loader: Loader, esp: &Path) -> bool {
    let images = grub_images(root, loader, esp);
    directories(loader, esp, &images).is_ok_and(|(dirs, _)| {
        dirs.iter().any(|dir| dir.join(MOK_MANAGER).is_file())
    })
}

/// Whether shim is set up beside the loader `program` of this system, which
/// can be gone.
pub(crate) fn is_beside(program: &Path) -> bool {
    program.with_file_name(MOK_MANAGER).is_file()
}

/// GRUB's images on the EFI partition `esp`, when it is `loader`.
fn grub_images(root: &Path, loader: Loader, esp: &Path) -> Vec<PathBuf> {
    if loader == Loader::Grub {
        crate::secure_boot::grub_images(root, esp)
    } else {
        Vec::new()
    }
}

/// Writes `data` to `output` on the EFI partition, unless it is there.
/// Returns whether it was written.
fn put(data: &[u8], output: &Path) -> Result<bool> {
    if fs::read(output).is_ok_and(|current| current == data) {
        return Ok(false);
    }
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    zoi_core::atomic::replace(output, data, 0o644)?;
    Ok(true)
}

/// What [`place`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Placed {
    /// The files written (their paths inside the system).
    pub written: Vec<String>,
    /// What was left alone, with the reason.
    pub notes: Vec<String>
}

/// Sets up shim on the EFI partition `esp` (a host path) of the system under
/// `root`, to start its `loader`, already signed with `key`: see the module's
/// documentation. Files that are current stay.
///
/// # Errors
///
/// Returns an error if shim is not installed, cannot start the loader, or a
/// file cannot be written. What started before still does.
pub fn place(
    root: &Path,
    loader: Loader,
    esp: &Path,
    key: &SigningKey
) -> Result<Placed> {
    let images = grub_images(root, loader, esp);
    let (dirs, note) = directories(loader, esp, &images)?;
    let mut placed = Placed {
        notes: note.into_iter().collect(),
        ..Placed::default()
    };
    let mut files = Vec::new();
    for file in dirs
        .iter()
        .flat_map(|dir| placements(root, loader, esp, dir))
    {
        let shown = crate::uki::guest_path(root, &file.source);
        if file_signature(&file.source) != Signature::Signed {
            return Err(if file.source.starts_with(esp) {
                anyhow!("{} is not signed", shown.display())
            } else {
                anyhow!(
                    "{} is missing: install @core/shim-signed",
                    shown.display()
                )
            });
        }
        files.push(file);
    }
    // What shim starts has to say which version it is.
    let stages = files
        .iter()
        .filter(|f| is_named(&f.output, SECOND_STAGE))
        .map(|f| &f.source)
        .chain(&images);
    for stage in stages {
        if !file_contains(stage, b".sbat\0") {
            bail!(
                "shim would refuse {}: it has no .sbat section",
                crate::uki::guest_path(root, stage).display()
            );
        }
    }
    let der = certificate(root, key)?;
    zoi_core::atomic::write(
        &root.join(CERTIFICATE.trim_start_matches('/')),
        &der,
        0o644
    )?;
    let mut write = |data: &[u8], output: &Path| -> Result<()> {
        if put(data, output)? {
            placed.written.push(
                crate::uki::guest_path(root, output).display().to_string()
            );
        }
        Ok(())
    };
    write(&der, &esp.join(ESP_CERTIFICATE))?;
    for file in files {
        let data = fs::read(&file.source)
            .with_context(|| format!("reading {}", file.source.display()))?;
        write(&data, &file.output)?;
    }
    Ok(placed)
}

/// `existing` (the text of [`FWUPD_CONFIG`]) with fwupd starting its
/// application through shim. Everything else stays.
fn fwupd_config(existing: &str) -> String {
    let setting = format!("{FWUPD_SETTING}=false");
    let mut lines: Vec<String> = Vec::new();
    let (mut inside, mut done) = (false, false);
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            // Its section ends without it.
            if inside && !done {
                lines.push(setting.clone());
                done = true;
            }
            inside = trimmed == FWUPD_SECTION;
        } else if inside
            && trimmed
                .split_once('=')
                .is_some_and(|(name, _)| name.trim() == FWUPD_SETTING)
        {
            if !done {
                lines.push(setting.clone());
                done = true;
            }
            continue;
        }
        lines.push(line.to_string());
    }
    if !done {
        if !inside {
            lines.push(FWUPD_SECTION.to_string());
        }
        lines.push(setting);
    }
    lines.join("\n") + "\n"
}

/// Has fwupd start its application through shim in the system under `root`,
/// when fwupd is installed there: signed with the owner's key, the firmware
/// would refuse it by itself. Returns whether the setting changed.
///
/// # Errors
///
/// Returns an error if the setting cannot be written.
pub fn set_up_fwupd(root: &Path) -> Result<bool> {
    if !root.join("usr/lib/fwupd").is_dir() {
        return Ok(false);
    }
    let path = root.join(FWUPD_CONFIG.trim_start_matches('/'));
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading {}", path.display()));
        }
    };
    let wanted = fwupd_config(&existing);
    if wanted == existing {
        return Ok(false);
    }
    zoi_core::atomic::write(&path, wanted, 0o640)?;
    Ok(true)
}

/// Keeps shim current on the EFI partition `esp` of the system under `root`:
/// with `wanted` (`secure_boot({ shim = true })`) or where it is set up
/// already, as the copy of the loader it starts would grow old. `None` when
/// there is nothing to do.
///
/// # Errors
///
/// Returns an error as [`place`] and [`set_up_fwupd`] do.
pub fn refresh(
    root: &Path,
    loader: Loader,
    esp: Option<&Path>,
    key: &SigningKey,
    wanted: bool
) -> Result<Option<Placed>> {
    let Some(esp) = esp else {
        // Nothing to start from yet in a system being built.
        if wanted && root == Path::new("/") {
            bail!("no EFI partition is mounted");
        }
        return Ok(None);
    };
    if !wanted && !is_placed(root, loader, esp) {
        return Ok(None);
    }
    let placed = place(root, loader, esp, key)?;
    set_up_fwupd(root)?;
    Ok(Some(placed))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A signed EFI image with `text` in it.
    fn image(text: &str) -> Vec<u8> {
        let mut bytes = vec![0_u8; 512];
        let mut put = |at: usize, value: &[u8]| {
            if let Some(slot) = bytes.get_mut(at..at + value.len()) {
                slot.copy_from_slice(value);
            }
        };
        put(0, b"MZ");
        put(0x3c, &0x80_u32.to_le_bytes());
        put(0x80, b"PE\0\0");
        let optional = 0x80 + 24;
        put(optional, &0x20b_u16.to_le_bytes());
        put(optional + 108, &16_u32.to_le_bytes());
        put(optional + 112 + 32, &512_u32.to_le_bytes());
        put(optional + 112 + 36, &8_u32.to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
        bytes
    }

    /// Writes `data` to `path` under `root`.
    fn write(root: &Path, path: &str, data: &[u8]) {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, data).expect("write");
    }

    /// The certificate in the tests: `0x30 0x03 0x02 0x01 0x07`.
    const PEM: &str =
        "-----BEGIN CERTIFICATE-----\nMAMC\nAQc=\n-----END CERTIFICATE-----\n";

    /// A system with shim and a key, whose EFI partition is `/boot`.
    fn system() -> (tempfile::TempDir, SigningKey) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(root, "keys/db.pem", PEM.as_bytes());
        write(root, "keys/db.key", b"key");
        write(root, "etc/os-release", b"ID=example\n");
        write(root, "usr/share/shim-signed/shimx64.efi", &image("shim"));
        write(root, "usr/share/shim-signed/mmx64.efi", &image("manager"));
        let key = SigningKey {
            key: "/keys/db.key".into(),
            cert: "/keys/db.pem".into()
        };
        (dir, key)
    }

    #[test]
    fn certificates_are_read_in_both_forms() {
        let der = [0x30, 3, 2, 1, 7];
        assert_eq!(pem_to_der(PEM).expect("der"), der);
        let text = format!("Subject: CN=x\n{PEM}more\n");
        assert_eq!(pem_to_der(&text).expect("der"), der);
        assert!(pem_to_der("no certificate").is_err());
        let (dir, mut key) = system();
        assert_eq!(certificate(dir.path(), &key).expect("pem"), der);
        write(dir.path(), "keys/db.crt", &der);
        key.cert = "/keys/db.crt".into();
        assert_eq!(certificate(dir.path(), &key).expect("der"), der);
    }

    #[test]
    fn shim_starts_the_signed_systemd_boot() {
        let (dir, key) = system();
        let root = dir.path();
        let esp = root.join("boot");
        let loader = image("systemd-boot .sbat\0 one");
        write(root, "boot/EFI/systemd/systemd-bootx64.efi", &loader);
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &loader);
        let run = |wanted| {
            refresh(root, Loader::SystemdBoot, Some(&esp), &key, wanted)
                .expect("refresh")
        };
        assert_eq!(run(false), None);
        let placed = run(true).expect("placed");
        assert_eq!(
            placed.written,
            [
                "/boot/MOK.cer",
                "/boot/EFI/systemd/mmx64.efi",
                "/boot/EFI/systemd/grubx64.efi",
                "/boot/EFI/systemd/shimx64.efi",
                "/boot/EFI/BOOT/mmx64.efi",
                "/boot/EFI/BOOT/grubx64.efi",
                "/boot/EFI/BOOT/BOOTX64.EFI"
            ]
        );
        let read = |path: &str| fs::read(root.join(path)).expect("read");
        assert_eq!(read("boot/EFI/BOOT/BOOTX64.EFI"), image("shim"));
        assert_eq!(read("boot/EFI/BOOT/grubx64.efi"), loader);
        assert_eq!(
            read(CERTIFICATE.trim_start_matches('/')),
            [0x30, 3, 2, 1, 7]
        );
        assert_eq!(run(true).expect("current").written, Vec::<String>::new());

        // An update of the loader reaches the copies, setting or not.
        let newer = image("systemd-boot .sbat\0 two");
        write(root, "boot/EFI/systemd/systemd-bootx64.efi", &newer);
        let placed = run(false).expect("it is set up");
        assert_eq!(
            placed.written,
            [
                "/boot/EFI/systemd/grubx64.efi",
                "/boot/EFI/BOOT/grubx64.efi"
            ]
        );
    }

    #[test]
    fn another_systems_default_loader_stays() {
        let (dir, key) = system();
        let root = dir.path();
        let esp = root.join("boot");
        let loader = image("systemd-boot .sbat\0");
        write(root, "boot/EFI/systemd/systemd-bootx64.efi", &loader);
        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &image("Fedora's shim"));
        let placed =
            place(root, Loader::SystemdBoot, &esp, &key).expect("place");
        assert!(placed.notes.is_empty(), "{placed:?}");
        assert!(!esp.join("EFI/BOOT/grubx64.efi").exists());

        write(root, "boot/EFI/BOOT/BOOTX64.EFI", &loader);
        write(root, "boot/EFI/BOOT/fbx64.efi", &image("fallback"));
        let placed =
            place(root, Loader::SystemdBoot, &esp, &key).expect("place");
        assert_eq!(placed.notes.len(), 1, "{placed:?}");
        assert_eq!(
            fs::read(esp.join("EFI/BOOT/BOOTX64.EFI")).expect("read"),
            loader
        );
    }

    #[test]
    fn shim_goes_beside_grub() {
        let (dir, key) = system();
        let root = dir.path();
        let esp = root.join("boot");
        write(root, "boot/EFI/example/grubx64.efi", &image("GRUB .sbat\0"));
        let placed = place(root, Loader::Grub, &esp, &key).expect("place");
        assert_eq!(
            placed.written,
            [
                "/boot/MOK.cer",
                "/boot/EFI/example/mmx64.efi",
                "/boot/EFI/example/shimx64.efi"
            ]
        );
    }

    #[test]
    fn a_loader_shim_refuses_is_an_error() {
        let (dir, key) = system();
        let root = dir.path();
        let esp = root.join("boot");
        write(root, "boot/EFI/example/grubx64.efi", &image("GRUB"));
        let failed = |loader| {
            let error = place(root, loader, &esp, &key).expect_err("refused");
            format!("{error:#}")
        };
        assert!(failed(Loader::Grub).contains(".sbat"));
        assert!(!esp.join("EFI/example/shimx64.efi").exists());
        assert!(failed(Loader::Limine).contains("cannot start Limine"));
        assert!(failed(Loader::SystemdBoot).contains("not installed"));
        write(root, "boot/EFI/example/grubx64.efi", &image("GRUB .sbat\0"));
        fs::remove_file(root.join("usr/share/shim-signed/shimx64.efi"))
            .expect("remove");
        assert!(failed(Loader::Grub).contains("@core/shim-signed"));
        assert!(why_not(Loader::Grub).is_none());
        assert!(why_not(Loader::SystemdBoot).is_none());
    }

    #[test]
    fn a_key_is_enrolled_waiting_or_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let efi = dir.path();
        let der = [0x30, 3, 2, 1, 7];
        let state = || key_state_in(efi, &der);
        assert_eq!(state(), KeyState::Missing);
        let list = [&[7, 0, 0, 0, 0xaa][..], &der, &[0xbb]].concat();
        // A variable of another name does not count.
        write(efi, &format!("efivars/MokListXRT-{SHIM_GUID}"), &list);
        assert_eq!(state(), KeyState::Missing);
        write(efi, &format!("efivars/MokNew-{SHIM_GUID}"), &list);
        assert_eq!(state(), KeyState::Waiting);
        write(efi, "mok-variables/MokListRT1", &list);
        assert_eq!(state(), KeyState::Enrolled);
        fs::remove_dir_all(efi.join("mok-variables")).expect("remove");
        write(efi, &format!("efivars/db-{DATABASE_GUID}"), &list);
        assert_eq!(state(), KeyState::Enrolled);
    }

    #[test]
    fn fwupd_goes_through_shim() {
        let wanted = "[uefi_capsule]\nDisableShimForSecureBoot=false\n";
        assert_eq!(fwupd_config(""), wanted);
        assert_eq!(fwupd_config(wanted), wanted);
        let with = |setting: &str| {
            let lines =
                ["[fwupd]", "V=1", FWUPD_SECTION, setting, "X=1", "[y]", ""];
            lines.join("\n")
        };
        assert_eq!(
            fwupd_config(&with("DisableShimForSecureBoot = true")),
            with("DisableShimForSecureBoot=false")
        );
        assert_eq!(
            fwupd_config("[uefi_capsule]\nX=1\n[y]\nz=2\n"),
            "[uefi_capsule]\nX=1\nDisableShimForSecureBoot=false\n[y]\nz=2\n"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!set_up_fwupd(dir.path()).expect("not installed"));
        fs::create_dir_all(dir.path().join("usr/lib/fwupd")).expect("mkdir");
        assert!(set_up_fwupd(dir.path()).expect("set"));
        assert!(!set_up_fwupd(dir.path()).expect("already"));
    }
}
