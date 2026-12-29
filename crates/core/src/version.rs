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

    /// Reads a full version as [`file_version`] writes it.
    #[must_use]
    pub fn parse(full: &'a str) -> Self {
        let (epoch, rest) = split_epoch(full);
        let (version, revision) = split_revision(rest);
        Self::new(epoch, version, revision.unwrap_or("1"))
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

/// The full version used in file names, URLs and store directories:
/// `version-revision`, with an `epoch_` prefix only when the epoch is above
/// 0 (`1_2.0-1`). Not `epoch:`, which clashes with the `manager:package`
/// syntax and with Windows file names. The revision is always included, so
/// every build of a package has its own name.
pub fn file_version(epoch: u32, version: &str, revision: &str) -> String {
    // An empty revision is the default, `1`, as when a recipe sets none.
    let revision = if revision.is_empty() { "1" } else { revision };
    if epoch > 0 {
        format!("{epoch}_{version}-{revision}")
    } else {
        format!("{version}-{revision}")
    }
}

/// The full version as shown to people: the revision only when it is not
/// `1`, the epoch only when it is above 0.
pub fn display_version(epoch: u32, version: &str, revision: &str) -> String {
    let base = if revision == "1" || revision.is_empty() {
        version.to_string()
    } else {
        format!("{version}-{revision}")
    };
    if epoch > 0 {
        format!("{epoch}_{base}")
    } else {
        base
    }
}

/// Splits a trailing `-<revision>` (an integer) off `s`, reading from the
/// right because versions may contain `-` themselves. Returns `s` unchanged
/// and no revision when it does not end in `-<digits>`.
pub fn split_revision(s: &str) -> (&str, Option<&str>) {
    match s.rsplit_once('-') {
        Some((version, revision))
            if !version.is_empty()
                && !revision.is_empty()
                && revision.bytes().all(|c| c.is_ascii_digit()) =>
        {
            (version, Some(revision))
        }
        _ => (s, None)
    }
}

/// Splits a leading `epoch_` off a file version. An epoch is a small
/// integer (at most three digits), so a version that starts with a date
/// (`20260512_3.1`, libedit) keeps it.
pub fn split_epoch(s: &str) -> (u32, &str) {
    if let Some((epoch, rest)) = s.split_once('_')
        && (1..=3).contains(&epoch.len())
        && epoch.bytes().all(|c| c.is_ascii_digit())
        && let Ok(epoch) = epoch.parse::<u32>()
        && !rest.is_empty()
    {
        return (epoch, rest);
    }
    (0, s)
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

/// The segments [`vercmp`] compares, as one string: two versions are equal
/// to [`vercmp`] exactly when their canonical forms are equal (`1.02` and
/// `1.2`, `1_0` and `1.0`). Used to hash versions consistently with that
/// ordering.
#[must_use]
pub fn canonical(version: &str) -> String {
    let mut out = String::new();
    let mut rest = version.as_bytes();
    loop {
        rest = skip_separators(rest);
        let Some(first) = rest.first() else {
            return out;
        };
        if *first == b'~' {
            out.push('~');
            rest = rest.get(1..).unwrap_or_default();
            continue;
        }
        let numeric = first.is_ascii_digit();
        let (segment, tail) = take_segment(rest, numeric);
        let segment = String::from_utf8_lossy(segment);
        if numeric {
            let trimmed = segment.trim_start_matches('0');
            out.push('#');
            out.push_str(if trimmed.is_empty() { "0" } else { trimmed });
        } else {
            out.push('/');
            out.push_str(&segment);
        }
        rest = tail;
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

/// How the build `installed` orders against `bound`, a version in an
/// advisory's range (`[epoch_]version[-revision]`).
///
/// A bound without a revision names an upstream version, so it equals every
/// build of that version (`<9.9p2` is fixed by any build of 9.9p2). A bound
/// that is the installed version plus `-<revision>` also compares revisions
/// (`<9.9p2-2`: fixed by the second build).
fn cmp_to_bound(installed: FullVersion<'_>, bound: &str) -> Ordering {
    let (epoch, bound) = split_epoch(bound);
    installed.epoch.cmp(&epoch).then_with(|| {
        if bound == installed.version {
            return Ordering::Equal;
        }
        if let Some(revision) = bound
            .strip_prefix(installed.version)
            .and_then(|rest| rest.strip_prefix('-'))
            .filter(|rest| {
                !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_digit())
            })
        {
            let installed_revision = if installed.revision.is_empty() {
                "1"
            } else {
                installed.revision
            };
            return vercmp(installed_revision, revision);
        }
        // Another version: the bound's revision says nothing about it, and
        // must not be read as one more part of the bound's version. Only
        // when the installed version has a `-` itself may the bound's last
        // part belong to the version (`2026-12-07`).
        let version = if installed.version.contains('-') {
            bound
        } else {
            split_revision(bound).0
        };
        vercmp(installed.version, version)
    })
}

/// Whether the build `installed` is in `range`, a security advisory's
/// affected range: comparisons (`<`, `<=`, `>`, `>=`, `=`, `!=`; a bare
/// version means `=`) joined by `,` or spaces, alternatives by `||`, and `*`
/// for every version. Versions compare like [`vercmp`], so `9.9p2`,
/// `2026-12-07` or `1_2.0` (epoch 1) work, unlike semver ranges.
///
/// Ranges that use semver's `^` or `~` operators (starting a comparison;
/// `1.0~rc1` is a version) are matched as semver when the version is semver.
/// `None` when the range cannot be read.
#[must_use]
pub fn version_in_range(
    range: &str,
    installed: FullVersion<'_>
) -> Option<bool> {
    let range = range.trim();
    if range.is_empty() {
        return None;
    }
    // `^` and `~` as operators (starting a comparison); inside a version a
    // `~` is the pre-release marker `vercmp` reads (`1.0~rc1`).
    let semver_operators = range
        .split(|c: char| c == ',' || c == '|' || c.is_whitespace())
        .any(|token| token.starts_with('^') || token.starts_with('~'));
    if semver_operators {
        let req = semver::VersionReq::parse(range).ok()?;
        let version = semver::Version::parse(installed.version).ok()?;
        return Some(req.matches(&version));
    }
    // `< 1.2` as `<1.2`, so splitting on spaces keeps each comparison whole.
    let mut range = range.to_string();
    for op in ["<=", ">=", "==", "!=", "<", ">", "="] {
        let spaced = format!("{op} ");
        while range.contains(&spaced) {
            range = range.replace(&spaced, op);
        }
    }
    let mut any = false;
    for alternative in range.split("||") {
        let mut all = true;
        let mut seen = false;
        for comparator in alternative
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|c| !c.is_empty())
        {
            seen = true;
            if comparator == "*" {
                continue;
            }
            let (op, bound) = ["<=", ">=", "==", "!=", "<", ">", "="]
                .iter()
                .find_map(|op| comparator.strip_prefix(op).map(|b| (*op, b)))
                .unwrap_or(("=", comparator));
            if bound.is_empty() {
                return None;
            }
            let order = cmp_to_bound(installed, bound);
            let holds = match op {
                "<" => order == Ordering::Less,
                "<=" => order != Ordering::Greater,
                ">" => order == Ordering::Greater,
                ">=" => order != Ordering::Less,
                "!=" => order != Ordering::Equal,
                _ => order == Ordering::Equal
            };
            all &= holds;
        }
        if !seen {
            return None;
        }
        any |= all;
    }
    Some(any)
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
        for (a, b) in [("1.0", "1_0"), ("01.2", "1.2"), ("1.0a", "1.0.a")] {
            assert_eq!(canonical(a), canonical(b), "{a} = {b}");
        }
        for (a, b) in [("1.0", "1.0.0"), ("1.0~rc1", "1.0rc1"), ("12", "1.2")] {
            assert_ne!(canonical(a), canonical(b), "{a} != {b}");
        }
    }

    #[test]
    fn file_and_display_versions() {
        assert_eq!(file_version(0, "1.29.26", "1"), "1.29.26-1");
        assert_eq!(file_version(1, "1.29.26", "2"), "1_1.29.26-2");
        assert_eq!(file_version(0, "1.0", ""), "1.0-1");
        assert_eq!(display_version(0, "1.29.26", "1"), "1.29.26");
        assert_eq!(display_version(0, "1.29.26", "2"), "1.29.26-2");
        assert_eq!(display_version(2, "1.0", "1"), "2_1.0");
    }

    #[test]
    fn revision_and_epoch_split_from_the_ends() {
        assert_eq!(split_revision("1.29.26-2"), ("1.29.26", Some("2")));
        assert_eq!(
            split_revision("2026.12.03-1-3"),
            ("2026.12.03-1", Some("3"))
        );
        assert_eq!(split_revision("1.0-rc1"), ("1.0-rc1", None));
        assert_eq!(split_revision("1.29.26"), ("1.29.26", None));
        assert_eq!(split_revision("-2"), ("-2", None));
        assert_eq!(split_epoch("1_1.29.26-2"), (1, "1.29.26-2"));
        assert_eq!(split_epoch("1.29.26-2"), (0, "1.29.26-2"));
        assert_eq!(split_epoch("abc_1.0"), (0, "abc_1.0"));
        assert_eq!(split_epoch("20260512_3.1-1"), (0, "20260512_3.1-1"));
        assert_eq!(split_epoch("100_2.0-1"), (100, "2.0-1"));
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

    /// Advisory ranges on versions semver cannot read.
    #[test]
    fn advisory_ranges_match_distribution_versions() {
        let build = |epoch, version, revision| {
            FullVersion::new(epoch, version, revision)
        };
        let cases = [
            // Fixed in 9.9p2 (any build), OpenSSH-style versions.
            ("<9.9p2", build(0, "9.9p1", "3"), true),
            ("<9.9p2", build(0, "9.9p2", "1"), false),
            ("<=9.9p2", build(0, "9.9p2", "4"), true),
            // Fixed in the second build of 9.9p2.
            ("<9.9p2-2", build(0, "9.9p2", "1"), true),
            ("<9.9p2-2", build(0, "9.9p2", "2"), false),
            // The revision of a bound is no part of its version.
            ("<1.2-3", build(0, "1.2.1", "1"), false),
            (">=1.2-3", build(0, "1.2.1", "1"), true),
            // Two-part, date and letter versions.
            (">=2.40, <2.44", build(0, "2.43", "1"), true),
            (">=2.40, <2.44", build(0, "2.44", "1"), false),
            ("<2026-12-07", build(0, "2026-11-30", "1"), true),
            ("<2026-12-07", build(0, "2026-12-07", "1"), false),
            ("<2026f", build(0, "2026e", "1"), true),
            // Epochs order first.
            ("<1_2.0", build(0, "9.9", "1"), true),
            ("<1_2.0", build(1, "2.0", "1"), false),
            // Alternatives, exact versions, everything, spacing.
            ("<1.0 || >=2.0, <2.3", build(0, "2.1", "1"), true),
            ("<1.0 || >=2.0, <2.3", build(0, "1.5", "1"), false),
            ("=1.4", build(0, "1.4", "7"), true),
            ("1.4", build(0, "1.5", "1"), false),
            ("!=1.4", build(0, "1.5", "1"), true),
            ("*", build(0, "0.1", "1"), true),
            (">= 1.0.0, < 1.1.0", build(0, "1.0.5", "1"), true),
            // Semver's own operators still work for semver versions.
            ("^1.2", build(0, "1.4.0", "1"), true),
            ("~1.2", build(0, "1.3.0", "1"), false),
            // A `~` inside a version is a pre-release, not semver's operator.
            ("<1.0~rc2", build(0, "1.0~rc1", "1"), true),
            ("<1.0~rc2", build(0, "1.0", "1"), false)
        ];
        for (range, installed, expected) in cases {
            assert_eq!(
                version_in_range(range, installed),
                Some(expected),
                "{range} against {installed:?}"
            );
        }
        // Unreadable ranges are reported as such, not as a match.
        for range in ["", "<", ">=1.0, <", "^1.2"] {
            let installed = build(0, "9.9p2", "1");
            assert_eq!(version_in_range(range, installed), None, "{range}");
        }
    }
}
