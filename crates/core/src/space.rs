//! Full disks: telling them from other errors, and asking for room before
//! something is written.

use std::path::{Path, PathBuf};

use anyhow::anyhow;

use crate::progress::Code;
use crate::utils;

/// With less than this left, a disk counts as full: what writes at the same
/// time can use it up at any moment.
pub const RESERVE: u64 = 16 * 1024 * 1024;

/// Whether `text` says that a disk is full. libgit2 and `SQLite` only say so
/// in their messages.
#[must_use]
pub fn says_full(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "no space left on device",
        "database or disk is full",
        "disk quota exceeded"
    ]
    .iter()
    .any(|full| text.contains(full))
}

/// Whether `error` comes from a full disk.
#[must_use]
pub fn is_full(error: &anyhow::Error) -> bool {
    Code::of(error) == Some(Code::NoSpace)
        || error.chain().any(|cause| says_full(&cause.to_string()))
}

/// The closest directory to `path` that exists.
fn existing(path: &Path) -> &Path {
    path.ancestors()
        .find(|dir| dir.exists())
        .unwrap_or_else(|| Path::new("/"))
}

/// Where the file system that `path` is or would be on is mounted.
#[must_use]
pub fn mount_point(path: &Path) -> PathBuf {
    let start = existing(path);
    let start =
        std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let device = |dir: &Path| dir.metadata().ok().map(|m| m.dev());
        let own = device(&start);
        start
            .ancestors()
            .take_while(|dir| device(dir) == own)
            .last()
            .unwrap_or(&start)
            .to_path_buf()
    }
    #[cfg(not(unix))]
    {
        start.ancestors().last().unwrap_or(&start).to_path_buf()
    }
}

/// Whether the disk `path` is or would be on is as good as full (see
/// [`RESERVE`]). Not when the system cannot tell.
#[must_use]
pub fn is_low(path: &Path) -> bool {
    utils::available_space(existing(path)).is_ok_and(|free| free < RESERVE)
}

/// `error`, which came up while writing to `path`: if the disk is full, one
/// that says so first and names it.
#[must_use]
pub fn explain(error: anyhow::Error, path: &Path) -> anyhow::Error {
    if !is_full(&error) {
        return error;
    }
    let place = mount_point(path);
    Code::NoSpace.mark(
        error.context(format!("There is no space left on {}", place.display()))
    )
}

/// Makes sure that `needed` bytes and some more can be written to `path`,
/// for `what`.
///
/// # Errors
///
/// Returns an error if they do not fit. It is not one when the system cannot
/// tell.
pub fn check(path: &Path, needed: u64, what: &str) -> anyhow::Result<()> {
    let needed = needed.saturating_add(RESERVE);
    let Ok(free) = utils::available_space(existing(path)) else {
        return Ok(());
    };
    if free >= needed {
        return Ok(());
    }
    Err(Code::NoSpace.mark(anyhow!(
        "There is not enough space left on {} {what}: {} are needed and {} \
         are free.",
        mount_point(path).display(),
        utils::format_bytes(needed),
        utils::format_bytes(free)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_is_told_from_other_errors() {
        let io = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(is_full(&anyhow::Error::from(io).context("copying x")));
        for text in [
            "could not write to 'x': No space left on device",
            "database or disk is full"
        ] {
            let error = explain(
                anyhow!("{text}").context("Registry 'r' does not verify"),
                &std::env::temp_dir()
            );
            assert_eq!(Code::of(&error), Some(Code::NoSpace));
            assert!(
                error.to_string().starts_with("There is no space left on /")
                    || cfg!(not(unix)),
                "{error}"
            );
        }
        let other = explain(anyhow!("not signed"), &std::env::temp_dir());
        assert_eq!(other.to_string(), "not signed");
        assert_eq!(Code::of(&other), None);
    }

    #[test]
    fn what_does_not_fit_is_refused_before_it_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inside = dir.path().join("not/there/yet");
        check(&inside, 0, "to test").expect("this machine has some space");
        let error = check(&inside, u64::MAX, "to test").expect_err("too much");
        assert_eq!(Code::of(&error), Some(Code::NoSpace));
        assert!(!is_low(&inside));
    }
}
