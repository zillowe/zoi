//! Symbol versions in ELF files: the versions a program or library needs
//! from the libraries it links (`.gnu.version_r`, e.g. `GLIBC_2.38` from
//! `libc.so.6`) and the versions a library provides (`.gnu.version_d`).
//!
//! A package built on a newer system can need versions an older host's
//! libraries lack; the dynamic loader then refuses to start it ("version
//! `GLIBC_2.38` not found"). Recording what a package needs lets Zoi tell
//! before installing it.
//!
//! Files that are not ELF, or that `goblin` cannot parse, read as having no
//! version information, shared object name or symbols.

use std::collections::{BTreeMap, BTreeSet};

use goblin::elf::Elf;
use goblin::elf::section_header::SHT_DYNAMIC;
use goblin::elf::sym::{STB_GLOBAL, STB_WEAK};
use goblin::elf::symver::VER_FLG_BASE;

/// `SHN_UNDEF`: the section index of a symbol a file imports.
const SHN_UNDEF: usize = 0;

/// `data` parsed as an ELF file, or `None` when it is not one.
fn parse(data: &[u8]) -> Option<Elf<'_>> {
    if data.get(..4)? != b"\x7fELF" {
        return None;
    }
    Elf::parse(data).ok()
}

/// Whether `elf` has a dynamic section with contents. Split debug files keep
/// the section header but not its data (`SHT_NOBITS`), so what they seem to
/// say about the library is not to be trusted.
fn has_dynamic_section(elf: &Elf<'_>) -> bool {
    elf.section_headers.iter().any(|s| s.sh_type == SHT_DYNAMIC)
}

/// The symbol versions `data` (an ELF file) needs, by library file name
/// (`libc.so.6` -> `{GLIBC_2.34, GLIBC_2.38}`). Empty for files without
/// version requirements or that are not ELF.
#[must_use]
pub fn needed_versions(data: &[u8]) -> BTreeMap<String, BTreeSet<String>> {
    let mut needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(elf) = parse(data) else {
        return needed;
    };
    let Some(verneed) = &elf.verneed else {
        return needed;
    };
    for need in verneed {
        let Some(library) = elf.dynstrtab.get_at(need.vn_file) else {
            continue;
        };
        let versions: BTreeSet<String> = need
            .iter()
            .filter_map(|aux| elf.dynstrtab.get_at(aux.vna_name))
            .map(str::to_string)
            .collect();
        if !versions.is_empty() {
            needed
                .entry(library.to_string())
                .or_default()
                .extend(versions);
        }
    }
    needed
}

/// The version names `elf` defines, by version index (`vd_ndx`), without
/// the entry naming the library itself.
fn version_names(elf: &Elf<'_>) -> BTreeMap<u16, String> {
    let mut names = BTreeMap::new();
    let Some(verdef) = &elf.verdef else {
        return names;
    };
    for def in verdef {
        if def.vd_flags & VER_FLG_BASE != 0 {
            continue;
        }
        // The first Verdaux names the version; later ones its parents.
        if let Some(aux) = def.iter().next()
            && let Some(name) = elf.dynstrtab.get_at(aux.vda_name)
        {
            names.insert(def.vd_ndx, name.to_string());
        }
    }
    names
}

/// The symbol versions `data` (a shared library) defines, such as
/// `GLIBC_2.38`, without the entry naming the library itself. Empty for
/// libraries without version definitions.
#[must_use]
pub fn defined_versions(data: &[u8]) -> BTreeSet<String> {
    parse(data)
        .map(|elf| version_names(&elf).into_values().collect())
        .unwrap_or_default()
}

/// The shared object name (`DT_SONAME`, e.g. `libassuan.so.9`) of `data`, a
/// shared library. `None` for files without one: programs, plugins, split
/// debug files and files that are not ELF.
#[must_use]
pub fn soname(data: &[u8]) -> Option<String> {
    let elf = parse(data)?;
    if !has_dynamic_section(&elf) {
        return None;
    }
    elf.soname.map(str::to_string)
}

/// The symbols `data` (a shared library) exports: defined, global or weak
/// dynamic symbols, as `name@version` when they carry a version and `name`
/// otherwise. Symbols hidden behind a version (`name@VERS_1` next to the
/// default `name@@VERS_2`) count too: programs linked against the older
/// version still use them. Empty for files that are not ELF or have no
/// dynamic section with contents.
#[must_use]
pub fn exported_symbols(data: &[u8]) -> BTreeSet<String> {
    let mut exported = BTreeSet::new();
    let Some(elf) = parse(data) else {
        return exported;
    };
    if !has_dynamic_section(&elf) {
        return exported;
    }
    let versions = version_names(&elf);
    for (index, sym) in elf.dynsyms.iter().enumerate() {
        if sym.st_shndx == SHN_UNDEF
            || !matches!(sym.st_bind(), STB_GLOBAL | STB_WEAK)
        {
            continue;
        }
        let Some(name) = elf.dynstrtab.get_at(sym.st_name) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let version = elf
            .versym
            .as_ref()
            .and_then(|versym| versym.get_at(index))
            .and_then(|v| versions.get(&v.version()));
        exported.insert(match version {
            Some(version) => format!("{name}@{version}"),
            None => name.to_string()
        });
    }
    exported
}
