//! Whether the system still starts: its kernels, their command line, the
//! bootloader and Secure Boot.

use std::fs;
use std::path::{Path, PathBuf};

use super::{Finding, Severity, System, mount_option, param};
use crate::boot::{Limine, detect_bootloader_in};
use crate::config::{AccessControl, DEFAULT_START_TIMEOUT};
use crate::kernel;
use crate::limine::LoaderVariables;
use crate::secure_boot::{
    KeySource, Loader, Policy, SecureBootState, fallback_loaders,
    limine_binaries
};
use crate::shim::{self, KeyState};

/// Where the firmware's variables are.
const EFI_VARIABLES: &str = "sys/firmware/efi/efivars";

/// Where the kernel shows what the firmware and shim know.
const EFI: &str = "sys/firmware/efi";

/// The variable with the certificates whose signatures the firmware takes.
const TRUSTED: &str =
    "sys/firmware/efi/efivars/db-d719b2cb-3d3a-4596-a3bc-dad00e67656f";

/// The seconds systemd gives a service or a disk to be there by default.
const SYSTEMD_TIMEOUT: u32 = 90;

/// How to have the root filesystem found.
const KEEP_ROOT: &str =
    "Put back what names the root filesystem, as `cat /proc/cmdline` shows it.";

/// What applying the configuration breaks about starting the system.
pub(super) fn check(system: &System) -> Vec<Finding> {
    let mut findings = no_kernel(system);
    findings.extend(shell_instead(
        system.config.system.kernel_params.as_deref().unwrap_or(""),
        system
            .applied
            .config
            .as_ref()
            .and_then(|config| config.system.kernel_params.as_deref())
            .unwrap_or("")
    ));
    findings.extend(no_init(system));
    findings.extend(no_unit(system));
    findings.extend(no_root(system));
    findings.extend(no_subvolume(system));
    findings.extend(still_locked(system));
    findings.extend(no_loader(system));
    findings.extend(no_partition(system));
    findings.extend(no_policy(system));
    findings.extend(no_shim(system));
    findings.extend(short_timeout(system));
    findings.extend(password_keymap(system));
    let secure_boot = system.config.secure_boot.as_ref();
    let policy = Policy::for_root(system.root, secure_boot);
    findings.extend(unsigned(system, &policy));
    findings
}

/// A finding about the kernel parameters.
fn about_params(severity: Severity, why: &str, fix: &str) -> Finding {
    Finding::new("system.kernel_params", severity, why, fix)
}

/// Every kernel goes with its package.
fn no_kernel(system: &System) -> Vec<Finding> {
    let root = system.root;
    let versions = kernel::installed_versions(root).unwrap_or_default();
    let mut kernels = versions
        .iter()
        .filter_map(|version| {
            let image = kernel::kernel_image_of(root, version)?;
            Some((version, image))
        })
        .peekable();
    if kernels.peek().is_none() {
        return Vec::new();
    }
    let removed = &system.facts.removed;
    let all_go = kernels.all(|(version, image)| {
        removed.contains(&format!("usr/lib/modules/{version}/vmlinuz"))
            || image
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .is_some_and(|image| removed.contains(image))
    });
    if !all_go {
        return Vec::new();
    }
    let kept = !kernel::retained_kernels(root).is_empty();
    vec![Finding::new(
        "packages",
        if kept {
            Severity::Warning
        } else {
            system.unless_installed()
        },
        &format!(
            "The package of every installed kernel is removed{}.",
            if kept {
                ", and only one kept from an earlier update is left to start"
            } else {
                ", so there is none left to start"
            }
        ),
        "Add a kernel to packages({...}). `zoi list` shows the one that is \
         installed."
    )]
}

/// Whether the kernel parameter `word` has the system stop before anybody can
/// log in as usual.
fn stops(word: &str) -> bool {
    const TARGETS: &[&str] =
        &["rescue", "emergency", "poweroff", "reboot", "halt"];
    const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "fish", "busybox"];

    if let Some(unit) = word.strip_prefix("systemd.unit=") {
        return unit
            .strip_suffix(".target")
            .is_some_and(|target| TARGETS.contains(&target));
    }
    if let Some(program) = word.strip_prefix("init=") {
        return program
            .rsplit('/')
            .next()
            .is_some_and(|name| SHELLS.contains(&name));
    }
    word.starts_with("rd.break=")
        || matches!(
            word,
            "rd.break"
                | "single"
                | "s"
                | "S"
                | "1"
                | "rescue"
                | "emergency"
                | "-b"
        )
}

/// The kernel parameters `params` end every start in a shell, or turn the
/// computer off. Those that are in `applied`, too, are what the user wants.
pub(super) fn shell_instead(params: &str, applied: &str) -> Vec<Finding> {
    let words: Vec<&str> = params
        .split_whitespace()
        .filter(|word| stops(word))
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let known = words
        .iter()
        .all(|word| applied.split_whitespace().any(|a| a == *word));
    let words = words.join(" ");
    vec![about_params(
        if known {
            Severity::Warning
        } else {
            Severity::Breaks
        },
        &format!(
            "With \"{words}\" no start gets as far as the login: it ends in a \
             shell for repairs, or the computer turns off."
        ),
        &format!(
            "Remove \"{words}\". To use it for one start, add it in the boot \
             menu instead."
        )
    )]
}

/// The program that starts everything is not there.
fn no_init(system: &System) -> Option<Finding> {
    let program = param(&system.cmdline, "init")?;
    (program.starts_with('/')
        && !stops(&format!("init={program}"))
        && !system.keeps(program))
    .then(|| {
        about_params(
            system.unless_installed(),
            &format!(
                "The kernel is to start {program}, which is not installed \
                 after this."
            ),
            "Remove init=: without it, systemd starts."
        )
    })
}

/// The unit to start is not there.
fn no_unit(system: &System) -> Option<Finding> {
    let unit = param(&system.cmdline, "systemd.unit")?;
    (!unit.contains('@')
        && !stops(&format!("systemd.unit={unit}"))
        && !system.keeps_unit(unit))
    .then(|| {
        about_params(
            system.unless_installed(),
            &format!(
                "systemd is to start {unit}, which is not installed after \
                 this."
            ),
            "Remove systemd.unit=: without it, the usual target starts."
        )
    })
}

/// Whether something else than `system.lua` can give the kernel, or its
/// initramfs, the parameter `key`.
fn given_elsewhere(system: &System, key: &str) -> bool {
    let files = ["etc/default/grub", "etc/dracut.conf"]
        .iter()
        .map(|file| system.root.join(file));
    let more = [
        "etc/default/grub.d",
        "etc/dracut.conf.d",
        "usr/lib/dracut/dracut.conf.d"
    ]
    .iter()
    .filter_map(|dir| fs::read_dir(system.root.join(dir)).ok())
    .flatten()
    .flatten()
    .map(|entry| entry.path());
    files
        .chain(more)
        .filter_map(|file| fs::read_to_string(file).ok())
        .any(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.starts_with('#'))
                .any(|line| {
                    line.contains(key)
                        || line
                            .replace(['"', '\'', ' '], "")
                            .starts_with("hostonly_cmdline=yes")
                })
        })
}

/// Where the device `name` of a `root=` is, when it can be looked up.
fn device_place(name: &str) -> Option<String> {
    let plain = |text: &str| {
        !text.is_empty()
            && !text.contains("..")
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.+/".contains(c))
    };
    if let Some(device) = name.strip_prefix("/dev/") {
        return plain(device).then(|| format!("dev/{device}"));
    }
    let (kind, value) = name.split_once('=')?;
    let dir = match kind {
        "UUID" => "by-uuid",
        "PARTUUID" => "by-partuuid",
        "LABEL" => "by-label",
        "PARTLABEL" => "by-partlabel",
        _ => return None
    };
    (plain(value) && !value.contains('/'))
        .then(|| format!("dev/disk/{dir}/{value}"))
}

/// Whether the device `name` is known not to be there.
fn is_missing(system: &System, name: &str) -> bool {
    // A disk that is unlocked at the start gets its name then.
    if name.starts_with("/dev/mapper/") && unlocks(&system.cmdline) {
        return false;
    }
    let Some(place) = device_place(name) else {
        return false;
    };
    let place = system.root.join(place);
    // Without the directory, nothing is known about the devices.
    place.parent().is_some_and(Path::is_dir)
        && fs::symlink_metadata(&place).is_err()
}

/// The root filesystem is not found.
fn no_root(system: &System) -> Option<Finding> {
    let now = param(&system.running, "root")?;
    if let Some(new) = param(&system.cmdline, "root") {
        return (new != now && is_missing(system, new)).then(|| {
            about_params(
                Severity::Breaks,
                &format!(
                    "The root filesystem is to be on root={new}, but there is \
                     no such device: the start waits for it and stops."
                ),
                &format!("Set root={now}, which it is on now.")
            )
        });
    }
    if given_elsewhere(system, "root=") {
        return None;
    }
    // systemd can find a partition by its type, but neither the subvolume in
    // it nor what is not a partition.
    let needed = param(&system.running, "rootflags")
        .and_then(|flags| mount_option(flags, "subvol"))
        .is_some()
        || unlocks(&system.running)
        || now.starts_with("ZFS=")
        || now.starts_with("zfs:")
        || now.starts_with("/dev/mapper/");
    Some(about_params(
        if needed {
            Severity::Breaks
        } else {
            Severity::Warning
        },
        &format!(
            "Nothing says where the root filesystem is: the system runs with \
             root={now}, which is not in kernel_params. {}",
            if needed {
                "The start stops there."
            } else {
                "It starts only if systemd finds the partition by its type."
            }
        ),
        KEEP_ROOT
    ))
}

/// The root filesystem has another subvolume than is mounted.
fn no_subvolume(system: &System) -> Option<Finding> {
    let known = system.facts.subvolumes.as_ref()?;
    // Another filesystem has others.
    if param(&system.cmdline, "root")? != param(&system.running, "root")? {
        return None;
    }
    let flags = param(&system.cmdline, "rootflags").unwrap_or_default();
    if mount_option(flags, "subvolid").is_some() {
        return None;
    }
    let now = mount_option(param(&system.running, "rootflags")?, "subvol")?;
    let Some(new) = mount_option(flags, "subvol") else {
        return (known.top_is_default
            && !given_elsewhere(system, "rootflags="))
        .then(|| {
            about_params(
                Severity::Breaks,
                &format!(
                    "The system is in the subvolume {now}, which \
                     kernel_params no longer name: the top of the filesystem \
                     is mounted instead, where no system is."
                ),
                &format!("Add rootflags=subvol={now}.")
            )
        });
    };
    let name = new.trim_matches('/');
    let there = name.is_empty() || known.names.iter().any(|n| n == name);
    (!there).then(|| {
        about_params(
            Severity::Breaks,
            &format!(
                "The root filesystem has no subvolume {new}, so it cannot be \
                 mounted."
            ),
            &format!("Set rootflags=subvol={now}, which it is now.")
        )
    })
}

/// Whether the command line `cmdline` unlocks an encrypted disk.
fn unlocks(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|word| {
        word.starts_with("rd.luks.uuid=")
            || word.starts_with("rd.luks.name=")
            || word.starts_with("cryptdevice=")
    })
}

/// An encrypted disk is not unlocked any more.
fn still_locked(system: &System) -> Option<Finding> {
    if !unlocks(&system.running)
        || unlocks(&system.cmdline)
        || ["rd.luks.", "cryptdevice="]
            .iter()
            .any(|key| given_elsewhere(system, key))
    {
        return None;
    }
    let root = param(&system.cmdline, "root")?;
    // An unencrypted disk that is there may be the new root.
    if Some(root) != param(&system.running, "root") {
        return None;
    }
    let listed = system.text("etc/crypttab").lines().any(|line| {
        let line = line.trim();
        !line.is_empty() && !line.starts_with('#')
    });
    let alone = !listed && root != "gpt-auto";
    Some(about_params(
        if alone {
            Severity::Breaks
        } else {
            Severity::Warning
        },
        &format!(
            "The root filesystem is on an encrypted disk, and what unlocks it \
             (rd.luks) is no longer in kernel_params{}.",
            if alone {
                ": it is never found"
            } else {
                ". It starts only if the initramfs knows the disk from \
                 /etc/crypttab"
            }
        ),
        "Put back the rd.luks parameters, as `cat /proc/cmdline` shows them."
    ))
}

/// The host paths of where the EFI system partition can be.
fn partitions(system: &System) -> Vec<PathBuf> {
    let efi_dir = system
        .config
        .bootloader
        .as_ref()
        .and_then(|bootloader| bootloader.efi_dir.as_deref());
    efi_dir
        .into_iter()
        .chain(["/boot", "/boot/efi", "/efi"])
        .map(|dir| system.root.join(dir.trim_start_matches('/')))
        .collect()
}

/// The entries of the directory `dir`.
fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
}

/// Whether a file of `loader` that starts the computer is found.
fn is_set_up(system: &System, loader: Loader) -> bool {
    let named = |path: &Path, start: &str| {
        path.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(start)
        })
    };
    partitions(system).iter().any(|esp| match loader {
        Loader::SystemdBoot => {
            entries(&esp.join("EFI/systemd"))
                .any(|file| named(&file, "systemd-boot"))
                || !fallback_loaders(esp, b"systemd-boot").is_empty()
        }
        Loader::Grub => {
            entries(&esp.join("EFI"))
                .flat_map(|dir| entries(&dir))
                .any(|file| named(&file, "grub"))
                || !fallback_loaders(esp, b"grub").is_empty()
                || ["grub", "grub2"]
                    .iter()
                    .flat_map(|dir| entries(&esp.join(dir)))
                    .any(|dir| dir.join("core.img").is_file())
        }
        Loader::Limine => {
            !limine_binaries(esp).is_empty()
                || ["", "limine", "boot", "boot/limine"]
                    .iter()
                    .any(|dir| esp.join(dir).join("limine-bios.sys").is_file())
                || Limine::detect_in(system.root, None).is_some()
        }
        Loader::Other => true
    })
}

/// The bootloader is not there, or another one starts the computer.
fn no_loader(system: &System) -> Option<Finding> {
    let config = system.config.bootloader.as_ref();
    let name = config.map(|b| b.boot_type.trim()).unwrap_or_default();
    let has_kernel = kernel::installed_versions(system.root)
        .is_ok_and(|versions| !versions.is_empty());
    if name.is_empty() || !has_kernel {
        return None;
    }
    let setting = "bootloader.type";
    let new = match detect_bootloader_in(system.root, config) {
        Ok(manager) => Loader::from_name(manager.name()),
        // The one that is asked for may be among the new packages.
        Err(_)
            if system.facts.installs
                && Loader::from_name(name) != Loader::Other =>
        {
            return None;
        }
        Err(e) => {
            return Some(Finding::new(
                setting,
                Severity::Warning,
                &format!(
                    "The boot menu cannot be written: {e:#} It stays as it \
                     is, without new kernels and kernel parameters."
                ),
                "Name the bootloader that starts this computer, which \
                 `bootctl status` shows."
            ));
        }
    };
    let applied = system.applied.config.as_ref()?.bootloader.as_ref();
    let old = detect_bootloader_in(system.root, applied).ok()?;
    if Loader::from_name(old.name()) == new {
        return None;
    }
    let fix = format!(
        "Set type = \"{}\", which starts it now. To change the bootloader, \
         install {name} on the EFI partition first.",
        old.name()
    );
    if !is_set_up(system, new) {
        return Some(Finding::new(
            setting,
            system.unless_installed(),
            &format!(
                "{name} is not set up on this computer. Its menu is written, \
                 but the computer goes on with the old one of {}, which no \
                 longer starts once an update replaces the kernel.",
                old.name()
            ),
            &fix
        ));
    }
    let running = LoaderVariables::in_dir(system.root.join(EFI_VARIABLES))
        .get("LoaderInfo")?;
    let kind = running.split_whitespace().next()?.to_ascii_lowercase();
    (Loader::from_name(&kind) != new).then(|| {
        Finding::new(
            setting,
            Severity::Warning,
            &format!(
                "The menu is written for {name}, but {running} started the \
                 computer. If the firmware goes on starting that one, its \
                 menu gets no new kernels."
            ),
            &fix
        )
    })
}

/// The boot files would go to the root filesystem, where the bootloader does
/// not look.
fn no_partition(system: &System) -> Option<Finding> {
    let config = system.config.bootloader.as_ref()?;
    if !system.root.join("sys/firmware/efi").is_dir() {
        return None;
    }
    let manager = detect_bootloader_in(system.root, Some(config)).ok()?;
    let loader = Loader::from_name(manager.name());
    let (setting, dir) = match (&config.xbootldr_dir, &config.efi_dir) {
        (Some(dir), _) if loader == Loader::SystemdBoot => {
            ("bootloader.xbootldr_dir", dir)
        }
        (_, Some(dir)) if loader != Loader::Grub => ("bootloader.efi_dir", dir),
        _ => return None
    };
    let mounts = system.text("proc/self/mounts");
    let points = || {
        mounts
            .lines()
            .filter_map(|line| line.split_whitespace().nth(1))
    };
    // One that is not told apart from the root would be a false alarm.
    if !points().any(|point| point == "/")
        || points().any(|point| {
            point != "/" && Path::new(dir).starts_with(Path::new(point))
        })
    {
        return None;
    }
    Some(Finding::new(
        setting,
        Severity::Breaks,
        &format!(
            "No partition is mounted at {dir}, so the boot menu and the \
             kernels would go to the root filesystem, where the bootloader \
             does not find them. Its old menu no longer starts once an update \
             replaces the kernel."
        ),
        "Mount the partition there, or name the directory where it is \
         mounted: `findmnt -t vfat` shows it."
    ))
}

/// systemd stops when `SELinux` is to be enforced and has no policy.
fn no_policy(system: &System) -> Option<Finding> {
    let security = system.config.security.as_ref()?;
    let off = system
        .cmdline
        .split_whitespace()
        .any(|word| matches!(word, "selinux=0" | "enforcing=0"));
    let enforcing = system
        .text("etc/selinux/config")
        .lines()
        .any(|line| line.trim() == "SELINUX=enforcing");
    if security.access_control != Some(AccessControl::Selinux)
        || off
        || !enforcing
    {
        return None;
    }
    let stays = zoi_core::selinux::file_contexts(system.root)
        .as_deref()
        .and_then(|policy| policy.strip_prefix(system.root).ok())
        .and_then(Path::to_str)
        .is_some_and(|policy| system.keeps(policy));
    (!stays).then(|| {
        Finding::new(
            "security.access_control",
            system.unless_installed(),
            "SELinux is on and enforced (/etc/selinux/config), but its policy \
             is not installed after this: systemd stops the start without it.",
            "Add the selinux-policy package to packages({...}), or set \
             access_control = \"none\"."
        )
    })
}

/// What was asked of shim cannot be done.
fn no_shim(system: &System) -> Option<Finding> {
    if system.config.secure_boot.as_ref()?.shim != Some(true) {
        return None;
    }
    let config = system.config.bootloader.as_ref();
    let manager = detect_bootloader_in(system.root, config).ok()?;
    let file = format!("{}/{}", shim::SHARE_DIR, shim::SHIM);
    let (why, fix) =
        if let Some(why) = shim::why_not(Loader::from_name(manager.name())) {
            (
                format!("{why}. The computer starts without it, as before."),
                "Remove shim = true, or use systemd-boot or GRUB."
            )
        } else if !system.facts.installs && !system.keeps(&file) {
            (
                "The bootloader is to start through shim, which is not \
                 installed after this: it is not set up or kept current."
                    .to_string(),
                "Add @core/shim-signed to packages({...})."
            )
        } else {
            return None;
        };
    Some(Finding::new(
        "secure_boot.shim",
        Severity::Warning,
        &why,
        fix
    ))
}

/// A start counts as hung before systemd has given up waiting.
fn short_timeout(system: &System) -> Option<Finding> {
    let seconds = system.config.bootloader.as_ref()?.start_timeout?;
    (1..SYSTEMD_TIMEOUT).contains(&seconds).then(|| {
        Finding::new(
            "bootloader.start_timeout",
            Severity::Warning,
            &format!(
                "A start without progress for {seconds} seconds counts as \
                 failed, and the computer restarts. systemd itself waits \
                 {SYSTEMD_TIMEOUT} seconds for a slow disk or service, so a \
                 start that would work can be stopped."
            ),
            &format!(
                "Set more than {SYSTEMD_TIMEOUT}, or leave it out for \
                 {DEFAULT_START_TIMEOUT}."
            )
        )
    })
}

/// The password of an encrypted disk is typed with other keys.
fn password_keymap(system: &System) -> Option<Finding> {
    let new = system.config.system.keymap.as_deref()?;
    let text = system.text("etc/vconsole.conf");
    let old = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("KEYMAP="))
        .next_back()
        .map(|value| value.trim_matches(['"', '\'']))
        .filter(|old| !old.is_empty())
        .unwrap_or("us");
    (old != new && unlocks(&system.running)).then(|| {
        Finding::new(
            "system.keymap",
            Severity::Warning,
            &format!(
                "The password of the encrypted disk is typed with this \
                 keyboard layout from the next start: \"{new}\", not \
                 \"{old}\"."
            ),
            "Be sure that you can type the password with it."
        )
    })
}

/// The certificate in the file `path`, as the firmware has it.
fn certificate(path: &Path) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let data = fs::read(path).ok()?;
    let Some((_, rest)) = std::str::from_utf8(&data)
        .ok()
        .and_then(|text| text.split_once("-----BEGIN CERTIFICATE-----"))
    else {
        return (!data.is_empty()).then_some(data);
    };
    let (body, _) = rest.split_once("-----END CERTIFICATE-----")?;
    let body: String = body.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .ok()
        .filter(|der| !der.is_empty())
}

/// The boot files get no signature that the firmware takes.
fn unsigned(system: &System, policy: &Policy) -> Option<Finding> {
    let config = system.config.secure_boot.as_ref();
    let on = policy.state == SecureBootState::Enabled;
    let applied = system.applied.config.as_ref();
    let was_off = applied
        .and_then(|config| config.secure_boot.as_ref())
        .is_some_and(|secure_boot| secure_boot.enabled == Some(false));
    if config.and_then(|c| c.enabled) == Some(false) {
        // Where it was off and the system runs, something else signs.
        return (on && !was_off).then(|| {
            Finding::new(
                "secure_boot.enabled",
                Severity::Breaks,
                "Secure Boot is on in the firmware, which then starts only \
                 signed files, and Zoi no longer signs them.",
                "Remove enabled = false, or turn Secure Boot off in the \
                 firmware's settings first."
            )
        });
    }
    if policy.sign && policy.key.is_none() {
        return Some(Finding::new(
            if policy.source == KeySource::Sbctl {
                "secure_boot.enabled"
            } else {
                "secure_boot.keys"
            },
            Severity::Warning,
            &format!(
                "The boot files have to be signed, and there is no key in {}. \
                 They stay as they are: new kernels, kernel parameters and \
                 boot menu settings have no effect.",
                policy.source.label()
            ),
            "Make a key and enroll it with `sbctl create-keys` and `sbctl \
             enroll-keys --microsoft`, or set keys in secure_boot({...}) to \
             the directory it is in."
        ));
    }
    not_enrolled(system, policy)
        .filter(|_| on)
        .or_else(|| no_ukify(system, policy))
}

/// The firmware does not know the key that signs the boot files.
fn not_enrolled(system: &System, policy: &Policy) -> Option<Finding> {
    let key = policy.key.as_ref().filter(|_| policy.sign)?;
    let cert = key.cert.to_str()?.trim_start_matches('/');
    let der = certificate(&system.root.join(cert))?;
    let state = shim::key_state_in(&system.root.join(EFI), &der);
    if state == KeyState::Enrolled || !system.root.join(TRUSTED).is_file() {
        return None;
    }
    if state == KeyState::Waiting {
        return Some(Finding::new(
            "secure_boot.keys",
            Severity::Warning,
            "Secure Boot is on, and the key that signs the boot files still \
             waits to be confirmed.",
            "Confirm it at the next start, in front of the computer: choose \
             \"Enroll MOK\" in MokManager and type the one-time password."
        ));
    }
    let placed = system.root.join(shim::CERTIFICATE.trim_start_matches('/'));
    let wanted = system.config.secure_boot.as_ref().and_then(|c| c.shim);
    if wanted == Some(true) || placed.is_file() {
        // The certificate to enroll is only there once shim is set up.
        return Some(Finding::new(
            "secure_boot.shim",
            if placed.is_file() {
                Severity::Breaks
            } else {
                Severity::Warning
            },
            "Secure Boot is on, and neither the firmware nor shim knows the \
             key that signs the boot files: the computer does not start with \
             them.",
            &format!(
                "{} {}.",
                if placed.is_file() {
                    "Before you apply this,"
                } else {
                    "Once this is applied and before you restart,"
                },
                shim::enroll_advice()
            )
        ));
    }
    // Another key's certificate can be signed by one that is enrolled.
    let own = policy.source == KeySource::Sbctl;
    Some(Finding::new(
        "secure_boot.keys",
        if own {
            Severity::Breaks
        } else {
            Severity::Warning
        },
        &format!(
            "Secure Boot is on, and the firmware does not have the \
             certificate /{cert}: it does not start what Zoi signs with this \
             key{}.",
            if own {
                ""
            } else {
                ", unless it has the one that issued it"
            }
        ),
        "Enroll it with the firmware in setup mode (`sbctl enroll-keys \
         --microsoft` for sbctl's), or name the key that is enrolled."
    ))
}

/// What makes the unified kernel images is not there.
fn no_ukify(system: &System, policy: &Policy) -> Option<Finding> {
    let config = system.config.bootloader.as_ref();
    let wanted = config.is_some_and(|bootloader| bootloader.uki);
    let manager = detect_bootloader_in(system.root, config).ok()?;
    let images = (wanted
        || (policy.sign && Loader::from_name(manager.name()).boots_ukis()))
        && manager.uki_dir().is_some();
    let there = crate::unchanged::UKIFY.iter().any(|p| system.keeps(p));
    (images && !there && !system.facts.installs).then(|| {
        Finding::new(
            if wanted {
                "bootloader.uki"
            } else {
                "secure_boot"
            },
            Severity::Warning,
            "The unified kernel images that the computer is to start cannot \
             be made, as ukify is not installed after this. New kernels and \
             kernel parameters have no effect.",
            "Add the package that has ukify to packages({...})."
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::tests::{Machine, NOTHING, breaks, warns};
    use super::super::{Facts, Subvolumes};
    use super::*;
    use crate::config::parse_system_lua;

    /// The `system.lua` with the kernel parameters `params`.
    fn params(params: &str) -> String {
        format!("system({{ kernel_params = \"{params}\" }})")
    }

    /// The setting of the most findings here.
    const PARAMS: &str = "system.kernel_params";

    #[test]
    fn a_start_does_not_end_in_a_shell_unnoticed() {
        let machine = Machine::new("");
        for word in [
            "single",
            "rd.break=pre-mount",
            "init=/bin/bash",
            "systemd.unit=rescue.target"
        ] {
            assert_eq!(machine.check(&params(word)), breaks(PARAMS), "{word}");
            assert_eq!(shell_instead(word, "").len(), 1, "{word}");
        }
        assert_eq!(machine.check(&params("quiet rw loglevel=1")), NOTHING);
        machine.applied(&params("quiet single"), &[]);
        assert_eq!(machine.check(&params("single")), warns(PARAMS));
    }

    #[test]
    fn what_starts_is_there() {
        let mut machine = Machine::new("");
        machine.program("usr/lib/systemd/systemd");
        machine.put("usr/lib/systemd/system/graphical.target", "");
        let good =
            "init=/usr/lib/systemd/systemd systemd.unit=graphical.target";
        assert_eq!(machine.check(&params(good)), NOTHING);
        assert_eq!(
            machine.check(&params("init=/usr/lib/systemd/sytemd")),
            breaks(PARAMS)
        );
        let unit = params("systemd.unit=graphcal.target");
        assert_eq!(machine.check(&unit), breaks(PARAMS));
        machine.facts.installs = true;
        assert_eq!(machine.check(&unit), warns(PARAMS));
    }

    #[test]
    fn the_root_filesystem_is_found() {
        let machine = Machine::new("root=UUID=a1 rw quiet");
        machine.put("dev/disk/by-uuid/a1", "");
        machine.put("dev/disk/by-uuid/b2", "");
        assert_eq!(machine.check(&params("root=UUID=a1 rw")), NOTHING);
        assert_eq!(machine.check(&params("root=UUID=b2 rw")), NOTHING);
        assert_eq!(machine.check(&params("root=UUID=c3 rw")), breaks(PARAMS));
        // Nothing is known about labels.
        assert_eq!(machine.check(&params("root=LABEL=a rw")), NOTHING);
        assert_eq!(machine.check(&params("rw")), warns(PARAMS));
        machine
            .put("etc/default/grub", "GRUB_CMDLINE_LINUX=\"root=UUID=a1\"\n");
        assert_eq!(machine.check(&params("rw")), NOTHING);
    }

    #[test]
    fn the_subvolume_is_there() {
        let mut machine =
            Machine::new("root=UUID=a1 rootflags=subvol=@,compress=zstd rw");
        machine.put("dev/disk/by-uuid/a1", "");
        assert_eq!(machine.check(&params("rw")), breaks(PARAMS));
        let without = params("root=UUID=a1 rw");
        let wrong = params("root=UUID=a1 rootflags=subvol=@root rw");
        assert_eq!(machine.check(&wrong), NOTHING, "not known");
        machine.facts.subvolumes = Some(Subvolumes {
            names: vec!["@".to_string(), "@home".to_string()],
            top_is_default: true
        });
        assert_eq!(machine.check(&wrong), breaks(PARAMS));
        assert_eq!(machine.check(&without), breaks(PARAMS));
        let same = params("root=UUID=a1 rootflags=compress=zstd,subvol=/@ rw");
        assert_eq!(machine.check(&same), NOTHING);
    }

    #[test]
    fn an_encrypted_disk_is_unlocked() {
        let machine =
            Machine::new("root=/dev/mapper/root rd.luks.name=a1=root rw");
        let same = params("rd.luks.name=a1=root root=/dev/mapper/root rw");
        assert_eq!(machine.check(&same), NOTHING);
        let locked = params("root=/dev/mapper/root rw");
        assert_eq!(machine.check(&locked), breaks(PARAMS));
        machine.put("etc/crypttab", "# name device\nroot UUID=a1 none\n");
        assert_eq!(machine.check(&locked), warns(PARAMS));

        let keymap = "system({ keymap = \"de\", kernel_params = \
                      \"root=/dev/mapper/root rd.luks.name=a1=root rw\" })";
        assert_eq!(machine.check(keymap), warns("system.keymap"));
        machine.put("etc/vconsole.conf", "KEYMAP=\"de\"\n");
        assert_eq!(machine.check(keymap), NOTHING);
    }

    /// A computer with one kernel, started by systemd-boot.
    fn with_kernel() -> Machine {
        let machine = Machine::new("");
        machine.put("usr/lib/modules/6.12.1/vmlinuz", "");
        machine.put("boot/loader/entries/a.conf", "");
        machine.put("boot/EFI/systemd/systemd-bootx64.efi", "");
        machine
    }

    #[test]
    fn a_kernel_stays() {
        let mut machine = with_kernel();
        assert_eq!(machine.check(""), NOTHING);
        machine
            .facts
            .removed
            .insert("usr/lib/modules/6.12.1/vmlinuz".to_string());
        assert_eq!(machine.check(""), breaks("packages"));
        machine.put("usr/lib/modules/6.6.1/vmlinuz", "");
        assert_eq!(machine.check(""), NOTHING);
        machine
            .facts
            .removed
            .insert("usr/lib/modules/6.6.1/vmlinuz".to_string());
        machine.put("boot/zoi-retained/6.10.1/vmlinuz", "");
        assert_eq!(machine.check(""), warns("packages"));
    }

    #[test]
    fn the_bootloader_is_the_one_that_starts() {
        let machine = with_kernel();
        let lua = |name: &str| format!("bootloader({{ type = \"{name}\" }})");
        machine.applied(&lua("systemd-boot"), &[]);
        assert_eq!(machine.check(&lua("systemd-boot")), NOTHING);
        let setting = "bootloader.type";
        assert_eq!(machine.check(&lua("limine")), breaks(setting));
        assert_eq!(machine.check(&lua("grub2")), warns(setting));
        assert_eq!(machine.check(&lua("lilo")), warns(setting));

        machine.put("boot/EFI/limine/BOOTX64.EFI", "");
        assert_eq!(machine.check(&lua("limine")), NOTHING);
        let dir = machine.root().join(EFI_VARIABLES);
        fs::create_dir_all(&dir).expect("efivars");
        fs::write(
            dir.join("LoaderInfo-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"),
            LoaderVariables::content("systemd-boot 257")
        )
        .expect("variable");
        assert_eq!(machine.check(&lua("limine")), warns(setting));
    }

    #[test]
    fn shim_is_there_and_can_start_the_bootloader() {
        let machine = with_kernel();
        let lua = "secure_boot({ shim = true })\n";
        assert_eq!(machine.check(lua), warns("secure_boot.shim"));
        machine.put("usr/share/shim-signed/shimx64.efi", "");
        assert_eq!(machine.check(lua), NOTHING);
        machine.put("boot/EFI/limine/BOOTX64.EFI", "");
        let limine = "bootloader({ type = \"limine\" })\n";
        machine.applied(limine, &[]);
        assert_eq!(machine.check(limine), NOTHING);
        let both = format!("{lua}{limine}");
        assert_eq!(machine.check(&both), warns("secure_boot.shim"));
    }

    #[test]
    fn the_boot_files_go_to_their_partition() {
        let machine = with_kernel();
        machine.put("sys/firmware/efi/fw_platform_size", "64\n");
        let lua = "bootloader({ type = \"systemd-boot\", efi_dir = \"/efi\" })";
        assert_eq!(machine.check(lua), NOTHING, "not known");
        machine.put("proc/self/mounts", "/dev/a2 / ext4 rw 0 0\n");
        assert_eq!(machine.check(lua), breaks("bootloader.efi_dir"));
        machine.put(
            "proc/self/mounts",
            "/dev/a2 / ext4 rw 0 0\n/dev/a1 /efi vfat rw 0 0\n"
        );
        assert_eq!(machine.check(lua), NOTHING);
    }

    #[test]
    fn selinux_has_a_policy_to_enforce() {
        let machine = Machine::new("");
        let lua = "security({ access_control = \"selinux\" })";
        assert_eq!(machine.check(lua), NOTHING);
        machine.put(
            "etc/selinux/config",
            "SELINUX=enforcing\nSELINUXTYPE=targeted\n"
        );
        assert_eq!(machine.check(lua), breaks("security.access_control"));
        machine.put("etc/selinux/targeted/contexts/files/file_contexts", "");
        assert_eq!(machine.check(lua), NOTHING);
    }

    #[test]
    fn a_slow_start_has_its_time() {
        let machine = Machine::new("");
        let lua = |seconds: u32| {
            format!("bootloader({{ start_timeout = {seconds} }})")
        };
        assert_eq!(machine.check(&lua(20)), warns("bootloader.start_timeout"));
        assert_eq!(machine.check(&lua(0)), NOTHING);
        assert_eq!(machine.check(&lua(120)), NOTHING);
    }

    /// What is found about signing with `lua`, on a computer whose Secure Boot
    /// is on and that Zoi signs for.
    fn signing(machine: &Machine, lua: &str) -> Option<(String, Severity)> {
        let config = parse_system_lua(lua).expect("lua");
        let facts = Facts::default();
        let system = System::read(machine.root(), &config, &facts);
        let mut policy =
            Policy::for_root(machine.root(), config.secure_boot.as_ref());
        policy.state = SecureBootState::Enabled;
        (policy.sign, policy.enforced, policy.required) = Policy::decide(
            config.secure_boot.as_ref().and_then(|c| c.enabled),
            policy.state,
            true,
            policy.key.is_some()
        );
        unsigned(&system, &policy).map(|f| (f.setting, f.severity))
    }

    #[test]
    fn the_firmware_takes_the_signatures() {
        let found = |setting: &str, severity: Severity| {
            Some((setting.to_string(), severity))
        };
        let machine = with_kernel();
        machine.program("usr/bin/ukify");
        let off = "secure_boot({ enabled = false })";
        assert_eq!(
            signing(&machine, off),
            found("secure_boot.enabled", Severity::Breaks)
        );
        machine.applied(off, &[]);
        assert_eq!(signing(&machine, off), None);
        assert_eq!(
            signing(&machine, ""),
            found("secure_boot.enabled", Severity::Warning)
        );
        assert_eq!(
            signing(&machine, "secure_boot({ keys = \"/keys\" })"),
            found("secure_boot.keys", Severity::Warning)
        );

        machine.put("var/lib/sbctl/keys/db/db.key", "");
        machine.put(
            "var/lib/sbctl/keys/db/db.pem",
            "-----BEGIN CERTIFICATE-----\nem9p\n-----END CERTIFICATE-----\n"
        );
        assert_eq!(signing(&machine, ""), None, "no variables to read");
        let db =
            "sys/firmware/efi/efivars/db-d719b2cb-3d3a-4596-a3bc-dad00e67656f";
        machine.put(db, "another");
        assert_eq!(
            signing(&machine, ""),
            found("secure_boot.keys", Severity::Breaks)
        );
        machine.put(db, "another and zoi");
        assert_eq!(signing(&machine, ""), None);

        // Through shim the key can be in a list of its own.
        machine.put(db, "another");
        let through = "secure_boot({ shim = true })";
        let warning = found("secure_boot.shim", Severity::Warning);
        assert_eq!(signing(&machine, through), warning);
        machine.put("var/lib/zoi/secure-boot/mok.cer", "zoi");
        let breaks = found("secure_boot.shim", Severity::Breaks);
        for lua in ["", through] {
            assert_eq!(signing(&machine, lua), breaks, "{lua}");
        }
        let variable = |name: &str| {
            format!(
                "sys/firmware/efi/efivars/\
                 {name}-605dab50-e046-4300-abb6-3dd810dd8b23"
            )
        };
        machine.put(&variable("MokNew"), "zoi");
        assert_eq!(
            signing(&machine, ""),
            found("secure_boot.keys", Severity::Warning)
        );
        machine.put(&variable("MokListRT1"), "a zoi");
        assert_eq!(signing(&machine, ""), None);
        fs::remove_file(machine.root().join("usr/bin/ukify")).expect("remove");
        assert_eq!(
            signing(&machine, ""),
            found("secure_boot", Severity::Warning)
        );
    }
}
