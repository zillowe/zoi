//! Which projects the shell hook may activate, and which may add their own
//! registries.
//!
//! The hook runs at every prompt, without the user asking for anything, so
//! entering a freshly cloned repository must not be enough to change the
//! shell: a project's variables (`LD_PRELOAD`, `PROMPT_COMMAND`) and its
//! `bin` directory can both run code. A project is approved with
//! `zoi env allow`, which records its directory and the content of its
//! `zoi.lua` in the user's state directory; an edited `zoi.lua` has to be
//! approved again, unless Zoi made the edit (see [`replace_manifest`]).
//! `zoi.lua` cannot load other files, so its content is all
//! there is to record, next to that of the project's
//! `.zoi/pkgs/config.yaml`. The records themselves are in
//! [`zoi_core::project_trust`], which package resolution asks too.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
pub use zoi_core::project_trust::is_approved;
use zoi_core::project_trust::{
    Approved, approvals_path as store_path, approve_config, config_key,
    lock_store, project_key, read_store, write_store
};

/// The hash of the project's `zoi.lua`.
///
/// # Errors
///
/// Returns an error if the file cannot be read.
fn manifest_hash(root: &Path) -> Result<String> {
    let path = root.join("zoi.lua");
    let content = fs::read(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(crate::lockfile::hash_bytes(&content))
}

/// Approves the project at `root` with its `zoi.lua` and its
/// `.zoi/pkgs/config.yaml` as they are now.
///
/// # Errors
///
/// Returns an error if the project cannot be read or the approval cannot be
/// saved.
pub fn approve(root: &Path) -> Result<()> {
    let path = store_path()?;
    let _lock = lock_store(&path)?;
    let mut approved: Approved = read_store(&path)?;
    approved.insert(project_key(root)?, manifest_hash(root)?);
    approve_config(&mut approved, root)?;
    write_store(&path, &approved)
}

/// Takes the approval of the project at `root` back. Returns whether it was
/// approved.
///
/// # Errors
///
/// Returns an error if the approvals cannot be read or saved.
pub fn revoke(root: &Path) -> Result<bool> {
    let path = store_path()?;
    let _lock = lock_store(&path)?;
    let mut approved: Approved = read_store(&path)?;
    let key = project_key(root)?;
    approved.remove(&config_key(&key));
    if approved.remove(&key).is_none() {
        return Ok(false);
    }
    write_store(&path, &approved)?;
    Ok(true)
}

/// Replaces the content `before` of the `zoi.lua` at `manifest` by `after`,
/// which Zoi made from it. A project that was approved with exactly
/// `before` stays approved, now with `after`; any other stays as it is.
///
/// # Errors
///
/// Returns an error if the file no longer holds `before`, and leaves it
/// alone then, or if it cannot be written.
pub fn replace_manifest(
    manifest: &Path,
    before: &[u8],
    after: &str
) -> Result<()> {
    replace_in(&store_path()?, manifest, before, after)
}

/// [`replace_manifest`] with the approvals kept in `store`.
///
/// # Errors
///
/// As for [`replace_manifest`].
fn replace_in(
    store: &Path,
    manifest: &Path,
    before: &[u8],
    after: &str
) -> Result<()> {
    let _lock = lock_store(store)?;
    // Damaged approvals approve nothing, but do not stop the edit.
    let mut approved = read_store(store).unwrap_or_else(|e| {
        eprintln!("Warning: {e:#}");
        Approved::new()
    });
    let root = manifest
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let key = project_key(root).ok().filter(|key| {
        approved
            .get(key)
            .is_some_and(|hash| *hash == crate::lockfile::hash_bytes(before))
    });

    if fs::read(manifest)? != before {
        return Err(anyhow!(
            "{} was changed by another program at the same time and was left \
             as it is",
            manifest.display()
        ));
    }
    zoi_core::atomic::write(manifest, after, 0o644)?;

    if let Some(key) = key {
        // The hash of what Zoi wrote, not of what the file holds by now.
        approved.insert(key, crate::lockfile::hash_bytes(after.as_bytes()));
        if let Err(e) = write_store(store, &approved) {
            eprintln!(
                "Warning: the project has to be approved again with 'zoi env \
                 allow': {e:#}"
            );
        }
    }
    Ok(())
}

/// Keeping an approval through an edit.
#[cfg(test)]
mod tests {
    use super::*;

    /// The recorded hash of the project at `root`.
    fn recorded(store: &Path, root: &Path) -> Option<String> {
        let key = project_key(root).expect("key");
        read_store::<Approved>(store).expect("store").remove(&key)
    }

    /// A change made between Zoi's reading and writing is neither lost nor
    /// approved.
    #[test]
    fn a_change_in_between_is_kept_and_not_approved() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = tmp.path().join("state/approved.json");
        let manifest = tmp.path().join("zoi.lua");
        let hash = crate::lockfile::hash_bytes(b"before");
        let key = project_key(tmp.path()).expect("key");
        write_store(&store, &Approved::from([(key, hash.clone())]))
            .expect("store");

        fs::write(&manifest, "theirs").expect("write");
        replace_in(&store, &manifest, b"before", "after")
            .expect_err("the file changed");
        assert_eq!(fs::read(&manifest).expect("read"), b"theirs");
        assert_eq!(recorded(&store, tmp.path()), Some(hash));

        fs::write(&manifest, "before").expect("write");
        replace_in(&store, &manifest, b"before", "after").expect("edit");
        assert_eq!(
            recorded(&store, tmp.path()),
            Some(crate::lockfile::hash_bytes(b"after"))
        );
    }
}
