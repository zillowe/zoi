//! Symbol versions in ELF files: the versions a program or library needs
//! from the libraries it links (`.gnu.version_r`, e.g. `GLIBC_2.38` from
//! `libc.so.6`) and the versions a library provides (`.gnu.version_d`).
//!
//! A package built on a newer system can need versions an older host's
//! libraries lack; the dynamic loader then refuses to start it ("version
//! `GLIBC_2.38` not found"). Recording what a package needs lets Zoi tell
//! before installing it.
//!
//! Only 64-bit little-endian ELF files (x86-64, AArch64) are read; anything
//! else reads as having no version information.

use std::collections::{BTreeMap, BTreeSet};

/// `SHT_GNU_verdef`: the versions a library defines.
const SHT_GNU_VERDEF: u32 = 0x6fff_fffd;
/// `SHT_GNU_verneed`: the versions a file needs from its libraries.
const SHT_GNU_VERNEED: u32 = 0x6fff_fffe;
/// `VER_FLG_BASE`: the verdef entry naming the library itself.
const VER_FLG_BASE: u16 = 0x1;

/// A little-endian `u16` at `at`.
fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

/// A little-endian `u32` at `at`.
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// A little-endian `u64` at `at`, as a `usize`.
fn usize_at(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    usize::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok()
}

/// The NUL-terminated string at `offset` in the string table at `table`.
fn str_at(data: &[u8], table: usize, offset: u32) -> Option<String> {
    let start = table.checked_add(usize::try_from(offset).ok()?)?;
    let rest = data.get(start..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(rest.get(..end)?).into_owned())
}

/// One section header's type, file offset, entry count (`sh_info`) and
/// linked section index (`sh_link`).
struct Section {
    /// `sh_type`.
    kind: u32,
    /// `sh_offset`.
    offset: usize,
    /// `sh_link`: here, the section of the version strings.
    link: u32,
    /// `sh_info`: here, the number of entries.
    count: u32
}

/// The section headers of a 64-bit little-endian ELF file.
fn sections(data: &[u8]) -> Option<Vec<Section>> {
    // \x7fELF, ELFCLASS64, ELFDATA2LSB.
    if data.get(..4)? != b"\x7fELF" || *data.get(4)? != 2 || *data.get(5)? != 1
    {
        return None;
    }
    let shoff = usize_at(data, 0x28)?;
    let shentsize = usize::from(u16_at(data, 0x3a)?);
    let shnum = usize::from(u16_at(data, 0x3c)?);
    if shoff == 0 || shentsize < 64 {
        return None;
    }
    (0..shnum)
        .map(|i| {
            let at = shoff.checked_add(i.checked_mul(shentsize)?)?;
            Some(Section {
                kind: u32_at(data, at.checked_add(4)?)?,
                offset: usize_at(data, at.checked_add(24)?)?,
                link: u32_at(data, at.checked_add(40)?)?,
                count: u32_at(data, at.checked_add(44)?)?
            })
        })
        .collect()
}

/// The file offset of the string table linked from `section`.
fn linked_strings(all: &[Section], section: &Section) -> Option<usize> {
    all.get(usize::try_from(section.link).ok()?)
        .map(|strings| strings.offset)
}

/// The symbol versions `data` (an ELF file) needs, by library file name
/// (`libc.so.6` -> `{GLIBC_2.34, GLIBC_2.38}`). Empty for files without
/// version requirements or that are not 64-bit little-endian ELF.
#[must_use]
pub fn needed_versions(data: &[u8]) -> BTreeMap<String, BTreeSet<String>> {
    let mut needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(all) = sections(data) else {
        return needed;
    };
    for section in all.iter().filter(|s| s.kind == SHT_GNU_VERNEED) {
        let Some(strings) = linked_strings(&all, section) else {
            continue;
        };
        let mut at = section.offset;
        // Verneed: vn_version, vn_cnt, vn_file, vn_aux, vn_next.
        for _ in 0..section.count {
            let (Some(cnt), Some(file), Some(aux), Some(next)) = (
                u16_at(data, at + 2),
                u32_at(data, at + 4),
                u32_at(data, at + 8),
                u32_at(data, at + 12)
            ) else {
                break;
            };
            let Some(library) = str_at(data, strings, file) else {
                break;
            };
            let versions = needed.entry(library).or_default();
            // Vernaux: vna_hash, vna_flags, vna_other, vna_name, vna_next.
            let mut aux_at = at + aux as usize;
            for _ in 0..cnt {
                let (Some(name), Some(aux_next)) =
                    (u32_at(data, aux_at + 8), u32_at(data, aux_at + 12))
                else {
                    break;
                };
                if let Some(version) = str_at(data, strings, name) {
                    versions.insert(version);
                }
                if aux_next == 0 {
                    break;
                }
                aux_at += aux_next as usize;
            }
            if next == 0 {
                break;
            }
            at += next as usize;
        }
    }
    needed.retain(|_, versions| !versions.is_empty());
    needed
}

/// The symbol versions `data` (a shared library) defines, such as
/// `GLIBC_2.38`, without the entry naming the library itself. Empty for
/// libraries without version definitions.
#[must_use]
pub fn defined_versions(data: &[u8]) -> BTreeSet<String> {
    let mut defined = BTreeSet::new();
    let Some(all) = sections(data) else {
        return defined;
    };
    for section in all.iter().filter(|s| s.kind == SHT_GNU_VERDEF) {
        let Some(strings) = linked_strings(&all, section) else {
            continue;
        };
        let mut at = section.offset;
        // Verdef: vd_version, vd_flags, vd_ndx, vd_cnt, vd_hash, vd_aux,
        // vd_next. Its first Verdaux (vda_name, vda_next) is the version.
        for _ in 0..section.count {
            let (Some(flags), Some(aux), Some(next)) = (
                u16_at(data, at + 2),
                u32_at(data, at + 12),
                u32_at(data, at + 16)
            ) else {
                break;
            };
            if flags & VER_FLG_BASE == 0
                && let Some(name) = u32_at(data, at + aux as usize)
                && let Some(version) = str_at(data, strings, name)
            {
                defined.insert(version);
            }
            if next == 0 {
                break;
            }
            at += next as usize;
        }
    }
    defined
}
