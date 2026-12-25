//! ELF binary relocation for portability.
//!
//! This module provides utilities for rewriting the RPATH/RUNPATH of ELF
//! binaries to use relative paths (using `$ORIGIN`). This makes packages
//! relocatable, allowing them to find their shared libraries regardless of
//! their install location.

use std::ffi::CString;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
use elb::{DynamicTag, Elf, ElfPatcher};
use goblin::elf::header::{EM_386, EM_X86_64};
use goblin::elf::program_header::PT_LOAD;
use walkdir::WalkDir;

/// Automatically identifies ELF binaries and shared libraries in the staging
/// area and rewrites their RUNPATH/RPATH to use `$ORIGIN` relative paths.
///
/// This ensures that Zoi packages are "Relocatable": they can find their
/// internal shared libraries regardless of where they are symlinked (e.g.
/// system vs user scope).
///
/// # Errors
///
/// Returns an error if the staging directory cannot be walked or if ELF magic
/// bytes cannot be read.
pub fn relocate_elfs(staging_dir: &Path, quiet: bool) -> Result<()> {
    if !quiet {
        println!("{} Relocating ELF binaries...", "::".bold().blue());
    }

    let mut relocated_count = 0;

    for entry in WalkDir::new(staging_dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.path();
        if !in_package_store(path, staging_dir) {
            continue;
        }
        if is_elf(path)? {
            match relocate_file(path, staging_dir) {
                Ok(true) => {
                    relocated_count += 1;
                    if !quiet {
                        println!(
                            "  Relocated: {}",
                            path.strip_prefix(staging_dir)?.display()
                        );
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    eprintln!(
                        "{} Failed to relocate {}: {e}",
                        "Warning:".yellow(),
                        path.display(),
                    );
                }
            }
        }
    }

    if !quiet && relocated_count > 0 {
        println!(
            "{} Successfully relocated {relocated_count} ELF file(s).",
            "::".bold().green(),
        );
    }

    Ok(())
}

/// Whether a staged file installs into the package store, the only place
/// `$ORIGIN` RUNPATHs are for.
///
/// Files staged for the system root (`usrroot`), a home (`usrhome`) or a
/// template directory land in standard locations such as `/usr/lib` and
/// already find their libraries through the system's search paths.
/// Rewriting them gained nothing and could break them: a new dynamic entry
/// moves the dynamic section into a fresh segment, which the dynamic loader
/// (`ld-linux-*.so`) cannot survive, so glibc's loader crashed on start and
/// took every program in the system with it.
fn in_package_store(path: &Path, staging_dir: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(staging_dir) else {
        return false;
    };
    !rel.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("usrroot" | "usrhome" | "createpkgdir")
        )
    })
}

/// Checks if a file is an ELF binary by looking for the `\x7fELF` magic bytes.
fn is_elf(path: &Path) -> Result<bool> {
    let mut file = fs::File::open(path)?;
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return Ok(false);
    }
    // \x7fELF
    Ok(magic == [0x7f, 0x45, 0x4c, 0x46])
}

/// Relocates a single ELF file by rewriting its RUNPATH.
fn relocate_file(path: &Path, staging_dir: &Path) -> Result<bool> {
    rewrite_runpath(path, |existing| {
        // Keep any RUNPATH/RPATH the package's build set, after ours:
        // replacing it broke programs that rely on a specific library
        // directory.
        let mut rpaths = calculate_rpaths(path, staging_dir);
        for entry in existing.split(':').filter(|e| !e.is_empty()) {
            if !rpaths.iter().any(|r| r == entry) {
                rpaths.push(entry.to_string());
            }
        }
        rpaths
    })
}

/// Puts `runpath` first in the RUNPATH of the installed ELF file at `path`,
/// keeping any entries it had after it. Used for libraries installed into
/// the private library directory, which must find the private libraries
/// next to them (`$ORIGIN`): a program's RUNPATH only applies to the
/// libraries it links itself, not to theirs.
///
/// Returns `Ok(false)`, leaving the file alone, for a file that loads no
/// libraries.
///
/// # Errors
///
/// Returns an error if the file cannot be read or patched, or patching it
/// would make it unloadable (the original is then kept).
pub fn set_runpath(path: &Path, runpath: &str) -> Result<bool> {
    rewrite_runpath(path, |existing| {
        let mut entries = vec![runpath.to_string()];
        for entry in existing.split(':') {
            if !entry.is_empty() && !entries.iter().any(|e| e == entry) {
                entries.push(entry.to_string());
            }
        }
        entries
    })
}

/// Sets the RUNPATH of the ELF file at `path` to what `entries` makes of its
/// current one (empty when it has none).
///
/// The file is patched in memory and only written once the result is known
/// to load: the patcher clears parts of its input before it can fail, so a
/// file patched in place was left damaged. Returns `Ok(false)` for a file
/// that loads no libraries.
///
/// # Errors
///
/// Returns an error if the file cannot be read, patched or written. It is
/// unchanged then.
fn rewrite_runpath(
    path: &Path,
    entries: impl FnOnce(&str) -> Vec<String>
) -> Result<bool> {
    let original = fs::read(path)?;
    let page_size = load_page_size(&original);
    let mut image = Cursor::new(original.clone());
    let elf = Elf::read(&mut image, page_size)
        .map_err(|e| anyhow!("Failed to read ELF: {e}"))?;
    let mut patcher = ElfPatcher::new(elf, image);
    patcher.set_page_size(page_size);

    // Without DT_NEEDED entries the file loads no libraries, so a RUNPATH
    // has nothing to do. That covers the dynamic loader itself and static
    // PIE executables, whose layout must not be touched.
    let Some(table) = patcher
        .read_dynamic_table()
        .map_err(|e| anyhow!("Failed to read dynamic table: {e}"))?
    else {
        return Ok(false);
    };
    if !table.iter().any(|(tag, _)| *tag == DynamicTag::Needed) {
        return Ok(false);
    }

    let existing = existing_runpath(&mut patcher, &table);
    let runpath = entries(&existing).join(":");
    // Already set: another name (hard link) of a file done before.
    if runpath == existing && table.get(DynamicTag::Runpath).is_some() {
        return Ok(true);
    }
    let runpath =
        CString::new(runpath).map_err(|e| anyhow!("Invalid RUNPATH: {e}"))?;

    // MODERN: We set RUNPATH (DT_RUNPATH) which is preferred over RPATH.
    patcher
        .set_dynamic_tag(DynamicTag::Runpath, runpath.as_c_str())
        .map_err(|e| anyhow!("Failed to set RUNPATH: {e}"))?;
    let relocated = patcher
        .finish()
        .map_err(|e| anyhow!("Failed to write relocated ELF: {e}"))?
        .into_inner();

    // The patcher can lay out a new segment whose file offset and address
    // disagree modulo its alignment. Every Linux loader rejects such a file
    // ("ELF load command address/offset not page-aligned"), so a binary
    // relocated that way could not run at all. Keep the original instead.
    if !load_segments_aligned(&relocated) {
        return Err(anyhow!(
            "relocation produced a misaligned load segment; left unchanged"
        ));
    }

    // Libraries are often staged read-only (0555, 0444).
    let permissions = fs::metadata(path)?.permissions();
    let written = super::strip::with_writable(path, &permissions, || {
        if let Err(e) = fs::write(path, &relocated) {
            let _ = fs::write(path, &original);
            return Err(anyhow!("Failed to write relocated ELF: {e}"));
        }
        Ok(())
    });
    fs::set_permissions(path, permissions)?;
    written?;
    Ok(true)
}

/// The page size to lay out a new segment of the ELF image `data` with.
///
/// x86 always has 4 KiB pages. Other machines run kernels with larger ones
/// (16 KiB on a Raspberry Pi 5, 64 KiB on some arm64 servers), which refuse
/// a segment aligned to less, so there the largest alignment the file's own
/// segments have is kept.
fn load_page_size(data: &[u8]) -> u64 {
    /// The page size of x86, and the smallest used.
    const SMALLEST: u64 = 0x1000;
    /// The largest page size Linux uses.
    const LARGEST: u64 = 0x10000;
    let Ok(elf) = goblin::elf::Elf::parse(data) else {
        return SMALLEST;
    };
    if matches!(elf.header.e_machine, EM_X86_64 | EM_386) {
        return SMALLEST;
    }
    elf.program_headers
        .iter()
        .filter(|segment| {
            segment.p_type == PT_LOAD && segment.p_align.is_power_of_two()
        })
        .map(|segment| segment.p_align)
        .max()
        .unwrap_or(SMALLEST)
        .clamp(SMALLEST, LARGEST)
}

/// The symbol versions the ELF files staged under `staging_dir` need from
/// libraries the package does not ship itself, by library file name
/// (`libc.so.6` -> `GLIBC_2.38`, ...). Recorded in the archive, so an
/// install on another system can tell whether its libraries are new enough.
///
/// # Errors
///
/// Returns an error if the staging directory cannot be walked.
pub fn needed_versions(
    staging_dir: &Path
) -> Result<
    std::collections::BTreeMap<String, std::collections::BTreeSet<String>>
> {
    let mut needed: std::collections::BTreeMap<
        String,
        std::collections::BTreeSet<String>
    > = std::collections::BTreeMap::new();
    let mut shipped = std::collections::HashSet::new();
    for entry in WalkDir::new(staging_dir).into_iter().filter_map(Result::ok) {
        // Symlinks too: libfoo.so.1 is usually a link to libfoo.so.1.2.3.
        shipped.insert(entry.file_name().to_string_lossy().into_owned());
        if !entry.file_type().is_file() || !is_elf(entry.path())? {
            continue;
        }
        let Ok(data) = fs::read(entry.path()) else {
            continue;
        };
        for (library, versions) in
            zoi_core::elf_versions::needed_versions(&data)
        {
            needed.entry(library).or_default().extend(versions);
        }
    }
    needed.retain(|library, _| !shipped.contains(library));
    Ok(needed)
}

/// Fails if any package-store ELF file under `staging_dir` has a `PT_LOAD`
/// segment whose file offset and address disagree modulo its alignment. The
/// kernel and the dynamic loader refuse to load such a file, so packaging it
/// would ship a program that crashes on start.
///
/// # Errors
///
/// Returns an error naming the broken files, or if the directory cannot be
/// walked.
pub fn check_load_alignment(staging_dir: &Path) -> Result<()> {
    let mut broken = Vec::new();
    for entry in WalkDir::new(staging_dir).into_iter().filter_map(Result::ok) {
        // Only the package store is relocated; other files are as the
        // package built them (firmware, for one, is ELF but not loaded by
        // Linux).
        if !entry.file_type().is_file()
            || !in_package_store(entry.path(), staging_dir)
            || !is_elf(entry.path())?
        {
            continue;
        }
        if !load_segments_aligned(&fs::read(entry.path())?) {
            broken.push(
                entry
                    .path()
                    .strip_prefix(staging_dir)
                    .unwrap_or(entry.path())
                    .display()
                    .to_string()
            );
        }
    }
    if broken.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "These ELF files have a misaligned load segment and could not be \
             loaded: {}",
            broken.join(", ")
        ))
    }
}

/// The ELF machine (`e_machine`) and its name for the architecture of a
/// Zoi platform (`linux-amd64` -> `EM_X86_64`), or `None` for one Zoi does
/// not know.
fn platform_machine(platform: &str) -> Option<(u16, &'static str)> {
    match platform.rsplit('-').next()? {
        "amd64" => Some((62, "x86-64")),
        "arm64" => Some((183, "AArch64")),
        "386" => Some((3, "x86")),
        "arm" => Some((40, "ARM")),
        "riscv64" => Some((243, "RISC-V")),
        _ => None
    }
}

/// The name of ELF machine `machine`, for messages.
fn machine_name(machine: u16) -> String {
    match machine {
        3 => "x86".to_string(),
        40 => "ARM".to_string(),
        62 => "x86-64".to_string(),
        183 => "AArch64".to_string(),
        243 => "RISC-V".to_string(),
        other => format!("machine {other}")
    }
}

/// The programs and libraries in the package store under `staging_dir`
/// that are built for another architecture than `platform`'s (an x86-64
/// binary staged for `linux-arm64`), with the architecture each is built
/// for. Empty for a platform whose architecture is not known.
///
/// # Errors
///
/// Returns an error if the directory cannot be walked or a file read.
pub fn foreign_architecture_elfs(
    staging_dir: &Path,
    platform: &str
) -> Result<Vec<(String, String)>> {
    let Some((expected, _)) = platform_machine(platform) else {
        return Ok(Vec::new());
    };
    let mut foreign = Vec::new();
    for entry in WalkDir::new(staging_dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file()
            || !in_package_store(entry.path(), staging_dir)
            || !is_elf(entry.path())?
        {
            continue;
        }
        let mut header = [0u8; 20];
        let mut file = fs::File::open(entry.path())?;
        if std::io::Read::read_exact(&mut file, &mut header).is_err() {
            continue;
        }
        let [.., m0, m1] = header;
        let machine = if header.get(5) == Some(&2) {
            u16::from_be_bytes([m0, m1])
        } else {
            u16::from_le_bytes([m0, m1])
        };
        if machine != expected {
            foreign.push((
                entry
                    .path()
                    .strip_prefix(staging_dir)
                    .unwrap_or(entry.path())
                    .display()
                    .to_string(),
                machine_name(machine)
            ));
        }
    }
    Ok(foreign)
}

/// The architecture name of `platform`, for messages.
#[must_use]
pub fn platform_architecture(platform: &str) -> Option<&'static str> {
    platform_machine(platform).map(|(_, name)| name)
}

/// Whether every `PT_LOAD` segment of an ELF image satisfies
/// `p_offset % p_align == p_vaddr % p_align`, which the kernel and the
/// dynamic loader require. A file whose headers cannot be read counts as
/// invalid.
fn load_segments_aligned(data: &[u8]) -> bool {
    let read = |at: usize, len: usize| -> Option<u64> {
        let bytes = data.get(at..at.checked_add(len)?)?;
        let big_endian = data.get(5) == Some(&2);
        let mut value = 0u64;
        for i in 0..len {
            let byte = if big_endian {
                bytes.get(i)
            } else {
                bytes.get(len - 1 - i)
            };
            value = (value << 8) | u64::from(*byte?);
        }
        Some(value)
    };
    let check = || -> Option<bool> {
        let is_64 = match data.get(4)? {
            1 => false,
            2 => true,
            _ => return None
        };
        let (ph_offset, base) = if is_64 {
            (read(32, 8)?, 54)
        } else {
            (read(28, 4)?, 42)
        };
        let entry_size = usize::try_from(read(base, 2)?).ok()?;
        let count = usize::try_from(read(base + 2, 2)?).ok()?;
        let ph_offset = usize::try_from(ph_offset).ok()?;
        for i in 0..count {
            let at = ph_offset.checked_add(i.checked_mul(entry_size)?)?;
            if read(at, 4)? != u64::from(PT_LOAD) {
                continue;
            }
            let (offset, vaddr, align) = if is_64 {
                (read(at + 8, 8)?, read(at + 16, 8)?, read(at + 48, 8)?)
            } else {
                (read(at + 4, 4)?, read(at + 8, 4)?, read(at + 28, 4)?)
            };
            if align > 1 && offset % align != vaddr % align {
                return Some(false);
            }
        }
        Some(true)
    };
    check().unwrap_or(false)
}

/// Returns the file's current RUNPATH (or legacy RPATH), or an empty string.
fn existing_runpath(
    patcher: &mut ElfPatcher<Cursor<Vec<u8>>>,
    table: &elb::DynamicTable
) -> String {
    let Some(offset) = table
        .get(DynamicTag::Runpath)
        .or_else(|| table.get(DynamicTag::Rpath))
    else {
        return String::new();
    };
    let Ok(Some(strings)) = patcher.read_dynamic_string_table() else {
        return String::new();
    };
    usize::try_from(offset)
        .ok()
        .and_then(|offset| strings.get_string(offset))
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Calculates the appropriate relative RPATHs for an ELF file based on its
/// location.
fn calculate_rpaths(path: &Path, staging_dir: &Path) -> Vec<String> {
    // Determine common Zoi relative paths based on where the file is in the
    // staging area. We look for the 'pkgstore' directory which is the root
    // of the package's isolated files.
    let mut rpaths = Vec::new();
    rpaths.push("$ORIGIN".to_string());

    // Calculate depth to pkgstore to add ../lib etc.
    if let Some(rel_path) = find_rel_to_pkgstore(path, staging_dir) {
        let depth = rel_path.components().count();
        if depth > 1 {
            // If it's in a subdirectory (like bin/ or lib/), we add the
            // parent's lib dirs. e.g. bin/foo -> $ORIGIN/../lib
            rpaths.push("$ORIGIN/../lib".to_string());
            rpaths.push("$ORIGIN/../lib64".to_string());
        }
        if depth > 2 {
            // e.g. lib/plugins/foo.so -> $ORIGIN/../..
            rpaths.push("$ORIGIN/..".to_string());
            rpaths.push("$ORIGIN/../../lib".to_string());
            rpaths.push("$ORIGIN/../../lib64".to_string());
        }
    }
    rpaths
}

/// Finds the path of a file relative to the nearest `pkgstore` directory.
fn find_rel_to_pkgstore(
    path: &Path,
    staging_dir: &Path
) -> Option<std::path::PathBuf> {
    let mut current = path;
    while let Some(parent) = current.parent() {
        if parent.file_name().and_then(|s| s.to_str()) == Some("pkgstore") {
            return path
                .strip_prefix(parent)
                .ok()
                .map(std::path::Path::to_path_buf);
        }
        if parent == staging_dir {
            break;
        }
        current = parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A little-endian ELF64 image with one `PT_LOAD` segment at `offset`
    /// mapped to `vaddr`, page-aligned.
    fn elf_with_load(offset: u64, vaddr: u64) -> Vec<u8> {
        let mut header = Vec::with_capacity(64);
        header.extend_from_slice(b"\x7fELF");
        header.extend_from_slice(&[2, 1, 1, 0]);
        header.resize(32, 0);
        header.extend_from_slice(&64u64.to_le_bytes()); // e_phoff
        header.resize(54, 0);
        header.extend_from_slice(&56u16.to_le_bytes()); // e_phentsize
        header.extend_from_slice(&1u16.to_le_bytes()); // e_phnum
        header.resize(64, 0);

        header.extend_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        header.extend_from_slice(&0u32.to_le_bytes()); // p_flags
        header.extend_from_slice(&offset.to_le_bytes());
        header.extend_from_slice(&vaddr.to_le_bytes());
        header.extend_from_slice(&vaddr.to_le_bytes()); // p_paddr
        header.extend_from_slice(&0u64.to_le_bytes()); // p_filesz
        header.extend_from_slice(&0u64.to_le_bytes()); // p_memsz
        header.extend_from_slice(&0x1000u64.to_le_bytes()); // p_align
        header
    }

    #[test]
    fn misaligned_package_store_elf_fails_the_check() {
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path();
        fs::create_dir_all(staging.join("pkgstore/bin")).expect("mkdir");
        fs::create_dir_all(staging.join("usrroot/lib/firmware"))
            .expect("mkdir");
        fs::write(
            staging.join("pkgstore/bin/ok"),
            elf_with_load(0x1000, 0x1000)
        )
        .expect("write");
        // Firmware outside the package store is not checked.
        fs::write(
            staging.join("usrroot/lib/firmware/fw.elf"),
            elf_with_load(0x1e0, 0x3000)
        )
        .expect("write");
        check_load_alignment(staging).expect("only aligned files so far");

        // The layout `strip` left in Zoidberg's `zfvm`.
        fs::write(
            staging.join("pkgstore/bin/zfvm"),
            elf_with_load(0x5f1e0, 0x63000)
        )
        .expect("write");
        let error = check_load_alignment(staging)
            .expect_err("a misaligned binary must fail the build");
        assert!(error.to_string().contains("zfvm"));
    }

    #[test]
    fn aligned_load_segments_are_accepted() {
        assert!(load_segments_aligned(&elf_with_load(0x2000, 0x5000)));
        assert!(load_segments_aligned(&elf_with_load(0x1220, 0x4220)));
    }

    #[test]
    fn misaligned_load_segments_are_rejected() {
        // The layout the patcher produced for Zoidberg's `xz`.
        assert!(!load_segments_aligned(&elf_with_load(0x1b1c0, 0x21000)));
        assert!(!load_segments_aligned(b"\x7fELF"));
    }

    #[test]
    fn new_segments_are_aligned_for_large_pages() {
        /// An image for `machine` whose segment is aligned to `align`.
        fn image(machine: u16, align: u64) -> Vec<u8> {
            let mut data = elf_with_load(0, 0);
            data.splice(18..20, machine.to_le_bytes());
            data.splice(112..120, align.to_le_bytes());
            data
        }
        let arm64 = 183;
        assert_eq!(load_page_size(&image(arm64, 0x10000)), 0x10000);
        assert_eq!(load_page_size(&image(arm64, 0x4000)), 0x4000);
        assert_eq!(load_page_size(&image(arm64, 0x1000)), 0x1000);
        assert_eq!(load_page_size(&image(EM_X86_64, 0x20_0000)), 0x1000);
        assert_eq!(load_page_size(b"not ELF"), 0x1000);
    }

    /// Read-only files are relocated too, and keep their mode; one that
    /// cannot be relocated stays as it was.
    #[cfg(target_os = "linux")]
    #[test]
    fn relocating_a_file_is_all_or_nothing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe().expect("test binary");
        let whole = fs::read(exe).expect("read test binary");
        for part in [1, 2, 4] {
            let path = dir.path().join(format!("tool-{part}"));
            let data = whole.get(..whole.len() / part).unwrap_or_default();
            fs::write(&path, data).expect("write");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o555))
                .expect("chmod");
            let result = set_runpath(&path, "$ORIGIN/private");
            let after = fs::read(&path).expect("read");
            match result {
                Ok(true) => assert_ne!(after, data),
                Ok(false) => assert_eq!(after, data),
                Err(e) => {
                    assert_eq!(after, data, "{e}");
                    assert!(!e.to_string().contains("denied"), "{e}");
                }
            }
            let mode =
                fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o555);
        }
    }

    #[test]
    fn test_calculate_rpaths_root() {
        let staging = PathBuf::from("/tmp/staging");
        let pkgstore = staging.join("data/pkgstore");
        let bin = pkgstore.join("my-bin");

        let rpaths = calculate_rpaths(&bin, &staging);
        assert!(rpaths.contains(&"$ORIGIN".to_string()));
        assert_eq!(rpaths.len(), 1);
    }

    #[test]
    fn test_calculate_rpaths_bin() {
        let staging = PathBuf::from("/tmp/staging");
        let pkgstore = staging.join("data/pkgstore");
        let bin = pkgstore.join("bin/my-bin");

        let rpaths = calculate_rpaths(&bin, &staging);
        assert!(rpaths.contains(&"$ORIGIN".to_string()));
        assert!(rpaths.contains(&"$ORIGIN/../lib".to_string()));
    }
}
