//! Unified kernel images: a kernel, its initramfs and its command line in
//! one signed-or-signable EFI executable, built with systemd's `ukify`.
//!
//! With `bootloader({ type = "systemd-boot", uki = true })` in `system.lua`,
//! the kernel pipeline ([`crate::kernel::regenerate_all_in`]) builds one
//! image per bootable kernel into `EFI/Linux/` on the partition
//! systemd-boot reads (the ESP, or the XBOOTLDR partition when there is
//! one), where systemd-boot lists it by itself (a "type #2" entry, from the
//! Boot Loader Specification). The images are named `zoios-<version>.efi`:
//! Zoi rebuilds them on every kernel, initramfs or command line change and
//! deletes those of kernels that are gone, and never touches other files
//! there. Their per-kernel `.conf` entries are removed, so each kernel is
//! listed once.
//!
//! `ukify` runs inside the system's root, as dracut does, so it reads that
//! system's `/etc/os-release` (the menu title and sort key) and its own
//! stub. When the boot chain is signed for Secure Boot
//! ([`crate::secure_boot::Policy`]) the owner's key signs the image, and
//! systemd-boot and GRUB boot only these images then (GRUB chainloads
//! them, so the firmware verifies them).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use colored::Colorize;

use crate::kernel::KernelImage;

/// Prefix of the image file names Zoi owns in `EFI/Linux`.
pub const UKI_PREFIX: &str = "zoios-";

/// What is special about the image of a kernel the computer starts by itself
/// ([`crate::steps`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageSteps {
    /// Kernel parameters after those every kernel gets.
    pub params: String,
    /// The parameters of a start that was counted, where the menu says which
    /// one was (GRUB): the image has a second command line with these, its
    /// profile 1. Empty when there is none.
    pub counted: String,
    /// How often it is tried, in the name of its file. `None` when the
    /// bootloader does not count there.
    pub tries: Option<u32>
}

/// Where the images go, under the partition systemd-boot reads.
pub const UKI_DIR: &str = "EFI/Linux";

/// The file name of the image of kernel `version`.
#[must_use]
pub fn uki_name(version: &str) -> String {
    format!("{UKI_PREFIX}{version}.efi")
}

/// `host` (a path under `root`) as the system under `root` sees it.
#[must_use]
pub fn guest_path(root: &Path, host: &Path) -> PathBuf {
    host.strip_prefix(root).map_or_else(
        |_| host.to_path_buf(),
        |inside| Path::new("/").join(inside)
    )
}

pub use crate::secure_boot::SigningKey;

/// The `ukify` arguments building the image of `version` from `kernel` and
/// `initrd` with `cmdline` into `output` (all paths inside the system). It is
/// not signed: see [`sign_image`].
#[must_use]
pub fn ukify_args(
    kernel: &Path,
    initrd: &Path,
    cmdline: &str,
    version: &str,
    output: &Path
) -> Vec<String> {
    let mut args = vec![
        "build".to_string(),
        format!("--linux={}", kernel.display()),
        format!("--initrd={}", initrd.display()),
        format!("--uname={version}"),
    ];
    let cmdline = cmdline.trim();
    if !cmdline.is_empty() {
        args.push(format!("--cmdline={cmdline}"));
    }
    args.push(format!("--output={}", output.display()));
    args
}

/// The `ukify` arguments building into `output` (a path inside the system) a
/// second profile for an image, whose command line is `cmdline`: the stub
/// takes that one when it is started with `@1`, also under Secure Boot.
fn profile_args(cmdline: &str, output: &Path) -> Vec<String> {
    vec![
        "build".to_string(),
        "--profile=ID=counted".to_string(),
        format!("--cmdline={cmdline}"),
        format!("--output={}", output.display()),
    ]
}

/// Signs the image just built at `image` (a host path under `root`) with
/// `signing`, unless `ukify`'s own configuration made it do that.
///
/// `ukify` could sign as well, but only with sbsigntools without being told
/// more: with `systemd-sbsign` it cannot tell whether the kernel in the image
/// needs a signature, and `sbctl` it does not know. So the images are signed
/// as every other boot file is.
///
/// # Errors
///
/// Returns an error if it cannot be signed.
pub(crate) fn sign_image(
    root: &Path,
    signing: Option<&SigningKey>,
    image: &Path
) -> Result<()> {
    use crate::secure_boot::{Signature, file_signature, sign_file};

    match signing {
        Some(key) if file_signature(image) != Signature::Signed => {
            sign_file(root, key, image, image)
        }
        _ => Ok(())
    }
}

/// Builds the image of each of `kernels` (with `cmdline`) into `dir` (a
/// host path under `root`), replacing older ones, signed with `signing`
/// (paths inside the system) when given. An image made from the same files
/// with the same command line and key is kept. Returns the versions there is
/// an image of.
///
/// The last of `kernels` is the default. Those the computer starts by itself
/// are made as `steps` says; with tries, a new or changed image is named
/// `zoios-<version>+<tries>.efi`, and one identical to the one there keeps
/// that one's name and so its boot counter. Each image has its title and
/// place in the menu in its `os-release`.
///
/// # Errors
///
/// Returns an error if `ukify` is missing, fails, or `dir` cannot be
/// written; images built before the failure stay.
pub fn build_ukis(
    root: &Path,
    kernels: &[KernelImage],
    cmdline: &str,
    dir: &Path,
    signing: Option<&SigningKey>,
    steps: &ImageSteps
) -> Result<Vec<String>> {
    if !crate::kernel::has_binary(root, "ukify") {
        bail!(
            "ukify is not installed in {}: install systemd's ukify \
             (@core/systemd:ukify in Zoidberg) to build unified kernel images",
            root.display()
        );
    }
    fs::create_dir_all(dir).with_context(|| {
        format!("creating {}. Is the ESP mounted?", dir.display())
    })?;
    let versions: Vec<&str> =
        kernels.iter().map(|k| k.version.as_str()).collect();
    let started = crate::steps::kernel_steps(root, &versions);
    let mut built = Vec::new();
    for kernel in kernels {
        let Some(initrd) = &kernel.initrd else {
            continue;
        };
        let name = uki_name(&kernel.version);
        let partial = dir.join(format!("{name}.new"));
        let is_step = started.contains(&kernel.version);
        let second = (is_step && !steps.counted.is_empty())
            .then(|| crate::steps::with_params(cmdline, &steps.counted));
        let cmdline = if is_step {
            crate::steps::with_params(cmdline, &steps.params)
        } else {
            cmdline.to_string()
        };
        let profile =
            dir.join(format!("{UKI_PREFIX}{}.profile.efi.new", kernel.version));
        let profile_args = second
            .map(|cmdline| profile_args(&cmdline, &guest_path(root, &profile)));
        let mut args = ukify_args(
            &guest_path(root, &kernel.image),
            &guest_path(root, initrd),
            &cmdline,
            &kernel.version,
            &guest_path(root, &partial)
        );
        args.push(format!(
            "--os-release={}",
            os_release(
                root,
                crate::steps::kernel_sort_key(root, &kernel.version, &versions),
                &crate::boot::kernel_title(root, &kernel.version)
            )
        ));
        if profile_args.is_some() {
            args.push(format!(
                "--join-profile={}",
                guest_path(root, &profile).display()
            ));
        }
        let all_args: Vec<String> = args
            .iter()
            .chain(profile_args.iter().flatten())
            .cloned()
            .collect();
        let inputs = crate::unchanged::image_inputs(
            root,
            &kernel.image,
            initrd,
            &all_args,
            signing
        );
        if image_is_current(root, dir, &kernel.version, inputs.as_deref()) {
            println!(
                "{} The unified kernel image of {} is up to date",
                "::".bold().blue(),
                kernel.version
            );
            built.push(kernel.version.clone());
            continue;
        }
        println!(
            "{} Building the unified kernel image of {}...",
            "::".bold().blue(),
            kernel.version
        );
        let ukify = |args: &[String]| {
            crate::kernel::run_in_root(root, Command::new("ukify").args(args))
        };
        let done = match &profile_args {
            Some(first) => ukify(first)? && ukify(&args)?,
            None => ukify(&args)?
        };
        let _ = fs::remove_file(&profile);
        if !done {
            let _ = fs::remove_file(&partial);
            bail!("ukify failed for kernel {}", kernel.version);
        }
        sign_image(root, signing, &partial).inspect_err(|_| {
            let _ = fs::remove_file(&partial);
        })?;
        let tries = steps.tries.filter(|_| is_step);
        let image = install_image(dir, &partial, &kernel.version, tries)?;
        crate::unchanged::record(
            root,
            crate::unchanged::IMAGES,
            &kernel.version,
            inputs.as_deref(),
            &image
        );
        built.push(kernel.version.clone());
    }
    Ok(built)
}

/// The `os-release` of the system under `root` for an image: systemd-boot
/// takes its `title` from `PRETTY_NAME`, and sorts by `IMAGE_ID`, the
/// `sort_key`, before anything else.
fn os_release(root: &Path, sort_key: &str, title: &str) -> String {
    let text = ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|file| fs::read_to_string(root.join(file)).ok())
        .unwrap_or_default();
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.starts_with("IMAGE_ID=") && !line.starts_with("PRETTY_NAME=")
        })
        .collect();
    let own = format!("IMAGE_ID={sort_key}\nPRETTY_NAME=\"{title}\"\n");
    lines.push(&own);
    lines.join("\n")
}

/// Whether `dir` has one image of `version`, and it is made from `inputs`.
fn image_is_current(
    root: &Path,
    dir: &Path,
    version: &str,
    inputs: Option<&str>
) -> bool {
    let stem = format!("{UKI_PREFIX}{version}");
    let images = crate::boot::counted_files(dir, &stem, "efi");
    let [image] = images.as_slice() else {
        return false;
    };
    crate::unchanged::is_current(
        root,
        crate::unchanged::IMAGES,
        version,
        inputs,
        image
    )
}

/// Puts the image of `version` just built at `partial` in place in `dir`:
/// see [`build_ukis`]. Returns where it is.
fn install_image(
    dir: &Path,
    partial: &Path,
    version: &str,
    tries: Option<u32>
) -> Result<PathBuf> {
    let stem = format!("{UKI_PREFIX}{version}");
    let existing = crate::boot::counted_files(dir, &stem, "efi");
    let built = fs::read(partial)
        .with_context(|| format!("reading {}", partial.display()))?;
    let same = existing
        .iter()
        .find(|path| fs::read(path).is_ok_and(|current| current == built));
    let remove = |path: &Path| {
        fs::remove_file(path)
            .with_context(|| format!("removing {}", path.display()))
    };
    if let Some(keep) = same {
        for other in existing.iter().filter(|p| p != &keep) {
            remove(other)?;
        }
        remove(partial)?;
        return Ok(keep.clone());
    }
    // Replaced at once, so the menu never lists a half-written image, and
    // the old one only goes once the new one is there.
    let target = dir.join(crate::boot::counted_name(&stem, tries, "efi"));
    if let Err(e) = crate::kernel::place_file(partial, &target) {
        let _ = fs::remove_file(partial);
        return Err(e);
    }
    for old in existing.iter().filter(|old| **old != target) {
        remove(old)?;
    }
    Ok(target)
}

/// Whether `dir` holds Zoi's image of kernel `version`.
pub(crate) fn has_image(dir: &Path, version: &str) -> bool {
    let stem = format!("{UKI_PREFIX}{version}");
    !crate::boot::counted_files(dir, &stem, "efi").is_empty()
}

/// The kernel versions `dir` holds Zoi's images of, sorted.
pub(crate) fn image_versions(dir: &Path) -> Vec<String> {
    let mut versions: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".efi")?;
            crate::boot::strip_boot_counter(stem)
                .strip_prefix(UKI_PREFIX)
                .map(str::to_string)
        })
        .collect();
    versions.sort();
    versions.dedup();
    versions
}

/// Deletes the images Zoi built in `dir` for kernels not in `keep`
/// (versions), and any half-written one. Returns the file names deleted.
///
/// # Errors
///
/// Returns an error if an image cannot be deleted.
pub fn prune_ukis(dir: &Path, keep: &[String]) -> Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let wanted: Vec<String> =
        keep.iter().map(|v| format!("{UKI_PREFIX}{v}")).collect();
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // `zoios-<version>.efi`, or `.efi.new` while being written.
        let ours = name.starts_with(UKI_PREFIX)
            && Path::new(name.trim_end_matches(".new"))
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("efi"));
        // Its version, without the boot counter (`+3`, `+2-1`).
        let stem = name
            .strip_suffix(".efi")
            .map(crate::boot::strip_boot_counter);
        if ours && !stem.is_some_and(|stem| wanted.iter().any(|w| w == stem)) {
            fs::remove_file(entry.path()).with_context(|| {
                format!("removing {}", entry.path().display())
            })?;
            removed.push(name);
        }
    }
    removed.sort();
    Ok(removed)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn ukify_gets_paths_inside_the_system() {
        let root = Path::new("/mnt");
        let args = ukify_args(
            &guest_path(root, Path::new("/mnt/boot/vmlinuz-linux")),
            &guest_path(root, Path::new("/mnt/boot/initramfs-linux.img")),
            " root=UUID=x rw ",
            "6.12.1",
            &guest_path(
                root,
                Path::new("/mnt/boot/EFI/Linux/zoios-6.12.1.efi.new")
            )
        );
        assert_eq!(
            args,
            [
                "build",
                "--linux=/boot/vmlinuz-linux",
                "--initrd=/boot/initramfs-linux.img",
                "--uname=6.12.1",
                "--cmdline=root=UUID=x rw",
                "--output=/boot/EFI/Linux/zoios-6.12.1.efi.new"
            ]
        );
        let without = ukify_args(
            Path::new("/k"),
            Path::new("/i"),
            "",
            "1",
            Path::new("/o")
        );
        assert!(!without.iter().any(|a| a.starts_with("--cmdline")));
        assert_eq!(
            guest_path(Path::new("/"), Path::new("/boot/x")),
            Path::new("/boot/x")
        );
    }

    #[test]
    fn an_image_has_its_own_title_and_place() {
        let root = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(root.path().join("etc")).expect("etc");
        fs::write(
            root.path().join("etc/os-release"),
            "ID=parlex\nIMAGE_ID=\"desk\"\nPRETTY_NAME=\"Parlex 1\"\n"
        )
        .expect("os-release");
        assert_eq!(
            os_release(root.path(), "zoios-1", "Parlex 6.18 (fallback kernel)"),
            "ID=parlex\nIMAGE_ID=zoios-1\nPRETTY_NAME=\"Parlex 6.18 (fallback \
             kernel)\"\n"
        );
    }

    #[test]
    fn pruning_keeps_wanted_and_foreign_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in [
            "zoios-6.12.1.efi",
            "zoios-6.11.0.efi",
            "zoios-6.12.2.efi.new",
            "arch-linux.efi"
        ] {
            fs::write(dir.path().join(name), "x").expect("write");
        }
        let removed =
            prune_ukis(dir.path(), &["6.12.1".to_string()]).expect("prune");
        assert_eq!(removed, ["zoios-6.11.0.efi", "zoios-6.12.2.efi.new"]);
        assert!(dir.path().join("zoios-6.12.1.efi").exists());
        assert!(dir.path().join("arch-linux.efi").exists());
        assert_eq!(
            prune_ukis(&dir.path().join("missing"), &[]).expect("none"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn images_are_counted_and_keep_their_counter_while_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let new = dir.path().join("zoios-6.12.1.efi.new");
        fs::write(&new, "image").expect("write");
        install_image(dir.path(), &new, "6.12.1", Some(3)).expect("install");
        assert!(dir.path().join("zoios-6.12.1+3.efi").is_file());

        // systemd-boot counted a try; the same image again keeps it.
        fs::rename(
            dir.path().join("zoios-6.12.1+3.efi"),
            dir.path().join("zoios-6.12.1+2-1.efi")
        )
        .expect("count");
        fs::write(&new, "image").expect("write");
        install_image(dir.path(), &new, "6.12.1", Some(3)).expect("same");
        assert!(dir.path().join("zoios-6.12.1+2-1.efi").is_file());
        assert!(!new.exists());

        // A changed image starts counting again, in place of the old one.
        fs::write(&new, "rebuilt").expect("write");
        install_image(dir.path(), &new, "6.12.1", Some(3)).expect("changed");
        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("read")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["zoios-6.12.1+3.efi"]);

        // Pruning knows the counted names.
        fs::write(dir.path().join("zoios-6.11.0+0-3.efi"), "x").expect("old");
        let removed =
            prune_ukis(dir.path(), &["6.12.1".to_string()]).expect("prune");
        assert_eq!(removed, ["zoios-6.11.0+0-3.efi"]);
        assert!(dir.path().join("zoios-6.12.1+3.efi").is_file());
    }
}
