use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use tar::Archive;
use tempfile::Builder;
use walkdir::WalkDir;
use zoi_core::hash::calculate_file_hash;
use zoi_core::types;
use zoi_core::utils::{self, copy_dir_all};
use zoi_db as db;
use zoi_resolver::local;
use zstd::stream::read::Decoder as ZstdDecoder;

/// Returns the root directory where binary shims should be created for a given
/// scope.
fn get_bin_root(scope: types::Scope) -> Result<PathBuf> {
    match scope {
        types::Scope::User => zoi_core::utils::get_user_bin_dir(),
        types::Scope::System => Ok(zoi_core::utils::get_system_bin_dir()),
        types::Scope::Project => {
            let current_dir = std::env::current_dir()?;
            Ok(current_dir.join(".zoi").join("pkgs").join("bin"))
        }
    }
}

/// Creates a symlink for a shell completion file, removing any existing file or
/// link at the destination.
fn create_completion_symlink(source: &Path, link: &Path) -> Result<()> {
    if link.exists() || link.is_symlink() {
        fs::remove_file(link)?;
    }
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, link)
            .map_err(|e| anyhow!("Failed to create completion symlink: {e}"))?;
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(source, link).map_err(|e| {
            anyhow!("Failed to create completion symlink: {}", e)
        })?;
    }
    Ok(())
}

/// Whether `link` may be (re)placed by a completion link of the package
/// stored in `package_dir` without asking: nothing is there, or a link into
/// that package's own store (an earlier version or a reinstall).
fn completion_link_is_ours(link: &Path, package_dir: &Path) -> bool {
    match fs::read_link(link) {
        Ok(target) => target.starts_with(package_dir),
        Err(_) => fs::symlink_metadata(link).is_err()
    }
}

/// Links the shell completions a package staged in its store
/// (`<version>/shell/<shell>/<file>`, from `zshell()`) straight into the
/// directories the shells read (see `utils::get_completions_dir`), keeping
/// the package's file names, and records each link in `installed_files` so
/// uninstall removes it and other packages see it as owned.
///
/// Only the files this install recorded (`${pkgstore}/shell/...`) are
/// linked: the version directory of a split package holds every installed
/// sub-package's completions. A file that is in the way and is not one of
/// this package's links is a conflict: it is replaced only when confirmed
/// (`yes`), otherwise that completion is skipped with a warning.
fn link_completions(
    version_dir: &Path,
    scope: types::Scope,
    yes: bool,
    pb: Option<&indicatif::ProgressBar>,
    installed_files: &mut Vec<String>
) -> Result<()> {
    let shell_dir = version_dir.join("shell");
    let Ok(shells) = fs::read_dir(&shell_dir) else {
        return Ok(());
    };
    let own: HashSet<String> = installed_files
        .iter()
        .filter_map(|f| f.strip_prefix("${pkgstore}/shell/"))
        .map(str::to_string)
        .collect();
    let package_dir = version_dir.parent().unwrap_or(version_dir);
    let db_conn = db::open_connection("local").ok();
    let mut sorted: Vec<_> = shells.flatten().collect();
    sorted.sort_by_key(fs::DirEntry::file_name);
    for shell_entry in sorted {
        if !shell_entry.file_type()?.is_dir() {
            continue;
        }
        let shell_name = shell_entry.file_name().to_string_lossy().to_string();
        let completions_root = utils::get_completions_dir(scope, &shell_name)?;
        let mut files: Vec<_> = fs::read_dir(shell_entry.path())
            .map_err(|e| {
                anyhow!("Failed to read shell/{shell_name}/ directory: {e}")
            })?
            .flatten()
            .collect();
        files.sort_by_key(fs::DirEntry::file_name);
        for file_entry in files {
            if !file_entry.file_type()?.is_file() {
                continue;
            }
            let filename = file_entry.file_name().to_string_lossy().to_string();
            if !own.contains(&format!("{shell_name}/{filename}")) {
                continue;
            }
            utils::validate_path_component(&filename)?;
            let link_path = completions_root.join(&filename);
            let tracked = utils::tracked_path(&link_path, scope);
            if !completion_link_is_ours(&link_path, package_dir) {
                let owners = db_conn
                    .as_ref()
                    .and_then(|c| db::get_other_owners(c, &tracked, None).ok())
                    .unwrap_or_default();
                let held_by = if owners.is_empty() {
                    String::from("an existing file")
                } else {
                    owners.join(", ")
                };
                let replace = || {
                    println!(
                        "{} {shell_name} completion {} is already provided by \
                         {held_by}.",
                        "Conflict:".red().bold(),
                        link_path.display()
                    );
                    utils::ask_for_confirmation(
                        "Replace it with this package's completion?",
                        yes
                    )
                };
                let replace = match pb {
                    Some(p) => p.suspend(replace),
                    None => replace()
                };
                if !replace {
                    eprintln!(
                        "Warning: not linking {shell_name} completion \
                         {filename}: {} is in the way.",
                        link_path.display()
                    );
                    continue;
                }
            }
            create_completion_symlink(&file_entry.path(), &link_path)?;
            if !installed_files.contains(&tracked) {
                installed_files.push(tracked);
            }
            if pb.is_none() {
                println!(
                    "Linked {} completion: {}",
                    shell_name.green(),
                    filename.cyan()
                );
            }
        }
    }
    Ok(())
}

/// A destination path that an incoming file would overwrite, and who, if
/// anyone, already claims it.
struct FileConflict {
    /// The absolute path the incoming file would be written to.
    path: PathBuf,
    /// The packages that already record this path in `package_files`.
    ///
    /// Empty means the path exists on disk but no installed package claims
    /// it, which is a stray file rather than a package overlap.
    owners: Vec<String>
}

/// Identifies the package being installed, so that the ownership lookup can
/// exclude its own earlier claims.
///
/// A reinstall legitimately rewrites files the package already owns, and those
/// must not be reported as conflicts against another package. Without the
/// identity, every package would appear to conflict with itself.
struct InstallingPackage<'a> {
    /// Package name as recorded in the `packages` table.
    name: &'a str,
    /// Sub-package name for a split package, `None` otherwise.
    sub_package: Option<&'a str>,
    /// Repository tier the package was installed from.
    repo: &'a str,
    /// Registry handle the package belongs to.
    registry: &'a str,
    /// Scope the package is being installed into.
    scope: types::Scope
}

/// An incoming file destination, in both the placeholder form recorded in
/// manifests and the `package_files` index (e.g. `${usrroot}/usr/bin/zoi`)
/// and the absolute path it expands to.
#[derive(Clone)]
struct IncomingFile {
    /// Placeholder form, as recorded in `installed_files`.
    tracked: String,
    /// Absolute filesystem path the file is written to.
    path: PathBuf
}

/// The owner and group an archive records for an entry, when they apply.
///
/// They apply to system-scope installs only: a user or project install
/// belongs to whoever installs it. Archives record an owner only for
/// `zchown` and `--fakeroot` builds (older archives built without
/// `--fakeroot` recorded the builder's account for every file).
fn recorded_owner<'a>(
    owner: Option<&'a str>,
    group: Option<&'a str>,
    scope: types::Scope
) -> (Option<&'a str>, Option<&'a str>) {
    if scope == types::Scope::System {
        (owner, group)
    } else {
        (None, None)
    }
}

/// The mode an archive's recorded `mode` is installed with.
///
/// System-scope installs keep setuid, setgid and sticky bits: a distribution
/// needs setuid `passwd`, `su` and `mount` and a sticky `/tmp`, and a
/// system-scope package already installs root-owned files and runs hooks as
/// root, so the bits grant nothing new. User-scope installs drop setuid and
/// setgid but keep the sticky bit, which only restricts who may delete
/// entries: a `1777` directory stays `1777`. Whatever the scope, nothing is
/// left writable by others without the sticky bit.
fn installed_mode(mode: u32, scope: types::Scope) -> u32 {
    let mode = if scope == types::Scope::System {
        mode & 0o7777
    } else {
        mode & 0o1777
    };
    if mode & 0o1000 == 0 {
        mode & !0o002
    } else {
        mode
    }
}

/// Returns where `path` really lands: its directory with every symlink
/// resolved (as far as it exists), plus its own file name.
///
/// Only the directory is resolved. The entry itself may legitimately be a
/// symlink, and resolving it would make `libfoo.so -> libfoo.so.1` look like
/// the same path as `libfoo.so.1`.
pub(crate) fn real_location(path: &Path) -> PathBuf {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let mut existing = parent;
    let mut missing = Vec::new();
    loop {
        if let Ok(resolved) = fs::canonicalize(existing) {
            let mut out = resolved;
            for part in missing.iter().rev() {
                out.push(part);
            }
            out.push(name);
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(up), Some(part)) => {
                missing.push(part.to_os_string());
                existing = up;
            }
            _ => return path.to_path_buf()
        }
    }
}

/// The placeholder form of `file`'s real location, when a symlinked
/// directory makes it differ from `file.tracked` (for example
/// `${usrroot}/usr/sbin/vipw` really being `${usrroot}/usr/bin/vipw`).
fn real_tracked(file: &IncomingFile) -> Option<String> {
    let (root, rel) = file.tracked.split_once("}/")?;
    let base = file.path.to_string_lossy();
    let base = base.strip_suffix(rel)?.trim_end_matches('/');
    let real_base = fs::canonicalize(base).ok()?;
    let real_rel = real_location(&file.path)
        .strip_prefix(&real_base)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    (real_rel != rel).then(|| format!("{root}}}/{real_rel}"))
}

/// Refuses an install whose entries land on the same path.
///
/// A package that ships both `usr/lib/foo` and `lib64/foo`, on a system where
/// `/lib64` is a symlink to `usr/lib`, would otherwise write one over the
/// other. That is how glibc's `lib64/ld-linux-x86-64.so.2` symlink replaced
/// the dynamic loader it pointed at, and every program stopped working.
///
/// # Errors
///
/// Returns an error naming both entries when two of them collide.
fn check_alias_collisions(
    entries: &[IncomingFile],
    package: &str
) -> Result<()> {
    let mut seen: std::collections::HashMap<PathBuf, &str> =
        std::collections::HashMap::new();
    for entry in entries {
        let real = real_location(&entry.path);
        if let Some(first) = seen.insert(real.clone(), &entry.tracked)
            && first != entry.tracked
        {
            return Err(anyhow!(
                "Package '{package}' installs both '{first}' and '{}', which \
                 are the same path here ({}): a directory along the way is a \
                 symlink. Installing it would overwrite one with the other, \
                 so the package needs fixing.",
                entry.tracked,
                real.display()
            ));
        }
    }
    Ok(())
}

/// Lists the files under `source_dir` as they would land under `dest_dir`,
/// tracked under `placeholder_root` (`${usrroot}` or `${usrhome}`).
fn incoming_files_from_dir(
    source_dir: &Path,
    dest_dir: &Path,
    placeholder_root: &str
) -> Result<Vec<IncomingFile>> {
    let mut incoming = Vec::new();
    for entry in WalkDir::new(source_dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .skip(1)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let relative_path = entry.path().strip_prefix(source_dir)?;
        incoming.push(IncomingFile {
            tracked: format!(
                "{placeholder_root}/{}",
                relative_path.to_string_lossy().replace('\\', "/")
            ),
            path: dest_dir.join(relative_path)
        });
    }
    Ok(incoming)
}

/// Fails unless the caller may write `${usrroot}` files for `package`,
/// installed in `scope`.
///
/// Writing to the real system root needs administrator rights. With a
/// sysroot configured the files land in that tree instead, which the caller
/// may legitimately own, so the filesystem's own permission checks decide.
/// A user or project install that writes there is the package's doing
/// (running it as root would install into root's own scope), so that error
/// points to a system-wide install instead of sudo.
fn ensure_can_write_usrroot(package: &str, scope: types::Scope) -> Result<()> {
    if zoi_core::sysroot::get_sysroot().is_some() || utils::is_admin() {
        return Ok(());
    }
    if scope == types::Scope::System {
        return Err(anyhow!(
            "Administrator privileges required to install system-wide files. \
             Please run with sudo or as an administrator."
        ));
    }
    Err(anyhow!(
        "'{package}' installs files outside your home directory even in \
         {scope:?} scope, which needs administrator rights. Install it \
         system-wide instead: sudo zoi install --scope system {package}"
    ))
}

/// Checks incoming files against what already exists on disk, prompting the
/// user for confirmation if conflicts are found.
///
/// The check consults the global `package_files` index rather than only the
/// incoming package's own previous manifest. That distinction is what lets a
/// clobber be reported as a clobber: an unowned file is a stray the user may
/// reasonably want replaced, while a file another package owns is a conflict
/// between two packages that should not be resolved silently by whoever
/// installed last.
///
/// `owned_files` is the caller's existing footprint for this package. It is
/// still needed because the ownership index is only populated once a package
/// has been installed at least once, and it is also the only record for a
/// package installed before this index existed.
fn check_and_handle_file_conflicts(
    incoming: &[IncomingFile],
    owned_files: &HashSet<String>,
    package: Option<&InstallingPackage<'_>>,
    yes: bool,
    pb: Option<&indicatif::ProgressBar>
) -> Result<()> {
    let mut stray_files = Vec::new();
    let mut owned_by_others: Vec<FileConflict> = Vec::new();

    // `owned_files` holds placeholder-form paths such as
    // `${usrroot}/usr/bin/zoi` (older manifests may hold absolute ones).
    // Incoming files are compared both by their placeholder form and by
    // their absolute path against the expanded records, so either form of
    // a previous claim is recognized.
    let scope = package.map_or(types::Scope::User, |pkg| pkg.scope);
    let owned_expanded: HashSet<String> = owned_files
        .iter()
        .filter_map(|file| {
            utils::expand_placeholders(file, Path::new(""), scope).ok()
        })
        .collect();

    // Resolved once rather than per file: this runs for every incoming file,
    // and a system-scope package contributes thousands of them.
    //
    // Installed packages and their files are indexed in the `local`
    // database (keyed by the registry handle they came from), so that is
    // the one consulted here. A database that cannot be opened, or a package
    // with no row yet, both degrade to "no owners known" rather than failing
    // the install: losing the ownership index turns a cross-package clobber
    // back into the plain stray-file prompt, so the failure mode is a weaker
    // check and never a broken install.
    let (conn, current_pkg_id) = match package {
        Some(pkg) => match db::open_connection("local") {
            Ok(conn) => {
                let id = db::get_package_id_scoped(
                    &conn,
                    pkg.name,
                    pkg.sub_package,
                    pkg.repo,
                    pkg.registry,
                    Some(pkg.scope)
                )
                .ok();
                (Some(conn), id)
            }
            Err(_) => (None, None)
        },
        None => (None, None)
    };

    for file in incoming {
        if !file.path.exists() && !file.path.is_symlink() {
            continue;
        }

        let absolute = file.path.to_string_lossy().to_string();
        // The same file may be recorded under another path when a directory
        // on the way is a symlink (usr/sbin -> bin, lib64 -> usr/lib).
        let alias = real_tracked(file);
        let is_self_owned = owned_files.contains(&file.tracked)
            || owned_files.contains(&absolute)
            || owned_expanded.contains(&absolute)
            || alias.as_ref().is_some_and(|a| owned_files.contains(a));
        if is_self_owned {
            continue;
        }

        // `package_files` stores the placeholder form; legacy rows may hold
        // the absolute path, so that is consulted as a fallback.
        let owners = conn
            .as_ref()
            .map(|c| {
                let mut owners =
                    db::get_other_owners(c, &file.tracked, current_pkg_id)
                        .unwrap_or_default();
                if owners.is_empty() {
                    owners = db::get_other_owners(c, &absolute, current_pkg_id)
                        .unwrap_or_default();
                }
                if owners.is_empty()
                    && let Some(alias) = &alias
                {
                    owners = db::get_other_owners(c, alias, current_pkg_id)
                        .unwrap_or_default();
                }
                owners
            })
            .unwrap_or_default();

        if owners.is_empty() {
            stray_files.push(file.path.clone());
        } else {
            owned_by_others.push(FileConflict {
                path: file.path.clone(),
                owners
            });
        }
    }

    if stray_files.is_empty() && owned_by_others.is_empty() {
        return Ok(());
    }

    // The report and the question are printed with every progress bar
    // paused: installs run in parallel and their spinners would otherwise
    // redraw over both, leaving an invisible prompt waiting for an answer.
    let report_and_confirm = || -> Result<()> {
        if !stray_files.is_empty() {
            println!();
            println!("{}", "File Conflict Detected:".red().bold());
            println!(
                "The following files that this package wants to install \
                 already exist on your system:"
            );
            for file in &stray_files {
                println!("- {}", file.display());
            }
            println!();

            if !utils::ask_for_confirmation(
                "Do you want to overwrite these files and continue with the \
                 installation?",
                yes
            ) {
                return Err(anyhow!(
                    "Installation aborted by user due to file conflicts."
                ));
            }
        }

        if !owned_by_others.is_empty() {
            println!();
            println!("{}", "File Conflict With Another Package:".red().bold());
            println!(
                "The following files are owned by other installed packages. \
                 Installing this package would replace them, leaving the \
                 other package broken:"
            );
            for conflict in &owned_by_others {
                println!(
                    "- {} (owned by {})",
                    conflict.path.display(),
                    conflict.owners.join(", ")
                );
            }
            println!();

            if !utils::ask_for_confirmation(
                "Do you want to overwrite these files anyway? The packages \
                 listed above may stop working correctly.",
                yes
            ) {
                return Err(anyhow!(
                    "Installation aborted by user due to file conflicts with \
                     other packages."
                ));
            }
        }
        Ok(())
    };
    match pb {
        Some(pb) => pb.suspend(report_and_confirm),
        None => report_and_confirm()
    }
}

/// Removes a package's store directory when dropped if nothing is left in
/// it: an install that fails or is refused before its files are in place
/// must not leave an empty directory behind. A directory holding anything
/// (an install, another version) is never touched.
struct RemoveIfEmpty(PathBuf);

impl Drop for RemoveIfEmpty {
    fn drop(&mut self) {
        // `remove_dir` only removes an empty directory.
        let _ = fs::remove_dir(&self.0);
    }
}

/// Performs the low-level extraction and staging of a package archive.
///
/// Atomic Staging Pattern:
/// - The archive is unpacked into a temporary system `temp_dir`.
/// - Files are then moved into a `.tmp-install-` subdirectory within the target
///   store.
/// - Only after ALL files are staged and shims are verified does Zoi move the
///   staging folder to its final versioned path (`{version}/`).
///
/// This ensures that a crash, power loss, or network failure during extraction
/// never leaves a partially-installed or broken package in the Zoi store.
///
/// # Errors
///
/// Returns an error if:
/// - The archive file cannot be opened or read.
/// - The archive format is invalid.
/// - Extraction fails.
/// - Metadata parsing fails.
/// - Required permissions are missing.
/// - Filesystem operations (copying, directory creation) fail.
pub fn run(
    package_file: &Path,
    scope_override: Option<types::Scope>,
    registry_handle: &str,
    version_override: Option<&str>,
    yes: bool,
    sub_packages: Option<Vec<String>>,
    link_bins: bool,
    pb: Option<&indicatif::ProgressBar>
) -> Result<(Vec<String>, BTreeMap<String, String>)> {
    let scope = scope_override.unwrap_or(types::Scope::User);
    // The sub-packages whose install manifests this run produces: the
    // installer records one manifest per requested sub-package, or the main
    // manifest when none was requested.
    let own_subs: Vec<Option<String>> = match &sub_packages {
        Some(subs) => subs
            .iter()
            .map(|s| (!s.is_empty()).then(|| s.clone()))
            .collect(),
        None => vec![None]
    };

    // Handle meta-packages with no archive
    if package_file.as_os_str().is_empty() {
        if pb.is_none() {
            println!("Initializing meta-package...");
        }
        return Ok((Vec::new(), BTreeMap::new()));
    }

    if pb.is_none() {
        println!(
            "Installing from package archive: {}",
            package_file.display()
        );
    }

    let file_metadata = fs::metadata(package_file)
        .map_err(|e| anyhow!("Failed to get archive metadata: {e}"))?;
    let file_size = file_metadata.len();

    if pb.is_none() {
        println!("Archive size: {}", zoi_core::utils::format_bytes(file_size));
    }

    let mut file = File::open(package_file)
        .map_err(|e| anyhow!("Failed to open package archive: {e}"))?;

    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_ok() && magic != [0x28, 0xB5, 0x2F, 0xFD]
    {
        return Err(anyhow!(
            "Invalid archive format: expected zstd magic number 28 B5 2F FD, \
             but found {magic:02X?}. This file is likely not a valid .zst \
             archive."
        ));
    }

    file.rewind()
        .map_err(|e| anyhow!("Failed to rewind archive file: {e}"))?;

    let decoder = ZstdDecoder::new(file)
        .map_err(|e| anyhow!("Failed to initialize zstd decoder: {e}"))?;
    let mut archive = Archive::new(decoder);

    #[cfg(target_os = "linux")]
    archive.set_unpack_xattrs(true);

    let temp_dir = Builder::new().prefix("zoi-install-").tempdir()?;
    let unpack_path = temp_dir.path().to_path_buf();

    // Later entries must never replace earlier ones. Built archives never
    // repeat a path, and allowing it would let an archive show one
    // `manifest.json` or `.pkg.lua` to the signature verifier and install
    // another (directly, or through a directory symlink).
    archive.set_overwrite(false);
    let mut trust_scan = crate::archive_trust::TrustScan::default();

    for entry_res in archive
        .entries()
        .map_err(|e| anyhow!("Failed to read archive entries: {e}"))?
    {
        let mut entry = entry_res.map_err(|e| {
            anyhow!(
                "Failed to process archive entry: {e}. The archive may be \
                 truncated or corrupted."
            )
        })?;
        let path = entry
            .path()
            .map_err(|e| anyhow!("Failed to get entry path: {e}"))?
            .to_path_buf();
        let is_regular_file = entry.header().entry_type().is_file();
        let trust_entry = crate::archive_trust::classify_entry(&path);
        // Kept as a cause: tar's own message names the file but not why.
        entry.unpack_in(&unpack_path).map_err(|e| {
            anyhow::Error::new(e)
                .context(format!("Failed to unpack file '{}'", path.display()))
        })?;
        // Pool entries carry their installed mode, which can leave the owner
        // unable to read them (dbus-daemon-launch-helper is 4110). Root
        // reads them anyway; any other user, unpacking for a sysroot it
        // owns, could not copy them into place. The installed mode is applied
        // from the manifest, not taken from this copy.
        #[cfg(unix)]
        if is_regular_file {
            use std::os::unix::fs::PermissionsExt;
            let unpacked = unpack_path.join(&path);
            if let Ok(meta) = fs::symlink_metadata(&unpacked)
                && meta.is_file()
                && meta.permissions().mode() & 0o400 == 0
            {
                fs::set_permissions(
                    &unpacked,
                    fs::Permissions::from_mode(
                        (meta.permissions().mode() & 0o777) | 0o600
                    )
                )?;
            }
        }
        if let Some((kind, top_level)) = trust_entry {
            // Root trust entries are read back right after they are written.
            // With overwriting disabled nothing later in the stream can
            // replace them, so these are exactly the bytes the signature
            // verifier (which applies the same rules) saw.
            let data = match &top_level {
                Some(name) if is_regular_file => {
                    Some(fs::read(unpack_path.join(name))?)
                }
                _ => None
            };
            trust_scan.record(
                kind,
                top_level.as_deref(),
                is_regular_file,
                data
            )?;
        }
    }
    let trust = trust_scan.finish().map_err(|e| {
        anyhow!("Refusing to install '{}': {e}", package_file.display())
    })?;

    // The package definition is parsed (and so executed) before anything is
    // installed. When the manifest records its digest, which signed
    // manifests from current builds do, the definition must match it.
    let pkg_lua_path = if let Some((name, bytes)) = trust.single_pkg_lua()? {
        if let Some(manifest) = &trust.manifest {
            crate::archive_trust::check_pkg_lua_binding(manifest, Some(bytes))?;
        }
        unpack_path.join(name)
    } else {
        if let Some(manifest) = &trust.manifest {
            crate::archive_trust::check_pkg_lua_binding(manifest, None)?;
        }
        // Legacy archives may keep the definition below the root.
        let mut pkg_lua_path = None;
        for entry in WalkDir::new(temp_dir.path())
            .into_iter()
            .filter_map(std::result::Result::ok)
        {
            if entry.file_type().is_file()
                && entry.file_name().to_string_lossy().ends_with(".pkg.lua")
            {
                pkg_lua_path = Some(entry.path().to_path_buf());
                break;
            }
        }
        pkg_lua_path.ok_or_else(|| {
            anyhow!(
                "Could not find .pkg.lua file in archive '{}'",
                package_file.display()
            )
        })?
    };

    let platform = utils::get_platform()?;
    let mut metadata = zoi_lua::parser::parse_lua_package_for_platform(
        pkg_lua_path.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                pkg_lua_path.display()
            )
        })?,
        &platform,
        version_override,
        Some(scope),
        true
    )?;
    // The version being installed wins over the one the definition names:
    // an archive built with `--version-override` keeps its recipe as is.
    if let Some(version) = version_override {
        metadata.version = Some(version.to_string());
    }
    narrow_bins_to_subs(&mut metadata, &own_subs);

    // Only the root `manifest.json` recorded during extraction counts; a file
    // that merely ended up at that path some other way is ignored.
    if let Some(manifest) = &trust.manifest
        && let Ok(pooled_manifest) =
            serde_json::from_slice::<types::PooledZpaManifest>(manifest)
    {
        return extract_pooled_zpa(
            &pooled_manifest,
            &unpack_path,
            scope,
            &metadata,
            sub_packages,
            &own_subs,
            link_bins,
            pb,
            yes,
            registry_handle
        );
    }

    let version = metadata.version.as_ref().ok_or_else(|| {
        anyhow!(
            "Package '{}' is missing version field in its metadata.",
            metadata.name
        )
    })?;

    if pb.is_none() {
        println!(
            "Installing package: {} v{}",
            metadata.name.cyan(),
            version.yellow()
        );
    }

    let package_dir = local::get_package_dir(
        scope,
        registry_handle,
        &metadata.repo,
        &metadata.name
    )?;
    fs::create_dir_all(&package_dir)?;
    // Declared before the staging directory, so it is dropped after it.
    let _package_dir_guard = RemoveIfEmpty(package_dir.clone());

    let staging_dir = tempfile::Builder::new()
        .prefix(".tmp-install-")
        .tempdir_in(&package_dir)?;

    let mut installed_files: Vec<String> = Vec::new();
    // Each build gets its own directory: `[epoch_]version-revision`.
    let version_dir = package_dir.join(zoi_core::version::file_version(
        metadata.epoch,
        version,
        &metadata.revision
    ));

    let data_dir = temp_dir.path().join("data");
    if data_dir.exists() {
        let label = match own_subs.as_slice() {
            [Some(sub)] => format!("{}:{sub}", metadata.name),
            _ => metadata.name.clone()
        };
        if let Some(p) = pb {
            p.set_message(format!("Installing {}...", label.cyan()));
        } else {
            println!("Installing {}...", label.cyan());
        }

        let subs_to_install = if let Some(subs) = sub_packages {
            subs
        } else if let Some(subs) = &metadata.sub_packages {
            if let Some(main_subs) = &metadata.main_subs {
                main_subs.clone()
            } else {
                let mut all = vec![String::new()];
                all.extend(subs.clone());
                all
            }
        } else {
            vec![String::new()]
        };

        for sub in subs_to_install {
            let sub_data_dir = if sub.is_empty() {
                data_dir.clone()
            } else {
                utils::validate_path_component(&sub)?;
                if pb.is_none() {
                    println!("Installing sub-package: {}", sub.bold());
                }
                utils::safe_join(&data_dir, Path::new(&sub))?
            };

            if !sub_data_dir.exists() {
                if pb.is_none() {
                    eprintln!(
                        "Warning: sub-package '{sub}' not found in archive, \
                         skipping."
                    );
                }
                continue;
            }

            let mut owned_files = HashSet::new();
            let sub_opt = if sub.is_empty() {
                None
            } else {
                Some(sub.as_str())
            };
            if let Ok(Some(manifest)) = local::is_package_installed(
                &metadata.name,
                Some(&metadata.repo),
                sub_opt,
                scope
            ) {
                owned_files.extend(manifest.installed_files);
            }
            for replaced in replaced_manifests(&metadata, scope) {
                owned_files.extend(replaced.installed_files);
            }

            let pkgstore_src = sub_data_dir.join("pkgstore");
            if pkgstore_src.exists() {
                copy_dir_all(&pkgstore_src, staging_dir.path())?;
            }

            // The database row this install updates is keyed by the
            // requested sub-package, not by each sub-package unpacked here.
            let installing = InstallingPackage {
                name: &metadata.name,
                sub_package: own_subs.first().and_then(Option::as_deref),
                repo: &metadata.repo,
                registry: registry_handle,
                scope
            };

            let usrroot_src = sub_data_dir.join("usrroot");
            if usrroot_src.exists() {
                ensure_can_write_usrroot(&metadata.name, scope)?;
                let root_dest =
                    zoi_core::sysroot::apply_sysroot(PathBuf::from("/"));
                check_and_handle_file_conflicts(
                    &incoming_files_from_dir(
                        &usrroot_src,
                        &root_dest,
                        "${usrroot}"
                    )?,
                    &owned_files,
                    Some(&installing),
                    yes,
                    pb
                )?;
                copy_dir_all(&usrroot_src, &root_dest)?;
                for entry in WalkDir::new(&usrroot_src)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                {
                    // Symlinks are recreated by copy_dir_all and must be
                    // tracked too, otherwise they survive uninstall.
                    if entry.file_type().is_file()
                        || entry.file_type().is_symlink()
                    {
                        let rel_to_root =
                            entry.path().strip_prefix(&usrroot_src)?;
                        installed_files.push(format!(
                            "${{usrroot}}/{}",
                            rel_to_root.to_string_lossy().replace('\\', "/")
                        ));
                    }
                }
            }

            let usrhome_src = sub_data_dir.join("usrhome");
            if usrhome_src.exists() {
                let home_dest = zoi_core::utils::get_target_user_home()
                    .ok_or_else(|| anyhow!("Could not find home directory"))?;
                check_and_handle_file_conflicts(
                    &incoming_files_from_dir(
                        &usrhome_src,
                        &home_dest,
                        "${usrhome}"
                    )?,
                    &owned_files,
                    Some(&installing),
                    yes,
                    pb
                )?;
                copy_dir_all(&usrhome_src, &home_dest)?;
                for entry in WalkDir::new(&usrhome_src)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                {
                    // Track symlinks here as well so cleanup stays complete.
                    if entry.file_type().is_file()
                        || entry.file_type().is_symlink()
                    {
                        let rel_to_home =
                            entry.path().strip_prefix(&usrhome_src)?;
                        installed_files.push(format!(
                            "${{usrhome}}/{}",
                            rel_to_home.to_string_lossy().replace('\\', "/")
                        ));
                    }
                }
            }
        }
    }

    if let Some(p) = pb {
        p.set_position(60);
    }

    for entry in WalkDir::new(staging_dir.path())
        .into_iter()
        .filter_map(std::result::Result::ok)
    {
        // copy_dir_all preserves symlinks into the store, so they must be
        // recorded here as well.
        if entry.file_type().is_file() || entry.file_type().is_symlink() {
            let rel_path = entry.path().strip_prefix(staging_dir.path())?;
            installed_files.push(format!(
                "${{pkgstore}}/{}",
                rel_path.to_string_lossy().replace('\\', "/")
            ));
        }
    }

    let replaced = place_version_dir(
        staging_dir.path(),
        &version_dir,
        &own_subs,
        metadata
            .sub_packages
            .as_ref()
            .is_some_and(|s| !s.is_empty()),
        &store_backup_paths(&metadata)
    )?;
    finalize_or_restore(
        &version_dir,
        replaced,
        &metadata,
        scope,
        link_bins,
        yes,
        pb,
        &mut installed_files
    )?;

    if let Some(p) = pb {
        p.set_position(100);
    } else {
        println!("{} Installation complete.", "Success:".green());
    }
    Ok((installed_files, BTreeMap::new()))
}

/// Finalizes the installation by creating backups, linking binaries,
/// and installing shell completions and application bundles.
fn finalize_installation(
    version_dir: &Path,
    metadata: &types::Package,
    scope: types::Scope,
    link_bins: bool,
    yes: bool,
    pb: Option<&indicatif::ProgressBar>,
    installed_files: &mut Vec<String>
) -> Result<()> {
    // Keep pristine copies of the backup files for three-way merges on
    // upgrade, in the version directory (see `utils::backup_original_path`).
    if let Some(backup_files) = &metadata.backup {
        for backup_file_rel in backup_files {
            let expanded_path = utils::expand_placeholders(
                backup_file_rel,
                version_dir,
                scope
            )?;
            // Backup paths in package metadata are relative to the package
            // store (version dir), so resolve them against it here.
            let backup_src = if Path::new(&expanded_path).is_absolute() {
                PathBuf::from(expanded_path)
            } else {
                version_dir.join(expanded_path)
            };

            // Archives write the package's own version while extracting; the
            // file on disk may be one the administrator changed and kept, so
            // it is only copied when no pristine copy was written.
            let orig_path =
                utils::backup_original_path(version_dir, &backup_src);
            if backup_src.exists()
                && backup_src.is_file()
                && !orig_path.exists()
            {
                // A copy older versions of Zoi kept next to the file is left
                // for the upgrade's merge, which removes it once read.
                let copied = orig_path
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::copy(&backup_src, &orig_path));
                if let Err(e) = copied
                    && pb.is_none()
                {
                    eprintln!(
                        "Warning: failed to create .zoiorig for {}: {}",
                        backup_src.display(),
                        e
                    );
                }
            }
        }
    }

    if link_bins && let Some(bins) = &metadata.bins {
        let bin_root = get_bin_root(scope)?;
        fs::create_dir_all(&bin_root)?;

        let mut created_shims = Vec::new();
        let mut link_error: Option<String> = None;

        for bin_name in bins {
            let link_path = bin_root.join(bin_name);
            // System packages install their programs straight into the bin
            // directory (/usr/bin); a shim there would replace the program.
            if utils::shim_would_replace_a_file(&link_path) {
                continue;
            }
            let mut found_bin = false;
            for entry in WalkDir::new(version_dir)
                .into_iter()
                .filter_map(std::result::Result::ok)
            {
                if entry.file_name().to_string_lossy() == *bin_name
                    && utils::is_executable_file(entry.path())
                {
                    let zoi_exe = utils::shim_target()?;
                    if let Err(e) =
                        zoi_core::utils::symlink_file(&zoi_exe, &link_path)
                    {
                        link_error = Some(e.to_string());
                        break;
                    }
                    created_shims.push(link_path);

                    if pb.is_none() {
                        println!("Created shim for: {}", bin_name.green());
                    }
                    found_bin = true;
                    break;
                }
            }
            if link_error.is_some() {
                break;
            }
            if !found_bin && pb.is_none() {
                eprintln!(
                    "Warning: could not find binary '{}' to link.",
                    bin_name.yellow()
                );
            }
        }

        if let Some(e) = link_error {
            for shim in created_shims {
                let _ = fs::remove_file(shim);
            }
            return Err(anyhow!("Failed to create shims: {e}"));
        }
    }

    link_completions(version_dir, scope, yes, pb, installed_files)?;

    #[cfg(target_os = "macos")]
    {
        let applications_dir = match scope {
            types::Scope::System => PathBuf::from("/Applications"),
            types::Scope::User => {
                let home_dir = zoi_core::utils::get_target_user_home()
                    .ok_or_else(|| anyhow!("Could not find home directory."))?;
                home_dir.join("Applications")
            }
            types::Scope::Project => {
                std::env::current_dir()?.join("Applications")
            }
        };

        let mut app_bundles = Vec::new();
        for entry in WalkDir::new(version_dir)
            .max_depth(2)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.file_type().is_dir()
                && entry.file_name().to_string_lossy().ends_with(".app")
            {
                app_bundles.push(entry.path().to_path_buf());
            }
        }

        if !app_bundles.is_empty() {
            fs::create_dir_all(&applications_dir)?;
            for app_path in app_bundles {
                if zoi_core::utils::command_exists("xattr") {
                    let _ = std::process::Command::new("xattr")
                        .arg("-r")
                        .arg("-d")
                        .arg("com.apple.quarantine")
                        .arg(&app_path)
                        .status();
                }

                let app_name = app_path.file_name().ok_or_else(|| {
                    anyhow!("App path has no filename: {:?}", app_path)
                })?;
                // `file_name` already yields a single component, but the bundle
                // name comes from inside the package archive, so pin the link
                // to the applications directory explicitly rather than relying
                // on that invariant holding upstream.
                let symlink_path = zoi_core::utils::safe_join(
                    &applications_dir,
                    Path::new(app_name)
                )?;

                if symlink_path.exists() {
                    let _ = fs::remove_file(&symlink_path);
                    let _ = fs::remove_dir_all(&symlink_path);
                }

                if std::os::unix::fs::symlink(&app_path, &symlink_path).is_ok()
                {
                    installed_files.push(format!(
                        "${{applications}}/{}",
                        app_name.to_string_lossy().replace('\\', "/")
                    ));
                    if pb.is_none() {
                        println!(
                            "Linked {} to {}",
                            app_name.to_string_lossy().green(),
                            applications_dir.display()
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

/// Narrows `metadata.bins` to the programs of the sub-packages this install
/// produces (`subs`), as [`types::Package::apply_sub_package`] does for each:
/// the package file in an archive declares the whole package, so without
/// this a library sub-package such as `gcc:libgcc` tried to link all of
/// gcc's programs, which only `gcc:main` ships, and warned about each.
pub fn narrow_bins_to_subs(
    metadata: &mut types::Package,
    subs: &[Option<String>]
) {
    if metadata.sub_bins.is_none() || subs.is_empty() {
        return;
    }
    let mut bins: Vec<String> = Vec::new();
    for sub in subs {
        let mut narrowed = metadata.clone();
        narrowed.apply_sub_package(sub.as_deref());
        for bin in narrowed.bins.unwrap_or_default() {
            if !bins.contains(&bin) {
                bins.push(bin);
            }
        }
    }
    metadata.bins = Some(bins);
}

/// Extracts and installs a pooled ZPA package using its manifest
/// to map files from the pool to their final destinations.
fn extract_pooled_zpa(
    pooled_manifest: &types::PooledZpaManifest,
    unpack_path: &Path,
    scope: types::Scope,
    metadata: &types::Package,
    sub_packages: Option<Vec<String>>,
    own_subs: &[Option<String>],
    link_bins: bool,
    pb: Option<&indicatif::ProgressBar>,
    yes: bool,
    registry_handle: &str
) -> Result<(Vec<String>, BTreeMap<String, String>)> {
    let version = metadata.version.as_ref().ok_or_else(|| {
        anyhow!(
            "Package '{}' is missing version field in its metadata.",
            metadata.name
        )
    })?;

    if pb.is_none() {
        println!(
            "Installing pooled package: {} v{} [{:?}]",
            metadata.name.cyan(),
            version.yellow(),
            scope
        );
    }

    let package_dir = local::get_package_dir(
        scope,
        registry_handle,
        &metadata.repo,
        &metadata.name
    )?;
    fs::create_dir_all(&package_dir)?;
    // Declared before the staging directory, so it is dropped after it.
    let _package_dir_guard = RemoveIfEmpty(package_dir.clone());

    let staging_dir = tempfile::Builder::new()
        .prefix(".tmp-install-")
        .tempdir_in(&package_dir)?;

    let mut installed_files: Vec<String> = Vec::new();
    // Content digests recorded for post-install verification (`zoi package
    // verify`). Keyed by the same tracked path that goes into
    // installed_files.
    let mut file_digests: BTreeMap<String, String> = BTreeMap::new();
    // Each build gets its own directory: `[epoch_]version-revision`.
    let version_dir = package_dir.join(zoi_core::version::file_version(
        metadata.epoch,
        version,
        &metadata.revision
    ));

    let subs_to_install = if let Some(subs) = sub_packages {
        subs
    } else if let Some(subs) = &metadata.sub_packages {
        if let Some(main_subs) = &metadata.main_subs {
            main_subs.clone()
        } else {
            subs.clone()
        }
    } else {
        vec![String::new()]
    };

    let pool_dir = unpack_path.join("pool");

    let mut owned_files = HashSet::new();
    // What this package last installed at each path, to tell configuration
    // files nobody changed (replaced) from changed ones (kept).
    let mut previous_digests: BTreeMap<String, String> = BTreeMap::new();
    // Relative entries are store paths, recorded by archives as
    // `${pkgstore}/...`.
    let backup_dests: HashSet<String> = metadata
        .backup
        .iter()
        .flatten()
        .map(|entry| normalize_backup_entry(entry))
        .collect();
    let mut incoming = Vec::new();
    // Symlinks are only used for the collision check below.
    let mut links = Vec::new();
    let mut writes_usrroot = false;

    // ${createpkgdir} resolves to the invocation directory, so its absolute
    // location is recorded at install time instead of the placeholder.
    // Otherwise cleanup from a different directory could not find (or worse,
    // could mis-target) these artifacts.
    let track_dest = |dest: &str| -> Result<String> {
        if dest.starts_with("${createpkgdir}") {
            Ok(expand_pooled_path(dest, staging_dir.path(), scope)?
                .to_string_lossy()
                .to_string())
        } else {
            Ok(dest.to_string())
        }
    };

    for sub in &subs_to_install {
        let sub_opt = if sub.is_empty() {
            None
        } else {
            Some(sub.as_str())
        };
        if let Ok(Some(manifest)) = local::is_package_installed(
            &metadata.name,
            Some(&metadata.repo),
            sub_opt,
            scope
        ) {
            owned_files.extend(manifest.installed_files);
            if let Some(digests) = manifest.file_digests {
                previous_digests.extend(digests);
            }
        }
        for replaced in replaced_manifests(metadata, scope) {
            owned_files.extend(replaced.installed_files);
            if let Some(digests) = replaced.file_digests {
                previous_digests.extend(digests);
            }
        }

        // On another distribution, the libraries the package's programs
        // load (the private ones first, then the system's) must provide
        // every symbol version it was built against, or they would not
        // start.
        if let Some(sub_mapping) = pooled_manifest.mappings.get(sub)
            && !utils::is_zoios()
            && zoi_core::sysroot::get_sysroot().is_none()
        {
            let first: Vec<std::path::PathBuf> =
                crate::private_lib::private_dir(scope).into_iter().collect();
            let missing = crate::compat::missing_library_versions(
                &sub_mapping.needs_versions,
                &first
            );
            if !missing.is_empty() {
                let lacking: Vec<String> = missing
                    .iter()
                    .map(|(library, versions)| {
                        format!("  {library}: {}", versions.join(", "))
                    })
                    .collect();
                return Err(anyhow!(
                    "'{}' was built for a newer system: this system's \
                     libraries lack symbol versions it needs:\n{}\nUpdate \
                     this system, or use a package built for it.",
                    metadata.name,
                    lacking.join("\n")
                ));
            }
        }

        if let Some(sub_mapping) = pooled_manifest.mappings.get(sub)
            && let Some(scope_mapping) = sub_mapping.scopes.get(&scope)
        {
            writes_usrroot |= scope_mapping
                .files
                .iter()
                .map(|f| f.dest.as_str())
                .chain(scope_mapping.symlinks.iter().map(|l| l.link.as_str()))
                .chain(scope_mapping.dirs.iter().map(|d| d.path.as_str()))
                .any(|dest| dest.starts_with("${usrroot}"));

            for mapped_file in &scope_mapping.files {
                // Only files landing outside the Zoi store's staging area
                // can collide with anything.
                if mapped_file.dest.starts_with("${pkgstore}") {
                    continue;
                }
                incoming.push(IncomingFile {
                    tracked: track_dest(&mapped_file.dest)?,
                    path: expand_pooled_path(
                        &mapped_file.dest,
                        staging_dir.path(),
                        scope
                    )?
                });
            }
            for link in &scope_mapping.symlinks {
                if link.link.starts_with("${pkgstore}") {
                    continue;
                }
                links.push(IncomingFile {
                    tracked: track_dest(&link.link)?,
                    path: expand_pooled_path(
                        &link.link,
                        staging_dir.path(),
                        scope
                    )?
                });
            }
        }
    }

    // Same admission and ownership checks as the legacy `data/` layout, so
    // both archive formats behave alike.
    if writes_usrroot {
        ensure_can_write_usrroot(&metadata.name, scope)?;
    }
    let mut all_entries = incoming.clone();
    all_entries.append(&mut links);
    check_alias_collisions(&all_entries, &metadata.name)?;
    check_and_handle_file_conflicts(
        &incoming,
        &owned_files,
        Some(&InstallingPackage {
            name: &metadata.name,
            sub_package: own_subs.first().and_then(Option::as_deref),
            repo: &metadata.repo,
            registry: registry_handle,
            scope
        }),
        yes,
        pb
    )?;

    for sub in subs_to_install {
        let Some(sub_mapping) = pooled_manifest.mappings.get(&sub) else {
            if pb.is_none() {
                eprintln!(
                    "Warning: mapping for sub-package '{sub}' not found in \
                     archive, skipping."
                );
            }
            continue;
        };

        let Some(scope_mapping) = sub_mapping.scopes.get(&scope) else {
            if pb.is_none() {
                eprintln!(
                    "Warning: mapping for scope {scope:?} not found for \
                     sub-package '{sub}', skipping."
                );
            }
            continue;
        };

        // Step 1: Create directories
        for mapped_dir in &scope_mapping.dirs {
            let dest_path = expand_pooled_path(
                &mapped_dir.path,
                staging_dir.path(),
                scope
            )?;
            // A directory that already exists (`/usr/bin`, `~/.config`, or
            // one another package created) is shared: the archive's
            // recorded mode and owner only apply to directories this install
            // creates. Older archives record every intermediate directory,
            // so this must not rely on the build having filtered them.
            let existed = fs::symlink_metadata(&dest_path).is_ok();
            fs::create_dir_all(&dest_path)?;

            #[cfg(unix)]
            {
                if !existed {
                    // Ownership first: changing it clears setuid/setgid.
                    if let (Some(owner), Some(group)) = recorded_owner(
                        mapped_dir.owner.as_deref(),
                        mapped_dir.group.as_deref(),
                        scope
                    ) {
                        let _ = utils::set_path_owner(&dest_path, owner, group);
                    }
                    if let Some(mode) = mapped_dir.mode {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(
                            &dest_path,
                            fs::Permissions::from_mode(installed_mode(
                                mode, scope
                            ))
                        )?;
                    }
                }
            }
            #[cfg(not(unix))]
            let _ = existed;
        }

        // Step 2: Extract files
        for mapped_file in &scope_mapping.files {
            let pool_file =
                utils::safe_join(&pool_dir, Path::new(&mapped_file.hash))?;
            if !pool_file.exists() {
                return Err(anyhow!("Pool file missing: {}", mapped_file.hash));
            }
            // `sha512-` keys, or `sha256-` from archives built before.
            let (algo, expected_hash) = zoi_core::hash::parse_digest(
                &mapped_file.hash
            )
            .ok_or_else(|| {
                anyhow!("Unsupported pool hash format: {}", mapped_file.hash)
            })?;
            let pool_entry = pooled_manifest
                .pool
                .get(&mapped_file.hash)
                .ok_or_else(|| {
                    anyhow!("Pool manifest entry missing: {}", mapped_file.hash)
                })?;
            if pool_file.metadata()?.len() != pool_entry.size {
                return Err(anyhow!(
                    "Pool file size does not match manifest: {}",
                    mapped_file.hash
                ));
            }
            let actual_hash = calculate_file_hash(&pool_file, algo)?;
            if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                return Err(anyhow!(
                    "Pool file hash does not match manifest: {}",
                    mapped_file.hash
                ));
            }

            let dest_path = expand_pooled_path(
                &mapped_file.dest,
                staging_dir.path(),
                scope
            )?;

            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }

            let tracked = track_dest(&mapped_file.dest)?;

            // A configuration file the administrator changed is kept, and the
            // package's version goes next to it as <file>.zoinew (merged by
            // an upgrade when it can be). The pristine copy kept for those
            // merges is always the package's own version.
            let mut write_path = dest_path.clone();
            if backup_dests.contains(&mapped_file.dest) {
                let orig =
                    utils::backup_original_path(staging_dir.path(), &dest_path);
                if let Some(parent) = orig.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&pool_file, &orig)?;

                if keep_modified_config(
                    &dest_path,
                    &mapped_file.hash,
                    previous_digests.get(&tracked).map(String::as_str)
                )? {
                    write_path = utils::zoinew_path(&dest_path);
                    let note = format!(
                        "{} Kept {} as it was changed; the package's version \
                         is saved as {}",
                        "::".bold().yellow(),
                        dest_path.display(),
                        write_path.display()
                    );
                    match pb {
                        Some(p) => p.println(note),
                        None => println!("{note}")
                    }
                }
            }

            // Never write through a symlink sitting at the destination: that
            // would modify whatever file it points to instead of replacing
            // the link.
            if write_path.is_symlink() {
                fs::remove_file(&write_path)?;
            }
            fs::copy(&pool_file, &write_path)?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Ownership first: changing it clears setuid/setgid.
                if let (Some(owner), Some(group)) = recorded_owner(
                    mapped_file.owner.as_deref(),
                    mapped_file.group.as_deref(),
                    scope
                ) {
                    let _ = utils::set_path_owner(&write_path, owner, group);
                }
                fs::set_permissions(
                    &write_path,
                    fs::Permissions::from_mode(installed_mode(
                        mapped_file.mode,
                        scope
                    ))
                )?;
            }

            file_digests.insert(tracked.clone(), mapped_file.hash.clone());
            installed_files.push(tracked);
        }

        // Step 3: Create symlinks
        for mapped_link in &scope_mapping.symlinks {
            let dest_path = expand_pooled_path(
                &mapped_link.link,
                staging_dir.path(),
                scope
            )?;

            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }

            if dest_path.exists() || dest_path.is_symlink() {
                fs::remove_file(&dest_path).ok();
            }

            // Resolve target placeholders if any
            let target = mapped_link.target.clone();

            utils::symlink_file(Path::new(&target), &dest_path)?;
            installed_files.push(track_dest(&mapped_link.link)?);
        }
    }

    // Finalize staging-to-store move
    let replaced = place_version_dir(
        staging_dir.path(),
        &version_dir,
        own_subs,
        metadata
            .sub_packages
            .as_ref()
            .is_some_and(|s| !s.is_empty()),
        &store_backup_paths(metadata)
    )?;
    finalize_or_restore(
        &version_dir,
        replaced,
        metadata,
        scope,
        link_bins,
        yes,
        pb,
        &mut installed_files
    )?;

    if let Some(p) = pb {
        p.set_position(100);
    }

    Ok((installed_files, file_digests))
}

/// Runs [`finalize_installation`], putting the previous version directory
/// back if it fails after [`place_version_dir`] replaced it.
fn finalize_or_restore(
    version_dir: &Path,
    replaced: Option<ReplacedVersionDir>,
    metadata: &types::Package,
    scope: types::Scope,
    link_bins: bool,
    yes: bool,
    pb: Option<&indicatif::ProgressBar>,
    installed_files: &mut Vec<String>
) -> Result<()> {
    if let Err(e) = finalize_installation(
        version_dir,
        metadata,
        scope,
        link_bins,
        yes,
        pb,
        installed_files
    ) {
        if let Some(previous) = replaced
            && let Err(restore_error) = previous.restore(version_dir)
        {
            eprintln!(
                "Warning: failed to restore the previous '{}': {restore_error}",
                version_dir.display()
            );
        }
        return Err(e);
    }
    Ok(())
}

/// The previous tree of a version directory replaced by
/// [`place_version_dir`], kept until the install completes so it can be put
/// back if a later step fails. Dropping it deletes the previous tree.
struct ReplacedVersionDir {
    /// Holds the previous tree at `holder/previous`.
    holder: tempfile::TempDir
}

impl ReplacedVersionDir {
    /// Puts the previous tree back at `version_dir`.
    fn restore(self, version_dir: &Path) -> Result<()> {
        if fs::symlink_metadata(version_dir).is_ok() {
            fs::remove_dir_all(version_dir)?;
        }
        fs::rename(self.holder.path().join("previous"), version_dir)?;
        Ok(())
    }
}

/// The form a `backup` entry takes in archives and manifests: relative
/// entries are paths in the package store (`etc/app.conf` is
/// `${pkgstore}/etc/app.conf`); placeholder and absolute entries are kept.
#[must_use]
pub fn normalize_backup_entry(entry: &str) -> String {
    if entry.starts_with("${") || Path::new(entry).is_absolute() {
        return entry.to_string();
    }
    let rel = entry.trim_start_matches("./").trim_start_matches('/');
    format!("${{pkgstore}}/{rel}")
}

/// The store-relative paths (`etc/app.conf`) of a package's `backup`
/// entries that live in its version directory.
fn store_backup_paths(metadata: &types::Package) -> Vec<String> {
    metadata
        .backup
        .iter()
        .flatten()
        .filter_map(|entry| {
            normalize_backup_entry(entry)
                .strip_prefix("${pkgstore}/")
                .map(str::to_string)
        })
        .collect()
}

/// Whether two files hold the same bytes; unreadable counts as different.
fn same_content(a: &Path, b: &Path) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false
    }
}

/// Carries configuration files (`backup`) the user changed in the store
/// from `old_dir` into `new_tree` before a reinstall of the same build
/// replaces or overwrites `old_dir`.
///
/// `new_tree` first gets the package's own version as the pristine copy
/// (`.zoiorig/store/...`) that later merges use. A file differing from the
/// pristine copy recorded in `old_dir` (or, without one, from the incoming
/// version) is then kept, and the package's version is written next to it
/// as `<file>.zoinew`, as for configuration files outside the store.
fn preserve_store_backups(
    old_dir: &Path,
    new_tree: &Path,
    rels: &[String]
) -> Result<()> {
    for rel in rels {
        let (Ok(old), Ok(new)) = (
            utils::safe_join(old_dir, Path::new(rel)),
            utils::safe_join(new_tree, Path::new(rel))
        ) else {
            continue;
        };
        if !fs::symlink_metadata(&old).is_ok_and(|m| m.is_file())
            || !fs::symlink_metadata(&new).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let new_pristine = utils::backup_original_path(new_tree, &new);
        if !new_pristine.exists() {
            if let Some(parent) = new_pristine.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&new, &new_pristine)?;
        }
        let old_pristine = utils::backup_original_path(old_dir, &old);
        let changed = if old_pristine.is_file() {
            !same_content(&old, &old_pristine)
        } else {
            !same_content(&old, &new)
        };
        if changed && !same_content(&old, &new) {
            fs::copy(&new, utils::zoinew_path(&new))?;
            fs::copy(&old, &new)?;
            println!(
                "{} Kept {} as it was changed; the package's version is saved \
                 as {}",
                "::".bold().yellow(),
                old.display(),
                utils::zoinew_path(&old).display()
            );
        }
    }
    Ok(())
}

/// Returns whether a top-level version-directory file name is an install
/// manifest (current JSON or legacy YAML naming).
fn is_store_manifest_name(name: &str) -> bool {
    name.starts_with("manifest")
        && Path::new(name).extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("json")
                || ext.eq_ignore_ascii_case("yaml")
                || ext.eq_ignore_ascii_case("yml")
        })
}

/// Moves a fully staged store tree into place as `version_dir`.
///
/// A fresh install renames the staging directory into place. A reinstall of
/// the same version replaces the existing directory rather than merging into
/// it, so files the previous build shipped but this one does not cannot
/// linger. The previous tree is moved aside first and returned so the caller
/// can restore it if finishing the install fails. Zoi's own records in the
/// old directory (this package's install manifests and the persisted
/// `package.pkg.lua`) are carried over unless the new tree ships them, so
/// they stay in place until the installer rewrites them.
///
/// Split packages (`split`) share one version directory between
/// sub-packages, which may even be installed concurrently within one
/// transaction, so it is never replaced wholesale (the same applies when the
/// directory holds another sub-package's manifest). Instead this install's
/// own previously recorded store files are removed and the new tree is
/// merged in.
///
/// `own_subs` are the sub-packages whose manifests this install writes
/// (`None` for the package's main manifest).
fn place_version_dir(
    staging: &Path,
    version_dir: &Path,
    own_subs: &[Option<String>],
    split: bool,
    backups: &[String]
) -> Result<Option<ReplacedVersionDir>> {
    if split {
        fs::create_dir_all(version_dir)?;
    } else if fs::symlink_metadata(version_dir).is_err() {
        fs::rename(staging, version_dir)?;
        return Ok(None);
    }
    // A reinstall of the same build: configuration the user changed in the
    // store must survive it.
    preserve_store_backups(version_dir, staging, backups)?;

    let mut own_manifests = HashSet::new();
    for sub in own_subs {
        let json = local::manifest_filename(sub.as_deref());
        let stem = json.trim_end_matches(".json").to_string();
        own_manifests.insert(format!("{stem}.yaml"));
        own_manifests.insert(format!("{stem}.yml"));
        own_manifests.insert(json);
    }

    let mut carried = Vec::new();
    let mut shared = split;
    for entry in fs::read_dir(version_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if is_store_manifest_name(&name) {
            if own_manifests.contains(&name) {
                carried.push(name);
            } else {
                shared = true;
            }
        } else if name == "package.pkg.lua" {
            carried.push(name);
        }
    }

    if shared {
        for name in carried.iter().filter(|n| is_store_manifest_name(n)) {
            let Ok(previous) =
                local::read_store_manifest(&version_dir.join(name))
            else {
                continue;
            };
            for file in previous.installed_files {
                if let Some(rel) = file.strip_prefix("${pkgstore}/")
                    && let Ok(path) =
                        utils::safe_join(version_dir, Path::new(rel))
                    && fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir())
                {
                    fs::remove_file(&path)?;
                }
            }
        }
        copy_dir_all(staging, version_dir)?;
        return Ok(None);
    }

    for name in &carried {
        let dest = staging.join(name);
        if fs::symlink_metadata(&dest).is_err() {
            fs::copy(version_dir.join(name), &dest)?;
        }
    }

    let parent = version_dir.parent().ok_or_else(|| {
        anyhow!("Version directory has no parent: {}", version_dir.display())
    })?;
    let holder = tempfile::Builder::new()
        .prefix(".tmp-previous-")
        .tempdir_in(parent)?;
    let previous = holder.path().join("previous");
    fs::rename(version_dir, &previous)?;
    if let Err(e) = fs::rename(staging, version_dir) {
        let _ = fs::rename(&previous, version_dir);
        return Err(anyhow!(
            "Failed to move the staged package into '{}': {e}",
            version_dir.display()
        ));
    }
    Ok(Some(ReplacedVersionDir { holder }))
}

/// The installed packages `metadata` replaces (its `replaces` entries, within
/// their version ranges). Their files become this package's own: installing
/// over them is not a conflict, and their recorded digests tell changed
/// configuration files from untouched ones.
fn replaced_manifests(
    metadata: &types::Package,
    scope: types::Scope
) -> Vec<types::InstallManifest> {
    let Some(entries) = &metadata.replaces else {
        return Vec::new();
    };
    let installed =
        local::get_installed_manifests_in_scope(scope).unwrap_or_default();
    entries
        .iter()
        .filter_map(|e| zoi_resolver::moved::PackageMatcher::parse(e).ok())
        .flat_map(|matcher| {
            installed
                .iter()
                .filter(move |m| {
                    matcher.names(
                        &m.registry_handle,
                        Some(&m.repo),
                        &m.name,
                        m.sub_package.as_deref()
                    ) && crate::pubgrub::version_in_range(
                        &m.version,
                        matcher.version_req.as_deref()
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Whether a configuration (`backup`) file at `dest` must be kept instead of
/// overwritten, because it is not what the package last installed there.
///
/// Kept: a symlink or other non-regular file (an administrator's
/// `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf`), or a file
/// whose content is neither the incoming version (`new_digest`) nor the one
/// recorded when this package last installed it (`previous_digest`). A file
/// with no recorded digest is kept unless it already matches, as pacman
/// keeps an existing file it did not install. Overwritten: no file yet, or
/// one the package installed and nobody changed.
fn keep_modified_config(
    dest: &Path,
    new_digest: &str,
    previous_digest: Option<&str>
) -> Result<bool> {
    let Ok(meta) = fs::symlink_metadata(dest) else {
        return Ok(false);
    };
    if !meta.file_type().is_file() {
        return Ok(true);
    }
    let matches = |digest: &str| -> Result<bool> {
        let Some((algo, hex)) = zoi_core::hash::parse_digest(digest) else {
            return Ok(false);
        };
        Ok(calculate_file_hash(dest, algo)?.eq_ignore_ascii_case(hex))
    };
    if matches(new_digest)? {
        return Ok(false);
    }
    if let Some(previous) = previous_digest
        && matches(previous)?
    {
        return Ok(false);
    }
    Ok(true)
}

/// Expands placeholders in a pooled path to their absolute filesystem paths.
fn expand_pooled_path(
    path: &str,
    staging_path: &Path,
    _scope: types::Scope
) -> Result<PathBuf> {
    // Only the parent directories are resolved: the last component is the
    // entry being installed, and an existing symlink there is replaced, never
    // written through. /etc/resolv.conf linked to /run/systemd/resolve
    // (outside the root, and dangling in an unbooted one) is such an entry.
    let safe_join = |base: PathBuf, relative: &str| -> Result<PathBuf> {
        let relative_path = Path::new(relative);
        let parent = relative_path.parent().unwrap_or(Path::new(""));
        let named = matches!(
            relative_path.components().next_back(),
            Some(std::path::Component::Normal(_))
        );
        if !named || !utils::is_safe_path(&base, parent) {
            return Err(anyhow!(
                "Pooled path escapes its destination root: {path}"
            ));
        }
        Ok(base.join(relative_path))
    };

    if let Some(rel) = path.strip_prefix("${pkgstore}/") {
        safe_join(staging_path.to_path_buf(), rel)
    } else if let Some(rel) = path.strip_prefix("${usrroot}/") {
        safe_join(zoi_core::sysroot::apply_sysroot(PathBuf::from("/")), rel)
    } else if let Some(rel) = path.strip_prefix("${usrhome}/") {
        let home_dir = zoi_core::utils::get_target_user_home()
            .ok_or_else(|| anyhow!("Home dir not found"))?;
        safe_join(home_dir, rel)
    } else if let Some(rel) = path.strip_prefix("${createpkgdir}/") {
        safe_join(std::env::current_dir()?, rel)
    } else {
        Err(anyhow!("Invalid pooled path placeholder: {path}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_scope_keeps_the_sticky_bit_and_drops_setuid() {
        let user = types::Scope::User;
        let system = types::Scope::System;
        assert_eq!(installed_mode(0o1777, user), 0o1777);
        assert_eq!(installed_mode(0o4755, user), 0o755);
        assert_eq!(installed_mode(0o2755, user), 0o755);
        assert_eq!(installed_mode(0o0777, user), 0o775);
        assert_eq!(installed_mode(0o4755, system), 0o4755);
        assert_eq!(installed_mode(0o1777, system), 0o1777);
        assert_eq!(installed_mode(0o0777, system), 0o775);
    }

    /// A root laid out like Parlex: `lib64 -> usr/lib`, `usr/sbin -> bin`.
    #[cfg(unix)]
    fn merged_usr_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(root.path().join("usr/lib")).expect("mkdir");
        fs::create_dir_all(root.path().join("usr/bin")).expect("mkdir");
        std::os::unix::fs::symlink("usr/lib", root.path().join("lib64"))
            .expect("symlink");
        std::os::unix::fs::symlink("bin", root.path().join("usr/sbin"))
            .expect("symlink");
        root
    }

    /// An entry tracked as `${usrroot}/<rel>` under `root`.
    #[cfg(unix)]
    fn entry(root: &Path, rel: &str) -> IncomingFile {
        IncomingFile {
            tracked: format!("${{usrroot}}/{rel}"),
            path: root.join(rel)
        }
    }

    #[test]
    #[cfg(unix)]
    fn entries_landing_on_the_same_path_are_refused() {
        let root = merged_usr_root();
        let entries = [
            entry(root.path(), "usr/lib/ld-linux-x86-64.so.2"),
            entry(root.path(), "lib64/ld-linux-x86-64.so.2")
        ];
        let err = check_alias_collisions(&entries, "glibc")
            .expect_err("lib64 and usr/lib are the same directory");
        assert!(err.to_string().contains("glibc"), "{err}");
    }

    #[test]
    #[cfg(unix)]
    fn distinct_entries_and_library_links_are_accepted() {
        let root = merged_usr_root();
        // An existing link must not be followed: libfoo.so and libfoo.so.1
        // are two entries even though one points at the other.
        fs::write(root.path().join("usr/lib/libfoo.so.1"), "").expect("w");
        std::os::unix::fs::symlink(
            "libfoo.so.1",
            root.path().join("usr/lib/libfoo.so")
        )
        .expect("symlink");
        let entries = [
            entry(root.path(), "usr/lib/libfoo.so.1"),
            entry(root.path(), "usr/lib/libfoo.so"),
            entry(root.path(), "usr/bin/tool")
        ];
        check_alias_collisions(&entries, "foo").expect("no collision");
    }

    #[test]
    #[cfg(unix)]
    fn files_behind_a_symlinked_directory_have_a_real_tracked_path() {
        let root = merged_usr_root();
        assert_eq!(
            real_tracked(&entry(root.path(), "usr/sbin/vipw")).as_deref(),
            Some("${usrroot}/usr/bin/vipw")
        );
        assert_eq!(real_tracked(&entry(root.path(), "usr/bin/vipw")), None);
    }

    #[test]
    fn pooled_paths_should_not_escape_their_roots() {
        let staging =
            tempfile::tempdir().expect("staging directory should exist");

        assert!(
            expand_pooled_path(
                "${pkgstore}/../outside",
                staging.path(),
                types::Scope::User
            )
            .is_err()
        );
    }

    fn digest_of(path: &Path) -> String {
        let hex =
            calculate_file_hash(path, zoi_core::hash::HashAlgorithm::Sha512)
                .expect("hash");
        format!("sha512-{hex}")
    }

    #[test]
    fn config_files_nobody_changed_are_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let passwd = dir.path().join("passwd");
        let incoming = dir.path().join("incoming");
        fs::write(&incoming, "root:x:0:0::/root:/bin/bash\nnew:x:1:1\n")
            .expect("write");

        // Not there yet.
        assert!(
            !keep_modified_config(&passwd, &digest_of(&incoming), None)
                .expect("check")
        );

        // Exactly what the package installed last time.
        fs::write(&passwd, "root:x:0:0::/root:/bin/bash\n").expect("write");
        let previous = digest_of(&passwd);
        assert!(
            !keep_modified_config(
                &passwd,
                &digest_of(&incoming),
                Some(&previous)
            )
            .expect("check")
        );

        // Already the incoming version.
        fs::copy(&incoming, &passwd).expect("copy");
        assert!(
            !keep_modified_config(&passwd, &digest_of(&incoming), None)
                .expect("check")
        );
    }

    #[test]
    fn changed_config_files_are_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let passwd = dir.path().join("passwd");
        let incoming = dir.path().join("incoming");
        fs::write(&incoming, "root:x:0:0::/root:/bin/bash\nnew:x:1:1\n")
            .expect("write");
        fs::write(&passwd, "root:x:0:0::/root:/bin/bash\n").expect("write");
        let previous = digest_of(&passwd);

        // An account was added since the package installed the file.
        fs::write(&passwd, "root:x:0:0::/root:/bin/bash\nzaid:x:1000:1000\n")
            .expect("write");
        assert!(
            keep_modified_config(
                &passwd,
                &digest_of(&incoming),
                Some(&previous)
            )
            .expect("check")
        );
        // Not installed by this package, and different.
        assert!(
            keep_modified_config(&passwd, &digest_of(&incoming), None)
                .expect("check")
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_config_file_replaced_by_a_symlink_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let incoming = dir.path().join("incoming");
        fs::write(&incoming, "").expect("write");
        let resolv = dir.path().join("resolv.conf");
        std::os::unix::fs::symlink(
            "/run/systemd/resolve/stub-resolv.conf",
            &resolv
        )
        .expect("symlink");
        assert!(
            keep_modified_config(&resolv, &digest_of(&incoming), None)
                .expect("check")
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_being_replaced_may_point_outside_the_root() {
        // /etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf: the
        // link is replaced by the package's file, so where it points does
        // not matter, even when it dangles.
        let staging = tempfile::tempdir().expect("staging");
        fs::create_dir_all(staging.path().join("etc")).expect("mkdir");
        std::os::unix::fs::symlink(
            "/run/systemd/resolve/stub-resolv.conf",
            staging.path().join("etc/resolv.conf")
        )
        .expect("symlink");
        let path = expand_pooled_path(
            "${pkgstore}/etc/resolv.conf",
            staging.path(),
            types::Scope::User
        )
        .expect("the entry itself is inside the root");
        assert_eq!(path, staging.path().join("etc/resolv.conf"));
    }

    #[test]
    #[cfg(unix)]
    fn a_symlinked_parent_leading_outside_the_root_is_refused() {
        let staging = tempfile::tempdir().expect("staging");
        let outside = tempfile::tempdir().expect("outside");
        std::os::unix::fs::symlink(outside.path(), staging.path().join("etc"))
            .expect("symlink");
        assert!(
            expand_pooled_path(
                "${pkgstore}/etc/passwd",
                staging.path(),
                types::Scope::User
            )
            .is_err(),
            "writing through etc/ would land outside the root"
        );
    }
}
