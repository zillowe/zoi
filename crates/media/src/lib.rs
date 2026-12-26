//! The engine of the `ZoiOS` Media Writer, without its window: which releases
//! a distribution has, downloading and checking an image, the drives of this
//! computer, and writing an image to one of them.
//!
//! It erases disks, so three rules come before everything else, each with
//! tests that fail without it:
//!
//! - A drive with the running system on it is never offered or written
//!   ([`drive::refusal`]).
//! - What is opened for writing is compared with what was confirmed
//!   ([`write::flash`]).
//! - The start of the image is written last, once its checksum was right, so
//!   that a drive that was not finished never starts a computer.

#[cfg(all(test, any(target_os = "macos", windows)))]
mod attached;
mod checks;
pub mod distribution;
pub mod download;
pub mod drive;
pub mod elevated;
pub mod error;
pub mod image;
pub mod job;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(any(target_os = "macos", test))]
pub mod macos;
pub mod own_file;
pub mod release;
pub mod seen;
#[cfg(feature = "testing")]
pub mod testing;
pub mod web;
#[cfg(any(windows, test))]
pub mod windows;
pub mod write;

pub use checks::{Fallback, SignedBy, Trust};
pub use error::Error;

use crate::distribution::Distribution;

include!(concat!(env!("OUT_DIR"), "/distributions.rs"));

/// The distributions there are, in their order.
#[must_use]
pub fn distributions() -> Vec<Distribution> {
    let mut all: Vec<Distribution> = FILES
        .iter()
        // build.rs has read them all, so none is left out.
        .filter_map(|text| Distribution::parse(text).ok())
        .collect();
    all.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
    all
}

/// The logo called `name` in a distribution file.
#[must_use]
pub fn logo(name: &str) -> Option<&'static [u8]> {
    LOGOS
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, bytes)| *bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_distribution_is_there_with_its_keys_and_logo() {
        let all = distributions();
        assert_eq!(all.len(), FILES.len());
        for distribution in all {
            assert!(logo(&distribution.logo).is_some());
            Trust::of(&distribution).expect("the keys are built in");
        }
    }

    /// The Parlex file with `from` replaced.
    fn changed(from: &str, to: &str) -> Result<Distribution, String> {
        let text = include_str!("../distributions/parlex.toml");
        assert!(text.contains(from), "{from} is not in the file");
        Distribution::parse(&text.replace(from, to))
    }

    #[test]
    fn a_wrong_distribution_file_is_refused() {
        changed("order = 10", "order = 11").expect("still right");
        for (from, to) in [
            ("schema = 1", "schema = 2"),
            ("order = 10", "order = 10\nsurprise = 1"),
            ("id = \"parlex\"", "id = \"../parlex\""),
            ("https://gitlab.com", "http://gitlab.com"),
            ("mirrors = []", "mirrors = [\"http://example.org/\"]"),
            ("mirrors = []", "mirrors = [\"https://example.org\"]"),
            (r"'^v(\d{4}\.\d{2}\.\d{2}(?:\.\d+)?)$'", "'^v(.*$'"),
            (r"'^v(\d{4}\.\d{2}\.\d{2}(?:\.\d+)?)$'", r"'^v(\d)(.*)$'"),
            (r"'^v(\d{4}\.\d{2}\.\d{2}(?:\.\d+)?)$'", "'v(.*)'"),
            ("oldest = \"2026.12.21\"", "oldest = \"1.0\""),
            ("{arch}.iso", "{cpu}.iso"),
            ("{arch}.iso", "{arch}/{cpu}.iso"),
            ("default = true", "default = false"),
            ("id = \"gnome\"", "id = \"plasma\""),
            ("channels = [\"stable\", \"beta\"]", "channels = []"),
            ("041642E9", "041642e9"),
            ("B2DF6A70FAEBAF2F43D9D68B", "")
        ] {
            assert!(changed(from, to).is_err(), "{to} was accepted");
        }
    }

    #[test]
    fn a_key_with_another_fingerprint_is_refused() {
        let other = changed("041642E9", "041642E8").expect("well formed");
        assert!(Trust::of(&other).is_err());
        let unknown = changed("key = \"zillowe-main\"", "key = \"nobody\"")
            .expect("well formed");
        assert!(Trust::of(&unknown).is_err());
    }
}
