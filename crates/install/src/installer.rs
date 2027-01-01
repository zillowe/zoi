//! Main installer logic.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use serde::{Deserialize, Serialize};
use zoi_core::progress::{self, Code, Phase, State};
use zoi_core::screen::{Live, Stage, Step};
use zoi_core::{cache, config, pgp, pkgdir, recorder, types, utils};
use zoi_db as db;
use zoi_hooks as hooks;
use zoi_package::installed_base::Base;
use zoi_resolver::local;

use crate::delta_plan::Planner;
use crate::pkg_install::Placed;
use crate::resolver::InstallNode;
use crate::{manifest, plan, prebuilt, split, util};

/// Whether progress output is condensed: archives that verified, and
/// packages that installed, leave no line of their own (warnings and errors
/// still do). Set by [`quiet_progress`] while a caller shows its own
/// summary.
static QUIET_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Restores the previous [`quiet_progress`] setting when dropped.
pub struct QuietProgressGuard {
    /// The setting before this guard changed it.
    previous: bool
}

impl Drop for QuietProgressGuard {
    fn drop(&mut self) {
        QUIET_PROGRESS
            .store(self.previous, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Condenses progress output (see [`QUIET_PROGRESS`]) until the returned
/// guard is dropped.
#[must_use]
pub fn quiet_progress(enabled: bool) -> QuietProgressGuard {
    QuietProgressGuard {
        previous: QUIET_PROGRESS
            .swap(enabled, std::sync::atomic::Ordering::Relaxed)
    }
}

/// Whether progress output is condensed (see [`quiet_progress`]).
pub(crate) fn is_quiet() -> bool {
    QUIET_PROGRESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The lock serialising work on one cached archive file within this
/// process.
fn archive_lock(path: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    static LOCKS: std::sync::LazyLock<
        std::sync::Mutex<
            std::collections::HashMap<
                PathBuf,
                std::sync::Arc<std::sync::Mutex<()>>
            >
        >
    > = std::sync::LazyLock::new(Default::default);
    let mut locks = LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::sync::Arc::clone(locks.entry(path.to_path_buf()).or_default())
}

/// The lock serialising installs into one package's store directory within
/// this process. Sub-packages of a split package (`llvm:lld`,
/// `llvm:compiler-rt`) share that directory, its version directory, its
/// `latest` link and its dependents, and the same stage of a parallel
/// install may hold several of them.
fn package_lock(package_dir: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    static LOCKS: std::sync::LazyLock<
        std::sync::Mutex<
            std::collections::HashMap<
                PathBuf,
                std::sync::Arc<std::sync::Mutex<()>>
            >
        >
    > = std::sync::LazyLock::new(Default::default);
    let mut locks = LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::sync::Arc::clone(locks.entry(package_dir.to_path_buf()).or_default())
}

/// Downloads and caches a package archive.
///
/// This function handles:
/// - Checking pkg-dirs and the archive cache.
/// - Downloading from mirrors if not found locally.
/// - Verifying hashes and PGP signatures.
///
/// When `force_redownload` is set, any cached archive, signature, or
/// partial download for this package is discarded and the archive is
/// fetched fresh, and not made with deltas.
///
/// Returns the archive path, and its digest with those of the registry's
/// trusted keys whose signature on it verified: none if it was not checked.
///
/// # Errors
///
/// Returns an error if:
/// - The configuration cannot be read.
/// - The archive cache directory cannot be created.
/// - Zoi is offline and the archive is missing.
/// - The download fails.
/// - Hash verification fails.
/// - Signature verification fails.
pub fn download_and_cache_archive(
    node: &InstallNode,
    details: &plan::PrebuiltDetails,
    step: Option<&Step>,
    verbose: bool,
    force_redownload: bool
) -> Result<(PathBuf, types::InstalledArchive)> {
    let package = node.progress_name();
    let _working = progress::Working::on_package(&package);
    fetch_archive(node, details, step, verbose, force_redownload)
        .map_err(|error| {
            // The synced index can be older than what the registry has.
            crate::published::after_failed_download(node, &details.info, error)
        })
        .map_err(|e| Code::Verification.mark(e))
}

/// The archive of `node` as its registry published it, as
/// [`download_and_cache_archive`] returns it: for one that goes to another
/// computer or folder. One that was made with deltas has other bytes than the
/// published checksum and a detached signature are of. Only the cache has a
/// note of where it came from, which would be worth nothing where others can
/// write one. So it is downloaded anew.
///
/// # Errors
///
/// Returns an error in the cases named there, and if only an archive that was
/// made with deltas can be had.
pub fn download_published_archive(
    node: &InstallNode,
    details: &plan::PrebuiltDetails,
    step: Option<&Step>,
    verbose: bool
) -> Result<PathBuf> {
    let whole = plan::PrebuiltDetails {
        delta: None,
        ..details.clone()
    };
    let cached = util::get_filename_from_url(&details.info.final_url)
        .and_then(|file| cache::cached_archive(&details.info.folder, file));
    let is_made = cached.is_some_and(|archive| is_rebuild(&archive));
    let (archive, _) =
        download_and_cache_archive(node, &whole, step, verbose, is_made)?;
    if is_rebuild(&archive) {
        return Err(Code::Download.mark(anyhow!(
            "The published archive of {} {} cannot be downloaded now. The one \
             in the cache was made with a delta, and is only of use on this \
             computer",
            node.pkg.name,
            node.store_version()
        )));
    }
    Ok(archive)
}

/// Whether the archive of `details` is here. One that was made with deltas is
/// of no use on another computer or in another folder, `elsewhere` (see
/// [`download_published_archive`]). It is not checked: an install does that.
#[must_use]
pub fn is_here(details: &plan::PrebuiltDetails, elsewhere: bool) -> bool {
    let folder = &details.info.folder;
    util::get_filename_from_url(&details.info.final_url).is_some_and(|file| {
        pkgdir::find_in_pkg_dirs(folder, file).is_some()
            || cache::cached_archive(folder, file)
                .is_some_and(|archive| !elsewhere || !is_rebuild(&archive))
    })
}

/// Does the work of [`download_and_cache_archive`].
///
/// # Errors
///
/// Returns an error in the cases named there.
fn fetch_archive(
    node: &InstallNode,
    details: &plan::PrebuiltDetails,
    step: Option<&Step>,
    verbose: bool,
    force_redownload: bool
) -> Result<(PathBuf, types::InstalledArchive)> {
    let config = config::read_config()?;
    let signature_policy = config
        .policy
        .signature_enforcement
        .as_ref()
        .filter(|p| p.enable);

    // The package's own place in the cache: another repository can have an
    // archive of the same name.
    let archive_dir = utils::safe_join(
        &cache::get_archive_cache_root()?,
        &details.info.folder
    )?;
    fs::create_dir_all(&archive_dir)?;

    // `final_url` comes from registry metadata, so it is untrusted input. The
    // helper only returns a value that is a single inert path component;
    // anything else (empty, or carrying separators/dot segments) falls back to
    // a fixed name rather than being joined onto the cache root.
    //
    // The fallback is unique per URL. A fixed name made every package whose
    // URL was refused share one cached file: the first download was then
    // reused for all of them and failed their hash checks.
    let fallback_filename = format!(
        "archive-{}.zpa",
        zoi_core::hash::calculate_string_hash(
            &details.info.final_url,
            zoi_core::hash::DEFAULT_ALGORITHM
        )
        .get(..16)
        .unwrap_or_default()
    );
    let archive_filename = util::get_filename_from_url(&details.info.final_url)
        .unwrap_or(&fallback_filename);

    // Defence in depth: assert the invariant the helper promises, so a future
    // change to that helper cannot silently reintroduce a writable path.
    let cached_archive_path =
        utils::safe_join(&archive_dir, Path::new(archive_filename))?;
    let part_path = archive_dir.join(format!("{archive_filename}.part"));
    let sig_filename = format!("{archive_filename}.sig");
    let cached_sig_path =
        utils::safe_join(&archive_dir, Path::new(&sig_filename))?;

    // Nodes are prepared in parallel, and two of them can need the same
    // archive (a split package requested both bare and as its main
    // sub-package). Without this they downloaded it twice at once into the
    // same `.part` file; now the second waits and finds it cached.
    let archive_lock = archive_lock(&cached_archive_path);
    let _archive_guard = archive_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let has_authorities =
        registry_authorities(&config, &node.registry_handle).is_some();
    let pgp_identifiers = trusted_identifiers(&config, &node.registry_handle);
    let has_pgp_identifiers = pgp_identifiers
        .as_ref()
        .is_some_and(|keys| !keys.is_empty());
    let is_source_bundle =
        matches!(archive_filename.rsplit('.').next(), Some("zsa"));

    let mut record = types::InstalledArchive::default();

    // Track whether the archive was rebuilt from a delta so we can skip
    // the whole-archive checksum (per-pool-entry integrity was already
    // verified during delta application).
    let mut delta_applied = false;

    // The one that is there, or one that was put into the cache by hand,
    // which is only read: a download goes to the package's own place.
    let find_cached =
        || cache::cached_archive(&details.info.folder, archive_filename);

    // Offline there is nothing to fetch it from again.
    let force_redownload = force_redownload
        && !(zoi_core::offline::is_offline() && find_cached().is_some());
    if force_redownload {
        // The archive below is fetched fresh, not resumed. The cached one is
        // only replaced once the new one is there: it can be the last copy
        // of a build the registry no longer has.
        fs::remove_file(&part_path).ok();
        if step.is_none() {
            println!(
                "Downloading the archive again: {}",
                archive_filename.cyan()
            );
        }
    }

    // Prints what is worth keeping.
    let report = |msg: String| {
        if let Some(step) = step {
            step.note(msg);
        } else {
            println!("{msg}");
        }
    };
    // Prints that something is as it should be.
    let verified_line = |msg: String| {
        if let Some(step) = step {
            step.detail(msg);
        } else {
            println!("{msg}");
        }
    };

    // Downloads the full archive into the cache. A freshly downloaded
    // archive invalidates any cached detached signature: cache names carry
    // no revision, so that `.sig` may belong to an earlier build.
    let download_full = || -> Result<PathBuf> {
        if part_path.exists() && step.is_none() {
            println!("Resuming partial download: {}", part_path.display());
        }

        let mut last_error = None;
        // The main link, the registry's mirrors, then `cache_mirrors`; a
        // download that fails or stalls moves on to the next. The hash and
        // signature checks below apply whichever one served it.
        let candidate_urls = util::archive_candidate_urls(&details.info);
        let mut downloaded = false;
        for candidate_url in candidate_urls {
            match util::download_file_with_progress(
                &candidate_url,
                &part_path,
                step,
                Some(details.download_size)
            ) {
                Ok(()) => {
                    downloaded = true;
                    break;
                }
                Err(e) => last_error = Some((candidate_url, e))
            }
        }
        if !downloaded {
            let (url, error) = last_error.ok_or_else(|| {
                anyhow!("archive download failed but no error recorded")
            })?;
            let code = Code::of(&error).unwrap_or(Code::Download);
            return Err(code.mark(anyhow!(
                "Failed to download package archive from {url}: {error}"
            )));
        }

        fs::remove_file(&cached_sig_path).ok();
        fs::remove_file(checksum_note(&cached_archive_path)).ok();
        fs::remove_file(rebuild_note(&cached_archive_path)).ok();
        fs::rename(&part_path, &cached_archive_path)?;
        Ok(cached_archive_path.clone())
    };

    let mut from_cache = false;
    let mut archive_path = if let Some(path) =
        pkgdir::find_in_pkg_dirs(&details.info.folder, archive_filename)
    {
        if step.is_none() {
            println!("Found archive in pkg-dir: {}", path.display());
        }
        path
    } else if let Some(path) = find_cached().filter(|_| !force_redownload) {
        if step.is_none() {
            println!("Using cached archive: {}", path.display());
        }
        from_cache = true;
        path
    } else {
        if zoi_core::offline::is_offline() {
            return Err(Code::Offline.mark(anyhow!(
                "Archive not found in cache and cannot download: Zoi is in \
                 offline mode. Missing: {archive_filename}"
            )));
        }

        // The archive can be made from an earlier build and deltas (see
        // `delta_plan`). Whatever is wrong with one (also a missing or
        // invalid signature) leads to the full download below. The rebuilt
        // archive is written to `cached_archive_path` and goes through the
        // embedded signature check below like any download. The checksum of
        // the whole archive is skipped for it: it is compressed anew, and
        // applying the delta checked each file in it. Not on forced
        // downloads, which must fetch fresh bytes.
        delta_applied = !force_redownload
            && match make_from_deltas(
                node,
                details,
                &cached_archive_path,
                step,
                verbose,
                pgp_identifiers.as_deref(),
                &report
            ) {
                Ok(applied) => applied,
                Err(e) => {
                    report(format!(
                        "{} {}: no delta used ({e:#}); downloading the whole \
                         archive, {}.",
                        "::".bold().yellow(),
                        node.pkg.name.cyan(),
                        utils::format_bytes(details.download_size)
                    ));
                    false
                }
            };

        // If the delta succeeded, `cached_archive_path` now exists and
        // the normal flow will pick it up. Otherwise continue to download.
        if delta_applied {
            cached_archive_path.clone()
        } else {
            match (download_full(), find_cached()) {
                (Err(e), Some(path)) if force_redownload => {
                    report(format!(
                        "{} {e:#}. Using the cached archive.",
                        "Warning:".yellow()
                    ));
                    from_cache = true;
                    path
                }
                (downloaded, _) => downloaded?
            }
        }
    };

    // Delta-rebuilt archives already passed per-pool-entry structural
    // verification inside `apply_zpa_delta`, and their tar+zstd byte
    // stream will differ from the original, so skip the whole-archive
    // checksum for them.
    // The checksum known here for this build. When it is not that of the
    // archive, the published one is fetched: the build can have been replaced
    // since the last sync. Offline this is all there is.
    let noted = from_cache.then(|| noted_checksum(&archive_path)).flatten();
    let synced_hash = || indexed_hash(node).or_else(|| noted.clone());
    let indexed = details
        .info
        .hash_url
        .as_ref()
        .filter(|_| !delta_applied)
        .and_then(|_| indexed_hash(node));
    let as_indexed = match &indexed {
        Some(hash) => {
            util::file_hash_matches(&archive_path, hash)?
                || (from_cache && is_rebuild_of(&archive_path, hash))
        }
        None => false
    };
    let expected_hash = match &details.info.hash_url {
        Some(_) if delta_applied => None,
        Some(_) if as_indexed => indexed,
        Some(_) if zoi_core::offline::is_offline() => {
            match synced_hash() {
                Some(hash) => Some(hash),
                // Without a checksum the archive's signature has to vouch for
                // it: that is only possible with trusted keys, which make the
                // signature check below mandatory.
                None if has_pgp_identifiers => None,
                None => {
                    return Err(unverifiable_offline(node, archive_filename));
                }
            }
        }
        Some(hash_url) => {
            match util::get_expected_hash(hash_url, Some(archive_filename)) {
                Ok(hash) => Some(hash),
                Err(error) => match synced_hash() {
                    Some(hash) => Some(hash),
                    // A cached build the registry no longer has: as offline.
                    None if from_cache && has_pgp_identifiers => None,
                    None => {
                        return Err(anyhow!(
                            "Unable to obtain the required checksum for '{}': \
                             {error}",
                            node.pkg.name
                        ));
                    }
                }
            }
        }
        None => None
    };
    if let (Some(hash_url), Some(hash)) =
        (&details.info.hash_url, expected_hash)
    {
        let mut hash = hash;
        // A cached archive is checked silently first: one that is stale
        // (see below) is expected after a revision bump and only gets a
        // one-line note, not the full mismatch report.
        let matches = if from_cache || as_indexed {
            let ok = as_indexed
                || util::file_hash_matches(&archive_path, &hash)?
                || is_rebuild_of(&archive_path, &hash);
            if ok && !is_quiet() {
                verified_line(format!(
                    "{} Hash verified: {} ({})",
                    "::".bold().blue(),
                    archive_filename.cyan(),
                    hash.trim()
                        .to_lowercase()
                        .get(..12)
                        .unwrap_or_default()
                        .dimmed()
                ));
            }
            ok
        } else {
            util::verify_file_hash(&archive_path, &hash, step)?
        };
        if !matches {
            // Cache names carry the version but not the revision, so a
            // cached archive can be an earlier build of the same version, and
            // a download resumed from a `.part` left by an earlier attempt
            // can join the start of one build to the rest of another. Both
            // are stale cache data, not tampering: download it once more
            // from scratch.
            if zoi_core::offline::is_offline() {
                return Err(anyhow!(
                    "Hash verification failed for {archive_filename} ({}): it \
                     is not the archive published as version {}",
                    node.pkg.name,
                    node.store_version()
                ));
            }
            report(format!(
                "{} {} {}; downloading it again from scratch.",
                "::".bold().yellow(),
                if from_cache { "Cached" } else { "Downloaded" },
                if from_cache {
                    format!("{archive_filename} is an earlier build")
                } else {
                    format!("{archive_filename} does not match its checksum")
                }
                .cyan()
            ));
            // A registry that is publishing a new build of this package
            // uploads the archive and its `.hash` one after the other, so for
            // a moment one can be from the new build and the other from the
            // old. Each attempt therefore fetches the hash again as well, and
            // the later attempts wait a little for the upload to finish.
            let retry_delays_secs: [u64; 3] = [0, 3, 10];
            let mut verified = false;
            for (attempt, delay) in retry_delays_secs.into_iter().enumerate() {
                if delay > 0 {
                    report(format!(
                        "{} Still no match; trying again in {delay}s (the \
                         registry may be publishing a new build).",
                        "::".bold().yellow()
                    ));
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                }
                if attempt > 0 || !from_cache {
                    match util::get_expected_hash(
                        hash_url,
                        Some(archive_filename)
                    ) {
                        Ok(fresh) => hash = fresh,
                        Err(error) => {
                            if verbose {
                                println!(
                                    "{} could not fetch the checksum again \
                                     ({error}); keeping the one already \
                                     fetched.",
                                    "Warning:".yellow()
                                );
                            }
                        }
                    }
                }
                fs::remove_file(&cached_archive_path).ok();
                fs::remove_file(&part_path).ok();
                archive_path = download_full()?;
                if util::verify_file_hash(&archive_path, &hash, step)? {
                    verified = true;
                    break;
                }
            }
            if !verified {
                return Err(anyhow!(
                    "Hash verification failed for {archive_filename} ({})",
                    node.pkg.name
                ));
            }
        }
        record.digest = zoi_core::hash::normalize_digest(&hash);
        // For later, when the registry has moved on to another version and
        // there is no connection to ask it for this one's checksum.
        if (from_cache || archive_path == cached_archive_path)
            && let Err(e) = fs::write(
                checksum_note(&archive_path),
                format!("{}\n", hash.trim().to_lowercase())
            )
            && verbose
        {
            println!(
                "{} could not note the checksum of {archive_filename}: {e}",
                "Warning:".yellow()
            );
        }
    }

    validate_signature_requirements(
        signature_policy.is_some(),
        details.info.pgp_url.is_some(),
        has_pgp_identifiers
    )?;

    // An embedded signature travels inside the archive itself, so it is
    // preferred over a detached sidecar: it works even when the archive is
    // distributed out-of-band without its `.sig`. Pooled `.zpa` archives
    // carry a `manifest.sig` (which, through the manifest's `.pkg.lua`
    // digest, also covers the bundled definition); `.zsa` source bundles
    // carry a `<name>.pkg.lua.sig`. This runs for delta-rebuilt archives
    // too: the delta container carries the manifest and its signature
    // verbatim.
    let mut embedded_verified = false;
    let mut signature_checked = false;
    if has_pgp_identifiers && let Some(ref identifiers) = pgp_identifiers {
        let trusted_certs = pgp::get_certs_by_name_or_fingerprint(identifiers)?;
        let result = if is_source_bundle {
            crate::archive_trust::verify_embedded_bundle_signature(
                &archive_path,
                &trusted_certs
            )
            // A build of it is not what they signed.
            .map(|verified| verified.map(|_| Vec::new()))
        } else {
            try_verify_embedded_signature(node, &archive_path, trusted_certs)
        };
        match result {
            Ok(Some(signers)) => {
                record.signers = signers;
                if !is_quiet() {
                    verified_line(format!(
                        "{} Signature verified: {} ({})",
                        "::".bold().green(),
                        archive_filename.cyan(),
                        if delta_applied {
                            "embedded, rebuilt from delta"
                        } else {
                            "embedded"
                        }
                    ));
                }
                embedded_verified = true;
                signature_checked = true;
            }
            Ok(None) => {}
            Err(e) => {
                if delta_applied {
                    // Never leave an unverifiable rebuild in the cache, where
                    // the next run would pick it up as a cached download.
                    fs::remove_file(&cached_archive_path).ok();
                }
                return Err(anyhow!(
                    "Embedded signature verification failed for \
                     {archive_filename} ({}): {e}",
                    node.pkg.name
                ));
            }
        }
    }

    if delta_applied {
        // The next use of the cached archive checks it against the published
        // hash, which a rebuild cannot have.
        let published = details
            .info
            .hash_url
            .as_ref()
            .and_then(|url| {
                util::get_expected_hash(url, Some(archive_filename)).ok()
            })
            .filter(|hash| !hash.is_empty())
            .or_else(synced_hash);
        record.digest = published
            .as_deref()
            .and_then(zoi_core::hash::normalize_digest);
        if let Some(published) = published
            && let Err(e) = record_rebuild(&archive_path, &published)
            && verbose
        {
            println!(
                "{} could not note that {archive_filename} was rebuilt from a \
                 delta: {e}",
                "Warning:".yellow()
            );
        }
        // Detached `.sig` sidecars sign the publisher's original bytes, which
        // the rebuilt tar+zstd stream differs from by design, so for a
        // delta-rebuilt archive only the embedded signature can vouch for
        // it. `make_from_deltas` already refuses rebuilds that lack one when
        // keys are configured; this keeps that invariant local to the
        // check.
        if has_pgp_identifiers && !embedded_verified {
            fs::remove_file(&cached_archive_path).ok();
            return Err(anyhow!(
                "Delta-rebuilt archive for '{}' carries no verifiable \
                 embedded signature; retry to download the full archive.",
                node.pkg.name
            ));
        }
        if !has_pgp_identifiers && verbose {
            println!(
                "{}",
                "No trusted keys configured; delta-rebuilt archive is trusted \
                 through the delta and pool hashes only."
                    .dimmed()
            );
        }
    } else if !embedded_verified
        && let Some(pgp_url) = &details.info.pgp_url
        && let Some(ref identifiers) = pgp_identifiers
        && !identifiers.is_empty()
    {
        // One from a pkg-dir (an offline package set) or put into the cache
        // by hand brings its signature next to it.
        let beside = sidecar_signature(&archive_path);
        let sig_path = if beside.is_file() {
            beside
        } else if cached_sig_path.exists() {
            cached_sig_path.clone()
        } else {
            if zoi_core::offline::is_offline() {
                return Err(anyhow!(
                    "Signature of {archive_filename} (version {} of '{}') not \
                     found in it, next to it or in the cache, and Zoi is \
                     offline: put {sig_filename} beside the archive.",
                    node.store_version(),
                    node.pkg.name
                ));
            }
            let temp_dir =
                tempfile::Builder::new().prefix("zoi-sig-dl-").tempdir()?;
            let temp_sig_path = temp_dir.path().join(&sig_filename);
            let mut last_error = None;
            let mut downloaded = false;
            for candidate_url in cache::mirror_candidate_urls(pgp_url) {
                match util::download_file_with_progress(
                    &candidate_url,
                    &temp_sig_path,
                    step,
                    None
                ) {
                    Ok(()) => {
                        downloaded = true;
                        break;
                    }
                    Err(e) => last_error = Some((candidate_url, e))
                }
            }
            if !downloaded {
                let (url, error) = last_error.ok_or_else(|| {
                    anyhow!("signature download failed but no error recorded")
                })?;
                let code = Code::of(&error).unwrap_or(Code::Download);
                return Err(code.mark(anyhow!(
                    "Failed to download signature from {url}: {error}"
                )));
            }
            fs::copy(&temp_sig_path, &cached_sig_path)?;
            cached_sig_path.clone()
        };

        if verbose {
            println!("Verifying signature...");
        }
        let trusted_certs = pgp::get_certs_by_name_or_fingerprint(identifiers)?;
        record.signers = pgp::verify_trusted_signature(
            &archive_path,
            &sig_path,
            trusted_certs
        )
        .map_err(|e| {
            anyhow!(
                "Signature verification failed for {archive_filename} ({}): \
                 {e}",
                node.pkg.name
            )
        })?;
        signature_checked = true;
        if !is_quiet() {
            verified_line(format!(
                "{} Signature verified: {} (detached)",
                "::".bold().green(),
                archive_filename.cyan()
            ));
        }
    } else if !embedded_verified
        && details.info.pgp_url.is_none()
        && has_pgp_identifiers
    {
        // A registry with trusted keys signs what it publishes: an archive
        // that carries no signature and has no `.sig` is refused, not
        // installed with a warning.
        return Err(anyhow!(
            "{archive_filename} ({}) is not signed, but registry '{}' has \
             trusted keys{}. Refusing to install it.",
            node.pkg.name,
            node.registry_handle,
            if has_authorities {
                ""
            } else {
                " (signature enforcement)"
            }
        ));
    }

    // With an embedded signature this was checked above.
    if !embedded_verified
        && !is_source_bundle
        && requires_identity(&node.registry_handle)?
    {
        crate::archive_trust::scan_archive(&archive_path)?
            .manifest
            .as_ref()
            .ok_or_else(|| anyhow!("the archive has no manifest"))
            .and_then(|manifest| check_manifest_identity(node, manifest))
            .map_err(|e| {
                anyhow!(
                    "Refusing to install {archive_filename} ({}): {e}",
                    node.pkg.name
                )
            })?;
    }

    if !signature_checked && !has_pgp_identifiers {
        report(format!(
            "{} Signature not checked: {} (no trusted keys configured for \
             registry '{}')",
            "::".bold().yellow(),
            archive_filename.cyan(),
            node.registry_handle
        ));
    }

    Ok((archive_path, record))
}

/// Shows how much of a delta is applied, as a large one takes minutes. The
/// row is gone when it is dropped.
struct ApplyRow<'a> {
    /// What it is a step of.
    step: &'a Step
}

impl<'a> ApplyRow<'a> {
    /// Gives `step` a row that says it applies a delta.
    fn new(step: &'a Step) -> Self {
        step.set_message("applying the delta");
        step.count_bytes(true);
        step.set_length(0);
        step.set_position(0);
        step.set_row(true);
        Self { step }
    }
}

impl Drop for ApplyRow<'_> {
    fn drop(&mut self) {
        self.step.set_row(false);
        self.step.count_bytes(false);
        self.step.unset_length();
        self.step.set_position(0);
        self.step.set_message("");
    }
}

/// Downloads the delta `delta` and applies it to `base`, writing the rebuilt
/// archive into `work_dir`.
///
/// The delta is beside the archive of the version being upgraded to.
/// Verifies the delta file's hash and signature before applying it.
///
/// # Errors
///
/// Returns an error when no delta is configured, the delta cannot be
/// downloaded, its hash or signature fails verification, or the patch
/// cannot be applied. The caller treats any error as "delta unavailable"
/// and falls back to a full download.
fn fetch_and_apply_delta(
    node: &InstallNode,
    base: Base<'_>,
    delta: &db::DeltaStep,
    work_dir: &Path,
    step: Option<&Step>,
    verbose: bool,
    pgp_identifiers: Option<&[String]>
) -> Result<PathBuf> {
    let (base_version, to_version) = (delta.from.as_str(), delta.to.as_str());
    // For a multi-step chain, `to_version` is an intermediate version, not
    // the node's target.
    let Some(delta_info) = util::find_delta_info(node, to_version)? else {
        return Err(anyhow!(
            "No place known for the delta of '{}' v{to_version}",
            node.pkg.name
        ));
    };

    if verbose {
        println!(
            "Attempting delta upgrade from v{base_version} to v{to_version}..."
        );
    }

    let delta_path = work_dir.join(format!("upgrade-{to_version}.zbundle"));
    let mut downloaded = false;
    for candidate_url in cache::mirror_candidate_urls(&delta_info.final_url) {
        if util::download_file_with_progress(
            &candidate_url,
            &delta_path,
            step,
            Some(delta.size)
        )
        .is_ok()
        {
            downloaded = true;
            break;
        }
    }
    if !downloaded {
        return Err(anyhow!(
            "No delta available for '{}' v{base_version} -> v{to_version}",
            node.pkg.name
        ));
    }

    // Verify delta patch hash - this is mandatory for integrity.
    let expected_delta_hash =
        delta_info.hash_url.as_ref().ok_or_else(|| {
            anyhow!(
                "No place known for the hash of the delta of '{}'",
                node.pkg.name
            )
        })?;
    // Checked quietly: the patch's temporary file name means nothing to the
    // user. One line below reports the whole step once it has been applied.
    let expected = util::get_expected_hash(expected_delta_hash, None)?;
    if !util::file_hash_matches(&delta_path, &expected)? {
        return Err(anyhow!(
            "Delta hash verification failed for '{}' v{to_version}",
            node.pkg.name
        ));
    }
    let mut signature_checked = false;

    // Verify the delta patch signature whenever trusted keys are configured,
    // exactly as a full archive download would be. A missing signature is an
    // error rather than a skip: otherwise stripping the `.sig` from a mirror
    // would turn signed upgrades into hash-only ones. The caller falls back
    // to a full (fully verified) download on any error.
    if let Some(identifiers) = pgp_identifiers
        && !identifiers.is_empty()
    {
        let pgp_url = delta_info.pgp_url.as_ref().ok_or_else(|| {
            anyhow!(
                "Trusted keys are configured but the delta for '{}' \
                 v{to_version} has no signature URL",
                node.pkg.name
            )
        })?;
        let temp_sig_path = work_dir.join(format!("upgrade-{to_version}.sig"));
        let mut downloaded = false;
        for candidate_url in cache::mirror_candidate_urls(pgp_url) {
            if util::download_file_with_progress(
                &candidate_url,
                &temp_sig_path,
                step,
                None
            )
            .is_ok()
            {
                downloaded = true;
                break;
            }
        }
        if !downloaded {
            return Err(anyhow!(
                "Delta signature for '{}' v{to_version} could not be \
                 downloaded",
                node.pkg.name
            ));
        }
        let trusted_certs = pgp::get_certs_by_name_or_fingerprint(identifiers)?;
        pgp::verify_trusted_signature(
            &delta_path,
            &temp_sig_path,
            trusted_certs
        )?;
        signature_checked = true;
    } else if verbose {
        println!(
            "{} No trusted PGP keys for delta signature verification.",
            "Warning:".yellow()
        );
    }

    let rebuilt_path = work_dir.join(format!("rebuilt-{to_version}.zpa"));
    let row = step.map(ApplyRow::new);
    let shown = std::sync::Mutex::new(());
    zoi_package::delta::apply_delta_to(
        base,
        &delta_path,
        &rebuilt_path,
        &|done, total| {
            // One at a time: it is told by several threads.
            if let Some(step) = step
                && let Ok(_guard) = shown.try_lock()
            {
                step.set_length(total);
                step.set_position(done);
            }
        }
    )?;
    drop(row);

    let size = fs::metadata(&delta_path).map_or(0, |m| m.len());
    let checks = if signature_checked {
        "hash and signature verified"
    } else {
        "hash verified"
    };
    let msg = format!(
        "{} Delta: {} {} → {} ({}, {checks})",
        "::".bold().blue(),
        node.pkg.name.cyan(),
        crate::versions::shown(base_version),
        crate::versions::shown(to_version).green(),
        zoi_core::utils::format_bytes(size)
    );
    if let Some(step) = step {
        step.detail(msg);
    } else {
        println!("{msg}");
    }
    Ok(rebuilt_path)
}

/// Makes the archive of `node` at `target_path` with the deltas that were
/// planned for it, if any (see [`crate::delta_plan`]).
///
/// When an installed build they begin with was changed since, `report` is told
/// so, and what is in the cache is used if that will do.
///
/// Returns `Ok(false)` when there are no deltas.
///
/// # Errors
///
/// Returns an error if a delta cannot be downloaded or applied. The archive
/// has to be downloaded then.
fn make_from_deltas(
    node: &InstallNode,
    details: &plan::PrebuiltDetails,
    target_path: &Path,
    step: Option<&Step>,
    verbose: bool,
    pgp_identifiers: Option<&[String]>,
    report: &dyn Fn(String)
) -> Result<bool> {
    let Some(planned) = &details.delta else {
        return Ok(false);
    };
    let (plan, start) = match planned.open(node) {
        Ok(start) => (planned.clone(), start),
        Err(error) => {
            let cached = Planner::new().and_then(|planner| {
                planner.plan_from(node, details.download_size, false)
            });
            let Some(cached) = cached else {
                return Err(error);
            };
            let start = cached.open(node)?;
            report(format!(
                "{} {}: {error}; using a cached archive and {} of deltas.",
                "::".bold().yellow(),
                node.pkg.name.cyan(),
                utils::format_bytes(cached.size())
            ));
            (cached, start)
        }
    };

    let work_dir = tempfile::Builder::new()
        .prefix("zoi-delta-")
        .tempdir_in(target_path.parent().unwrap_or(Path::new(".")))?;
    let mut rebuilt: Option<PathBuf> = None;
    for delta in plan.steps() {
        let base = rebuilt
            .as_deref()
            .map_or_else(|| start.base(), Base::Archive);
        rebuilt = Some(fetch_and_apply_delta(
            node,
            base,
            delta,
            work_dir.path(),
            step,
            verbose,
            pgp_identifiers
        )?);
    }
    let Some(rebuilt) = rebuilt else {
        return Ok(false);
    };

    // Every delta verified and applied successfully:
    // - Each patch was verified (hash, plus signature whenever trusted keys are
    //   configured)
    // - Applying it did per-pool-entry structural verification
    // We skip the whole-archive hash check since the tar+zstd stream differs
    // from the original but the content is verified.
    //
    // With trusted keys configured, the rebuilt archive must additionally
    // carry an embedded signature that verifies, exactly like a downloaded
    // archive: the cached base may have been tampered with since it was
    // installed, and the base's files are reused verbatim. Detached sidecars
    // cannot apply to a rebuild, so a rebuild without a verifiable embedded
    // signature falls back to the full download.
    if let Some(identifiers) = pgp_identifiers
        && !identifiers.is_empty()
    {
        let trusted_certs = pgp::get_certs_by_name_or_fingerprint(identifiers)?;
        let signers =
            try_verify_embedded_signature(node, &rebuilt, trusted_certs)?;
        if signers.is_none() {
            return Err(anyhow!("the archive it makes is not signed"));
        }
    }

    // The work dir is beside `target_path`, so this persist stays on
    // the same filesystem. The copy fallback inside the helper covers
    // exotic mounts; otherwise a cross-device error would be swallowed by
    // the caller's delta fallback and surface as a confusing full `.zpa`
    // re-download after "Delta applied successfully."
    persist_rebuilt_archive(&rebuilt, target_path)?;
    if verbose {
        println!("{}", "All delta steps applied successfully.".green());
    }
    Ok(true)
}

/// Persists a delta-rebuilt archive to its final cache location.
///
/// Uses an atomic rename when possible, falling back to copy + remove for
/// robustness (e.g. exotic mounts where the staging dir and the cache live
/// on different filesystems). Without the fallback, a cross-device rename
/// error would be swallowed by the caller's delta fallback and surface as
/// a confusing full `.zpa` re-download after "Delta applied successfully."
fn persist_rebuilt_archive(src: &Path, dst: &Path) -> Result<()> {
    if fs::rename(src, dst).is_err() {
        fs::copy(src, dst)?;
        fs::remove_file(src).ok();
    }
    Ok(())
}

/// The detached signature that goes with `archive`: `<archive>.sig` next to
/// it.
#[must_use]
pub fn sidecar_signature(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".sig");
    PathBuf::from(name)
}

/// The file with the published checksum the cached `archive` was checked
/// against. The registry index only has that of the newest version.
fn checksum_note(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".hash");
    PathBuf::from(name)
}

/// The published checksum noted for the cached `archive`: when it was
/// checked against it, or when it was rebuilt from a delta (see
/// [`record_rebuild`]).
fn noted_checksum(archive: &Path) -> Option<String> {
    let line = |file: PathBuf, index: usize| {
        let note = fs::read_to_string(file).ok()?;
        let hash = note.lines().nth(index)?.trim().to_string();
        (!hash.is_empty()).then_some(hash)
    };
    line(checksum_note(archive), 0).or_else(|| line(rebuild_note(archive), 1))
}

/// The checksum the registry index has for exactly the build `node`
/// installs. It only has one per package, that of the version it lists, which
/// says nothing about any other, and that of an older build taken as the
/// newest is not published yet (see [`crate::older`]).
fn indexed_hash(node: &InstallNode) -> Option<String> {
    if let Some(hash) = crate::older::checksum(node) {
        return Some(hash);
    }
    let sub = node.sub_package.as_deref();
    let (handle, name, repo) =
        (&node.registry_handle, &node.pkg.name, &node.pkg.repo);
    let listed = db::get_indexed_full_version(handle, name, sub, repo)
        .ok()
        .flatten()?;
    if listed != node.store_version() {
        return None;
    }
    db::get_package_hash_from_db(handle, name, sub, repo)
        .ok()
        .flatten()
        .filter(|hash| !hash.is_empty())
}

/// The error for a cached archive of `node` that nothing here can vouch for.
fn unverifiable_offline(node: &InstallNode, file: &str) -> anyhow::Error {
    let version = node.store_version();
    let listed = db::get_indexed_full_version(
        &node.registry_handle,
        &node.pkg.name,
        node.sub_package.as_deref(),
        &node.pkg.repo
    )
    .ok()
    .flatten()
    .filter(|listed| *listed != version);
    let (reason, advice) = match listed {
        Some(listed) => (
            format!(
                "the synced index only has the checksum of version {listed}"
            ),
            "Install this version while online."
        ),
        None => (
            "'zoi sync' did not cache it".to_string(),
            "Run 'zoi sync' while online first."
        )
    };
    anyhow!(
        "Cannot verify {file} ({}) offline: the checksum of version {version} \
         is not known here ({reason}), and registry '{}' has no trusted keys \
         to check its signature. {advice}",
        node.pkg.name,
        node.registry_handle
    )
}

/// The file noting that the cached `archive` was rebuilt from a delta.
fn rebuild_note(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_os_string();
    name.push(".rebuilt");
    PathBuf::from(name)
}

/// Notes that the cached `archive` was rebuilt from a verified delta for the
/// archive published with the hash `published`. Its own bytes differ (it is
/// compressed anew), so its own digest is kept too.
///
/// # Errors
///
/// Returns an error if the archive cannot be read or the note not written.
fn record_rebuild(archive: &Path, published: &str) -> Result<()> {
    let own = zoi_core::hash::file_digest(archive)?;
    fs::write(
        rebuild_note(archive),
        format!("{own}\n{}\n", published.trim().to_lowercase())
    )?;
    Ok(())
}

/// Whether the cached `archive` is, unchanged, the one rebuilt from a delta
/// for the archive published with the hash `published` (see
/// [`record_rebuild`]).
fn is_rebuild_of(archive: &Path, published: &str) -> bool {
    rebuilt_for(archive)
        .is_some_and(|of| of.eq_ignore_ascii_case(published.trim()))
}

/// Whether the cached `archive` was rebuilt from a delta.
fn is_rebuild(archive: &Path) -> bool {
    rebuilt_for(archive).is_some()
}

/// The hash of the published archive that the cached `archive` was rebuilt
/// for from a delta, unless it was changed or replaced since (see
/// [`record_rebuild`]).
fn rebuilt_for(archive: &Path) -> Option<String> {
    let note = fs::read_to_string(rebuild_note(archive)).ok()?;
    let mut lines = note.lines();
    let (own, of) = (lines.next()?, lines.next()?);
    zoi_core::hash::file_digest(archive)
        .is_ok_and(|now| now == own)
        .then(|| of.to_string())
}

/// Attempts to verify an embedded `manifest.sig` entry inside a downloaded
/// archive against the pooled `manifest.json` it signs (and, through the
/// manifest's recorded digest, the bundled `.pkg.lua`).
///
/// Entries are located with the same rules extraction uses (see
/// [`crate::archive_trust`]): archives with duplicate or nested manifests or
/// signatures are rejected rather than verified against one copy and
/// installed from another. A signed archive must also be the package and
/// build of `node`.
///
/// Returns the fingerprints of the keys that signed it, or `None` when the
/// archive carries no embedded signature pair, letting the caller fall back
/// to the detached sidecar flow.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, is ambiguous, is another
/// package or build, or the signature does not verify.
fn try_verify_embedded_signature(
    node: &InstallNode,
    archive_path: &Path,
    trusted_certs: Vec<pgp::sequoia_openpgp::Cert>
) -> Result<Option<Vec<String>>> {
    crate::archive_trust::verify_signed_manifest(
        archive_path,
        trusted_certs,
        |manifest| check_manifest_identity(node, manifest)
    )
}

/// Checks that the archive with the manifest `manifest` is the package and
/// build `node` installs, and says so if its registry requires that.
///
/// # Errors
///
/// Returns an error if it is another one, or does not say.
fn check_manifest_identity(node: &InstallNode, manifest: &[u8]) -> Result<()> {
    if requires_identity(&node.registry_handle)? {
        crate::archive_trust::require_identity(manifest)?;
    }
    crate::archive_trust::check_identity(
        manifest,
        &node.pkg.name,
        node.sub_package.as_deref(),
        &node.version,
        &node.revision
    )
}

/// Whether the registry `registry_handle` promises that its archives name
/// their package (`require_package_identity` in its `repo.yaml`).
///
/// # Errors
///
/// Returns an error if the database root cannot be determined.
fn requires_identity(registry_handle: &str) -> Result<bool> {
    Ok(util::registry_config(registry_handle)?
        .is_some_and(|config| config.require_package_identity))
}

/// The keys a configured registry's archives must be signed by: its
/// `authorities` and its `signing_keys` (pinned from its `repo.yaml`).
/// `None` when it has neither.
pub(crate) fn registry_authorities(
    config: &types::Config,
    registry_handle: &str
) -> Option<Vec<String>> {
    let registry = config
        .default_registry
        .iter()
        .chain(config.added_registries.iter())
        .find(|r| r.handle == registry_handle)?;
    let keys: Vec<String> = registry
        .authorities
        .iter()
        .chain(registry.signing_keys.iter())
        .flatten()
        .cloned()
        .collect();
    (!keys.is_empty()).then_some(keys)
}

/// Returns the PGP identifiers archives from `registry_handle` are verified
/// against: the signature-enforcement policy's trusted keys when enforcement
/// is enabled, otherwise the registry's declared authorities.
fn trusted_identifiers(
    config: &types::Config,
    registry_handle: &str
) -> Option<Vec<String>> {
    config
        .policy
        .signature_enforcement
        .as_ref()
        .filter(|p| p.enable)
        .map(|p| p.trusted_keys.clone())
        .or_else(|| registry_authorities(config, registry_handle))
}

/// Which signatures the archives of a registry need at some time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureRules {
    /// Whether an archive without a signature is refused
    /// (`policy.signature_enforcement`).
    enforced: bool,
    /// The keys a signature has to be by, sorted; none when no key is
    /// trusted for the registry.
    keys: Vec<String>
}

impl SignatureRules {
    /// The rules for archives of the registry `registry_handle` now.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be read.
    pub fn current(registry_handle: &str) -> Result<Self> {
        let config = config::read_config()?;
        let mut keys =
            trusted_identifiers(&config, registry_handle).unwrap_or_default();
        keys.sort();
        keys.dedup();
        Ok(Self {
            enforced: config
                .policy
                .signature_enforcement
                .is_some_and(|policy| policy.enable),
            keys
        })
    }

    /// Whether an archive accepted under these rules is accepted under
    /// `other` too, without looking at it again.
    #[must_use]
    pub fn satisfy(&self, other: &Self) -> bool {
        self == other || *other == Self::default()
    }
}

/// Ensures that an enforced signature policy has everything needed to verify
/// the downloaded archive before it is installed.
fn validate_signature_requirements(
    enforcement_enabled: bool,
    has_signature_url: bool,
    has_trusted_keys: bool
) -> Result<()> {
    if !enforcement_enabled {
        return Ok(());
    }
    if !has_signature_url {
        return Err(anyhow!(
            "Signature enforcement is active, but no PGP URL was found for \
             the package"
        ));
    }
    if !has_trusted_keys {
        return Err(anyhow!(
            "Signature enforcement is active, but no trusted PGP keys are \
             configured"
        ));
    }
    Ok(())
}

/// What the `.zpa` at `archive` was detected to provide and need, for
/// sub-package `sub` (its own mapping, else the unnamed or `main` one).
/// `None` for other archives, unreadable ones and builds without
/// detection.
#[must_use]
pub fn archive_detected_deps(
    archive: &Path,
    sub: Option<&str>
) -> Option<zoi_core::autodeps::DetectedDeps> {
    if !archive
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa"))
    {
        return None;
    }
    let manifest = crate::archive_trust::read_manifest(archive).ok()?;
    [sub.unwrap_or(""), "", "main"]
        .iter()
        .find_map(|key| manifest.mappings.get(*key)?.detected_deps.clone())
}

/// Information about a package that has been prepared for installation.
#[derive(Clone)]
pub struct PreparedNode {
    /// Path to the downloaded or built archive.
    pub archive_path: PathBuf,
    /// The method used for installation (e.g. "pre-compiled", "source").
    pub install_method: String,
    /// Whether the archive was built from source.
    pub is_build: bool,
    /// The archive's digest, and the registry's trusted keys that signed it.
    /// Without one, its signature did not verify or was not checked.
    pub archive: types::InstalledArchive
}

/// Performs the non-destructive first phase of installation: "Preparation".
///
/// Preparation includes:
/// - Downloading pre-built archives from the registry.
/// - Verifying checksums and PGP signatures (Root of Trust).
/// - Or, building the package from source in a temporary sandbox if requested.
///
/// This phase always runs in user-space and does not modify the system state
/// or the package store.
///
/// When `force_redownload` is set, cached archives are discarded and
/// fetched fresh instead of being reused.
///
/// # Errors
///
/// Returns an error if:
/// - The archive cannot be downloaded or built.
pub fn prepare_node(
    node: &InstallNode,
    action: &plan::InstallAction,
    live: Option<&Live>,
    build_type: Option<&str>,
    verbose: bool,
    force_redownload: bool
) -> Result<PreparedNode> {
    progress::phase(Phase::Download);
    let prepared = told(node, State::Download, State::Ready, || {
        prepare(node, action, live, build_type, verbose, force_redownload)
    })?;
    if let Some(live) = live {
        live.passed(Stage::Download);
    }
    Ok(prepared)
}

/// Runs `work` on `node`, telling [`zoi_core::progress`] that it is in the
/// state `during`, and then `after` or failed.
///
/// # Errors
///
/// Returns the error of `work`.
fn told<T>(
    node: &InstallNode,
    during: State,
    after: State,
    work: impl FnOnce() -> Result<T>
) -> Result<T> {
    let package = node.progress_name();
    let version = node.store_version();
    progress::package(&package, &version, during);
    let result = work();
    match &result {
        Ok(_) => progress::package(&package, &version, after),
        Err(e) => progress::package_failed(&package, &version, e)
    }
    result
}

/// What the package of `node` is called where its repository is clear:
/// `gcc:libgcc`, so sub-packages are told apart.
fn package_label(node: &InstallNode) -> String {
    match &node.sub_package {
        Some(sub) => format!("{}:{sub}", node.pkg.name),
        None => node.pkg.name.clone()
    }
}

/// Does the work of [`prepare_node`].
///
/// # Errors
///
/// Returns an error in the cases named there.
fn prepare(
    node: &InstallNode,
    action: &plan::InstallAction,
    live: Option<&Live>,
    build_type: Option<&str>,
    verbose: bool,
    force_redownload: bool
) -> Result<PreparedNode> {
    let pkg = &node.pkg;
    let label = package_label(node);
    let step = live.map(|live| live.step(&label));

    // Only registry downloads and local archives carrying a trusted embedded
    // signature are recorded as verified; source builds never are.
    let mut archive = types::InstalledArchive::default();
    let enforcement_enabled = config::read_config()?
        .policy
        .signature_enforcement
        .is_some_and(|p| p.enable);
    if enforcement_enabled {
        archive.signers = check_enforced_signature(node, action, build_type)
            .map_err(|e| Code::Verification.mark(e))?;
    }
    let (archive_path, install_method, is_build) = match action {
        plan::InstallAction::DownloadAndInstall(details) => {
            let (archive_path, fetched) = download_and_cache_archive(
                node,
                details,
                step.as_ref(),
                verbose,
                force_redownload
            )?;
            archive = fetched;
            (archive_path, "pre-compiled".to_string(), false)
        }
        plan::InstallAction::InstallFromArchive(archive_path) => {
            if archive_path.to_string_lossy().ends_with(".zsa") {
                verify_local_source_bundle(node, archive_path, step.as_ref())?;
                if let Some(step) = &step {
                    step.set_message("building");
                }
                let archive_path = prebuilt::build_archive(
                    archive_path,
                    pkg,
                    node.sub_package.as_deref(),
                    build_type,
                    step.as_ref(),
                    !verbose
                )?;
                match archive_path {
                    Some(path) => (path, "source".to_string(), true),
                    None => (PathBuf::new(), "meta".to_string(), false)
                }
            } else {
                crate::local_archive::check_platform(
                    pkg,
                    crate::local_archive::named_platform(archive_path)
                        .as_deref()
                )
                .map_err(|e| {
                    anyhow!("Refusing to install '{}': {e}", pkg.name)
                })?;
                if !enforcement_enabled {
                    archive.signers = check_local_archive_signature(
                        node,
                        archive_path,
                        step.as_ref()
                    )?;
                }
                (archive_path.clone(), "pre-compiled".to_string(), false)
            }
        }
        plan::InstallAction::BuildAndInstall => {
            if let Some(step) = &step {
                step.set_message("building");
            }
            let pkg_lua_path = Path::new(&node.source);
            let archive_path = prebuilt::build_archive(
                pkg_lua_path,
                pkg,
                node.sub_package.as_deref(),
                build_type,
                step.as_ref(),
                !verbose
            )?;

            match archive_path {
                Some(path) => (path, "source".to_string(), true),
                None => (PathBuf::new(), "meta".to_string(), false)
            }
        }
    };

    if archive.digest.is_none() && archive_path.is_file() {
        archive.digest = Some(zoi_core::hash::file_digest(&archive_path)?);
    }
    Ok(PreparedNode {
        archive_path,
        install_method,
        is_build,
        archive
    })
}

/// Applies `policy.signature_enforcement.enable` to what is not a registry
/// download (that one is checked by [`download_and_cache_archive`]): a
/// source build is refused, since nothing signs what it produces, and a
/// local archive must carry an embedded signature by a trusted key. A
/// package with nothing to build (a collection) passes.
///
/// Returns the fingerprints of the keys that signed a local archive.
///
/// # Errors
///
/// Returns an error if the action is refused, or the configuration or keys
/// cannot be loaded.
fn check_enforced_signature(
    node: &InstallNode,
    action: &plan::InstallAction,
    build_type: Option<&str>
) -> Result<Vec<String>> {
    let name = &node.pkg.name;
    match action {
        plan::InstallAction::DownloadAndInstall(_) => Ok(Vec::new()),
        plan::InstallAction::BuildAndInstall => {
            let builds = zoi_package::build::resolve_build_type(
                build_type,
                &node.pkg.types,
                name
            )?
            .is_some();
            if builds {
                return Err(anyhow!(
                    "Refusing to build '{name}' from source: signature \
                     enforcement is enabled (policy.signature_enforcement), \
                     and a package built on this machine carries no trusted \
                     signature. Install a signed pre-built archive instead."
                ));
            }
            Ok(Vec::new())
        }
        plan::InstallAction::InstallFromArchive(archive_path) => {
            let config = config::read_config()?;
            let identifiers =
                trusted_identifiers(&config, &node.registry_handle)
                    .filter(|keys| !keys.is_empty())
                    .ok_or_else(|| {
                        anyhow!(
                            "Signature enforcement is active, but no trusted \
                             PGP keys are configured"
                        )
                    })?;
            let certs = pgp::get_certs_by_name_or_fingerprint(&identifiers)?;
            let is_bundle = archive_path.to_string_lossy().ends_with(".zsa");
            let verified = if is_bundle {
                crate::archive_trust::verify_embedded_bundle_signature(
                    archive_path,
                    &certs
                )
                // A signed source bundle may be built: its recipe and
                // sources are what the signature covers. What the build
                // produces is still recorded as unverified.
                .map(|signer| signer.map(|_| Vec::new()))
            } else {
                try_verify_embedded_signature(node, archive_path, certs)
            };
            match verified {
                Ok(Some(signers)) => Ok(signers),
                Ok(None) => Err(anyhow!(
                    "Refusing to install '{}' from {}: signature enforcement \
                     is enabled and the archive carries no embedded signature.",
                    name,
                    archive_path.display()
                )),
                Err(e) => Err(anyhow!(
                    "Refusing to install '{}' from {}: its signature does not \
                     verify against the trusted keys: {e}",
                    name,
                    archive_path.display()
                ))
            }
        }
    }
}

/// Checks the embedded signature of a local `.zpa` archive when signature
/// enforcement is off (see [`check_enforced_signature`] for when it is on).
///
/// When trusted keys apply to the node's registry (its authorities), the
/// signature must verify against them; a missing one is installed with a
/// warning. Otherwise a signature by a key in the local keyring must
/// verify; one by an unknown key is left unchecked. A signature that is
/// present but does not verify is always an error: the archive was changed
/// after it was signed.
///
/// Returns the fingerprints of the registry's trusted keys that signed it.
///
/// # Errors
///
/// Returns an error if the signature does not verify, or the configuration,
/// keys or archive cannot be read.
fn check_local_archive_signature(
    node: &InstallNode,
    archive_path: &Path,
    step: Option<&Step>
) -> Result<Vec<String>> {
    let config = config::read_config()?;
    let refuse = |reason: String| {
        anyhow!(
            "Refusing to install '{}' from {}: its embedded signature does \
             not verify: {reason}",
            node.pkg.name,
            archive_path.display()
        )
    };
    if let Some(identifiers) =
        trusted_identifiers(&config, &node.registry_handle)
            .filter(|keys| !keys.is_empty())
    {
        let certs = pgp::get_certs_by_name_or_fingerprint(&identifiers)?;
        return match try_verify_embedded_signature(node, archive_path, certs) {
            Ok(Some(signers)) => Ok(signers),
            Ok(None) => {
                let msg = format!(
                    "Warning: '{}' carries no embedded signature; installing \
                     it unverified.",
                    archive_path.display()
                );
                if let Some(step) = step {
                    step.note(msg.yellow());
                } else {
                    eprintln!("{}", msg.yellow());
                }
                Ok(Vec::new())
            }
            Err(e) => Err(refuse(e.to_string()))
        };
    }
    let keyring = pgp::get_all_local_certs().unwrap_or_default();
    match crate::archive_trust::check_embedded_signature(
        archive_path,
        &keyring
    )? {
        crate::archive_trust::EmbeddedSignature::Invalid(reason) => {
            Err(refuse(reason))
        }
        _ => Ok(Vec::new())
    }
}

/// Verifies the embedded `<name>.pkg.lua.sig` of a local `.zsa` source bundle
/// before it is built, whenever trusted keys apply to the node's registry
/// (the signature-enforcement policy's keys, or the registry's
/// authorities).
///
/// A bundle without an embedded signature is still built, with a warning,
/// as before. A signature that is present but does not verify is an error.
///
/// # Errors
///
/// Returns an error if the configuration or keys cannot be loaded, or the
/// bundle's signature does not verify.
fn verify_local_source_bundle(
    node: &InstallNode,
    bundle_path: &Path,
    step: Option<&Step>
) -> Result<()> {
    let config = config::read_config()?;
    let Some(identifiers) = trusted_identifiers(&config, &node.registry_handle)
        .filter(|keys| !keys.is_empty())
    else {
        return Ok(());
    };
    let trusted_certs = pgp::get_certs_by_name_or_fingerprint(&identifiers)?;
    match crate::archive_trust::verify_embedded_bundle_signature(
        bundle_path,
        &trusted_certs
    ) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => {
            let msg = format!(
                "Warning: Source bundle '{}' carries no embedded signature; \
                 building it unverified.",
                bundle_path.display()
            );
            if let Some(step) = step {
                step.note(msg.yellow());
            } else {
                println!("{}", msg.yellow());
            }
            Ok(())
        }
        Err(e) => Err(anyhow!(
            "Source bundle '{}' failed signature verification: {e}",
            bundle_path.display()
        ))
    }
}

/// Returns the dependent ID an installed package records in each of its
/// dependencies' `dependents/` directory.
///
/// This is the single format (`#handle@repo/name[:sub]@version`, i.e.
/// [`local::package_source_string`]) shared by install (here and in the
/// resolver's `InstallReason::Dependency` parent), uninstall and rollback,
/// which remove the link by recomputing the same string from the
/// dependent's manifest (`local::installed_manifest_source`).
#[must_use]
pub fn dependent_id(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub_package: Option<&str>,
    version: &str
) -> String {
    local::package_source_string(
        registry_handle,
        repo,
        name,
        sub_package,
        version
    )
}

/// Records `node` as a dependent of every installed Zoi package it depends
/// on.
///
/// Links are written from the dependent's side, using its resolved
/// dependency list, so a package required by several parents gets a link
/// from each of them, and dependencies that were already installed (and so
/// pruned from the install plan) are linked as well. This mirrors how
/// uninstall removes the links. Dependencies that cannot be matched to
/// exactly one installed package are skipped, again as uninstall does.
///
/// # Errors
///
/// Returns an error if installed manifests cannot be read or a link cannot
/// be written.
pub fn link_dependents(node: &InstallNode) -> Result<()> {
    let self_id = dependent_id(
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        node.sub_package.as_deref(),
        &node.version
    );
    for dep_str in &node.dependencies {
        // The resolver records resolved Zoi dependencies as `zoi:` followed
        // by a full source string (`#handle@repo/name[:sub]@version`);
        // everything else belongs to an external package manager.
        let Some(source) = dep_str.strip_prefix("zoi:") else {
            continue;
        };
        let Ok(mut dep_req) =
            zoi_resolver::resolve::parse_source_string(source)
        else {
            continue;
        };
        let mut matches =
            local::find_installed_manifests_matching(&dep_req, node.pkg.scope)?;
        if matches.is_empty() && dep_req.version_spec.is_some() {
            // A dependency that was already installed may sit at another
            // version than the one the graph names; link whichever single
            // installation satisfies it, as uninstall's lookup does.
            dep_req.version_spec = None;
            matches = local::find_installed_meeting(&dep_req, node.pkg.scope)?;
        }
        let [dep_manifest] = matches.as_slice() else {
            continue;
        };
        let dep_dir = local::get_package_dir(
            dep_manifest.scope,
            &dep_manifest.registry_handle,
            &dep_manifest.repo,
            &dep_manifest.name
        )?;
        local::add_dependent(&dep_dir, &self_id)?;
    }
    Ok(())
}

/// Keeps the package definition an install came from next to its manifest
/// (`package.pkg.lua`), for uninstall, rollback and the database.
///
/// `source` is the `.pkg.lua` a registry or local recipe install used, or
/// the `.zpa`/`.zsa` archive a local archive install used; an archive's
/// embedded root `.pkg.lua` is stored then, never the archive itself, which
/// uninstall could not read.
///
/// # Errors
///
/// Returns an error if the source or the archive cannot be read, or the
/// definition cannot be written.
pub fn persist_package_source(
    manifest: &types::InstallManifest,
    source: &Path
) -> Result<()> {
    let mut magic = [0u8; 4];
    let is_archive = fs::File::open(source)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
        .is_ok()
        && magic == [0x28, 0xB5, 0x2F, 0xFD];
    if !is_archive {
        return local::persist_package_source(manifest, source);
    }
    let entries = crate::archive_trust::scan_archive(source)?;
    // Old archives kept the definition below the root; uninstall then
    // works from the manifest (or the registry) instead.
    let Some((_, bytes)) = entries.single_pkg_lua()? else {
        eprintln!(
            "Warning: '{}' has no top-level .pkg.lua; its definition is not \
             kept in the store.",
            source.display()
        );
        return Ok(());
    };
    let stored = local::get_package_source_path(manifest)?;
    if let Some(parent) = stored.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(stored, bytes)?;
    Ok(())
}

/// Whether hooks run for `pkg`: never for a private install, which only
/// places libraries, and install hooks (`pre_install`, `post_install`) only
/// on a first install. An upgrade or reinstall (`previous_installed`) runs
/// the upgrade hooks instead, from the update command.
#[must_use]
pub fn runs_install_hooks(
    pkg: &types::Package,
    previous_installed: bool
) -> bool {
    !pkg.install_private && !previous_installed && pkg.hooks.is_some()
}

/// Performs the destructive second phase of installation: "Execution".
///
/// This phase takes a `PreparedNode` and:
/// - Unpacks the archive into the versioned store directory.
/// - Creates binary shims in the global Zoi `bin` directory.
/// - Registers the installation in the registry database and lockfile.
///
/// Just-in-Time Escalation: If the target scope is `system`, this function
/// will spawn a privileged sub-process (`sudo zoi helper elevate-install-node`)
/// to perform the final file moves, keeping the main CLI unprivileged.
///
/// # Errors
///
/// Returns an error if:
/// - Hooks fail to run.
/// - Privilege escalation fails.
/// - The archive cannot be unpacked.
/// - The manifest cannot be created or written.
/// - The package cannot be recorded in the database.
pub fn install_prepared_node(
    node: &InstallNode,
    prepared: &PreparedNode,
    live: Option<&Live>,
    yes: bool,
    record: bool,
    link_bins: bool,
    _verbose: bool
) -> Result<types::InstallManifest> {
    progress::phase(Phase::Change);
    if let Some(live) = live {
        live.enter(Stage::Install);
    }
    let manifest = told(node, State::Install, State::Done, || {
        install_prepared(node, prepared, live, yes, record, link_bins)
    })?;
    if let Some(live) = live {
        live.passed(Stage::Install);
    }
    Ok(manifest)
}

/// Does the work of [`install_prepared_node`].
///
/// # Errors
///
/// Returns an error in the cases named there.
fn install_prepared(
    node: &InstallNode,
    prepared: &PreparedNode,
    live: Option<&Live>,
    yes: bool,
    record: bool,
    link_bins: bool
) -> Result<types::InstallManifest> {
    let pkg = &node.pkg;
    let handle = &node.registry_handle;

    // One sub-package of a package at a time (see `package_lock`); other
    // packages go on installing in parallel.
    let package_dir =
        local::get_package_dir(pkg.scope, handle, &pkg.repo, &pkg.name)?;
    let package_lock = package_lock(&package_dir);
    let _installing = package_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let label = package_label(node);
    let step = live.map(|live| live.step(&label));
    let step = step.as_ref();
    let show = |message: &str| {
        if let Some(step) = step {
            step.set_message(message);
        }
    };

    let sub_package_to_install = node.sub_package.clone();
    let sub_packages_vec = sub_package_to_install.clone().map(|s| vec![s]);

    let archive_path = &prepared.archive_path;
    let install_method = &prepared.install_method;

    let needs_escalation =
        zoi_core::utils::system_scope_needs_escalation(pkg.scope);
    let _umask = zoi_core::umask::SystemUmask::for_scope(pkg.scope);

    // The build being replaced, read before its manifest is: what it
    // installed and the new build does not is removed afterwards, and so are
    // services only it had. A first install enables a `run_at_load` service;
    // an upgrade restarts it.
    let store_version = node.store_version();
    let same_sub = if pkg.install_private {
        None
    } else {
        local::is_package_installed(
            &pkg.name,
            Some(&pkg.repo),
            sub_package_to_install.as_deref(),
            pkg.scope
        )
        .ok()
        .flatten()
    };
    // A package can have been split since, or be put back in one piece (see
    // `split`).
    let whole = (!pkg.install_private && same_sub.is_none())
        .then(|| split::whole_before_node(node))
        .flatten();
    if let Some(whole) = &whole {
        split::remember(whole, &store_version);
    }
    let pieces = if pkg.install_private || node.sub_package.is_some() {
        Vec::new()
    } else {
        split::pieces_before(pkg, handle)
    };
    let replaced = same_sub.or(whole);
    let fresh_install =
        !pkg.install_private && replaced.is_none() && pieces.is_empty();
    // Install hooks run on a first install only (an upgrade runs the
    // upgrade hooks), and as root for a system package: the escalated
    // helper runs them then, around its own install.
    let run_hooks_here =
        !needs_escalation && runs_install_hooks(pkg, !fresh_install);
    if pkg.scope == types::Scope::System {
        // Before the hooks, which can need them too.
        crate::accounts::create_expected()?;
    }

    if run_hooks_here && let Some(hooks) = &pkg.hooks {
        show("pre-install hook");
        hooks::run_hooks_for(
            hooks,
            hooks::HookType::PreInstall,
            pkg.scope,
            &label,
            step
        )?;
    }

    let install_manifest = if needs_escalation {
        let mut cmd = zoi_core::process::root_helper("elevate-install-node")?;

        let node_json = serde_json::to_string(node)?;
        let mut temp_file = tempfile::NamedTempFile::new()?;
        temp_file.write_all(node_json.as_bytes())?;
        let temp_path = temp_file.path();

        cmd.arg("--node-json").arg(temp_path);
        cmd.arg("--archive").arg(archive_path);
        cmd.arg("--install-method").arg(install_method);
        if yes {
            cmd.arg("--yes");
        }
        if link_bins {
            cmd.arg("--link-bins");
        }
        if crate::file_conflicts::take_settled(archive_path).is_some() {
            cmd.arg("--files-checked");
        }
        // Files that move to other packages of this transaction, which the
        // helper would remove with the old build.
        let claimed = replaced
            .as_ref()
            .map(crate::stale_files::claimed_from)
            .unwrap_or_default();
        let mut claimed_file = tempfile::NamedTempFile::new()?;
        if !claimed.is_empty() {
            serde_json::to_writer(&mut claimed_file, &claimed)?;
            claimed_file.flush()?;
            cmd.arg("--claimed-json").arg(claimed_file.path());
        }
        // Another piece can have replaced the whole package already.
        let mut whole_file = tempfile::NamedTempFile::new()?;
        if let Some(whole) = replaced
            .as_ref()
            .filter(|old| split::is_piece_of(node, old))
        {
            serde_json::to_writer(&mut whole_file, whole)?;
            whole_file.flush()?;
            cmd.arg("--whole-json").arg(whole_file.path());
        }

        // It writes the manifest: hooks of the package run without a question
        // only if that names a signer.
        if let Some(digest) = &prepared.archive.digest {
            cmd.arg("--archive-digest").arg(digest);
        }
        for signer in &prepared.archive.signers {
            cmd.arg("--signer").arg(signer);
        }
        let condensed = live.is_some_and(Live::is_condensed);
        if condensed {
            cmd.arg("--condensed");
        } else if live.is_some_and(Live::is_shown) {
            cmd.arg("--verbose");
        }

        // It has the terminal for itself: it may ask for the password.
        let status = zoi_core::screen::helper_status(&mut cmd, condensed)
            .map_err(|e| anyhow!("Failed to spawn privilege escalator: {e}"))?;
        if !zoi_core::process::helper_succeeded(status) {
            return Err(anyhow!("Escalated installation failed."));
        }

        let version_dir = local::get_package_version_dir(
            pkg.scope,
            &node.registry_handle,
            &pkg.repo,
            &pkg.name,
            &node.store_version()
        )?;
        let manifest_path = local::find_store_manifest(
            &version_dir,
            node.sub_package.as_deref()
        )
        .ok_or_else(|| {
            anyhow!(
                "Escalated install did not leave a manifest in '{}'",
                version_dir.display()
            )
        })?;
        local::read_store_manifest(&manifest_path)?
    } else {
        show("");
        let Placed {
            files: installed_files,
            digests: file_digests,
            size,
            attributes,
            mut journal
        } = if pkg.install_private {
            crate::private_lib::install(archive_path, node)?
        } else {
            let placed = crate::pkg_install::place(
                archive_path,
                Some(pkg),
                Some(pkg.scope),
                &node.registry_handle,
                Some(&node.version),
                yes,
                sub_packages_vec,
                link_bins,
                step
            )?;
            // Its programs find the scope's private libraries through
            // their store directory.
            if let Ok(version_dir) = local::get_package_version_dir(
                pkg.scope,
                &node.registry_handle,
                &pkg.repo,
                &pkg.name,
                &node.store_version()
            ) && let Err(e) =
                crate::private_lib::link_into(&version_dir, pkg.scope)
            {
                eprintln!(
                    "Warning: could not link {} to the private libraries: {e}",
                    pkg.name
                );
            }
            placed
        };

        let mut install_manifest = manifest::create_manifest(
            pkg,
            node.reason.clone(),
            node.dependencies.clone(),
            Some(install_method.clone()),
            installed_files,
            handle,
            node.repo_type.clone(),
            &node.chosen_options,
            &node.chosen_optionals,
            sub_package_to_install.clone(),
            file_digests
        )?;
        install_manifest.recommended.clone_from(&node.recommended);
        install_manifest.installed_size = Some(size);
        prepared.archive.record_in(&mut install_manifest);
        install_manifest.attributes =
            (!install_manifest.installed_files.is_empty()
                || !attributes.dirs.is_empty())
            .then_some(attributes);
        // An archive from no registry (a local `.zpa`, or one built here)
        // says itself what it provides and needs, so installed packages it
        // provides for are found and ABI-checked like registry ones.
        if install_manifest.detected_deps.is_none()
            && (prepared.is_build
                || Path::new(&node.source)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zpa")))
        {
            install_manifest.detected_deps = archive_detected_deps(
                archive_path,
                sub_package_to_install.as_deref()
            );
        }

        if record {
            local::write_manifest(&install_manifest)?;
            persist_package_source(&install_manifest, Path::new(&node.source))?;
        }
        // With the manifest the package is installed. Until here an error, a
        // crash or a power loss undoes it.
        journal.commit();

        // The resolver's reason only names one parent (for display); a
        // dependency shared by several parents, or one installed during an
        // earlier transaction, is linked from each dependent's side by
        // `link_dependents` below. The placeholder parent used when no
        // parent is known must never be recorded as a dependent, or it would
        // pin the package forever.
        if let types::InstallReason::Dependency { ref parent } = node.reason
            && parent != "unknown"
        {
            local::add_dependent(&package_dir, parent)?;
        }
        link_dependents(node)?;

        if record {
            split::disown_whole(pkg, &install_manifest);
            crate::stale_files::remove_dropped_after_install(
                split::to_clear(node, replaced.as_ref()).as_deref(),
                &install_manifest,
                is_quiet() || step.is_some()
            );
        }

        install_manifest
    };

    if prepared.is_build {
        // Only the private build directory is removed; a path anywhere
        // else is never deleted.
        prebuilt::remove_built_archive(archive_path);
    }

    split::note_installed(
        pkg,
        handle,
        sub_package_to_install.as_deref(),
        &store_version
    );
    if record {
        split::disown_whole(pkg, &install_manifest);
        split::unrecord_whole(pkg, &install_manifest);
        if let Ok(conn) = db::open_connection("local") {
            let _ = db::record_installed_package(
                &conn,
                pkg,
                handle,
                pkg.scope,
                sub_package_to_install.as_deref(),
                &node.reason,
                &install_manifest.installed_files
            );
        }

        if let Err(e) = recorder::record_package_as(
            pkg,
            &node.reason,
            &node.dependencies,
            handle,
            &node.repo_type,
            &node.chosen_options,
            &node.chosen_optionals,
            sub_package_to_install.as_deref(),
            &node.source,
            node.git_sha.as_deref(),
            Some(prepared.is_build)
        ) {
            eprintln!(
                "Warning: failed to record package installation for '{}': {}",
                pkg.name, e
            );
        }
    }

    if run_hooks_here && let Some(hooks) = &pkg.hooks {
        show("post-install hook");
        hooks::run_hooks_for(
            hooks,
            hooks::HookType::PostInstall,
            pkg.scope,
            &label,
            step
        )?;
    }

    // Services start after the hooks, which may create what they need.
    let has_service = install_manifest.service.is_some()
        || replaced
            .iter()
            .chain(&pieces)
            .any(|old| old.service.is_some());
    if record && !pkg.install_private && has_service {
        show("setting up services");
        let before = crate::service::Before {
            replaced: if fresh_install {
                crate::pkg_install::predecessors(
                    pkg,
                    sub_package_to_install.as_deref(),
                    handle,
                    pkg.scope
                )
            } else {
                Vec::new()
            },
            previous: replaced.clone().or_else(|| {
                pieces.iter().find(|old| old.service.is_some()).cloned()
            })
        };
        let setup = || {
            if needs_escalation {
                activate_services_escalated(
                    &install_manifest,
                    &before,
                    fresh_install
                );
            } else {
                crate::service::activate_or_warn(
                    &install_manifest,
                    &before,
                    fresh_install
                );
            }
        };
        zoi_core::screen::suspend(setup);
    }

    if let Some(step) = step {
        step.detail(format!(
            "{} Installed {} {}",
            "::".bold().green(),
            label.cyan(),
            node.store_version()
        ));
    }

    util::send_telemetry("install", pkg, handle, Some(install_method));

    Ok(install_manifest)
}

/// Sets up a system package's services as root, through
/// `zoi helper activate-services`, when this process is not root. A failure
/// is a warning: the package is installed either way.
fn activate_services_escalated(
    manifest: &types::InstallManifest,
    before: &crate::service::Before,
    fresh: bool
) {
    let run = || -> Result<()> {
        let mut cmd = zoi_core::process::root_helper("activate-services")?;
        let mut temp_file = tempfile::NamedTempFile::new()?;
        temp_file.write_all(serde_json::to_string(manifest)?.as_bytes())?;
        let mut before_file = tempfile::NamedTempFile::new()?;
        before_file.write_all(serde_json::to_string(before)?.as_bytes())?;
        cmd.arg("--manifest-json")
            .arg(temp_file.path())
            .arg("--before-json")
            .arg(before_file.path());
        if fresh {
            cmd.arg("--fresh");
        }
        let status = zoi_core::screen::status(&mut cmd)?;
        if zoi_core::process::helper_succeeded(status) {
            Ok(())
        } else {
            Err(anyhow!("the helper failed"))
        }
    };
    if let Err(e) = run() {
        eprintln!(
            "Warning: could not set up the service of '{}': {e}",
            manifest.name
        );
    }
}

/// Performs both preparation and execution phases for an install node.
///
/// When `force_redownload` is set, cached archives are discarded and
/// fetched fresh instead of being reused.
///
/// # Errors
///
/// Returns an error if preparation or execution fails.
pub fn install_node(
    node: &InstallNode,
    action: &plan::InstallAction,
    live: Option<&Live>,
    build_type: Option<&str>,
    yes: bool,
    record: bool,
    link_bins: bool,
    verbose: bool,
    force_redownload: bool
) -> Result<types::InstallManifest> {
    let prepared = prepare_node(
        node,
        action,
        live,
        build_type,
        verbose,
        force_redownload
    )?;
    install_prepared_node(
        node, &prepared, live, yes, record, link_bins, verbose
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        is_rebuild, is_rebuild_of, persist_rebuilt_archive, record_rebuild,
        sidecar_signature, validate_signature_requirements
    };

    /// A rebuilt archive is known by its note until either it or the
    /// published archive changes.
    #[test]
    fn a_rebuilt_archive_is_accepted_for_the_published_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = dir.path().join("a-2-1.zpa");
        std::fs::write(&archive, "rebuilt").expect("write");
        assert!(!is_rebuild_of(&archive, "abc"));
        record_rebuild(&archive, "ABC\n").expect("note");
        assert!(is_rebuild_of(&archive, "abc"));
        assert!(!is_rebuild_of(&archive, "def"));
        assert!(is_rebuild(&archive));
        std::fs::write(&archive, "changed").expect("write");
        assert!(!is_rebuild_of(&archive, "abc"));
        assert!(!is_rebuild(&archive));
    }

    #[test]
    fn a_detached_signature_sits_next_to_its_archive() {
        assert_eq!(
            sidecar_signature(Path::new("/media/usb/archives/a-1-1.zpa")),
            Path::new("/media/usb/archives/a-1-1.zpa.sig")
        );
    }

    #[test]
    fn signature_enforcement_requires_a_signature_url() {
        assert!(validate_signature_requirements(true, false, true).is_err());
    }

    #[test]
    fn signature_enforcement_requires_trusted_keys() {
        assert!(validate_signature_requirements(true, true, false).is_err());
    }

    #[test]
    fn disabled_signature_enforcement_allows_missing_metadata() {
        assert!(validate_signature_requirements(false, false, false).is_ok());
    }

    #[test]
    fn persist_rebuilt_archive_moves_content_to_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("rebuilt-1.6.3.zpa");
        let dst = dir.path().join("zbsdiff-1.6.3-linux-amd64.zpa");
        std::fs::write(&src, b"rebuilt-archive-bytes").expect("write src");
        persist_rebuilt_archive(&src, &dst).expect("persist");
        assert!(!src.exists(), "source should be moved away");
        assert_eq!(
            std::fs::read(&dst).expect("read dst"),
            b"rebuilt-archive-bytes"
        );
    }

    #[test]
    fn persist_rebuilt_archive_overwrites_stale_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("rebuilt-1.6.3.zpa");
        let dst = dir.path().join("zbsdiff-1.6.3-linux-amd64.zpa");
        std::fs::write(&src, b"new-bytes").expect("write src");
        std::fs::write(&dst, b"stale-bytes").expect("write dst");
        persist_rebuilt_archive(&src, &dst).expect("persist");
        assert_eq!(std::fs::read(&dst).expect("read dst"), b"new-bytes");
    }
}
