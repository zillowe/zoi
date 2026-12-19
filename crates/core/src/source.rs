//! Declarative upstream sources of a recipe: `metadata({ sources = {...} })`.
//!
//! Each entry names one file the build needs (a release tarball, a patch, a
//! signing key's signature), where it comes from (`url` mirrors or a `path`
//! beside the recipe), the digest it must have and, optionally, the detached
//! `OpenPGP` signature and keys that vouch for it. Zoi fetches, verifies and
//! places them in the build directory before `prepare()` runs; see
//! `zoi_package::sources`.

use serde::{Deserialize, Deserializer, Serialize};

/// One source of a recipe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Where to download it: one URL, or mirrors tried in order.
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub url: Vec<String>,
    /// A file or directory beside the recipe (relative to its directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The file name it is saved as in the build directory (default: the
    /// last component of the first URL, or of `path`).
    #[serde(
        default,
        alias = "filename",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    /// The expected SHA-512 digest, as hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    /// The expected SHA-256 digest, as hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Detached signatures over it: URLs, paths beside the recipe, or a
    /// suffix such as `".sig"` appended to every `url` (or to `path`).
    /// Alternatives: the first one that can be fetched is used.
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub sig: Vec<String>,
    /// The keys a signature may be made with: `OpenPGP` fingerprints, key
    /// files beside the recipe, URLs, inline armored keys or names of keys in
    /// Zoi's keyring, or Minisign public keys (`minisign:<base64>`, or a
    /// `.pub` file beside the recipe). One good signature from any of them
    /// is enough.
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub keys: Vec<String>,
    /// The signature covers the decompressed file (kernel.org's `.tar.sign`
    /// next to a `.tar.xz`), not the file as downloaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sig_decompressed: bool,
    /// Whether to unpack it: `true` (the default for known archive types)
    /// unpacks into the build directory, a string into that subdirectory of
    /// it, `false` keeps the file as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<SourceExtract>,
    /// Keep the archive file in the build directory next to what was
    /// unpacked from it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Only fetch it when building for these platforms (as
    /// `metadata.platforms`: `linux`, `linux-amd64`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<String>>,
    /// Only fetch it for these build types (`source`, `pre-compiled`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types: Option<Vec<String>>
}

/// What `extract` asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SourceExtract {
    /// Unpack into the build directory (`true`), or keep the file (`false`).
    Enabled(bool),
    /// Unpack into this subdirectory of the build directory.
    Into(String)
}

impl Source {
    /// The pinned digests, as `(algorithm, lower-case hex)`, strongest
    /// first. Not validated: see [`Source::digest_errors`].
    #[must_use]
    pub fn digests(&self) -> Vec<(crate::hash::HashAlgorithm, String)> {
        let mut digests = Vec::new();
        if let Some(hex) = &self.sha512 {
            digests.push((
                crate::hash::HashAlgorithm::Sha512,
                hex.trim().to_ascii_lowercase()
            ));
        }
        if let Some(hex) = &self.sha256 {
            digests.push((
                crate::hash::HashAlgorithm::Sha256,
                hex.trim().to_ascii_lowercase()
            ));
        }
        digests
    }

    /// What is wrong with the pinned digests: a value that is not hex of the
    /// algorithm's length (`"SKIP"` included).
    #[must_use]
    pub fn digest_errors(&self) -> Vec<String> {
        self.digests()
            .into_iter()
            .filter(|(algo, hex)| {
                hex.len() != algo.hex_len()
                    || !hex.chars().all(|c| c.is_ascii_hexdigit())
            })
            .map(|(algo, hex)| {
                format!(
                    "{} must be {} hex digits, not '{hex}'",
                    algo.name(),
                    algo.hex_len()
                )
            })
            .collect()
    }

    /// Whether it applies to a build of `build_type` for `platform`.
    #[must_use]
    pub fn applies_to(&self, platform: &str, build_type: Option<&str>) -> bool {
        let platform_ok = self.platforms.as_ref().is_none_or(|platforms| {
            crate::utils::is_platform_compatible(platform, platforms)
        });
        let type_ok = match (&self.types, build_type) {
            (Some(types), Some(t)) => types.iter().any(|x| x == t),
            _ => true
        };
        platform_ok && type_ok
    }

    /// A short label for messages: its name, else its first URL or path.
    #[must_use]
    pub fn label(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.url.first().cloned())
            .or_else(|| self.path.clone())
            .unwrap_or_else(|| "<source>".to_string())
    }
}

/// A string or a list of strings, as recipes write `url`, `sig` and `keys`.
#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    /// A single value.
    One(String),
    /// A list of values.
    Many(Vec<String>),
    /// An empty Lua table, which reads as an empty map.
    Empty(std::collections::BTreeMap<String, String>)
}

/// Reads a string or a list of strings into a list.
fn one_or_many<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>
{
    match OneOrMany::deserialize(deserializer)? {
        OneOrMany::One(value) => Ok(vec![value]),
        OneOrMany::Many(values) => Ok(values),
        OneOrMany::Empty(map) if map.is_empty() => Ok(Vec::new()),
        OneOrMany::Empty(_) => Err(serde::de::Error::custom(
            "expected a string or a list of strings"
        ))
    }
}
