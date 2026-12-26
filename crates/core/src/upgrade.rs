use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use dirs;
use hex;
use indicatif::{ProgressBar, ProgressStyle};
use self_replace;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha512};
use tar::Archive;
use tempfile::Builder;
use zip::ZipArchive;
use zstd::stream::read::Decoder as ZstdDecoder;

/// The GitLab project path for the Zoi repository.
const GITLAB_PROJECT_PATH: &str = "zillowe/zillwen/zusty/zoi";
/// The GitLab project ID for the Zoi repository.
const GITLAB_PROJECT_ID: &str = "71087662";

/// Represents a release from the GitLab API.
#[derive(Debug, Deserialize)]
struct GitLabRelease {
    /// The tag name of the release.
    tag_name: String,
    /// When the release was created, used to pick the newest match.
    #[serde(default)]
    created_at: String
}

/// Branch identifiers, as used in release tags and the `--branch` flag.
///
/// ZFVM defines the vocabulary in the `zfvm` crate. The list is duplicated
/// here only so the error message can name the valid options without
/// formatting a borrowed slice of the dependency.
const BRANCH_NAMES: [&str; 4] = ["Prod", "Dev", "Spec", "Pub"];

/// Built-in key that makes the post-quantum release signatures
/// (`SHA512SUMS.sig.pq`, ML-DSA-87+Ed448).
const RELEASE_PQ_KEY: &str = "zillowe-main-pq";

/// Built-in key that makes the classical release signatures
/// (`SHA512SUMS.asc`).
const RELEASE_KEY: &str = "zillowe-main";

/// The release's signed list of the SHA-512 of every file it publishes, as
/// every Zillowe Foundation release names it.
const SUMS: &str = "SHA512SUMS";

/// Projects a ZFVM version onto the `SemVer` string used for the bsdiff patch
/// naming that `scripts/archive.sh` writes.
///
/// The status becomes a numeric pre-release ordinal and the build becomes
/// build metadata, matching `scripts/archive.sh` and the `zfvm` crate. The
/// branch does not participate: `archive.sh` builds these names from the tag
/// alone, and any mismatch between the two sides silently disables delta
/// upgrades in favour of full downloads.
///
/// # Errors
///
/// Returns an error when `number` is not a valid `SemVer` version, or when the
/// projected string cannot be parsed back.
fn zfvm_to_semver(number: &str, status: &str) -> Result<String> {
    // - `stable` is not a ZFVM status. It is accepted here because tags
    // - predating the ZFVM vocabulary may carry it, and rejecting it would
    // - strand those installs on the full-download path.
    let parsed_status = if status.eq_ignore_ascii_case("stable") {
        zfvm::Status::Release
    } else {
        status
            .parse::<zfvm::Status>()
            .map_err(|e| anyhow!("Malformed ZFVM status '{status}': {e}"))?
    };

    let core = semver::Version::parse(number).map_err(|e| {
        anyhow!("Malformed ZFVM version number '{number}': {e}")
    })?;

    let version =
        zfvm::Version::new(zfvm::Branch::Prod, parsed_status, core, None)
            .map_err(|e| anyhow!("Cannot build ZFVM version: {e}"))?;

    // Round-trip through the parser so this function can never return a
    // string the upgrade comparison would fail to parse.
    let projected = version.to_semver();
    semver::Version::parse(&projected).map_err(|e| {
        anyhow!("ZFVM projection '{projected}' is not valid SemVer: {e}")
    })?;

    Ok(projected)
}

/// Fetches the latest tag from GitLab for a given branch prefix.
fn get_latest_tag(branch_prefix: &str) -> Result<String> {
    let api_url = format!(
        "https://gitlab.com/api/v4/projects/{GITLAB_PROJECT_ID}/releases"
    );
    let client = reqwest::blocking::Client::builder()
        .user_agent("Zoi-Upgrader")
        .use_rustls_tls()
        .build()?;
    let releases: Vec<GitLabRelease> = client.get(&api_url).send()?.json()?;

    // - Releases are returned newest-first by the GitLab API, but the ordering
    // - is not contractual. Sort by `created_at` so "latest" means latest even
    // - if the API changes its default ordering.
    releases
        .into_iter()
        .filter(|r| r.tag_name.starts_with(branch_prefix))
        .max_by(|a, b| a.created_at.cmp(&b.created_at))
        .map(|r| r.tag_name)
        .ok_or_else(|| {
            anyhow!("No release found with prefix '{branch_prefix}'")
        })
}

/// What the tags of the releases of `branch` begin with.
fn releases_of(branch: &str) -> &'static str {
    if branch.eq_ignore_ascii_case("Pub")
        || branch.eq_ignore_ascii_case("Public")
    {
        "Pub-"
    } else {
        "Prod-"
    }
}

/// The package manager that seems to have installed the binary `exe`.
#[must_use]
pub fn package_manager(exe: &Path) -> Option<&'static str> {
    let path = exe.to_string_lossy();
    let is_cargo_install = dirs::home_dir()
        .is_some_and(|home| exe.starts_with(home.join(".cargo").join("bin")));
    if path.contains("/Cellar/") {
        Some("Homebrew")
    } else if path.contains("scoop/apps/") {
        Some("Scoop")
    } else if path.starts_with("/usr/bin/") {
        Some("a system package manager")
    } else if is_cargo_install {
        Some("Cargo")
    } else {
        None
    }
}

/// The command that has `manager` ([`package_manager`]) upgrade Zoi, if it
/// is known.
#[must_use]
pub fn manager_command(manager: &str) -> Option<&'static str> {
    match manager {
        "Homebrew" => Some("brew upgrade zoi"),
        "Scoop" => Some("scoop update zoi"),
        "Cargo" => Some("cargo install zoi-rs"),
        _ => None
    }
}

/// The version of the latest release of `branch`, and whether it is newer
/// than this one, `number` with `status`.
///
/// # Errors
///
/// Returns an error in offline mode, or if the releases cannot be read.
pub fn latest(
    branch: &str,
    status: &str,
    number: &str
) -> Result<(String, bool)> {
    if crate::offline::is_offline() {
        return Err(anyhow!(
            "Cannot look for a newer Zoi: Zoi is in offline mode."
        ));
    }
    let tag = get_latest_tag(releases_of(branch))?;
    let release = zfvm::symbolic::parse_long(&tag)
        .map_err(|e| anyhow!("Malformed release tag '{tag}': {e}"))?;
    let latest =
        zfvm_to_semver(&release.core().to_string(), release.status().as_str())?;
    let newer = Version::parse(&latest)?
        > Version::parse(&zfvm_to_semver(number, status)?)?;
    Ok((latest, newer))
}

/// Downloads a file from a URL to a local path with a progress bar.
fn download_file(url: &str, path: &Path) -> Result<()> {
    let mut response = reqwest::blocking::get(url)?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "Failed to download file: HTTP {}",
            response.status()
        ));
    }

    let total_size = response.content_length().unwrap_or(0);
    let pb = ProgressBar::new(total_size);
    pb.set_style(
        ProgressStyle::default_bar()
            .template(
                "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] \
                 {bytes}/{total_bytes} ({bytes_per_sec})"
            )?
            .progress_chars("#>- ")
    );

    let mut dest = File::create(path)?;
    let mut buffer = [0; 8192];

    loop {
        let bytes_read = response.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        dest.write_all(
            buffer
                .get(..bytes_read)
                .ok_or_else(|| anyhow!("Buffer overflow during write"))?
        )?;
        pb.inc(bytes_read as u64);
    }

    pb.finish_with_message("Download complete.");
    Ok(())
}

/// Extracts a zip or zstd-compressed tar archive to a target directory.
fn extract_archive(archive_path: &Path, target_dir: &Path) -> Result<()> {
    println!("Extracting binary...");
    let file = File::open(archive_path)?;

    if archive_path.extension().and_then(|s| s.to_str()) == Some("zip") {
        let mut archive = ZipArchive::new(file)?;
        archive.extract(target_dir)?;
    } else {
        let tar = ZstdDecoder::new(file)?;
        let mut archive = Archive::new(tar);
        archive.unpack(target_dir)?;
    }
    Ok(())
}

/// Looks up the expected SHA-512 for `filename` in a `sha512sum`-style
/// listing.
///
/// Lines are `<hex>  <name>`, where the name may carry a `./` prefix (the
/// release script runs `sha512sum` through `find .`) or a `*` binary-mode
/// marker. The name must match exactly: a substring match would let the entry
/// for one asset satisfy the lookup for another whose name contains it.
fn expected_checksum(
    checksums_content: &str,
    filename: &str
) -> Option<String> {
    checksums_content.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let name = fields.next()?;
        let name = name.trim_start_matches('*');
        let name = name.strip_prefix("./").unwrap_or(name);
        (name == filename).then(|| hash.to_ascii_lowercase())
    })
}

/// Checks that `checksums_content` is the list of the release `tag`.
///
/// A signature only says who made a list, not for which release: whoever
/// serves the files could answer with those of an older one. Every list names
/// the source archive of its release, which has the tag in its name.
///
/// # Errors
///
/// Returns an error if the list does not name that archive.
fn check_release(checksums_content: &str, tag: &str) -> Result<()> {
    let source_archive = format!("Zoi-{tag}.tar.gz");
    if expected_checksum(checksums_content, &source_archive).is_none() {
        return Err(anyhow!(
            "{SUMS} is not the list of {tag}: it does not name \
             {source_archive}. Nothing was changed."
        ));
    }
    Ok(())
}

/// Returns the lowercase hex SHA-512 of `data`.
fn sha512_hex(data: &[u8]) -> String {
    hex::encode(Sha512::digest(data))
}

/// Name of the `SHA512SUMS` entry carrying the SHA-512 of the raw `zoi`
/// binary for a platform.
///
/// The published archives are not reproducible from the binary alone (tar and
/// zip headers carry timestamps and ownership), so a binary rebuilt from a
/// delta patch can only be verified against a checksum of the binary itself.
fn binary_checksum_name(os: &str, arch: &str) -> String {
    format!("zoi-{os}-{arch}.bin")
}

/// Verifies the SHA-512 checksum of a file against expected content.
fn verify_checksum(
    file_path: &Path,
    checksums_content: &str,
    filename: &str
) -> Result<()> {
    println!("Verifying checksum for {filename}...");
    let expected_hash = expected_checksum(checksums_content, filename)
        .ok_or(anyhow!("Checksum not found for {filename}."))?;

    let mut file = File::open(file_path)?;
    let mut hasher = Sha512::new();
    let mut buffer = [0; 8192];
    loop {
        let bytes_read = io::Read::read(&mut file, &mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(
            buffer
                .get(..bytes_read)
                .ok_or_else(|| anyhow!("Buffer overflow during hash update"))?
        );
    }
    let actual_hash = hex::encode(hasher.finalize());

    if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
        return Err(anyhow!(
            "Checksum mismatch for {filename}! The file may be corrupt."
        ));
    }
    println!("Checksum verified successfully for {}.", filename.green());
    Ok(())
}

/// Returns the current platform's OS and architecture labels used in release
/// filenames.
fn get_platform_info() -> Result<(&'static str, &'static str)> {
    let os = match env::consts::OS {
        "linux" => "linux",
        "macos" | "darwin" => "macos",
        "windows" => "windows",
        _ => return Err(anyhow!("Unsupported OS: {}", env::consts::OS))
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => {
            return Err(anyhow!(
                "Unsupported architecture: {}",
                env::consts::ARCH
            ));
        }
    };
    Ok((os, arch))
}

/// Verifies the release's `SHA512SUMS` against Zoi's built-in release keys.
///
/// The post-quantum signature (`SHA512SUMS.sig.pq`) is tried first. If it
/// is missing or does not verify, the classical one (`SHA512SUMS.asc`) is
/// checked instead, unless the policy requires post-quantum signatures
/// (`require_post_quantum`), in which case the upgrade stops.
fn verify_checksums_signature(base_url: &str, checksums: &[u8]) -> Result<()> {
    let require_pq = crate::pgp::post_quantum_required()?;
    match verify_release_signature(
        base_url,
        checksums,
        &format!("{SUMS}.sig.pq"),
        RELEASE_PQ_KEY,
        true
    ) {
        Ok(()) => {
            println!(
                "{} {SUMS} signature verified (post-quantum, {})",
                "::".bold().green(),
                RELEASE_PQ_KEY
            );
            return Ok(());
        }
        Err(e) if require_pq => {
            return Err(anyhow!(
                "The post-quantum signature of {SUMS} could not be verified, \
                 and post-quantum signatures are required: {e}"
            ));
        }
        Err(e) => println!(
            "{} Post-quantum signature not verified ({e}); checking the \
             classical signature.",
            "::".bold().yellow()
        )
    }
    verify_release_signature(
        base_url,
        checksums,
        &format!("{SUMS}.asc"),
        RELEASE_KEY,
        false
    )
    .map_err(|e| {
        anyhow!("The signature of {SUMS} could not be verified: {e}")
    })?;
    println!(
        "{} {SUMS} signature verified (classical, {})",
        "::".bold().green(),
        RELEASE_KEY
    );
    Ok(())
}

/// Downloads `<base_url>/<signature_name>` and verifies it over `data` with
/// the built-in key `key_name`.
fn verify_release_signature(
    base_url: &str,
    data: &[u8],
    signature_name: &str,
    key_name: &str,
    require_post_quantum: bool
) -> Result<()> {
    let url = format!("{base_url}/{signature_name}");
    let signature = reqwest::blocking::get(&url)?
        .error_for_status()
        .map_err(|e| anyhow!("could not download {signature_name}: {e}"))?
        .bytes()?;
    let cert = crate::pgp::builtin_cert(key_name)?;
    crate::pgp::verify_signature_bytes_with_policy(
        data,
        &signature,
        vec![cert],
        require_post_quantum
    )
}

/// Performs a full upgrade by downloading the entire binary archive.
fn fallback_full_upgrade(
    base_url: &str,
    checksums_content: &str,
    os: &str,
    arch: &str
) -> Result<(PathBuf, tempfile::TempDir)> {
    let archive_ext = if os == "windows" { "zip" } else { "tar.zst" };
    let archive_filename = format!("zoi-{os}-{arch}.{archive_ext}");
    let download_url = format!("{base_url}/{archive_filename}");
    let temp_dir = Builder::new().prefix("zoi-full-upgrade").tempdir()?;
    let temp_archive_path = temp_dir.path().join(&archive_filename);

    println!("Downloading Zoi from: {download_url}");
    download_file(&download_url, &temp_archive_path)?;
    verify_checksum(&temp_archive_path, checksums_content, &archive_filename)?;

    extract_archive(&temp_archive_path, temp_dir.path())?;

    let binary_filename = if os == "windows" { "zoi.exe" } else { "zoi" };
    let new_binary_path = temp_dir.path().join(binary_filename);
    if !new_binary_path.exists() {
        return Err(anyhow!(
            "Could not find executable in the extracted archive."
        ));
    }
    Ok((new_binary_path, temp_dir))
}

/// Attempts a delta upgrade by downloading a bsdiff patch.
fn try_delta_upgrade(
    base_url: &str,
    checksums_content: &str,
    os: &str,
    arch: &str,
    current_version: &str,
    latest_version: &str
) -> Result<(PathBuf, tempfile::TempDir)> {
    let archive_basename = format!("zoi-{os}-{arch}");
    let bsdiff_filename = format!(
        "{archive_basename}.from-v{current_version}-to-v{latest_version}.\
         bsdiff"
    );
    let download_url = format!("{base_url}/{bsdiff_filename}");

    if expected_checksum(checksums_content, &bsdiff_filename).is_none() {
        return Err(anyhow!(
            "Delta patch not available for this upgrade path."
        ));
    }

    // The patch is verified on download, but applying it to a local binary
    // that differs from the one it was generated against produces an
    // arbitrary result. Without a published checksum for the target binary
    // there is no way to tell, so the delta path is only taken when one
    // exists. Checked before downloading so a missing entry costs nothing.
    let binary_entry = binary_checksum_name(os, arch);
    let expected_binary_hash =
        expected_checksum(checksums_content, &binary_entry).ok_or_else(
            || {
                anyhow!(
                    "No checksum published for the upgraded binary \
                     ({binary_entry}); cannot verify a delta upgrade."
                )
            }
        )?;

    let temp_dir = Builder::new().prefix("zoi-delta-upgrade").tempdir()?;
    let temp_patch_path = temp_dir.path().join(&bsdiff_filename);

    println!("{} Downloading delta patch...", "::".bold().blue());
    download_file(&download_url, &temp_patch_path)?;
    verify_checksum(&temp_patch_path, checksums_content, &bsdiff_filename)?;

    println!("{} Applying delta patch...", "::".bold().blue());
    let current_exe_path = env::current_exe()?;
    let mut old_binary = Vec::new();
    File::open(&current_exe_path)?.read_to_end(&mut old_binary)?;

    let mut patch_data = Vec::new();
    File::open(&temp_patch_path)?.read_to_end(&mut patch_data)?;

    let raw_patch = if patch_data.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        let mut decoder = ZstdDecoder::new(std::io::Cursor::new(&patch_data))?;
        let mut buf = Vec::new();
        decoder.read_to_end(&mut buf)?;
        buf
    } else {
        patch_data
    };

    let mut new_binary = Vec::new();
    zbsdiff::Bspatch::new(&raw_patch)?
        .apply(&old_binary, std::io::Cursor::new(&mut new_binary))?;

    let actual_binary_hash = sha512_hex(&new_binary);
    if !actual_binary_hash.eq_ignore_ascii_case(&expected_binary_hash) {
        return Err(anyhow!(
            "The patched binary does not match the published checksum \
             ({binary_entry}); the local binary probably differs from the one \
             the patch was built against."
        ));
    }
    println!(
        "Checksum verified successfully for {}.",
        "patched binary".green()
    );

    let binary_filename = if os == "windows" { "zoi.exe" } else { "zoi" };
    let new_binary_path = temp_dir.path().join(binary_filename);
    std::fs::write(&new_binary_path, &new_binary)?;

    Ok((new_binary_path, temp_dir))
}

/// Runs the upgrade process for Zoi.
///
/// # Errors
///
/// Returns an error if:
/// - Zoi is in offline mode.
/// - The GitLab API cannot be reached.
/// - The download fails or the checksum is invalid.
/// - The signed checksums are those of another release.
/// - The binary replacement fails.
pub fn run(
    branch: &str,
    status: &str,
    number: &str,
    force: bool,
    tag: Option<String>,
    custom_branch: Option<String>
) -> Result<()> {
    if crate::offline::is_offline() {
        return Err(anyhow!("Cannot upgrade Zoi: Zoi is in offline mode."));
    }
    let pkg_manager = package_manager(&env::current_exe()?);

    if let Some(pm) = pkg_manager {
        if !force {
            eprintln!(
                "{}{}{}",
                "Warning: ".yellow().bold(),
                "It looks like Zoi was installed via ".yellow(),
                pm.yellow().bold()
            );
            eprintln!(
                "{}",
                "Using 'zoi upgrade' may conflict with your package manager."
                    .yellow()
            );
            let upgrade_command = manager_command(pm)
                .unwrap_or("your package manager's upgrade command");
            eprintln!(
                "It is recommended to use '{}' to upgrade Zoi.",
                upgrade_command.cyan()
            );
            eprintln!(
                "To override this check and proceed anyway, run with the '{}' \
                 flag.",
                "--force".cyan()
            );
            return Err(anyhow!("managed_by_package_manager"));
        }

        println!(
            "{}{}",
            "Warning: ".yellow().bold(),
            "Forcing self-upgrade on a package-manager-controlled \
             installation."
                .yellow()
        );
    }

    // - The branch is deliberately excluded from both projections. Cargo
    // - versions carry a branch suffix (`1.29.0-dev`) while ZFVM keeps branch
    // - and status orthogonal, so the comparison runs on status and number
    // - only. This matches the naming in `scripts/archive.sh`.
    let current_version = zfvm_to_semver(number, status)?;

    let asked_for_tag = tag.is_some();
    let latest_tag = if let Some(tag_name) = tag {
        println!("Upgrading to specified tag: {}", tag_name.green());
        tag_name
    } else {
        // - A custom `--branch` value must be a real ZFVM branch identifier,
        // - otherwise the tag lookup silently finds nothing.
        let branch_prefix = if let Some(b) = custom_branch {
            let canonical = BRANCH_NAMES
                .iter()
                .find(|known| known.eq_ignore_ascii_case(b.trim()))
                .ok_or_else(|| {
                    anyhow!(
                        "Unknown branch '{}'. Expected one of: {}",
                        b,
                        BRANCH_NAMES.join(", ")
                    )
                })?;
            println!(
                "Upgrading to latest release from branch: {}",
                canonical.green()
            );
            format!("{canonical}-")
        } else {
            releases_of(branch).to_string()
        };
        println!("Fetching latest release information from GitLab...");
        let latest_tag = get_latest_tag(&branch_prefix)?;
        println!(
            "Found latest tag for branch prefix '{branch_prefix}': {}",
            latest_tag.green()
        );
        latest_tag
    };

    // - Parse through the `zfvm` crate rather than splitting on `-`. A
    // - positional split of `Prod-Pre-Alpha-0.1.0` yields status `pre` and
    // - core `Alpha`, neither of which is a valid ZFVM value.
    let latest = zfvm::symbolic::parse_long(&latest_tag)
        .map_err(|e| anyhow!("Malformed release tag '{latest_tag}': {e}"))?;
    let latest_version_str =
        zfvm_to_semver(&latest.core().to_string(), latest.status().as_str())?;

    let latest_version = Version::parse(&latest_version_str)?;
    let running_version = Version::parse(&current_version)?;
    if !force && asked_for_tag && latest_version < running_version {
        return Err(anyhow!(
            "{latest_tag} is older than the running version \
             ({current_version}). Use --force to install it anyway."
        ));
    }
    if !force && latest_version <= running_version {
        println!(
            "
{}",
            "You are already on the latest version!".green()
        );
        return Err(anyhow!("already_on_latest"));
    }

    let (os, arch) = get_platform_info()?;

    let base_url = format!(
        "https://gitlab.com/{GITLAB_PROJECT_PATH}/-/releases/{latest_tag}/downloads"
    );
    let sums_url = format!("{base_url}/{SUMS}");

    println!("Downloading archive and checksums from: {sums_url}");
    // - An error page must never be parsed as a checksum list: a 404 body
    // - would simply fail to match, but failing loudly is clearer.
    let sums_bytes = reqwest::blocking::get(&sums_url)?
        .error_for_status()
        .map_err(|e| anyhow!("Failed to download {SUMS}: {e}"))?
        .bytes()?;
    // - Every hash below comes from this file, so its signature is what
    // - makes the upgrade trustworthy beyond HTTPS.
    verify_checksums_signature(&base_url, &sums_bytes)?;
    let sums_content = String::from_utf8(sums_bytes.to_vec())
        .map_err(|_| anyhow!("{SUMS} is not valid UTF-8"))?;
    check_release(&sums_content, &latest_tag)?;

    let (new_binary_path, _temp_dir_guard) = if force {
        fallback_full_upgrade(&base_url, &sums_content, os, arch)?
    } else {
        match try_delta_upgrade(
            &base_url,
            &sums_content,
            os,
            arch,
            &current_version,
            &latest_version_str
        ) {
            Ok(res) => res,
            Err(e) => {
                println!(
                    "Delta upgrade failed: {e}. Falling back to full upgrade."
                );
                fallback_full_upgrade(&base_url, &sums_content, os, arch)?
            }
        }
    };

    println!("Replacing current executable...");
    // Asked before: afterwards it can name the old file.
    let program = env::current_exe()?;
    self_replace::self_replace(&new_binary_path)?;
    crate::utils::refresh_shims(&program);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        binary_checksum_name, check_release, expected_checksum,
        manager_command, package_manager, sha512_hex, zfvm_to_semver
    };

    #[test]
    fn checksum_lookup_matches_names_exactly() {
        let listing = "\
aaa  ./zoi-linux-amd64.tar.zst
bbb  ./zoi-mini-linux-amd64.tar.zst
CCC  *zoi-linux-amd64.bin
ddd  zoid-linux-amd64.tar.zst
";
        assert_eq!(
            expected_checksum(listing, "zoi-linux-amd64.tar.zst").as_deref(),
            Some("aaa")
        );
        assert_eq!(
            expected_checksum(listing, "zoi-linux-amd64.bin").as_deref(),
            Some("ccc")
        );
        assert_eq!(
            expected_checksum(listing, "zoid-linux-amd64.tar.zst").as_deref(),
            Some("ddd")
        );
        // A substring of a listed name must not match.
        assert!(expected_checksum(listing, "linux-amd64.tar.zst").is_none());
        assert!(expected_checksum(listing, "zoi-linux-amd64").is_none());
    }

    #[test]
    fn a_binary_of_a_package_manager_is_known_by_its_place() {
        let manager = |path: &str| package_manager(Path::new(path));
        assert_eq!(manager("/usr/local/bin/zoi"), None);
        assert_eq!(manager("/usr/bin/zoi"), Some("a system package manager"));
        let brewed = manager("/opt/homebrew/Cellar/zoi/1.40.0/bin/zoi");
        assert_eq!(brewed, Some("Homebrew"));
        assert_eq!(manager_command("Homebrew"), Some("brew upgrade zoi"));
        assert_eq!(manager_command("a system package manager"), None);
    }

    #[test]
    fn a_list_belongs_to_the_release_it_names() {
        let listing = "\
aaa  ./zoi-linux-amd64.tar.zst
bbb  Zoi-Prod-Release-1.39.0.tar.gz
";
        check_release(listing, "Prod-Release-1.39.0").expect("its own");
        for other in ["Prod-Release-1.40.0", "Prod-Release-1.39"] {
            assert!(check_release(listing, other).is_err(), "{other}");
        }
    }

    #[test]
    fn binary_checksum_entry_is_per_platform() {
        assert_eq!(
            binary_checksum_name("linux", "amd64"),
            "zoi-linux-amd64.bin"
        );
        assert_eq!(
            binary_checksum_name("windows", "arm64"),
            "zoi-windows-arm64.bin"
        );
    }

    #[test]
    fn sha512_hex_is_lowercase_hex() {
        let digest = sha512_hex(b"");
        assert_eq!(digest.len(), 128);
        assert!(digest.starts_with("cf83e1357eefb8bdf1542850d66d8007"));
    }

    /// Projects a version the way `archive.sh` names its bsdiff patches.
    fn project(number: &str, status: &str) -> String {
        zfvm_to_semver(number, status).expect("fixture must project")
    }

    // ZFVM statuses are case-sensitive, so only the exact spelling `Release`
    // projects to a bare version.
    #[test]
    fn release_status_projects_to_a_bare_version() {
        assert_eq!(project("1.29.0", "Release"), "1.29.0");
    }

    // `stable` is not a ZFVM status. It predates the vocabulary and is
    // accepted case-insensitively so those tags keep resolving.
    #[test]
    fn legacy_stable_status_projects_to_a_bare_version() {
        assert_eq!(project("1.29.0", "stable"), "1.29.0");
        assert_eq!(project("1.29.0", "Stable"), "1.29.0");
        assert_eq!(project("1.29.0", "STABLE"), "1.29.0");
    }

    // Every other status becomes a numeric pre-release ordinal, matching the
    // `zfvm` crate and `archive.sh`. A readable label would sort wrongly
    // against the others.
    #[test]
    fn other_statuses_project_to_ordinals() {
        assert_eq!(project("0.1.0", "Pre-Alpha"), "0.1.0-0");
        assert_eq!(project("1.29.0", "Alpha"), "1.29.0-1");
        assert_eq!(project("1.29.0", "Beta"), "1.29.0-2");
        assert_eq!(project("1.29.0", "RC"), "1.29.0-3");
    }

    // Every status must survive the projection and still parse as SemVer,
    // which is what the upgrade comparison and the bsdiff naming rely on.
    #[test]
    fn every_status_projects_to_parseable_semver() {
        for status in ["Pre-Alpha", "Alpha", "Beta", "RC", "Release"] {
            let number = if status == "Release" {
                "1.29.0"
            } else {
                "0.1.0"
            };
            let projected = project(number, status);
            assert!(
                semver::Version::parse(&projected).is_ok(),
                "{status} projected to unparseable {projected}"
            );
        }
    }

    #[test]
    fn rejects_unknown_status() {
        assert!(zfvm_to_semver("1.29.0", "nightly").is_err());
        assert!(zfvm_to_semver("1.29.0", "Prealpha").is_err());
        // Case-sensitive: only the exact ZFVM spelling is accepted.
        assert!(zfvm_to_semver("1.29.0", "release").is_err());
        assert!(zfvm_to_semver("1.29.0", "beta").is_err());
    }

    #[test]
    fn rejects_malformed_version_number() {
        assert!(zfvm_to_semver("1.29", "Release").is_err());
        assert!(zfvm_to_semver("1.29.0-rc.1", "Release").is_err());
        assert!(zfvm_to_semver("", "Release").is_err());
    }
}
