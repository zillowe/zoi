//! Reading pooled `.zpa` archives, and the deltas between them.
//!
//! A delta makes a newer build of an archive from an older one. What is in it
//! and how it is applied is in [`crate::delta_bundle`]; the archive that it
//! makes is written and checked here.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, anyhow};
use colored::Colorize;
use tar::Archive;
use zoi_core::types::PooledZpaManifest;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::installed_base::Base;
use crate::predecessor::BuiltFile;

/// The size from which an object counts as large (see [`new_objects`]).
const LARGE_OBJECT: u64 = 4 << 20;

/// The largest part of an archive's size, in percent, that a delta to it is
/// worth publishing and downloading at: applying one takes time, and it can
/// fail.
pub const MAX_PERCENT: u64 = 80;

/// Whether deltas of `size` bytes together are clearly smaller than the
/// archive of `whole` bytes they make.
#[must_use]
pub fn is_worth_it(size: u64, whole: u64) -> bool {
    size.saturating_mul(100) <= whole.saturating_mul(MAX_PERCENT)
}

/// Told how much of a delta is applied: what is done, and what there is to do
/// in all. It comes from several threads.
pub type Report<'a> = &'a (dyn Fn(u64, u64) + Sync);

/// Counts how much of a delta is applied.
pub(crate) struct Progress<'a> {
    /// What is done.
    done: AtomicU64,
    /// What there is to do.
    total: u64,
    /// Who is told.
    report: Report<'a>
}

impl<'a> Progress<'a> {
    /// Nothing done of `total`.
    pub(crate) fn new(total: u64, report: Report<'a>) -> Self {
        Self {
            done: AtomicU64::new(0),
            total,
            report
        }
    }

    /// `more` is done.
    pub(crate) fn add(&self, more: u64) {
        let done = self.done.fetch_add(more, Ordering::Relaxed) + more;
        (self.report)(done.min(self.total), self.total);
    }
}

/// Everything needed from a `.zpa` to diff or rebuild it.
pub(crate) struct ZpaContents {
    /// The pooled manifest describing content hashes and file mappings.
    pub(crate) manifest: PooledZpaManifest,
    /// The exact `manifest.json` bytes from the archive. These are what an
    /// embedded `manifest.sig` signs (and they may carry keys the struct does
    /// not model, such as the `.pkg.lua` digest), so they must travel
    /// verbatim rather than be re-serialized.
    pub(crate) manifest_raw: Vec<u8>,
    /// Pool hash (without prefix) to raw bytes.
    pub(crate) pool: BTreeMap<String, Vec<u8>>,
    /// Non-pool, non-manifest entries (e.g. `.pkg.lua`), by entry name.
    pub(crate) extras: BTreeMap<String, Vec<u8>>,
    /// Embedded `manifest.sig` signature, if present.
    pub(crate) embedded_sig: Option<Vec<u8>>
}

/// Streams a `.zpa` archive and collects its manifest, pool contents and
/// extra entries.
pub(crate) fn read_zpa(path: &Path) -> Result<ZpaContents> {
    read_parts(path, true)
}

/// Does the work of [`read_zpa`]; the contents of the pool are only kept
/// `with_pool`.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, has an entry escaping its
/// root, or not exactly one manifest at its root.
pub(crate) fn read_parts(path: &Path, with_pool: bool) -> Result<ZpaContents> {
    let file = File::open(path)?;
    let decoder = ZstdDecoder::new(file)?;
    let mut archive = Archive::new(decoder);

    let mut manifest_json: Option<Vec<u8>> = None;
    let mut pool = BTreeMap::new();
    let mut extras = BTreeMap::new();
    let mut embedded_sig: Option<Vec<u8>> = None;

    for entry in archive.entries()? {
        let mut entry = entry?;
        let entry_path = entry.path()?.into_owned();
        let name = normalized_entry_name(&entry_path).ok_or_else(|| {
            anyhow!(
                "Archive '{}' contains an entry escaping its root: {}",
                path.display(),
                entry_path.display()
            )
        })?;

        // The manifest and its signature are only meaningful at the archive
        // root, exactly once. Accepting nested or repeated copies would let
        // the copy carried forward differ from the one the installer reads.
        let file_name = Path::new(&name)
            .file_name()
            .map(|f| f.to_string_lossy().to_string());
        if matches!(
            file_name.as_deref(),
            Some("manifest.json" | "manifest.sig")
        ) {
            if name != "manifest.json" && name != "manifest.sig" {
                return Err(anyhow!(
                    "Archive '{}' contains a nested '{name}' entry",
                    path.display()
                ));
            }
            if !entry.header().entry_type().is_file() {
                return Err(anyhow!(
                    "Archive '{}' entry '{name}' is not a regular file",
                    path.display()
                ));
            }
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            let slot = if name == "manifest.json" {
                &mut manifest_json
            } else {
                &mut embedded_sig
            };
            if slot.is_some() {
                return Err(anyhow!(
                    "Archive '{}' contains more than one '{name}' entry",
                    path.display()
                ));
            }
            *slot = Some(data);
            continue;
        }

        if !with_pool && name.starts_with("pool/") {
            continue;
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;

        if let Some(rest) = name.strip_prefix("pool/") {
            let file_name = Path::new(rest)
                .file_name()
                .map(|f| f.to_string_lossy().to_string());
            // Pool objects are keyed by their full digest, `sha512-<hex>`
            // (or `sha256-<hex>` in archives built before), exactly as the
            // manifest names them.
            if let Some(key) =
                file_name.filter(|f| zoi_core::hash::parse_digest(f).is_some())
            {
                pool.insert(key, data);
                continue;
            }
        }
        if !name.is_empty() {
            extras.insert(name, data);
        }
    }

    let manifest_raw = manifest_json.ok_or_else(|| {
        anyhow!("No manifest.json found in '{}'", path.display())
    })?;
    let manifest = serde_json::from_slice(&manifest_raw)?;

    Ok(ZpaContents {
        manifest,
        manifest_raw,
        pool,
        extras,
        embedded_sig
    })
}

/// The pooled manifest of the `.zpa` at `path`, without keeping its pool in
/// memory (the archive is still read up to the manifest).
///
/// # Errors
///
/// Returns an error if the archive cannot be read or has no valid
/// `manifest.json` at its root.
pub fn read_manifest(path: &Path) -> Result<PooledZpaManifest> {
    let file = File::open(path)?;
    let mut archive = Archive::new(ZstdDecoder::new(file)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let entry_path = entry.path()?.into_owned();
        if normalized_entry_name(&entry_path).as_deref()
            == Some("manifest.json")
            && entry.header().entry_type().is_file()
        {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            return Ok(serde_json::from_slice(&data)?);
        }
    }
    Err(anyhow!("No manifest.json found in '{}'", path.display()))
}

/// The pooled manifest of the `.zpa` at `path`, and its pool: digest
/// (`sha512-<hex>`) to contents.
///
/// # Errors
///
/// Returns an error if the archive cannot be read or has no valid manifest.
pub fn read_manifest_and_pool(
    path: &Path
) -> Result<(PooledZpaManifest, BTreeMap<String, Vec<u8>>)> {
    let contents = read_zpa(path)?;
    Ok((contents.manifest, contents.pool))
}

/// Returns an archive entry's path the way extraction places it: root,
/// prefix and `.` components dropped, `/`-joined. `None` when the path holds
/// a `..` component.
fn normalized_entry_name(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(part) => {
                parts.push(part.to_string_lossy().to_string());
            }
        }
    }
    Some(parts.join("/"))
}

/// The files of the build with `manifest`, for [`Predecessors`]. Those whose
/// contents are not in its pool are left out.
pub(crate) fn built_files(
    manifest: &PooledZpaManifest
) -> impl Iterator<Item = BuiltFile<'_>> {
    manifest
        .mappings
        .values()
        .flat_map(|mapping| mapping.scopes.values())
        .flat_map(|scope| &scope.files)
        .filter_map(|file| {
            Some(BuiltFile {
                dest: &file.dest,
                digest: &file.hash,
                size: manifest.pool.get(&file.hash)?.size
            })
        })
}

/// The objects of the build `new` that the build `old` does not have, each
/// with the first destination it has (`""` for none), in the order of those,
/// but the large ones first: compressing one again takes long, and there is
/// other work to do beside it then.
///
/// A `.zbundle` has them in this order without saying so: never change it.
pub(crate) fn new_objects<'a>(
    old: &PooledZpaManifest,
    new: &'a PooledZpaManifest
) -> Vec<BuiltFile<'a>> {
    let mut first: BTreeMap<&str, &str> = BTreeMap::new();
    for file in built_files(new) {
        first
            .entry(file.digest)
            .and_modify(|dest| *dest = file.dest.min(*dest))
            .or_insert(file.dest);
    }
    let mut objects: Vec<BuiltFile<'_>> = new
        .pool
        .iter()
        .filter(|(digest, _)| !old.pool.contains_key(*digest))
        .map(|(digest, object)| BuiltFile {
            dest: first.get(digest.as_str()).copied().unwrap_or_default(),
            digest,
            size: object.size
        })
        .collect();
    objects.sort_by_key(|object| {
        (object.size < LARGE_OBJECT, object.dest, object.digest)
    });
    objects
}

/// The full version of the build that the pooled `manifest.json` in
/// `manifest` names; `None` when it was built before Zoi 1.40.0.
fn built_version(manifest: &[u8]) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    let identity = manifest.get(crate::build::PACKAGE_IDENTITY_KEY)?;
    let epoch = identity
        .get("epoch")
        .and_then(serde_json::Value::as_u64)
        .and_then(|epoch| u32::try_from(epoch).ok())
        .unwrap_or_default();
    Some(zoi_core::version::file_version(
        epoch,
        identity.get("version")?.as_str()?,
        identity.get("revision")?.as_str()?
    ))
}

/// Checks that all objects in the manifest of the archive at `path` are named
/// by digests and that it has them.
///
/// # Errors
///
/// Returns an error if one is not.
fn check_pool(path: &Path, contents: &ZpaContents) -> Result<()> {
    for key in contents.manifest.pool.keys() {
        if zoi_core::hash::parse_digest(key).is_none() {
            return Err(anyhow!("Unsupported pool hash format: {key}"));
        }
        if !contents.pool.contains_key(key) {
            return Err(anyhow!(
                "Pool content missing for {key} in {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Writes the files that go with the delta at `output`: its `.hash`, its
/// `.size` with the further lines `more`, and with `sign_key` its `.sig`.
/// Returns its size.
///
/// # Errors
///
/// Returns an error if one cannot be written.
fn write_sidecars(
    output: &Path,
    more: &str,
    sign_key: Option<&str>
) -> Result<u64> {
    let size = std::fs::metadata(output)?.len();
    let hash = zoi_core::hash::calculate_file_hash(
        output,
        zoi_core::hash::DEFAULT_ALGORITHM
    )?;
    std::fs::write(sidecar(output, "hash"), format!("{hash}\n"))?;
    std::fs::write(sidecar(output, "size"), format!("{size}\n{more}"))?;
    let signature = sidecar(output, "sig");
    if let Some(key_id) = sign_key {
        zoi_core::pgp::sign_detached(output, &signature, key_id)?;
    } else {
        // One of an earlier, signed delta would not match this one.
        crate::archive::remove_stale(&signature)?;
    }
    Ok(size)
}

/// The file `<path>.<extension>`.
fn sidecar(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

/// The full version of the build that `archive` with `contents` is. The
/// manifest of an old one may not say it, but its recipe does.
///
/// # Errors
///
/// Returns an error if neither does.
fn version_of(archive: &Path, contents: &ZpaContents) -> Result<String> {
    if let Some(version) = built_version(&contents.manifest_raw) {
        return Ok(version);
    }
    let pkg = zoi_lua::parser::parse_lua_package_from_archive(
        archive, None, None, true
    )?;
    let version = pkg.version.as_deref().ok_or_else(|| {
        anyhow!("'{}' does not say its version", archive.display())
    })?;
    Ok(zoi_core::version::file_version(
        pkg.epoch,
        version,
        &pkg.revision
    ))
}

/// Writes the delta that makes `new_zpa` from `old_zpa` to `output`, with
/// its `.hash`, its `.size` and, with `sign_key`, its `.sig`.
///
/// After the size, `.size` has the lines `from: <full version>` with the
/// build the delta is made from, `memory: <bytes>` with what applying it
/// takes, and `zstd: <version>` when that takes this version of zstd.
///
/// # Errors
///
/// Returns an error if either archive cannot be read, the old one does not
/// say which build it is, or writing fails.
pub fn create_zpa_delta(
    old_zpa: &Path,
    new_zpa: &Path,
    output: &Path,
    sign_key: Option<&str>
) -> Result<()> {
    let old = read_zpa(old_zpa)?;
    let new = read_zpa(new_zpa)?;
    check_pool(old_zpa, &old)?;
    check_pool(new_zpa, &new)?;
    let from = version_of(old_zpa, &old)?;

    let written = crate::delta_bundle::write(&old, &new)?;
    std::fs::write(output, &written.data)?;
    let mut needs = format!("from: {from}\nmemory: {}\n", written.memory);
    if let Some(version) = written.zstd {
        let _ = writeln!(needs, "zstd: {version}");
    }
    let size = write_sidecars(output, &needs, sign_key)?;

    let old_size = std::fs::metadata(old_zpa)?.len();
    let new_size = std::fs::metadata(new_zpa)?.len();
    println!(
        "{} Created delta: {}",
        "::".bold().green(),
        output.display()
    );
    println!(
        "  Delta size: {} (full archive: {}, previous: {})",
        zoi_core::utils::format_bytes(size),
        zoi_core::utils::format_bytes(new_size),
        zoi_core::utils::format_bytes(old_size)
    );
    Ok(())
}

/// The error for a delta that takes more memory than is free.
pub(crate) fn not_enough_memory(needed: u64) -> anyhow::Error {
    anyhow!(
        "Not enough free memory to apply the delta ({} needed)",
        zoi_core::utils::format_bytes(needed)
    )
}

/// Unpacks the pool objects of the `.zpa` at `path` named in `wanted` into
/// `dir`, one file each named by its digest.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, has an entry escaping its
/// root, or a file cannot be written.
pub(crate) fn unpack_pool(
    path: &Path,
    wanted: &HashSet<&str>,
    dir: &Path
) -> Result<()> {
    let mut archive = Archive::new(ZstdDecoder::new(File::open(path)?)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let entry_path = entry.path()?.into_owned();
        let name = normalized_entry_name(&entry_path).ok_or_else(|| {
            anyhow!(
                "Archive '{}' contains an entry escaping its root: {}",
                path.display(),
                entry_path.display()
            )
        })?;
        // Digests are plain file names (checked by the caller).
        let Some(key) = name
            .strip_prefix("pool/")
            .and_then(|rest| rest.rsplit('/').next())
            .filter(|key| wanted.contains(key))
        else {
            continue;
        };
        if entry.header().entry_type().is_file() {
            std::io::copy(&mut entry, &mut File::create(dir.join(key))?)?;
        }
    }
    Ok(())
}

/// Whether `path` in an archive is an object of its pool.
pub(crate) fn is_pool_entry(path: &Path) -> bool {
    normalized_entry_name(path)
        .is_some_and(|name| name == "pool" || name.starts_with("pool/"))
}

/// Applies the delta at `delta_path` to the archive `base_zpa`, writing the
/// archive it makes to `output`.
///
/// # Errors
///
/// As [`apply_delta_to`].
pub fn apply_zpa_delta(
    base_zpa: &Path,
    delta_path: &Path,
    output: &Path
) -> Result<()> {
    apply_delta_to(Base::Archive(base_zpa), delta_path, output, &|_, _| {})
}

/// Applies the delta at `delta_path` to `base`, writing the archive it makes
/// to `output`; `report` is told how much is done.
///
/// The pool objects are kept in a temporary directory beside `output`, not
/// in memory, where a large package would not fit several times.
///
/// # Errors
///
/// Returns an error if the delta or base cannot be read, they do not belong
/// together, there is not enough memory free, a file made is not the one it
/// should be, or the archive cannot be written.
pub fn apply_delta_to(
    base: Base<'_>,
    delta_path: &Path,
    output: &Path,
    report: Report<'_>
) -> Result<()> {
    crate::delta_bundle::apply(base, delta_path, output, report)
}

/// Writes the archive that a delta made to `output`, and checks it: the
/// manifest (whose exact bytes are `manifest_bytes`), its `signature`, the
/// other entries at the root, and the objects, each of which is in the file
/// that `object` gives for its digest.
///
/// # Errors
///
/// Returns an error if an object is missing or wrong, a root entry has a name
/// it must not have, or the archive cannot be written.
pub(crate) fn write_rebuilt<'a>(
    output: &Path,
    manifest: &PooledZpaManifest,
    manifest_bytes: &[u8],
    signature: Option<&[u8]>,
    roots: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    object: &dyn Fn(&str) -> PathBuf,
    progress: &Progress<'_>
) -> Result<()> {
    // Sanity-check the rebuilt pool satisfies the target manifest before
    // anything is written.
    for key in manifest.pool.keys() {
        if !object(key).is_file() {
            return Err(anyhow!(
                "Rebuilt pool is missing {key}; base archive may be \
                 incompatible with this delta"
            ));
        }
    }
    let partial = crate::archive::PartialArchive::create(output)?;
    let mut builder = partial.builder()?;
    // The original manifest bytes from the delta preserve the exact byte
    // sequence that was signed. Reserializing would change formatting and
    // invalidate the embedded signature.
    append_entry(&mut builder, "manifest.json", manifest_bytes)?;
    // Restore the embedded signature if the delta carried one.
    if let Some(sig) = signature {
        append_entry(&mut builder, "manifest.sig", sig)?;
    }
    for (name, data) in roots {
        // Skip the pool directory placeholder; pool/ will be recreated
        // by the explicit pool file writes below.
        if name == "pool" {
            continue;
        }
        if !is_root_entry(name) {
            return Err(anyhow!(
                "Delta carries a forbidden root entry: {name}"
            ));
        }
        append_entry(&mut builder, name, data)?;
    }
    // Only the target's objects: the base's others would pile up in the
    // cached archive with every delta.
    for key in manifest.pool.keys() {
        let mut file = File::open(object(key))?;
        let size = file.metadata()?.len();
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, format!("pool/{key}"), &mut file)?;
        progress.add(size);
    }
    crate::archive::finish(builder)?;

    // Structural verification of what was just written.
    verify_rebuilt(partial.path(), manifest)?;
    partial.commit()
}

/// Whether a delta may bring `name` as an entry at the root of the archive.
///
/// The manifest, its signature and pool objects are written explicitly; a
/// root entry shadowing any of them would produce an archive whose duplicates
/// the installer rejects (or worse, whose later copy wins on extraction).
fn is_root_entry(name: &str) -> bool {
    let file_name = Path::new(name)
        .file_name()
        .map(|f| f.to_string_lossy().to_string());
    !matches!(file_name.as_deref(), Some("manifest.json" | "manifest.sig"))
        && !name.starts_with("pool/")
}

/// Checks that the archive at `path` holds every pool object of `manifest`,
/// each with the size and digest it is listed with.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, or an object is missing
/// or differs.
fn verify_rebuilt(path: &Path, manifest: &PooledZpaManifest) -> Result<()> {
    let mut missing: HashSet<&str> =
        manifest.pool.keys().map(String::as_str).collect();
    let mut archive = Archive::new(ZstdDecoder::new(File::open(path)?)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let entry_path = entry.path()?.into_owned();
        let name = normalized_entry_name(&entry_path).unwrap_or_default();
        let Some(key) = name.strip_prefix("pool/") else {
            continue;
        };
        let Some(expected) = manifest.pool.get(key) else {
            continue;
        };
        let mut content = Vec::new();
        entry.read_to_end(&mut content)?;
        if content.len() as u64 != expected.size
            || !zoi_core::hash::bytes_match_digest(&content, key)
        {
            return Err(anyhow!(
                "Rebuilt archive failed integrity verification for {key}"
            ));
        }
        missing.remove(key);
    }
    match missing.into_iter().next() {
        Some(key) => {
            Err(anyhow!("Rebuilt archive is missing pool object {key}"))
        }
        None => Ok(())
    }
}

/// Appends a single file entry to a tar builder with the given name and
/// content.
///
/// # Errors
///
/// Returns an error if the entry cannot be appended.
fn append_entry<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    name: &str,
    data: &[u8]
) -> Result<()> {
    use std::io::Cursor;
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, name, Cursor::new(data))?;
    Ok(())
}
