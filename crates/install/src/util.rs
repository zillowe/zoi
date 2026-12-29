use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
pub use zoi_core::download::{
    DEFAULT_DOWNLOAD_JOBS, download_file_with_progress, download_jobs,
    get_filename_from_url, set_download_retry_attempts
};
use zoi_core::screen::Step;
use zoi_core::{cache, types, utils};
use zoi_db as db;

use crate::resolver::InstallNode;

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
    step: Option<&Step>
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
            if let Some(step) = step {
                step.detail(msg);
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

        if let Some(step) = step {
            step.note(msg);
        } else {
            println!("{msg}");
        }
    }
    Ok(result)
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

    // That of a delta has a second line since Zoi 1.44.0.
    if !found_fields
        && let Some(Ok(num)) = resp
            .trim()
            .lines()
            .next()
            .map(|line| line.trim().parse::<u64>())
    {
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

/// The `repo.yaml` of the registry `registry_handle`, if it can be read.
///
/// # Errors
///
/// Returns an error if the database root cannot be determined.
pub fn registry_config(
    registry_handle: &str
) -> Result<Option<types::RepoConfig>> {
    if zoi_core::utils::is_mini_mode() && registry_handle == "zoidberg" {
        return Ok(zoi_resolver::mini_resolve::fetch_registry_config().ok());
    }
    // Where resolution finds the registry: on a sysroot that is still empty,
    // the host's synced copy. The target's own (missing) one made every
    // archive look unpublished.
    let registry = zoi_resolver::resolve::registry_dir(registry_handle)?;
    Ok(zoi_core::config::read_repo_config(&registry).ok())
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

    let repo_config = registry_config(registry_handle)?;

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

        let mut links = pkg_links_to_try.into_iter();
        if let Some(pkg_link) = links.next() {
            let info = info_from_link(
                &pkg_link, pkg, version, &platform, is_source, false
            );
            let legacy = info_from_link(
                &pkg_link, pkg, version, &platform, is_source, true
            );
            if !is_source {
                note_indexed(pkg, registry_handle, version, &info, &legacy);
            }
            let use_legacy = legacy.final_url != info.final_url
                && uses_legacy_name(&info, &legacy);
            let mut info = if use_legacy { legacy } else { info };
            // The mirrors hold the archive under the name the main link
            // turned out to publish it under. Its hash, signature, size and
            // file list stay the main link's: a mirror only serves the
            // bytes, and they are checked against those.
            info.mirror_urls = links
                .map(|link| {
                    info_from_link(
                        &link, pkg, version, &platform, is_source, use_legacy
                    )
                    .final_url
                })
                .filter(|url| *url != info.final_url)
                .collect();
            return Ok(Some(info));
        }
    }

    Ok(None)
}

/// Whether the archive at `info` is known to be missing: from the synced
/// index (see [`note_indexed`]), else asked once per process for each archive.
pub(crate) fn archive_missing_cached(info: &types::PrebuiltInfo) -> bool {
    crate::published::carefully_missing(info)
        .unwrap_or_else(|| crate::published::KNOWN.missing(info))
}

/// Takes from the synced index under which name, that of `info` or `legacy`,
/// the archive of `pkg` at `version` is published, so that the registry's
/// server is not asked. The index only knows it of the build it lists.
fn note_indexed(
    pkg: &types::Package,
    registry_handle: &str,
    version: zoi_core::version::FullVersion<'_>,
    info: &types::PrebuiltInfo,
    legacy: &types::PrebuiltInfo
) {
    // Offline nobody is asked, a careful lookup always asks, and zoi-mini
    // has no synced index.
    if zoi_core::offline::is_offline()
        || crate::published::is_careful()
        || zoi_core::utils::is_mini_mode()
    {
        return;
    }
    let Ok(Some((listed, name))) = db::get_indexed_archive(
        registry_handle,
        &pkg.name,
        pkg.sub_package.as_deref(),
        &pkg.repo
    ) else {
        return;
    };
    let wanted = zoi_core::version::file_version(
        version.epoch,
        version.version,
        version.revision
    );
    if listed != wanted {
        return;
    }
    // The name has the platform and the sub-package in it.
    let is_named = |info: &types::PrebuiltInfo| {
        get_filename_from_url(&info.final_url) == Some(name.as_str())
    };
    if is_named(info) {
        crate::published::KNOWN.note(info, None);
    } else if is_named(legacy) {
        crate::published::KNOWN.note(legacy, Some(info));
    }
}

/// Falls back to the names registries published under before builds carried
/// their revision, `{name}-{version}-…`, when the full-version archive is
/// not published but the old one is. Builds move to the new names as they
/// are rebuilt.
///
/// Only a 404 counts as missing, so on network errors the full-version names
/// are kept. Offline, the archives here decide: `zoi download` saves one
/// under the name it is published under.
fn uses_legacy_name(
    info: &types::PrebuiltInfo,
    legacy: &types::PrebuiltInfo
) -> bool {
    if zoi_core::offline::is_offline() {
        return only_legacy_is_here(info, legacy, crate::plan::file_is_here);
    }
    archive_missing_cached(info) && !archive_missing_cached(legacy)
}

/// Whether `available` has the archive of `legacy` and not that of `info`.
fn only_legacy_is_here(
    info: &types::PrebuiltInfo,
    legacy: &types::PrebuiltInfo,
    available: impl Fn(&str) -> bool
) -> bool {
    let here = |info: &types::PrebuiltInfo| {
        get_filename_from_url(&info.final_url).is_some_and(&available)
    };
    !here(info) && here(legacy)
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
        files_url,
        mirror_urls: Vec::new()
    }
}

/// Every URL an archive can be downloaded from, in the order to try them:
/// the registry's main link, its `mirror` links, then the configured
/// `cache_mirrors`. A download that fails or stalls moves on to the next.
pub fn archive_candidate_urls(info: &types::PrebuiltInfo) -> Vec<String> {
    let mut urls = vec![info.final_url.clone()];
    urls.extend(info.mirror_urls.iter().cloned());
    for url in cache::mirror_candidate_urls(&info.final_url)
        .into_iter()
        .skip(1)
    {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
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

/// Finds the info of the delta that makes the build with the full version
/// `to_version` of `pkg`.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info(
    pkg: &types::Package,
    registry_handle: &str,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let platform = zoi_core::utils::get_platform()?;
    let to_version = zoi_core::version::FullVersion::parse(to_version);

    let repo_config = registry_config(registry_handle)?;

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

/// Finds the info of the delta for one upgrade step of an install node.
///
/// `to_version` is the full version this particular step produces. In a
/// chain it is that of an earlier build rather than the node's final target,
/// and the delta URL is keyed by it.
///
/// # Errors
///
/// Returns an error if the registry information cannot be retrieved.
pub fn find_delta_info_for_node(
    node: &InstallNode,
    to_version: &str
) -> Result<Option<types::DeltaInfo>> {
    let mut pkg = node.pkg.clone();
    if pkg.sub_package.is_none() && node.sub_package.is_some() {
        pkg.sub_package.clone_from(&node.sub_package);
    }
    find_delta_info(&pkg, &node.registry_handle, to_version)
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
        pkg.sub_package.as_deref(),
        &pkg.repo
    ) {
        return (db_down, db_inst);
    }

    match find_prebuilt_info_for_package(pkg, registry_handle, version) {
        Ok(Some(info)) => {
            if let Some(size_url) = &info.size_url {
                // An unpublished archive has no size file either; the
                // install command reports it as unpublished instead of
                // warning about the size file. A check of the archives
                // needs no sizes.
                if zoi_core::offline::is_offline()
                    || crate::published::is_careful()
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

    use super::{archive_candidate_urls, info_from_link, only_legacy_is_here};

    #[test]
    fn legacy_names_use_the_plain_version() {
        let base = "https://example.org/{id}/{full_version}";
        let link = types::PkgLink {
            link_type: "main".to_string(),
            url: base.to_string(),
            pgp: None,
            hash: Some(format!("{base}/{{name}}-{{full_version}}.zpa.hash")),
            size: None,
            files: None,
            deps: None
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

        // Offline, the file that is here decides, the new name first.
        let old = "tool-1.2.0-linux-amd64.zpa";
        assert!(only_legacy_is_here(&info, &legacy, |file| file == old));
        assert!(!only_legacy_is_here(&info, &legacy, |_| true));
        assert!(!only_legacy_is_here(&info, &legacy, |_| false));
    }

    #[test]
    fn archive_candidates_try_the_main_link_then_its_mirrors() {
        let info = types::PrebuiltInfo {
            final_url: "https://main.example/a.zpa".to_string(),
            pgp_url: None,
            hash_url: None,
            size_url: None,
            files_url: None,
            mirror_urls: vec![
                "https://one.example/a.zpa".to_string(),
                "https://two.example/a.zpa".to_string(),
            ]
        };
        let urls = archive_candidate_urls(&info);
        assert_eq!(
            urls.get(..3),
            Some(
                &[
                    "https://main.example/a.zpa".to_string(),
                    "https://one.example/a.zpa".to_string(),
                    "https://two.example/a.zpa".to_string()
                ][..]
            )
        );
    }
}
