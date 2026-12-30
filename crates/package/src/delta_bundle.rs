//! What is in the delta of a package archive: a bundle of `zbsdiff`.
//!
//! It has an entry for the manifest, for each file at the root of the archive
//! in the order of its description, and for each object that the base does not
//! have, in the order of [`new_objects`]. Zstd files (kernel modules) are
//! compared by their contents and compressed again.
//!
//! The sources are numbered: 0 is the base's manifest, then come its objects
//! in the order of their digests, then the files at its root by name.
//!
//! Nothing a bundle makes is believed: the manifest and the root files must
//! have the digests in the description, objects those they are named by.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};

use anyhow::{Result, anyhow};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use zbsdiff::bundle::{BundleReader, BundleWriter, Limits, Piece, Rebuilt};
use zoi_core::memory;
use zoi_core::types::PooledZpaManifest;

use crate::delta::{
    Progress, Report, ZpaContents, built_files, new_objects, not_enough_memory,
    unpack_pool, write_rebuilt
};
use crate::installed_base::Base;
use crate::predecessor::Predecessors;

/// The name of the format, in the description of a bundle.
const FORMAT: &str = "zoi-zpa-delta.v1";

/// The zstd levels that files are looked at for, the fastest first: the
/// default, two for kernel modules, and that of kernel images.
const LEVELS: [i32; 4] = [3, 9, 19, 22];

/// The largest contents of a zstd file that are compared.
const MAX_CONTENT: u64 = 256 << 20;

/// How many objects are compared before the next ones are begun.
const GROUP: usize = 32;

/// Largest description, manifest and file at the root of an archive that a
/// bundle may have: they are kept in memory.
const MAX_ROOT_FILE: u64 = 64 << 20;

/// How much memory each thread that compresses has work for.
const PER_THREAD: u64 = 128 << 20;

/// What a bundle says about itself.
#[derive(Debug, Serialize, Deserialize)]
struct Description {
    /// The format, [`FORMAT`].
    format: String,
    /// The digest of the manifest it makes.
    manifest: String,
    /// The digests of the files at the root that it makes, by name.
    root: BTreeMap<String, String>
}

/// A bundle that was made.
pub(crate) struct Written {
    /// The bundle.
    pub(crate) data: Vec<u8>,
    /// The version of zstd that applying it takes, if any.
    pub(crate) zstd: Option<u32>,
    /// How many bytes of memory applying it takes.
    pub(crate) memory: u64
}

/// The files at the root of an archive that a delta brings, by name.
fn root_files(contents: &ZpaContents) -> BTreeMap<&str, &[u8]> {
    contents
        .extras
        .iter()
        // The placeholder for the directory of the objects.
        .filter(|(name, _)| *name != "pool")
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .chain(
            contents
                .embedded_sig
                .as_deref()
                .map(|signature| ("manifest.sig", signature))
        )
        .collect()
}

/// The number of each source of a bundle: that of the object with a digest,
/// and that of a file at the root.
struct Sources<'a> {
    /// The base's objects.
    objects: HashMap<&'a str, u64>,
    /// The names of the files at its root.
    root: HashMap<&'a str, u64>
}

impl<'a> Sources<'a> {
    /// Numbers those of the base with `manifest` and the files `root`.
    fn new(
        manifest: &'a PooledZpaManifest,
        root: &BTreeMap<&'a str, &[u8]>
    ) -> Self {
        let mut numbers = 1..;
        Self {
            objects: manifest
                .pool
                .keys()
                .map(String::as_str)
                .zip(&mut numbers)
                .collect(),
            root: root.keys().copied().zip(numbers).collect()
        }
    }
}

/// Makes the bundle that makes the archive `new` of `old`.
///
/// # Errors
///
/// Returns an error if a file is too large to be compared or compressing
/// fails.
pub(crate) fn write(old: &ZpaContents, new: &ZpaContents) -> Result<Written> {
    let old_root = root_files(old);
    let new_root = root_files(new);
    let sources = Sources::new(&old.manifest, &old_root);
    let mut writer = BundleWriter::new();
    let mut root = BTreeMap::new();

    writer.push(Piece::patch(0, &old.manifest_raw, &new.manifest_raw)?)?;
    for (name, data) in &new_root {
        let source = sources.root.get(name).zip(old_root.get(name));
        writer.push(match source {
            Some((number, base)) => Piece::patch(*number, base, data)?,
            None => Piece::full(data)
        })?;
        root.insert((*name).to_string(), zoi_core::hash::bytes_digest(data));
    }

    let predecessors = Predecessors::new(built_files(&old.manifest));
    let objects = new_objects(&old.manifest, &new.manifest);
    let mut memory = 0;
    for group in objects.chunks(GROUP) {
        let pieces = group
            .par_iter()
            .map(|object| -> Result<(Piece, u64)> {
                let content = new
                    .pool
                    .get(object.digest)
                    .ok_or_else(|| anyhow!("no object {}", object.digest))?;
                let base = predecessors.of(*object).and_then(|from| {
                    Some((*sources.objects.get(from)?, old.pool.get(from)?))
                });
                let Some((number, base)) = base else {
                    return Ok((Piece::full(content), 0));
                };
                let unpacked = Piece::patch_unpacked(
                    number,
                    base,
                    content,
                    &LEVELS,
                    MAX_CONTENT
                )?;
                let piece = match unpacked {
                    Some(piece) => piece,
                    None => Piece::patch(number, base, content)?
                };
                Ok((piece, base.len() as u64))
            })
            .collect::<Result<Vec<_>>>()?;
        for (piece, source) in pieces {
            memory = memory.max(needed(piece.entry(), source));
            writer.push(piece)?;
        }
    }

    let description = serde_json::to_vec(&Description {
        format: FORMAT.to_string(),
        manifest: zoi_core::hash::bytes_digest(&new.manifest_raw),
        root
    })?;
    let mut data = Vec::new();
    writer.finish(&description, &mut data)?;
    let reader = BundleReader::from_bytes(&data)?;
    let zstd = reader.needs_zstd();
    let memory = reader.window_memory().saturating_add(memory);
    drop(reader);
    Ok(Written { data, zstd, memory })
}

/// How many bytes of memory making `entry` takes, whose source has `source`
/// bytes. What is not compressed again goes straight to the disk.
fn needed(entry: &zbsdiff::bundle::Entry, source: u64) -> u64 {
    let made = if entry.level().is_some() {
        entry.memory()
    } else {
        entry.unpacked
    };
    made.saturating_add(source)
}

/// Makes the next target of `reader` in memory, which must have the digest
/// `digest`.
///
/// # Errors
///
/// Returns an error if it is too large, cannot be made or is another.
fn small_target(
    reader: &mut BundleReader<'_>,
    index: usize,
    source: &[u8],
    digest: &str
) -> Result<Vec<u8>> {
    let entry = reader
        .entries()
        .get(index)
        .ok_or_else(|| anyhow!("Delta has too few entries"))?;
    if entry.size > MAX_ROOT_FILE || entry.unpacked > 0 {
        return Err(anyhow!("Delta makes a manifest or root file too large"));
    }
    let mut data = Vec::new();
    reader.apply_next(source, &mut data)?;
    if !zoi_core::hash::bytes_match_digest(&data, digest) {
        return Err(anyhow!(
            "Delta made another manifest or root file than it names; it is \
             not for this base archive"
        ));
    }
    Ok(data)
}

/// Lets as much through as there is room for.
struct Room {
    /// How much is taken.
    taken: Mutex<u64>,
    /// Woken when some is free again.
    freed: Condvar,
    /// How much there is.
    size: u64
}

impl Room {
    /// Waits until `amount` fits, or nothing else is there, and takes it.
    fn take(&self, amount: u64) {
        let mut taken =
            self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        while *taken > 0 && taken.saturating_add(amount) > self.size {
            taken = self
                .freed
                .wait(taken)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *taken = taken.saturating_add(amount);
    }

    /// Gives `amount` back.
    fn free(&self, amount: u64) {
        let mut taken =
            self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        *taken = taken.saturating_sub(amount);
        self.freed.notify_all();
    }
}

/// How many threads compress at once, and how much memory what they work on
/// and what waits for them may take, given the memory for the largest of all
/// (`largest`) and the `windows` of the bundle.
///
/// # Errors
///
/// Returns an error if there is not even enough memory for one.
fn workers(largest: u64, windows: u64) -> Result<(usize, u64)> {
    let least = windows.saturating_add(largest);
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get);
    let Some(budget) = memory::budget() else {
        return Ok((threads, largest.max(PER_THREAD * 2)));
    };
    if budget < least {
        return Err(not_enough_memory(least));
    }
    let most = largest.max(PER_THREAD * threads as u64);
    Ok((threads, (budget - windows).min(most)))
}

/// Applies the bundle at `path` to `base`, writing the archive it makes to
/// `output`.
///
/// # Errors
///
/// Returns an error if the bundle is not for `base` or this Zoi, is damaged,
/// a file of an installed `base` was changed, there is not enough memory
/// free, or a file cannot be written.
pub(crate) fn apply(
    base: Base<'_>,
    path: &Path,
    output: &Path,
    report: Report<'_>
) -> Result<()> {
    let mut limits = Limits::default();
    limits.meta = MAX_ROOT_FILE;
    let mut reader = BundleReader::open_with(path, limits)?;
    let description: Description = serde_json::from_slice(reader.meta())?;
    if description.format != FORMAT {
        return Err(anyhow!(
            "Unsupported delta format: {}",
            description.format
        ));
    }
    if !reader.can_apply() {
        return Err(anyhow!("The delta needs another version of zstd"));
    }

    let old = base.contents()?;
    let old_root = root_files(&old);
    let sources = Sources::new(&old.manifest, &old_root);
    let numbers = |index: usize| {
        reader.entries().get(index).and_then(|entry| entry.source)
    };
    let root_source = |index: usize| -> Result<&[u8]> {
        match numbers(index) {
            None => Ok(&[][..]),
            Some(0) => Ok(&old.manifest_raw),
            Some(number) => sources
                .root
                .iter()
                .find(|(_, own)| **own == number)
                .and_then(|(name, _)| old_root.get(name).copied())
                .ok_or_else(|| anyhow!("Delta names no root file as source"))
        }
    };
    let root_sources = (0..=description.root.len())
        .map(root_source)
        .collect::<Result<Vec<_>>>()?;
    let mut root_sources = root_sources.into_iter();
    let mut next_source = || root_sources.next().unwrap_or_default();
    let manifest_raw =
        small_target(&mut reader, 0, next_source(), &description.manifest)?;
    let manifest: PooledZpaManifest = serde_json::from_slice(&manifest_raw)?;
    let mut root: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for (index, (name, digest)) in description.root.iter().enumerate() {
        let data = small_target(&mut reader, index + 1, next_source(), digest)?;
        root.insert(name, data);
    }

    // The objects: which there are, how large each is and what it is made
    // from is known now.
    let objects = new_objects(&old.manifest, &manifest);
    let entries: Vec<_> = reader
        .entries()
        .iter()
        .skip(description.root.len() + 1)
        .cloned()
        .collect();
    if entries.len() != objects.len() {
        return Err(anyhow!("Delta is not for this base archive"));
    }
    let digests: Vec<&str> =
        old.manifest.pool.keys().map(String::as_str).collect();
    let mut wanted: HashSet<&str> = HashSet::new();
    for key in manifest.pool.keys() {
        if zoi_core::hash::parse_digest(key).is_none() {
            return Err(anyhow!("Unsupported pool hash format: {key}"));
        }
        wanted.insert(key);
    }
    let mut largest = 0;
    let mut work = Vec::with_capacity(objects.len());
    for (object, entry) in objects.iter().zip(&entries) {
        if entry.size != object.size {
            return Err(anyhow!(
                "Delta makes {} with another size",
                object.digest
            ));
        }
        let source = match entry.source {
            None => None,
            Some(number) => {
                let digest = number
                    .checked_sub(1)
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| digests.get(index).copied())
                    .filter(|key| zoi_core::hash::parse_digest(key).is_some())
                    .ok_or_else(|| anyhow!("Delta names no source object"))?;
                wanted.insert(digest);
                Some(digest)
            }
        };
        let source_size = source
            .and_then(|digest| old.manifest.pool.get(digest))
            .map_or(0, |object| object.size);
        let memory = needed(entry, source_size);
        largest = largest.max(memory);
        work.push((object.digest, source, memory));
    }
    let (threads, space) = workers(largest, reader.window_memory())?;

    let scratch = tempfile::Builder::new()
        .prefix(".zoi-delta-")
        .tempdir_in(crate::archive::parent_dir(output))?;
    let pool_dir = scratch.path();
    if let Base::Archive(archive) = base {
        unpack_pool(archive, &wanted, pool_dir)?;
    }
    let whole: u64 = manifest.pool.values().map(|object| object.size).sum();
    let made = entries.iter().fold(0_u64, |sum, entry| {
        sum.saturating_add(entry.size.max(entry.unpacked))
    });
    let progress = Progress::new(whole.saturating_add(made), report);

    let gate = Room {
        taken: Mutex::new(0),
        freed: Condvar::new(),
        size: space
    };
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let is_failed = || {
        failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()?;
    pool.in_place_scope(|scope| -> Result<()> {
        for ((digest, source, memory), entry) in work.iter().zip(&entries) {
            if is_failed() {
                break;
            }
            gate.take(*memory);
            let source = match source {
                Some(digest) => base.read(digest, pool_dir)?,
                None => Vec::new()
            };
            let weight = entry.size.max(entry.unpacked);
            let target = pool_dir.join(digest);
            if entry.level().is_none() {
                write_object(&mut reader, &source, &target, digest)?;
                progress.add(weight);
                gate.free(*memory);
                continue;
            }
            let rebuilt = reader.rebuild_next(&source)?;
            drop(source);
            let (gate, progress, failed) = (&gate, &progress, &failed);
            scope.spawn(move |_| {
                if let Err(error) = compress_object(rebuilt, &target, digest) {
                    *failed.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(error);
                }
                progress.add(weight);
                gate.free(*memory);
            });
        }
        Ok(())
    })?;
    if let Some(error) =
        failed.into_inner().unwrap_or_else(PoisonError::into_inner)
    {
        return Err(error);
    }
    reader.finish()?;

    let signature = root.remove("manifest.sig");
    let made: HashSet<&str> = work.iter().map(|(digest, ..)| *digest).collect();
    write_rebuilt(
        output,
        &manifest,
        &manifest_raw,
        signature.as_deref(),
        root.iter().map(|(name, data)| (*name, data.as_slice())),
        &|digest| {
            if made.contains(digest) {
                pool_dir.join(digest)
            } else {
                base.object(digest, pool_dir)
            }
        },
        &progress
    )
}

/// The error for an object that is not the one it should be.
fn wrong_object(digest: &str) -> anyhow::Error {
    anyhow!("Delta produced content that does not match {digest}")
}

/// Makes the next object of `reader`, straight to the file `target`.
///
/// # Errors
///
/// Returns an error if it cannot be made or written, or does not have the
/// digest `digest`.
fn write_object(
    reader: &mut BundleReader<'_>,
    source: &[u8],
    target: &Path,
    digest: &str
) -> Result<()> {
    let mut file = BufWriter::new(File::create(target)?);
    reader.apply_next(source, &mut file)?;
    file.flush()?;
    drop(file);
    let (algorithm, expected) = zoi_core::hash::parse_digest(digest)
        .ok_or_else(|| wrong_object(digest))?;
    let made = zoi_core::hash::calculate_file_hash(target, algorithm)?;
    if !made.eq_ignore_ascii_case(expected) {
        return Err(wrong_object(digest));
    }
    Ok(())
}

/// Compresses an object again and writes it to `target`.
///
/// # Errors
///
/// Returns an error if it cannot be written or does not have the digest
/// `digest`.
fn compress_object(
    rebuilt: Rebuilt,
    target: &Path,
    digest: &str
) -> Result<()> {
    let content = rebuilt.into_bytes(1)?;
    if !zoi_core::hash::bytes_match_digest(&content, digest) {
        return Err(wrong_object(digest));
    }
    std::fs::write(target, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use zoi_core::types::{
        MappedFile, PoolFileEntry, Scope, ScopeMapping, SubPackageMapping
    };

    use super::*;
    use crate::installed_base::{Installed, RecordWriter};

    /// An archive with `files` (destination and content), and a recipe.
    fn archive(files: &[(&str, &[u8])]) -> ZpaContents {
        let mut mapping = ScopeMapping::default();
        let mut pool = BTreeMap::new();
        for (dest, content) in files {
            let hash = zoi_core::hash::bytes_digest(content);
            mapping.files.push(MappedFile {
                dest: (*dest).to_string(),
                hash: hash.clone(),
                mode: 0o644,
                mtime: None,
                owner: None,
                group: None,
                capabilities: None
            });
            pool.insert(hash, content.to_vec());
        }
        let manifest = PooledZpaManifest {
            version: "2".to_string(),
            pool: pool
                .iter()
                .map(|(hash, content)| {
                    let size = content.len() as u64;
                    (hash.clone(), PoolFileEntry { size })
                })
                .collect(),
            mappings: BTreeMap::from([(
                String::new(),
                SubPackageMapping {
                    scopes: BTreeMap::from([(Scope::User, mapping)]),
                    ..Default::default()
                }
            )])
        };
        ZpaContents {
            manifest_raw: serde_json::to_vec(&manifest).expect("manifest"),
            manifest,
            pool,
            extras: BTreeMap::from([(
                "a.pkg.lua".to_string(),
                b"metadata".to_vec()
            )]),
            embedded_sig: Some(b"signature".to_vec())
        }
    }

    /// The old and the new archive of the tests.
    fn pair() -> (ZpaContents, ZpaContents) {
        let old: Vec<u8> = (0..4000_u32).map(|n| (n * n % 251) as u8).collect();
        let mut new = old.clone();
        new.splice(300..310, *b"something else");
        (
            archive(&[("bin/a", &old), ("share/b", b"kept")]),
            archive(&[("bin/a", &new), ("share/b", b"kept")])
        )
    }

    /// Applies `bundle` to the archive `old`. What it makes, if anything, is
    /// read again.
    fn applied(old: &ZpaContents, bundle: &[u8]) -> Result<ZpaContents> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("old.zpa");
        let objects = dir.path().join("pool");
        std::fs::create_dir(&objects)?;
        for (digest, content) in &old.pool {
            std::fs::write(objects.join(digest), content)?;
        }
        write_rebuilt(
            &base,
            &old.manifest,
            &old.manifest_raw,
            old.embedded_sig.as_deref(),
            old.extras
                .iter()
                .map(|(name, data)| (name.as_str(), data.as_slice())),
            &|digest| objects.join(digest),
            &Progress::new(0, &|_, _| {})
        )?;
        let path = dir.path().join("delta");
        std::fs::write(&path, bundle)?;
        let output = dir.path().join("new.zpa");
        let result = apply(Base::Archive(&base), &path, &output, &|_, _| {});
        let left = std::fs::read_dir(dir.path())?.count();
        assert_eq!(left, if result.is_ok() { 4 } else { 3 }, "files left");
        result?;
        crate::delta::read_zpa(&output)
    }

    /// A bundle from `old` to `new` as an attacker makes it: with the root
    /// files `root`, and `objects` instead of the right ones.
    fn forged(
        old: &ZpaContents,
        new: &ZpaContents,
        root: &[(&str, &[u8])],
        objects: Vec<Piece>
    ) -> Vec<u8> {
        let mut writer = BundleWriter::new();
        let manifest = Piece::patch(0, &old.manifest_raw, &new.manifest_raw);
        writer.push(manifest.expect("manifest")).expect("push");
        let mut digests = BTreeMap::new();
        for (name, data) in root {
            digests.insert(
                (*name).to_string(),
                zoi_core::hash::bytes_digest(data)
            );
        }
        for name in digests.keys() {
            let data = root.iter().find(|(own, _)| own == name);
            writer
                .push(Piece::full(data.expect("root file").1))
                .expect("push");
        }
        for object in objects {
            writer.push(object).expect("push");
        }
        let description = serde_json::to_vec(&Description {
            format: FORMAT.to_string(),
            manifest: zoi_core::hash::bytes_digest(&new.manifest_raw),
            root: digests
        });
        let mut data = Vec::new();
        writer
            .finish(&description.expect("description"), &mut data)
            .expect("finish");
        data
    }

    /// The object of [`pair`] that is new, and the one it is made from with
    /// its number.
    fn changed<'a>(
        old: &'a ZpaContents,
        new: &'a ZpaContents
    ) -> (&'a [u8], u64, &'a [u8]) {
        let content = |archive: &'a ZpaContents| {
            archive
                .pool
                .values()
                .find(|content| content.len() > 100)
                .expect("a file")
                .as_slice()
        };
        let number = old
            .pool
            .values()
            .position(|object| object.len() > 100)
            .expect("a file") as u64
            + 1;
        (content(new), number, content(old))
    }

    #[test]
    fn a_bundle_makes_the_new_archive() {
        let (old, new) = pair();
        let written = write(&old, &new).expect("write");
        assert_eq!(written.zstd, None);
        assert!(written.memory > 4000);
        let made = applied(&old, &written.data).expect("apply");
        assert_eq!(made.manifest_raw, new.manifest_raw);
        assert_eq!(made.pool, new.pool);
        assert_eq!(made.embedded_sig, new.embedded_sig);
        assert_eq!(made.extras.get("a.pkg.lua"), new.extras.get("a.pkg.lua"));
        // Of another base.
        let other = archive(&[("bin/a", b"other"), ("share/b", b"kept")]);
        assert!(applied(&other, &written.data).is_err());
        assert!(applied(&new, &written.data).is_err());
    }

    /// The build `old` as it is installed in `dir`, and its files by digest.
    fn installed(
        old: &ZpaContents,
        dir: &Path
    ) -> (
        std::path::PathBuf,
        BTreeMap<String, Vec<std::path::PathBuf>>
    ) {
        let record = dir.join("record");
        let mut writer =
            RecordWriter::new(File::create(&record).expect("create"))
                .expect("record");
        let mut all = tar::Builder::new(Vec::new());
        let entries = [("manifest.json", &old.manifest_raw)]
            .into_iter()
            .chain(old.embedded_sig.as_ref().map(|sig| ("manifest.sig", sig)))
            .chain(old.extras.iter().map(|(name, data)| (name.as_str(), data)));
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            all.append_data(&mut header, name, data.as_slice())
                .expect("append");
        }
        let mut files = BTreeMap::new();
        for (digest, content) in &old.pool {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            all.append_data(
                &mut header,
                format!("pool/{digest}"),
                content.as_slice()
            )
            .expect("append");
            let path = dir.join(format!("installed-{digest}"));
            std::fs::write(&path, content).expect("write");
            files.insert(digest.clone(), vec![path]);
        }
        let all = all.into_inner().expect("archive");
        for entry in tar::Archive::new(all.as_slice())
            .entries()
            .expect("entries")
        {
            writer.add(&mut entry.expect("entry")).expect("add");
        }
        writer.finish().expect("finish");
        (record, files)
    }

    #[test]
    fn a_bundle_is_applied_to_an_installed_build() {
        let (old, new) = pair();
        let bundle = write(&old, &new).expect("write").data;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("delta");
        std::fs::write(&path, bundle).expect("write");
        let output = dir.path().join("new.zpa");
        let (record, files) = installed(&old, dir.path());
        assert!(std::fs::metadata(&record).expect("record").len() < 1000);
        let open = || Installed::open(record.clone(), files.clone());
        let applied = |build: &Installed| {
            apply(Base::Installed(build), &path, &output, &|_, _| {})
        };

        let mut build = open().expect("open");
        build.verify().expect("verify");
        applied(&build).expect("apply");
        let made = crate::delta::read_zpa(&output).expect("read");
        assert_eq!(made.manifest_raw, new.manifest_raw);
        assert_eq!(made.pool, new.pool);
        assert_eq!(made.embedded_sig, new.embedded_sig);
        assert_eq!(made.extras, new.extras);
        std::fs::remove_file(&output).expect("remove");

        for (digest, content) in &old.pool {
            let file = files.get(digest).and_then(|f| f.first()).expect("file");
            // Of the same size, so only reading it tells.
            let mut other = content.clone();
            *other.first_mut().expect("byte") ^= 1;
            std::fs::write(file, &other).expect("write");
            let mut build = open().expect("open");
            assert!(build.verify().is_err());
            assert!(applied(&build).is_err());
            // Another file with the same contents does.
            let copy = dir.path().join("copy");
            std::fs::write(&copy, content).expect("write");
            let mut more = files.clone();
            more.get_mut(digest).expect("places").push(copy);
            let mut build =
                Installed::open(record.clone(), more).expect("open");
            build.verify().expect("verify");
            applied(&build).expect("apply");
            std::fs::remove_file(&output).expect("remove");
            // Another size, a link and none at all are seen at once.
            std::fs::write(file, b"another size").expect("write");
            assert!(open().is_err());
            std::fs::remove_file(file).expect("remove");
            assert!(open().is_err());
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(dir.path().join("copy"), file)
                    .expect("link");
                assert!(open().is_err());
                std::fs::remove_file(file).expect("remove");
            }
            std::fs::write(file, content).expect("write");
        }
        assert!(Installed::open(record.clone(), BTreeMap::new()).is_err());
    }

    #[test]
    fn a_damaged_bundle_makes_nothing_wrong() {
        let (old, new) = pair();
        let data = write(&old, &new).expect("write").data;
        for at in 0..data.len() {
            assert!(applied(&old, data.get(..at).expect("part")).is_err());
            for bit in [1, 0x80] {
                let mut data = data.clone();
                *data.get_mut(at).expect("byte") ^= bit;
                if let Ok(made) = applied(&old, &data) {
                    assert_eq!(made.manifest_raw, new.manifest_raw, "{at}");
                    assert_eq!(made.pool, new.pool, "{at}");
                    assert_eq!(made.embedded_sig, new.embedded_sig, "{at}");
                }
            }
        }
    }

    #[test]
    fn a_forged_bundle_is_refused() {
        let (old, new) = pair();
        let (target, number, source) = changed(&old, &new);
        let right = || Piece::patch(number, source, target).expect("patch");
        let recipe: &[u8] = b"metadata";
        let with = |root: &[(&str, &[u8])], objects| {
            applied(&old, &forged(&old, &new, root, objects))
        };
        // It works when all is as it should be.
        with(&[("a.pkg.lua", recipe)], vec![right()]).expect("apply");

        for name in [
            "manifest.json",
            "sub/manifest.json",
            "sub/manifest.sig",
            "pool/x",
            "../evil",
            "/evil"
        ] {
            assert!(with(&[(name, recipe)], vec![right()]).is_err(), "{name}");
        }
        let mut wrong = target.to_vec();
        *wrong.get_mut(5).expect("byte") ^= 1;
        let far = Piece::patch(1000, source, target).expect("patch");
        let manifest = Piece::patch(0, source, target).expect("patch");
        for (what, objects) in [
            ("none", Vec::new()),
            ("more", vec![right(), right()]),
            ("another content", vec![Piece::full(&wrong)]),
            ("another size", vec![Piece::full(b"short")]),
            ("an unknown source", vec![far]),
            ("the manifest as source", vec![manifest])
        ] {
            assert!(with(&[], objects).is_err(), "{what}");
        }
    }

    #[test]
    fn a_single_worker_may_take_all_there_is() {
        let room = Room {
            taken: Mutex::new(0),
            freed: Condvar::new(),
            size: 10
        };
        // More than fits, but nothing else is there.
        room.take(100);
        room.free(100);
        room.take(5);
        room.take(5);
        std::thread::scope(|scope| {
            scope.spawn(|| room.take(6));
            room.free(5);
            room.free(5);
        });
        assert_eq!(*room.taken.lock().expect("lock"), 6);
        // Where the free memory is not known, any amount is tried.
        let is_known = memory::budget().is_some();
        assert_eq!(workers(u64::MAX, 0).is_err(), is_known);
    }
}
