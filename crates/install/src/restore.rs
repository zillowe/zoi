//! Putting back what an install gave its files: modes, owners, groups,
//! capabilities, links, directories and `SELinux` labels.
//!
//! Powers `zoi package restore`. The content of a file is not in the store
//! twice, so a changed or missing file is only told: that takes a reinstall.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use zoi_core::types::{InstallManifest, Scope};
use zoi_core::{selinux, utils};

use crate::attributes;
use crate::verify::{FileStatus, Installed, VerifyStatus};

/// What [`restore`] did for a package.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Restored {
    /// The files, links and directories that were put back, with what was
    /// wrong with them.
    pub restored: Vec<(String, String)>,
    /// Those that could not be, and why.
    pub failed: Vec<(String, String)>,
    /// The files that only a reinstall brings back.
    pub damaged: Vec<(String, String)>
}

impl Restored {
    /// Whether the package is now as it was installed.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.failed.is_empty() && self.damaged.is_empty()
    }
}

/// What is wrong with `file` besides its content, in words.
fn wrong(file: &FileStatus) -> String {
    if file.details.is_empty() {
        return file.status.as_tag().to_string();
    }
    // The content comes first.
    let content = usize::from(file.status == VerifyStatus::Modified);
    file.details.get(content..).unwrap_or_default().join("; ")
}

/// Makes `path` a link to `target`, unless something else than a link is
/// there.
///
/// # Errors
///
/// Returns an error if there is, or the link cannot be made.
fn put_link(path: &Path, target: &str) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|there| !there.is_symlink()) {
        return Err(anyhow!("something else is there; move it away"));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    utils::symlink_file(Path::new(target), path)?;
    Ok(())
}

impl Installed<'_> {
    /// Puts back `file` at `path`, and returns what could not be done.
    /// `None` when only a reinstall can.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing could be done.
    fn put_back(
        &self,
        file: &FileStatus,
        path: &Path
    ) -> Result<Option<Vec<String>>> {
        let given = self.given();
        if let Some(target) = given.and_then(|g| g.links.get(&file.path)) {
            put_link(path, target)?;
            return Ok(Some(Vec::new()));
        }
        let Some(mut wanted) = self.attributes(&file.path) else {
            return Ok(None);
        };
        let owned = given.is_some_and(|given| given.owned);
        if !owned {
            // Whoever installed it owns it.
            wanted.capabilities = None;
        }
        match file.status {
            // The content of a modified one is the user's, or damaged. The
            // rest can be put back all the same.
            VerifyStatus::Attributes | VerifyStatus::Modified => {}
            VerifyStatus::Missing
                if given.is_some_and(|g| g.dirs.contains_key(&file.path)) =>
            {
                fs::create_dir_all(path)?;
            }
            _ => return Ok(None)
        }
        attributes::give(path, &wanted, owned).map(Some)
    }
}

/// Puts back the modes, owners, groups, capabilities and labels of the files
/// of `manifest`, and its links and directories. Changes system files for a
/// system-scope package, so it runs as root then.
///
/// A file that is no damage ([`FileStatus::is_damage`], as `zoi package
/// verify` has it) is left alone: a configuration file keeps the content,
/// mode and owner it has now, and stays the link somebody made of it. Only
/// what the install could not give it is given.
///
/// # Errors
///
/// Returns an error if the files of the package cannot be found, or its
/// manifest cannot be written.
pub fn restore(manifest: &InstallManifest) -> Result<Restored> {
    let _umask = zoi_core::umask::SystemUmask::for_scope(manifest.scope);
    let mut done = Restored::default();
    let installed = Installed::of(manifest)?;
    let mut fixed: Vec<PathBuf> = Vec::new();
    // The install failed to give these what they should have, so nobody chose
    // what they have now.
    let is_unset = |tracked: &str| {
        installed.given().is_some_and(|given| {
            given.unset.iter().any(|unset| unset == tracked)
        })
    };
    for tracked in installed.paths() {
        let path = installed.on_disk(tracked)?;
        let file = installed.check(tracked, true)?;
        let shown = tracked.replace("${usrroot}", "");
        let never_given = matches!(
            file.status,
            VerifyStatus::Attributes | VerifyStatus::Modified
        ) && is_unset(tracked);
        if file.is_damage() || never_given {
            let modified = file.status == VerifyStatus::Modified;
            let attributes_differ = !modified || file.details.len() > 1;
            if attributes_differ {
                match installed.put_back(&file, &path) {
                    Ok(Some(failed)) if failed.is_empty() => {
                        done.restored.push((shown.clone(), wrong(&file)));
                        fixed.push(path.clone());
                    }
                    Ok(Some(failed)) => {
                        done.failed.push((shown.clone(), failed.join("; ")));
                    }
                    Ok(None) => {
                        done.damaged.push((shown.clone(), wrong(&file)));
                    }
                    Err(e) => {
                        done.failed.push((shown.clone(), format!("{e:#}")));
                    }
                }
            }
            if modified && file.is_damage() {
                done.damaged.push((shown, "content differs".to_string()));
            }
        }
        if manifest.scope == Scope::System
            && !tracked.starts_with("${pkgstore}")
        {
            selinux::label(&path);
        }
    }
    if manifest.scope == Scope::System {
        let store = installed.on_disk("${pkgstore}")?;
        selinux::label_store(&store, &store);
    }
    forget_unset(manifest, &installed, &fixed)?;
    Ok(done)
}

/// Takes the files that are `fixed` out of those that were not given what
/// they should have when `manifest` was installed.
///
/// # Errors
///
/// Returns an error if the manifest cannot be written.
fn forget_unset(
    manifest: &InstallManifest,
    installed: &Installed<'_>,
    fixed: &[PathBuf]
) -> Result<()> {
    let mut manifest = manifest.clone();
    let Some(given) = &mut manifest.attributes else {
        return Ok(());
    };
    let before = given.unset.len();
    given.unset.retain(|tracked| {
        !installed
            .on_disk(tracked)
            .is_ok_and(|path| fixed.contains(&path))
    });
    if given.unset.len() != before {
        zoi_resolver::local::write_manifest(&manifest)?;
    }
    Ok(())
}
