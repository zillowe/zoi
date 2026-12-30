//! Package archives (`.zpa`) somebody hands over as files: what one says of
//! itself, who signed it, and a copy of it that nobody can change between
//! being looked at and being installed.
//!
//! `zoi package info` answers from here, and `zoi install --sha256` installs
//! from here, so that both judge a file alike. Nothing of the file is run:
//! its definition is evaluated without a network, commands or writing.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::Serialize;
use tempfile::TempDir;
use zoi_core::hash::{HashAlgorithm, calculate_file_hash};
use zoi_core::types::{
    Config, DEBUG_SUB_PACKAGE, Package, PooledZpaManifest, Scope
};
use zoi_core::version::{FullVersion, file_version};
use zoi_core::{config, pgp, utils};
use zoi_lua::parser;
use zoi_resolver::local;

use crate::archive_trust::{
    self, EmbeddedSignature, PACKAGE_IDENTITY_KEY, check_embedded_signature,
    check_identity, recorded_pkg_lua_hash, scan_archive,
    verify_signed_manifest
};
use crate::installer::registry_authorities;

/// The systems and processors that archives are named after.
const SYSTEMS: [&str; 3] = ["linux", "macos", "windows"];
/// See [`SYSTEMS`].
const PROCESSORS: [&str; 3] = ["amd64", "arm64", "386"];

/// Why nothing proves who made an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Doubt {
    /// It has no signature.
    Unsigned,
    /// The key that signed it is not known here.
    UnknownKey,
    /// The key that signed it is known here, but no registry is signed with
    /// it.
    OtherKey,
    /// It is signed by a registry, but an older version of Zoi built it: the
    /// signature does not cover what it does when it is installed, or not
    /// which package it is.
    PartlySigned
}

/// Who an archive is from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Trust {
    /// A key that is trusted here signed it.
    Signed {
        /// The registry whose key that is; none if only the policy of this
        /// computer names the key.
        registry: Option<String>,
        /// The fingerprint of the key.
        key: String
    },
    /// Nothing proves who made it.
    Unproven {
        /// Why not.
        reason: Doubt
    }
}

/// How the build in an archive compares to one that is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compared {
    /// The file has a newer one.
    Newer,
    /// The file has an older one.
    Older,
    /// It is the same one.
    Same
}

/// A copy of the package that is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installed {
    /// Where to.
    pub scope: Scope,
    /// The registry it is from (`local` for a file).
    pub registry: String,
    /// The repository.
    pub repo: String,
    /// The full version.
    pub version: String,
    /// What the file is to it.
    pub file_is: Compared
}

/// What an archive says of itself, and what is known of it here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct About {
    /// The name of the package.
    pub name: String,
    /// The repository it says it is of.
    pub repo: String,
    /// The sub-package, if it is one.
    pub sub_package: Option<String>,
    /// The full version (`[epoch_]version-revision`).
    pub version: String,
    /// What it is, in a sentence.
    pub description: String,
    /// The scopes it can be installed in; empty if any will do.
    pub scopes: Vec<Scope>,
    /// The platform it is built for, if its file name says so.
    pub platform: Option<String>,
    /// The size of the file.
    pub size: u64,
    /// The size of what is in it.
    pub installed_size: u64,
    /// The SHA-256 digest of the file.
    pub sha256: String,
    /// Whether it runs commands of its own when it is installed, updated or
    /// removed, or has a service.
    pub runs_commands: bool,
    /// Who it is from.
    pub signature: Trust,
    /// The copies of it that are installed.
    pub installed: Vec<Installed>
}

/// A private copy of an archive.
///
/// It is in a directory only this user can enter, so what was checked is what
/// is installed, also when root installs a file somebody else can write to.
#[derive(Debug)]
pub struct LocalArchive {
    /// Holds the copy, until this is dropped.
    dir: TempDir,
    /// The copy.
    path: PathBuf,
    /// The SHA-256 digest of it.
    sha256: String,
    /// How long it is.
    size: u64,
    /// The platform the name of the file says it is for.
    platform: Option<String>
}

impl LocalArchive {
    /// Copies the archive `file`, which has to have the SHA-256 digest
    /// `expected` if that is given.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be copied, is no `.zpa` file, or is not
    /// the one expected.
    pub fn copy(file: &Path, expected: Option<&str>) -> Result<Self> {
        ensure!(is_archive(file), "this is not a package file (.zpa)");
        let read = || format!("cannot read the file {}", file.display());
        // A pipe would be waited for, so this is asked before it is opened.
        ensure!(
            fs::metadata(file).with_context(read)?.is_file(),
            "{} is not a file",
            file.display()
        );
        let source = File::open(file).with_context(read)?;
        let size = source.metadata().with_context(read)?.len();

        let dir = private_dir()?;
        let path = dir.path().join("package.zpa");
        let mut target = File::create_new(&path)?;
        let copied =
            io::copy(&mut source.take(size.saturating_add(1)), &mut target)
                .with_context(|| {
                    format!("cannot copy the file {}", file.display())
                })?;
        target.flush()?;
        ensure!(
            copied == size,
            "the file changed while it was read; try again when it is complete"
        );
        let sha256 = calculate_file_hash(&path, HashAlgorithm::Sha256)?;
        if let Some(expected) = expected {
            ensure!(
                sha256.eq_ignore_ascii_case(expected.trim()),
                "the file {} is not the one that was looked at: it was \
                 changed or replaced since. Nothing was installed",
                file.display()
            );
        }
        Ok(Self {
            dir,
            path,
            sha256,
            size,
            platform: named_platform(file)
        })
    }

    /// The copy.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Checks that every file in it is there and as its manifest says.
    ///
    /// # Errors
    ///
    /// Returns an error if one is not, or the archive cannot be read.
    pub fn check_contents(&self) -> Result<()> {
        // Refuses what is too large to be read before anything reads it.
        scan_archive(&self.path).map_err(|e| damaged(&e))?;
        let report = crate::verify::verify_archive(&self.path)
            .map_err(|e| damaged(&e))?;
        match report.issues.first() {
            // What a signature is worth, `about` judges.
            Some(issue) if report.signature != "invalid" => {
                Err(damaged(&anyhow!("{issue}")))
            }
            _ => Ok(())
        }
    }

    /// Reads what it says of itself and judges who it is from.
    ///
    /// # Errors
    ///
    /// Returns an error, saying why, if it must not be installed: it is
    /// damaged, for another platform, changed after it was signed, or not
    /// signed as the policy of this computer demands.
    pub fn about(&self) -> Result<About> {
        let entries = scan_archive(&self.path).map_err(|e| damaged(&e))?;
        let manifest = entries.manifest.as_deref().ok_or_else(|| {
            damaged(&anyhow!("it has no list of its contents (manifest.json)"))
        })?;
        let (_, definition) = entries
            .single_pkg_lua()
            .map_err(|e| damaged(&e))?
            .ok_or_else(|| {
                damaged(&anyhow!("it has no package definition (.pkg.lua)"))
            })?;
        // First, so that nothing is read out of a file somebody changed.
        let signature = trust(&self.path, manifest, &config::read_config()?)?;
        archive_trust::check_pkg_lua_binding(manifest, Some(definition))
            .map_err(|e| damaged(&e))?;

        let pooled: PooledZpaManifest = serde_json::from_slice(manifest)
            .map_err(|e| damaged(&anyhow!("its manifest.json: {e}")))?;
        let fields: serde_json::Value = serde_json::from_slice(manifest)?;
        let pkg = self.definition(definition, &fields)?;
        let version = pkg.version.clone().ok_or_else(|| {
            damaged(&anyhow!("its definition has no version"))
        })?;
        let sub_package = fields
            .get(PACKAGE_IDENTITY_KEY)
            .and_then(|identity| identity.get("sub_package"))
            .and_then(serde_json::Value::as_str)
            .filter(|sub| !sub.is_empty())
            .or_else(|| pkg.effective_sub_package(None))
            .map(str::to_string);
        if let Some(sub) = &sub_package {
            ensure!(
                sub == DEBUG_SUB_PACKAGE
                    || pkg.sub_packages.iter().flatten().any(|s| s == sub),
                damaged(&anyhow!("its definition has no sub-package '{sub}'"))
            );
        }
        check_identity(
            manifest,
            &pkg.name,
            sub_package.as_deref(),
            &version,
            &pkg.revision
        )
        .map_err(|e| damaged(&e))?;
        check_platform(&pkg, self.platform.as_deref())?;

        Ok(About {
            installed: installed(&pkg, &version, sub_package.as_deref())?,
            scopes: pkg
                .scopes_for(sub_package.as_deref())
                .cloned()
                .unwrap_or_default(),
            version: file_version(pkg.epoch, &version, &pkg.revision),
            runs_commands: pkg.hooks.is_some() || pkg.service.is_some(),
            name: pkg.name,
            repo: pkg.repo,
            sub_package,
            description: pkg.description,
            platform: self.platform.clone(),
            size: self.size,
            installed_size: pooled.pool.values().map(|file| file.size).sum(),
            sha256: self.sha256.clone(),
            signature
        })
    }

    /// Names the copy as a build of the package `about` is named, so that
    /// what the file was called does not matter from here on, and returns
    /// what to install.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be renamed, or its path is not text.
    pub fn named(&mut self, about: &About) -> Result<String> {
        let platform = match &about.platform {
            Some(platform) => platform.clone(),
            None => utils::get_platform()?
        };
        let sub = about.sub_package.as_deref();
        let mut name = format!("{}-{}-{platform}", about.name, about.version);
        if let Some(sub) = sub {
            name = format!("{name}.{sub}");
        }
        let path = self.dir.path().join(format!("{name}.zpa"));
        fs::rename(&self.path, &path)?;
        self.path = path;
        let path = self.path.to_str().ok_or_else(|| {
            anyhow!("the temporary directory has a name that is not text")
        })?;
        Ok(sub.map_or_else(|| path.to_string(), |sub| format!("{path}:{sub}")))
    }

    /// Evaluates the package definition `bytes`, with `fields` of the
    /// manifest next to it.
    fn definition(
        &self,
        bytes: &[u8],
        fields: &serde_json::Value
    ) -> Result<Package> {
        // On its own: it can include files next to it, and there are none.
        let dir = self.dir.path().join("definition");
        fs::create_dir_all(&dir)?;
        let path = dir.join("package.pkg.lua");
        fs::write(&path, bytes)?;
        let path = path.to_str().ok_or_else(|| {
            anyhow!("the temporary directory has a name that is not text")
        })?;
        let built_as = fields
            .get(parser::PACKAGE_VERSION_KEY)
            .and_then(serde_json::Value::as_str);
        if let Some(version) = built_as {
            parser::validate_package_version("package_version", version)
                .map_err(|e| damaged(&e))?;
        }
        let mut pkg = parser::parse_lua_package_sealed(path, built_as)
            .map_err(|e| {
                anyhow!(
                    "the package definition in the file cannot be read. If it \
                     needs the network, `zoi install` can still install it in \
                     a terminal: {e:#}"
                )
            })?;
        if let Some(version) = built_as {
            pkg.version = Some(version.to_string());
        }
        Ok(pkg)
    }
}

/// Whether `path` is named as a package archive.
#[must_use]
pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
}

/// `error`, for a file that is damaged.
fn damaged(error: &anyhow::Error) -> anyhow::Error {
    anyhow!("the file is damaged, or is not a package: {error:#}")
}

/// A new directory that only this user can enter, with room for a large
/// file: `/tmp` is often in memory.
fn private_dir() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("zoi-file-");
    // Anyone may write to it, but not remove what is somebody else's.
    if cfg!(target_os = "linux")
        && let Ok(dir) = builder.tempdir_in("/var/tmp")
    {
        return Ok(dir);
    }
    Ok(builder.tempdir()?)
}

/// The platform that an archive named `file` is built for:
/// `name-1.0.0-1-linux-amd64[.sub].zpa`, also with something after it, as
/// browsers add.
#[must_use]
pub fn named_platform(file: &Path) -> Option<String> {
    let name = file.file_name()?.to_string_lossy();
    SYSTEMS
        .iter()
        .filter_map(|system| {
            let (before, after) = name.rsplit_once(&format!("-{system}-"))?;
            let end = after
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(after.len());
            let processor = after.get(..end)?;
            PROCESSORS
                .contains(&processor)
                .then(|| (before.len(), format!("{system}-{processor}")))
        })
        .max()
        .map(|(_, platform)| platform)
}

/// Checks that the package `pkg`, from an archive named after the platform
/// `named`, runs on this computer.
///
/// # Errors
///
/// Returns an error saying what it is for if it does not.
pub fn check_platform(pkg: &Package, named: Option<&str>) -> Result<()> {
    let here = utils::get_platform()?;
    if let Some(named) = named
        && named != here
    {
        bail!(
            "the file is built for {named}, and this computer is {here}, so \
             it would not run here"
        );
    }
    if let Some(platforms) = &pkg.platforms
        && !utils::is_platform_compatible(&here, platforms)
    {
        bail!(
            "the package is for {}, and this computer is {here}, so it would \
             not run here",
            platforms.join(", ")
        );
    }
    Ok(())
}

/// Who signed the archive at `path`, whose manifest is `manifest`.
///
/// # Errors
///
/// Returns an error if its signature does not verify, or is not one that the
/// policy of this computer demands.
fn trust(path: &Path, manifest: &[u8], config: &Config) -> Result<Trust> {
    let keyring = pgp::get_all_local_certs().unwrap_or_default();
    let found =
        check_embedded_signature(path, &keyring).map_err(|e| damaged(&e))?;
    if matches!(found, EmbeddedSignature::Invalid(_)) {
        bail!(
            "the signature of the file is wrong, so the file was changed \
             after it was signed, or the key is no longer valid"
        );
    }
    let verifies = |keys: &[String]| -> Result<bool> {
        // A key that is not here cannot have verified anything.
        let certs = keys
            .iter()
            .filter_map(|key| {
                pgp::get_certs_by_name_or_fingerprint(std::slice::from_ref(key))
                    .ok()
            })
            .flatten()
            .collect();
        verify_signed_manifest(path, certs, |_| Ok(()))
            .map(|signers| signers.is_some())
    };

    let policy = config
        .policy
        .signature_enforcement
        .as_ref()
        .filter(|policy| policy.enable);
    if let Some(policy) = policy {
        match verifies(&policy.trusted_keys) {
            Ok(true) => {}
            Ok(false) => bail!(
                "this computer is set up to install only signed packages, and \
                 the file is not signed"
            ),
            Err(e) => bail!(
                "this computer is set up to install only packages signed with \
                 certain keys, and the file is not signed with one of them: \
                 {e}"
            )
        }
    }
    let key = match found {
        EmbeddedSignature::Valid { signer } => signer,
        EmbeddedSignature::Unchecked => {
            return Ok(Trust::Unproven {
                reason: Doubt::UnknownKey
            });
        }
        EmbeddedSignature::Absent | EmbeddedSignature::Invalid(_) => {
            return Ok(Trust::Unproven {
                reason: Doubt::Unsigned
            });
        }
    };
    let registry = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|registry| &registry.handle)
        .find(|handle| {
            registry_authorities(config, handle)
                .is_some_and(|keys| verifies(&keys).unwrap_or(false))
        })
        .cloned();
    if registry.is_none() && policy.is_none() {
        return Ok(Trust::Unproven {
            reason: Doubt::OtherKey
        });
    }
    // The signature is of the manifest. That has to say which package this is
    // and which definition belongs to it, or anyone could change those.
    if recorded_pkg_lua_hash(manifest).is_none()
        || archive_trust::require_identity(manifest).is_err()
    {
        return Ok(Trust::Unproven {
            reason: Doubt::PartlySigned
        });
    }
    Ok(Trust::Signed { registry, key })
}

/// The installed copies of the sub-package `sub` of `pkg`, which has the
/// version `version` in the file.
fn installed(
    pkg: &Package,
    version: &str,
    sub: Option<&str>
) -> Result<Vec<Installed>> {
    let mut found = Vec::new();
    for scope in [Scope::User, Scope::System] {
        for manifest in local::get_installed_manifests_in_scope(scope)? {
            if !manifest.name.eq_ignore_ascii_case(&pkg.name)
                || manifest.sub_package.as_deref() != sub
            {
                continue;
            }
            let in_file = FullVersion::new(pkg.epoch, version, &pkg.revision);
            let there = FullVersion::new(
                manifest.epoch,
                &manifest.version,
                &manifest.revision
            );
            found.push(Installed {
                scope,
                version: manifest.store_version(),
                file_is: match in_file.cmp(&there) {
                    std::cmp::Ordering::Greater => Compared::Newer,
                    std::cmp::Ordering::Less => Compared::Older,
                    std::cmp::Ordering::Equal => Compared::Same
                },
                registry: manifest.registry_handle,
                repo: manifest.repo
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_a_file_says_what_it_is_for() {
        for (name, platform) in [
            ("htop-3.4.1-1-linux-amd64.zpa", Some("linux-amd64")),
            ("linux-7.2-1-linux-arm64.main.zpa", Some("linux-arm64")),
            ("htop-3.4.1-1-macos-arm64 (1).zpa", Some("macos-arm64")),
            ("for-linux-amd64-1-1-windows-386.zpa", Some("windows-386")),
            ("linux-headers.zpa", None),
            ("my-linux-tool-1.0-1.zpa", None),
            ("\u{645}\u{644}\u{641}.zpa", None)
        ] {
            assert_eq!(
                named_platform(Path::new(name)).as_deref(),
                platform,
                "{name}"
            );
        }
    }
}
