//! Shared-library compatibility between two builds of a package.
//!
//! A library can stop serving the programs linked against it without any
//! change its users would notice when building: its shared object name
//! changes (`libllhttp.so.9.3` becomes `libllhttp.so.9.5`), or it keeps its
//! name and drops a symbol version (libassuan 3.0.2 renamed `LIBASSUAN_1.0`
//! to `LIBASSUAN_2.0`) or an exported symbol. Every program built against
//! the old library then fails to start (or to resolve the symbol) once the
//! new one is installed, until it is rebuilt.
//!
//! Copies of C++ inline functions and templates are no such symbols: programs
//! have their own ([`inline_copies_removed`]).
//!
//! Comparing a new build's archive with the one it replaces finds both
//! before the new build is published, so its dependents can be rebuilt with
//! it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;

/// One way a new build of a library no longer serves programs linked
/// against the previous one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiBreak {
    /// The previous build had a library with this shared object name and
    /// the new one has none; `instead` lists the new build's libraries of
    /// the same name stem (`libllhttp.so.9.5` for `libllhttp.so.9.3`).
    Removed {
        /// The shared object name that is gone.
        soname: String,
        /// The new build's libraries with the same stem.
        instead: Vec<String>
    },
    /// The library keeps its shared object name but no longer defines
    /// these symbol versions.
    VersionsRemoved {
        /// The library's shared object name.
        soname: String,
        /// The symbol versions it no longer defines.
        versions: Vec<String>
    },
    /// The library keeps its shared object name but no longer exports
    /// these symbols (`name@version` when versioned), other than copies of
    /// C++ inline functions ([`Library::inline_copies`]). Only reported for
    /// versions it still defines; a dropped version is reported as
    /// [`AbiBreak::VersionsRemoved`] instead.
    SymbolsRemoved {
        /// The library's shared object name.
        soname: String,
        /// The symbols it no longer exports.
        symbols: Vec<String>
    }
}

/// How many removed symbols are named before the rest are counted.
const SHOWN_SYMBOLS: usize = 8;

impl std::fmt::Display for AbiBreak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Removed { soname, instead } if instead.is_empty() => {
                write!(f, "{soname} is no longer provided")
            }
            Self::Removed { soname, instead } => write!(
                f,
                "{soname} is no longer provided (now {})",
                instead.join(", ")
            ),
            Self::VersionsRemoved { soname, versions } => write!(
                f,
                "{soname} no longer defines symbol version{} {}",
                if versions.len() == 1 { "" } else { "s" },
                versions.join(", ")
            ),
            Self::SymbolsRemoved { soname, symbols } => {
                let shown: Vec<&str> = symbols
                    .iter()
                    .take(SHOWN_SYMBOLS)
                    .map(String::as_str)
                    .collect();
                write!(
                    f,
                    "{soname} no longer exports {} symbol{}: {}",
                    symbols.len(),
                    if symbols.len() == 1 { "" } else { "s" },
                    shown.join(", ")
                )?;
                if symbols.len() > SHOWN_SYMBOLS {
                    write!(f, ", ...")?;
                }
                Ok(())
            }
        }
    }
}

/// What a shared library offers the programs linked against it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Library {
    /// The symbol versions it defines.
    pub versions: BTreeSet<String>,
    /// The symbols it exports, `name@version` when versioned.
    pub symbols: BTreeSet<String>,
    /// Those of `symbols` that are copies of C++ inline functions and
    /// templates, of which every program has its own (see
    /// [`zoi_core::elf_versions::exported_inline_copies`]).
    pub inline_copies: BTreeSet<String>
}

/// The shared libraries in the pool of the `.zpa` at `path`, by shared
/// object name.
///
/// # Errors
///
/// Returns an error if the archive cannot be read.
pub fn libraries(path: &Path) -> Result<BTreeMap<String, Library>> {
    let contents = crate::delta::read_zpa(path)?;
    let mut libraries: BTreeMap<String, Library> = BTreeMap::new();
    for data in contents.pool.values() {
        if let Some(soname) = zoi_core::elf_versions::soname(data) {
            let library = libraries.entry(soname).or_default();
            library
                .versions
                .extend(zoi_core::elf_versions::defined_versions(data));
            library
                .symbols
                .extend(zoi_core::elf_versions::exported_symbols(data));
            library
                .inline_copies
                .extend(zoi_core::elf_versions::exported_inline_copies(data));
        }
    }
    Ok(libraries)
}

/// The shared libraries a build provides, by shared object name, from its
/// detected `so:` provides (see [`zoi_core::autodeps`]): with their symbol
/// versions, without exported symbols (those are not recorded). Comparing
/// two of these with [`compare`] finds the removed libraries and symbol
/// versions without the archives.
#[must_use]
pub fn libraries_from_provides(
    provides: &[String]
) -> BTreeMap<String, Library> {
    use zoi_core::autodeps::{Capability, Kind};
    let mut libraries: BTreeMap<String, Library> = BTreeMap::new();
    for cap in provides.iter().filter_map(|p| Capability::parse(p)) {
        if cap.kind != Kind::So {
            continue;
        }
        let library = libraries.entry(cap.name).or_default();
        if let Some(version) = cap.symbol_version {
            library.versions.insert(version);
        }
    }
    libraries
}

/// The capabilities programs built against `old` may need that `brk`
/// takes away (`so:libfoo.so.1`, `so:libfoo.so.1(FOO_1)`).
#[must_use]
pub fn removed_capabilities(brk: &AbiBreak) -> Vec<String> {
    match brk {
        AbiBreak::Removed { soname, .. } => vec![format!("so:{soname}")],
        AbiBreak::VersionsRemoved { soname, versions } => versions
            .iter()
            .map(|version| format!("so:{soname}({version})"))
            .collect(),
        AbiBreak::SymbolsRemoved { .. } => Vec::new()
    }
}

/// The part of a shared object name before `.so`: `libllhttp` for
/// `libllhttp.so.9.3`.
fn stem(soname: &str) -> &str {
    soname.split_once(".so").map_or(soname, |(stem, _)| stem)
}

/// How the libraries `new` (as [`libraries`] reads them) break programs
/// built against `old`. Empty when every old library is still there with
/// all its symbol versions and exported symbols; additions are fine, and so
/// is the loss of [`Library::inline_copies`].
#[must_use]
pub fn compare(
    old: &BTreeMap<String, Library>,
    new: &BTreeMap<String, Library>
) -> Vec<AbiBreak> {
    let mut breaks = Vec::new();
    for (soname, old_library) in old {
        let Some(new_library) = new.get(soname) else {
            let instead = new
                .keys()
                .filter(|other| stem(other) == stem(soname))
                .cloned()
                .collect();
            breaks.push(AbiBreak::Removed {
                soname: soname.clone(),
                instead
            });
            continue;
        };
        let versions: Vec<String> = old_library
            .versions
            .difference(&new_library.versions)
            .cloned()
            .collect();
        // A symbol of a dropped version is already covered by it.
        let symbols: Vec<String> = old_library
            .symbols
            .difference(&new_library.symbols)
            .filter(|symbol| !old_library.inline_copies.contains(*symbol))
            .filter(|symbol| {
                symbol.split_once('@').is_none_or(|(_, version)| {
                    !versions.iter().any(|v| v == version)
                })
            })
            .cloned()
            .collect();
        if !versions.is_empty() {
            breaks.push(AbiBreak::VersionsRemoved {
                soname: soname.clone(),
                versions
            });
        }
        if !symbols.is_empty() {
            breaks.push(AbiBreak::SymbolsRemoved {
                soname: soname.clone(),
                symbols
            });
        }
    }
    breaks
}

/// The libraries of `old` that are still in `new` but export fewer copies of
/// C++ inline functions there, and how many fewer. No break by itself; but a
/// template its header declares `extern` is one the library alone has, and
/// its symbols look the same.
#[must_use]
pub fn inline_copies_removed(
    old: &BTreeMap<String, Library>,
    new: &BTreeMap<String, Library>
) -> Vec<(String, usize)> {
    old.iter()
        .filter_map(|(soname, library)| {
            let symbols = &new.get(soname)?.symbols;
            let gone = library.inline_copies.difference(symbols).count();
            (gone > 0).then(|| (soname.clone(), gone))
        })
        .collect()
}

/// How the `.zpa` at `new` breaks programs built against the libraries of
/// the `.zpa` at `old` (see [`compare`]).
///
/// # Errors
///
/// Returns an error if either archive cannot be read.
pub fn diff_archives(old: &Path, new: &Path) -> Result<Vec<AbiBreak>> {
    Ok(compare(&libraries(old)?, &libraries(new)?))
}
