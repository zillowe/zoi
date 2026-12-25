//! The files an install may overwrite although they are not its own
//! (`--overwrite`).

use std::path::Path;
use std::sync::{PoisonError, RwLock};

use anyhow::{Result, anyhow};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// The patterns of this run, as given and compiled.
static ALLOWED: RwLock<Option<(Vec<String>, GlobSet)>> = RwLock::new(None);

/// Sets the patterns of the files that may be overwritten. They replace the
/// ones set before.
///
/// A pattern is matched against the whole path, below the root Zoi installs
/// into; its leading `/` may be left out, and `*` also matches `/`.
///
/// # Errors
///
/// Returns an error if a pattern is not a valid glob.
pub fn set_patterns(patterns: &[String]) -> Result<()> {
    let mut globs = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern.trim_start_matches('/'))
            .literal_separator(false)
            .build()
            .map_err(|e| anyhow!("--overwrite '{pattern}': {e}"))?;
        globs.add(glob);
    }
    let globs = globs.build()?;
    *ALLOWED.write().unwrap_or_else(PoisonError::into_inner) =
        (!patterns.is_empty()).then(|| (patterns.to_vec(), globs));
    Ok(())
}

/// The patterns set with [`set_patterns`], to hand them to another Zoi.
#[must_use]
pub fn patterns() -> Vec<String> {
    ALLOWED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|(patterns, _)| patterns.clone())
        .unwrap_or_default()
}

/// Whether the file at `path` may be overwritten.
#[must_use]
pub fn allows(path: &Path) -> bool {
    let allowed = ALLOWED.read().unwrap_or_else(PoisonError::into_inner);
    let Some((_, globs)) = allowed.as_ref() else {
        return false;
    };
    let root = crate::sysroot::get_sysroot();
    let inside = root
        .as_deref()
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    let inside = crate::utils::with_forward_slashes(&inside.to_string_lossy());
    globs.is_match(inside.trim_start_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, as the patterns are for the whole process.
    #[test]
    fn only_what_a_pattern_names_may_be_overwritten() {
        let set = |patterns: &[&str]| {
            let patterns: Vec<String> =
                patterns.iter().map(ToString::to_string).collect();
            set_patterns(&patterns)
        };
        let file = Path::new("/usr/share/man/man1/man.1");
        assert!(!allows(file));

        set(&["/usr/share/man/*", "etc/foo"]).expect("valid");
        assert!(allows(file), "`*` matches directories too");
        assert!(allows(Path::new("/etc/foo")));
        assert!(!allows(Path::new("/etc/foo.d/bar")));
        assert!(!allows(Path::new("/usr/bin/man")));

        set(&["usr/[bin"]).expect_err("not a glob");
        assert_eq!(patterns().len(), 2, "the valid ones stay");

        set(&["*"]).expect("valid");
        assert!(allows(Path::new("/usr/bin/man")));

        set(&[]).expect("valid");
        assert!(!allows(file));
        assert_eq!(patterns(), [] as [std::string::String; 0]);
    }
}
