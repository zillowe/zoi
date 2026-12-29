//! `zoi sync --notice FILE`: says how many updates there are in a file that
//! `pam_motd` shows at login, and changes nothing else.
//!
//! `zoi-update-notice.timer` runs it once a day, for systems without a
//! desktop (Discover and GNOME Software notify by themselves).

use std::path::Path;

use anyhow::{Context, Result};
use zoi_core::pin;
use zoi_core::types::Scope;
use zoi_core::version::{FullVersion, is_newer};

use crate::pkg::{install, local, resolve};

/// The file the timer's service writes, gone after a restart.
pub const NOTICE_FILE: &str = "/run/motd.d/60-zoi-updates";

/// Writes to `file` how many updates the synced registries have for the
/// packages installed for the system, or removes it when there are none.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or the file
/// cannot be written.
pub fn write(file: &Path) -> Result<()> {
    let (updates, security) = count()?;
    let Some(text) = text(updates, security) else {
        return remove(file);
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(file, text)
        .with_context(|| format!("writing {}", file.display()))
}

/// Removes the notice, after an update of everything.
pub fn clear() {
    // An update by a user without root leaves it; the timer renews it.
    let _ = remove(Path::new(NOTICE_FILE));
}

/// Removes `file`, if it is there.
fn remove(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", file.display()))
        }
        _ => Ok(())
    }
}

/// What the notice says, or `None` with nothing to update.
fn text(updates: usize, security: usize) -> Option<String> {
    let available = match updates {
        0 => return None,
        1 => "1 update is available".to_string(),
        n => format!("{n} updates are available")
    };
    let fixes = match security {
        0 => String::new(),
        1 => ", 1 of them for a known security problem".to_string(),
        n => format!(", {n} of them for known security problems")
    };
    Some(format!(
        "\n  {available}{fixes}.\n  Install with: sudo zoi update --all\n\n"
    ))
}

/// How many packages installed for the system have an update that is not
/// held back by a pin, and how many of those fix an advisory.
fn count() -> Result<(usize, usize)> {
    let mut updates = 0;
    let mut security = 0;
    let mut published = zoi_db::LastPublished::default();
    for manifest in local::get_installed_manifests_in_scope(Scope::System)? {
        let sub = manifest
            .sub_package
            .as_ref()
            .map_or_else(String::new, |s| format!(":{s}"));
        let source = format!(
            "#{}@{}/{}{sub}",
            manifest.registry_handle, manifest.repo, manifest.name
        );
        let Ok((new, version, ..)) = resolve::resolve_package_and_version(
            &source,
            Some(manifest.scope),
            true,
            false
        ) else {
            continue;
        };
        let held = pin::lock_for_scope(&manifest.name, manifest.scope)
            .unwrap_or(None)
            .is_some_and(|lock| {
                lock.kind != pin::LockKind::Range
                    || !lock.allows(&version, |v, req| {
                        install::pubgrub::build_in_range(
                            v,
                            new.epoch,
                            Some(req)
                        )
                    })
            });
        let old_build = FullVersion::new(
            manifest.epoch,
            &manifest.version,
            &manifest.revision
        );
        let instead = published.instead_of_newest(
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            manifest.sub_package.as_deref()
        );
        let new_build = instead.as_deref().map_or_else(
            || FullVersion::new(new.epoch, &version, &new.revision),
            FullVersion::parse
        );
        if held || !is_newer(old_build, new_build) {
            continue;
        }
        updates += 1;
        let (before, after) = super::update::advisory_counts(
            &manifest.registry_handle,
            &manifest.name,
            manifest.sub_package.as_deref(),
            old_build,
            new_build
        )
        .unwrap_or((0, 0));
        if after < before {
            security += 1;
        }
    }
    Ok((updates, security))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_counts_updates_and_security_fixes() {
        assert_eq!(text(0, 0), None);
        let one = text(1, 0).expect("notice");
        assert!(one.contains("1 update is available.\n"), "{one}");
        let many = text(12, 2).expect("notice");
        assert!(
            many.contains(
                "12 updates are available, 2 of them for known security \
                 problems."
            ),
            "{many}"
        );
    }

    #[test]
    fn a_notice_that_is_not_there_is_removed_without_an_error() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("notice");
        remove(&file).expect("missing");
        std::fs::write(&file, "x").expect("write");
        remove(&file).expect("present");
        assert!(!file.exists());
    }
}
