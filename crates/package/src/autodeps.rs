//! Detecting what a built sub-package provides and needs, from the files
//! `package()` staged (see [`zoi_core::autodeps`]): like rpm's `elfdeps`
//! and `pkgconfigdeps`, every shared library shipped (by its soname, or by
//! its file name when it has none) becomes a `so:` provide, every library a
//! program or library loads that the sub-package does not ship a `so:`
//! requirement, and every pkg-config file a `pkgconfig:` provide (and its
//! `Requires:` requirements).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use walkdir::WalkDir;
use zoi_core::autodeps::{
    self, Capability, DepFilter, DetectedDeps, Kind, MAX_NEEDED_BY
};

/// What the files of one sub-package (all its scopes) provide and need,
/// before its own libraries are taken out of what it needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// Capabilities provided.
    pub provides: BTreeSet<String>,
    /// Capabilities needed, with the files that need them.
    pub requires: BTreeMap<String, BTreeSet<String>>,
    /// The names of every file and link staged (`libfoo.so.1` is often a
    /// link): a library loaded by file name is shipped when one has it.
    pub shipped: BTreeSet<String>
}

impl Scan {
    /// Adds what `other` (another scope of the same sub-package) found.
    pub fn merge(&mut self, other: Scan) {
        self.provides.extend(other.provides);
        for (cap, files) in other.requires {
            self.requires.entry(cap).or_default().extend(files);
        }
        self.shipped.extend(other.shipped);
    }

    /// Records that `file` needs `capability`.
    fn need(&mut self, capability: String, file: &str) {
        self.requires
            .entry(capability)
            .or_default()
            .insert(file.to_string());
    }
}

/// Whether `rel` (a staged path) holds split debug information, which
/// provides and needs nothing.
fn is_debug_file(rel: &str) -> bool {
    rel.contains("/lib/debug/")
        || rel.starts_with("lib/debug/")
        || Path::new(rel).extension().is_some_and(|ext| ext == "debug")
}

/// Whether `rel` is a pkg-config file: `<name>.pc` in a `pkgconfig`
/// directory.
fn is_pc_file(rel: &str) -> bool {
    let path = Path::new(rel);
    path.extension().is_some_and(|ext| ext == "pc")
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == "pkgconfig")
}

/// The file the relative symbolic link `path` leads to, when that is a file
/// in the staging directory `root` (its canonical path). A link out of it,
/// or an absolute one, would name a file of the system that builds.
fn linked_in_staging(path: &Path, root: &Path) -> Option<PathBuf> {
    if fs::read_link(path).ok()?.is_absolute() {
        return None;
    }
    let target = fs::canonicalize(path).ok()?;
    (target.starts_with(root) && target.is_file()).then_some(target)
}

/// Scans the files staged under `staging`. ELF files are only read when
/// `elf` is set (Linux targets).
///
/// # Errors
///
/// Returns an error if the directory cannot be walked or a file read.
pub fn scan(staging: &Path, elf: bool) -> Result<Scan> {
    let mut found = Scan::default();
    let root = fs::canonicalize(staging)?;
    for entry in WalkDir::new(staging).min_depth(1) {
        let entry = entry?;
        let rel = zoi_core::utils::with_forward_slashes(
            &entry
                .path()
                .strip_prefix(staging)
                .unwrap_or(entry.path())
                .to_string_lossy()
        );
        if !entry.file_type().is_dir() {
            found
                .shipped
                .insert(entry.file_name().to_string_lossy().into_owned());
        }
        if is_debug_file(&rel) {
            continue;
        }
        let is_pc = is_pc_file(&rel);
        // `libpng.pc` is often a link to `libpng16.pc`: a name of its own.
        if is_pc
            && entry.path_is_symlink()
            && let Some(target) = linked_in_staging(entry.path(), &root)
        {
            let text = fs::read_to_string(target).unwrap_or_default();
            scan_pc(&mut found, entry.path(), &text, &rel);
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if is_pc {
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            scan_pc(&mut found, entry.path(), &text, &rel);
            continue;
        }
        if elf && is_elf(entry.path())? {
            let data = fs::read(entry.path())?;
            scan_elf(&mut found, &data, &rel);
        }
    }
    Ok(found)
}

/// Whether the file at `path` starts with the ELF magic.
fn is_elf(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut magic = [0u8; 4];
    let mut file = fs::File::open(path)?;
    Ok(file.read_exact(&mut magic).is_ok() && &magic == b"\x7fELF")
}

/// Adds what the pkg-config file at `path` (staged as `rel`, contents
/// `text`) provides and needs.
fn scan_pc(found: &mut Scan, path: &Path, text: &str, rel: &str) {
    let Some(name) = path.file_stem().map(|s| s.to_string_lossy()) else {
        return;
    };
    let pc = autodeps::parse_pc(text);
    found
        .provides
        .insert(autodeps::pkgconfig_provide(&name, pc.version.as_deref()));
    for (required, constraint) in &pc.requires {
        found.need(
            autodeps::pkgconfig_require(required, constraint.as_ref()),
            rel
        );
    }
}

/// The name programs load the library `data` (staged as `rel`) by: its
/// soname, or its file name when it has none and is where the loader finds
/// it. `None` for programs and for plugins without a soname.
fn library_name(data: &[u8], rel: &str) -> Option<String> {
    use zoi_core::elf_versions;
    elf_versions::soname(data).or_else(|| {
        autodeps::loader_file_name(rel)
            .filter(|file| file.split('.').skip(1).any(|part| part == "so"))
            .filter(|_| elf_versions::is_shared_library(data))
            .map(str::to_string)
    })
}

/// Adds what the ELF file `data` (staged as `rel`) provides and needs.
fn scan_elf(found: &mut Scan, data: &[u8], rel: &str) {
    use zoi_core::elf_versions;
    if let Some(name) = library_name(data, rel) {
        for version in elf_versions::defined_versions(data) {
            found.provides.insert(format!("so:{name}({version})"));
        }
        found.provides.insert(format!("so:{name}"));
    }
    for library in elf_versions::needed_libraries(data) {
        let library = autodeps::needed_library(&library);
        found.need(format!("so:{library}"), rel);
    }
    for (library, versions) in elf_versions::needed_versions(data) {
        let library = autodeps::needed_library(&library);
        for version in versions {
            found.need(format!("so:{library}({version})"), rel);
        }
    }
}

/// The recipe's filters (`provides_exclude`, `requires_exclude`).
///
/// # Errors
///
/// Returns an error naming a pattern that is not valid.
pub fn filters(
    pkg: &zoi_core::types::Package
) -> Result<(DepFilter, DepFilter)> {
    let provides = DepFilter::new(&pkg.provides_exclude)
        .map_err(|e| anyhow!("provides_exclude: {e}"))?;
    let requires = DepFilter::new(&pkg.requires_exclude)
        .map_err(|e| anyhow!("requires_exclude: {e}"))?;
    Ok((provides, requires))
}

/// Whether `scan` satisfies the requirement `capability` itself: a library
/// it ships (by shared object name or file name) or a pkg-config package
/// it provides in a version every constraint allows.
fn satisfied_by_itself(scan: &Scan, capability: &str) -> bool {
    let Some(cap) = Capability::parse(capability) else {
        return false;
    };
    match cap.kind {
        Kind::So => {
            scan.shipped.contains(&cap.name)
                || scan.provides.contains(&cap.key())
        }
        Kind::PkgConfig => scan.provides.iter().any(|provide| {
            Capability::parse(provide).is_some_and(|p| {
                p.key() == cap.key()
                    && cap.constraint.as_ref().is_none_or(|(op, wanted)| {
                        p.constraint.as_ref().is_some_and(|(_, have)| {
                            autodeps::compare_holds(have, op, wanted)
                        })
                    })
            })
        })
    }
}

/// What one sub-package provides and needs, from its `scan`: what it needs
/// from itself is left out (a library it loads and ships; other
/// sub-packages of the same build still count as separate providers), and
/// so is everything the filters exclude.
#[must_use]
pub fn finalize(
    scan: &Scan,
    provides_exclude: &DepFilter,
    requires_exclude: &DepFilter
) -> DetectedDeps {
    let provides: Vec<String> = scan
        .provides
        .iter()
        .filter(|p| !provides_exclude.excludes(p))
        .cloned()
        .collect();
    let mut requires = BTreeMap::new();
    for (capability, files) in &scan.requires {
        if satisfied_by_itself(scan, capability)
            || requires_exclude.excludes(capability)
        {
            continue;
        }
        let by: Vec<String> =
            files.iter().take(MAX_NEEDED_BY).cloned().collect();
        requires.insert(capability.clone(), by);
    }
    DetectedDeps { provides, requires }
}

#[cfg(test)]
mod tests {
    //! Tests for satisfying requirements within a sub-package.

    use super::*;

    #[test]
    fn own_libraries_are_not_required() {
        let mut found = Scan::default();
        found.provides.insert("so:libown.so.1".into());
        found.shipped.insert("libplugin.so".into());
        found.need("so:libown.so.1".into(), "pkgstore/bin/a");
        found.need("so:libplugin.so".into(), "pkgstore/bin/a");
        found.need("so:libc.so.6".into(), "pkgstore/bin/a");
        found.need("so:libc.so.6(GLIBC_2.34)".into(), "pkgstore/bin/a");
        let none = DepFilter::default();
        let deps = finalize(&found, &none, &none);
        let keys: Vec<&String> = deps.requires.keys().collect();
        assert_eq!(keys, vec!["so:libc.so.6", "so:libc.so.6(GLIBC_2.34)"]);

        let exclude =
            DepFilter::new(&["libc.so.6".to_string()]).expect("pattern");
        assert!(finalize(&found, &none, &exclude).requires.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn pkg_config_links_are_followed_within_the_staging_directory() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let staging = tmp.path().join("staging");
        let dir = staging.join("usrroot/usr/lib/pkgconfig");
        fs::create_dir_all(&dir).expect("dirs");
        fs::write(dir.join("foo16.pc"), "Version: 1.6\nRequires: zlib\n")
            .expect("pc");
        fs::write(tmp.path().join("host.pc"), "Version: 9\n").expect("pc");
        symlink("foo16.pc", dir.join("foo.pc")).expect("link");
        symlink("foo.pc", dir.join("chained.pc")).expect("link");
        symlink("../../../../../host.pc", dir.join("outside.pc"))
            .expect("link");
        symlink(tmp.path().join("host.pc"), dir.join("absolute.pc"))
            .expect("link");
        symlink("missing.pc", dir.join("dangling.pc")).expect("link");
        // The link out of the staging directory does lead to a file.
        assert!(dir.join("outside.pc").is_file());

        let found = scan(&staging, true).expect("scan");
        let provides: Vec<&str> =
            found.provides.iter().map(String::as_str).collect();
        assert_eq!(
            provides,
            [
                "pkgconfig:chained = 1.6",
                "pkgconfig:foo = 1.6",
                "pkgconfig:foo16 = 1.6"
            ]
        );
        assert!(found.requires.contains_key("pkgconfig:zlib"));
    }
}
