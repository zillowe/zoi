//! Finds the file of an older build that a new file most likely comes from.
//!
//! A path often has a version in it (`usr/lib/modules/7.3.10-parlex.4/...`,
//! `python3.14/...`, `libfoo.so.1.2.3`), so the same path is not enough.

use std::cmp::Reverse;
use std::collections::BTreeMap;

/// A file of a build: where it goes, its digest and its size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BuiltFile<'a> {
    /// Its destination, with `/` between the parts.
    pub(crate) dest: &'a str,
    /// The digest that names it in the pool.
    pub(crate) digest: &'a str,
    /// Its size in bytes.
    pub(crate) size: u64
}

/// How many files of the same kind are compared at most. A package with
/// thousands of numbered files would take very long otherwise.
const MAX_CANDIDATES: usize = 512;

/// `text` with every version number in it replaced by `#`: digits, and
/// further digits after a single `.`, `_`, `-`, `+` or `~`.
fn without_versions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        if !char.is_ascii_digit() {
            out.push(char);
            continue;
        }
        out.push('#');
        loop {
            while chars.next_if(char::is_ascii_digit).is_some() {}
            let mut ahead = chars.clone();
            let joined = ahead.next().is_some_and(|c| ".-_+~".contains(c))
                && ahead.next().is_some_and(|c| c.is_ascii_digit());
            if !joined {
                break;
            }
            chars.next();
        }
    }
    out
}

/// The file name of `dest`.
fn file_name(dest: &str) -> &str {
    dest.rsplit('/').next().unwrap_or(dest)
}

/// The files of an older build, by path, by path without versions and by file
/// name without versions.
pub(crate) struct Predecessors<'a> {
    /// By destination.
    exact: BTreeMap<&'a str, BuiltFile<'a>>,
    /// By destination without versions.
    paths: BTreeMap<String, Vec<BuiltFile<'a>>>,
    /// By file name without versions.
    names: BTreeMap<String, Vec<BuiltFile<'a>>>
}

impl<'a> Predecessors<'a> {
    /// Sorts the files of the older build.
    pub(crate) fn new(old: impl IntoIterator<Item = BuiltFile<'a>>) -> Self {
        let mut found = Predecessors {
            exact: BTreeMap::new(),
            paths: BTreeMap::new(),
            names: BTreeMap::new()
        };
        for file in old {
            // Nothing can be made of an empty file.
            if file.size == 0 {
                continue;
            }
            found.exact.insert(file.dest, file);
            found
                .paths
                .entry(without_versions(file.dest))
                .or_default()
                .push(file);
            found
                .names
                .entry(without_versions(file_name(file.dest)))
                .or_default()
                .push(file);
        }
        found
    }

    /// The digest of the file that `new` most likely comes from: the one with
    /// the same path, or the same path but for versions, or the same name but
    /// for versions. Of several, the one with the very same name, then the
    /// most equal directories, then the closest size.
    pub(crate) fn of(&self, new: BuiltFile<'_>) -> Option<&'a str> {
        if let Some(file) = self.exact.get(new.dest) {
            return Some(file.digest);
        }
        let path = without_versions(new.dest);
        let name = without_versions(file_name(new.dest));
        let candidates =
            self.paths.get(&path).or_else(|| self.names.get(&name))?;
        candidates
            .iter()
            .take(MAX_CANDIDATES)
            .max_by_key(|old| {
                let directories = old
                    .dest
                    .rsplit('/')
                    .zip(new.dest.rsplit('/'))
                    .skip(1)
                    .take_while(|(old, new)| old == new)
                    .count();
                (
                    file_name(old.dest) == file_name(new.dest),
                    directories,
                    Reverse(old.size.abs_diff(new.size)),
                    // Always the same one.
                    Reverse(old.digest)
                )
            })
            .map(|file| file.digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file whose digest is its number in the list.
    fn file<'a>(dest: &'a str, digest: &'a str, size: u64) -> BuiltFile<'a> {
        BuiltFile { dest, digest, size }
    }

    #[test]
    fn versions_are_left_out() {
        for (text, expected) in [
            (
                "lib/modules/7.3.10-parlex.4/a.ko",
                "lib/modules/#-parlex.#/a.ko"
            ),
            ("libfoo.so.1.2.3", "libfoo.so.#"),
            ("libfoo.so.1.10", "libfoo.so.#"),
            ("python3.14/x", "python#/x"),
            ("pkg-1.2_3-4", "pkg-#"),
            ("no digits.", "no digits."),
            ("1.", "#."),
            ("ünï2", "ünï#"),
            ("", "")
        ] {
            assert_eq!(without_versions(text), expected);
        }
    }

    #[test]
    fn the_likeliest_file_is_found() {
        let old = Predecessors::new([
            file("lib/modules/7.1/net/a.ko", "0", 10),
            file("lib/modules/7.1/sound/a.ko", "1", 11),
            file("lib/modules/7.1/net/mt7921.ko", "2", 20),
            file("lib/modules/7.1/net/mt7922.ko", "3", 30),
            file("lib/libx.so.1.2", "4", 40),
            file("lib/libx.so.1", "5", 0),
            file("share/doc/a.ko", "6", 10)
        ]);
        for (dest, size, expected) in [
            // The same path wins over the size.
            ("share/doc/a.ko", 11, Some("6")),
            ("lib/modules/7.2.1/sound/a.ko", 10, Some("1")),
            ("lib/modules/7.2.1/net/mt7922.ko", 20, Some("3")),
            // A new module of the same family.
            ("lib/modules/7.2.1/net/mt7999.ko", 21, Some("2")),
            ("lib/libx.so.1.3", 40, Some("4")),
            // Moved to another directory.
            ("lib/modules/7.2.1/new/a.ko", 11, Some("1")),
            ("bin/other", 10, None)
        ] {
            assert_eq!(old.of(file(dest, "new", size)), expected, "{dest}");
        }
    }
}
