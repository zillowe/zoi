//! `AppStream` catalogs: what GNOME Software and KDE Discover show about a
//! registry's applications.
//!
//! Software centers do not read package metadata. They read `AppStream`
//! catalog data (names, summaries, icons, screenshots, categories of the
//! applications, fonts, codecs and add-ons packages ship), whose components
//! name the package installing them (`<pkgname>`), and install that package
//! through `PackageKit` (on `ZoiOS`, `zoid`).
//!
//! A registry publishes its catalog the way it publishes its file lists
//! (see [`crate::index`]): `index/appstream/catalog.json` (or
//! `index/appstream/<platform>.json`) in its tree names the compressed catalog
//! and an icons tarball with their sizes and SHA-512, so they are covered by
//! the registry's signature like the recipes, and the files themselves are
//! fetched from wherever the pointer says. See `docs/repositories.mdx`.
//!
//! `zoi sync` installs it system-wide where `AppStream` looks for catalog
//! data downloaded at run time, under `/var/lib/swcatalog`:
//! `xml/zoi-<handle>.xml.gz` and `icons/<handle>/<size>/`. The catalog's
//! origin must be the registry's handle, since `AppStream` finds a
//! component's cached icons under `icons/<origin>/`, so no registry can put
//! icons where another's go. `AppStream` reads no per-user catalog
//! directories, so a user-scope sync installs nothing.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use colored::Colorize;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use zoi_core::{sysroot, types, utils as core_utils};

use crate::index::{self, FileListsRef};

/// The directory of the registry tree the catalog pointer lives in.
pub const APPSTREAM_DIR: &str = "index/appstream";

/// The pointer read when there is none for the client's platform.
pub const DEFAULT_POINTER: &str = "catalog.json";

/// The pointer format this Zoi reads.
pub const CATALOG_FORMAT: u32 = 1;

/// Where catalogs are installed system-wide (before any sysroot): the
/// `AppStream` location for catalog data a package manager downloads, next to
/// `/usr/share/swcatalog` (shipped by packages) and `/var/cache/swcatalog`.
pub const SWCATALOG_DIR: &str = "/var/lib/swcatalog";

/// The file marking an icon directory as installed by Zoi, holding the
/// digests of the catalog and icons it was installed from.
pub const OWNER_MARKER: &str = ".zoi-catalog";

/// The largest catalog downloaded, compressed.
const MAX_CATALOG_BYTES: u64 = 256 * 1024 * 1024;

/// The largest icons tarball downloaded, compressed.
const MAX_ICONS_BYTES: u64 = 512 * 1024 * 1024;

/// The largest single icon unpacked.
const MAX_ICON_BYTES: u64 = 4 * 1024 * 1024;

/// The most icon data unpacked from one tarball.
const MAX_ICONS_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// How much of the decompressed catalog is read to find its root element.
const CATALOG_HEAD_BYTES: u64 = 64 * 1024;

/// What a registry tree says about its `AppStream` catalog
/// (`index/appstream/catalog.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPointer {
    /// Format version, [`CATALOG_FORMAT`].
    pub format: u32,
    /// The catalog's origin, which must be the registry's handle.
    pub origin: String,
    /// The platform whose archives the catalog was composed from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// What composed it (`appstreamcli 1.1.3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
    /// The catalog: `AppStream` catalog XML, gzip-compressed.
    pub catalog: FileListsRef,
    /// Its cached icons: a gzip-compressed tarball of `<size>/<file>.png`
    /// (`64x64/org.gnome.TextEditor.png`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icons: Option<FileListsRef>
}

/// The pointer files a client looks for, relative to the registry root, in
/// order: its platform's, then the default one.
#[must_use]
pub fn pointer_rel_paths(platform: &str) -> [String; 2] {
    [
        format!("{APPSTREAM_DIR}/{platform}.json"),
        format!("{APPSTREAM_DIR}/{DEFAULT_POINTER}")
    ]
}

/// Parses a catalog pointer.
///
/// # Errors
///
/// Returns an error if it is not valid JSON or not of this format.
pub fn parse_pointer(text: &str) -> Result<CatalogPointer> {
    let pointer: CatalogPointer = serde_json::from_str(text)?;
    if pointer.format != CATALOG_FORMAT {
        bail!(
            "catalog format {} is not supported (this Zoi reads \
             {CATALOG_FORMAT})",
            pointer.format
        );
    }
    Ok(pointer)
}

/// The catalog pointer the registry at `registry_root` publishes for
/// `platform`; `None` when it publishes none.
///
/// # Errors
///
/// Returns an error if a pointer exists but cannot be read or parsed.
pub fn read_pointer(
    registry_root: &Path,
    platform: &str
) -> Result<Option<CatalogPointer>> {
    for rel in pointer_rel_paths(platform) {
        let path = registry_root.join(&rel);
        match fs::read_to_string(&path) {
            Ok(text) => {
                return parse_pointer(&text)
                    .with_context(|| format!("reading {rel}"))
                    .map(Some);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("reading {rel}"))
        }
    }
    Ok(None)
}

/// Where the catalog of one registry is installed under a catalog root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPaths {
    /// The catalog: `<root>/xml/zoi-<handle>.xml.gz`.
    pub xml: PathBuf,
    /// Its icons: `<root>/icons/<handle>`, `AppStream`'s
    /// `icons/<origin>`.
    pub icons: PathBuf
}

impl CatalogPaths {
    /// The paths for registry `handle` under `root`.
    #[must_use]
    pub fn new(root: &Path, handle: &str) -> Self {
        Self {
            xml: root.join("xml").join(format!("zoi-{handle}.xml.gz")),
            icons: root.join("icons").join(handle)
        }
    }
}

/// The system catalog root, `/var/lib/swcatalog` inside the sysroot when
/// one is set.
#[must_use]
pub fn system_root() -> PathBuf {
    sysroot::apply_sysroot(SWCATALOG_DIR)
}

/// Whether a sync in `scope` installs catalogs: on Linux, for the system,
/// as root (or into a sysroot). `AppStream` has no per-user catalog
/// location, and a user cannot write the system one.
#[must_use]
pub fn applies(scope: types::Scope) -> bool {
    cfg!(target_os = "linux")
        && scope == types::Scope::System
        && (core_utils::is_admin() || sysroot::get_sysroot().is_some())
}

/// The `origin` of an `AppStream` catalog (gzip-compressed XML): the
/// attribute of its root `<components>` element.
///
/// # Errors
///
/// Returns an error if the data is not gzip, or has no such element or
/// attribute near its start.
pub fn catalog_origin(gz: &[u8]) -> Result<String> {
    let mut head = Vec::new();
    // A catalog cut short here is fine: only its start is read.
    let _ = GzDecoder::new(gz)
        .take(CATALOG_HEAD_BYTES)
        .read_to_end(&mut head);
    if head.is_empty() {
        bail!("the catalog is not gzip-compressed XML");
    }
    let text = String::from_utf8_lossy(&head);
    let start = text
        .find("<components")
        .ok_or_else(|| anyhow!("the catalog has no <components> element"))?;
    let tag = text
        .get(start..)
        .and_then(|rest| rest.find('>').and_then(|end| rest.get(..end)))
        .ok_or_else(|| anyhow!("the catalog's <components> is cut short"))?;
    attribute(tag, "origin")
        .ok_or_else(|| anyhow!("the catalog's <components> has no origin"))
}

/// The value of attribute `name` in the start tag `tag` (`<a b="c"`).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(pos) = rest.find(name) {
        let before = rest.get(..pos)?.chars().last();
        let after = rest.get(pos + name.len()..)?.trim_start();
        rest = rest.get(pos + name.len()..)?;
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|q| matches!(q, '"' | '\''))?;
        let value = value.get(1..)?;
        return value
            .find(quote)
            .and_then(|end| value.get(..end))
            .map(str::to_string);
    }
    None
}

/// Whether `name` is an `AppStream` icon size directory: `64x64`,
/// `128x128@2`.
fn is_size_dir(name: &str) -> bool {
    let (size, scale) = match name.split_once('@') {
        Some((size, scale)) => (size, Some(scale)),
        None => (name, None)
    };
    let digits =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    size.split_once('x')
        .is_some_and(|(w, h)| digits(w) && digits(h))
        && scale.is_none_or(digits)
}

/// Whether `name` is a cached icon's file name: a PNG named after its
/// component, without path or hidden-file tricks.
fn is_icon_name(name: &str) -> bool {
    // Lower-case `.png` only: that is what AppStream looks up.
    !name.starts_with('.')
        && name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext == "png")
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+')
        })
}

/// Unpacks an icons tarball (gzip-compressed, `<size>/<file>.png`) into
/// `dest`. Anything else in it (other paths, links, devices) is refused, so
/// a tarball cannot write outside `dest`. Returns how many icons it
/// unpacked.
///
/// # Errors
///
/// Returns an error if the tarball is invalid, holds anything but icons, or
/// cannot be written.
pub fn unpack_icons(tar_gz: &[u8], dest: &Path) -> Result<usize> {
    let mut archive = tar::Archive::new(GzDecoder::new(tar_gz));
    let mut count = 0;
    let mut total: u64 = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => parts.push(
                    part.to_str()
                        .ok_or_else(|| {
                            anyhow!("{}: not UTF-8", path.display())
                        })?
                        .to_string()
                ),
                _ => bail!("{}: not inside the icon directory", path.display())
            }
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            match parts.as_slice() {
                [] => continue,
                [size] if is_size_dir(size) => continue,
                _ => bail!("{}: not an icon size directory", path.display())
            }
        }
        if !kind.is_file() {
            bail!("{}: only plain files are accepted", path.display());
        }
        let [size, name] = parts.as_slice() else {
            bail!("{}: not <size>/<icon>.png", path.display());
        };
        if !is_size_dir(size) || !is_icon_name(name) {
            bail!("{}: not <size>/<icon>.png", path.display());
        }
        let bytes = entry.size();
        if bytes > MAX_ICON_BYTES {
            bail!("{}: larger than {MAX_ICON_BYTES} bytes", path.display());
        }
        total += bytes;
        if total > MAX_ICONS_TOTAL_BYTES {
            bail!(
                "the icons add up to more than {MAX_ICONS_TOTAL_BYTES} bytes"
            );
        }
        let dir = dest.join(size);
        fs::create_dir_all(&dir)?;
        let mut data = Vec::new();
        entry.by_ref().take(MAX_ICON_BYTES).read_to_end(&mut data)?;
        fs::write(dir.join(name), data)?;
        count += 1;
    }
    Ok(count)
}

/// What [`install_catalog`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The registry publishes no catalog, and none was installed.
    Absent,
    /// The installed catalog is the published one.
    Unchanged,
    /// The published catalog was installed.
    Installed,
    /// The registry no longer publishes a catalog; the installed one was
    /// removed.
    Removed
}

/// The content of the [`OWNER_MARKER`] for a catalog and its icons.
fn stamp(catalog_sha512: &str, icons_sha512: Option<&str>) -> String {
    format!(
        "catalog {catalog_sha512}\nicons {}\n",
        icons_sha512.unwrap_or("-")
    )
}

/// Installs the `AppStream` catalog the registry `handle`, synced at
/// `registry_root`, publishes for `platform` under the catalog root `root`
/// (see [`CatalogPaths`]), or removes the installed one when it publishes
/// none any more. Nothing is downloaded when the installed catalog is the
/// published one.
///
/// # Errors
///
/// Returns an error if the pointer is invalid, the catalog or icons cannot
/// be fetched or do not match their digests, the catalog's origin is not
/// `handle`, or the files cannot be written. The installed catalog is then
/// left as it was.
pub fn install_catalog(
    handle: &str,
    registry_root: &Path,
    root: &Path,
    platform: &str
) -> Result<Outcome> {
    core_utils::validate_registry_handle(handle)?;
    let paths = CatalogPaths::new(root, handle);
    let Some(pointer) = read_pointer(registry_root, platform)? else {
        return Ok(if remove_catalog(root, handle)? {
            Outcome::Removed
        } else {
            Outcome::Absent
        });
    };
    if pointer.origin != handle {
        bail!(
            "the catalog's origin '{}' is not the registry's handle '{handle}'",
            pointer.origin
        );
    }
    let catalog_location =
        index::locate_file_lists(registry_root, &pointer.catalog)
            .ok_or_else(|| anyhow!("the catalog's location is not valid"))?;
    let icons_location = pointer
        .icons
        .as_ref()
        .map(|icons| {
            index::locate_file_lists(registry_root, icons)
                .ok_or_else(|| anyhow!("the icons' location is not valid"))
        })
        .transpose()?;
    let stamp = stamp(
        &catalog_location.sha512,
        icons_location.as_ref().map(|l| l.sha512.as_str())
    );
    let marker = paths.icons.join(OWNER_MARKER);
    if paths.xml.is_file()
        && fs::read_to_string(&marker).is_ok_and(|s| s == stamp)
    {
        return Ok(Outcome::Unchanged);
    }
    if paths.icons.exists() && !marker.is_file() {
        bail!(
            "{} exists and was not installed by Zoi; not replacing it",
            paths.icons.display()
        );
    }

    let catalog = index::fetch_verified(&catalog_location, MAX_CATALOG_BYTES)?;
    let origin = catalog_origin(&catalog)?;
    if origin != handle {
        bail!(
            "the catalog's origin '{origin}' is not the registry's handle \
             '{handle}'"
        );
    }
    let icons = icons_location
        .as_ref()
        .map(|l| index::fetch_verified(l, MAX_ICONS_BYTES))
        .transpose()?;

    // The icons go into a fresh directory first, which then replaces the
    // installed one, so a failure leaves that as it was.
    let icons_parent = root.join("icons");
    fs::create_dir_all(&icons_parent)?;
    let staging = icons_parent.join(format!(".zoi-{handle}.new"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let unpacked = icons
        .as_deref()
        .map_or(Ok(0), |bytes| unpack_icons(bytes, &staging))
        .and_then(|_| {
            fs::write(staging.join(OWNER_MARKER), &stamp)?;
            Ok(())
        });
    if let Err(e) = unpacked {
        let _ = fs::remove_dir_all(&staging);
        return Err(e.context("unpacking the catalog's icons"));
    }

    let xml_dir = root.join("xml");
    fs::create_dir_all(&xml_dir)?;
    let partial = xml_dir.join(format!(".zoi-{handle}.xml.gz.partial"));
    fs::write(&partial, &catalog)?;

    // The icons last: their stamp tells that all of it is in place.
    fs::rename(&partial, &paths.xml)?;
    if paths.icons.exists() {
        fs::remove_dir_all(&paths.icons)?;
    }
    fs::rename(&staging, &paths.icons)?;
    Ok(Outcome::Installed)
}

/// Removes the catalog of registry `handle` installed under `root`, and
/// its icons when Zoi installed them. Returns whether anything was removed.
///
/// # Errors
///
/// Returns an error if the handle is invalid or the files cannot be
/// removed.
pub fn remove_catalog(root: &Path, handle: &str) -> Result<bool> {
    core_utils::validate_registry_handle(handle)?;
    let paths = CatalogPaths::new(root, handle);
    let mut removed = false;
    if paths.xml.is_file() {
        fs::remove_file(&paths.xml)?;
        removed = true;
    }
    if paths.icons.join(OWNER_MARKER).is_file() {
        fs::remove_dir_all(&paths.icons)?;
        removed = true;
    }
    Ok(removed)
}

/// The handles of the registries whose catalogs are installed under
/// `root`.
#[must_use]
pub fn installed_handles(root: &Path) -> Vec<String> {
    let mut handles = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("xml")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(handle) = name
                .strip_prefix("zoi-")
                .and_then(|n| n.strip_suffix(".xml.gz"))
            {
                handles.push(handle.to_string());
            }
        }
    }
    if let Ok(entries) = fs::read_dir(root.join("icons")) {
        for entry in entries.flatten() {
            if entry.path().join(OWNER_MARKER).is_file() {
                handles.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    handles.retain(|h| core_utils::validate_registry_handle(h).is_ok());
    handles.sort();
    handles.dedup();
    handles
}

/// Has `AppStream` rebuild its cache, so software centers see a changed
/// catalog without waiting for their own check, when `appstreamcli` is
/// installed. Not for a sysroot: the cache belongs to the running system.
pub fn refresh_cache(verbose: bool) {
    if sysroot::get_sysroot().is_some()
        || !core_utils::command_exists("appstreamcli")
    {
        return;
    }
    let output = Command::new("appstreamcli")
        .args(["refresh-cache", "--force"])
        .stdin(Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => {
            if verbose {
                println!("Refreshed the AppStream cache.");
            }
        }
        Ok(out) => eprintln!(
            "{} appstreamcli refresh-cache failed: {}",
            "Warning:".yellow(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => eprintln!(
            "{} Could not run appstreamcli refresh-cache: {e}",
            "Warning:".yellow()
        )
    }
}

/// After a sync in `scope`: installs the catalog each synced registry
/// (`handle`, tree under `db_root`) publishes, removes those of registries
/// not in `configured` any more, and refreshes `AppStream`'s cache when any
/// changed. Failures are reported, never fatal: a registry's packages do
/// not depend on its catalog.
pub fn sync_catalogs(
    db_root: &Path,
    synced: &[String],
    configured: &[String],
    scope: types::Scope,
    verbose: bool
) {
    if !applies(scope) {
        return;
    }
    let root = system_root();
    let platform = core_utils::get_platform().unwrap_or_default();
    let mut changed = false;
    for handle in synced {
        match install_catalog(handle, &db_root.join(handle), &root, &platform) {
            Ok(Outcome::Installed) => {
                changed = true;
                println!(
                    "{} Installed the AppStream catalog of registry '{handle}'",
                    "::".bold().blue()
                );
            }
            Ok(Outcome::Removed) => changed = true,
            Ok(Outcome::Absent | Outcome::Unchanged) => {}
            Err(e) => eprintln!(
                "{} Could not install the AppStream catalog of registry \
                 '{handle}': {e:#}",
                "Warning:".yellow()
            )
        }
    }
    for handle in installed_handles(&root) {
        if configured.contains(&handle) || synced.contains(&handle) {
            continue;
        }
        match remove_catalog(&root, &handle) {
            Ok(removed) => changed |= removed,
            Err(e) => eprintln!(
                "{} Could not remove the AppStream catalog of registry \
                 '{handle}': {e:#}",
                "Warning:".yellow()
            )
        }
    }
    if changed {
        refresh_cache(verbose);
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for catalog pointers, origins, icons and installation.

    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use zoi_core::hash;

    use super::*;

    /// The fixture catalog: two components of one origin, as
    /// `appstreamcli compose` writes them with Zoi package names.
    const FIXTURE: &str =
        include_str!("../tests/fixtures/appstream/zoidberg.xml");

    /// `bytes`, gzip-compressed.
    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).expect("gzip");
        encoder.finish().expect("gzip")
    }

    /// A gzip-compressed tarball of `(path, content)` files.
    fn icons_tarball(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder =
            tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            // Written as given: the tar crate would refuse the hostile
            // names these tests need.
            for (dst, src) in
                header.as_old_mut().name.iter_mut().zip(path.bytes())
            {
                *dst = src;
            }
            header.set_cksum();
            builder.append(&header, *content).expect("append");
        }
        builder.into_inner().expect("tar").finish().expect("gzip")
    }

    /// The SHA-512 of `bytes`, hex.
    fn sha512(bytes: &[u8]) -> String {
        let digest = hash::bytes_digest(bytes);
        digest
            .strip_prefix("sha512-")
            .map_or(digest.clone(), str::to_string)
    }

    /// Writes a registry tree publishing `catalog` and `icons` in the tree
    /// under `index/appstream/`, with origin `origin`.
    fn registry(
        dir: &Path,
        origin: &str,
        catalog: &[u8],
        icons: Option<&[u8]>
    ) {
        let appstream = dir.join(APPSTREAM_DIR);
        fs::create_dir_all(&appstream).expect("mkdir");
        fs::write(appstream.join("zoidberg.xml.gz"), catalog).expect("write");
        let mut pointer = serde_json::json!({
            "format": 1,
            "origin": origin,
            "catalog": {
                "path": "index/appstream/zoidberg.xml.gz",
                "sha512": sha512(catalog),
                "size": catalog.len()
            },
            "units": { "main/htop": "abc" }
        });
        if let Some(icons) = icons {
            fs::write(appstream.join("icons.tar.gz"), icons).expect("write");
            pointer.as_object_mut().expect("object").insert(
                "icons".to_string(),
                serde_json::json!({
                "path": "index/appstream/icons.tar.gz",
                "sha512": sha512(icons),
                "size": icons.len()
                })
            );
        }
        fs::write(appstream.join(DEFAULT_POINTER), pointer.to_string())
            .expect("write");
    }

    #[test]
    fn the_fixture_names_zoi_packages() {
        assert!(FIXTURE.contains("<pkgname>gnome-text-editor</pkgname>"));
        assert!(FIXTURE.contains("<pkgname>audit:plugins</pkgname>"));
        assert_eq!(
            catalog_origin(&gzip(FIXTURE.as_bytes())).as_deref().ok(),
            Some("zoidberg")
        );
    }

    #[test]
    fn origins_are_read_from_the_root_element_only() {
        let catalog = |s: &str| {
            catalog_origin(&gzip(s.as_bytes())).map_err(|e| e.to_string())
        };
        assert_eq!(
            catalog(
                "<?xml version=\"1.0\"?>\n<components version='1.0' \
                 origin='zoidberg'>"
            ),
            Ok("zoidberg".to_string())
        );
        // An attribute merely ending in "origin" is not it.
        assert!(catalog("<components xorigin=\"x\">").is_err());
        assert!(catalog("<component origin=\"x\">").is_err());
        assert!(catalog_origin(b"not gzip").is_err());
    }

    #[test]
    fn pointers_of_another_format_are_refused() {
        assert!(
            parse_pointer(
                r#"{"format":2,"origin":"z","catalog":{"sha512":"a","size":1}}"#
            )
            .is_err()
        );
        let pointer = parse_pointer(
            r#"{"format":1,"origin":"z","catalog":{"url":"https://x/c.xml.gz","sha512":"a","size":1},"units":{}}"#
        )
        .expect("pointer");
        assert_eq!(pointer.origin, "z");
        assert!(pointer.icons.is_none());
    }

    #[test]
    fn the_platform_pointer_comes_first() {
        assert_eq!(
            pointer_rel_paths("linux-arm64"),
            [
                "index/appstream/linux-arm64.json".to_string(),
                "index/appstream/catalog.json".to_string()
            ]
        );
    }

    #[test]
    fn catalogs_install_under_the_handle() {
        let root = Path::new("/var/lib/swcatalog");
        let paths = CatalogPaths::new(root, "zoidberg");
        assert_eq!(
            paths.xml,
            Path::new("/var/lib/swcatalog/xml/zoi-zoidberg.xml.gz")
        );
        assert_eq!(paths.icons, Path::new("/var/lib/swcatalog/icons/zoidberg"));
    }

    #[test]
    fn icon_tarballs_hold_only_icons() {
        let dir = tempfile::tempdir().expect("tempdir");
        let good = icons_tarball(&[
            ("64x64/org.gnome.TextEditor.png", b"png"),
            ("./128x128@2/org.gnome.TextEditor.png", b"png2")
        ]);
        assert_eq!(unpack_icons(&good, dir.path()).expect("unpack"), 2);
        assert!(
            dir.path()
                .join("128x128@2/org.gnome.TextEditor.png")
                .is_file()
        );
        for bad in [
            "64x64/../../escape.png",
            "escape.png",
            "64x64/sub/x.png",
            "64x64/.hidden.png",
            "64x64/x.svg",
            "large/x.png"
        ] {
            let tarball = icons_tarball(&[(bad, b"png")]);
            let target = tempfile::tempdir().expect("tempdir");
            assert!(unpack_icons(&tarball, target.path()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_catalog_is_installed_updated_and_removed() {
        let tree = tempfile::tempdir().expect("tempdir");
        let root = tempfile::tempdir().expect("tempdir");
        let catalog = gzip(FIXTURE.as_bytes());
        let icons = icons_tarball(&[("64x64/org.gnome.TextEditor.png", b"a")]);
        registry(tree.path(), "zoidberg", &catalog, Some(&icons));

        let install = || {
            install_catalog("zoidberg", tree.path(), root.path(), "linux-amd64")
                .expect("install")
        };
        assert_eq!(install(), Outcome::Installed);
        let paths = CatalogPaths::new(root.path(), "zoidberg");
        assert_eq!(fs::read(&paths.xml).expect("xml"), catalog);
        assert!(paths.icons.join("64x64/org.gnome.TextEditor.png").is_file());
        assert_eq!(installed_handles(root.path()), vec!["zoidberg"]);
        assert_eq!(install(), Outcome::Unchanged);

        // A new catalog replaces the icons as a whole.
        let icons = icons_tarball(&[("64x64/org.kde.kate.png", b"b")]);
        registry(tree.path(), "zoidberg", &catalog, Some(&icons));
        assert_eq!(install(), Outcome::Installed);
        assert!(paths.icons.join("64x64/org.kde.kate.png").is_file());
        assert!(!paths.icons.join("64x64/org.gnome.TextEditor.png").exists());

        // Publishing none any more removes it.
        fs::remove_dir_all(tree.path().join(APPSTREAM_DIR)).expect("rm");
        assert_eq!(install(), Outcome::Removed);
        assert!(!paths.xml.exists() && !paths.icons.exists());
        assert_eq!(install(), Outcome::Absent);
    }

    #[test]
    fn catalogs_of_another_origin_are_refused() {
        let tree = tempfile::tempdir().expect("tempdir");
        let root = tempfile::tempdir().expect("tempdir");
        let catalog = gzip(FIXTURE.as_bytes());
        // The pointer claims the handle, the catalog another origin.
        registry(tree.path(), "other", &catalog, None);
        assert!(
            install_catalog("other", tree.path(), root.path(), "linux-amd64")
                .is_err()
        );
        // The pointer claims another registry's origin.
        assert!(
            install_catalog("mine", tree.path(), root.path(), "linux-amd64")
                .is_err()
        );
        assert_eq!(installed_handles(root.path()), Vec::<String>::new());
    }

    #[test]
    fn a_catalog_that_does_not_match_its_digest_is_refused() {
        let tree = tempfile::tempdir().expect("tempdir");
        let root = tempfile::tempdir().expect("tempdir");
        registry(tree.path(), "zoidberg", &gzip(FIXTURE.as_bytes()), None);
        fs::write(
            tree.path().join("index/appstream/zoidberg.xml.gz"),
            gzip(b"<components origin=\"zoidberg\">")
        )
        .expect("write");
        assert!(
            install_catalog(
                "zoidberg",
                tree.path(),
                root.path(),
                "linux-amd64"
            )
            .is_err()
        );
        assert!(!CatalogPaths::new(root.path(), "zoidberg").xml.exists());
    }

    #[test]
    fn icons_zoi_did_not_install_are_left_alone() {
        let tree = tempfile::tempdir().expect("tempdir");
        let root = tempfile::tempdir().expect("tempdir");
        let theirs = root.path().join("icons/zoidberg/64x64");
        fs::create_dir_all(&theirs).expect("mkdir");
        registry(tree.path(), "zoidberg", &gzip(FIXTURE.as_bytes()), None);
        assert!(
            install_catalog(
                "zoidberg",
                tree.path(),
                root.path(),
                "linux-amd64"
            )
            .is_err()
        );
        assert!(!remove_catalog(root.path(), "zoidberg").expect("remove"));
        assert!(theirs.is_dir());
    }
}
