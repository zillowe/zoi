//! UEFI Secure Boot: the firmware's state, the machine owner's signing
//! key, and signing the boot chain so the firmware verifies every step.
//!
//! The key is the db key the owner enrolled, by default sbctl's
//! (`/var/lib/sbctl/keys/db/db.key` and `db.pem`, made by
//! `sbctl create-keys` and enrolled by `sbctl enroll-keys --microsoft`).
//! `secure_boot({ keys = "<dir>" })` in `system.lua` names a directory
//! holding `db.key` and `db.pem` (or `db.crt`) instead; a key in the older
//! `/etc/zoi/secure-boot/` is still used when nothing else is there.
//!
//! What is signed, so that only verified code runs:
//!
//! - the unified kernel images (kernel, initramfs and command line in one PE
//!   file), by `ukify` when it builds them ([`crate::uki`]). Under Secure Boot,
//!   systemd-boot and GRUB boot only those: a kernel booted from a Type #1
//!   entry would come with an unverified initramfs and command line;
//! - systemd-boot, into `systemd-boot<arch>.efi.signed` beside it, which
//!   `bootctl install` and `bootctl update` install in its place, and its
//!   copies already on the ESP;
//! - GRUB's EFI image on the ESP, built standalone ([`build_grub`]) with its
//!   configuration inside it (GRUB verifies no configuration it reads from
//!   disk): it only chainloads the images, so the firmware verifies them, has
//!   no `linux` command to boot anything else, and its editor and shell are
//!   locked. It is built again, and signed, whenever the images change;
//! - Limine's `BOOTX64.EFI`, after `limine enroll-config` put the hash of its
//!   `limine.conf` into it; every path in that file carries the BLAKE2B hash of
//!   its file ([`crate::boot::Limine`]);
//! - fwupd's EFI application, into `fwupd<arch>.efi.signed`, which fwupd
//!   prefers.
//!
//! A file that already carries a signature it did not get from Zoi (a
//! binary the distribution signed) is never signed again: it stays as its
//! vendor signed it. Signing prefers `systemd-sbsign`, then `sbctl sign`
//! (with sbctl's keys), then `sbsign` (sbsigntools).
//!
//! Whether to sign is [`Policy`]: `secure_boot({ enabled = true })` says
//! Secure Boot is enforced, `false` turns signing off, and unset signs when
//! a key is present and follows the firmware. On the running system with
//! Secure Boot enforced, signing is required: a missing key and every
//! signing failure are errors.
//!
//! Firmware that keeps its manufacturer's keys starts all this through shim,
//! see [`crate::shim`].

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
#[cfg(unix)]
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};

use crate::config::SecureBootConfig;
use crate::uki::guest_path;

/// The GUID of the UEFI global variables (`SecureBoot`, `SetupMode`).
pub const EFI_GLOBAL_VARIABLE: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";

/// Where Linux shows the EFI firmware.
const EFI_FIRMWARE_DIR: &str = "/sys/firmware/efi";

/// sbctl's db key, inside the system.
pub const SBCTL_KEY: &str = "/var/lib/sbctl/keys/db/db.key";

/// sbctl's db certificate, inside the system.
pub const SBCTL_CERT: &str = "/var/lib/sbctl/keys/db/db.pem";

/// The EFI architecture suffixes boot binaries are built for.
const EFI_ARCHES: &[&str] = &["x64", "ia32", "aa64"];

/// Where systemd keeps systemd-boot, inside the system.
pub(crate) const SYSTEMD_BOOT_DIR: &str = "/usr/lib/systemd/boot/efi";

/// Where fwupd keeps its EFI application, inside the system.
const FWUPD_EFI_DIR: &str = "/usr/lib/fwupd/efi";

/// Where the limine package keeps its EFI executables, inside the system.
pub const LIMINE_SHARE_DIR: &str = "/usr/share/limine";

/// The suffix of a file being written, renamed over the real one once
/// complete.
const PARTIAL_SUFFIX: &str = "zoi-new";

/// What the firmware says about Secure Boot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecureBootState {
    /// A BIOS machine, or firmware without Secure Boot.
    #[default]
    Unsupported,
    /// Secure Boot is off.
    Disabled,
    /// Secure Boot is on: the firmware only runs signed code.
    Enabled,
    /// No platform key is enrolled: the owner can enroll keys
    /// (`sbctl enroll-keys`), and nothing is verified until then.
    SetupMode
}

impl SecureBootState {
    /// The state, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Unsupported => "not supported (BIOS, or no Secure Boot)",
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
            Self::SetupMode => "setup mode (no keys enrolled)"
        }
    }
}

/// The value of a boolean EFI variable from its efivarfs file: four bytes
/// of attributes, then the value. `None` when the file is too short.
#[must_use]
pub fn efi_variable_flag(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 5 {
        return None;
    }
    bytes.get(4).map(|value| *value != 0)
}

/// The state from what was read: whether the machine booted with UEFI,
/// and the efivarfs contents of `SecureBoot` and `SetupMode` (when they
/// exist).
#[must_use]
pub fn state_from(
    efi: bool,
    secure_boot: Option<&[u8]>,
    setup_mode: Option<&[u8]>
) -> SecureBootState {
    if !efi {
        return SecureBootState::Unsupported;
    }
    if setup_mode.and_then(efi_variable_flag) == Some(true) {
        return SecureBootState::SetupMode;
    }
    match secure_boot.and_then(efi_variable_flag) {
        Some(true) => SecureBootState::Enabled,
        Some(false) => SecureBootState::Disabled,
        None if setup_mode.is_some() => SecureBootState::Disabled,
        None => SecureBootState::Unsupported
    }
}

/// The state of the firmware whose EFI directory (`/sys/firmware/efi`) is
/// `efi_dir`.
#[must_use]
pub fn firmware_state_in(efi_dir: &Path) -> SecureBootState {
    let read = |name: &str| {
        fs::read(
            efi_dir
                .join("efivars")
                .join(format!("{name}-{EFI_GLOBAL_VARIABLE}"))
        )
        .ok()
    };
    state_from(
        efi_dir.is_dir(),
        read("SecureBoot").as_deref(),
        read("SetupMode").as_deref()
    )
}

/// The state of this machine's firmware.
#[must_use]
pub fn firmware_state() -> SecureBootState {
    firmware_state_in(Path::new(EFI_FIRMWARE_DIR))
}

/// Where the signing key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// sbctl's db key.
    Sbctl,
    /// A directory (inside the system) holding `db.key` and `db.pem`.
    Directory(String)
}

impl KeySource {
    /// The source `config` names (sbctl's by default).
    #[must_use]
    pub fn from_config(config: Option<&SecureBootConfig>) -> Self {
        match config.and_then(|c| c.keys.as_deref()).map(str::trim) {
            None | Some("" | "sbctl") => Self::Sbctl,
            Some(dir) => Self::Directory(dir.to_string())
        }
    }

    /// The source, for people.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Sbctl => "sbctl (/var/lib/sbctl/keys/db)".to_string(),
            Self::Directory(dir) => dir.clone()
        }
    }

    /// The key and certificate files it offers, inside the system, in the
    /// order they are looked for.
    fn candidates(&self) -> Vec<(String, String)> {
        match self {
            Self::Sbctl => {
                vec![(SBCTL_KEY.to_string(), SBCTL_CERT.to_string())]
            }
            Self::Directory(dir) => {
                let dir = dir.trim_end_matches('/');
                ["db.pem", "db.crt", "DB.pem", "DB.crt"]
                    .iter()
                    .map(|cert| {
                        let key = if cert.starts_with("DB") {
                            "DB.key"
                        } else {
                            "db.key"
                        };
                        (format!("{dir}/{key}"), format!("{dir}/{cert}"))
                    })
                    .collect()
            }
        }
    }
}

/// A Secure Boot key and certificate, as paths inside the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningKey {
    /// The private key.
    pub key: PathBuf,
    /// The certificate.
    pub cert: PathBuf
}

impl SigningKey {
    /// Whether it is sbctl's key, which `sbctl sign` uses.
    #[must_use]
    pub fn is_sbctl(&self) -> bool {
        self.key == Path::new(SBCTL_KEY) && self.cert == Path::new(SBCTL_CERT)
    }
}

/// The signing key of the system under `root` from `source`, if a key and its
/// certificate are there.
#[must_use]
pub fn find_key(root: &Path, source: &KeySource) -> Option<SigningKey> {
    let in_root = |guest: &str| root.join(guest.trim_start_matches('/'));
    source
        .candidates()
        .into_iter()
        .find(|(key, cert)| in_root(key).is_file() && in_root(cert).is_file())
        .map(|(key, cert)| SigningKey {
            key: key.into(),
            cert: cert.into()
        })
}

/// Whether and how the boot chain of a system is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The firmware's state (of this machine: [`SecureBootState::
    /// Unsupported`] for a system built into another directory).
    pub state: SecureBootState,
    /// Where the key comes from.
    pub source: KeySource,
    /// The key found, if any.
    pub key: Option<SigningKey>,
    /// Sign the boot chain.
    pub sign: bool,
    /// Secure Boot is (or is to be) enforced for the system: asked for
    /// with `enabled = true`, or reported by the firmware it runs on.
    pub enforced: bool,
    /// Signing is required: Secure Boot is enforced on the running system,
    /// so a boot file left unsigned would not boot. A missing key and
    /// every failure are errors. A system built into another directory
    /// (an image, an installation) is signed when its key is there; its
    /// installer signs what it installs.
    pub required: bool
}

impl Policy {
    /// Whether to sign, whether Secure Boot is enforced and whether
    /// signing is required, from the `secure_boot({ enabled })` setting,
    /// the firmware `state`, whether the system is the running `ZoiOS` one
    /// (`live`: the firmware's state is only its own), and whether a key is
    /// present.
    #[must_use]
    pub fn decide(
        enabled: Option<bool>,
        state: SecureBootState,
        live: bool,
        has_key: bool
    ) -> (bool, bool, bool) {
        let enforced = match enabled {
            Some(enabled) => enabled,
            None => live && state == SecureBootState::Enabled
        };
        let required = enforced && live;
        let sign = enabled != Some(false) && (has_key || required);
        (sign, enforced, required)
    }

    /// The policy of the system under `root` configured with `config`.
    #[must_use]
    pub fn for_root(root: &Path, config: Option<&SecureBootConfig>) -> Self {
        let live = root == Path::new("/");
        let state = if live {
            firmware_state()
        } else {
            SecureBootState::Unsupported
        };
        let source = KeySource::from_config(config);
        let key = find_key(root, &source);
        // The firmware only decides for a system Zoi boots: on another
        // distribution (a shim-signed Fedora, say) its own tools sign.
        let managed = live && zoi_core::utils::is_zoios();
        let (sign, enforced, required) = Self::decide(
            config.and_then(|c| c.enabled),
            state,
            managed,
            key.is_some()
        );
        Self {
            state,
            source,
            key,
            sign,
            enforced,
            required
        }
    }

    /// Whether the system under `root` starts under Secure Boot: the running
    /// one when the firmware says so, another one when it is to be enforced
    /// there.
    #[must_use]
    pub fn starts_secured(&self, root: &Path) -> bool {
        if root == Path::new("/") {
            self.state == SecureBootState::Enabled
        } else {
            self.enforced
        }
    }

    /// The key to sign with: `None` when nothing is signed.
    ///
    /// # Errors
    ///
    /// Returns an error when signing is required and there is no key.
    pub fn signing_key(&self) -> Result<Option<&SigningKey>> {
        if !self.sign {
            return Ok(None);
        }
        match &self.key {
            Some(key) => Ok(Some(key)),
            None => Err(anyhow!(
                "Secure Boot needs the boot chain signed, but there is no \
                 signing key in {}: create and enroll one with `sbctl \
                 create-keys` and `sbctl enroll-keys --microsoft` (with the \
                 firmware in setup mode), or set secure_boot({{ keys = ... \
                 }}) in system.lua",
                self.source.label()
            ))
        }
    }
}

/// A program that signs PE files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignTool {
    /// systemd's `systemd-sbsign`.
    SystemdSbsign,
    /// `sbctl sign`, with sbctl's own keys.
    Sbctl,
    /// `sbsign` from sbsigntools.
    Sbsign
}

/// The tool to sign with `key`, from those `available` (a program name
/// test): `systemd-sbsign`, then `sbctl` (only for sbctl's key), then
/// `sbsign`.
#[must_use]
pub fn choose_tool(
    available: impl Fn(&str) -> bool,
    key: &SigningKey
) -> Option<SignTool> {
    if available("systemd-sbsign") {
        Some(SignTool::SystemdSbsign)
    } else if key.is_sbctl() && available("sbctl") {
        Some(SignTool::Sbctl)
    } else if available("sbsign") {
        Some(SignTool::Sbsign)
    } else {
        None
    }
}

/// The arguments signing `input` into `output` (paths inside the system)
/// with `tool` and `key`, after the program.
#[must_use]
pub fn sign_args(
    tool: SignTool,
    key: &SigningKey,
    input: &Path,
    output: &Path
) -> Vec<String> {
    let input = input.display().to_string();
    let output = output.display().to_string();
    match tool {
        SignTool::SystemdSbsign => vec![
            "sign".to_string(),
            format!("--private-key={}", key.key.display()),
            format!("--certificate={}", key.cert.display()),
            format!("--output={output}"),
            input,
        ],
        SignTool::Sbctl => {
            vec!["sign".to_string(), "--output".to_string(), output, input]
        }
        SignTool::Sbsign => vec![
            "--key".to_string(),
            key.key.display().to_string(),
            "--cert".to_string(),
            key.cert.display().to_string(),
            "--output".to_string(),
            output,
            input,
        ]
    }
}

/// Where `program` is in the system under `root` (a path inside it), when
/// it is installed there. `systemd-sbsign` may live in `/usr/lib/systemd`.
fn program_path(root: &Path, program: &str) -> Option<String> {
    ["usr/bin", "usr/sbin", "bin", "sbin", "usr/lib/systemd"]
        .iter()
        .find(|dir| root.join(dir).join(program).is_file())
        .map(|dir| format!("/{dir}/{program}"))
}

/// The tool, and its path inside the system, to sign with `key` under
/// `root`.
fn tool_in(root: &Path, key: &SigningKey) -> Option<(SignTool, String)> {
    let tool = choose_tool(|p| program_path(root, p).is_some(), key)?;
    let program = match tool {
        SignTool::SystemdSbsign => "systemd-sbsign",
        SignTool::Sbctl => "sbctl",
        SignTool::Sbsign => "sbsign"
    };
    Some((tool, program_path(root, program)?))
}

/// Signs `input` into `output` (host paths under `root`) with `key`,
/// running the signing tool inside the system. The signed file replaces
/// `output` at once: a half-written boot file is never left in place.
///
/// # Errors
///
/// Returns an error if no signing tool is installed or it fails.
pub fn sign_file(
    root: &Path,
    key: &SigningKey,
    input: &Path,
    output: &Path
) -> Result<()> {
    let (tool, program) = tool_in(root, key).ok_or_else(|| {
        anyhow!(
            "no signing tool in {}: install systemd's systemd-sbsign, sbctl \
             or sbsigntools",
            root.display()
        )
    })?;
    let mut partial = output.as_os_str().to_owned();
    partial.push(format!(".{PARTIAL_SUFFIX}"));
    let partial = PathBuf::from(partial);
    let args = sign_args(
        tool,
        key,
        &guest_path(root, input),
        &guest_path(root, &partial)
    );
    let mut command = Command::new(&program);
    command.args(&args);
    let ok = crate::kernel::run_in_root(root, &mut command)?;
    if !ok || !partial.is_file() {
        let _ = fs::remove_file(&partial);
        bail!("{program} could not sign {}", input.display());
    }
    crate::kernel::place_file(&partial, output).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

/// The certificate table (its offset and size) of a PE image, from its
/// first bytes; `None` when `bytes` is not a PE image.
#[must_use]
pub fn pe_certificate_table(bytes: &[u8]) -> Option<(u32, u32)> {
    let u16_at = |at: usize| {
        let b = bytes.get(at..at + 2)?;
        Some(u16::from_le_bytes([*b.first()?, *b.get(1)?]))
    };
    let u32_at = |at: usize| {
        let b = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([
            *b.first()?,
            *b.get(1)?,
            *b.get(2)?,
            *b.get(3)?
        ]))
    };
    if bytes.get(..2)? != b"MZ" {
        return None;
    }
    let pe = usize::try_from(u32_at(0x3c)?).ok()?;
    if bytes.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header follows the 20-byte COFF header.
    let optional = pe + 24;
    let (count_at, directories) = match u16_at(optional)? {
        0x10b => (optional + 92, optional + 96),
        0x20b => (optional + 108, optional + 112),
        _ => return None
    };
    // The certificate table is data directory 4.
    if u32_at(count_at)? < 5 {
        return Some((0, 0));
    }
    Some((u32_at(directories + 32)?, u32_at(directories + 36)?))
}

/// How a boot file is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signature {
    /// It does not exist.
    Missing,
    /// It is not a PE image.
    NotPe,
    /// A PE image without a signature.
    Unsigned,
    /// A signed PE image.
    Signed
}

impl Signature {
    /// The signature, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::NotPe => "not an EFI image",
            Self::Unsigned => "unsigned",
            Self::Signed => "signed"
        }
    }
}

/// How the file at `path` is signed.
#[must_use]
pub fn file_signature(path: &Path) -> Signature {
    let Ok(file) = fs::File::open(path) else {
        return Signature::Missing;
    };
    let mut head = Vec::with_capacity(4096);
    if file.take(4096).read_to_end(&mut head).is_err() {
        return Signature::Missing;
    }
    match pe_certificate_table(&head) {
        None => Signature::NotPe,
        Some((_, 0)) => Signature::Unsigned,
        Some(_) => Signature::Signed
    }
}

/// Whether the file at `path` contains `needle`.
pub(crate) fn file_contains(path: &Path, needle: &[u8]) -> bool {
    fs::read(path).is_ok_and(|bytes| {
        !needle.is_empty() && bytes.windows(needle.len()).any(|w| w == needle)
    })
}

/// The bootloader whose files are signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loader {
    /// systemd-boot.
    SystemdBoot,
    /// GRUB.
    Grub,
    /// Limine (see [`enroll_limine`]).
    Limine,
    /// None known: only the other boot files.
    Other
}

impl Loader {
    /// The loader named `name` (a `bootloader.type`, or a manager's name).
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name.trim() {
            "systemd-boot" | "systemd_boot" | "bootctl" => Self::SystemdBoot,
            "grub2" | "grub" => Self::Grub,
            "limine" => Self::Limine,
            _ => Self::Other
        }
    }

    /// Whether, under Secure Boot, it boots unified kernel images (which
    /// the firmware verifies) rather than a kernel and initramfs.
    #[must_use]
    pub fn boots_ukis(self) -> bool {
        matches!(self, Self::SystemdBoot | Self::Grub)
    }
}

/// A boot file to sign: `source` signed into `output` (the same path when
/// it is signed in place). Host paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignTarget {
    /// The file signed.
    pub source: PathBuf,
    /// Where the signed file goes.
    pub output: PathBuf,
    /// What it is, for people.
    pub what: String,
    /// The packaged file `source` is a copy of, when it is one: it is signed
    /// again from it when Zoi signed `source` with an older key.
    pub pristine: Option<PathBuf>
}

impl SignTarget {
    /// `path` signed in place.
    fn in_place(path: PathBuf, what: &str) -> Self {
        Self {
            output: path.clone(),
            source: path,
            what: what.to_string(),
            pristine: None
        }
    }

    /// The same target, as a copy of the packaged file `pristine`.
    fn copied_from(mut self, pristine: PathBuf) -> Self {
        self.pristine = Some(pristine);
        self
    }

    /// `path` signed into `<path>.signed`, which its tools prefer.
    fn beside(path: PathBuf, what: &str) -> Self {
        let mut output = path.as_os_str().to_owned();
        output.push(".signed");
        Self {
            source: path,
            output: output.into(),
            what: what.to_string(),
            pristine: None
        }
    }
}

/// The ESP's default-path loaders (`EFI/BOOT/BOOT<ARCH>.EFI`) holding
/// `marker`.
pub(crate) fn fallback_loaders(esp: &Path, marker: &[u8]) -> Vec<PathBuf> {
    ["BOOTX64.EFI", "BOOTIA32.EFI", "BOOTAA64.EFI"]
        .iter()
        .map(|name| esp.join("EFI/BOOT").join(name))
        .filter(|path| path.is_file() && file_contains(path, marker))
        .collect()
}

/// The `.efi` files directly in `dir` whose name starts with `prefix`
/// (any case), sorted.
fn efi_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            path.is_file()
                && name.starts_with(prefix)
                && Path::new(&name).extension().is_some_and(|e| e == "efi")
        })
        .collect();
    files.sort();
    files
}

/// The boot files of the system under `root` to sign for `loader`, whose
/// ESP is mounted at `esp` (a host path): see the module documentation.
/// GRUB's and Limine's executables are not among them: [`build_grub`] and
/// [`enroll_limine`] sign them.
#[must_use]
pub fn signing_plan(
    root: &Path,
    loader: Loader,
    esp: Option<&Path>
) -> Vec<SignTarget> {
    let in_root = |guest: &str| root.join(guest.trim_start_matches('/'));
    let mut plan = Vec::new();
    match loader {
        Loader::SystemdBoot => {
            for arch in EFI_ARCHES {
                let name = format!("systemd-boot{arch}.efi");
                let source = in_root(SYSTEMD_BOOT_DIR).join(&name);
                if source.is_file() {
                    plan.push(SignTarget::beside(source, "systemd-boot"));
                }
                if let Some(esp) = esp {
                    let installed = esp.join("EFI/systemd").join(&name);
                    if installed.is_file() {
                        plan.push(
                            SignTarget::in_place(
                                installed,
                                "systemd-boot on the ESP"
                            )
                            .copied_from(in_root(SYSTEMD_BOOT_DIR).join(&name))
                        );
                    }
                }
            }
            if let Some(esp) = esp {
                for path in fallback_loaders(esp, b"systemd-boot") {
                    // BOOTX64.EFI is systemd-bootx64.efi.
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    plan.push(
                        SignTarget::in_place(
                            path,
                            "systemd-boot (default loader path)"
                        )
                        .copied_from(
                            in_root(SYSTEMD_BOOT_DIR)
                                .join(format!("systemd-{name}"))
                        )
                    );
                }
            }
        }
        Loader::Grub | Loader::Limine | Loader::Other => {}
    }
    for arch in EFI_ARCHES {
        let source = in_root(FWUPD_EFI_DIR).join(format!("fwupd{arch}.efi"));
        if source.is_file() {
            plan.push(SignTarget::beside(source, "fwupd"));
        }
    }
    plan
}

/// What signing did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SignReport {
    /// Files signed (their output paths, inside the system).
    pub signed: Vec<String>,
    /// Files left alone, with the reason.
    pub kept: Vec<String>,
    /// Files that could not be signed, with the reason.
    pub errors: Vec<String>
}

/// Where Zoi records what it signed, inside the system: a line per file,
/// its BLAKE2B hash and that of the certificate. The hash rather than the
/// path, as `bootctl` copies signed files to the ESP.
const SIGNED_RECORD: &str = "/var/lib/zoi/secure-boot/signed";

/// The files [`SIGNED_RECORD`] remembers: a few per update.
const SIGNED_RECORD_LINES: usize = 200;

/// Whose signature a signed file carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signer {
    /// Zoi's, with the certificate used now.
    Current,
    /// Zoi's, with another certificate: the owner made new keys.
    Older,
    /// Not known to be Zoi's: its vendor's, say.
    Unknown
}

/// The hash of the certificate of `key` in the system under `root`.
fn certificate_hash(root: &Path, key: &SigningKey) -> Result<String> {
    blake2b_hex(&root.join(key.cert.strip_prefix("/").unwrap_or(&key.cert)))
}

/// Who signed `file`, with `key` the one used now.
fn signer_of(root: &Path, key: &SigningKey, file: &Path) -> Signer {
    let record = root.join(SIGNED_RECORD.trim_start_matches('/'));
    let (Ok(record), Ok(hash), Ok(certificate)) = (
        fs::read_to_string(record),
        blake2b_hex(file),
        certificate_hash(root, key)
    ) else {
        return Signer::Unknown;
    };
    record
        .lines()
        .rev()
        .filter_map(|line| line.split_once(' '))
        .find(|(signed, _)| *signed == hash)
        .map_or(Signer::Unknown, |(_, with)| {
            if with == certificate {
                Signer::Current
            } else {
                Signer::Older
            }
        })
}

/// Records that Zoi signed `file` with `key`.
fn record_signed(root: &Path, key: &SigningKey, file: &Path) -> Result<()> {
    let path = root.join(SIGNED_RECORD.trim_start_matches('/'));
    let line =
        format!("{} {}", blake2b_hex(file)?, certificate_hash(root, key)?);
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> =
        existing.lines().filter(|l| *l != line).collect();
    lines.push(&line);
    let start = lines.len().saturating_sub(SIGNED_RECORD_LINES);
    let kept: Vec<&str> = lines.into_iter().skip(start).collect();
    zoi_core::atomic::write(&path, kept.join("\n") + "\n", 0o644)
}

/// Whether `output` is a signed copy of `source` made after it was put in
/// place.
fn up_to_date(source: &Path, output: &Path) -> bool {
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    file_signature(output) == Signature::Signed
        && matches!(
            (placed(source), modified(output)),
            (Some(s), Some(o)) if o >= s
        )
}

/// When the file at `path` was put in place. An installed file keeps the
/// modification time of its build, which can be before the older version was
/// signed, so on Unix the time its inode last changed counts as well.
fn placed(path: &Path) -> Option<SystemTime> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let changed = Duration::new(
            u64::try_from(metadata.ctime()).ok()?,
            u32::try_from(metadata.ctime_nsec()).ok()?
        );
        Some(modified.max(UNIX_EPOCH.checked_add(changed)?))
    }
    #[cfg(not(unix))]
    Some(modified)
}

/// Signs `targets` in the system under `root` with `key`. A source already
/// signed (in place, or by its vendor) and an up-to-date signed copy are
/// left as they are, unless Zoi signed them with another key.
#[must_use]
pub fn sign_targets(
    root: &Path,
    key: &SigningKey,
    targets: &[SignTarget]
) -> SignReport {
    let mut report = SignReport::default();
    for target in targets {
        let shown = guest_path(root, &target.output).display().to_string();
        let older = || signer_of(root, key, &target.output) == Signer::Older;
        let mut source = &target.source;
        match file_signature(source) {
            Signature::Signed => {
                // The packaged file it was copied from has no signature yet.
                let pristine = target.pristine.as_ref().filter(|pristine| {
                    target.source == target.output
                        && file_signature(pristine) == Signature::Unsigned
                        && older()
                });
                if let Some(pristine) = pristine {
                    source = pristine;
                } else {
                    report.kept.push(format!(
                        "{} ({}): already signed",
                        guest_path(root, &target.source).display(),
                        target.what
                    ));
                    continue;
                }
            }
            Signature::Missing | Signature::NotPe => {
                report.errors.push(format!(
                    "{} ({}) is not an EFI image",
                    guest_path(root, &target.source).display(),
                    target.what
                ));
                continue;
            }
            Signature::Unsigned => {}
        }
        if target.source != target.output
            && up_to_date(&target.source, &target.output)
            && !older()
        {
            report
                .kept
                .push(format!("{shown} ({}): up to date", target.what));
            continue;
        }
        let signed = sign_file(root, key, source, &target.output)
            .and_then(|()| record_signed(root, key, &target.output));
        match signed {
            Ok(()) => report.signed.push(shown),
            Err(e) => report
                .errors
                .push(format!("signing {shown} ({}): {e:#}", target.what))
        }
    }
    report
}

/// The BLAKE2B-512 hash of the file at `path`, as Limine writes it (hex).
///
/// # Errors
///
/// Returns an error if the file cannot be read.
pub fn blake2b_hex(path: &Path) -> Result<String> {
    use blake2::Digest as _;

    let mut file = fs::File::open(path)
        .with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = blake2::Blake2b512::new();
    let mut buffer = vec![0_u8; 1 << 16];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        let Some(chunk) = buffer.get(..read).filter(|c| !c.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Limine's EFI executables on the ESP mounted at `esp` (a host path):
/// those in `EFI/limine`, and a default-path loader that is Limine's.
#[must_use]
pub fn limine_binaries(esp: &Path) -> Vec<PathBuf> {
    let mut found = efi_files(&esp.join("EFI/limine"), "boot");
    found.extend(fallback_loaders(esp, b"Limine"));
    found
}

/// The BLAKE2B-512 hash of `data`, as [`blake2b_hex`].
fn blake2b_hex_of(data: &[u8]) -> String {
    use blake2::Digest as _;

    hex::encode(blake2::Blake2b512::digest(data))
}

/// Makes Limine refuse any `limine.conf` but `config` (a host path under
/// `root`), and signs it: each of its executables on the ESP at `esp` is
/// copied again from the limine package, given the configuration's hash
/// (`limine enroll-config`) and signed with `key`. One already holding
/// that hash and a signature with that key, of the same Limine, is left
/// alone. Returns what was signed.
///
/// # Errors
///
/// Returns an error if a step fails: the executable is then the one
/// before.
pub fn enroll_limine(
    root: &Path,
    key: &SigningKey,
    config: &Path,
    esp: &Path
) -> Result<Vec<String>> {
    if limine_binaries(esp).is_empty() {
        // Limine booting from BIOS: no firmware verifies it.
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(config)
        .with_context(|| format!("reading {}", config.display()))?;
    let staged = StagedLimine::prepare(root, key, &text, esp)?;
    let signed = staged
        .files
        .iter()
        .map(|file| guest_path(root, &file.binary).display().to_string())
        .collect();
    // There may be no second copy yet.
    let spare = crate::boot::Limine::new(config, None)
        .spare_config()
        .filter(|_| crate::boot::spare_name(&text).is_some());
    staged.commit(config, spare.as_deref(), &text)?;
    Ok(signed)
}

/// Limine's executables for a new `limine.conf`, enrolled and signed beside
/// those in use: both sides are ready before either is replaced, as Limine
/// stops at a configuration that is not the enrolled one. They are deleted
/// when they are not used.
#[derive(Debug)]
pub(crate) struct StagedLimine {
    /// The root of the system.
    root: PathBuf,
    /// The key they are signed with.
    key: SigningKey,
    /// The executables to replace.
    files: Vec<StagedFile>
}

/// An executable of [`StagedLimine`].
#[derive(Debug)]
struct StagedFile {
    /// The one in use.
    binary: PathBuf,
    /// The enrolled and signed one beside it.
    ready: PathBuf,
    /// The packaged file it is made from.
    pristine: PathBuf
}

impl StagedLimine {
    /// Makes the executables for the configuration `text` of the Limine on
    /// the ESP at `esp`, signed with `key`. Those that are for it already
    /// are left out.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be made; nothing has changed then.
    pub(crate) fn prepare(
        root: &Path,
        key: &SigningKey,
        text: &str,
        esp: &Path
    ) -> Result<Self> {
        let mut staged = Self {
            root: root.to_path_buf(),
            key: key.clone(),
            files: Vec::new()
        };
        let hash = blake2b_hex_of(text.as_bytes());
        let share = root.join(LIMINE_SHARE_DIR.trim_start_matches('/'));
        for binary in limine_binaries(esp) {
            let name = binary
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_uppercase())
                .unwrap_or_default();
            let pristine = share.join(&name);
            if file_signature(&binary) == Signature::Signed
                && file_contains(&binary, hash.as_bytes())
                && signer_of(root, key, &binary) != Signer::Older
                && (!pristine.is_file()
                    || crate::limine::is_current(root, &pristine))
            {
                continue;
            }
            if !pristine.is_file() {
                bail!(
                    "{} is missing: reinstall the limine package",
                    guest_path(root, &pristine).display()
                );
            }
            let beside = |suffix: &str| {
                let mut path = binary.as_os_str().to_owned();
                path.push(suffix);
                PathBuf::from(path)
            };
            let enrolled = beside(".zoi-enrolled");
            let ready = beside(".zoi-signed");
            let made = enroll_config(root, &pristine, &enrolled, &hash)
                .and_then(|()| sign_file(root, key, &enrolled, &ready));
            let _ = fs::remove_file(&enrolled);
            made.with_context(|| {
                format!("enrolling limine.conf into {}", binary.display())
            })?;
            staged.files.push(StagedFile {
                binary,
                ready,
                pristine
            });
        }
        Ok(staged)
    }

    /// Writes the configuration `text` to `config` and puts the executables
    /// for it in place, and then to `spare`, its second copy.
    ///
    /// Limine takes one configuration, and FAT cannot replace two files in
    /// one step: a power cut between them makes it refuse to start. So all of
    /// them are on the disk first, and only their names change then, one right
    /// after the other. The second copy goes last: until they are in place,
    /// it is what the executables before accept.
    ///
    /// # Errors
    ///
    /// Returns an error if a file cannot be replaced. The configuration is
    /// the one before when no executable for the new one is in place.
    pub(crate) fn commit(
        self,
        config: &Path,
        spare: Option<&Path>,
        text: &str
    ) -> Result<()> {
        let before = fs::read(config).ok();
        let changed = before.as_deref() != Some(text.as_bytes());
        let mut ready_config = config.as_os_str().to_owned();
        ready_config.push(".zoi-new");
        let ready_config = PathBuf::from(ready_config);
        if changed {
            zoi_core::atomic::replace(&ready_config, text, 0o644)?;
        }
        let placed = self
            .files
            .iter()
            .try_for_each(|file| crate::kernel::sync_file(&file.ready))
            .and_then(|()| {
                if changed {
                    fs::rename(&ready_config, config).with_context(|| {
                        format!("Failed to write {}", config.display())
                    })?;
                }
                self.place(config, before.as_deref().filter(|_| changed))
            });
        if changed {
            let _ = fs::remove_file(&ready_config);
            zoi_core::atomic::sync_renamed(config);
        }
        for file in &self.files {
            zoi_core::atomic::sync_renamed(&file.binary);
        }
        placed?;
        for file in &self.files {
            crate::limine::record_current(&self.root, &file.pristine)?;
            record_signed(&self.root, &self.key, &file.binary)?;
        }
        if let Some(spare) = spare
            && fs::read(spare).ok().as_deref() != Some(text.as_bytes())
        {
            zoi_core::atomic::write(spare, text, 0o644)?;
        }
        Ok(())
    }

    /// Gives the executables their names. When not even the first one can
    /// be, `config` gets back what was in it `before`, if it was changed.
    fn place(&self, config: &Path, before: Option<&[u8]>) -> Result<()> {
        for (index, file) in self.files.iter().enumerate() {
            let Err(e) = fs::rename(&file.ready, &file.binary) else {
                continue;
            };
            if index == 0
                && let Some(before) = before
            {
                zoi_core::atomic::write(config, before, 0o644).with_context(
                    || {
                        format!(
                            "{e}, and {} could not be put back: Limine will \
                             refuse it. Free space there and run 'sudo zoi \
                             system boot regenerate' before the next boot",
                            config.display()
                        )
                    }
                )?;
            }
            return Err(e).with_context(|| {
                format!("Failed to install {}", file.binary.display())
            });
        }
        Ok(())
    }
}

impl Drop for StagedLimine {
    fn drop(&mut self) {
        // Those put in place are no longer there.
        for file in &self.files {
            let _ = fs::remove_file(&file.ready);
        }
    }
}

/// Copies Limine's packaged executable `pristine` to `output` (host paths
/// under `root`) and gives it the `hash` of the configuration it accepts.
fn enroll_config(
    root: &Path,
    pristine: &Path,
    output: &Path,
    hash: &str
) -> Result<()> {
    let limine = program_path(root, "limine").ok_or_else(|| {
        anyhow!("the limine program is not installed in {}", root.display())
    })?;
    fs::copy(pristine, output)
        .with_context(|| format!("copying {}", pristine.display()))?;
    let mut command = Command::new(limine);
    command
        .arg("enroll-config")
        .arg(guest_path(root, output))
        .arg(hash);
    if !crate::kernel::run_in_root(root, &mut command)? {
        bail!("limine enroll-config failed");
    }
    Ok(())
}

/// The modules in GRUB's signed image: finding the ESP and chainloading
/// from it, the menu, counting starts and measured boot. No `linux`: under
/// Secure Boot GRUB boots nothing the firmware does not verify.
pub const GRUB_MODULES: &str = "part_gpt part_msdos fat search search_fs_file \
                                search_fs_uuid loadenv chain normal echo test \
                                sleep tpm all_video font gfxterm efifwsetup";

/// Where the configuration built into GRUB's image is kept, inside the
/// system.
pub const GRUB_EMBEDDED_CONFIG: &str = "/var/lib/zoi/secure-boot/grub.cfg";

/// What GRUB's signed images were built from and where they are, inside the
/// system, to tell whether they are current ([`grub_record`]).
const GRUB_RECORD: &str = "/var/lib/zoi/secure-boot/grub-images";

/// Before the path of an image in [`GRUB_RECORD`].
const GRUB_RECORD_IMAGE: &str = "image ";

/// The GRUB modules the image is built from, inside the system.
const GRUB_PLATFORM_DIR: &str = "/usr/lib/grub/x86_64-efi";

/// The first line of the configuration in GRUB's signed image, by which one
/// Zoi built is recognized.
const GRUB_CONFIG_TITLE: &str =
    "# Built into GRUB's signed EFI image by Zoi; changes are lost.";

/// A menu entry of GRUB's signed image: its title, and the unified kernel
/// image it chainloads (its path on the ESP, e.g.
/// `/EFI/Linux/zoios-6.12.1.efi`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrubImageEntry {
    /// The id ([`crate::boot::entry_id`]).
    pub id: String,
    /// The menu title.
    pub title: String,
    /// The image, from the root of the ESP.
    pub path: String
}

/// The configuration built into GRUB's signed image: one entry per image
/// in `entries` (first is the default), waiting `timeout` seconds. The commands
/// `selection` decide what starts ([`crate::steps::grub::selection`]). Every
/// user is a superuser-to-be without a password, so nobody can edit an
/// entry or reach the shell, while the entries stay bootable.
#[must_use]
pub fn grub_config(
    entries: &[GrubImageEntry],
    timeout: u32,
    selection: &str
) -> String {
    use std::fmt::Write as _;

    let mut config = format!(
        "{GRUB_CONFIG_TITLE}\nset timeout={timeout}\nset default=0\n# No \
         password is set: the editor and the shell are locked.\nset \
         superusers=\"zoi\"\n{selection}"
    );
    for entry in entries {
        let quote = |text: &str| text.replace('\'', "");
        let count = crate::steps::grub::try_function(&entry.id);
        let path = quote(&entry.path);
        let (count, start) =
            if selection.contains(&format!("function {count} {{")) {
                // Its second command line is that of a start that was counted.
                (
                    format!("    {count}\n"),
                    format!(
                    "    if [ \"${{zoi_counted}}\" = \"1\" ]; then\n        \
                     chainloader '{path}' @1\n    else\n        chainloader \
                     '{path}'\n    fi\n"
                )
                )
            } else {
                (String::new(), format!("    chainloader '{path}'\n"))
            };
        let _ = write!(
            config,
            "menuentry '{}' --unrestricted --id '{}' {{\n{count}    search \
             --no-floppy --set=root --file '{path}'\n{start}}}\n",
            quote(&entry.title),
            quote(&entry.id)
        );
    }
    if selection.contains("function ") {
        // It goes back to the menu.
        let _ = write!(
            config,
            "menuentry '{}' --unrestricted --id '{}' {{\n    set \
             zoi_stopped=1\n}}\n",
            crate::steps::stop_title("The system"),
            crate::steps::STOP_ID
        );
    }
    config.push_str(
        "menuentry 'UEFI Firmware Settings' --unrestricted {\n    fwsetup\n}\n"
    );
    config
}

/// The `grub-mkstandalone` arguments building GRUB's image into `output`
/// with `config` (both paths inside the system) as its configuration.
#[must_use]
pub fn grub_mkstandalone_args(config: &Path, output: &Path) -> Vec<String> {
    vec![
        "--format=x86_64-efi".to_string(),
        format!("--output={}", output.display()),
        "--sbat=/usr/share/grub/sbat.csv".to_string(),
        "--disable-shim-lock".to_string(),
        format!("--modules={GRUB_MODULES}"),
        format!("--install-modules={GRUB_MODULES}"),
        "--locales=".to_string(),
        "--fonts=".to_string(),
        "--themes=".to_string(),
        format!("boot/grub/grub.cfg={}", config.display()),
    ]
}

/// GRUB's EFI images of the system under `root` on the ESP mounted at `esp`
/// (a host path): those [`build_grub`] built, else `EFI/<ID>/grub<arch>.efi`
/// (`ID` from its os-release) and a default-path loader with Zoi's menu.
/// Another system's GRUB on the same ESP is not among them. One Zoi built is
/// named also when it is gone, so that it is built again.
#[must_use]
pub fn grub_images(root: &Path, esp: &Path) -> Vec<PathBuf> {
    let recorded: Vec<PathBuf> =
        fs::read_to_string(root.join(GRUB_RECORD.trim_start_matches('/')))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.strip_prefix(GRUB_RECORD_IMAGE))
            .map(|image| root.join(image.trim_start_matches('/')))
            .filter(|image| image.starts_with(esp))
            .collect();
    if !recorded.is_empty() {
        return recorded;
    }
    let id = zoi_core::utils::os_release_in(root)
        .and_then(|mut fields| fields.remove("ID"))
        .filter(|id| !id.is_empty() && !id.contains(['/', '\\']));
    let mut images = id
        .map(|id| efi_files(&esp.join("EFI").join(id), "grub"))
        .unwrap_or_default();
    images.extend(fallback_loaders(esp, GRUB_CONFIG_TITLE.as_bytes()));
    // On removable media shim is the default loader, and GRUB beside it.
    let behind_shim = esp.join("EFI/BOOT").join(crate::shim::SECOND_STAGE);
    if file_contains(&behind_shim, GRUB_CONFIG_TITLE.as_bytes()) {
        images.push(behind_shim);
    }
    if images.is_empty() && !has_grub_directory(esp) {
        // Installed for removable media, before it was signed. With another
        // system's GRUB on the ESP it could be that one's.
        images = fallback_loaders(esp, b"GRUB");
    }
    images
}

/// Tells the system under `to` which GRUB images the one under `from` built
/// on the EFI partition they share, but not from what: the next
/// [`build_grub`] in `to` builds them again.
///
/// # Errors
///
/// Returns an error if the record in `to` cannot be written.
pub(crate) fn share_grub_images(from: &Path, to: &Path) -> Result<()> {
    let record = |root: &Path| root.join(GRUB_RECORD.trim_start_matches('/'));
    let images: String = fs::read_to_string(record(from))
        .unwrap_or_default()
        .split_inclusive('\n')
        .filter(|line| line.starts_with(GRUB_RECORD_IMAGE))
        .collect();
    let target = record(to);
    if images.is_empty() && !target.exists() {
        return Ok(());
    }
    zoi_core::atomic::write(&target, images, 0o644)
}

/// Whether a directory of the ESP but the default loader's has a GRUB.
fn has_grub_directory(esp: &Path) -> bool {
    fs::read_dir(esp.join("EFI"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().eq_ignore_ascii_case("BOOT"))
        .any(|entry| !efi_files(&entry.path(), "grub").is_empty())
}

/// What the images `outputs` are built from: the menu `config`, the
/// certificate of `key` and GRUB's own modules, and where they are.
fn grub_record(
    root: &Path,
    key: &SigningKey,
    outputs: &[PathBuf],
    config: &str
) -> Result<String> {
    use blake2::Digest as _;

    let dir = root.join(GRUB_PLATFORM_DIR.trim_start_matches('/'));
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "mod" || e == "img")
        })
        .collect();
    files.sort();
    let mut modules = blake2::Blake2b512::new();
    for file in &files {
        modules.update(blake2b_hex(file)?.as_bytes());
    }
    let mut record = format!(
        "menu {}\ncertificate {}\nmodules {}\n",
        blake2b_hex_of(config.as_bytes()),
        certificate_hash(root, key)?,
        hex::encode(modules.finalize())
    );
    for output in outputs {
        record.push_str(GRUB_RECORD_IMAGE);
        record.push_str(&guest_path(root, output).display().to_string());
        record.push('\n');
    }
    Ok(record)
}

/// Builds GRUB's signed image with `config` ([`grub_config`]) into each of
/// `outputs` (host paths under `root`) and signs it with `key`. Images
/// already built from the same configuration, GRUB and key are left alone.
/// Returns what was built.
///
/// # Errors
///
/// Returns an error if `grub-mkstandalone` or signing fails; the image
/// before stays, and is built again the next time.
pub fn build_grub(
    root: &Path,
    key: &SigningKey,
    outputs: &[PathBuf],
    config: &str
) -> Result<Vec<String>> {
    if outputs.is_empty() {
        return Ok(Vec::new());
    }
    let record_path = root.join(GRUB_RECORD.trim_start_matches('/'));
    let record = grub_record(root, key, outputs, config)?;
    let current = fs::read_to_string(&record_path).is_ok_and(|r| r == record)
        && outputs
            .iter()
            .all(|o| file_signature(o) == Signature::Signed);
    if current {
        return Ok(Vec::new());
    }
    let program = program_path(root, "grub-mkstandalone").ok_or_else(|| {
        anyhow!(
            "grub-mkstandalone is not installed in {}: install grub",
            root.display()
        )
    })?;
    let kept = root.join(GRUB_EMBEDDED_CONFIG.trim_start_matches('/'));
    zoi_core::atomic::write(&kept, config, 0o644)?;
    let mut built = Vec::new();
    for output in outputs {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut staged = output.as_os_str().to_owned();
        staged.push(".zoi-grub");
        let staged = PathBuf::from(staged);
        let mut command = Command::new(&program);
        command.args(grub_mkstandalone_args(
            &guest_path(root, &kept),
            &guest_path(root, &staged)
        ));
        let result = crate::kernel::run_in_root(root, &mut command)
            .and_then(|ok| {
                if ok && staged.is_file() {
                    Ok(())
                } else {
                    Err(anyhow!("grub-mkstandalone failed"))
                }
            })
            .and_then(|()| sign_file(root, key, &staged, output));
        let _ = fs::remove_file(&staged);
        if let Err(e) = result {
            return Err(e.context(format!("building {}", output.display())));
        }
        built.push(guest_path(root, output).display().to_string());
    }
    // Only now: a build that was interrupted is not current.
    zoi_core::atomic::write(&record_path, record, 0o644)?;
    Ok(built)
}

/// The ESP of the system under `root` (a host path): `efi_dir` (a path
/// inside it) when given, else the first of `/efi`, `/boot/efi` and
/// `/boot` holding an `EFI` directory.
#[must_use]
pub fn esp_dir(root: &Path, efi_dir: Option<&str>) -> Option<PathBuf> {
    let in_root = |guest: &str| root.join(guest.trim_start_matches('/'));
    if let Some(dir) = efi_dir {
        return Some(in_root(dir));
    }
    ["/efi", "/boot/efi", "/boot"]
        .into_iter()
        .map(in_root)
        .find(|dir| dir.join("EFI").is_dir())
}

/// Whether a transaction that changed `modified_files` replaced a boot
/// binary that is signed: systemd-boot, fwupd's EFI application, Limine's
/// executables, what GRUB's image is built from, or shim.
#[must_use]
pub fn transaction_touched_boot_binaries(modified_files: &[String]) -> bool {
    modified_files.iter().any(|file| {
        let file = file.replace("${usrroot}", "");
        [
            SYSTEMD_BOOT_DIR,
            FWUPD_EFI_DIR,
            LIMINE_SHARE_DIR,
            GRUB_PLATFORM_DIR,
            crate::shim::SHARE_DIR
        ]
        .iter()
        .any(|dir| file.contains(&format!("{dir}/")))
    })
}

/// A boot file and how it is signed, for `zoi system secure-boot status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatus {
    /// The file, inside the system.
    pub path: PathBuf,
    /// What it is.
    pub what: String,
    /// Its signature.
    pub signature: Signature
}

/// The boot files of the system under `root` that have to be signed under
/// Secure Boot (`loader`'s, the unified kernel images in `uki_dirs`, and
/// fwupd's), and how they are.
#[must_use]
pub fn boot_files(
    root: &Path,
    loader: Loader,
    esp: Option<&Path>,
    uki_dirs: &[PathBuf]
) -> Vec<FileStatus> {
    let status = |path: &Path, what: &str| FileStatus {
        path: guest_path(root, path),
        what: what.to_string(),
        signature: file_signature(path)
    };
    let mut files: Vec<FileStatus> = signing_plan(root, loader, esp)
        .iter()
        .map(|target| status(&target.output, &target.what))
        .collect();
    if let Some(esp) = esp {
        match loader {
            Loader::Limine => {
                for binary in limine_binaries(esp) {
                    files.push(status(&binary, "Limine"));
                }
            }
            Loader::Grub => {
                for image in grub_images(root, esp) {
                    files.push(status(&image, "GRUB"));
                }
            }
            Loader::SystemdBoot | Loader::Other => {}
        }
    }
    for dir in uki_dirs {
        for image in efi_files(dir, crate::uki::UKI_PREFIX) {
            files.push(status(&image, "unified kernel image"));
        }
    }
    files.dedup_by(|a, b| a.path == b.path);
    files
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Writes `value` into `bytes` at `at`.
    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        if let Some(slot) = bytes.get_mut(at..at + value.len()) {
            slot.copy_from_slice(value);
        }
    }

    /// A minimal PE32+ header with the certificate table at `cert`.
    fn pe(cert: (u32, u32)) -> Vec<u8> {
        let mut bytes = vec![0_u8; 512];
        put(&mut bytes, 0, b"MZ");
        put(&mut bytes, 0x3c, &0x80_u32.to_le_bytes());
        put(&mut bytes, 0x80, b"PE\0\0");
        let optional = 0x80 + 24;
        put(&mut bytes, optional, &0x20b_u16.to_le_bytes());
        put(&mut bytes, optional + 108, &16_u32.to_le_bytes());
        let table = optional + 112 + 32;
        put(&mut bytes, table, &cert.0.to_le_bytes());
        put(&mut bytes, table + 4, &cert.1.to_le_bytes());
        bytes
    }

    #[test]
    #[cfg(unix)]
    fn a_newly_installed_loader_is_signed_again_whatever_its_build_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("systemd-bootx64.efi");
        let output = dir.path().join("systemd-bootx64.efi.signed");
        fs::write(&source, pe((0, 0))).expect("write");
        fs::write(&output, pe((512, 8))).expect("write");
        assert!(up_to_date(&source, &output));

        // An update installs a loader built before the old one was signed.
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&source, pe((0, 0))).expect("write");
        let built = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::open(&source)
            .and_then(|f| f.set_times(fs::FileTimes::new().set_modified(built)))
            .expect("set times");
        assert!(!up_to_date(&source, &output));
    }

    #[test]
    fn efi_variables_are_read_after_their_attributes() {
        use SecureBootState as S;

        // Attributes 0x06 (boot service and runtime access), then the
        // value.
        let on = [0x06, 0, 0, 0, 1];
        let off = [0x06, 0, 0, 0, 0];
        assert_eq!(efi_variable_flag(&on), Some(true));
        assert_eq!(efi_variable_flag(&off), Some(false));
        assert_eq!(efi_variable_flag(&[0x06, 0, 0, 0]), None);
        // The attributes alone never make it true.
        assert_eq!(efi_variable_flag(&[0x07, 0, 0, 0, 0]), Some(false));
        assert_eq!(state_from(false, Some(&on), None), S::Unsupported);
        assert_eq!(state_from(true, Some(&on), Some(&off)), S::Enabled);
        assert_eq!(state_from(true, Some(&off), Some(&off)), S::Disabled);
        assert_eq!(state_from(true, Some(&off), Some(&on)), S::SetupMode);
        assert_eq!(state_from(true, None, None), S::Unsupported);
        assert_eq!(state_from(true, None, Some(&off)), S::Disabled);
    }

    #[test]
    fn firmware_state_reads_efivarfs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let efi = dir.path().join("efi");
        assert_eq!(firmware_state_in(&efi), SecureBootState::Unsupported);
        let vars = efi.join("efivars");
        fs::create_dir_all(&vars).expect("mkdir");
        // Other variables must not count (the old check took any).
        fs::write(vars.join("Boot0000-x"), [7, 0, 0, 0, 1]).expect("write");
        assert_eq!(firmware_state_in(&efi), SecureBootState::Unsupported);
        let var =
            |name: &str| vars.join(format!("{name}-{EFI_GLOBAL_VARIABLE}"));
        fs::write(var("SecureBoot"), [6, 0, 0, 0, 1]).expect("write");
        fs::write(var("SetupMode"), [6, 0, 0, 0, 0]).expect("write");
        assert_eq!(firmware_state_in(&efi), SecureBootState::Enabled);
        fs::write(var("SetupMode"), [6, 0, 0, 0, 1]).expect("write");
        assert_eq!(firmware_state_in(&efi), SecureBootState::SetupMode);
    }

    #[test]
    fn signing_follows_the_setting_then_the_firmware() {
        use SecureBootState as S;
        let decide = Policy::decide;
        // (sign, enforced, required)
        let off = (false, false, false);
        assert_eq!(decide(Some(false), S::Enabled, true, true), off);
        assert_eq!(decide(Some(true), S::Disabled, true, false), {
            (true, true, true)
        });
        assert_eq!(decide(None, S::Enabled, true, false), (true, true, true));
        assert_eq!(decide(None, S::Disabled, true, true), (true, false, false));
        assert_eq!(decide(None, S::SetupMode, true, false), off);
        // Another root is never under this machine's Secure Boot...
        assert_eq!(decide(None, S::Enabled, false, false), off);
        // ...but one asked for is enforced (its lockdown), and signed once
        // its key is there; a missing key is not an error while it is
        // being built.
        assert_eq!(decide(Some(true), S::Disabled, false, false), {
            (false, true, false)
        });
        assert_eq!(decide(Some(true), S::Disabled, false, true), {
            (true, true, false)
        });
        let policy = Policy {
            state: S::Enabled,
            source: KeySource::Sbctl,
            key: None,
            sign: true,
            enforced: true,
            required: true
        };
        let error = policy.signing_key().expect_err("no key");
        assert!(format!("{error}").contains("sbctl create-keys"));
    }

    #[test]
    fn keys_come_from_sbctl_or_a_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let put = |guest: &str| {
            let path = root.path().join(guest.trim_start_matches('/'));
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(path, "x").expect("write");
        };
        assert_eq!(find_key(root.path(), &KeySource::Sbctl), None);
        put(SBCTL_KEY);
        put(SBCTL_CERT);
        let sbctl = find_key(root.path(), &KeySource::Sbctl).expect("sbctl");
        assert!(sbctl.is_sbctl());
        put("/etc/keys/db.key");
        put("/etc/keys/db.crt");
        let config = SecureBootConfig {
            keys: Some("/etc/keys/".to_string()),
            ..Default::default()
        };
        let source = KeySource::from_config(Some(&config));
        let dir = find_key(root.path(), &source).expect("directory");
        assert_eq!(dir.cert, Path::new("/etc/keys/db.crt"));
        assert!(!dir.is_sbctl());
    }

    #[test]
    fn the_signing_tool_is_chosen_in_order() {
        let sbctl = SigningKey {
            key: SBCTL_KEY.into(),
            cert: SBCTL_CERT.into()
        };
        let other = SigningKey {
            key: "/k/db.key".into(),
            cert: "/k/db.pem".into()
        };
        let only =
            |names: &'static [&'static str]| move |p: &str| names.contains(&p);
        assert_eq!(
            choose_tool(only(&["sbsign", "sbctl", "systemd-sbsign"]), &sbctl),
            Some(SignTool::SystemdSbsign)
        );
        assert_eq!(
            choose_tool(only(&["sbsign", "sbctl"]), &sbctl),
            Some(SignTool::Sbctl)
        );
        // sbctl signs with its own keys only.
        assert_eq!(
            choose_tool(only(&["sbsign", "sbctl"]), &other),
            Some(SignTool::Sbsign)
        );
        assert_eq!(choose_tool(only(&["sbctl"]), &other), None);
        let args = sign_args(
            SignTool::Sbsign,
            &other,
            Path::new("/in.efi"),
            Path::new("/out.efi")
        );
        assert_eq!(
            args,
            [
                "--key",
                "/k/db.key",
                "--cert",
                "/k/db.pem",
                "--output",
                "/out.efi",
                "/in.efi"
            ]
        );
        let args = sign_args(
            SignTool::SystemdSbsign,
            &other,
            Path::new("/in.efi"),
            Path::new("/out.efi")
        );
        assert_eq!(args.first().map(String::as_str), Some("sign"));
        assert!(args.contains(&"--certificate=/k/db.pem".to_string()));
    }

    #[test]
    fn pe_signatures_are_read_from_the_certificate_table() {
        assert_eq!(pe_certificate_table(&pe((0, 0))), Some((0, 0)));
        assert_eq!(pe_certificate_table(&pe((4096, 512))), Some((4096, 512)));
        assert_eq!(pe_certificate_table(b"\x7fELF"), None);
        let mut pe32 = pe((0, 0));
        put(&mut pe32, 0x98, &0x10b_u16.to_le_bytes());
        assert!(pe_certificate_table(&pe32).is_some());
        let dir = tempfile::tempdir().expect("tempdir");
        let signed = dir.path().join("signed.efi");
        fs::write(&signed, pe((1024, 16))).expect("write");
        let unsigned = dir.path().join("unsigned.efi");
        fs::write(&unsigned, pe((0, 0))).expect("write");
        let text = dir.path().join("initramfs.img");
        fs::write(&text, "070701").expect("write");
        assert_eq!(file_signature(&signed), Signature::Signed);
        assert_eq!(file_signature(&unsigned), Signature::Unsigned);
        assert_eq!(file_signature(&text), Signature::NotPe);
        assert_eq!(
            file_signature(&dir.path().join("none")),
            Signature::Missing
        );
    }

    /// A root with every bootloader's files, and an ESP at `/boot`.
    fn boot_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("tempdir");
        let put = |guest: &str, content: &[u8]| {
            let path = root.path().join(guest);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(path, content).expect("write");
        };
        let sd = b"MZ #### LoaderInfo: systemd-boot 262 ####";
        put("usr/lib/systemd/boot/efi/systemd-bootx64.efi", sd);
        put("usr/lib/systemd/boot/efi/linuxx64.efi.stub", b"MZ");
        put("boot/EFI/systemd/systemd-bootx64.efi", sd);
        put("boot/EFI/BOOT/BOOTX64.EFI", sd);
        put("etc/os-release", b"ID=parlex\n");
        put("boot/EFI/parlex/grubx64.efi", b"MZ GNU GRUB");
        put("boot/EFI/ubuntu/grubx64.efi", b"MZ GNU GRUB");
        put("boot/EFI/Microsoft/Boot/bootmgfw.efi", b"MZ");
        put("boot/EFI/limine/BOOTX64.EFI", b"MZ Limine");
        put("usr/lib/fwupd/efi/fwupdx64.efi", b"MZ");
        root
    }

    #[test]
    fn each_bootloader_signs_its_own_files() {
        let root = boot_root();
        let esp = root.path().join("boot");
        let outputs = |loader| {
            signing_plan(root.path(), loader, Some(&esp))
                .into_iter()
                .map(|t| {
                    let same = t.source == t.output;
                    let path = t
                        .output
                        .strip_prefix(root.path())
                        .map(Path::to_path_buf)
                        .unwrap_or_default();
                    format!(
                        "{}{}",
                        path.display(),
                        if same { "" } else { " <-" }
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            outputs(Loader::SystemdBoot),
            [
                "usr/lib/systemd/boot/efi/systemd-bootx64.efi.signed <-",
                "boot/EFI/systemd/systemd-bootx64.efi",
                "boot/EFI/BOOT/BOOTX64.EFI",
                "usr/lib/fwupd/efi/fwupdx64.efi.signed <-"
            ]
        );
        // GRUB's image is built and signed by build_grub; the
        // default-path loader is systemd-boot's, and another system's loader
        // is never touched.
        assert_eq!(
            outputs(Loader::Grub),
            ["usr/lib/fwupd/efi/fwupdx64.efi.signed <-"]
        );
        let own = [esp.join("EFI/parlex/grubx64.efi")];
        assert_eq!(grub_images(root.path(), &esp), own);
        assert_eq!(
            outputs(Loader::Limine),
            ["usr/lib/fwupd/efi/fwupdx64.efi.signed <-"]
        );
        assert_eq!(limine_binaries(&esp), [esp.join("EFI/limine/BOOTX64.EFI")]);
        assert!(Loader::from_name("grub2").boots_ukis());
        assert!(!Loader::from_name("limine").boots_ukis());
    }

    #[test]
    fn files_already_signed_are_kept() {
        let root = boot_root();
        let source = root
            .path()
            .join("usr/lib/systemd/boot/efi/systemd-bootx64.efi");
        // Signed by the distribution: never signed again.
        fs::write(&source, pe((1024, 16))).expect("write");
        let not_pe = root.path().join("boot/EFI/parlex/grubx64.efi");
        let targets = [
            SignTarget::beside(source, "systemd-boot"),
            SignTarget::in_place(not_pe, "GRUB")
        ];
        let key = SigningKey {
            key: SBCTL_KEY.into(),
            cert: SBCTL_CERT.into()
        };
        let report = sign_targets(root.path(), &key, &targets);
        assert_eq!(report.signed, Vec::<String>::new());
        assert_eq!(report.kept.len(), 1, "{report:?}");
        assert_eq!(report.errors.len(), 1, "{report:?}");
    }

    #[test]
    fn grubs_images_are_those_built_before() {
        let root = boot_root();
        let esp = root.path().join("boot");
        let removable = esp.join("EFI/BOOT/BOOTX64.EFI");
        let record = root.path().join(GRUB_RECORD.trim_start_matches('/'));
        zoi_core::atomic::write(
            &record,
            "menu x\nimage /boot/EFI/BOOT/BOOTX64.EFI\n",
            0o644
        )
        .expect("record");
        assert_eq!(
            grub_images(root.path(), &esp),
            std::slice::from_ref(&removable)
        );
        // Also when it was deleted: it is built again.
        fs::remove_file(&removable).expect("remove");
        assert_eq!(
            grub_images(root.path(), &esp),
            std::slice::from_ref(&removable)
        );

        // Without a record or a directory of its own, a default loader that
        // may be Ubuntu's is left alone, one with Zoi's menu is not.
        fs::remove_file(&record).expect("remove");
        fs::remove_dir_all(esp.join("EFI/parlex")).expect("remove");
        fs::write(&removable, b"MZ GNU GRUB").expect("write");
        assert_eq!(grub_images(root.path(), &esp), Vec::<PathBuf>::new());
        fs::write(&removable, grub_config(&[], 3, "")).expect("write");
        assert_eq!(grub_images(root.path(), &esp), [removable]);
    }

    /// A key in `root` whose certificate is `text`.
    fn key_in(root: &Path, text: &str) -> SigningKey {
        let dir = root.join("keys");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("db.pem"), text).expect("write");
        SigningKey {
            key: "/keys/db.key".into(),
            cert: "/keys/db.pem".into()
        }
    }

    #[test]
    fn files_signed_with_an_older_key_are_told() {
        let root = tempfile::tempdir().expect("tempdir");
        let file = root.path().join("loader.efi");
        fs::write(&file, pe((1024, 16))).expect("write");
        let key = key_in(root.path(), "first");
        // Its vendor's, for all that is known.
        assert_eq!(signer_of(root.path(), &key, &file), Signer::Unknown);
        record_signed(root.path(), &key, &file).expect("record");
        assert_eq!(signer_of(root.path(), &key, &file), Signer::Current);
        // A copy is known, too.
        let copy = root.path().join("copy.efi");
        fs::copy(&file, &copy).expect("copy");
        assert_eq!(signer_of(root.path(), &key, &copy), Signer::Current);
        let key = key_in(root.path(), "second");
        assert_eq!(signer_of(root.path(), &key, &file), Signer::Older);

        // It is signed again from the packaged file: not possible here, as
        // there is no signing tool, but no longer taken as done.
        let pristine = root.path().join("pristine.efi");
        fs::write(&pristine, pe((0, 0))).expect("write");
        let target = SignTarget::in_place(file, "loader").copied_from(pristine);
        let report = sign_targets(root.path(), &key, &[target]);
        assert!(report.kept.is_empty(), "{report:?}");
        assert_eq!(report.errors.len(), 1, "{report:?}");
    }

    #[test]
    fn grubs_image_is_built_again_when_its_parts_change() {
        let root = tempfile::tempdir().expect("tempdir");
        let modules =
            root.path().join(GRUB_PLATFORM_DIR.trim_start_matches('/'));
        fs::create_dir_all(&modules).expect("mkdir");
        fs::write(modules.join("chain.mod"), "2.12").expect("write");
        let image = root.path().join("grubx64.efi");
        fs::write(&image, pe((1024, 16))).expect("write");
        let outputs = [image];
        let key = key_in(root.path(), "first");
        let record =
            grub_record(root.path(), &key, &outputs, "menu").expect("record");
        let path = root.path().join(GRUB_RECORD.trim_start_matches('/'));
        zoi_core::atomic::write(&path, &record, 0o644).expect("write");
        let build = |key: &SigningKey, menu: &str| {
            build_grub(root.path(), key, &outputs, menu)
        };
        assert_eq!(build(&key, "menu").expect("ok"), Vec::<String>::new());
        // There is no grub-mkstandalone to build it with.
        assert!(build(&key, "other").is_err());
        fs::write(modules.join("chain.mod"), "2.12-2").expect("write");
        assert!(build(&key, "menu").is_err());
        fs::write(modules.join("chain.mod"), "2.12").expect("write");
        let key = key_in(root.path(), "second");
        assert!(build(&key, "menu").is_err());
        // The record is that of the image there.
        assert_eq!(fs::read_to_string(&path).expect("read"), record);
    }

    #[test]
    fn grubs_image_only_chainloads() {
        let config = grub_config(
            &[GrubImageEntry {
                id: "zoios-6.12.1".to_string(),
                title: "Parlex Linux 6.12.1".to_string(),
                path: "/EFI/Linux/zoios-6.12.1.efi".to_string()
            }],
            3,
            ""
        );
        assert!(config.contains("set superusers=\"zoi\""), "{config}");
        assert!(
            config.contains(
                "menuentry 'Parlex Linux 6.12.1' --unrestricted --id \
                 'zoios-6.12.1' {\n    search --no-floppy --set=root --file \
                 '/EFI/Linux/zoios-6.12.1.efi'\n    chainloader \
                 '/EFI/Linux/zoios-6.12.1.efi'\n}"
            ),
            "{config}"
        );
        assert!(!config.contains("linux "), "{config}");
        assert!(!GRUB_MODULES.split(' ').any(|m| m == "linux"));
        let args = grub_mkstandalone_args(
            Path::new("/var/lib/zoi/secure-boot/grub.cfg"),
            Path::new("/boot/efi/EFI/parlex/grubx64.efi")
        );
        for wanted in [
            "--sbat=/usr/share/grub/sbat.csv",
            "--disable-shim-lock",
            "boot/grub/grub.cfg=/var/lib/zoi/secure-boot/grub.cfg"
        ] {
            assert!(args.contains(&wanted.to_string()), "{wanted}: {args:?}");
        }
    }

    #[test]
    fn limine_hashes_are_blake2b() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("empty");
        fs::write(&file, "").expect("write");
        // BLAKE2b-512 of the empty input.
        assert!(
            blake2b_hex(&file)
                .expect("hash")
                .starts_with("786a02f742015903c6c6fd852552d272912f4740e158")
        );
    }

    #[test]
    fn boot_binary_updates_are_noticed() {
        assert!(transaction_touched_boot_binaries(&["${usrroot}/usr/lib/\
                                                     systemd/boot/efi/\
                                                     systemd-bootx64.efi"
            .to_string()]));
        assert!(transaction_touched_boot_binaries(&["/usr/share/limine/\
                                                     BOOTX64.EFI"
            .to_string()]));
        assert!(transaction_touched_boot_binaries(&["/usr/lib/grub/\
                                                     x86_64-efi/chain.mod"
            .to_string()]));
        assert!(transaction_touched_boot_binaries(&["/usr/share/\
                                                     shim-signed/shimx64.\
                                                     efi"
        .to_string()]));
        assert!(!transaction_touched_boot_binaries(&["/usr/lib/systemd/\
                                                      systemd"
            .to_string()]));
    }
}
