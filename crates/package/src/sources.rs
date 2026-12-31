//! Declarative recipe sources: fetching, verifying and placing them.
//!
//! A recipe lists the files its build needs in `metadata({ sources = ... })`
//! (see [`zoi_core::source::Source`]). Before `prepare()` runs, Zoi:
//!
//! 1. downloads each `url` source (trying its mirrors in order) into the source
//!    cache, `<archive cache>/sources/<algo>-<hex>`, keyed by its pinned
//!    digest, so a rebuild (or an `--offline` one) does not download it again;
//!    an interrupted download resumes;
//! 2. checks every pinned digest, failing hard with the expected and actual
//!    values on a mismatch;
//! 3. checks the detached signature, when there is one, against the listed
//!    keys: `OpenPGP` with Sequoia's standard policy (never relaxed), or
//!    Minisign;
//! 4. unpacks archives into the build directory (or copies the file there) and
//!    exposes where each one went to the recipe as `SOURCES[name]`.
//!
//! `path` sources are read from the recipe's directory, never outside it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;
use zoi_core::hash::{self, HashAlgorithm};
use zoi_core::pgp::sequoia_openpgp::Cert;
use zoi_core::pgp::sequoia_openpgp::cert::CertParser;
use zoi_core::pgp::sequoia_openpgp::parse::Parse;
use zoi_core::source::{Source, SourceExtract};
use zoi_core::types::Package;
use zoi_core::utils;

/// Where a build's sources come from and go to.
#[derive(Debug, Clone, Copy)]
pub struct SourceOptions<'a> {
    /// The recipe's directory (`${pkgluadir}`), which `path` sources and
    /// key files are read from.
    pub pkg_lua_dir: &'a Path,
    /// The build directory (`BUILD_DIR`) sources are placed in.
    pub build_dir: &'a Path,
    /// The platform being built for, for `platforms` filters.
    pub platform: &'a str,
    /// The build type being built, for `types` filters.
    pub build_type: Option<&'a str>,
    /// Print nothing but errors.
    pub quiet: bool
}

/// A source after it has been placed in the build directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedSource {
    /// The name it was saved as.
    pub name: String,
    /// Where it is: the file (or directory) in the build directory, or the
    /// directory an archive was unpacked into (the archive itself when it
    /// is kept).
    pub path: PathBuf
}

/// The sources of `pkg` that apply to a build of `build_type` for
/// `platform`.
pub fn applicable<'a>(
    pkg: &'a Package,
    platform: &str,
    build_type: Option<&str>
) -> Vec<&'a Source> {
    pkg.sources
        .iter()
        .filter(|source| source.applies_to(platform, build_type))
        .collect()
}

/// The file name a source is saved as: its `name`, else the last component
/// of its first URL, else of its `path`.
///
/// # Errors
///
/// Returns an error if no usable single-component file name results.
pub fn source_name(source: &Source) -> Result<String> {
    let name = if let Some(name) = &source.name {
        name.clone()
    } else if let Some(url) = source.url.first() {
        zoi_core::download::get_filename_from_url(url)
            .ok_or_else(|| {
                anyhow!(
                    "cannot tell a file name from the URL '{url}'; set `name`"
                )
            })?
            .to_string()
    } else if let Some(path) = &source.path {
        Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                anyhow!("cannot tell a file name from the path '{path}'")
            })?
            .to_string()
    } else {
        return Err(anyhow!("a source needs a `url` or a `path`"));
    };
    utils::validate_path_component(&name)
        .map_err(|e| anyhow!("invalid source name '{name}': {e}"))?;
    Ok(name)
}

/// Fetches, verifies and places `sources` in the build directory, and
/// returns where each one went.
///
/// # Errors
///
/// Returns an error if a source is malformed, cannot be fetched (or, with
/// `--offline`, is not in the cache), has another digest than the pinned
/// one, has no good signature from its keys, or cannot be placed.
pub fn fetch_and_place(
    sources: &[&Source],
    opts: &SourceOptions<'_>
) -> Result<Vec<PlacedSource>> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    if !opts.quiet {
        println!("{} Fetching sources...", "::".bold().blue());
    }
    check_unique_names(sources)?;
    let store = SourceStore::open()?;
    let mut placed = Vec::new();
    for source in sources {
        let name = source_name(source)?;
        let file = obtain(source, &name, &store, opts)
            .with_context(|| format!("source '{name}'"))?;
        verify_signature(source, &name, &file, &store, opts)
            .with_context(|| format!("source '{name}'"))?;
        let path = place(source, &name, &file, opts.build_dir)
            .with_context(|| format!("source '{name}'"))?;
        placed.push(PlacedSource { name, path });
    }
    Ok(placed)
}

/// Where `sources` are once placed, without fetching anything: for a build
/// from a source bundle, which carries them already placed.
///
/// # Errors
///
/// Returns an error if a source's name or `extract` is invalid.
pub fn layout(
    sources: &[&Source],
    opts: &SourceOptions<'_>
) -> Result<Vec<PlacedSource>> {
    sources
        .iter()
        .map(|source| {
            let name = source_name(source)?;
            let is_dir = source
                .path
                .as_deref()
                .is_some_and(|p| opts.pkg_lua_dir.join(p).is_dir());
            let path = match placement(source, &name, is_dir, opts.build_dir)? {
                Placement::Copy(dest) => dest,
                Placement::Extract(_) if source.keep => {
                    opts.build_dir.join(&name)
                }
                Placement::Extract(out) => out
            };
            Ok(PlacedSource { name, path })
        })
        .collect()
}

/// Sets the Lua global `SOURCES`: a table from each source's name to where
/// it was placed.
///
/// # Errors
///
/// Returns an error if the table cannot be created or set.
pub fn expose(lua: &mlua::Lua, placed: &[PlacedSource]) -> Result<()> {
    let table = lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
    for source in placed {
        table
            .set(
                source.name.as_str(),
                source.path.to_string_lossy().into_owned()
            )
            .map_err(|e| anyhow!(e.to_string()))?;
    }
    lua.globals()
        .set("SOURCES", table)
        .map_err(|e| anyhow!(e.to_string()))
}

/// Fails when two sources would be saved under the same name.
fn check_unique_names(sources: &[&Source]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for source in sources {
        let name = source_name(source)?;
        if !seen.insert(name.clone()) {
            return Err(anyhow!(
                "two sources are saved as '{name}'; give one a `name`"
            ));
        }
    }
    Ok(())
}

/// Where verified downloads are kept: the archive cache's `sources`
/// directory, or a temporary directory when that cannot be created (a
/// sandboxed build whose cache is read-only).
struct SourceStore {
    /// The directory.
    dir: PathBuf,
    /// Keeps a temporary directory alive while it is used.
    _temp: Option<tempfile::TempDir>
}

impl SourceStore {
    /// Opens the store, creating its directory.
    fn open() -> Result<Self> {
        let cached = zoi_core::cache::get_archive_cache_root()
            .map(|root| root.join(zoi_core::cache::SOURCES))
            .ok()
            .filter(|dir| fs::create_dir_all(dir).is_ok());
        if let Some(dir) = cached {
            return Ok(Self { dir, _temp: None });
        }
        let temp = tempfile::Builder::new().prefix("zoi-sources-").tempdir()?;
        Ok(Self {
            dir: temp.path().to_path_buf(),
            _temp: Some(temp)
        })
    }

    /// The cached file of a source pinned with `algo` and `hex`.
    fn file(&self, algo: HashAlgorithm, hex: &str) -> PathBuf {
        self.dir.join(format!("{}-{hex}", algo.name()))
    }
}

/// The pinned digests of `source`, checked to be well-formed.
fn checked_digests(source: &Source) -> Result<Vec<(HashAlgorithm, String)>> {
    if let Some(error) = source.digest_errors().into_iter().next() {
        return Err(anyhow!("{error}"));
    }
    Ok(source.digests())
}

/// Checks `file` against every digest in `digests`.
///
/// # Errors
///
/// Returns an error naming the expected and actual digest on a mismatch.
fn verify_digests(
    file: &Path,
    digests: &[(HashAlgorithm, String)],
    origin: &str
) -> Result<()> {
    for (algo, expected) in digests {
        let actual = hash::calculate_file_hash(file, *algo)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(anyhow!(
                "{} mismatch for {origin}\n  expected: {expected}\n  actual:   \
                 {actual}\nThe file was not used. If upstream re-released it, \
                 check why before updating the recipe's {}.",
                algo.name(),
                algo.name()
            ));
        }
    }
    Ok(())
}

/// The verified file of `source`: from the recipe's directory, the source
/// cache, or downloaded into the cache.
fn obtain(
    source: &Source,
    name: &str,
    store: &SourceStore,
    opts: &SourceOptions<'_>
) -> Result<PathBuf> {
    let digests = checked_digests(source)?;
    match (&source.path, source.url.is_empty()) {
        (Some(_), false) => {
            Err(anyhow!("a source has either a `url` or a `path`, not both"))
        }
        (None, true) => Err(anyhow!("a source needs a `url` or a `path`")),
        (Some(path), true) => {
            let file = resolve_local(opts.pkg_lua_dir, path)?;
            if file.is_dir() {
                if !digests.is_empty() {
                    return Err(anyhow!(
                        "'{path}' is a directory, which cannot be pinned with \
                         a digest"
                    ));
                }
            } else {
                verify_digests(&file, &digests, path)?;
            }
            if !opts.quiet {
                println!("  {name}: {}", format!("from {path}").dimmed());
            }
            Ok(file)
        }
        (None, false) => download(source, name, &digests, store, opts)
    }
}

/// Held while a source is downloaded into the cache, so that two builds do
/// not write the same partial file. The system releases it when a build is
/// killed.
struct DownloadLock {
    /// The lock file.
    path: PathBuf,
    /// The open lock file, locked.
    file: fs::File
}

impl DownloadLock {
    /// Locks the download of the cache entry `cached`, waiting for another
    /// build that holds it. `None` when the file system has no locks: the
    /// digest is checked either way.
    fn acquire(cached: &Path, name: &str, quiet: bool) -> Option<Self> {
        let path = cached.with_extension("lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .ok()?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                if !quiet {
                    println!(
                        "  {name}: waiting for another build to download it"
                    );
                }
                file.lock().ok()?;
            }
            Err(fs::TryLockError::Error(_)) => return None
        }
        Some(Self { path, file })
    }

    /// Removes the lock file, once the source is in the cache: a build that
    /// still waits for this one, or makes a new lock file, finds it there.
    fn remove(self) {
        fs::remove_file(&self.path).ok();
        drop(self.file);
    }
}

/// Fetches a `url` source into the source cache, unless it is there.
fn download(
    source: &Source,
    name: &str,
    digests: &[(HashAlgorithm, String)],
    store: &SourceStore,
    opts: &SourceOptions<'_>
) -> Result<PathBuf> {
    let Some((algo, hex)) = digests.first() else {
        return Err(anyhow!(
            "a `url` source must pin its content with `sha512` (or `sha256`)"
        ));
    };
    let cached = store.file(*algo, hex);
    let use_cached = || {
        let good = cached.is_file()
            && verify_digests(&cached, digests, "the cached copy").is_ok();
        if good && !opts.quiet {
            println!(
                "  {name}: {} ({}-{})",
                "cached".green(),
                algo.name(),
                hex.get(..12).unwrap_or_default()
            );
        }
        good
    };
    if use_cached() {
        return Ok(cached);
    }
    if zoi_core::offline::is_offline() {
        return Err(anyhow!(
            "it is not in the source cache, and Zoi is offline (it would be \
             downloaded from {})",
            source.url.join(", ")
        ));
    }

    // Another build may be downloading the same source, into the same
    // partial file. Whoever comes second finds it in the cache.
    let lock = DownloadLock::acquire(&cached, name, opts.quiet);
    if lock.is_some() && use_cached() {
        return Ok(cached);
    }
    // A damaged cache entry is fetched again.
    fs::remove_file(&cached).ok();

    let partial = store.dir.join(format!("{}-{hex}.part", algo.name()));
    let mut failures = Vec::new();
    for url in &source.url {
        check_url_scheme(url)?;
        if !opts.quiet {
            println!("  {name}: downloading {}", url.cyan());
        }
        match zoi_core::download::download_file_with_progress(
            url, &partial, None, None
        ) {
            Ok(()) => {
                // A server can send a broken file or an error page as a
                // success: the next URL may have the right one.
                if let Err(e) = verify_digests(&partial, digests, url) {
                    fs::remove_file(&partial).ok();
                    failures.push(format!("{e:#}"));
                    continue;
                }
                fs::rename(&partial, &cached)?;
                if let Some(lock) = lock {
                    lock.remove();
                }
                if !opts.quiet {
                    println!(
                        "  {name}: {} ({}-{})",
                        "verified".green(),
                        algo.name(),
                        hex.get(..12).unwrap_or_default()
                    );
                }
                return Ok(cached);
            }
            Err(e) => failures.push(format!("{url}: {e:#}"))
        }
    }
    Err(anyhow!("could not get it:\n  {}", failures.join("\n  ")))
}

/// Fails for a URL Zoi does not download from (anything but https and
/// http).
fn check_url_scheme(url: &str) -> Result<()> {
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(())
    } else {
        Err(anyhow!(
            "unsupported URL '{url}': sources are downloaded over https (or \
             http)"
        ))
    }
}

/// Resolves `rel` in the recipe directory `base`, refusing absolute paths,
/// `..` and symlinks that lead outside it.
///
/// # Errors
///
/// Returns an error if the path escapes `base` or does not exist.
pub fn resolve_local(base: &Path, rel: &str) -> Result<PathBuf> {
    let joined = utils::safe_join(base, Path::new(rel))
        .map_err(|_| anyhow!("'{rel}' is outside the recipe's directory"))?;
    let canonical = joined
        .canonicalize()
        .map_err(|e| anyhow!("'{rel}' beside the recipe: {e}"))?;
    let canonical_base = base.canonicalize()?;
    if !canonical.starts_with(&canonical_base) {
        return Err(anyhow!("'{rel}' leads outside the recipe's directory"));
    }
    Ok(canonical)
}

/// Where a signature can be read from.
enum SigLocation {
    /// Downloaded from a URL.
    Url(String),
    /// A file beside the recipe.
    Local(String)
}

/// Expands a source's `sig` entries: a suffix (`".sig"`) is appended to each
/// of its URLs (or its path).
fn sig_locations(source: &Source) -> Vec<SigLocation> {
    let mut locations = Vec::new();
    for sig in &source.sig {
        if sig.starts_with('.') && !sig.contains('/') {
            for url in &source.url {
                locations.push(SigLocation::Url(format!("{url}{sig}")));
            }
            if let Some(path) = &source.path {
                locations.push(SigLocation::Local(format!("{path}{sig}")));
            }
        } else if sig.contains("://") {
            locations.push(SigLocation::Url(sig.clone()));
        } else {
            locations.push(SigLocation::Local(sig.clone()));
        }
    }
    locations
}

/// Checks the detached signature of `source`, if it has one.
fn verify_signature(
    source: &Source,
    name: &str,
    file: &Path,
    store: &SourceStore,
    opts: &SourceOptions<'_>
) -> Result<()> {
    if source.sig.is_empty() {
        if !source.keys.is_empty() {
            return Err(anyhow!("`keys` is set but `sig` is not"));
        }
        return Ok(());
    }
    if source.keys.is_empty() {
        return Err(anyhow!(
            "`sig` needs `keys`: the keys a good signature may come from"
        ));
    }
    if file.is_dir() {
        return Err(anyhow!("a directory cannot carry a signature"));
    }
    let (minisign_specs, pgp_specs): (Vec<String>, Vec<String>) = source
        .keys
        .iter()
        .cloned()
        .partition(|spec| is_minisign_key(spec));
    let certs = load_keys(&pgp_specs, store, opts)?;
    let minisign_keys = minisign_specs
        .iter()
        .map(|spec| {
            load_minisign_key(spec, opts.pkg_lua_dir)
                .with_context(|| format!("key '{spec}'"))
        })
        .collect::<Result<Vec<_>>>()?;
    let open_data = || -> Result<Box<dyn std::io::Read + Send>> {
        Ok(if source.sig_decompressed {
            Box::new(Limited {
                inner: zoi_lua::api::archive::decompressed_reader(file, name)?,
                left: decompressed_limit(fs::metadata(file)?.len())
            })
        } else {
            Box::new(fs::File::open(file)?)
        })
    };
    let check = |signature: &[u8]| -> Result<()> {
        if is_minisign_signature(signature) {
            if minisign_keys.is_empty() {
                return Err(anyhow!(
                    "a Minisign signature, but `keys` lists no Minisign key"
                ));
            }
            return verify_minisign(&open_data, signature, &minisign_keys);
        }
        if certs.is_empty() {
            return Err(anyhow!(
                "an OpenPGP signature, but `keys` lists no OpenPGP key"
            ));
        }
        zoi_core::pgp::verify_detached_reader(open_data()?, signature, &certs)
    };
    let report = |origin: &str| {
        if !opts.quiet {
            println!("  {name}: {} ({origin})", "good signature".green());
        }
    };

    // A signature fetched before is reused (it is checked again).
    let cached = source
        .digests()
        .first()
        .map(|(algo, hex)| store.file(*algo, hex).with_extension("sig"));
    if let Some(cached) = &cached
        && let Ok(signature) = fs::read(cached)
        && check(&signature).is_ok()
    {
        report("cached signature");
        return Ok(());
    }

    let mut failures = Vec::new();
    for location in sig_locations(source) {
        let (origin, signature) = match &location {
            SigLocation::Local(path) => {
                match resolve_local(opts.pkg_lua_dir, path)
                    .and_then(|p| Ok(fs::read(p)?))
                {
                    Ok(bytes) => (path.clone(), bytes),
                    Err(e) => {
                        failures.push(format!("{path}: {e:#}"));
                        continue;
                    }
                }
            }
            SigLocation::Url(url) => {
                if zoi_core::offline::is_offline() {
                    failures.push(format!("{url}: not cached, and offline"));
                    continue;
                }
                match fetch_small(url, store) {
                    Ok(bytes) => (url.clone(), bytes),
                    Err(e) => {
                        failures.push(format!("{url}: {e:#}"));
                        continue;
                    }
                }
            }
        };
        match check(&signature) {
            Ok(()) => {
                if let (Some(cached), SigLocation::Url(_)) =
                    (&cached, &location)
                {
                    fs::write(cached, &signature).ok();
                }
                report(&origin);
                return Ok(());
            }
            Err(e) => failures.push(format!("{origin}: {e:#}"))
        }
    }
    let sha1 = failures.iter().any(|f| f.contains("SHA1"));
    Err(anyhow!(
        "no good signature from its keys:\n  {}{}",
        failures.join("\n  "),
        if sha1 {
            "\nSequoia rejects SHA-1: drop `sig` and `keys` from this source \
             and rely on its pinned hash (verify the release once by other \
             means)."
        } else {
            ""
        }
    ))
}

/// Downloads a small file (a signature or key) and returns its bytes.
fn fetch_small(url: &str, store: &SourceStore) -> Result<Vec<u8>> {
    check_url_scheme(url)?;
    let temp = tempfile::Builder::new()
        .prefix(".fetch-")
        .tempfile_in(&store.dir)?;
    // A fresh download each time: a partial file is not resumed.
    zoi_core::download::download_file_with_progress(
        url,
        temp.path(),
        None,
        None
    )?;
    Ok(fs::read(temp.path())?)
}

/// The largest file a legacy (not prehashed) Minisign signature is checked
/// over: such a signature signs the whole file, which has to be read into
/// memory. Minisign has signed a hash of the file by default since 0.8.
const MINISIGN_LEGACY_LIMIT: u64 = 1 << 30;

/// Whether a `keys` entry is a Minisign public key: `minisign:<base64>`, or
/// a key file beside the recipe ending in `.pub` (as `minisign -G` writes
/// it).
fn is_minisign_key(spec: &str) -> bool {
    let spec = spec.trim();
    spec.starts_with("minisign:")
        || (!spec.contains("://")
            && spec.to_ascii_lowercase().ends_with(".pub"))
}

/// Loads the Minisign public key one `keys` entry names.
///
/// # Errors
///
/// Returns an error if the key file is outside the recipe's directory or
/// missing, or the key is malformed.
fn load_minisign_key(
    spec: &str,
    pkg_lua_dir: &Path
) -> Result<minisign_verify::PublicKey> {
    let spec = spec.trim();
    if let Some(encoded) = spec.strip_prefix("minisign:") {
        return minisign_verify::PublicKey::from_base64(encoded.trim())
            .map_err(|e| anyhow!("not a Minisign public key: {e}"));
    }
    let file = resolve_local(pkg_lua_dir, spec)?;
    minisign_verify::PublicKey::decode(&fs::read_to_string(file)?)
        .map_err(|e| anyhow!("not a Minisign public key file: {e}"))
}

/// Whether a signature is in Minisign's format (its first line is an
/// untrusted comment) rather than `OpenPGP`'s.
fn is_minisign_signature(signature: &[u8]) -> bool {
    signature.starts_with(b"untrusted comment:")
}

/// How much a file of `compressed` bytes may hold for its signature to be
/// checked over what it holds: 1 GiB, or 100 times its size if that is more.
/// Source archives stay far below that; a file made to keep Zoi busy does
/// not.
fn decompressed_limit(compressed: u64) -> u64 {
    compressed.saturating_mul(100).max(1 << 30)
}

/// Reads `inner`, and fails when it holds more than it may.
struct Limited<R> {
    /// What is read.
    inner: R,
    /// How many bytes may still come.
    left: u64
}

impl<R: std::io::Read> std::io::Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.left = u64::try_from(read)
            .ok()
            .and_then(|read| self.left.checked_sub(read))
            .ok_or_else(|| {
                std::io::Error::other(
                    "it decompresses to far more than a source archive holds, \
                     so its signature is not checked"
                )
            })?;
        Ok(read)
    }
}

/// Opens the data a signature covers, once per attempt.
type DataOpener<'a> = dyn Fn() -> Result<Box<dyn std::io::Read + Send>> + 'a;

/// Checks a Minisign `signature` over the data `open` reads: one good
/// signature from any of `keys` is enough.
///
/// # Errors
///
/// Returns an error if the signature is malformed, or no key verifies it.
fn verify_minisign(
    open: &DataOpener<'_>,
    signature: &[u8],
    keys: &[minisign_verify::PublicKey]
) -> Result<()> {
    let text = std::str::from_utf8(signature)
        .map_err(|_| anyhow!("the Minisign signature is not text"))?;
    let signature = minisign_verify::Signature::decode(text)
        .map_err(|e| anyhow!("malformed Minisign signature: {e}"))?;
    let mut failures = Vec::new();
    for key in keys {
        match verify_minisign_with(open, &signature, key) {
            Ok(()) => return Ok(()),
            Err(e) => failures.push(format!("{e:#}"))
        }
    }
    Err(anyhow!("bad Minisign signature: {}", failures.join("; ")))
}

/// Checks a Minisign `signature` over the data `open` reads with one `key`:
/// streamed for a prehashed signature, read whole for a legacy one.
fn verify_minisign_with(
    open: &DataOpener<'_>,
    signature: &minisign_verify::Signature,
    key: &minisign_verify::PublicKey
) -> Result<()> {
    use std::io::Read;

    match key.verify_stream(signature) {
        Ok(mut verifier) => {
            let mut reader = open()?;
            let mut buf = vec![0_u8; 1 << 16];
            loop {
                let read = reader.read(&mut buf)?;
                if read == 0 {
                    break;
                }
                verifier.update(buf.get(..read).unwrap_or_default());
            }
            verifier.finalize().map_err(|e| anyhow!("{e}"))
        }
        Err(minisign_verify::Error::UnsupportedLegacyMode) => {
            let mut data = Vec::new();
            open()?
                .take(MINISIGN_LEGACY_LIMIT.saturating_add(1))
                .read_to_end(&mut data)?;
            if u64::try_from(data.len()).unwrap_or(u64::MAX)
                > MINISIGN_LEGACY_LIMIT
            {
                return Err(anyhow!(
                    "a legacy Minisign signature over more than 1 GiB, which \
                     would have to be read into memory"
                ));
            }
            key.verify(&data, signature, true)
                .map_err(|e| anyhow!("{e}"))
        }
        Err(e) => Err(anyhow!("{e}"))
    }
}

/// Parses every certificate in `bytes`.
fn parse_certs(bytes: &[u8]) -> Result<Vec<Cert>> {
    let certs = CertParser::from_bytes(bytes)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if certs.is_empty() {
        return Err(anyhow!("no OpenPGP key found"));
    }
    Ok(certs)
}

/// Whether a `keys` entry names a file beside the recipe.
fn is_key_path(spec: &str) -> bool {
    let lower = spec.to_ascii_lowercase();
    spec.contains('/')
        || [".asc", ".gpg", ".pgp", ".key"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

/// Loads the certificates the `keys` entries name.
fn load_keys(
    keys: &[String],
    store: &SourceStore,
    opts: &SourceOptions<'_>
) -> Result<Vec<Cert>> {
    let mut certs = Vec::new();
    for spec in keys {
        certs.extend(
            load_key(spec, Some(store), opts.pkg_lua_dir)
                .with_context(|| format!("key '{}'", key_label(spec)))?
        );
    }
    Ok(certs)
}

/// A short form of a `keys` entry for messages (inline keys are long).
fn key_label(spec: &str) -> String {
    if spec.trim_start().starts_with("-----BEGIN") {
        "<inline key>".to_string()
    } else {
        spec.to_string()
    }
}

/// Loads the certificates one `keys` entry names: an inline armored key, a
/// URL, a fingerprint (looked up beside the recipe as
/// `keys/pgp/<FINGERPRINT>.asc` or `keys/<FINGERPRINT>.asc`, then in Zoi's
/// keyring and built-in keys), a key file beside the recipe, or the name of
/// a key in Zoi's keyring. Without a `store`, URLs are not fetched (static
/// checks).
///
/// # Errors
///
/// Returns an error if the key cannot be found or parsed, or a key file
/// named by a fingerprint holds another key.
fn load_key(
    spec: &str,
    store: Option<&SourceStore>,
    pkg_lua_dir: &Path
) -> Result<Vec<Cert>> {
    let spec = spec.trim();
    if spec.starts_with("-----BEGIN") {
        return parse_certs(spec.as_bytes());
    }
    if spec.starts_with("https://") || spec.starts_with("http://") {
        let Some(store) = store else {
            return Err(anyhow!("not fetched while checking the recipe"));
        };
        let keys_dir = store.dir.join("keys");
        fs::create_dir_all(&keys_dir)?;
        let cached = keys_dir.join(format!(
            "{}.asc",
            hash::calculate_string_hash(spec, HashAlgorithm::Sha256)
        ));
        if let Ok(bytes) = fs::read(&cached) {
            return parse_certs(&bytes);
        }
        if zoi_core::offline::is_offline() {
            return Err(anyhow!("not cached, and Zoi is offline"));
        }
        let bytes = fetch_small(spec, store)?;
        let certs = parse_certs(&bytes)?;
        fs::write(&cached, &bytes).ok();
        return Ok(certs);
    }
    if let Some(fpr) = zoi_core::pgp::normalize_full_fingerprint(spec) {
        for rel in [format!("keys/pgp/{fpr}.asc"), format!("keys/{fpr}.asc")] {
            if pkg_lua_dir.join(&rel).is_file() {
                let file = resolve_local(pkg_lua_dir, &rel)?;
                let certs: Vec<Cert> = parse_certs(&fs::read(file)?)?
                    .into_iter()
                    .filter(|c| c.fingerprint().to_hex() == fpr)
                    .collect();
                if certs.is_empty() {
                    return Err(anyhow!("{rel} does not hold the key {fpr}"));
                }
                return Ok(certs);
            }
        }
        if let Ok(certs) = zoi_core::pgp::get_certs_by_name_or_fingerprint(
            std::slice::from_ref(&fpr)
        ) {
            return Ok(certs);
        }
        if let Some(cert) = zoi_core::pgp::builtin_cert_by_fingerprint(&fpr) {
            return Ok(vec![cert]);
        }
        return Err(anyhow!(
            "no key {fpr} beside the recipe (keys/pgp/{fpr}.asc), in Zoi's \
             keyring or built in"
        ));
    }
    if is_key_path(spec) {
        let file = resolve_local(pkg_lua_dir, spec)?;
        return parse_certs(&fs::read(file)?);
    }
    zoi_core::pgp::validate_key_name(spec)?;
    zoi_core::pgp::get_certs_by_name_or_fingerprint(&[spec.to_string()])
}

/// How a source ends up in the build directory.
enum Placement {
    /// Copied to this path.
    Copy(PathBuf),
    /// Unpacked into this directory.
    Extract(PathBuf)
}

/// Decides how `source` (saved as `name`, a directory when `is_dir`) is
/// placed in `build_dir`.
fn placement(
    source: &Source,
    name: &str,
    is_dir: bool,
    build_dir: &Path
) -> Result<Placement> {
    let archive = !is_dir && zoi_lua::api::archive::is_extractable(name);
    match &source.extract {
        None if archive => Ok(Placement::Extract(build_dir.to_path_buf())),
        None | Some(SourceExtract::Enabled(false)) => {
            Ok(Placement::Copy(build_dir.join(name)))
        }
        Some(_) if !archive => Err(anyhow!(
            "`extract` is set, but '{name}' is not an archive Zoi can unpack \
             (a tarball or a .zip)"
        )),
        Some(SourceExtract::Enabled(true)) => {
            Ok(Placement::Extract(build_dir.to_path_buf()))
        }
        Some(SourceExtract::Into(dir)) => {
            let out = utils::safe_join(build_dir, Path::new(dir))
                .ok()
                .filter(|out| out != build_dir)
                .ok_or_else(|| {
                    anyhow!(
                        "`extract = \"{dir}\"` must name a directory inside \
                         the build directory"
                    )
                })?;
            Ok(Placement::Extract(out))
        }
    }
}

/// Places the verified `file` of `source` in `build_dir`.
fn place(
    source: &Source,
    name: &str,
    file: &Path,
    build_dir: &Path
) -> Result<PathBuf> {
    match placement(source, name, file.is_dir(), build_dir)? {
        Placement::Copy(dest) => {
            if file.is_dir() {
                utils::copy_dir_all(file, &dest)?;
            } else {
                fs::copy(file, &dest)?;
            }
            Ok(dest)
        }
        Placement::Extract(out) => {
            zoi_lua::api::archive::extract_archive(file, name, &out)
                .with_context(|| format!("unpacking {name}"))?;
            if source.keep {
                let dest = build_dir.join(name);
                fs::copy(file, &dest)?;
                return Ok(dest);
            }
            Ok(out)
        }
    }
}

/// A problem [`check`] found in a recipe's sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIssue {
    /// Whether it stops the build (an error) or is advice (a warning).
    pub error: bool,
    /// What is wrong.
    pub message: String
}

/// Checks the `sources` of `pkg` without fetching anything: every source
/// has a `url` or a `path`, a well-formed digest (required for URLs),
/// https URLs, a path inside the recipe's directory, resolvable keys, a
/// `sig` with `keys`, and a valid `name` and `extract`.
pub fn check(pkg: &Package, pkg_lua_dir: &Path) -> Vec<SourceIssue> {
    let mut issues = Vec::new();
    let mut error = |message: String| {
        issues.push(SourceIssue {
            error: true,
            message
        });
    };
    let mut warnings = Vec::new();
    let mut names = std::collections::HashSet::new();

    for source in &pkg.sources {
        let label = source.label();
        let name = match source_name(source) {
            Ok(name) => name,
            Err(e) => {
                error(format!("sources: '{label}': {e}"));
                continue;
            }
        };
        if !names.insert(name.clone()) {
            error(format!(
                "sources: two sources are saved as '{name}'; give one a `name`"
            ));
        }
        for problem in source.digest_errors() {
            error(format!("sources: '{name}': {problem}"));
        }
        match (&source.path, source.url.is_empty()) {
            (Some(_), false) => error(format!(
                "sources: '{name}' has both `url` and `path`; use one"
            )),
            (None, true) => {
                error(format!("sources: '{name}' needs a `url` or a `path`"));
            }
            (None, false) => {
                if source.digests().is_empty() {
                    error(format!(
                        "sources: '{name}' is downloaded but pins no digest; \
                         add `sha512 = \"...\"`"
                    ));
                }
                for url in &source.url {
                    if url.starts_with("http://") {
                        warnings.push(format!(
                            "sources: '{name}': {url} is plain http; use \
                             https where upstream offers it"
                        ));
                    } else if let Err(e) = check_url_scheme(url) {
                        error(format!("sources: '{name}': {e}"));
                    }
                }
            }
            (Some(path), true) => match resolve_local(pkg_lua_dir, path) {
                Ok(file) if file.is_dir() && !source.digests().is_empty() => {
                    error(format!(
                        "sources: '{name}': {path} is a directory, which \
                         cannot be pinned with a digest"
                    ));
                }
                Ok(file) => {
                    if let Err(e) = placement(
                        source,
                        &name,
                        file.is_dir(),
                        Path::new("/build")
                    ) {
                        error(format!("sources: '{name}': {e}"));
                    }
                }
                Err(e) => error(format!("sources: '{name}': {e}"))
            }
        }
        if source.path.is_none()
            && let Err(e) = placement(source, &name, false, Path::new("/build"))
        {
            error(format!("sources: '{name}': {e}"));
        }
        match (source.sig.is_empty(), source.keys.is_empty()) {
            (true, false) => {
                error(format!("sources: '{name}' has `keys` but no `sig`"));
            }
            (false, true) => {
                error(format!("sources: '{name}' has `sig` but no `keys`"));
            }
            _ => {}
        }
        for location in sig_locations(source) {
            if let SigLocation::Local(path) = location
                && let Err(e) = resolve_local(pkg_lua_dir, &path)
            {
                error(format!("sources: '{name}': signature {e}"));
            }
        }
        if source.sig_decompressed && source.sig.is_empty() {
            warnings.push(format!(
                "sources: '{name}': sig_decompressed without `sig` does \
                 nothing"
            ));
        }
        for spec in &source.keys {
            if is_minisign_key(spec) {
                if let Err(e) = load_minisign_key(spec, pkg_lua_dir) {
                    error(format!("sources: '{name}': key '{spec}': {e:#}"));
                }
                continue;
            }
            if spec.starts_with("http://") || spec.starts_with("https://") {
                warnings.push(format!(
                    "sources: '{name}': key {spec} is fetched by URL (trusted \
                     on first use); ship it beside the recipe \
                     (keys/pgp/<FINGERPRINT>.asc) and list its fingerprint"
                ));
                continue;
            }
            match load_key(spec, None, pkg_lua_dir) {
                Ok(certs) => {
                    for cert in &certs {
                        let Some(why) = zoi_core::pgp::explain_policy_rejection(
                            std::slice::from_ref(cert),
                            &[]
                        ) else {
                            continue;
                        };
                        // A signature verifies as of when it was made, which
                        // is unknown here: a key that was valid at some point
                        // and has expired since still verifies the signatures
                        // it made before, so only the build can tell. A key
                        // bound with SHA-1 does not: fetching refuses it
                        // outright.
                        let sha1 =
                            why.contains("SHA1") || why.contains("SHA-1");
                        if !sha1 && zoi_core::pgp::ever_valid_for_signing(cert)
                        {
                            warnings.push(format!(
                                "sources: '{name}': key {} is not valid today \
                                 ({why}); signatures made while it was valid \
                                 still verify, and the build checks them",
                                cert.fingerprint()
                            ));
                        } else {
                            error(format!(
                                "sources: '{name}': signatures from key {} \
                                 never verify: {why}.{}",
                                cert.fingerprint(),
                                if why.contains("SHA1") {
                                    " Drop `sig` and `keys` from this source \
                                     and rely on its pinned hash."
                                } else {
                                    ""
                                }
                            ));
                        }
                    }
                }
                Err(e) => error(format!(
                    "sources: '{name}': key '{}': {e:#}",
                    key_label(spec)
                ))
            }
        }
    }
    issues.extend(warnings.into_iter().map(|message| SourceIssue {
        error: false,
        message
    }));
    issues
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::{
        Limited, Placement, SigLocation, Source, SourceExtract,
        decompressed_limit, is_minisign_key, is_minisign_signature,
        load_minisign_key, placement, sig_locations, source_name,
        verify_minisign
    };

    /// The public key of minisign-verify's own test vectors.
    const MINISIGN_KEY: &str =
        "minisign:RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";

    /// A prehashed Minisign signature of `test` by [`MINISIGN_KEY`].
    const PREHASHED_SIG: &str =
        "untrusted comment: signature from minisign secret \
         key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/\
         z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: \
         timestamp:1556193335\tfile:test\ny/rUw2y8/hOUYjZU71eHp/\
         Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==\n";

    /// A legacy Minisign signature of `test` by [`MINISIGN_KEY`].
    const LEGACY_SIG: &str = "untrusted comment: signature from minisign \
                              secret key\n\
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
trusted comment: timestamp:1555779966\tfile:test\n\
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==\n";

    /// Checks `signature` over `data` with [`MINISIGN_KEY`].
    fn minisign_check(data: &'static [u8], signature: &str) -> bool {
        let dir = std::path::Path::new("/");
        let key = load_minisign_key(MINISIGN_KEY, dir).expect("key");
        let open = || -> anyhow::Result<Box<dyn std::io::Read + Send>> {
            Ok(Box::new(data))
        };
        verify_minisign(&open, signature.as_bytes(), &[key]).is_ok()
    }

    #[test]
    fn minisign_signatures_verify() {
        assert!(minisign_check(b"test", PREHASHED_SIG));
        assert!(minisign_check(b"test", LEGACY_SIG));
        assert!(!minisign_check(b"Test", PREHASHED_SIG));
        assert!(!minisign_check(b"Test", LEGACY_SIG));
    }

    #[test]
    fn minisign_keys_and_signatures_are_told_apart() {
        assert!(is_minisign_key(MINISIGN_KEY));
        assert!(is_minisign_key("keys/minisign.pub"));
        assert!(!is_minisign_key("https://example.org/minisign.pub"));
        assert!(!is_minisign_key("259B3792B3D6D319212CC4DCD5BF9FEB0313653A"));
        assert!(!is_minisign_key("keys/upstream.asc"));
        assert!(is_minisign_signature(PREHASHED_SIG.as_bytes()));
        assert!(!is_minisign_signature(b"-----BEGIN PGP SIGNATURE-----"));
        assert!(
            load_minisign_key("minisign:not-a-key", std::path::Path::new("/"))
                .is_err()
        );
    }

    #[test]
    fn names_come_from_name_url_or_path() {
        let by_url = Source {
            url: vec!["https://example.org/dl/foo-1.0.tar.xz?x=1".to_string()],
            ..Default::default()
        };
        assert_eq!(
            source_name(&by_url).ok().as_deref(),
            Some("foo-1.0.tar.xz")
        );
        let by_path = Source {
            path: Some("patches/fix.patch".to_string()),
            ..Default::default()
        };
        assert_eq!(source_name(&by_path).ok().as_deref(), Some("fix.patch"));
        let escaping = Source {
            name: Some("../x".to_string()),
            ..Default::default()
        };
        assert!(source_name(&escaping).is_err());
    }

    #[test]
    fn sig_suffixes_follow_every_mirror() {
        let source = Source {
            url: vec![
                "https://a.example/f.tar.xz".to_string(),
                "https://b.example/f.tar.xz".to_string(),
            ],
            sig: vec![".sig".to_string()],
            ..Default::default()
        };
        let urls: Vec<String> = sig_locations(&source)
            .into_iter()
            .filter_map(|l| match l {
                SigLocation::Url(u) => Some(u),
                SigLocation::Local(_) => None
            })
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://a.example/f.tar.xz.sig".to_string(),
                "https://b.example/f.tar.xz.sig".to_string()
            ]
        );
    }

    #[test]
    fn extract_defaults_to_archives_only() {
        let build = std::path::Path::new("/b");
        let source = Source::default();
        assert!(matches!(
            placement(&source, "f.tar.gz", false, build),
            Ok(Placement::Extract(_))
        ));
        assert!(matches!(
            placement(&source, "fix.patch", false, build),
            Ok(Placement::Copy(_))
        ));
        let forced = Source {
            extract: Some(SourceExtract::Enabled(true)),
            ..Default::default()
        };
        assert!(placement(&forced, "fix.patch", false, build).is_err());
        let escaping = Source {
            extract: Some(SourceExtract::Into("../x".to_string())),
            ..Default::default()
        };
        assert!(placement(&escaping, "f.tar.gz", false, build).is_err());
    }

    #[test]
    fn a_signature_is_not_checked_over_endless_data() {
        assert_eq!(decompressed_limit(10), 1 << 30);
        assert_eq!(decompressed_limit(1 << 30), 100 << 30);
        assert_eq!(decompressed_limit(u64::MAX), u64::MAX);

        let limited = |left| Limited {
            inner: std::io::repeat(0).take(1 << 20),
            left
        };
        let mut data = Vec::new();
        limited(1 << 20)
            .read_to_end(&mut data)
            .expect("just enough");
        assert_eq!(data.len(), 1 << 20);
        assert!(limited((1 << 20) - 1).read_to_end(&mut data).is_err());

        // The checks of both kinds of signature fail by it.
        let key = load_minisign_key(MINISIGN_KEY, std::path::Path::new("/"))
            .expect("key");
        for signature in [PREHASHED_SIG, LEGACY_SIG] {
            let error = verify_minisign(
                &|| Ok(Box::new(limited(10))),
                signature.as_bytes(),
                std::slice::from_ref(&key)
            )
            .expect_err("too much data");
            assert!(error.to_string().contains("far more"), "{error:#}");
        }
    }
}
