//! Where the delta of a package archive is, and who can apply it.
//!
//! The delta that makes an archive from the build before is a bundle as
//! [`zbsdiff`] defines it, beside the archive and with the same files next to
//! it. `zoi_package` has what is in it.
//!
//! [`zbsdiff`]: https://crates.io/crates/zbsdiff

/// The name or address of the delta that makes the archive at `archive`, also
/// for the files next to it (`.zpa.sig`). `None` if there is no `.zpa` in it.
#[must_use]
pub fn beside(archive: &str) -> Option<String> {
    let (before, after) = archive.rsplit_once(".zpa")?;
    Some(format!("{before}.zbundle{after}"))
}

/// Whether this Zoi makes the same files as a delta was made for, when they
/// have to be compressed again with the version `zstd` of zstd (`None`: with
/// none).
#[must_use]
pub fn can_apply(zstd: Option<u32>) -> bool {
    zstd.is_none_or(|version| version == zbsdiff::bundle::zstd_version())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_zstd_will_do() {
        let own = zbsdiff::bundle::zstd_version();
        assert!(can_apply(None));
        assert!(can_apply(Some(own)));
        assert!(!can_apply(Some(own + 1)));
    }

    #[test]
    fn a_delta_is_beside_its_archive() {
        assert_eq!(
            beside("https://x/a.zpa/b-1-1.main.zpa.sig").as_deref(),
            Some("https://x/a.zpa/b-1-1.main.zbundle.sig")
        );
        assert_eq!(beside("https://x/b-1-1.zsa"), None);
    }
}
