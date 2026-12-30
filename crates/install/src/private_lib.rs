//! Private installs of `ZoiOS`-only libraries on other systems.
//!
//! A portable program can depend on a library that is built for `ZoiOS`
//! (`libgit2`), which a host may not have under the same shared object name
//! (`libgit2.so.1.9`). When the library's `compat` table allows it
//! (`private = true`), its shared libraries are installed into a private
//! directory instead, where only programs linked to look there find them:
//! never `/usr/lib` itself, so the host's own packages are not affected.
//!
//! Programs find the directory through a RUNPATH of
//! `$ORIGIN/../lib/zoi-private` ([`PRIVATE_RPATH`]), which recipes link
//! with. Portable recipes stage programs in `$DEST/usr/bin`, so that is
//! `/usr/lib/zoi-private` in system scope and the package's own store
//! directory's `usr/lib/zoi-private` otherwise, which links to the scope's
//! shared private directory ([`link_into`]). The private libraries
//! themselves get a RUNPATH of `$ORIGIN`, so the private libraries they need
//! are found next to them.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use zoi_core::types;

use crate::journal::Journal;
use crate::pkg_install::Placed;

/// The private library directory's name, under a root's `usr/lib`.
pub const PRIVATE_DIR_NAME: &str = "zoi-private";

/// The RUNPATH entry programs link with to find private libraries, relative
/// to the program in `usr/bin`.
pub const PRIVATE_RPATH: &str = "$ORIGIN/../lib/zoi-private";

/// Where private libraries are installed in `scope`: the root's
/// `/usr/lib/zoi-private` for the system, and a directory in the scope's
/// store otherwise, which installed packages link to.
///
/// # Errors
///
/// Returns an error if the scope's store directory cannot be determined.
pub fn private_dir(scope: types::Scope) -> Result<PathBuf> {
    match scope {
        types::Scope::System => {
            Ok(zoi_core::sysroot::apply_sysroot(PathBuf::from("/usr/lib"))
                .join(PRIVATE_DIR_NAME))
        }
        types::Scope::User | types::Scope::Project => {
            Ok(zoi_resolver::local::get_store_base_dir(scope)?
                .join(".zoi-private"))
        }
    }
}

/// How a private library file is recorded in the install manifest: under
/// `${usrroot}` in system scope (so a sysroot resolves it), by its absolute
/// path otherwise.
fn tracked_path(scope: types::Scope, dir: &Path, name: &str) -> String {
    if scope == types::Scope::System {
        format!("${{usrroot}}/usr/lib/{PRIVATE_DIR_NAME}/{name}")
    } else {
        dir.join(name).to_string_lossy().into_owned()
    }
}

/// The file name of a mapped destination directly in `usr/lib`
/// (`${usrroot}/usr/lib/libgit2.so.1.9` -> `libgit2.so.1.9`), when it names a
/// shared library: `.so` or `.so.<version>`. Files in subdirectories
/// (plugins, `pkgconfig`) and anything else are not part of a private
/// install.
#[must_use]
pub fn library_name(dest: &str) -> Option<&str> {
    let name = dest.strip_prefix("${usrroot}/usr/lib/")?;
    if name.contains('/') {
        return None;
    }
    let (_, rest) = name.split_once(".so")?;
    (rest.is_empty() || rest.starts_with('.')).then_some(name)
}

/// Library files of a mapping, by file name.
pub type PrivateFiles<'a> = Vec<(&'a str, &'a types::MappedFile)>;

/// Links of a mapping to library files, as (name, target).
pub type PrivateLinks<'a> = Vec<(&'a str, &'a str)>;

/// The files and symbolic links of `mapping` that a private install puts in
/// place: shared libraries directly in `usr/lib` (see [`library_name`]), and
/// links to them there. A link whose target leaves the directory is left
/// out.
#[must_use]
pub fn private_entries(
    mapping: &types::ScopeMapping
) -> (PrivateFiles<'_>, PrivateLinks<'_>) {
    let files = mapping
        .files
        .iter()
        .filter_map(|file| library_name(&file.dest).map(|name| (name, file)))
        .collect();
    let links = mapping
        .symlinks
        .iter()
        .filter_map(|link| {
            let name = library_name(&link.link)?;
            (!link.target.contains('/')).then_some((name, link.target.as_str()))
        })
        .collect();
    (files, links)
}

/// Whether a private install skips the link `name`: an unversioned
/// development link (`libgit2.so`) that only the linker reads when building
/// against the library. Programs load the shared object name instead
/// (`libgit2.so.1.9`), so the link is kept when it is one of `sonames`, the
/// names of the libraries being installed (a library with an unversioned
/// `DT_SONAME`).
#[must_use]
pub fn skips_link<S: std::hash::BuildHasher>(
    name: &str,
    sonames: &HashSet<String, S>
) -> bool {
    Path::new(name).extension().is_some_and(|ext| ext == "so")
        && !sonames.contains(name)
}

/// The sub-packages of `node` to take libraries from: its own, or for a
/// package installed whole, the main sub-packages (all of them when it names
/// none), or the archive's only mapping.
pub(crate) fn subs_for(
    node: &crate::resolver::InstallNode,
    manifest: &types::PooledZpaManifest
) -> Vec<String> {
    if let Some(sub) = &node.sub_package {
        return vec![sub.clone()];
    }
    if manifest.mappings.contains_key("") {
        return vec![String::new()];
    }
    node.pkg
        .main_subs
        .clone()
        .or_else(|| node.pkg.sub_packages.clone())
        .unwrap_or_default()
}

/// Installs the shared libraries of the archive at `archive` (the build of
/// `node`) privately, for `node.pkg.scope`. Returns the installed files as
/// the install manifest records them, and their content digests. They are
/// removed again unless the returned journal is committed.
///
/// Only the archive's system-scope mapping is read: a `ZoiOS` library only
/// has one. Every library is checked against its digest before it is
/// written, and libraries that load others get a RUNPATH of `$ORIGIN`. No
/// hooks run and nothing else of the package is installed.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, has no libraries for the
/// node, a library does not match its digest, or writing fails.
pub fn install(
    archive: &Path,
    node: &crate::resolver::InstallNode
) -> Result<Placed> {
    let scope = node.pkg.scope;
    let (manifest, pool) = zoi_package::delta::read_manifest_and_pool(archive)?;
    crate::pkg_install::check_archive(archive, &node.pkg)?;
    let dir = private_dir(scope)?;
    let mut journal = Journal::open(scope)?;
    fs::create_dir_all(&dir)?;

    let mut installed = Vec::new();
    let mut digests = BTreeMap::new();
    let mut size = 0;
    let mut given = types::InstalledAttributes {
        owned: scope == types::Scope::System
            && zoi_core::utils::is_effective_root(),
        ..types::InstalledAttributes::default()
    };
    for sub in subs_for(node, &manifest) {
        let Some(mapping) = manifest
            .mappings
            .get(&sub)
            .and_then(|m| m.scopes.get(&types::Scope::System))
        else {
            continue;
        };
        let (files, links) = private_entries(mapping);
        let mut sonames = HashSet::new();
        for (name, file) in files {
            let data = pool.get(&file.hash).ok_or_else(|| {
                anyhow!("'{}' has no {} in its archive", node.pkg.name, name)
            })?;
            if !zoi_core::hash::bytes_match_digest(data, &file.hash) {
                return Err(anyhow!(
                    "{name} in '{}' does not match its digest",
                    node.pkg.name
                ));
            }
            if let Some(soname) = zoi_core::elf_versions::soname(data) {
                sonames.insert(soname);
            }
            let path = dir.join(name);
            journal.before_write(&path)?;
            // Replaced, never written through: it may be a link.
            let _ = fs::remove_file(&path);
            fs::write(&path, data)?;
            size += data.len() as u64;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
                given.files.insert(
                    tracked_path(scope, &dir, name),
                    types::FileAttributes {
                        mode: Some(0o755),
                        ..types::FileAttributes::default()
                    }
                );
            }
            if let Err(e) = zoi_package::relocate::set_runpath(&path, "$ORIGIN")
            {
                eprintln!("Warning: {name} keeps its RUNPATH: {e}");
            }
            // The digest of what was installed: the RUNPATH may have
            // changed the file.
            digests.insert(
                tracked_path(scope, &dir, name),
                zoi_core::hash::file_digest(&path)?
            );
            installed.push(tracked_path(scope, &dir, name));
        }
        for (name, target) in links {
            if skips_link(name, &sonames) {
                continue;
            }
            let path = dir.join(name);
            journal.before_write(&path)?;
            let _ = fs::remove_file(&path);
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &path)?;
            given
                .links
                .insert(tracked_path(scope, &dir, name), target.to_string());
            installed.push(tracked_path(scope, &dir, name));
        }
    }
    if installed.is_empty() {
        return Err(anyhow!(
            "'{}' has no shared libraries to install privately",
            node.pkg.name
        ));
    }
    installed.sort();
    installed.dedup();
    Ok(Placed {
        files: installed,
        digests,
        size,
        attributes: given,
        journal
    })
}

/// Links `usr/lib/zoi-private` in the store directory `version_dir` of a
/// package installed in `scope` to the scope's private directory, so its
/// programs' `$ORIGIN/../lib/zoi-private` finds the private libraries. Only
/// for user and project scope (the system's is a real directory), when there
/// are private libraries and the package has a `usr` tree; an existing entry
/// is left alone.
///
/// # Errors
///
/// Returns an error if the link cannot be created.
pub fn link_into(version_dir: &Path, scope: types::Scope) -> Result<()> {
    if scope == types::Scope::System {
        return Ok(());
    }
    let dir = private_dir(scope)?;
    let usr = version_dir.join("usr");
    if !dir.is_dir() || !usr.is_dir() {
        return Ok(());
    }
    let link = usr.join("lib").join(PRIVATE_DIR_NAME);
    if fs::symlink_metadata(&link).is_ok() {
        return Ok(());
    }
    fs::create_dir_all(usr.join("lib"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dir, &link)?;
    Ok(())
}
