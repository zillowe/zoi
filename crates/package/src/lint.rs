//! Quality checks on built package archives (`zoi package lint`).
//!
//! `zoi package doctor` looks at a recipe; this looks at what a build
//! produced: ELF hardening (executable stack, RELRO, immediate binding, PIE,
//! FORTIFY_SOURCE), build paths left in RPATH/RUNPATH, debug information left
//! in non-debug packages, permissions, libtool archives, static libraries,
//! licenses and empty sub-packages. Like Arch Linux's namcap and Gentoo's
//! pkgcheck, every check has a stable keyword, so a recipe can waive one
//! (`lint_ignore`) and CI can fail on errors.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::hash::BuildHasher;
use std::path::Path;

use anyhow::Result;
use goblin::elf::Elf;
use goblin::elf::dynamic::{
    DF_1_NOW, DF_BIND_NOW, DF_TEXTREL, DT_BIND_NOW, DT_FLAGS, DT_FLAGS_1,
    DT_TEXTREL
};
use goblin::elf::header::{ET_EXEC, ET_REL};
use goblin::elf::program_header::{PF_X, PT_GNU_RELRO, PT_GNU_STACK};
use serde::Serialize;
use zoi_core::types::{
    MappedSymlink, PooledZpaManifest, Scope, ScopeMapping, StripMode
};

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Wrong: the package should not ship like this.
    Error,
    /// Probably wrong, or weaker than it should be.
    Warning,
    /// Worth knowing, not a fault.
    Info
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info"
        })
    }
}

/// A check: its keyword, level and what it finds.
#[derive(Debug, Clone, Copy)]
pub struct Check {
    /// The stable name used in reports and waivers (`lint_ignore`).
    pub keyword: &'static str,
    /// How serious a finding of this check is.
    pub level: Level,
    /// What the check finds.
    pub description: &'static str
}

/// Every check, by keyword.
pub const CHECKS: &[Check] = &[
    Check {
        keyword: "source-invalid",
        level: Level::Error,
        description: "a recipe source is malformed: no pinned digest, an \
                      unsupported URL, a path outside the recipe, an \
                      unresolvable key (checked with --recipe)"
    },
    Check {
        keyword: "elf-execstack",
        level: Level::Error,
        description: "an ELF file asks for an executable stack"
    },
    Check {
        keyword: "elf-rpath-build",
        level: Level::Error,
        description: "an RPATH or RUNPATH points into the build tree"
    },
    Check {
        keyword: "perm-world-writable",
        level: Level::Error,
        description: "a file is writable by everyone"
    },
    Check {
        keyword: "elf-textrel",
        level: Level::Warning,
        description: "an ELF file has text relocations"
    },
    Check {
        keyword: "elf-no-pie",
        level: Level::Warning,
        description: "a program is not position-independent (PIE)"
    },
    Check {
        keyword: "elf-no-relro",
        level: Level::Warning,
        description: "an ELF file has no RELRO segment"
    },
    Check {
        keyword: "elf-unstripped",
        level: Level::Warning,
        description: "an ELF file outside :debug keeps debug information, or \
                      a symbol table the build should have removed"
    },
    Check {
        keyword: "perm-setuid",
        level: Level::Warning,
        description: "a file is setuid or setgid"
    },
    Check {
        keyword: "libtool-archive",
        level: Level::Warning,
        description: "a libtool archive (.la) is installed"
    },
    Check {
        keyword: "license-missing",
        level: Level::Warning,
        description: "a sub-package installs no license file, or a link that \
                      leads to none"
    },
    Check {
        keyword: "empty-package",
        level: Level::Warning,
        description: "a sub-package installs nothing"
    },
    Check {
        keyword: "source-advice",
        level: Level::Warning,
        description: "a recipe source could be fetched more safely (https, a \
                      key beside the recipe instead of a URL, a SHA-1-bound \
                      key)"
    },
    Check {
        keyword: "version-prerelease",
        level: Level::Warning,
        description: "a version such as 1.0.0-rc1 is newer than 1.0.0 to Zoi; \
                      1.0.0~rc1 is older (checked with --recipe)"
    },
    Check {
        keyword: "deps-unresolved",
        level: Level::Warning,
        description: "a library or pkg-config package the build needs is \
                      provided by no package in the synced registries \
                      (checked against them)"
    },
    Check {
        keyword: "deps-undeclared",
        level: Level::Info,
        description: "a dependency detected in the build is not declared; it \
                      is added automatically (checked with --recipe)"
    },
    Check {
        keyword: "deps-unused",
        level: Level::Info,
        description: "a declared dependency provides libraries or pkg-config \
                      packages, none of which the build uses (checked with \
                      --recipe)"
    },
    Check {
        keyword: "elf-no-now",
        level: Level::Info,
        description: "an ELF file binds symbols lazily (no -z now)"
    },
    Check {
        keyword: "elf-no-fortify",
        level: Level::Info,
        description: "an ELF file calls functions FORTIFY_SOURCE checks, but \
                      none of their checked variants"
    },
    Check {
        keyword: "static-lib",
        level: Level::Info,
        description: "a static library is installed outside a static or dev \
                      sub-package"
    }
];

/// The level of the check `keyword`.
fn level_of(keyword: &str) -> Level {
    CHECKS
        .iter()
        .find(|check| check.keyword == keyword)
        .map_or(Level::Warning, |check| check.level)
}

/// One problem found in an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The check's keyword (see [`CHECKS`]).
    pub check: &'static str,
    /// How serious it is.
    pub level: Level,
    /// The sub-package it is in (empty for a package without them).
    pub sub_package: String,
    /// The file, as the archive maps it, when it is about one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What is wrong.
    pub message: String
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}]", self.level, self.check)?;
        if !self.sub_package.is_empty() {
            write!(f, " :{}", self.sub_package)?;
        }
        if let Some(path) = &self.path {
            write!(f, " {path}")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Functions `_FORTIFY_SOURCE` replaces with a checked `__*_chk` variant.
const FORTIFIABLE: &[&str] = &[
    "memcpy",
    "memmove",
    "memset",
    "strcpy",
    "stpcpy",
    "strcat",
    "strncpy",
    "strncat",
    "sprintf",
    "snprintf",
    "vsprintf",
    "vsnprintf",
    "printf",
    "fprintf",
    "read",
    "pread",
    "fgets",
    "realpath",
    "getcwd",
    "wcscpy"
];

/// Whether an RPATH/RUNPATH entry points into a build tree.
fn is_build_path(entry: &str) -> bool {
    entry.starts_with("/tmp/")
        || entry.starts_with("/var/tmp/")
        || entry.starts_with("/build/")
        || entry.starts_with("/home/")
        || entry.contains("zoi-build-")
        || entry.contains("zoi-pure-")
}

/// The checks of an ELF file: keyword and message of each finding. Empty for
/// files that are not ELF. Split debug files (`debug`) only have their
/// stripped state left unchecked.
#[must_use]
pub fn elf_findings(data: &[u8], debug: bool) -> Vec<(&'static str, String)> {
    elf_findings_with(data, debug, StripMode::default())
}

/// Like [`elf_findings`], for a file of a recipe that strips with `strip`
/// (`debug.strip`): with `debug`, symbol tables are kept on purpose.
#[must_use]
pub fn elf_findings_with(
    data: &[u8],
    debug: bool,
    strip: StripMode
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if data.get(..4) != Some(b"\x7fELF".as_slice()) {
        return out;
    }
    let Ok(elf) = Elf::parse(data) else {
        return out;
    };
    if debug {
        return out;
    }
    let dynamic = elf.dynamic.as_ref();
    let has_dyn =
        |tag| dynamic.is_some_and(|d| d.dyns.iter().any(|e| e.d_tag == tag));
    let dyn_val = |tag| {
        dynamic
            .and_then(|d| d.dyns.iter().find(|e| e.d_tag == tag))
            .map_or(0, |e| e.d_val)
    };

    if elf
        .program_headers
        .iter()
        .any(|ph| ph.p_type == PT_GNU_STACK && ph.p_flags & PF_X != 0)
    {
        out.push(("elf-execstack", "asks for an executable stack".to_string()));
    }
    for entry in elf.rpaths.iter().chain(elf.runpaths.iter()) {
        for part in entry.split(':').filter(|part| is_build_path(part)) {
            out.push((
                "elf-rpath-build",
                format!("RPATH/RUNPATH entry {part} is in the build tree")
            ));
        }
    }
    if has_dyn(DT_TEXTREL) || dyn_val(DT_FLAGS) & DF_TEXTREL != 0 {
        out.push(("elf-textrel", "has text relocations".to_string()));
    }
    if elf.header.e_type == ET_EXEC {
        out.push((
            "elf-no-pie",
            "is a program not built as a position-independent executable"
                .to_string()
        ));
    }
    if dynamic.is_some() {
        if !elf
            .program_headers
            .iter()
            .any(|ph| ph.p_type == PT_GNU_RELRO)
        {
            out.push(("elf-no-relro", "has no RELRO segment".to_string()));
        }
        let now = has_dyn(DT_BIND_NOW)
            || dyn_val(DT_FLAGS) & DF_BIND_NOW != 0
            || dyn_val(DT_FLAGS_1) & DF_1_NOW != 0;
        if !now {
            out.push((
                "elf-no-now",
                "binds symbols lazily (not linked with -z now)".to_string()
            ));
        }
    }
    let section = |name: &str| {
        elf.section_headers
            .iter()
            .any(|sh| elf.shdr_strtab.get_at(sh.sh_name) == Some(name))
    };
    // Object files and kernel modules cannot be linked or loaded without
    // their symbol table, so stripping leaves it.
    let keeps_symbols =
        strip == StripMode::Debug || elf.header.e_type == ET_REL;
    if section(".debug_info") {
        out.push(("elf-unstripped", "keeps debug information".to_string()));
    } else if section(".symtab") && !keeps_symbols {
        out.push(("elf-unstripped", "keeps its symbol table".to_string()));
    }
    let imports: HashSet<&str> = elf
        .dynsyms
        .iter()
        .filter(|sym| sym.st_shndx == 0 && sym.st_name != 0)
        .filter_map(|sym| elf.dynstrtab.get_at(sym.st_name))
        .collect();
    let fortified = imports
        .iter()
        .any(|name| name.starts_with("__") && name.ends_with("_chk"));
    if !fortified && FORTIFIABLE.iter().any(|name| imports.contains(name)) {
        out.push((
            "elf-no-fortify",
            "calls functions FORTIFY_SOURCE checks, none in their checked \
             variant"
                .to_string()
        ));
    }
    out
}

/// The mapping a sub-package installs in system scope, or else in the first
/// scope it has.
fn mapping_of(scopes: &BTreeMap<Scope, ScopeMapping>) -> Option<&ScopeMapping> {
    scopes
        .get(&Scope::System)
        .or_else(|| scopes.values().next())
}

/// Whether `dest` (a mapped path) is a license file.
fn is_license(dest: &str) -> bool {
    let name = dest.rsplit('/').next().unwrap_or(dest).to_ascii_uppercase();
    dest.contains("/share/licenses/")
        || name.starts_with("LICENSE")
        || name.starts_with("LICENCE")
        || name.starts_with("COPYING")
}

/// Where a link at `link` (a mapped path) to `target` leads, as a mapped path:
/// `${usrroot}/usr/share/b` for `../b` in `${usrroot}/usr/share/a`.
fn link_destination(link: &str, target: &str) -> String {
    let (root, rest) = link.split_once('/').unwrap_or((link, ""));
    let (root, mut parts): (&str, Vec<&str>) = if target.starts_with('/') {
        ("${usrroot}", Vec::new())
    } else {
        let mut parts: Vec<&str> = rest.split('/').collect();
        parts.pop();
        (root, parts)
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part)
        }
    }
    let mut path = root.to_string();
    for part in parts {
        path.push('/');
        path.push_str(part);
    }
    path
}

/// `path` without `dir` in front: empty for the same, and `None` for a path
/// that is not in it.
fn path_in<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    path.strip_prefix(dir)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether `mapping` installs `path`, a file or a directory.
fn installs(mapping: &ScopeMapping, path: &str) -> bool {
    let files = mapping.files.iter().map(|file| file.dest.as_str());
    let dirs = mapping.dirs.iter().map(|dir| dir.path.as_str());
    files.chain(dirs).any(|one| path_in(one, path).is_some())
}

/// The path that `mapping` would have to install for `link` to lead to
/// something, or `None` when it does.
fn missing_target(
    mapping: &ScopeMapping,
    link: &MappedSymlink
) -> Option<String> {
    let mut path = link_destination(&link.link, &link.target);
    // As many links in a row as Linux follows.
    for _ in 0..40 {
        if installs(mapping, &path) {
            return None;
        }
        let next = mapping.symlinks.iter().find_map(|other| {
            let rest = path_in(&path, &other.link)?;
            let to = link_destination(&other.link, &other.target);
            Some(format!("{to}{rest}"))
        });
        let Some(next) = next else {
            break;
        };
        path = next;
    }
    Some(path)
}

/// Checks the archive contents `manifest` and `pool` (pool hash to bytes),
/// leaving out the checks in `ignore`. Findings come errors first.
#[must_use]
pub fn lint<S: BuildHasher>(
    manifest: &PooledZpaManifest,
    pool: &BTreeMap<String, Vec<u8>>,
    ignore: &HashSet<String, S>
) -> Vec<Finding> {
    lint_with(manifest, pool, ignore, StripMode::default())
}

/// Like [`lint`], for an archive of a recipe that strips with `strip` (see
/// [`elf_findings_with`]).
#[must_use]
pub fn lint_with<S: BuildHasher>(
    manifest: &PooledZpaManifest,
    pool: &BTreeMap<String, Vec<u8>>,
    ignore: &HashSet<String, S>,
    strip: StripMode
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (sub, sub_mapping) in &manifest.mappings {
        let debug = sub == "debug";
        let mut add =
            |check: &'static str, path: Option<&str>, message: String| {
                if !ignore.contains(check) {
                    findings.push(Finding {
                        check,
                        level: level_of(check),
                        sub_package: sub.clone(),
                        path: path.map(str::to_string),
                        message
                    });
                }
            };
        let Some(mapping) = mapping_of(&sub_mapping.scopes) else {
            continue;
        };
        if mapping.files.is_empty() && mapping.symlinks.is_empty() {
            if !debug {
                add("empty-package", None, "installs no files".to_string());
            }
            continue;
        }
        let mut licensed =
            debug || mapping.files.iter().any(|file| is_license(&file.dest));
        let links = mapping.symlinks.iter().filter(|l| is_license(&l.link));
        for link in links.filter(|_| !debug) {
            // Said here, or there is a license.
            licensed = true;
            let Some(missing) = missing_target(mapping, link) else {
                continue;
            };
            let other = manifest.mappings.iter().find(|(name, other)| {
                *name != sub
                    && !name.is_empty()
                    && mapping_of(&other.scopes)
                        .is_some_and(|other| installs(other, &missing))
            });
            let why = match other {
                Some((name, _)) => format!("only :{name} installs"),
                None => "the package does not install".to_string()
            };
            add(
                "license-missing",
                Some(&link.link),
                format!(
                    "this license is a link to {}, which {why}: install the \
                     file itself (zlicense)",
                    link.target
                )
            );
        }
        if !licensed {
            add(
                "license-missing",
                None,
                "installs no license file (zlicense)".to_string()
            );
        }
        for file in &mapping.files {
            let dest = file.dest.as_str();
            if file.mode & 0o002 != 0 {
                add(
                    "perm-world-writable",
                    Some(dest),
                    format!(
                        "mode {:o} lets everyone write it",
                        file.mode & 0o7777
                    )
                );
            }
            if file.mode & 0o6000 != 0 {
                add(
                    "perm-setuid",
                    Some(dest),
                    format!(
                        "mode {:o} is setuid or setgid",
                        file.mode & 0o7777
                    )
                );
            }
            let in_lib = dest.contains("/lib/") || dest.contains("/lib64/");
            let extension =
                Path::new(dest).extension().and_then(|e| e.to_str());
            if in_lib && extension == Some("la") {
                add(
                    "libtool-archive",
                    Some(dest),
                    "libtool archives are not needed with pkg-config"
                        .to_string()
                );
            }
            let static_sub = matches!(sub.as_str(), "static" | "dev" | "devel");
            if in_lib && extension == Some("a") && !static_sub {
                add(
                    "static-lib",
                    Some(dest),
                    "static library outside a static or dev sub-package"
                        .to_string()
                );
            }
            let data = pool.get(&file.hash).or_else(|| {
                file.hash.split_once('-').and_then(|(_, hex)| pool.get(hex))
            });
            if let Some(data) = data {
                for (check, message) in elf_findings_with(data, debug, strip) {
                    add(check, Some(dest), message);
                }
            }
        }
    }
    // A split archive can map the same files under its sub-package and the
    // unnamed default: report them once, under the sub-package.
    let named: HashSet<(&'static str, Option<String>, String)> = findings
        .iter()
        .filter(|f| !f.sub_package.is_empty())
        .map(|f| (f.check, f.path.clone(), f.message.clone()))
        .collect();
    findings.retain(|f| {
        !f.sub_package.is_empty()
            || !named.contains(&(f.check, f.path.clone(), f.message.clone()))
    });
    findings.sort_by(|a, b| {
        a.level
            .cmp(&b.level)
            .then_with(|| a.sub_package.cmp(&b.sub_package))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.check.cmp(b.check))
    });
    findings
}

/// Checks the `.zpa` archive at `path` (see [`lint_with`]).
///
/// # Errors
///
/// Returns an error if the archive cannot be read.
pub fn lint_archive<S: BuildHasher>(
    path: &Path,
    ignore: &HashSet<String, S>,
    strip: StripMode
) -> Result<Vec<Finding>> {
    let (manifest, pool) = crate::delta::read_manifest_and_pool(path)?;
    Ok(lint_with(&manifest, &pool, ignore, strip))
}

/// What versions before a release are called.
const PRERELEASE_WORDS: &[&str] = &[
    "alpha", "beta", "dev", "nightly", "pre", "preview", "rc", "snapshot"
];

/// How to write `version` when it is one before a release but would be newer
/// than that release: `1.0.0~rc1` for `1.0.0-rc1`. `None` when it is neither,
/// or has a `~` there.
#[must_use]
pub fn prerelease_spelling(version: &str) -> Option<String> {
    let mut searched = 0;
    loop {
        let start = searched
            + version
                .get(searched..)?
                .find(|c: char| c.is_ascii_alphabetic())?;
        let rest = version.get(start..)?;
        let length = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let word = rest.get(..length)?;
        let release =
            version.get(..start)?.trim_end_matches(['-', '.', '_', '+']);
        if release.contains('~') {
            return None;
        }
        if release.contains(|c: char| c.is_ascii_digit())
            && PRERELEASE_WORDS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(word))
        {
            return Some(format!("{release}~{rest}"));
        }
        searched = start + length;
    }
}

/// Checks the recipe at `recipe`: its versions (`version-prerelease`) and its
/// `sources` (see [`crate::sources::check`]; `source-invalid` and
/// `source-advice`), leaving out the waived findings.
///
/// # Errors
///
/// Returns an error if the recipe cannot be evaluated.
pub fn lint_recipe<S: BuildHasher>(
    recipe: &Path,
    ignore: &HashSet<String, S>
) -> Result<Vec<Finding>> {
    let path = recipe.to_str().ok_or_else(|| {
        anyhow::anyhow!("The recipe path is not UTF-8: {}", recipe.display())
    })?;
    let pkg = zoi_lua::parser::parse_lua_package(path, None, None, true)?;
    let dir = crate::bundle::package_dir(recipe);
    let sources = crate::sources::check(&pkg, &dir).into_iter().map(|issue| {
        let check = if issue.error {
            "source-invalid"
        } else {
            "source-advice"
        };
        (check, issue.message)
    });
    // A version can also be a URL it is read from.
    let versions: BTreeSet<&String> = pkg
        .version
        .iter()
        .chain(pkg.versions.iter().flatten().map(|(_, version)| version))
        .filter(|version| !version.contains("://"))
        .collect();
    let versions = versions.into_iter().filter_map(|version| {
        let better = prerelease_spelling(version)?;
        Some((
            "version-prerelease",
            format!(
                "{version} is newer than the release it comes before: write \
                 {better}"
            )
        ))
    });
    Ok(sources
        .chain(versions)
        .filter(|(check, _)| !ignore.contains(*check))
        .map(|(check, message)| Finding {
            check,
            level: level_of(check),
            sub_package: String::new(),
            path: None,
            message
        })
        .collect())
}

/// A runtime dependency the recipe declares, for [`dependency_findings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredDep {
    /// As written in the recipe.
    pub label: String,
    /// The package's name.
    pub name: String,
    /// The sub-package it names, if any.
    pub sub_package: Option<String>,
    /// The capabilities its archive provides (`so:libz.so.1`, ...), when
    /// known.
    pub provides: Option<Vec<String>>
}

/// A package that provides a detected requirement, for
/// [`dependency_findings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// `@repo/name[:sub]`.
    pub label: String,
    /// The package's name.
    pub name: String,
    /// Its sub-package, if any.
    pub sub_package: Option<String>
}

/// Compares what each sub-package of `manifest` was detected to need with
/// the packages that provide it (`providers`) and, when `declared` (the
/// recipe's runtime dependencies by sub-package) is given, with what the
/// recipe declares: `deps-unresolved`, `deps-undeclared` and `deps-unused`
/// findings, leaving out the checks in `ignore`.
#[must_use]
pub fn dependency_findings<S: BuildHasher>(
    manifest: &PooledZpaManifest,
    declared: Option<&BTreeMap<String, Vec<DeclaredDep>>>,
    providers: impl Fn(&zoi_core::autodeps::Requirement) -> Vec<Provider>,
    ignore: &HashSet<String, S>
) -> Vec<Finding> {
    let mut findings = Vec::new();
    // A split archive maps its sub-package under the unnamed key too.
    let named = manifest.mappings.keys().any(|k| !k.is_empty());
    for (sub, mapping) in &manifest.mappings {
        if named && sub.is_empty() {
            continue;
        }
        let Some(detected) = &mapping.detected_deps else {
            continue;
        };
        let mut add = |check: &'static str, message: String| {
            if !ignore.contains(check) {
                findings.push(Finding {
                    check,
                    level: level_of(check),
                    sub_package: sub.clone(),
                    path: None,
                    message
                });
            }
        };
        let declared_here = declared.map(|d| {
            d.get(sub)
                .or_else(|| d.get(""))
                .map_or(&[][..], Vec::as_slice)
        });
        let requirements = detected.requirements();
        for req in &requirements {
            let by = if req.needed_by.is_empty() {
                String::new()
            } else {
                format!(" (for {})", req.needed_by.join(", "))
            };
            let found = providers(req);
            if found.is_empty() {
                add(
                    "deps-unresolved",
                    format!(
                        "needs {}{by}, which no package in the synced \
                         registries provides",
                        req.describe()
                    )
                );
                continue;
            }
            let Some(deps) = declared_here else {
                continue;
            };
            let covered = found.iter().any(|p| {
                deps.iter().any(|d| {
                    d.name == p.name
                        && d.sub_package
                            .as_ref()
                            .is_none_or(|s| Some(s) == p.sub_package.as_ref())
                })
            });
            if !covered {
                let labels: Vec<&str> =
                    found.iter().map(|p| p.label.as_str()).collect();
                add(
                    "deps-undeclared",
                    format!(
                        "needs {}{by}, provided by {}: added automatically",
                        req.describe(),
                        labels.join(" or ")
                    )
                );
            }
        }
        let Some(deps) = declared_here else {
            continue;
        };
        let needed: HashSet<&str> =
            requirements.iter().map(|r| r.key.as_str()).collect();
        for dep in deps {
            let Some(known) = &dep.provides else {
                continue;
            };
            let keys: Vec<String> = known
                .iter()
                .filter_map(|p| zoi_core::autodeps::Capability::parse(p))
                .filter(|c| c.symbol_version.is_none())
                .map(|c| c.key())
                .collect();
            if keys.is_empty()
                || keys.iter().any(|k| needed.contains(k.as_str()))
            {
                continue;
            }
            let shown: Vec<&str> =
                keys.iter().take(3).map(String::as_str).collect();
            add(
                "deps-unused",
                format!(
                    "declares {}, which provides {}{}, but nothing here uses \
                     it: it may be unneeded (or needed only at run time \
                     through dlopen)",
                    dep.label,
                    shown.join(", "),
                    if keys.len() > shown.len() {
                        ", ..."
                    } else {
                        ""
                    }
                )
            );
        }
    }
    findings.sort_by(|a, b| {
        a.level
            .cmp(&b.level)
            .then_with(|| a.sub_package.cmp(&b.sub_package))
            .then_with(|| a.message.cmp(&b.message))
    });
    findings
}
