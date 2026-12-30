//! The modes, owners and capabilities of installed files: giving them, and
//! telling whether a file still has them.

#[cfg(unix)]
use std::fs;
use std::path::Path;

use anyhow::Result;
#[cfg(unix)]
use colored::Colorize;
#[cfg(unix)]
use zoi_core::capabilities::FileCapabilities;
use zoi_core::types;
#[cfg(unix)]
use zoi_core::utils;

/// Says once that this Zoi does not run as root, so that the files belong to
/// its user and not to those the packages name. That is so in a root
/// directory of the user's own.
#[cfg(unix)]
fn tell_not_root() {
    /// Whether it was said.
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        eprintln!(
            "{} Not running as root: the installed files belong to you, not \
             to the users the packages name, and have no capabilities.",
            "::".bold().yellow()
        );
    });
}

/// The mode to give a file meant to have `mode`, after changing its owner
/// `failed` or not. Then a set-user-ID program written by root would run as
/// root instead of as its owner: it loses the bit.
#[cfg(unix)]
fn mode_for_owner(mode: u32, failed: bool) -> u32 {
    /// The set-user-ID and set-group-ID bits.
    const SET_ID: u32 = 0o6000;
    if failed { mode & !SET_ID } else { mode }
}

/// Gives the file or directory at `path` what `attributes` say, in the
/// system that is installed into. What cannot be done is returned, and the
/// rest is done: a program without its capabilities still starts.
///
/// Without root the owner is the user, as for every other file, and there are
/// no capabilities: that is said once and is no failure.
///
/// # Errors
///
/// Returns an error if the mode cannot be changed.
#[cfg(unix)]
pub(crate) fn apply(
    path: &Path,
    attributes: &types::FileAttributes
) -> Result<Vec<String>> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut failed = Vec::new();
    let root = utils::is_effective_root();
    let named = attributes.owner.is_some() || attributes.group.is_some();
    if !root && (named || attributes.capabilities.is_some()) {
        tell_not_root();
    }
    // Ownership first: changing it clears setuid/setgid.
    let name = |name: &Option<String>| {
        name.clone().unwrap_or_else(|| "root".to_string())
    };
    if root
        && let Err(e) = utils::set_path_owner(
            path,
            &name(&attributes.owner),
            &name(&attributes.group)
        )
    {
        failed.push(format!("{e:#}"));
    }
    if let Some(mode) = attributes.mode {
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(mode_for_owner(
                mode,
                !failed.is_empty()
            ))
        )?;
    }
    // Last: a change of owner takes them away. Not to a program whose
    // group is missing, which is what keeps others from starting it.
    if root
        && failed.is_empty()
        && let Some(capabilities) = &attributes.capabilities
        && let Err(e) = capabilities
            .parse::<FileCapabilities>()
            .and_then(|capabilities| Ok(capabilities.set_on(path)?))
    {
        failed.push(format!("no capabilities ({capabilities}): {e}"));
    }
    Ok(failed)
}

/// Windows has none of them.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps, reason = "the other one can fail")]
pub(crate) fn apply(
    _path: &Path,
    _attributes: &types::FileAttributes
) -> Result<Vec<String>> {
    Ok(Vec::new())
}

/// [`apply`], or only the mode when the files are not `owned` by those the
/// package names: whoever has them keeps them.
///
/// # Errors
///
/// Returns an error if the mode cannot be changed.
pub(crate) fn give(
    path: &Path,
    attributes: &types::FileAttributes,
    owned: bool
) -> Result<Vec<String>> {
    if owned {
        return apply(path, attributes);
    }
    #[cfg(unix)]
    if let Some(mode) = attributes.mode {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(Vec::new())
}

/// How the file or directory at `path` differs from `wanted`, in words. The
/// owners only count when they were `owned`: given by root.
#[cfg(unix)]
pub(crate) fn differences(
    path: &Path,
    wanted: &types::FileAttributes,
    owned: bool
) -> Vec<String> {
    use std::os::unix::fs::MetadataExt as _;

    let mut found = Vec::new();
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) => return vec![e.to_string()]
    };
    if let Some(mode) = wanted.mode
        && meta.mode() & 0o7777 != mode
    {
        found.push(format!(
            "mode is {:04o}, not {mode:04o}",
            meta.mode() & 0o7777
        ));
    }
    if !owned {
        return found;
    }
    let name = |name: &Option<String>| {
        name.clone().unwrap_or_else(|| "root".to_string())
    };
    let (user, group) = (name(&wanted.owner), name(&wanted.group));
    if zoi_core::accounts::user_id(&user).ok() != Some(meta.uid()) {
        found.push(format!(
            "owner is {}, not {user}",
            zoi_core::accounts::user_name(meta.uid())
        ));
    }
    if zoi_core::accounts::group_id(&group).ok() != Some(meta.gid()) {
        found.push(format!(
            "group is {}, not {group}",
            zoi_core::accounts::group_name(meta.gid())
        ));
    }
    let expected = wanted
        .capabilities
        .as_ref()
        .and_then(|text| text.parse::<FileCapabilities>().ok());
    let there = FileCapabilities::of(path);
    if there != expected {
        let word = |capabilities: Option<FileCapabilities>| {
            capabilities.map_or_else(
                || "none".to_string(),
                |capabilities| capabilities.to_string()
            )
        };
        found.push(format!(
            "capabilities are {}, not {}",
            word(there),
            word(expected)
        ));
    }
    found
}

/// Windows has none of them.
#[cfg(not(unix))]
pub(crate) fn differences(
    _path: &Path,
    _wanted: &types::FileAttributes,
    _owned: bool
) -> Vec<String> {
    Vec::new()
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn set_id_bits_need_the_right_owner() {
        assert_eq!(mode_for_owner(0o4755, false), 0o4755);
        assert_eq!(mode_for_owner(0o4755, true), 0o755);
        assert_eq!(mode_for_owner(0o2750, true), 0o750);
        assert_eq!(mode_for_owner(0o1777, true), 0o1777);
    }

    #[test]
    fn a_missing_group_leaves_no_set_id_program() {
        if !utils::is_effective_root() {
            return; // Only root gives files away.
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("firejail");
        fs::write(&path, "x").expect("write");
        let wanted = types::FileAttributes {
            mode: Some(0o4750),
            group: Some("no-such-group-here".to_string()),
            capabilities: Some("cap_net_raw=ep".to_string()),
            ..types::FileAttributes::default()
        };
        let failed = apply(&path, &wanted).expect("applied");
        assert_eq!(failed.len(), 1, "{failed:?}");
        let mode = fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o7777, 0o750);
        assert_eq!(FileCapabilities::of(&path), None);
        // The mode and the capabilities.
        let differences = differences(&path, &wanted, true);
        assert_eq!(differences.len(), 3, "{differences:?}");
    }

    #[test]
    fn a_changed_mode_is_told() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("file");
        fs::write(&path, "x").expect("write");
        let mode = |mode| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .expect("chmod");
        };
        let plain = types::FileAttributes::plain();
        mode(0o644);
        assert_eq!(differences(&path, &plain, false), Vec::<String>::new());
        mode(0o4755);
        assert_eq!(
            differences(&path, &plain, false),
            ["mode is 4755, not 0644"]
        );
    }
}
