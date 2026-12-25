//! The date of the sources a build is made from (`SOURCE_DATE_EPOCH`).
//!
//! Compilers and packaging tools write the current time into what they make,
//! unless this variable gives them another, so two builds of one recipe
//! would never be alike. It is exported to `build()`, `package()` and
//! `test()`, and no packaged file is recorded as newer.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use mlua::Lua;
use walkdir::WalkDir;

/// The variable, as <https://reproducible-builds.org> defines it: seconds
/// since the Unix epoch.
pub const VARIABLE: &str = "SOURCE_DATE_EPOCH";

/// The file in a source bundle that holds the date of its sources. The files
/// themselves no longer tell it once they are unpacked and copied.
pub const BUNDLE_FILE: &str = ".zoi-source-date";

/// The key under which the pooled `manifest.json` records the date, so that
/// a build can be repeated with it.
pub const MANIFEST_KEY: &str = "source_date_epoch";

/// 2 January 1980: ZIP files cannot hold earlier dates, and tools that write
/// them fail. Some archives have all their files dated 1970.
const EARLIEST: u64 = 315_619_200;

/// Seconds since the Unix epoch at `time`, 0 for a time before it.
fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The date the user set in Zoi's own environment, which every other one
/// gives way to.
///
/// # Errors
///
/// Returns an error if the variable is not a number of seconds.
pub fn from_environment() -> Result<Option<u64>> {
    let Some(value) = std::env::var_os(VARIABLE) else {
        return Ok(None);
    };
    let value = value.to_string_lossy();
    if value.is_empty() {
        return Ok(None);
    }
    value.parse().map(Some).map_err(|_| {
        anyhow!(
            "{VARIABLE} must be a number of seconds since 1 January 1970, not \
             '{value}'"
        )
    })
}

/// The date of the sources in `dir`, prepared since `started`: that of the
/// newest file that is older than that. Files of a release archive keep
/// their dates when unpacked, while downloaded, cloned and patched ones have
/// the current time. Without an older file it is `started`.
#[must_use]
pub fn of_tree(dir: &Path, started: SystemTime) -> u64 {
    let started = seconds(started);
    WalkDir::new(dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| fs::symlink_metadata(entry.path()).ok())
        .filter_map(|meta| meta.modified().ok())
        .map(seconds)
        // A file system's clock may be slightly behind.
        .filter(|date| (EARLIEST..started.saturating_sub(1)).contains(date))
        .max()
        .unwrap_or(started)
}

/// The date of a build at `started` from the source bundle unpacked in
/// `dir`: the user's, else the one the bundle records. In a bundle made
/// before Zoi 1.40.0 it is that of its newest file.
///
/// # Errors
///
/// See [`from_environment`].
pub fn of_bundle(dir: &Path, started: SystemTime) -> Result<u64> {
    if let Some(date) = from_environment()? {
        return Ok(date);
    }
    Ok(fs::read_to_string(dir.join(BUNDLE_FILE))
        .ok()
        .and_then(|date| date.trim().parse().ok())
        .unwrap_or_else(|| of_tree(dir, started)))
}

/// The date of a build in `dir` from `started` on, once `prepare()` has run:
/// the user's, else that of the sources.
///
/// # Errors
///
/// See [`from_environment`].
pub fn of_build(dir: &Path, started: SystemTime) -> Result<u64> {
    Ok(from_environment()?.unwrap_or_else(|| of_tree(dir, started)))
}

/// Exports `date` to the commands the recipe in `lua` runs from now on.
///
/// # Errors
///
/// Returns an error if the shell that runs them has ended unexpectedly.
pub fn export(lua: &Lua, date: u64) -> Result<()> {
    zoi_lua::api::system::set_build_variable(lua, VARIABLE, &date.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::time::Duration;

    use super::*;

    /// Creates `name` in `dir`, last changed at `date`.
    fn file(dir: &Path, name: &str, date: u64) {
        let file = File::create(dir.join(name)).expect("create");
        file.set_modified(UNIX_EPOCH + Duration::from_secs(date))
            .expect("set the time");
    }

    #[test]
    fn the_newest_file_older_than_the_build_gives_the_date() {
        let dir = tempfile::tempdir().expect("tempdir");
        let started = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(of_tree(dir.path(), started), 1_700_000_000);

        // From an archive without dates, and made by `prepare()`.
        file(dir.path(), "undated", 1);
        file(dir.path(), "patched", 1_700_000_005);
        assert_eq!(of_tree(dir.path(), started), 1_700_000_000);

        file(dir.path(), "old.c", 1_500_000_000);
        file(dir.path(), "new.c", 1_600_000_000);
        assert_eq!(of_tree(dir.path(), started), 1_600_000_000);
    }
}
