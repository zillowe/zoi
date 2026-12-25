//! What a sandboxed or containerized build leaves behind: checking that the
//! archives are its own, signing them on the host, and moving them to the
//! output directory.
//!
//! The build runs untrusted code (an upstream makefile), and what it writes
//! may end up signed with a registry's key. It therefore writes to an empty
//! directory of its own, never to the real output directory, where it could
//! replace the archives of other packages, and only archives named after the
//! package and built from its recipe are taken from there.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::types;

use super::scratch::ScratchDir;

/// Where an isolated build sees its output directory.
pub(crate) const CONTAINER_OUTPUT_DIR: &str = "/output";

/// Suffixes of the files a build writes beside an archive.
const SIDECARS: &[&str] = &[".hash", ".size", ".files", ".deps", ".sig"];

/// Whether `name` is a package archive (`.zpa`).
fn is_zpa(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension == "zpa")
}

/// The private output directory of an isolated build.
pub(crate) struct IsolatedOutput {
    /// The directory the build writes to.
    scratch: ScratchDir,
    /// Where the archives go in the end.
    dest: PathBuf,
    /// What the names of the package's own archives start with:
    /// `<name>-<full version>`, one per version the platforms have.
    stems: BTreeSet<String>,
    /// The digest of the recipe, which every archive records. `None` for a
    /// build from a source bundle, which has the recipe inside.
    recipe_digest: Option<String>
}

impl IsolatedOutput {
    /// Prepares the output of a build of `package_file` for `platforms`
    /// (`current` meaning `current`), whose archives go to `dest`.
    ///
    /// The recipe is read here, before the build can change it.
    ///
    /// # Errors
    ///
    /// Returns an error if the recipe cannot be read or the directory
    /// cannot be created.
    pub(crate) fn prepare(
        package_file: &Path,
        platforms: &[String],
        current: &str,
        version_override: Option<&str>,
        dest: &Path
    ) -> Result<Self> {
        let path = package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?;
        let mut stems = BTreeSet::new();
        for platform in super::build::platforms_to_build(
            package_file,
            platforms,
            current,
            version_override
        )? {
            let pkg = zoi_lua::parser::parse_lua_package_for_platform(
                path,
                &platform,
                version_override,
                None,
                true
            )?;
            let version = match version_override {
                Some(version) => version.to_string(),
                // Without one nothing is built (a collection), or the build
                // itself reports it.
                None => {
                    match zoi_resolver::resolve::get_default_version(&pkg, None)
                    {
                        Ok(version) => version,
                        Err(_) => continue
                    }
                }
            };
            stems.insert(format!(
                "{}-{}",
                pkg.name,
                zoi_core::version::file_version(
                    pkg.epoch,
                    &version,
                    &pkg.revision
                )
            ));
        }
        let recipe_digest = path
            .ends_with(".pkg.lua")
            .then(|| zoi_core::hash::file_digest(package_file))
            .transpose()?;
        Ok(Self {
            scratch: ScratchDir::create_on_disk("zoi-output-")?,
            dest: dest.to_path_buf(),
            stems,
            recipe_digest
        })
    }

    /// The directory to bind at [`CONTAINER_OUTPUT_DIR`].
    pub(crate) fn path(&self) -> &Path {
        self.scratch.path()
    }

    /// Whether `file_name` is an archive of the package, or a file written
    /// beside one.
    fn is_own(&self, file_name: &str) -> bool {
        let name = SIDECARS
            .iter()
            .find_map(|suffix| file_name.strip_suffix(suffix))
            .unwrap_or(file_name);
        let is_archive = [".zpa", ".zsa"]
            .iter()
            .any(|extension| name.ends_with(extension));
        is_archive
            && self.stems.iter().any(|stem| {
                name.strip_prefix(stem.as_str())
                    .is_some_and(|rest| rest.starts_with('-') || rest == ".zsa")
            })
    }

    /// Checks what the finished build wrote, signs the archives with
    /// `sign_key` when given, and moves everything to the output directory.
    ///
    /// The build never sees the signing keys or their passphrases. With
    /// [`types::SignMode::File`] a detached `<archive>.sig` is written next
    /// to each archive. With [`types::SignMode::Embed`] the archive's root
    /// `manifest.json` is signed and the signature is appended to the
    /// archive as `manifest.sig`, after which the `.hash` and `.size`
    /// sidecars are refreshed.
    ///
    /// # Errors
    ///
    /// Returns an error, keeping nothing, if the build wrote anything but
    /// its own archives, or if signing was requested and there are none.
    /// Also if signing or moving a file fails.
    pub(crate) fn deliver(
        self,
        sign_key: Option<&str>,
        sign_mode: types::SignMode
    ) -> Result<()> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.path())? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // `file_type` does not follow links: a link the build left must
            // not lead the host to another file.
            if !entry.file_type()?.is_file() || !self.is_own(&name) {
                return Err(anyhow!(
                    "The isolated build wrote '{name}' to its output \
                     directory, which is not an archive of this package ({}). \
                     Nothing was kept.",
                    self.stems.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            names.push(name);
        }
        names.sort();

        let archives: Vec<PathBuf> = names
            .iter()
            .filter(|name| is_zpa(name))
            .map(|name| self.path().join(name))
            .collect();
        if let Some(key_id) = sign_key {
            if archives.is_empty() {
                return Err(anyhow!(
                    "Signing was requested but the isolated build produced no \
                     .zpa archives."
                ));
            }
            for archive in &archives {
                self.check_recipe(archive)?;
                sign_archive(archive, key_id, sign_mode)?;
            }
            println!("{}", "Archives signed on the host.".green());
        }

        // Signing may have added files.
        let mut names = fs::read_dir(self.path())?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<String>>>()?;
        names.sort();
        for name in &names {
            // Those of an archive this build replaces do not match it.
            if is_zpa(name) {
                for suffix in [".sig", ".deps"] {
                    super::archive::remove_stale(
                        &self.dest.join(format!("{name}{suffix}"))
                    )?;
                }
            }
            move_file(&self.path().join(name), &self.dest, name)?;
        }
        for archive in &archives {
            if let Some(name) = archive.file_name() {
                println!("Archive: {}", self.dest.join(name).display());
            }
        }
        Ok(())
    }

    /// Checks that `archive` records the recipe the build was started with:
    /// a signature on it vouches for that recipe.
    fn check_recipe(&self, archive: &Path) -> Result<()> {
        let Some(expected) = &self.recipe_digest else {
            return Ok(());
        };
        let manifest: serde_json::Value =
            serde_json::from_slice(&root_manifest(archive)?)?;
        let recorded = manifest
            .get(super::build::PKG_LUA_HASH_KEY)
            .and_then(serde_json::Value::as_str);
        if recorded == Some(expected.as_str()) {
            return Ok(());
        }
        Err(anyhow!(
            "Refusing to sign {}: it was not built from the recipe this build \
             was started with.",
            archive.display()
        ))
    }
}

/// Moves `source` to `name` in the directory `dest`, replacing what is
/// there (a symlink itself, not its target).
///
/// # Errors
///
/// Returns an error if the file cannot be moved.
fn move_file(source: &Path, dest: &Path, name: &str) -> Result<()> {
    let target = dest.join(name);
    if fs::rename(source, &target).is_ok() {
        return Ok(());
    }
    // Another file system: copy under a temporary name, then rename.
    let copy = || {
        let mut partial = crate::archive::temporary_file(dest, name)?;
        let mut source = fs::File::open(source)?;
        std::io::copy(&mut source, partial.as_file_mut())?;
        partial
            .as_file()
            .set_permissions(source.metadata()?.permissions())?;
        std::io::Result::Ok(partial)
    };
    let partial = copy()
        .map_err(|e| anyhow!("Could not write {}: {e}", target.display()))?;
    crate::archive::move_into_place(partial, &target)
}

/// Signs one archive (see [`IsolatedOutput::deliver`]).
fn sign_archive(
    archive: &Path,
    key_id: &str,
    sign_mode: types::SignMode
) -> Result<()> {
    match sign_mode {
        types::SignMode::File => {
            println!(
                "Signing {} with key '{}'...",
                archive.display(),
                key_id.cyan()
            );
            let signature_path =
                PathBuf::from(format!("{}.sig", archive.display()));
            // Whatever the build left there.
            super::archive::remove_stale(&signature_path)?;
            zoi_core::pgp::sign_detached(archive, &signature_path, key_id)
        }
        types::SignMode::Embed => {
            println!(
                "Embedding manifest signature into {} with key '{}'...",
                archive.display(),
                key_id.cyan()
            );
            embed_manifest_signature(archive, key_id)
        }
    }
}

/// Returns the root-level file name of an archive entry path, ignoring `.`
/// components, or `None` for nested entries.
fn root_entry_name(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                parts.push(part.to_string_lossy().into_owned());
            }
            _ => return None
        }
    }
    if parts.len() == 1 { parts.pop() } else { None }
}

/// The root `manifest.json` of `archive`.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, has no root
/// `manifest.json` or several, or already carries a `manifest.sig`.
fn root_manifest(archive: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let mut manifest: Option<Vec<u8>> = None;
    {
        let decoder = zstd::stream::read::Decoder::new(File::open(archive)?)?;
        let mut tar = tar::Archive::new(decoder);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let name = root_entry_name(&entry.path()?);
            match name.as_deref() {
                Some("manifest.sig") => {
                    return Err(anyhow!(
                        "{} already contains a manifest.sig entry.",
                        archive.display()
                    ));
                }
                Some("manifest.json")
                    if entry.header().entry_type().is_file() =>
                {
                    if manifest.is_some() {
                        return Err(anyhow!(
                            "{} contains more than one root manifest.json.",
                            archive.display()
                        ));
                    }
                    let mut data = Vec::new();
                    entry.read_to_end(&mut data)?;
                    manifest = Some(data);
                }
                _ => {}
            }
        }
    }
    manifest.ok_or_else(|| {
        anyhow!("{} has no root manifest.json to sign.", archive.display())
    })
}

/// Signs the root `manifest.json` of `archive` and rewrites the archive with
/// an added root `manifest.sig` entry, then refreshes the `.hash` and `.size`
/// sidecars.
///
/// # Errors
///
/// Returns an error if the archive cannot be read or rewritten, has no root
/// `manifest.json`, already carries a `manifest.sig`, or signing fails.
fn embed_manifest_signature(archive: &Path, key_id: &str) -> Result<()> {
    let parent = archive
        .parent()
        .ok_or_else(|| anyhow!("Archive has no parent directory"))?;

    // Pass 1: extract the root manifest.
    let manifest = root_manifest(archive)?;

    let work = tempfile::Builder::new()
        .prefix(".zoi-sign-")
        .tempdir_in(parent)?;
    let manifest_path = work.path().join("manifest.json");
    let signature_path = work.path().join("manifest.sig");
    fs::write(&manifest_path, &manifest)?;
    zoi_core::pgp::sign_detached(&manifest_path, &signature_path, key_id)?;
    let signature = fs::read(&signature_path)?;

    // Pass 2: copy every entry into a new archive and append manifest.sig.
    let rewritten = work.path().join("rewritten.zpa");
    {
        let decoder = zstd::stream::read::Decoder::new(File::open(archive)?)?;
        let mut source = tar::Archive::new(decoder);
        let encoder =
            zstd::stream::write::Encoder::new(File::create(&rewritten)?, 0)?;
        let mut builder = tar::Builder::new(encoder);

        for entry in source.entries()? {
            let entry = entry?;
            let path = entry.path()?.into_owned();
            let mut header = entry.header().clone();
            let entry_type = header.entry_type();
            if entry_type.is_symlink() || entry_type.is_hard_link() {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| {
                        anyhow!("Link entry {} has no target", path.display())
                    })?
                    .into_owned();
                builder.append_link(&mut header, &path, &target)?;
            } else if entry_type.is_gnu_sparse() {
                // Read with its holes filled in, so it is written as an
                // ordinary file.
                let mut plain = tar::Header::new_gnu();
                plain.set_mode(header.mode()?);
                plain.set_uid(header.uid()?);
                plain.set_gid(header.gid()?);
                plain.set_mtime(header.mtime()?);
                plain.set_size(entry.size());
                builder.append_data(&mut plain, &path, entry)?;
            } else {
                builder.append_data(&mut header, &path, entry)?;
            }
        }

        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(signature.len() as u64);
        header.set_mtime(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        );
        builder.append_data(
            &mut header,
            "manifest.sig",
            signature.as_slice()
        )?;
        super::archive::finish(builder)?;
    }

    fs::rename(&rewritten, archive)?;
    refresh_sidecars(archive, signature.len() as u64)?;
    Ok(())
}

/// Rewrites the `.hash` sidecar and the `down:`/`install:` values of the
/// `.size` sidecar after an archive was modified on the host.
///
/// # Errors
///
/// Returns an error if the archive cannot be hashed or a sidecar cannot be
/// written.
fn refresh_sidecars(archive: &Path, added_bytes: u64) -> Result<()> {
    let file_name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("Archive file name is not valid UTF-8"))?;

    let hash = zoi_core::hash::calculate_file_hash(
        archive,
        zoi_core::hash::HashAlgorithm::Sha512
    )?;
    replace_file_contents(
        &PathBuf::from(format!("{}.hash", archive.display())),
        format!("{hash}  {file_name}\n").as_bytes()
    )?;

    let size_path = PathBuf::from(format!("{}.size", archive.display()));
    let compressed = fs::metadata(archive)?.len();
    // Only trust a previous `.size` that is a regular file; never follow a
    // symlink the build may have left in the output directory.
    let previous_install = fs::symlink_metadata(&size_path)
        .ok()
        .filter(|meta| meta.file_type().is_file())
        .and_then(|_| fs::read_to_string(&size_path).ok())
        .and_then(|content| {
            content.lines().find_map(|line| {
                line.strip_prefix("install:")
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .unwrap_or(0);
    replace_file_contents(
        &size_path,
        format!(
            "down: {compressed}\ninstall: {}\n",
            previous_install + added_bytes
        )
        .as_bytes()
    )?;
    Ok(())
}

/// Atomically replaces `path` with a new regular file holding `contents`.
///
/// The data goes to a fresh temporary file in the same directory, which is
/// then renamed over `path`. A rename replaces a symlink at `path` instead of
/// following it, so a link planted by the isolated build cannot redirect the
/// write to another host file.
///
/// # Errors
///
/// Returns an error if the temporary file cannot be created, written or
/// renamed into place.
fn replace_file_contents(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write as _;

    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", path.display()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".zoi-sidecar-")
        .tempfile_in(parent)?;
    temp.write_all(contents)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| anyhow!(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The output of a build of `demo` 1.0.0, whose archives go to `dest`.
    fn output(dest: &Path) -> IsolatedOutput {
        IsolatedOutput {
            scratch: ScratchDir::create("zoi-output-").expect("scratch dir"),
            dest: dest.to_path_buf(),
            stems: BTreeSet::from(["demo-1.0.0-1".to_string()]),
            recipe_digest: None
        }
    }

    #[test]
    fn archives_of_other_packages_are_refused() {
        let dest = tempfile::tempdir().expect("tempdir");
        let other = dest.path().join("openssl-3.0.0-1-linux-amd64.zpa");
        fs::write(&other, "published").expect("other archive");

        for name in [
            "openssl-3.0.0-1-linux-amd64.zpa",
            "demo-1.0.0-2-linux-amd64.zpa",
            "demo-1.0.0-10-linux-amd64.zpa",
            "demo-extra-1.0.0-1-linux-amd64.zpa",
            "notes.txt"
        ] {
            let output = output(dest.path());
            fs::write(output.path().join("demo-1.0.0-1-linux-amd64.zpa"), "")
                .expect("own archive");
            fs::write(output.path().join(name), "planted").expect("planted");
            let error = output
                .deliver(None, types::SignMode::Embed)
                .expect_err("a planted file must be refused");
            assert!(error.to_string().contains(name), "{error}");
        }
        assert_eq!(fs::read(&other).expect("read"), b"published");
        assert_eq!(fs::read_dir(dest.path()).expect("list").count(), 1);
    }

    #[test]
    fn own_archives_replace_earlier_ones_with_their_signatures() {
        let dest = tempfile::tempdir().expect("tempdir");
        let archive = "demo-1.0.0-1-linux-amd64.dev.zpa";
        for name in [archive.to_string(), format!("{archive}.sig")] {
            fs::write(dest.path().join(name), "old").expect("old file");
        }
        let output = output(dest.path());
        for name in [
            archive.to_string(),
            format!("{archive}.hash"),
            "demo-1.0.0-1.zsa".to_string()
        ] {
            fs::write(output.path().join(name), "new").expect("new file");
        }
        output
            .deliver(None, types::SignMode::Embed)
            .expect("deliver");
        let read = |name: &str| fs::read(dest.path().join(name));
        assert_eq!(read(archive).expect("archive"), b"new");
        assert!(read(&format!("{archive}.hash")).is_ok());
        assert!(read("demo-1.0.0-1.zsa").is_ok());
        assert!(read(&format!("{archive}.sig")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_in_the_output_are_refused() {
        let dest = tempfile::tempdir().expect("tempdir");
        let host = dest.path().join("host-file");
        fs::write(&host, "host").expect("host file");
        let output = output(dest.path());
        std::os::unix::fs::symlink(
            &host,
            output.path().join("demo-1.0.0-1-linux-amd64.zpa")
        )
        .expect("symlink");
        assert!(output.deliver(None, types::SignMode::Embed).is_err());
        assert_eq!(fs::read(&host).expect("read"), b"host");
    }

    #[cfg(unix)]
    #[test]
    fn sidecar_refresh_replaces_planted_symlinks_without_following_them() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let out = tempfile::tempdir().expect("tempdir");
        let host = tempfile::tempdir().expect("tempdir");
        let victim = host.path().join("victim");
        fs::write(&victim, "install: 7\nhost data\n").expect("write victim");

        let archive = out.path().join("pkg-1.0.0-linux-amd64.zpa");
        fs::write(&archive, b"archive bytes").expect("write archive");
        symlink(&victim, out.path().join("pkg-1.0.0-linux-amd64.zpa.hash"))
            .expect("symlink hash");
        symlink(&victim, out.path().join("pkg-1.0.0-linux-amd64.zpa.size"))
            .expect("symlink size");

        super::refresh_sidecars(&archive, 10).expect("refresh sidecars");

        assert_eq!(
            fs::read_to_string(&victim).expect("read victim"),
            "install: 7\nhost data\n",
            "the host file behind the symlink must be untouched"
        );
        for ext in ["hash", "size"] {
            let sidecar =
                out.path().join(format!("pkg-1.0.0-linux-amd64.zpa.{ext}"));
            let meta = fs::symlink_metadata(&sidecar).expect("sidecar meta");
            assert!(meta.file_type().is_file(), "{ext} must be a regular file");
        }
        // A symlinked `.size` is not trusted as the previous install size.
        let size = fs::read_to_string(
            out.path().join("pkg-1.0.0-linux-amd64.zpa.size")
        )
        .expect("read size");
        assert!(size.contains("install: 10\n"), "{size}");
    }
}
