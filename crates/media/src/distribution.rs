//! The format of a distribution file, and what makes one right.
//!
//! `build.rs` includes this file, so it uses nothing of the crate.

use regex::Regex;
use serde::Deserialize;

/// A distribution, as its file in `distributions/` describes it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Distribution {
    /// The version of the format: 1.
    pub schema: u32,
    /// Its id, which is its file's name.
    pub id: String,
    /// What it is called.
    pub name: String,
    /// One line about it.
    pub description: String,
    /// Its website.
    pub website: String,
    /// Its logo, a file beside this one.
    pub logo: String,
    /// The logo for dark themes, when `logo` cannot be seen there.
    #[serde(default)]
    pub logo_dark: Option<String>,
    /// Where it is in the list; the lowest comes first.
    pub order: u32,
    /// The drive to recommend, in bytes, when a release does not say.
    pub min_drive_bytes: u64,
    /// Where its releases are.
    pub release: ReleaseSource,
    /// Who signs them.
    pub signatures: Signatures,
    /// The computers there are images for.
    pub arch: Vec<Choice>,
    /// The editions.
    pub profile: Vec<Choice>
}

/// What serves the releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// A GitLab project's releases.
    Gitlab
}

/// Where the releases are, and how they are named.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSource {
    /// What serves them.
    pub source: SourceKind,
    /// The server, `https://` and its name.
    pub host: String,
    /// The project's number.
    pub project: u64,
    /// Which tags are releases; group 1 is the release.
    pub tag: String,
    /// The oldest release that is offered.
    pub oldest: String,
    /// The signed file that describes a release. Without it, the names in
    /// `sums` are compared with `image`.
    #[serde(default)]
    pub manifest: Option<String>,
    /// The channels, best first.
    pub channels: Vec<String>,
    /// The signed list of SHA-512 checksums.
    pub sums: String,
    /// The images' names, with `{profile}`, `{release}` and `{arch}`.
    pub image: String,
    /// More places with the images, as prefixes of their names. They serve
    /// nothing else: checksums only ever come from the signed files.
    #[serde(default)]
    pub mirrors: Vec<String>
}

/// The signatures of a release's files.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signatures {
    /// Who signs, as people know them.
    pub signer: String,
    /// The post-quantum one, which is asked for first.
    #[serde(default)]
    pub post_quantum: Option<Signature>,
    /// The classical one, for when the other is missing.
    pub pgp: Signature
}

/// One of the signatures.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    /// What its file's name has after the signed file's.
    pub suffix: String,
    /// The key, by its name among those built into Zoi.
    pub key: String,
    /// The key's full fingerprint, so that the name cannot come to mean
    /// another key.
    pub fingerprint: String
}

/// Something to choose: an edition, or a kind of computer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    /// Its id in the images' names.
    pub id: String,
    /// What it is called.
    pub name: String,
    /// One line about it.
    #[serde(default)]
    pub description: String,
    /// Whether it is chosen at first.
    #[serde(default)]
    pub default: bool
}

/// Whether `name` is safe as part of a file name: ASCII letters, digits and
/// a few signs, and not hidden.
#[must_use]
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
}

/// What must be true, or `wrong` is the error.
fn must(right: bool, wrong: impl Into<String>) -> Result<(), String> {
    if right { Ok(()) } else { Err(wrong.into()) }
}

impl Distribution {
    /// Reads a distribution file and checks it.
    ///
    /// # Errors
    ///
    /// Says what is wrong with it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let distribution: Self =
            toml::from_str(text).map_err(|e| e.to_string())?;
        distribution.check()?;
        Ok(distribution)
    }

    /// Checks everything that the types do not.
    fn check(&self) -> Result<(), String> {
        let release = &self.release;
        must(self.schema == 1, "schema is not 1")?;
        must(is_plain_name(&self.id), "id is not a plain name")?;
        must(!self.name.trim().is_empty(), "name is empty")?;
        must(!self.signatures.signer.trim().is_empty(), "signer is empty")?;
        for url in [&self.website, &release.host]
            .into_iter()
            .chain(&release.mirrors)
        {
            must(
                url.strip_prefix("https://").is_some_and(|rest| {
                    rest.starts_with(|c: char| c.is_ascii_alphanumeric())
                }),
                format!("{url} is not an https address")
            )?;
        }
        must(!release.host.ends_with('/'), "host ends with a slash")?;
        for mirror in &release.mirrors {
            must(mirror.ends_with('/'), format!("{mirror} has no slash"))?;
        }
        for file in [Some(&self.logo), self.logo_dark.as_ref()]
            .into_iter()
            .flatten()
            .chain(release.manifest.as_ref())
            .chain([&release.sums])
        {
            must(is_plain_name(file), format!("{file} is not a file name"))?;
        }

        let tag = self.tag_pattern()?;
        must(
            release.tag.starts_with('^') && release.tag.ends_with('$'),
            "tag must match whole tags: ^...$"
        )?;
        must(tag.captures_len() == 2, "tag needs exactly one group")?;
        // The tag of the oldest release is not known, but its form is: some
        // short prefix and the release.
        must(
            ["", "v"].iter().any(|prefix| {
                tag.captures(&format!("{prefix}{}", release.oldest))
                    .and_then(|found| found.get(1))
                    .is_some_and(|found| found.as_str() == release.oldest)
            }),
            "oldest is not of the form tag describes"
        )?;
        must(!release.channels.is_empty(), "channels is empty")?;
        self.check_image_name()?;
        self.check_signatures()?;
        check_choices("arch", &self.arch)?;
        check_choices("profile", &self.profile)?;
        must(
            self.profile.iter().filter(|p| p.default).count() == 1,
            "exactly one profile must be the default"
        )
    }

    /// Checks the form of the images' names.
    fn check_image_name(&self) -> Result<(), String> {
        let mut rest = self.release.image.clone();
        for known in ["{profile}", "{release}", "{arch}"] {
            must(
                rest.matches(known).count() == 1,
                format!("image must have {known} once")
            )?;
            rest = rest.replace(known, "x");
        }
        must(
            is_plain_name(&rest),
            "image has an unknown placeholder, or is not a file name"
        )
    }

    /// Checks the signatures' names and fingerprints. That the keys built
    /// into Zoi have these fingerprints is checked where they are used.
    fn check_signatures(&self) -> Result<(), String> {
        for signature in self
            .signatures
            .post_quantum
            .iter()
            .chain([&self.signatures.pgp])
        {
            must(
                signature.suffix.starts_with('.')
                    && is_plain_name(&format!("x{}", signature.suffix)),
                "a signature's suffix is not like .asc"
            )?;
            must(
                matches!(signature.fingerprint.len(), 40 | 64)
                    && signature
                        .fingerprint
                        .chars()
                        .all(|c| matches!(c, '0'..='9' | 'A'..='F')),
                format!(
                    "{} is not a full fingerprint in capitals",
                    signature.fingerprint
                )
            )?;
        }
        must(
            self.signatures
                .post_quantum
                .as_ref()
                .is_none_or(|pq| pq.suffix != self.signatures.pgp.suffix),
            "both signatures have the same suffix"
        )
    }

    /// The pattern of the tags that are releases.
    ///
    /// # Errors
    ///
    /// Returns an error if it is no regular expression.
    pub fn tag_pattern(&self) -> Result<Regex, String> {
        Regex::new(&self.release.tag).map_err(|e| format!("tag: {e}"))
    }

    /// The pattern of the images' names in `release`, with the groups
    /// `profile` and `arch`.
    ///
    /// # Errors
    ///
    /// Returns an error if it is no regular expression.
    pub fn image_pattern(&self, release: &str) -> Result<Regex, String> {
        let name = regex::escape(&self.release.image)
            .replace(r"\{release\}", &regex::escape(release))
            .replace(r"\{profile\}", "(?<profile>[A-Za-z0-9_+-]+)")
            .replace(r"\{arch\}", "(?<arch>[A-Za-z0-9_]+)");
        Regex::new(&format!("^{name}$")).map_err(|e| format!("image: {e}"))
    }
}

/// Checks the editions or computers called `what` in the file.
fn check_choices(what: &str, choices: &[Choice]) -> Result<(), String> {
    must(!choices.is_empty(), format!("there is no {what}"))?;
    for (at, choice) in choices.iter().enumerate() {
        must(
            is_plain_name(&choice.id) && !choice.name.trim().is_empty(),
            format!("{what} {} is not named well", choice.id)
        )?;
        must(
            choices.iter().skip(at + 1).all(|c| c.id != choice.id),
            format!("{what} {} is there twice", choice.id)
        )?;
    }
    Ok(())
}
