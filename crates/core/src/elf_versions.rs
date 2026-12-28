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
///
/// Read permissively, with strings looked up through [`DynStr`]: goblin
/// insists that every byte of the dynamic string table is UTF-8, and a
/// file whose RUNPATH was set (see `zoi_package::relocate`) can keep that
/// table over its own ELF header, whose bytes need not be. Such files load
/// fine, so they must not read as having no shared object name or symbols.
fn parse(data: &[u8]) -> Option<Elf<'_>> {
    if data.get(..4)? != b"\x7fELF" {
        return None;
    }
    Elf::parse(data).ok().or_else(|| {
        Elf::parse_with_opts(data, &goblin::options::ParseOptions::permissive())
            .ok()
    })
}

/// The dynamic string table of an ELF file, read one string at a time, so
/// bytes that are not UTF-8 elsewhere in it do not hide every string.
struct DynStr<'a>(&'a [u8]);

impl<'a> DynStr<'a> {
    /// The dynamic string table of `elf`, parsed from `data`.
    fn of(elf: &Elf<'_>, data: &'a [u8]) -> Self {
        let table = elf.dynamic.as_ref().and_then(|dynamic| {
            let start = dynamic.info.strtab;
            data.get(start..start.checked_add(dynamic.info.strsz)?)
        });
        Self(table.unwrap_or_default())
    }

    /// The string at `offset`, if it is one and is UTF-8.
    fn get(&self, offset: usize) -> Option<&'a str> {
        let rest = self.0.get(offset..)?;
        let end = rest.iter().position(|b| *b == 0)?;
        std::str::from_utf8(rest.get(..end)?).ok()
    }
}

/// Whether `elf` has a dynamic section with contents. Split debug files keep
/// the section header but not its data (`SHT_NOBITS`), so what they seem to
/// say about the library is not to be trusted.
fn has_dynamic_section(elf: &Elf<'_>) -> bool {
    elf.section_headers.iter().any(|s| s.sh_type == SHT_DYNAMIC)
}

/// The libraries `data` (an ELF file) loads (`DT_NEEDED`), by the name it
/// asks for (`libc.so.6`), in order. Empty for files that are not ELF,
/// load nothing, or have no dynamic section with contents.
#[must_use]
pub fn needed_libraries(data: &[u8]) -> Vec<String> {
    let Some(elf) = parse(data) else {
        return Vec::new();
    };
    if !has_dynamic_section(&elf) {
        return Vec::new();
    }
    let Some(dynamic) = &elf.dynamic else {
        return Vec::new();
    };
    let strings = DynStr::of(&elf, data);
    let mut needed: Vec<String> = Vec::new();
    for entry in &dynamic.dyns {
        if entry.d_tag != goblin::elf::dynamic::DT_NEEDED {
            continue;
        }
        let Ok(offset) = usize::try_from(entry.d_val) else {
            continue;
        };
        if let Some(name) = strings.get(offset)
            && !name.is_empty()
            && !needed.iter().any(|n| n == name)
        {
            needed.push(name.to_string());
        }
    }
    needed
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
    let strings = DynStr::of(&elf, data);
    for need in verneed {
        let Some(library) = strings.get(need.vn_file) else {
            continue;
        };
        let versions: BTreeSet<String> = need
            .iter()
            .filter_map(|aux| strings.get(aux.vna_name))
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
fn version_names(elf: &Elf<'_>, data: &[u8]) -> BTreeMap<u16, String> {
    let mut names = BTreeMap::new();
    let Some(verdef) = &elf.verdef else {
        return names;
    };
    let strings = DynStr::of(elf, data);
    for def in verdef {
        if def.vd_flags & VER_FLG_BASE != 0 {
            continue;
        }
        // The first Verdaux names the version; later ones its parents.
        if let Some(aux) = def.iter().next()
            && let Some(name) = strings.get(aux.vda_name)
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
        .map(|elf| version_names(&elf, data).into_values().collect())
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
    let offset = elf.dynamic.as_ref()?.info.soname;
    if offset == 0 {
        return None;
    }
    DynStr::of(&elf, data).get(offset).map(str::to_string)
}

/// Whether `data` is a shared library: a shared object with a dynamic
/// section that names no program interpreter, as a position-independent
/// program does.
#[must_use]
pub fn is_shared_library(data: &[u8]) -> bool {
    parse(data).is_some_and(|elf| {
        elf.header.e_type == goblin::elf::header::ET_DYN
            && elf.interpreter.is_none()
            && has_dynamic_section(&elf)
    })
}

/// The symbols `data` (a shared library) exports: defined, global or weak
/// dynamic symbols, as `name@version` when they carry a version and `name`
/// otherwise. Symbols hidden behind a version (`name@VERS_1` next to the
/// default `name@@VERS_2`) count too: programs linked against the older
/// version still use them. Empty for files that are not ELF or have no
/// dynamic section with contents.
#[must_use]
pub fn exported_symbols(data: &[u8]) -> BTreeSet<String> {
    exported_where(data, |_, _| true)
}

/// Those of the [`exported_symbols`] of `data` that are copies of C++ inline
/// functions, templates and their tables: weak symbols with a C++ name. Every
/// program and library that uses one has its own copy, so a library may stop
/// exporting them, as it does when LTO inlines them all. Weak symbols of C
/// (`write` in glibc) are not among them: programs do need those.
#[must_use]
pub fn exported_inline_copies(data: &[u8]) -> BTreeSet<String> {
    exported_where(data, |name, binding| {
        binding == STB_WEAK && name.starts_with("_Z")
    })
}

/// The [`exported_symbols`] of `data` whose name and binding `wanted` takes.
fn exported_where(
    data: &[u8],
    wanted: impl Fn(&str, u8) -> bool
) -> BTreeSet<String> {
    let mut exported = BTreeSet::new();
    let Some(elf) = parse(data) else {
        return exported;
    };
    if !has_dynamic_section(&elf) {
        return exported;
    }
    let versions = version_names(&elf, data);
    let strings = DynStr::of(&elf, data);
    for (index, sym) in elf.dynsyms.iter().enumerate() {
        if sym.st_shndx == SHN_UNDEF
            || !matches!(sym.st_bind(), STB_GLOBAL | STB_WEAK)
        {
            continue;
        }
        let Some(name) = strings.get(sym.st_name) else {
            continue;
        };
        if name.is_empty() || !wanted(name, sym.st_bind()) {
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
