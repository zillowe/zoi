use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Result, anyhow};
use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use zoi_core::{cache, types, utils};
use zoi_db as db;

use crate::resolver::InstallNode;

/// The number of times to retry a download before giving up.
static DOWNLOAD_RETRY_ATTEMPTS: AtomicU32 = AtomicU32::new(3);

/// Sets the number of download retry attempts.
pub fn set_download_retry_attempts(attempts: u32) {
    let normalized = attempts.max(1);
    DOWNLOAD_RETRY_ATTEMPTS.store(normalized, Ordering::Relaxed);
}

/// Gets the number of download retry attempts.
fn get_download_retry_attempts() -> u32 {
    DOWNLOAD_RETRY_ATTEMPTS.load(Ordering::Relaxed).max(1)
}

/// Sends telemetry for a package installation event.
pub fn send_telemetry(
    event: &str,
    pkg: &types::Package,
    registry_handle: &str,
    install_type: Option<&str>
) {
    match zoi_telemetry::posthog_capture_event(
        event,
        pkg,
        env!("CARGO_PKG_VERSION"),
        registry_handle,
        install_type
    ) {
        Ok(true) => println!("{} telemetry queued", "Info:".green()),
        Ok(false) => (),
        Err(e) => eprintln!("{} telemetry failed: {}", "Warning:".yellow(), e)
    }
}

/// Displays important updates from the package metadata to the user.
///
/// # Errors
///
/// Returns an error if the user aborts the operation after being warned about
/// updates.
pub fn display_updates(pkg: &types::Package, yes: bool) -> Result<bool> {
    if let Some(updates) = &pkg.updates {
        if updates.is_empty() {
            return Ok(true);
        }
        println!("\n{}", "Important Updates:".bold().yellow());
        for update in updates {
            let type_str = match update.update_type {
                types::UpdateType::Change => "Change".blue(),
                types::UpdateType::Vulnerability => {
                    "Vulnerability".red().bold()
                }
                types::UpdateType::Update => "Update".green()
            };
            println!("  - [{}] {}", type_str, update.message);
        }

        if !utils::ask_for_confirmation("\nDo you want to continue?", yes) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Extracts the filename from a URL.
///
/// The last path segment is taken verbatim, which means a URL such as
/// `https://host/..%2F..%2Fetc%2Fpasswd` yields a "filename" full of separators
/// and dot segments. Callers use the result to build cache and download paths,
/// so the value has to be a single inert path component before it is joined
/// onto a directory.
///
/// This uses an **allowlist** of characters rather than a denylist. A denylist
/// of separators and `.`/`..` is not enough: `%2F` is not a literal separator,
/// but it is one the HTTP layer will decode, and other transports may normalise
/// `\` or Unicode look-alikes into a separator. Only characters that have no
/// such ambiguity are accepted.
///
/// Returning `None` for anything else lets callers decide the fallback (the
/// download path substitutes a default; the progress-bar label uses the host).
pub fn get_filename_from_url(url: &str) -> Option<&str> {
    let name = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default();

    // Letters, digits, dot, dash, underscore and plus cover every archive
    // name Zoi actually deals in (`zoi-1.0.0.zpa`,
    // `node_20.11.1_linux-x64.tar.gz`, and snapshot versions such as
    // `glibc-2.44+r50+g1848099f063e-linux-amd64.main.zpa`). `+` is not a
    // separator anywhere. Everything else is refused.
    let is_allowlisted = !name.is_empty()
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')
        });

    // A whole `.` or `..` is a directory reference, not a file name. With the
    // allowlist in place `..` is otherwise spellable, so it needs its own
    // check.
    let is_dot_segment = name == "." || name == "..";

    // Windows refuses these device names regardless of extension, and the
    // cache root is shared across platforms in some setups.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let is_reserved_device = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );

    (is_allowlisted && !is_dot_segment && !is_reserved_device).then_some(name)
}

/// A human-readable name for a download URL, for progress output only.
///
/// Unlike the path-building callers this never fails: a URL whose last segment
/// is not a usable file name falls back to the host, so the progress bar still
/// says something useful.
fn download_label(url: &str) -> &str {
    get_filename_from_url(url).unwrap_or_else(|| {
        url.split("//")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or(url)
    })
}

/// Fetches the text content from a list of candidate URLs.
///
/// # Errors
///
/// Returns an error if the text content cannot be fetched from any of the
/// candidate URLs.
pub fn get_text_from_candidate_urls(
    urls: &[String],
    resource_name: &str
) -> Result<String> {
    let client = zoi_core::utils::get_http_client()?;
    let mut last_error = None;

    for candidate_url in urls {
        match client.get(candidate_url).send() {
            // An error page (GitLab answers a missing file with a JSON 404
            // body) is not the resource: try the next source.
            Ok(response) if !response.status().is_success() => {
                let status = response.status();
                last_error = Some(format!("{candidate_url} (HTTP {status})"));
            }
            Ok(response) => match response.text() {
                Ok(text) => return Ok(text),
                Err(e) => last_error = Some(format!("{candidate_url} ({e})"))
            },
            Err(e) => last_error = Some(format!("{candidate_url} ({e})"))
        }
    }

    Err(anyhow!(
        "Failed to fetch {} from any configured source: {}",
        resource_name,
        last_error
            .unwrap_or_else(|| "no candidate URLs were attempted".to_string())
    ))
}

/// Downloads a file from a URL with progress reporting.
///
/// # Errors
///
/// Returns an error if the download fails after all retry attempts,
/// if the destination file cannot be created, or if the progress bar fails.
pub fn download_file_with_progress(
    url: &str,
    dest_path: &Path,
    pb_override: Option<&ProgressBar>,
    expected_size: Option<u64>
) -> Result<()> {
    if url.starts_with("http://") {
        let msg = format!("downloading over insecure HTTP: {url}");
        if pb_override.is_none() {
            println!("{}: {}", "Warning:".yellow(), msg);
        }
    }

    let pb_style = ProgressStyle::default_bar()
        .template(
            "{spinner:.green} {msg:30.cyan.bold} [{bar:40.cyan/blue}] \
             {bytes}/{total_bytes} ({bytes_per_sec}, {elapsed_precise})"
        )?
        .progress_chars("=>-");

    let mut internal_pb = None;
    let pb = if let Some(p) = pb_override {
        p.set_style(pb_style.clone());
        p.set_length(expected_size.unwrap_or(0));
        p.set_message(format!("Downloading {}", download_label(url)));
        p
    } else {
        let p = ProgressBar::new(expected_size.unwrap_or(0));
        p.set_style(pb_style);
        p.set_message(format!("Downloading {}", download_label(url)));
        internal_pb = Some(p);
        internal_pb.as_ref().ok_or_else(|| {
            anyhow!("internal_pb should be set if not using pb_override")
        })?
    };

    let client = zoi_core::utils::get_http_client()?;
    let mut attempt = 0u32;

    // A partial download is only resumed with `If-Range`, carrying the
    // ETag (or Last-Modified) of the response that started it: when the file
    // on the server has changed since (a rebuilt package under the same
    // name), the server sends the whole new file instead of the rest of the
    // old one, which would otherwise be joined to it. A partial file without
    // a recorded validator is not resumed.
    let validator_path = {
        let mut name = dest_path.as_os_str().to_owned();
        name.push(".validator");
        PathBuf::from(name)
    };
    let validator = fs::read_to_string(&validator_path)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let mut partial_size = 0;
    if dest_path.exists() {
        partial_size = dest_path.metadata()?.len();
    }
    if partial_size > 0 && validator.is_none() {
        partial_size = 0;
    }

    let mut request = client.get(url);
    if partial_size > 0
        && let Some(validator) = &validator
    {
        let msg = format!("Resuming download from byte {partial_size}");
        pb.set_message(msg);
        request = request
            .header("Range", format!("bytes={partial_size}-"))
            .header("If-Range", validator.as_str());
    }

    let max_attempts = get_download_retry_attempts();
    let response = loop {
        attempt += 1;
        match request
            .try_clone()
            .ok_or_else(|| anyhow!("Failed to clone request"))?
            .send()
        {
            Ok(resp) => break resp,
            Err(e) => {
                if attempt < max_attempts {
                    let msg = format!("Download failed ({e}). Retrying...");
                    pb.set_message(msg);
                    zoi_core::utils::retry_backoff_sleep(attempt);
                    continue;
                }
                return Err(anyhow!(
                    "Failed to download '{url}' after {attempt} attempts: {e}"
                ));
            }
        }
    };

    let mut is_resumed = false;
    if response.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && partial_size > 0
    {
        is_resumed = true;
    } else if response.status().is_success() {
        partial_size = 0;
        // Remember what this download is of, for resuming it later.
        let header = |name: reqwest::header::HeaderName| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        match header(reqwest::header::ETAG)
            .filter(|etag| !etag.starts_with("W/"))
            .or_else(|| header(reqwest::header::LAST_MODIFIED))
        {
            Some(v) => fs::write(&validator_path, v)?,
            None => {
                fs::remove_file(&validator_path).ok();
            }
        }
    } else {
        return Err(anyhow!(
            "Failed to download (HTTP {}): {}",
            response.status(),
            url
        ));
    }

    let total_size = if let Some(s) = expected_size {
        s
    } else {
        partial_size + response.content_length().unwrap_or(0)
    };

    pb.set_length(total_size);
    pb.set_position(partial_size);
    pb.set_message(format!("Downloading {}", download_label(url)));

    let mut dest_file = if is_resumed {
        std::fs::OpenOptions::new().append(true).open(dest_path)?
    } else {
        File::create(dest_path)?
    };

    let mut stream = response;
    let mut buffer = [0; 8192];
    loop {
        let bytes_read = stream.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        dest_file.write_all(
            buffer
                .get(..bytes_read)
                .ok_or_else(|| anyhow!("buffer slice out of bounds"))?
        )?;
        pb.inc(bytes_read as u64);
    }

    fs::remove_file(&validator_path).ok();
    if let Some(p) = internal_pb {
        p.finish_and_clear();
        println!("Downloaded {}", download_label(url));
    }
    Ok(())
}

/// Whether a file matches an expected hex digest, without printing
/// anything. The algorithm is told by the digest's length (SHA-512 or
/// SHA-256).
///
/// # Errors
///
/// Returns an error if the digest length is unsupported or the file cannot
/// be read.
pub fn file_hash_matches(
    file_path: &Path,
    expected_hash: &str
) -> Result<bool> {
    let expected_clean = expected_hash.trim().to_lowercase();
    let algo = zoi_core::hash::HashAlgorithm::from_len(expected_clean.len())
        .ok_or_else(|| {
            anyhow!(
                "Unsupported hash length: {}. Expected 128 (SHA-512) or 64 \
                 (SHA-256).",
                expected_clean.len()
            )
        })?;
    let actual = zoi_core::hash::calculate_file_hash(file_path, algo)?;
    Ok(actual.trim().eq_ignore_ascii_case(&expected_clean))
}

/// Verifies the hash of a file against an expected hash.
///
/// # Errors
///
/// Returns an error if the hash algorithm is unsupported or if the hash
/// calculation fails.
pub fn verify_file_hash(
    file_path: &Path,
    expected_hash: &str,
    pb: Option<&ProgressBar>
) -> Result<bool> {
    let expected_clean = expected_hash.trim().to_lowercase();
    let Some(algo) =
        zoi_core::hash::HashAlgorithm::from_len(expected_clean.len())
    else {
        return Err(anyhow!(
            "Unsupported hash length: {}. Expected 128 (SHA-512) or 64 \
             (SHA-256).",
            expected_clean.len()
        ));
    };

    let actual_hash = zoi_core::hash::calculate_file_hash(file_path, algo)?;
    let actual_clean = actual_hash.trim().to_lowercase();

    let name = file_path.file_name().map_or_else(
        || file_path.display().to_string(),
        |n| n.to_string_lossy().to_string()
    );

    let result = actual_clean == expected_clean;
    if result {
        // Condensed output shows only failures.
        if !crate::installer::is_quiet() {
            let msg = format!(
                "{} Hash verified: {} ({})",
                "::".bold().blue(),
                name.cyan(),
                expected_clean.get(..12).unwrap_or_default().dimmed()
            );
            if let Some(p) = pb {
                p.println(msg);
            } else {
                println!("{msg}");
            }
        }
    } else {
        let mut msg = format!(
            "{} {}\n",
            "Hash verification failed:".red().bold(),
            name.cyan()
        );
        let _ = writeln!(msg, "  Expected: {}", expected_clean.yellow());
        let _ = writeln!(msg, "  Actual:   {}", actual_clean.cyan());
        let _ = write!(
            msg,
            "  Lengths:  Expected={}, Actual={}",
            expected_clean.len(),
            actual_clean.len()
        );

        if let Some(p) = pb {
            p.println(msg);
        } else {
            println!("{msg}");
        }
    }
    Ok(result)
}

/// Fetches a list of files from a remote registry.
///
/// # Errors
///
/// Returns an error if the list of files cannot be fetched from the remote
/// registry.
pub fn get_remote_file_list(url: &str) -> Result<Vec<String>> {
    if zoi_core::offline::is_offline() {
        return Ok(Vec::new());
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(url),
        "files list"
    )?;

    Ok(resp
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Fetches the expected hash for a file from a remote source.
///
/// # Errors
///
/// Returns an error if the expected hash cannot be fetched from the remote
/// source.
pub fn get_expected_hash(
    hash_url: &str,
    filename: Option<&str>
) -> Result<String> {
    if zoi_core::offline::is_offline() {
        return Ok(String::new());
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(hash_url),
        "hash file"
    )?;

    let is_valid_hash = |s: &str| {
        let len = s.len();
        (len == 128 || len == 64 || len == 32)
            && s.chars().all(|c| c.is_ascii_hexdigit())
    };

    if let Some(target_file) = filename {
        for line in resp.lines() {
            if line.contains(target_file) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(hash) = parts.iter().find(|&&p| is_valid_hash(p)) {
                    return Ok(hash.to_string());
                }
            }
        }
    }

    resp.split_whitespace()
        .find(|word| is_valid_hash(word))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("No checksum found in {hash_url}"))
}

/// Fetches the expected download and installed sizes for a package.
///
/// # Errors
///
/// Returns an error if the expected size cannot be fetched from the remote
/// source.
pub fn get_expected_size(size_url: &str) -> Result<(u64, u64)> {
    if zoi_core::offline::is_offline() {
        return Ok((0, 0));
    }
    let resp = get_text_from_candidate_urls(
        &cache::mirror_candidate_urls(size_url),
        "size file"
    )?;

    let mut download_size = 0;
    let mut installed_size = 0;
    let mut found_fields = false;

    for line in resp.lines() {
        if let Some((key, val)) = line.split_once(':')
            && let Ok(num) = val.trim().parse::<u64>()
        {
            match key.trim() {
                "down" => {
                    download_size = num;
                    found_fields = true;
                }
                "install" => {
                    installed_size = num;
                    found_fields = true;
                }
                _ => {}
            }
        }
    }

    if !found_fields && let Ok(num) = resp.trim().parse::<u64>() {
        download_size = num;
    }

    Ok((download_size, installed_size))
}

/// Resolves placeholders in a URL with actual values.
///
/// `{version}` is the upstream version, `{revision}` the package revision
/// and `{full_version}` the whole build, `[epoch_]version-revision`, as
/// archive file names carry it.
pub fn resolve_url_placeholders(
    url: &str,
    pkg_name: &str,
    repo: &str,
    version: zoi_core::version::FullVersion<'_>,
    platform: &str
) -> String {
    let (os, arch) = (
        platform.split('-').next().unwrap_or_default(),
        platform.split('-').nth(1).unwrap_or_default()
    );

    let id = if repo.is_empty() {
        pkg_name.to_string()
    } else {
        format!("{}.{}", repo.replace('/', "."), pkg_name)
    };

    let full_version = zoi_core::version::file_version(
        version.epoch,
        version.version,
        version.revision
    );
    url.replace("{os}", os)
        .replace("{arch}", arch)
        .replace("{full_version}", &full_version)
        .replace("{revision}", version.revision)
        .replace("{version}", version.version)
        .replace("{repo}", repo)
        .replace("{name}", pkg_name)
        .replace("{id}", &id)
        .replace("{platform}", platform)
}

/// Finds prebuilt info for a package in the registry.
///
/// # Errors
///
/// Returns an error if the database root or repository configuration cannot be
/// read.
pub fn find_registry_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str,
    is_source: bool
) -> Result<Option<types::PrebuiltInfo>> {
    let platform = zoi_core::utils::get_platform()?;

    let repo_config =
        if zoi_core::utils::is_mini_mode() && registry_handle == "zoidberg" {
            zoi_resolver::mini_resolve::fetch_registry_config().ok()
        } else {
            // Where resolution finds the registry: on a sysroot that is
            // still empty, the host's synced copy. The target's own
            // (missing) one made every archive look unpublished.
            let repo_db_path =
                zoi_resolver::resolve::registry_dir(registry_handle)?;
            zoi_core::config::read_repo_config(&repo_db_path).ok()
        };

    let version =
        zoi_core::version::FullVersion::new(pkg.epoch, version, &pkg.revision);

    if let Some(repo_config) = repo_config {
        let main_type = if is_source { "source-main" } else { "main" };
        let mirror_type = if is_source { "source-mirror" } else { "mirror" };

        let mut pkg_links_to_try = Vec::new();
        if let Some(main_pkg) =
            repo_config.pkg.iter().find(|p| p.link_type == main_type)
        {
            pkg_links_to_try.push(main_pkg.clone());
        }
        pkg_links_to_try.extend(
            repo_config
                .pkg
                .iter()
                .filter(|p| p.link_type == mirror_type)
                .cloned()
        );

        if let Some(pkg_link) = pkg_links_to_try.into_iter().next() {
            let info = info_from_link(
                &pkg_link, pkg, version, &platform, is_source, false
            );
            return Ok(Some(with_legacy_fallback(info, || {
                info_from_link(
                    &pkg_link, pkg, version, &platform, is_source, true
                )
            })));
        }
    }

    Ok(None)
}

/// Whether the archive at `info` is known to be missing, asked once per
/// process for each archive.
pub(crate) fn archive_missing_cached(info: &types::PrebuiltInfo) -> bool {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static MISSING: LazyLock<Mutex<HashMap<String, bool>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let key = info
        .hash_url
        .clone()
        .unwrap_or_else(|| info.final_url.clone());
    if let Some(missing) =
        MISSING.lock().ok().and_then(|m| m.get(&key).copied())
    {
        return missing;
    }
    let missing = crate::published::archive_missing(info);
    if let Ok(mut m) = MISSING.lock() {
        m.insert(key, missing);
    }
    missing
}

/// Falls back to the names registries published under before builds carried
/// their revision, `{name}-{version}-…`, when the full-version archive is
/// not published but the old one is. Builds move to the new names as they
/// are rebuilt.
///
/// Only a 404 counts as missing, so offline or on network errors the
/// full-version names are kept.
fn with_legacy_fallback(
    info: types::PrebuiltInfo,
    legacy: impl FnOnce() -> types::PrebuiltInfo
) -> types::PrebuiltInfo {
    let legacy = legacy();
    if legacy.final_url == info.final_url
        || zoi_core::offline::is_offline()
        || !archive_missing_cached(&info)
        || archive_missing_cached(&legacy)
    {
        return info;
    }
    legacy
}

/// The archive URLs a registry link names for a package. `legacy` uses the
/// plain version where the link (or the default file name) has the full
/// version.
fn info_from_link(
    pkg_link: &types::PkgLink,
    pkg: &types::Package,
    version: zoi_core::version::FullVersion<'_>,
    platform: &str,
    is_source: bool,
    legacy: bool
) -> types::PrebuiltInfo {
    let extension = if is_source { ".zsa" } else { ".zpa" };
    let full_version = if legacy {
        version.version.to_string()
    } else {
        zoi_core::version::file_version(
            version.epoch,
            version.version,
            version.revision
        )
    };
    let resolve = |template: &str| -> String {
        let template = if legacy {
            template.replace("{full_version}", "{version}")
        } else {
            template.to_string()
        };
        resolve_url_placeholders(
            &template, &pkg.name, &pkg.repo, version, platform
        )
    };
    let final_url_base = resolve(&pkg_link.url);

    let sub_opt = if is_source {
        None
    } else {
        pkg.sub_package.as_deref().or_else(|| {
            if pkg
                .sub_packages
                .as_ref()
                .is_some_and(|subs| !subs.is_empty())
            {
                pkg.main_subs
                    .as_ref()
                    .and_then(|ms| ms.first().map(String::as_str))
                    .or(Some("main"))
            } else {
                None
            }
        })
    };

    let adjust_sub = |url: String| -> String {
        if let Some(sub) = sub_opt {
            url.replace(".zpa", &format!(".{sub}.zpa"))
        } else {
            url
        }
    };

    let final_url = if final_url_base.ends_with(extension) {
        adjust_sub(final_url_base)
    } else {
        let archive_filename = if is_source {
            format!("{}-{}{}", pkg.name, full_version, extension)
        } else if let Some(sub) = sub_opt {
            format!(
                "{}-{}-{}.{}{}",
                pkg.name, full_version, platform, sub, extension
            )
        } else {
            format!("{}-{}-{}{}", pkg.name, full_version, platform, extension)
        };
        format!(
            "{}/{}",
            final_url_base.trim_end_matches('/'),
            archive_filename
        )
    };

    let pgp_url = Some(pkg_link.pgp.as_ref().map_or_else(
        || format!("{final_url}.sig"),
        |url| adjust_sub(resolve(url))
    ));
    let hash_url = pkg_link.hash.as_ref().map(|url| adjust_sub(resolve(url)));
    let size_url = pkg_link.size.as_ref().map(|url| adjust_sub(resolve(url)));
    let files_url = pkg_link.files.as_ref().map(|url| adjust_sub(resolve(url)));

    types::PrebuiltInfo {
        final_url,
        pgp_url,
        hash_url,
        size_url,
        files_url
    }
}

/// Finds prebuilt info for a prebuilt package.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_prebuilt_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> Result<Option<types::PrebuiltInfo>> {
    find_registry_info_for_package(pkg, registry_handle, version, false)
}

/// Finds info for a source bundle package.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_source_bundle_info_for_package(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> Result<Option<types::PrebuiltInfo>> {
    find_registry_info_for_package(pkg, registry_handle, version, true)
}

/// Finds delta patch info for upgrading from one version to another.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info(
    pkg: &types::Package,
    registry_handle: &str,
    _from_version: &str,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let platform = zoi_core::utils::get_platform()?;
    let to_version = zoi_core::version::FullVersion::new(
        pkg.epoch,
        to_version,
        &pkg.revision
    );

    let repo_config =
        if zoi_core::utils::is_mini_mode() && registry_handle == "zoidberg" {
            zoi_resolver::mini_resolve::fetch_registry_config().ok()
        } else {
            // Where resolution finds the registry: on a sysroot that is
            // still empty, the host's synced copy. The target's own
            // (missing) one made every archive look unpublished.
            let repo_db_path =
                zoi_resolver::resolve::registry_dir(registry_handle)?;
            zoi_core::config::read_repo_config(&repo_db_path).ok()
        };

    if let Some(repo_config) = repo_config {
        let mut delta_links_to_try = Vec::new();
        // Try "main" type first, then "mirror"
        if let Some(main_delta) =
            repo_config.delta.iter().find(|d| d.link_type == "main")
        {
            delta_links_to_try.push(main_delta.clone());
        }
        delta_links_to_try.extend(
            repo_config
                .delta
                .iter()
                .filter(|d| d.link_type == "mirror")
                .cloned()
        );

        if let Some(delta_link) = delta_links_to_try.into_iter().next() {
            // Delta URLs are expected to contain {name}, {version} placeholders
            // The version in the URL refers to the "to" version (target
            // version)
            let sub_opt = pkg.sub_package.as_deref().or_else(|| {
                if pkg
                    .sub_packages
                    .as_ref()
                    .is_some_and(|subs| !subs.is_empty())
                {
                    pkg.main_subs
                        .as_ref()
                        .and_then(|ms| ms.first().map(String::as_str))
                        .or(Some("main"))
                } else {
                    None
                }
            });

            let adjust_sub = |url: String| -> String {
                if let Some(sub) = sub_opt {
                    url.replace(".zdelta", &format!(".{sub}.zdelta"))
                } else {
                    url
                }
            };

            let final_url = adjust_sub(resolve_url_placeholders(
                &delta_link.url,
                &pkg.name,
                &pkg.repo,
                to_version,
                &platform
            ));

            let pgp_url = Some(delta_link.pgp.as_ref().map_or_else(
                || format!("{final_url}.sig"),
                |url| {
                    adjust_sub(resolve_url_placeholders(
                        url, &pkg.name, &pkg.repo, to_version, &platform
                    ))
                }
            ));
            let hash_url = delta_link.hash.as_ref().map(|url| {
                adjust_sub(resolve_url_placeholders(
                    url, &pkg.name, &pkg.repo, to_version, &platform
                ))
            });
            let size_url = delta_link.size.as_ref().map(|url| {
                adjust_sub(resolve_url_placeholders(
                    url, &pkg.name, &pkg.repo, to_version, &platform
                ))
            });

            return Ok(Some(types::DeltaInfo {
                final_url,
                pgp_url,
                hash_url,
                size_url
            }));
        }
    }

    Ok(None)
}

/// Finds delta patch info for one upgrade step of an install node, from
/// `base_version` to `to_version`.
///
/// `to_version` is the version this particular step produces. In a
/// multi-step chain it is an intermediate version rather than the node's
/// final target, and the delta URL is keyed by it.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info_for_node(
    node: &InstallNode,
    base_version: &str,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() && node.sub_package.is_some() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    find_delta_info(&pkg, &node.registry_handle, base_version, to_version)
}

/// Finds prebuilt info for an install node.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_prebuilt_info(
    node: &InstallNode
) -> Result<Option<types::PrebuiltInfo>> {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() && node.sub_package.is_some() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    find_prebuilt_info_for_package(&pkg, &node.registry_handle, &node.version)
}

/// Finds source bundle info for an install node.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_source_bundle_info(
    node: &InstallNode
) -> Result<Option<types::PrebuiltInfo>> {
    find_source_bundle_info_for_package(
        &node.pkg,
        &node.registry_handle,
        &node.version
    )
}

/// Gets the expected download and installed sizes for a package.
pub fn get_package_sizes(
    pkg: &types::Package,
    registry_handle: &str,
    version: &str
) -> (u64, u64) {
    let download_size = pkg.archive_size.unwrap_or(0);
    let installed_size = pkg.installed_size.unwrap_or(0);

    if download_size > 0 && installed_size > 0 {
        return (download_size, installed_size);
    }

    if let Ok(Some((db_down, db_inst))) = db::get_package_sizes_from_db(
        registry_handle,
        &pkg.name,
        pkg.sub_package.as_deref()
    ) {
        return (db_down, db_inst);
    }

    match find_prebuilt_info_for_package(pkg, registry_handle, version) {
        Ok(Some(info)) => {
            if let Some(size_url) = &info.size_url {
                // An unpublished archive has no size file either; the
                // install command reports it as unpublished instead of
                // warning about the size file.
                if zoi_core::offline::is_offline()
                    || archive_missing_cached(&info)
                {
                    (download_size, installed_size)
                } else {
                    get_expected_size(size_url).unwrap_or_else(|e| {
                        eprintln!(
                            "Warning: could not fetch size for {}: {}. \
                             Falling back to metadata.",
                            pkg.name, e
                        );
                        (download_size, installed_size)
                    })
                }
            } else {
                (download_size, installed_size)
            }
        }
        _ => (download_size, installed_size)
    }
}

#[cfg(test)]
mod tests {
    use zoi_core::types;

    use super::{
        get_download_retry_attempts, info_from_link,
        set_download_retry_attempts
    };

    #[test]
    fn legacy_names_use_the_plain_version() {
        let base = "https://example.org/{id}/{full_version}";
        let link = types::PkgLink {
            link_type: "main".to_string(),
            url: base.to_string(),
            pgp: None,
            hash: Some(format!("{base}/{{name}}-{{full_version}}.zpa.hash")),
            size: None,
            files: None
        };
        let pkg = types::Package {
            name: "tool".to_string(),
            repo: "core".to_string(),
            version: Some("1.2.0".to_string()),
            revision: "3".to_string(),
            ..Default::default()
        };
        let version = zoi_core::version::FullVersion::new(1, "1.2.0", "3");

        let info =
            info_from_link(&link, &pkg, version, "linux-amd64", false, false);
        assert_eq!(
            info.final_url,
            "https://example.org/core.tool/1_1.2.0-3/\
             tool-1_1.2.0-3-linux-amd64.zpa"
        );
        assert_eq!(
            info.hash_url.as_deref(),
            Some("https://example.org/core.tool/1_1.2.0-3/tool-1_1.2.0-3.zpa.hash")
        );

        let legacy =
            info_from_link(&link, &pkg, version, "linux-amd64", false, true);
        assert_eq!(
            legacy.final_url,
            "https://example.org/core.tool/1.2.0/tool-1.2.0-linux-amd64.zpa"
        );
        assert_eq!(
            legacy.hash_url.as_deref(),
            Some("https://example.org/core.tool/1.2.0/tool-1.2.0.zpa.hash")
        );
    }

    #[test]
    fn download_retry_attempts_are_clamped_to_minimum_one() {
        let previous = get_download_retry_attempts();
        set_download_retry_attempts(0);
        assert_eq!(get_download_retry_attempts(), 1);
        set_download_retry_attempts(previous);
    }

    #[test]
    fn download_retry_attempts_accept_positive_values() {
        let previous = get_download_retry_attempts();
        set_download_retry_attempts(7);
        assert_eq!(get_download_retry_attempts(), 7);
        set_download_retry_attempts(previous);
    }
}
