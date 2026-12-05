//! Ordering of full package versions: `[epoch_]version-revision`.
//!
//! A package build is identified by its epoch, version and revision. Updates
//! must only move to a build that orders higher: the epoch first (it exists
//! to override a version scheme that went backwards), then the version, then
//! the revision. Versions in a registry are not always semver (`070224`,
//! `2026.11.28`, `2.57r`), so they are compared segment by segment, the way
//! RPM and pacman do.

use std::cmp::Ordering;

/// The parts of a package build that order it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullVersion<'a> {
    /// The epoch; higher always wins. 0 when the package sets none.
    pub epoch: u32,
    /// The upstream version.
    pub version: &'a str,
    /// The package revision (`"1"` for the first build of a version).
    pub revision: &'a str
}

impl<'a> FullVersion<'a> {
    /// Creates a full version from its parts.
    pub fn new(epoch: u32, version: &'a str, revision: &'a str) -> Self {
        Self {
            epoch,
            version,
            revision
        }
    }
}

impl Ord for FullVersion<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.epoch
            .cmp(&other.epoch)
            .then_with(|| vercmp(self.version, other.version))
            .then_with(|| vercmp(self.revision, other.revision))
    }
}

impl PartialOrd for FullVersion<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Whether `available` is a newer build than `installed`, so an update
/// should move to it. A registry that went back to an older build is not an
/// update.
pub fn is_newer(
    installed: FullVersion<'_>,
    available: FullVersion<'_>
) -> bool {
    available > installed
}

/// Compares two version strings segment by segment, like RPM's `rpmvercmp`.
///
/// Each string is split into runs of digits and runs of letters; anything
/// else separates segments. Numeric runs compare as numbers (leading zeros
/// ignored), letter runs compare as text, and a numeric run is newer than a
/// letter run. A `~` sorts before everything, even the end of the string, so
/// `1.0~rc1` is older than `1.0`. When one string runs out of segments first,
/// the longer one is newer (`1.0.1` > `1.0`).
pub fn vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let mut a = a.as_bytes();
    let mut b = b.as_bytes();
    loop {
        a = skip_separators(a);
        b = skip_separators(b);

        // Tilde: older than anything, including the end of the string.
        match (a.first() == Some(&b'~'), b.first() == Some(&b'~')) {
            (true, true) => {
                a = a.get(1..).unwrap_or_default();
                b = b.get(1..).unwrap_or_default();
                continue;
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {}
        }

        match (a.is_empty(), b.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {}
        }

        let a_numeric = a.first().is_some_and(u8::is_ascii_digit);
        let b_numeric = b.first().is_some_and(u8::is_ascii_digit);
        let (a_seg, a_rest) = take_segment(a, a_numeric);
        let (b_seg, b_rest) = take_segment(b, b_numeric);

        let order = match (a_numeric, b_numeric) {
            (true, true) => compare_numeric(a_seg, b_seg),
            (false, false) => a_seg.cmp(b_seg),
            // A number is newer than letters (`1.0` > `1.a`).
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less
        };
        if order != Ordering::Equal {
            return order;
        }
        a = a_rest;
        b = b_rest;
    }
}

/// Drops leading bytes that are neither alphanumeric nor `~`.
fn skip_separators(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|c| c.is_ascii_alphanumeric() || *c == b'~')
        .unwrap_or(s.len());
    s.get(start..).unwrap_or_default()
}

/// Splits off the leading run of digits (`numeric`) or of letters.
fn take_segment(s: &[u8], numeric: bool) -> (&[u8], &[u8]) {
    let end = s
        .iter()
        .position(|c| {
            if numeric {
                !c.is_ascii_digit()
            } else {
                !c.is_ascii_alphabetic()
            }
        })
        .unwrap_or(s.len());
    s.split_at(end)
}

/// Compares two runs of digits as numbers of any length.
fn compare_numeric(a: &[u8], b: &[u8]) -> Ordering {
    let trim = |s: &'_ [u8]| -> Vec<u8> {
        s.iter().copied().skip_while(|c| *c == b'0').collect()
    };
    let (a, b) = (trim(a), trim(b));
    a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_segment() {
        let less = [
            ("1.0", "1.0.1"),
            ("1.9", "1.10"),
            ("2.57", "2.60"),
            ("2.57r", "2.60"),
            ("1.0~rc1", "1.0"),
            ("1.0a", "1.0b"),
            ("1.a", "1.0"),
            ("070224", "070225"),
            ("2026.11.28", "2026.12.03"),
            ("1.29.9", "1.29.10"),
            ("1.29.39", "1.29.40")
        ];
        for (a, b) in less {
            assert_eq!(vercmp(a, b), Ordering::Less, "{a} < {b}");
            assert_eq!(vercmp(b, a), Ordering::Greater, "{b} > {a}");
        }
        assert_eq!(vercmp("1.0", "1.0"), Ordering::Equal);
        assert_eq!(vercmp("01.2", "1.2"), Ordering::Equal);
        assert_eq!(vercmp("1.0", "1_0"), Ordering::Equal);
    }

    #[test]
    fn epoch_then_version_then_revision() {
        let v = FullVersion::new;
        assert!(is_newer(v(0, "1.2", "1"), v(0, "1.2", "2")));
        assert!(is_newer(v(0, "1.2", "9"), v(0, "1.3", "1")));
        assert!(is_newer(v(0, "9.9", "9"), v(1, "1.0", "1")));
        assert!(is_newer(v(0, "1.2", "9"), v(0, "1.2", "10")));
        // A registry that went back is not an update.
        assert!(!is_newer(v(0, "1.2", "2"), v(0, "1.2", "1")));
        assert!(!is_newer(v(0, "1.3", "1"), v(0, "1.2", "5")));
        assert!(!is_newer(v(1, "1.0", "1"), v(0, "9.9", "1")));
        assert!(!is_newer(v(0, "1.2", "1"), v(0, "1.2", "1")));
    }
}
