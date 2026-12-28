use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use colored::Colorize;
use tar::Archive;
use tempfile::{Builder, TempPath};
use walkdir::WalkDir;
use zoi_core::capabilities::FileCapabilities;
use zoi_core::hash::{
    HashAlgorithm, calculate_file_hash, calculate_reader_hash
};
use zoi_core::utils::{self, copy_dir_all, real_location};
use zoi_core::{selinux, types};
use zoi_db as db;
use zoi_resolver::local;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::journal::{self, Journal, Merged, StoreChange};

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
        std::os::windows::fs::symlink_file(source, link)
            .map_err(|e| anyhow!("Failed to create completion symlink: {e}"))?;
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
    installed_files: &mut Vec<String>,
    changes: &mut Journal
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
            changes.before_write(&link_path)?;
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
pub(crate) struct IncomingFile {
    /// Placeholder form, as recorded in `installed_files`.
    pub(crate) tracked: String,
    /// Absolute filesystem path the file is written to.
    pub(crate) path: PathBuf,
    /// For a symbolic link, what it points to.
    pub(crate) link_target: Option<String>,
    /// The digest of its content, when known.
    pub(crate) digest: Option<String>,
    /// Whether it is a configuration (`backup`) file: one that is already
    /// there is kept, and the new one written next to it.
    pub(crate) backup: bool
}

impl IncomingFile {
    /// Whether installing it loses nothing of what is at its path now: the
    /// same content is there, or it is kept.
    pub(crate) fn leaves_existing(&self) -> bool {
        if self.backup {
            return true;
        }
        if let Some(target) = &self.link_target {
            return fs::read_link(&self.path)
                .is_ok_and(|now| now == Path::new(target));
        }
        let is_file = fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| meta.file_type().is_file());
        is_file
            && self
                .digest
                .as_deref()
                .and_then(zoi_core::hash::parse_digest)
                .is_some_and(|(algo, hex)| {
                    calculate_file_hash(&self.path, algo)
                        .is_ok_and(|now| now.eq_ignore_ascii_case(hex))
                })
    }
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

/// The placeholder form of `file`'s real location, when a symlinked
/// directory makes it differ from `file.tracked` (for example
/// `${usrroot}/usr/sbin/vipw` really being `${usrroot}/usr/bin/vipw`).
fn real_tracked(file: &IncomingFile) -> Option<String> {
    let (root, rel) = file.tracked.split_once("}/")?;
    let base = file.path.to_string_lossy();
    let base = base.strip_suffix(rel)?.trim_end_matches('/');
    let real_base = fs::canonicalize(base).ok()?;
    let real_rel = zoi_core::utils::with_forward_slashes(
        &real_location(&file.path)
            .strip_prefix(&real_base)
            .ok()?
            .to_string_lossy()
    );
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

/// Lists the files and links under `source_dir` as they would land under
/// `dest_dir`,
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
        let is_link = entry.file_type().is_symlink();
        if !is_link && !entry.file_type().is_file() {
            continue;
        }
        let relative_path = entry.path().strip_prefix(source_dir)?;
        let path = dest_dir.join(relative_path);
        let link_target = is_link
            .then(|| fs::read_link(entry.path()))
            .transpose()?
            .map(|target| target.to_string_lossy().into_owned());
        // Only needed to compare it with what is there.
        let digest = (!is_link && path.is_file())
            .then(|| zoi_core::hash::file_digest(entry.path()).ok())
            .flatten();
        incoming.push(IncomingFile {
            tracked: format!(
                "{placeholder_root}/{}",
                zoi_core::utils::with_forward_slashes(
                    &relative_path.to_string_lossy()
                )
            ),
            path,
            link_target,
            digest,
            backup: false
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

/// Checks incoming files against what already exists on disk. Conflicts are
/// put to the user, or with `yes`, which agrees to no such thing, are an
/// error. Nothing is asked when `settled`: the whole transaction was checked
/// before it started (see [`crate::file_conflicts`]).
///
/// What `--overwrite` allows, a configuration file (it is kept) and a file
/// with the same content are no conflicts.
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
///
/// Files inside a kernel module tree that Zoi's kernel retention restored
/// (see [`retained_module_marker`]) are not conflicts: no package owns
/// them, and the package installing them again is the kernel they came
/// from. The markers of those trees are returned, for the caller to remove
/// once the files are in place ([`release_retained_trees`]): the tree is
/// the package's from then on.
fn check_and_handle_file_conflicts(
    incoming: &[IncomingFile],
    owned_files: &HashSet<String>,
    package: Option<&InstallingPackage<'_>>,
    yes: bool,
    settled: bool,
    pb: Option<&indicatif::ProgressBar>
) -> Result<Vec<PathBuf>> {
    let mut retained_markers: Vec<PathBuf> = Vec::new();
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
        let replaced_link = file
            .link_target
            .is_some()
            .then(|| fs::read_link(&file.path).ok())
            .flatten();
        // The same link from two packages is no conflict.
        if replaced_link.is_some()
            && replaced_link.as_deref()
                == file.link_target.as_deref().map(Path::new)
        {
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
            if let Some(marker) = retained_module_marker(&file.path) {
                if !retained_markers.contains(&marker) {
                    retained_markers.push(marker);
                }
                continue;
            }
            // A link nobody owns holds nothing that would be lost.
            if replaced_link.is_some()
                || settled
                || zoi_core::overwrite::allows(&file.path)
                || file.leaves_existing()
            {
                continue;
            }
            stray_files.push(file.path.clone());
        } else if !settled
            && !zoi_core::overwrite::allows(&file.path)
            && !file.leaves_existing()
        {
            owned_by_others.push(FileConflict {
                path: file.path.clone(),
                owners
            });
        }
    }

    if stray_files.is_empty() && owned_by_others.is_empty() {
        return Ok(retained_markers);
    }
    if yes {
        let found = stray_files
            .iter()
            .map(|path| (path.clone(), Vec::new()))
            .chain(owned_by_others.into_iter().map(|c| (c.path, c.owners)));
        return Err(crate::file_conflicts::refusal(found));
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
                false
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
                false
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
        Some(pb) => pb.suspend(report_and_confirm)?,
        None => report_and_confirm()?
    }
    Ok(retained_markers)
}

/// The file marking a kernel module tree as restored by Zoi's kernel
/// retention (`zoi_system::kernel::RETAINED_MARKER`): owned by no package.
const RETAINED_MARKER: &str = ".zoi-retained";

/// The [`RETAINED_MARKER`] of the module tree `path` is in, when `path` is
/// inside `…/lib/modules/<version>/` and that tree carries one.
///
/// Retention keeps a replaced kernel bootable by putting its module tree
/// back at `/usr/lib/modules/<version>`; downgrading to exactly that kernel
/// installs the same files there again.
pub(crate) fn retained_module_marker(path: &Path) -> Option<PathBuf> {
    let mut dir = path.parent();
    while let Some(current) = dir {
        if current.parent().is_some_and(|p| p.ends_with("lib/modules")) {
            let marker = current.join(RETAINED_MARKER);
            return marker.is_file().then_some(marker);
        }
        dir = current.parent();
    }
    None
}

/// Removes the retention markers of the module trees an install just
/// replaced (see [`check_and_handle_file_conflicts`]): the trees belong to
/// the installed kernel package now, and retention must not prune them.
fn release_retained_trees(markers: &[PathBuf]) {
    for marker in markers {
        if let Err(e) = fs::remove_file(marker)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "{} could not remove {}: {e}",
                "Warning:".yellow(),
                marker.display()
            );
        }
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
/// `yes` answers the questions, but never accepts overwriting a file that
/// belongs to another package or to nobody: that is an error unless
/// [`zoi_core::overwrite`] allows it, or the archive was checked together
/// with the rest of its transaction (see [`crate::file_conflicts`]).
///
/// Atomic Staging Pattern:
/// - A first pass over the archive reads its manifest and package definition
///   without writing anything, and every check runs on those.
/// - A second pass streams each pool object, hashing it as it goes, into a
///   `.tmp-install-` staging directory within the package's store directory
///   (files outside the store are written next to their destination under a
///   temporary name and renamed into place, and put back if the install fails).
///   Legacy `data/` archives are unpacked into the store's `.zoi-tmp/` first.
/// - Only after ALL files are staged and shims are verified does Zoi move the
///   staging folder to its final versioned path (`{version}/`).
///
/// So a failure during extraction never leaves a half-installed package. What
/// is changed is written to a [`Journal`] first: after a crash or a power
/// loss, the next Zoi undoes it.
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
    let Placed {
        files,
        digests,
        mut journal
    } = place(
        package_file,
        None,
        scope_override,
        registry_handle,
        version_override,
        yes,
        sub_packages,
        link_bins,
        pb
    )?;
    journal.commit();
    Ok((files, digests))
}

/// A package whose files are in place and whose manifest is still to be
/// written.
pub struct Placed {
    /// The installed files, as the manifest records them.
    pub files: Vec<String>,
    /// The digests of their contents.
    pub digests: BTreeMap<String, String>,
    /// What was changed. To be committed once the manifest is written;
    /// dropped before, all of it is undone.
    pub journal: Journal
}

/// [`run`], for a caller that writes the manifest next. If that fails, or Zoi
/// is killed first, the files do not stay.
///
/// `wanted` is the package the archive has to be of, if the caller knows.
///
/// # Errors
///
/// Returns an error in the cases named there, or if the archive is of another
/// package.
pub fn place(
    package_file: &Path,
    wanted: Option<&types::Package>,
    scope_override: Option<types::Scope>,
    registry_handle: &str,
    version_override: Option<&str>,
    yes: bool,
    sub_packages: Option<Vec<String>>,
    link_bins: bool,
    pb: Option<&indicatif::ProgressBar>
) -> Result<Placed> {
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
        return Ok(Placed {
            files: Vec::new(),
            digests: BTreeMap::new(),
            journal: Journal::default()
        });
    }

    let settled = crate::file_conflicts::take_settled(package_file);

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

    drop(file);

    // A pooled archive is read twice. The first pass reads only its trust
    // entries (manifest, signatures, package definition) and writes
    // nothing, so every check below runs before anything touches the
    // system. The second streams each pool object straight to where it is
    // installed (see `extract_pooled_zpa`): nothing is unpacked to a
    // temporary directory first.
    let trust = scan_trust_entries(package_file)?;
    let pooled_manifest = trust.manifest.as_deref().and_then(|manifest| {
        serde_json::from_slice::<types::PooledZpaManifest>(manifest).ok()
    });
    if let Some(pooled_manifest) = pooled_manifest
        && let Some((name, bytes)) = trust.single_pkg_lua()?
    {
        // The package definition is parsed (and so executed) before
        // anything is installed. When the manifest records its digest,
        // which signed manifests from current builds do, it must match.
        if let Some(manifest) = &trust.manifest {
            crate::archive_trust::check_pkg_lua_binding(manifest, Some(bytes))?;
        }
        // Parsed from a copy in a private directory: a definition is a few
        // kilobytes, and the payload never goes there.
        utils::validate_path_component(name)?;
        let definition_dir = Builder::new().prefix("zoi-install-").tempdir()?;
        let definition = definition_dir.path().join(name);
        fs::write(&definition, bytes)?;
        let metadata =
            read_definition(&definition, version_override, scope, &own_subs)?;
        drop(definition_dir);
        if let Some(wanted) = wanted {
            crate::archive_trust::check_package(&metadata, wanted)?;
        }
        return extract_pooled_zpa(
            PoolSource::Archive(package_file),
            &pooled_manifest,
            scope,
            &metadata,
            sub_packages,
            &own_subs,
            link_bins,
            pb,
            yes,
            settled,
            registry_handle
        );
    }

    run_unpacked(
        package_file,
        wanted,
        scope,
        registry_handle,
        version_override,
        yes,
        settled,
        sub_packages,
        &own_subs,
        link_bins,
        pb
    )
}

/// Reads the trust entries of an archive (see [`crate::archive_trust`])
/// without writing anything: the first pass over a pooled archive. The
/// whole archive is read, so a truncated or corrupted one is refused here.
fn scan_trust_entries(
    package_file: &Path
) -> Result<crate::archive_trust::ArchiveTrustEntries> {
    let file = File::open(package_file)
        .map_err(|e| anyhow!("Failed to open package archive: {e}"))?;
    let decoder = ZstdDecoder::new(file)
        .map_err(|e| anyhow!("Failed to initialize zstd decoder: {e}"))?;
    let mut archive = Archive::new(decoder);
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
            .into_owned();
        let Some((kind, top_level)) =
            crate::archive_trust::classify_entry(&path)
        else {
            continue;
        };
        let is_regular_file = entry.header().entry_type().is_file();
        let data = if top_level.is_some() && is_regular_file {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| {
                anyhow!("Failed to read '{}': {e}", path.display())
            })?;
            Some(buf)
        } else {
            None
        };
        trust_scan.record(kind, top_level.as_deref(), is_regular_file, data)?;
    }
    trust_scan.finish().map_err(|e| {
        anyhow!("Refusing to install '{}': {e}", package_file.display())
    })
}

/// Parses the package definition at `path` for this platform, as the
/// version being installed, narrowed to the sub-packages this install
/// produces.
fn read_definition(
    path: &Path,
    version_override: Option<&str>,
    scope: types::Scope,
    own_subs: &[Option<String>]
) -> Result<types::Package> {
    let platform = utils::get_platform()?;
    let mut metadata = zoi_lua::parser::parse_lua_package_for_platform(
        path.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                path.display()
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
    narrow_bins_to_subs(&mut metadata, own_subs);
    narrow_backup_to_subs(&mut metadata, own_subs);
    Ok(metadata)
}

/// Checks that `archive` is of the package `wanted`, for an install that does
/// not read its definition otherwise.
///
/// # Errors
///
/// Returns an error if it is of another one, or cannot be read.
pub(crate) fn check_archive(
    archive: &Path,
    wanted: &types::Package
) -> Result<()> {
    let trust = scan_trust_entries(archive)?;
    let Some((name, bytes)) = trust.single_pkg_lua()? else {
        return Ok(());
    };
    utils::validate_path_component(name)?;
    let dir = Builder::new().prefix("zoi-install-").tempdir()?;
    let definition = dir.path().join(name);
    fs::write(&definition, bytes)?;
    let found = read_definition(
        &definition,
        wanted.version.as_deref(),
        wanted.scope,
        &[]
    )?;
    crate::archive_trust::check_package(&found, wanted)
}

/// A temporary directory for unpacking a whole archive, on the store's
/// filesystem rather than in `/tmp` (often a small tmpfs): in
/// `<store>/.zoi-tmp/`, which store scans skip. Falls back to the system
/// temporary directory when the store cannot be written.
fn unpack_dir(scope: types::Scope) -> Result<tempfile::TempDir> {
    if let Ok(base) = local::get_store_base_dir(scope) {
        let parent = base.join(".zoi-tmp");
        if fs::create_dir_all(&parent).is_ok()
            && let Ok(dir) =
                Builder::new().prefix(".unpack-").tempdir_in(&parent)
        {
            return Ok(dir);
        }
    }
    Ok(Builder::new().prefix("zoi-install-").tempdir()?)
}

/// Installs an archive by unpacking it completely first: legacy `data/`
/// archives, and pooled ones without a package definition at their root.
fn run_unpacked(
    package_file: &Path,
    wanted: Option<&types::Package>,
    scope: types::Scope,
    registry_handle: &str,
    version_override: Option<&str>,
    yes: bool,
    settled: bool,
    sub_packages: Option<Vec<String>>,
    own_subs: &[Option<String>],
    link_bins: bool,
    pb: Option<&indicatif::ProgressBar>
) -> Result<Placed> {
    let file = File::open(package_file)
        .map_err(|e| anyhow!("Failed to open package archive: {e}"))?;
    let decoder = ZstdDecoder::new(file)
        .map_err(|e| anyhow!("Failed to initialize zstd decoder: {e}"))?;
    let mut archive = Archive::new(decoder);

    #[cfg(target_os = "linux")]
    archive.set_unpack_xattrs(true);

    let temp_dir = unpack_dir(scope)?;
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

    let metadata =
        read_definition(&pkg_lua_path, version_override, scope, own_subs)?;
    if let Some(wanted) = wanted {
        crate::archive_trust::check_package(&metadata, wanted)?;
    }

    // Only the root `manifest.json` recorded during extraction counts; a file
    // that merely ended up at that path some other way is ignored.
    if let Some(manifest) = &trust.manifest
        && let Ok(pooled_manifest) =
            serde_json::from_slice::<types::PooledZpaManifest>(manifest)
    {
        return extract_pooled_zpa(
            PoolSource::Dir(&unpack_path.join("pool")),
            &pooled_manifest,
            scope,
            &metadata,
            sub_packages,
            own_subs,
            link_bins,
            pb,
            yes,
            settled,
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
        .prefix(journal::STAGING_PREFIX)
        .tempdir_in(&package_dir)?;

    let mut installed_files: Vec<String> = Vec::new();
    // What the install changes, undone if it fails. Declared after the staging
    // directory, so it is dropped before it.
    let mut changes = Journal::open(scope)?;
    // Each build gets its own directory: `[epoch_]version-revision`.
    let version_dir = package_dir.join(zoi_core::version::file_version(
        metadata.epoch,
        version,
        &metadata.revision
    ));

    let data_dir = temp_dir.path().join("data");
    if data_dir.exists() {
        let label = match own_subs {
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
            for old in other_layout(&metadata, sub_opt, registry_handle) {
                owned_files.extend(old.installed_files);
            }
            for replaced in replaced_manifests(&metadata, sub_opt, scope) {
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
                let retained = check_and_handle_file_conflicts(
                    &incoming_files_from_dir(
                        &usrroot_src,
                        &root_dest,
                        "${usrroot}"
                    )?,
                    &owned_files,
                    Some(&installing),
                    yes,
                    settled,
                    pb
                )?;
                plan_tree(&usrroot_src, &root_dest, &mut changes)?;
                place_tree(&usrroot_src, &root_dest, &mut changes)?;
                release_retained_trees(&retained);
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
                            zoi_core::utils::with_forward_slashes(
                                &rel_to_root.to_string_lossy()
                            )
                        ));
                    }
                }
            }

            let usrhome_src = sub_data_dir.join("usrhome");
            if usrhome_src.exists() {
                let home_dest = zoi_core::utils::get_target_user_home()
                    .ok_or_else(|| anyhow!("Could not find home directory"))?;
                // A home directory holds no kernel module tree.
                let _ = check_and_handle_file_conflicts(
                    &incoming_files_from_dir(
                        &usrhome_src,
                        &home_dest,
                        "${usrhome}"
                    )?,
                    &owned_files,
                    Some(&installing),
                    yes,
                    settled,
                    pb
                )?;
                plan_tree(&usrhome_src, &home_dest, &mut changes)?;
                place_tree(&usrhome_src, &home_dest, &mut changes)?;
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
                            zoi_core::utils::with_forward_slashes(
                                &rel_to_home.to_string_lossy()
                            )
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
                zoi_core::utils::with_forward_slashes(
                    &rel_path.to_string_lossy()
                )
            ));
        }
    }

    place_version_dir(
        staging_dir.path(),
        &version_dir,
        own_subs,
        metadata
            .sub_packages
            .as_ref()
            .is_some_and(|s| !s.is_empty()),
        &store_backup_paths(&metadata),
        &mut changes
    )?;
    finalize_installation(
        &version_dir,
        &metadata,
        scope,
        link_bins,
        yes,
        pb,
        &mut installed_files,
        &mut changes
    )?;

    if let Some(p) = pb {
        p.set_position(100);
    } else {
        println!("{} Installation complete.", "Success:".green());
    }
    Ok(Placed {
        files: installed_files,
        digests: BTreeMap::new(),
        journal: changes
    })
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
    installed_files: &mut Vec<String>,
    changes: &mut Journal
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
        let links: Vec<PathBuf> = bins
            .iter()
            .map(|name| bin_root.join(name))
            .filter(|link| !utils::shim_would_replace_a_file(link))
            .collect();
        changes.plan(&links, std::slice::from_ref(&bin_root))?;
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
                    "Warning: '{}' is in the `bins` of {}, but not among the \
                     programs installed with it.",
                    bin_name.yellow(),
                    metadata.name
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

    link_completions(version_dir, scope, yes, pb, installed_files, changes)?;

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
            .filter_map(Result::ok)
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
                    anyhow!("App path has no filename: {}", app_path.display())
                })?;
                // `file_name` already yields a single component, but the bundle
                // name comes from inside the package archive, so pin the link
                // to the applications directory explicitly rather than relying
                // on that invariant holding upstream.
                let symlink_path = zoi_core::utils::safe_join(
                    &applications_dir,
                    Path::new(app_name)
                )?;

                changes.before_write(&symlink_path)?;
                if !make_way_for_app_link(&symlink_path)? {
                    continue;
                }

                if std::os::unix::fs::symlink(&app_path, &symlink_path).is_ok()
                {
                    installed_files.push(format!(
                        "${{applications}}/{}",
                        zoi_core::utils::with_forward_slashes(
                            &app_name.to_string_lossy()
                        )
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

/// Removes the link of an earlier install at `link`, where an application
/// bundle is about to be linked. Returns `false`, with a warning, when
/// something else is there: an application installed another way is the
/// user's and is never replaced.
///
/// # Errors
///
/// Returns an error if the earlier link cannot be removed.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn make_way_for_app_link(link: &Path) -> Result<bool> {
    let Ok(existing) = fs::symlink_metadata(link) else {
        return Ok(true);
    };
    if existing.is_symlink() {
        fs::remove_file(link)?;
        return Ok(true);
    }
    eprintln!(
        "{} {} already exists and is kept; the packaged application is not \
         linked there.",
        "Warning:".yellow(),
        link.display()
    );
    Ok(false)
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

/// Narrows `metadata.backup` to the configuration files of the sub-packages
/// this install produces (`subs`), as [`narrow_bins_to_subs`] does for the
/// programs: a file only `sub_backup` names has to be kept when the user
/// changed it like any other.
pub(crate) fn narrow_backup_to_subs(
    metadata: &mut types::Package,
    subs: &[Option<String>]
) {
    if metadata.sub_backup.is_none() || subs.is_empty() {
        return;
    }
    let mut backup: Vec<String> = Vec::new();
    for sub in subs {
        let mut narrowed = metadata.clone();
        narrowed.apply_sub_package(sub.as_deref());
        for entry in narrowed.backup.unwrap_or_default() {
            if !backup.contains(&entry) {
                backup.push(entry);
            }
        }
    }
    metadata.backup = Some(backup);
}

/// Where the pool objects of a pooled archive are read from.
#[derive(Clone, Copy)]
enum PoolSource<'a> {
    /// Streamed out of the archive itself, entry by entry.
    Archive(&'a Path),
    /// Files in an already unpacked `pool/` directory.
    Dir(&'a Path)
}

/// One destination a pool object is installed at.
struct Placement {
    /// The destination as recorded in `installed_files`.
    tracked: String,
    /// The absolute destination.
    dest: PathBuf,
    /// The mode it is installed with (see [`installed_mode`]).
    mode: u32,
    /// The modification time the archive records for it, if any.
    mtime: Option<SystemTime>,
    /// The owner and group it is given (system scope only).
    owner: Option<(String, String)>,
    /// The file capabilities it is given (system scope only).
    capabilities: Option<String>,
    /// Whether the destination is in the package's staging directory, as
    /// opposed to somewhere on the system.
    in_store: bool,
    /// Whether it is a configuration (`backup`) file.
    backup: bool,
    /// The digests of what packages this one takes the place of last
    /// installed there, if it is one.
    previous: Vec<String>
}

/// A pool object and every destination it is installed at.
struct PoolObject {
    /// The algorithm of its digest.
    algo: HashAlgorithm,
    /// Its expected digest, in hex.
    hex: String,
    /// Its expected size in bytes.
    size: u64,
    /// Where it is installed, in mapping order.
    placements: Vec<Placement>
}

/// What placing pool objects needs besides the objects themselves.
struct PlaceContext<'a> {
    /// The package's staging directory, which holds the pristine copies of
    /// configuration files.
    staging: &'a Path,
    /// The progress bar notes are printed above, if any.
    pb: Option<&'a indicatif::ProgressBar>,
    /// When this install started: the modification time of every file the
    /// archive records none for, and the latest any file is given.
    started: SystemTime,
    /// What is written outside the store, undone if the install fails.
    changes: &'a mut Journal
}

impl PlaceContext<'_> {
    /// The modification time the file at `placement` is given.
    ///
    /// Programs compare these times between a package's files: Guile, for
    /// one, ignores a compiled module older than its source and compiles it
    /// again. Files written in turn would get times in no meaningful order,
    /// so those without a recorded time all get the same one.
    fn mtime(&self, placement: &Placement) -> SystemTime {
        placement
            .mtime
            .map_or(self.started, |time| time.min(self.started))
    }
}

/// Sets the modification time of the file at `path`, if it can be set.
fn set_mtime(path: &Path, mtime: SystemTime) {
    let _ = utils::set_modified(path, mtime);
}

/// A reader that writes everything read through it to `out` as well, so a
/// pool object is hashed while it is written.
struct TeeReader<'a> {
    /// Where the bytes come from.
    inner: &'a mut dyn Read,
    /// Where they are written as they are read.
    out: &'a mut dyn Write
}

impl Read for TeeReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        let chunk = buf
            .get(..n)
            .ok_or_else(|| std::io::Error::other("read past the buffer"))?;
        self.out.write_all(chunk)?;
        Ok(n)
    }
}

/// A builder for the temporary names files are written under before they
/// are renamed into place.
fn temp_builder() -> Builder<'static, 'static> {
    /// What tells them from those of another process.
    static PREFIX: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| journal::temp_prefix(std::process::id()));
    let mut builder = Builder::new();
    builder.prefix(PREFIX.as_str()).suffix(".tmp");
    builder
}

/// Creates the directory `path` is written in and returns it.
fn parent_dir(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("Invalid destination: {}", path.display()))?;
    fs::create_dir_all(parent)?;
    Ok(parent.to_path_buf())
}

/// Renames the temporary file `temp` over `dest`.
fn persist(temp: TempPath, dest: &Path) -> Result<()> {
    zoi_core::atomic::persist(temp, dest)
        .map_err(|e| anyhow!("Failed to install '{}': {e}", dest.display()))
}

/// Creates the symbolic link `dest` pointing to `target`, replacing what is
/// there in one step: the link is made under a temporary name and renamed
/// over it.
fn place_symlink(
    target: &Path,
    dest: &Path,
    in_store: bool,
    changes: &mut Journal
) -> Result<()> {
    let parent = parent_dir(dest)?;
    let temp = temp_builder()
        .make_in(&parent, |path| utils::symlink_file(target, path))?
        .into_temp_path();
    if !in_store {
        selinux::label_as(&temp, dest);
        changes.before_write(dest)?;
    }
    persist(temp, dest)
}

/// Records in `changes` every file [`place_tree`] is about to write, at once.
fn plan_tree(src: &Path, root: &Path, changes: &mut Journal) -> Result<()> {
    let mut files = Vec::new();
    for entry in WalkDir::new(src).min_depth(1) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            files.push(root.join(entry.path().strip_prefix(src)?));
        }
    }
    changes.plan(&files, &[])
}

/// Installs the tree `src` (an unpacked legacy `usrroot/` or `usrhome/`)
/// into `root` as `copy_dir_all` would, except that each file is written
/// under a temporary name and renamed into place, so no path is ever seen
/// half-written, and that what it changes is recorded in `changes`.
fn place_tree(src: &Path, root: &Path, changes: &mut Journal) -> Result<()> {
    if fs::symlink_metadata(root).is_err() {
        changes.plan(&[], &[root.to_path_buf()])?;
        fs::create_dir_all(root)?;
        selinux::label(root);
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dest = root.join(entry.file_name());
        if file_type.is_dir() {
            place_tree(&entry.path(), &dest, changes)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(entry.path())?;
            place_symlink(&target, &dest, false, changes)?;
        } else {
            let source = entry.path();
            let temp = temp_builder()
                .make_in(root, |path| fs::copy(&source, path).map(|_| ()))?
                .into_temp_path();
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
            {
                set_mtime(&temp, mtime);
            }
            selinux::label_as(&temp, &dest);
            changes.before_write(&dest)?;
            persist(temp, &dest)?;
        }
    }
    Ok(())
}

/// The mode to give `tracked`, meant to have `mode`, after changing its owner
/// ended with `owned`. If that failed, a set-user-ID program written by root
/// would run as root instead of as its owner: it loses the bit, with a
/// warning. Without root (`root`) the owner is the user, as for every other
/// file.
#[cfg(unix)]
fn mode_for_owner(
    tracked: &str,
    mode: u32,
    owned: Result<()>,
    root: bool
) -> u32 {
    /// The set-user-ID and set-group-ID bits.
    const SET_ID: u32 = 0o6000;
    let Err(e) = owned else {
        return mode;
    };
    if mode & SET_ID == 0 || !root {
        return mode;
    }
    eprintln!(
        "{} {tracked} is installed without its set-user-ID/set-group-ID \
         permission: {e}",
        "Warning:".yellow()
    );
    mode & !SET_ID
}

/// Gives `path` the owner and file capabilities (system scope only) and the
/// mode of `placement`.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps, unused_variables))]
fn apply_owner_and_mode(path: &Path, placement: &Placement) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Ownership first: changing it clears setuid/setgid.
        let mode = match &placement.owner {
            Some((owner, group)) => mode_for_owner(
                &placement.tracked,
                placement.mode,
                utils::set_path_owner(path, owner, group),
                utils::is_effective_root()
            ),
            None => placement.mode
        };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    // Last: a change of owner takes them away. The program still starts
    // without them, as in a filesystem that cannot hold them.
    if let Some(capabilities) = &placement.capabilities
        && let Err(e) = capabilities
            .parse::<FileCapabilities>()
            .and_then(|capabilities| Ok(capabilities.set_on(path)?))
    {
        eprintln!(
            "{} {} is installed without its capabilities ({capabilities}): {e}",
            "Warning:".yellow(),
            placement.tracked
        );
    }
    Ok(())
}

/// Where the content of `placement` is written: its destination, or next to
/// it as `<file>.zoinew` for a configuration file the administrator changed,
/// which is kept (and merged by an upgrade when it can be).
fn write_target(
    placement: &Placement,
    digest: &str,
    ctx: &PlaceContext<'_>
) -> Result<PathBuf> {
    if !placement.backup
        || !keep_modified_config(&placement.dest, digest, &placement.previous)?
    {
        return Ok(placement.dest.clone());
    }
    Ok(kept_beside(&placement.dest, ctx.pb))
}

/// Says that the changed configuration file `dest` is kept, and returns where
/// the package's version goes.
fn kept_beside(dest: &Path, pb: Option<&indicatif::ProgressBar>) -> PathBuf {
    let kept = utils::zoinew_path(dest);
    let note = format!(
        "{} Kept {} as it was changed; the package's version is saved as {}",
        "::".bold().yellow(),
        dest.display(),
        kept.display()
    );
    match pb {
        Some(p) => p.println(note),
        None => println!("{note}")
    }
    kept
}

/// Installs one pool object (`key`, read from `reader`) at every
/// destination it is mapped to.
///
/// The content is read once: it is hashed while it is written to a
/// temporary file next to the first destination, and checked against the
/// manifest before anything is put in place. Other destinations get a hard
/// link to it when they are in the store with the same mode, owner and
/// capabilities and neither is a configuration file, otherwise a copy (which
/// the kernel reflinks where the filesystem can): a hard link between the
/// store and the system, or to a file the administrator edits, would let a
/// change to one path change the other. Each copy is given its modification
/// time (files that share one by a hard link get the first one's), owner and
/// mode under its temporary name and then renamed over its destination, so a
/// destination is never seen half-written or with the wrong mode, and a symlink
/// there is replaced, never written through.
fn place_pool_object(
    reader: &mut dyn Read,
    key: &str,
    object: &PoolObject,
    ctx: &mut PlaceContext<'_>
) -> Result<()> {
    let mut targets = Vec::with_capacity(object.placements.len());
    for placement in &object.placements {
        targets.push(write_target(placement, key, ctx)?);
    }
    let Some((first, first_target)) =
        object.placements.first().zip(targets.first())
    else {
        return Ok(());
    };

    let mut primary = temp_builder().tempfile_in(parent_dir(first_target)?)?;
    {
        let mut out =
            std::io::BufWriter::with_capacity(1 << 18, primary.as_file_mut());
        let (len, hex) = calculate_reader_hash(
            &mut TeeReader {
                inner: reader,
                out: &mut out
            },
            object.algo
        )?;
        out.flush()?;
        if len != object.size {
            return Err(anyhow!(
                "Pool file size does not match manifest: {key}"
            ));
        }
        if !hex.eq_ignore_ascii_case(&object.hex) {
            return Err(anyhow!(
                "Pool file hash does not match manifest: {key}"
            ));
        }
    }
    let primary = primary.into_temp_path();
    set_mtime(&primary, ctx.mtime(first));

    // The pristine copy kept for merges is always the package's version.
    for placement in object.placements.iter().filter(|p| p.backup) {
        let orig = utils::backup_original_path(ctx.staging, &placement.dest);
        if let Some(parent) = orig.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&primary, &orig)?;
    }

    // Every other copy is made before any mode is applied: an installed
    // mode may leave the owner unable to read the file (a setuid helper is
    // 4110).
    let mut others = Vec::with_capacity(targets.len());
    for (placement, target) in object.placements.iter().zip(&targets).skip(1) {
        let dir = parent_dir(target)?;
        let linkable = placement.in_store
            && first.in_store
            && !placement.backup
            && !first.backup
            && placement.mode == first.mode
            && placement.owner == first.owner
            && placement.capabilities == first.capabilities;
        let linked = if linkable {
            temp_builder()
                .make_in(&dir, |path| fs::hard_link(&primary, path))
                .ok()
        } else {
            None
        };
        let temp = if let Some(temp) = linked {
            temp
        } else {
            let copy = temp_builder()
                .make_in(&dir, |path| fs::copy(&primary, path).map(|_| ()))?;
            set_mtime(copy.path(), ctx.mtime(placement));
            copy
        };
        others.push(temp.into_temp_path());
    }

    for ((placement, target), temp) in object
        .placements
        .iter()
        .zip(&targets)
        .zip(std::iter::once(primary).chain(others))
    {
        apply_owner_and_mode(&temp, placement)?;
        if !placement.in_store {
            selinux::label_as(&temp, target);
            ctx.changes.before_write(target)?;
        }
        persist(temp, target)?;
    }
    Ok(())
}

/// The pool key of an archive entry path (`pool/<key>`), if it is one.
fn pool_entry_key(path: &Path) -> Option<String> {
    let mut parts = path.components().filter(|c| {
        !matches!(
            c,
            Component::CurDir | Component::RootDir | Component::Prefix(_)
        )
    });
    let (Some(Component::Normal(dir)), Some(Component::Normal(name)), None) =
        (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    (dir == "pool").then(|| name.to_string_lossy().into_owned())
}

/// Streams the pool objects in `objects` out of the archive at
/// `package_file` straight into place: the second pass over a pooled
/// archive.
fn stream_pool_objects(
    package_file: &Path,
    objects: &HashMap<String, PoolObject>,
    ctx: &mut PlaceContext<'_>
) -> Result<()> {
    let file = File::open(package_file)
        .map_err(|e| anyhow!("Failed to open package archive: {e}"))?;
    let decoder = ZstdDecoder::new(file)
        .map_err(|e| anyhow!("Failed to initialize zstd decoder: {e}"))?;
    let mut archive = Archive::new(decoder);
    let mut placed: HashSet<&str> = HashSet::new();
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
            .into_owned();
        let Some(key) = pool_entry_key(&path) else {
            continue;
        };
        let Some((key, object)) = objects.get_key_value(key.as_str()) else {
            continue;
        };
        // Built archives never repeat a path.
        if !placed.insert(key.as_str()) {
            return Err(anyhow!(
                "Archive contains more than one 'pool/{key}' entry"
            ));
        }
        if !entry.header().entry_type().is_file() {
            return Err(anyhow!("Pool entry '{key}' is not a regular file"));
        }
        place_pool_object(&mut entry, key, object, ctx)?;
    }
    if let Some(missing) =
        objects.keys().find(|key| !placed.contains(key.as_str()))
    {
        return Err(anyhow!("Pool file missing: {missing}"));
    }
    Ok(())
}

/// Installs the pool objects in `objects` from an unpacked `pool/`
/// directory.
fn copy_pool_objects(
    pool_dir: &Path,
    objects: &HashMap<String, PoolObject>,
    ctx: &mut PlaceContext<'_>
) -> Result<()> {
    let mut keys: Vec<&String> = objects.keys().collect();
    keys.sort();
    for key in keys {
        let Some(object) = objects.get(key) else {
            continue;
        };
        let pool_file = utils::safe_join(pool_dir, Path::new(key))?;
        if !pool_file.is_file() {
            return Err(anyhow!("Pool file missing: {key}"));
        }
        if pool_file.metadata()?.len() != object.size {
            return Err(anyhow!(
                "Pool file size does not match manifest: {key}"
            ));
        }
        let mut reader = File::open(&pool_file)?;
        place_pool_object(&mut reader, key, object, ctx)?;
    }
    Ok(())
}

/// Installs a pooled ZPA package, using its manifest to map the pool's
/// files to their destinations.
///
/// Every check (host compatibility, admission, path collisions, conflicts)
/// runs before anything is written. Store files are written into a staging
/// directory inside the package's directory, which is renamed into place
/// once complete; files outside the store are written under a temporary
/// name next to their destination and renamed over it, and are put back as
/// they were if the install fails.
fn extract_pooled_zpa(
    source: PoolSource<'_>,
    pooled_manifest: &types::PooledZpaManifest,
    scope: types::Scope,
    metadata: &types::Package,
    sub_packages: Option<Vec<String>>,
    own_subs: &[Option<String>],
    link_bins: bool,
    pb: Option<&indicatif::ProgressBar>,
    yes: bool,
    settled: bool,
    registry_handle: &str
) -> Result<Placed> {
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
        .prefix(journal::STAGING_PREFIX)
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

    let mut owned_files = HashSet::new();
    // The packages this one takes the place of, which tell configuration
    // files nobody changed (replaced) from changed ones (kept).
    let mut before = Vec::new();
    // Relative entries are store paths, recorded by archives as
    // `${pkgstore}/...`.
    let backup_dests: HashSet<String> = metadata
        .backup
        .iter()
        .flatten()
        .map(|entry| normalize_backup_entry(entry))
        .collect();
    let mut incoming = Vec::new();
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
            owned_files.extend(manifest.installed_files.iter().cloned());
            before.push(manifest);
        }
        for old in other_layout(metadata, sub_opt, registry_handle) {
            owned_files.extend(old.installed_files.iter().cloned());
            before.push(old);
        }
        for replaced in replaced_manifests(metadata, sub_opt, scope) {
            owned_files.extend(replaced.installed_files);
        }
        before.extend(predecessors(metadata, sub_opt, registry_handle, scope));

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
                    )?,
                    link_target: None,
                    digest: Some(mapped_file.hash.clone()),
                    backup: backup_dests.contains(&mapped_file.dest)
                });
            }
            for link in &scope_mapping.symlinks {
                if link.link.starts_with("${pkgstore}") {
                    continue;
                }
                incoming.push(IncomingFile {
                    tracked: track_dest(&link.link)?,
                    path: expand_pooled_path(
                        &link.link,
                        staging_dir.path(),
                        scope
                    )?,
                    link_target: Some(link.target.clone()),
                    digest: None,
                    backup: false
                });
            }
        }
    }

    let configs = PreviousConfigs::of(&before, &backup_dests);

    // Same admission and ownership checks as the legacy `data/` layout, so
    // both archive formats behave alike.
    if writes_usrroot {
        ensure_can_write_usrroot(&metadata.name, scope)?;
    }
    check_alias_collisions(&incoming, &metadata.name)?;
    let retained = check_and_handle_file_conflicts(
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
        settled,
        pb
    )?;
    crate::stale_files::claim_files(
        crate::stale_files::claimant(
            registry_handle,
            &metadata.repo,
            &metadata.name,
            own_subs.first().and_then(Option::as_deref),
            scope
        ),
        incoming.iter().map(|file| file.path.as_path())
    );

    // The plan: every pool object with the destinations it is installed
    // at, and the mappings whose directories and links are created.
    let mut objects: HashMap<String, PoolObject> = HashMap::new();
    // The pool object planned at each destination: a path mapped twice
    // gets the last mapping, as when the files were written in turn.
    let mut planned: HashMap<PathBuf, String> = HashMap::new();
    let mut mappings: Vec<&types::ScopeMapping> = Vec::new();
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

        for mapped_file in &scope_mapping.files {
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
            let dest = expand_pooled_path(
                &mapped_file.dest,
                staging_dir.path(),
                scope
            )?;
            let tracked = track_dest(&mapped_file.dest)?;
            let in_store = mapped_file.dest.starts_with("${pkgstore}");
            let previous =
                (!in_store).then(|| configs.at(&dest)).flatten().cloned();
            let previous = previous.unwrap_or_default();
            let owner = match recorded_owner(
                mapped_file.owner.as_deref(),
                mapped_file.group.as_deref(),
                scope
            ) {
                (Some(owner), Some(group)) => {
                    Some((owner.to_string(), group.to_string()))
                }
                _ => None
            };
            if let Some(previous) =
                planned.insert(dest.clone(), mapped_file.hash.clone())
                && let Some(object) = objects.get_mut(&previous)
            {
                object.placements.retain(|p| p.dest != dest);
            }
            objects
                .entry(mapped_file.hash.clone())
                .or_insert_with(|| PoolObject {
                    algo,
                    hex: expected_hash.to_string(),
                    size: pool_entry.size,
                    placements: Vec::new()
                })
                .placements
                .push(Placement {
                    tracked: tracked.clone(),
                    dest,
                    mode: installed_mode(mapped_file.mode, scope),
                    mtime: mapped_file.mtime.and_then(|secs| {
                        UNIX_EPOCH.checked_add(Duration::from_secs(secs))
                    }),
                    owner,
                    capabilities: mapped_file
                        .capabilities
                        .clone()
                        .filter(|_| scope == types::Scope::System),
                    in_store,
                    backup: backup_dests.contains(&mapped_file.dest)
                        || previous.backup,
                    previous: previous.digests
                });
            file_digests.insert(tracked.clone(), mapped_file.hash.clone());
            installed_files.push(tracked);
        }
        for mapped_link in &scope_mapping.symlinks {
            installed_files.push(track_dest(&mapped_link.link)?);
        }
        mappings.push(scope_mapping);
    }
    objects.retain(|_, object| !object.placements.is_empty());

    // What the install changes, undone if it fails. Declared after the staging
    // directory, so it is dropped before it.
    let mut changes = Journal::open(scope)?;
    let mut files: Vec<PathBuf> = objects
        .values()
        .flat_map(|object| &object.placements)
        .filter(|placement| !placement.in_store)
        .map(|placement| placement.dest.clone())
        .collect();
    let mut dirs = Vec::new();
    for mapping in &mappings {
        for link in mapping.symlinks.iter().map(|link| &link.link) {
            if !link.starts_with("${pkgstore}") {
                files.push(expand_pooled_path(
                    link,
                    staging_dir.path(),
                    scope
                )?);
            }
        }
        for dir in mapping.dirs.iter().map(|dir| &dir.path) {
            if !dir.starts_with("${pkgstore}") {
                dirs.push(expand_pooled_path(dir, staging_dir.path(), scope)?);
            }
        }
    }
    changes.plan(&files, &dirs)?;

    // Step 1: Create directories
    for mapped_dir in mappings.iter().flat_map(|m| &m.dirs) {
        let dest_path =
            expand_pooled_path(&mapped_dir.path, staging_dir.path(), scope)?;
        // A directory that already exists (`/usr/bin`, `~/.config`, or
        // one another package created) is shared: the archive's recorded
        // mode and owner only apply to directories this install creates.
        // Older archives record every intermediate directory, so this must
        // not rely on the build having filtered them.
        let existed = fs::symlink_metadata(&dest_path).is_ok();
        fs::create_dir_all(&dest_path)?;
        if !existed && !mapped_dir.path.starts_with("${pkgstore}") {
            selinux::label(&dest_path);
        }

        #[cfg(unix)]
        {
            if !existed {
                // Ownership first: changing it clears setuid/setgid.
                let mut owned = Ok(());
                if let (Some(owner), Some(group)) = recorded_owner(
                    mapped_dir.owner.as_deref(),
                    mapped_dir.group.as_deref(),
                    scope
                ) {
                    owned = utils::set_path_owner(&dest_path, owner, group);
                }
                if let Some(mode) = mapped_dir.mode {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(
                        &dest_path,
                        fs::Permissions::from_mode(mode_for_owner(
                            &mapped_dir.path,
                            installed_mode(mode, scope),
                            owned,
                            utils::is_effective_root()
                        ))
                    )?;
                }
            }
        }
    }

    // Step 2: Install files, each pool object read once
    {
        let mut ctx = PlaceContext {
            staging: staging_dir.path(),
            pb,
            started: SystemTime::now(),
            changes: &mut changes
        };
        match source {
            PoolSource::Archive(archive) => {
                stream_pool_objects(archive, &objects, &mut ctx)?;
            }
            PoolSource::Dir(pool_dir) => {
                copy_pool_objects(pool_dir, &objects, &mut ctx)?;
            }
        }
    }

    // Step 3: Create symlinks
    for mapped_link in mappings.iter().flat_map(|m| &m.symlinks) {
        let mut dest_path =
            expand_pooled_path(&mapped_link.link, staging_dir.path(), scope)?;
        let in_store = mapped_link.link.starts_with("${pkgstore}");
        // A link in the place of a configuration file the user changed.
        if !in_store
            && let Some(previous) = configs.at(&dest_path)
            && previous.backup
            && dest_path.is_file()
            && !dest_path.is_symlink()
            && keep_modified_config(&dest_path, "", &previous.digests)?
        {
            dest_path = kept_beside(&dest_path, pb);
        }
        place_symlink(
            Path::new(&mapped_link.target),
            &dest_path,
            in_store,
            &mut changes
        )?;
    }

    // Finalize staging-to-store move
    place_version_dir(
        staging_dir.path(),
        &version_dir,
        own_subs,
        metadata
            .sub_packages
            .as_ref()
            .is_some_and(|s| !s.is_empty()),
        &store_backup_paths(metadata),
        &mut changes
    )?;
    finalize_installation(
        &version_dir,
        metadata,
        scope,
        link_bins,
        yes,
        pb,
        &mut installed_files,
        &mut changes
    )?;
    release_retained_trees(&retained);

    if let Some(p) = pb {
        p.set_position(100);
    }

    Ok(Placed {
        files: installed_files,
        digests: file_digests,
        journal: changes
    })
}

/// Moves the file or link `file` of the shared `version_dir` to `previous`, if
/// it is there.
///
/// # Errors
///
/// Returns an error if it cannot be moved.
fn move_aside(version_dir: &Path, previous: &Path, file: &Path) -> Result<()> {
    let current = version_dir.join(file);
    if !fs::symlink_metadata(&current).is_ok_and(|m| !m.is_dir()) {
        return Ok(());
    }
    let kept = previous.join(file);
    if let Some(parent) = kept.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&current, &kept)?;
    Ok(())
}

/// Copies the file `from` to `to` and waits until it is on the disk.
fn copy_synced(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to)?;
    File::options().write(true).open(to)?.sync_all()?;
    Ok(())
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

/// Gives the configuration files in the store that the user changed in the
/// package `from` to `to`, which it replaced and which an undo brought back.
/// What `to` has there goes next to them as `<file>.zoinew`.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub fn hand_back_store_configs(
    from: &types::InstallManifest,
    to: &types::InstallManifest
) -> Result<()> {
    let dir = |m: &types::InstallManifest| {
        local::get_package_version_dir(
            m.scope,
            &m.registry_handle,
            &m.repo,
            &m.name,
            &m.store_version()
        )
    };
    let both: Vec<String> = from
        .backup
        .iter()
        .chain(&to.backup)
        .flatten()
        .map(|entry| normalize_backup_entry(entry))
        .filter(|file| {
            from.installed_files.contains(file)
                && to.installed_files.contains(file)
        })
        .filter_map(|file| {
            file.strip_prefix("${pkgstore}/").map(str::to_string)
        })
        .collect();
    let from_dir = dir(from)?;
    preserve_store_backups(&from_dir, &dir(to)?, &both)?;
    for file in both {
        let _ = fs::remove_file(from_dir.join(file));
    }
    Ok(())
}

/// Returns whether a top-level version-directory file name is an install
/// manifest (current JSON or legacy YAML naming).
pub(crate) fn is_store_manifest_name(name: &str) -> bool {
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
/// linger. The previous tree is moved aside first and kept until `changes` is
/// committed, so it comes back if the install fails. Zoi's own records in the
/// old directory (this package's install manifests and the persisted
/// `package.pkg.lua`) are carried over unless the new tree ships them, so
/// they stay in place until the installer rewrites them.
///
/// Split packages (`split`) share one version directory between
/// sub-packages, which may even be installed concurrently within one
/// transaction, so it is never replaced wholesale (the same applies when the
/// directory holds another sub-package's manifest). Instead this install's
/// own previously recorded store files are moved aside and the new tree is
/// merged in, setting aside what is in the way: also what no manifest lists.
///
/// So is a directory that cannot be moved, with all of its files set aside:
/// overlayfs, the filesystem of containers and live systems, refuses to
/// rename one that is part of the image.
///
/// `own_subs` are the sub-packages whose manifests this install writes
/// (`None` for the package's main manifest).
///
/// # Errors
///
/// Returns an error if a file cannot be read or moved. Dropping `changes`
/// then puts everything back.
fn place_version_dir(
    staging: &Path,
    version_dir: &Path,
    own_subs: &[Option<String>],
    split: bool,
    backups: &[String],
    changes: &mut Journal
) -> Result<()> {
    let set_aside = |from: &Path, to: &Path| fs::rename(from, to);
    place_with(
        staging,
        version_dir,
        own_subs,
        split,
        backups,
        changes,
        &set_aside
    )
}

/// [`place_version_dir`], which moves the directory of the previous build with
/// `set_aside`.
///
/// # Errors
///
/// Returns an error if a file cannot be read or moved.
fn place_with(
    staging: &Path,
    version_dir: &Path,
    own_subs: &[Option<String>],
    split: bool,
    backups: &[String],
    changes: &mut Journal,
    set_aside: &dyn Fn(&Path, &Path) -> std::io::Result<()>
) -> Result<()> {
    selinux::label_store(staging, version_dir);
    let parent = version_dir.parent().ok_or_else(|| {
        anyhow!("Version directory has no parent: {}", version_dir.display())
    })?;
    let fresh = fs::symlink_metadata(version_dir).is_err();
    let mut change = StoreChange {
        version_dir: version_dir.to_path_buf(),
        staging: staging.to_path_buf(),
        latest: journal::latest_version(parent),
        fresh,
        holder: None,
        merged: None
    };
    if fresh && !split {
        changes.store(change)?;
        fs::rename(staging, version_dir)?;
        return Ok(());
    }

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
    if !fresh {
        // A reinstall of the same build: configuration the user changed in
        // the store must survive it.
        preserve_store_backups(version_dir, staging, backups)?;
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
    }

    let holder = Builder::new()
        .prefix(journal::HOLDER_PREFIX)
        .tempdir_in(parent)?;
    let previous = holder.path().join(journal::PREVIOUS);
    change.holder = Some(holder.path().to_path_buf());
    let mut holder = Some(holder);

    if !shared {
        for name in &carried {
            let dest = staging.join(name);
            if fs::symlink_metadata(&dest).is_err() {
                fs::copy(version_dir.join(name), &dest)?;
            }
        }
        changes.store(change.clone())?;
        // The journal removes it from here on.
        let _ = holder.take().map(tempfile::TempDir::keep);
        match set_aside(version_dir, &previous) {
            Ok(()) => {
                return fs::rename(staging, version_dir).map_err(|e| {
                    anyhow!(
                        "Failed to move the staged package into '{}': {e}",
                        version_dir.display()
                    )
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
            Err(e) => return Err(e.into())
        }
    }

    let mut own_files = Vec::new();
    for name in carried.iter().filter(|n| is_store_manifest_name(n)) {
        let Ok(installed) = local::read_store_manifest(&version_dir.join(name))
        else {
            continue;
        };
        for file in installed.installed_files {
            if let Some(rel) = file.strip_prefix("${pkgstore}/")
                && let Ok(path) = utils::safe_join(version_dir, Path::new(rel))
                && let Ok(rel) = path.strip_prefix(version_dir)
            {
                own_files.push(rel.to_path_buf());
            }
        }
    }
    let mut merged = Merged::default();
    for entry in WalkDir::new(staging).min_depth(1) {
        let entry = entry?;
        let file = entry.path().strip_prefix(staging)?.to_path_buf();
        if !entry.file_type().is_dir() {
            merged.added.push(file);
        } else if fs::symlink_metadata(version_dir.join(&file)).is_err() {
            merged.created.push(file);
        }
    }
    let new_files = merged.added.clone();
    let new_dirs = merged.created.clone();
    if shared {
        // The installer writes these in place once the files are there.
        fs::create_dir(&previous)?;
        for name in &carried {
            copy_synced(&version_dir.join(name), &previous.join(name))?;
        }
        merged.added.extend(own_manifests.iter().map(PathBuf::from));
        change.merged = Some(merged);
        changes.store(change)?;
    } else {
        // It could not be moved. What the journal says so far takes
        // `previous` for all of it, so that is only created after this.
        // The new tree has the files that are carried over.
        for entry in WalkDir::new(version_dir).min_depth(1) {
            let entry = entry?;
            if !entry.file_type().is_dir() {
                let file = entry.path().strip_prefix(version_dir)?;
                own_files.push(file.to_path_buf());
            }
        }
        change.merged = Some(merged);
        changes.store(change)?;
        fs::create_dir(&previous)?;
    }
    // The journal removes it from here on.
    let _ = holder.take().map(tempfile::TempDir::keep);

    fs::create_dir_all(version_dir)?;
    for file in own_files.iter().chain(&new_files) {
        move_aside(version_dir, &previous, file)?;
    }
    for dir in &new_dirs {
        fs::create_dir_all(version_dir.join(dir))?;
    }
    for file in &new_files {
        let dest = version_dir.join(file);
        fs::rename(staging.join(file), &dest).map_err(|e| {
            anyhow!("Failed to install '{}': {e}", dest.display())
        })?;
    }
    Ok(())
}

/// The installed packages that sub-package `sub` of `metadata` replaces (its
/// `replaces` entries, within their version ranges). Their files become this
/// package's own: installing over them is not a conflict, and their recorded
/// digests tell changed configuration files from untouched ones.
pub(crate) fn replaced_manifests(
    metadata: &types::Package,
    sub: Option<&str>,
    scope: types::Scope
) -> Vec<types::InstallManifest> {
    if metadata.replaces_for(sub).is_empty() {
        return Vec::new();
    }
    let installed =
        local::get_installed_manifests_in_scope(scope).unwrap_or_default();
    replaced_among(metadata, sub, &installed.iter())
        .into_iter()
        .cloned()
        .collect()
}

/// [`replaced_manifests`] among `installed`, those of one scope.
pub(crate) fn replaced_among<'a>(
    metadata: &types::Package,
    sub: Option<&str>,
    installed: &(impl Iterator<Item = &'a types::InstallManifest> + Clone)
) -> Vec<&'a types::InstallManifest> {
    metadata
        .replaces_for(sub)
        .iter()
        .filter_map(|e| zoi_resolver::moved::PackageMatcher::parse(e).ok())
        .flat_map(|matcher| {
            installed
                .clone()
                .filter(|m| {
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
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The builds of `metadata`'s own package that sub-package `sub` takes files
/// of when it is not laid out as they are: the package in one piece, from
/// before it was split, or its pieces, when an undo puts it back together
/// (see [`crate::split`]).
fn other_layout(
    metadata: &types::Package,
    sub: Option<&str>,
    registry_handle: &str
) -> Vec<types::InstallManifest> {
    if sub.is_none() {
        return crate::split::pieces_before(metadata, registry_handle);
    }
    let version = zoi_core::version::file_version(
        metadata.epoch,
        metadata.version.as_deref().unwrap_or_default(),
        &metadata.revision
    );
    crate::split::whole_before(metadata, registry_handle, sub, &version)
        .into_iter()
        .collect()
}

/// The installed packages whose configuration files and services `metadata`
/// takes over, besides its own earlier build: those it replaces with any of its
/// sub-packages (a file can move to one that is only needed by the one that
/// replaces the package), and one that replaced it, with all of its
/// sub-packages, when an undo brings it back.
pub(crate) fn predecessors(
    metadata: &types::Package,
    sub: Option<&str>,
    registry_handle: &str,
    scope: types::Scope
) -> Vec<types::InstallManifest> {
    let replaces = zoi_resolver::moved::replaces_entries(metadata);
    let version = metadata.version.as_deref().unwrap_or_default();
    let mut found =
        local::get_installed_manifests_in_scope(scope).unwrap_or_default();
    let id = |m: &types::InstallManifest| {
        (m.registry_handle.clone(), m.repo.clone(), m.name.clone())
    };
    let successors: HashSet<_> = found
        .iter()
        .filter(|m| {
            m.replaces
                .iter()
                .flatten()
                .filter_map(|e| {
                    zoi_resolver::moved::PackageMatcher::parse(e).ok()
                })
                .any(|matcher| {
                    matcher.names(
                        registry_handle,
                        Some(&metadata.repo),
                        &metadata.name,
                        sub
                    ) && crate::pubgrub::version_in_range(
                        version,
                        matcher.version_req.as_deref()
                    )
                })
        })
        .map(id)
        .collect();
    found.retain(|m| {
        replaces.iter().any(|entry| {
            entry.matcher.names(
                &m.registry_handle,
                Some(&m.repo),
                &m.name,
                m.sub_package.as_deref()
            ) && crate::pubgrub::version_in_range(
                &m.version,
                entry.matcher.version_req.as_deref()
            )
        }) || successors.contains(&id(m))
    });
    found
}

/// A configuration file as the packages before this one had it.
#[derive(Default, Clone)]
struct PreviousConfig {
    /// The digests of what they installed.
    digests: Vec<String>,
    /// Whether one of them listed it in `backup`.
    backup: bool
}

/// The files outside the store that packages before this one installed and
/// that are configuration files for them or for this one, by where they
/// really are: a link to a directory gives a file more than one path.
#[derive(Default)]
struct PreviousConfigs {
    /// The files.
    files: HashMap<PathBuf, PreviousConfig>,
    /// Their names, which most other files do not have.
    names: HashSet<std::ffi::OsString>
}

impl PreviousConfigs {
    /// Those of `packages`, for a package whose `backup` files are `own`.
    fn of(packages: &[types::InstallManifest], own: &HashSet<String>) -> Self {
        let name = |file: &str| {
            Path::new(file)
                .file_name()
                .map(std::ffi::OsStr::to_os_string)
        };
        let backups = |package: &types::InstallManifest| -> HashSet<String> {
            let files = package.backup.iter().flatten();
            files.map(|file| normalize_backup_entry(file)).collect()
        };
        // Finding out where a file really is takes long for all of them.
        let names: HashSet<_> = packages
            .iter()
            .flat_map(backups)
            .chain(own.iter().cloned())
            .filter_map(|file| name(&file))
            .collect();
        let mut found: HashMap<PathBuf, PreviousConfig> = HashMap::new();
        for package in packages {
            let backups = backups(package);
            for file in &package.installed_files {
                if file.starts_with("${pkgstore}")
                    || !name(file).is_some_and(|name| names.contains(&name))
                {
                    continue;
                }
                let Ok(path) = utils::expand_placeholders(
                    file,
                    Path::new(""),
                    package.scope
                ) else {
                    continue;
                };
                let config =
                    found.entry(real_location(Path::new(&path))).or_default();
                config.backup |= backups.contains(file);
                config.digests.extend(
                    package
                        .file_digests
                        .as_ref()
                        .and_then(|digests| digests.get(file))
                        .cloned()
                );
            }
        }
        Self {
            files: found,
            names
        }
    }

    /// The one at `path`.
    fn at(&self, path: &Path) -> Option<&PreviousConfig> {
        if self.files.is_empty() || !self.names.contains(path.file_name()?) {
            return None;
        }
        self.files.get(&real_location(path))
    }
}

/// Whether a configuration (`backup`) file at `dest` must be kept instead of
/// overwritten, because it is not what the package last installed there.
///
/// Kept: a symlink or other non-regular file (an administrator's
/// `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf`), or a file
/// whose content is neither the incoming version (`new_digest`) nor the one
/// of those (`previous`) recorded when this package, or one it takes the
/// place of, last installed it. A file
/// with no recorded digest is kept unless it already matches, as pacman
/// keeps an existing file it did not install. Overwritten: no file yet, or
/// one the package installed and nobody changed.
fn keep_modified_config(
    dest: &Path,
    new_digest: &str,
    previous: &[String]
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
    for digest in previous {
        if matches(digest)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Expands placeholders in a pooled path to their absolute filesystem paths.
pub(crate) fn expand_pooled_path(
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

    /// Configuration files that only `sub_backup` names count for the
    /// sub-packages being installed.
    #[test]
    fn backup_is_that_of_the_installed_sub_packages() {
        let package = types::Package {
            sub_packages: Some(vec!["main".to_string(), "docs".to_string()]),
            backup: Some(vec!["etc/shared".to_string()]),
            sub_backup: Some(HashMap::from([(
                "main".to_string(),
                vec!["etc/main".to_string()]
            )])),
            ..types::Package::default()
        };
        let narrowed = |subs: &[&str]| {
            let subs: Vec<Option<String>> =
                subs.iter().map(|sub| Some((*sub).to_string())).collect();
            let mut metadata = package.clone();
            narrow_backup_to_subs(&mut metadata, &subs);
            metadata.backup.unwrap_or_default()
        };
        assert_eq!(narrowed(&["main"]), ["etc/main"]);
        assert_eq!(narrowed(&["docs"]), ["etc/shared"]);
        assert_eq!(narrowed(&["main", "docs"]), ["etc/main", "etc/shared"]);
    }

    /// A set-user-ID program whose owner could not be set must not end up
    /// running as root.
    #[test]
    #[cfg(unix)]
    fn set_id_bits_need_the_right_owner() {
        let failed = || Err(anyhow!("no such user"));
        assert_eq!(mode_for_owner("f", 0o4755, Ok(()), true), 0o4755);
        assert_eq!(mode_for_owner("f", 0o4755, failed(), true), 0o755);
        assert_eq!(mode_for_owner("f", 0o2750, failed(), true), 0o750);
        assert_eq!(mode_for_owner("f", 0o1777, failed(), true), 0o1777);
        assert_eq!(mode_for_owner("f", 0o4755, failed(), false), 0o4755);
    }

    /// An application the user installed is not replaced; the link of an
    /// earlier install is.
    #[test]
    #[cfg(unix)]
    fn only_links_make_way_for_an_application() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = dir.path().join("Foo.app");
        assert!(make_way_for_app_link(&app).expect("nothing there"));

        std::os::unix::fs::symlink("elsewhere", &app).expect("symlink");
        assert!(make_way_for_app_link(&app).expect("a link"));
        assert!(fs::symlink_metadata(&app).is_err());

        fs::create_dir(&app).expect("mkdir");
        fs::write(app.join("data"), "mine").expect("write");
        assert!(!make_way_for_app_link(&app).expect("an application"));
        assert!(app.join("data").exists());
    }

    /// A split package's store directory with a file of the sub-package
    /// being reinstalled, one of another, and a link that an install which
    /// was killed left behind; and the staged new build.
    #[cfg(unix)]
    fn shared_store(root: &Path) -> (PathBuf, PathBuf) {
        let version_dir = root.join("1.0-1");
        let staging = root.join("staging");
        for dir in [&version_dir, &staging] {
            fs::create_dir_all(dir.join("bin")).expect("mkdir");
        }
        fs::write(version_dir.join("bin/tool"), "old").expect("write");
        fs::write(version_dir.join("bin/other"), "other").expect("write");
        fs::write(staging.join("bin/tool"), "new").expect("write");
        fs::create_dir(staging.join("share")).expect("mkdir");
        fs::write(staging.join("share/new"), "new").expect("write");
        for dir in [&version_dir, &staging] {
            std::os::unix::fs::symlink("tool", dir.join("bin/alias"))
                .expect("symlink");
        }
        (staging, version_dir)
    }

    #[test]
    #[cfg(unix)]
    fn a_sub_package_is_merged_over_leftovers() {
        let root = tempfile::tempdir().expect("tempdir");
        let (staging, version_dir) = shared_store(root.path());
        let subs = [Some("main".to_string())];
        let mut changes = Journal::default();
        place_version_dir(
            &staging,
            &version_dir,
            &subs,
            true,
            &[],
            &mut changes
        )
        .expect("a leftover link is replaced");
        changes.commit();
        let read = |file: &str| fs::read_to_string(version_dir.join(file)).ok();
        assert_eq!(read("bin/tool").as_deref(), Some("new"));
        assert_eq!(read("bin/alias").as_deref(), Some("new"));
        assert_eq!(read("bin/other").as_deref(), Some("other"));
        assert_eq!(read("share/new").as_deref(), Some("new"));
    }

    #[test]
    #[cfg(unix)]
    fn a_failed_sub_package_install_restores_the_store() {
        let root = tempfile::tempdir().expect("tempdir");
        let (staging, version_dir) = shared_store(root.path());
        let subs = [Some("main".to_string())];
        let mut changes = Journal::default();
        place_version_dir(
            &staging,
            &version_dir,
            &subs,
            true,
            &[],
            &mut changes
        )
        .expect("placed");
        // Not committed: the install failed later on.
        drop(changes);
        let read = |file: &str| fs::read_to_string(version_dir.join(file)).ok();
        assert_eq!(read("bin/tool").as_deref(), Some("old"));
        assert_eq!(read("bin/alias").as_deref(), Some("old"));
        assert_eq!(read("bin/other").as_deref(), Some("other"));
        assert!(!version_dir.join("share").exists());
    }

    /// As on overlayfs: what the previous build had is gone anyway, or back if
    /// the install fails.
    #[test]
    fn a_directory_that_cannot_be_moved_is_replaced() {
        for fails in [false, true] {
            let root = tempfile::tempdir().expect("tempdir");
            let staging = root.path().join(".tmp-install-x");
            let version_dir = root.path().join("1.0-1");
            for dir in [&staging, &version_dir] {
                fs::create_dir_all(dir.join("bin")).expect("mkdir");
            }
            let manifest = local::manifest_filename(None);
            for (file, text) in [
                ("bin/tool", "old"),
                ("bin/gone", "old"),
                (manifest.as_str(), "{}")
            ] {
                fs::write(version_dir.join(file), text).expect("write");
            }
            fs::write(staging.join("bin/tool"), "new").expect("write");
            fs::write(staging.join("added"), "new").expect("write");
            let mut changes = Journal::default();
            place_with(
                &staging,
                &version_dir,
                &[None],
                false,
                &[],
                &mut changes,
                &|_, _| Err(std::io::ErrorKind::CrossesDevices.into())
            )
            .expect("placed");
            if !fails {
                changes.commit();
            }
            drop(changes);
            let read =
                |file: &str| fs::read_to_string(version_dir.join(file)).ok();
            let expected = if fails {
                [Some("old"), Some("old"), None, Some("{}")]
            } else {
                [Some("new"), None, Some("new"), Some("{}")]
            };
            let found =
                ["bin/tool", "bin/gone", "added", manifest.as_str()].map(read);
            assert_eq!(found.each_ref().map(Option::as_deref), expected);
        }
    }

    #[test]
    fn a_retained_module_tree_is_replaceable_by_its_kernel() {
        let root = tempfile::tempdir().expect("temp dir");
        let tree = root.path().join("usr/lib/modules/6.12.1-zoi");
        let kernel_dir = tree.join("kernel/fs");
        fs::create_dir_all(&kernel_dir).expect("tree");
        let module = kernel_dir.join("ext4.ko.zst");
        fs::write(&module, b"module").expect("module");
        let marker = tree.join(RETAINED_MARKER);
        fs::write(&marker, b"retained").expect("marker");
        // Another kernel's tree, not retained: a stray file as before.
        let other = root.path().join("usr/lib/modules/6.13.0-zoi/modules.dep");
        fs::create_dir_all(other.parent().expect("parent")).expect("other");
        fs::write(&other, b"dep").expect("other file");

        assert_eq!(retained_module_marker(&module), Some(marker.clone()));
        assert_eq!(retained_module_marker(&other), None);
        assert_eq!(retained_module_marker(&root.path().join("etc/x")), None);

        // Without `--yes`, a stray file would need confirmation; the
        // retained tree's files go through without one.
        let incoming = [IncomingFile {
            tracked: "${usrroot}/usr/lib/modules/6.12.1-zoi/kernel/fs/ext4.ko.\
                      zst"
            .to_string(),
            path: module,
            link_target: None,
            digest: None,
            backup: false
        }];
        let markers = check_and_handle_file_conflicts(
            &incoming,
            &HashSet::new(),
            None,
            false,
            false,
            None
        )
        .expect("not a conflict");
        assert_eq!(markers, vec![marker.clone()]);

        release_retained_trees(&markers);
        assert!(!marker.exists(), "the tree is the package's now");
        assert!(tree.join("kernel/fs/ext4.ko.zst").is_file());
    }

    /// A pool object holding `content`, placed at `placements`.
    fn object(content: &[u8], placements: Vec<Placement>) -> PoolObject {
        let digest = zoi_core::hash::bytes_digest(content);
        let (algo, hex) =
            zoi_core::hash::parse_digest(&digest).expect("digest");
        PoolObject {
            algo,
            hex: hex.to_string(),
            size: content.len() as u64,
            placements
        }
    }

    /// A placement at `dest` with `mode`.
    fn placement(dest: PathBuf, mode: u32, in_store: bool) -> Placement {
        Placement {
            tracked: dest.to_string_lossy().to_string(),
            dest,
            mode,
            mtime: None,
            owner: None,
            capabilities: None,
            in_store,
            backup: false,
            previous: Vec::new()
        }
    }

    /// Places `object` from `content` with no previous install.
    fn place(
        staging: &Path,
        content: &[u8],
        object: &PoolObject,
        changes: &mut Journal
    ) -> Result<()> {
        let mut ctx = PlaceContext {
            staging,
            pb: None,
            started: SystemTime::now(),
            changes
        };
        let mut reader: &[u8] = content;
        place_pool_object(&mut reader, "key", object, &mut ctx)
    }

    #[test]
    fn pool_objects_are_checked_before_anything_is_placed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("bin/tool");
        let wrong =
            object(b"expected", vec![placement(dest.clone(), 0o755, false)]);
        let mut changes = Journal::default();
        let err = place(dir.path(), b"tampered", &wrong, &mut changes)
            .expect_err("the content does not match its digest");
        assert!(err.to_string().contains("does not match"), "{err}");
        assert!(fs::symlink_metadata(&dest).is_err());
        let left: Vec<_> = fs::read_dir(dir.path().join("bin"))
            .expect("read_dir")
            .collect();
        assert!(left.is_empty(), "temporary files left behind: {left:?}");
    }

    #[test]
    #[cfg(unix)]
    fn duplicate_content_is_linked_only_inside_the_store() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        let system = dir.path().join("system");
        let content = b"same bytes";
        let obj = object(
            content,
            vec![
                placement(store.join("a"), 0o644, true),
                placement(store.join("b"), 0o644, true),
                placement(store.join("c"), 0o755, true),
                placement(system.join("d"), 0o644, false),
                // One inode has one set of capabilities. (Without the right
                // to set them it is installed all the same.)
                Placement {
                    capabilities: Some("cap_net_raw=ep".to_string()),
                    ..placement(store.join("e"), 0o644, true)
                },
            ]
        );
        let mut changes = Journal::default();
        place(&store, content, &obj, &mut changes).expect("placed");
        changes.commit();
        let ino = |name: &Path| fs::metadata(name).expect("metadata").ino();
        assert_eq!(ino(&store.join("a")), ino(&store.join("b")));
        assert_ne!(ino(&store.join("a")), ino(&store.join("c")));
        assert_ne!(ino(&store.join("a")), ino(&system.join("d")));
        assert_ne!(ino(&store.join("a")), ino(&store.join("e")));
        for name in [store.join("c"), system.join("d")] {
            assert_eq!(fs::read(&name).expect("read"), content);
        }
        let mode = |name: &Path| fs::metadata(name).expect("m").mode() & 0o7777;
        assert_eq!(mode(&store.join("c")), 0o755);
        assert_eq!(mode(&system.join("d")), 0o644);
    }

    #[test]
    fn installed_files_keep_the_times_the_archive_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let at = |secs| Some(UNIX_EPOCH + Duration::from_secs(secs));
        let modified = |path: &Path| {
            fs::metadata(path)
                .and_then(|m| m.modified())
                .expect("modified")
        };
        let [first, second, plain] =
            ["first", "second", "plain"].map(|name| dir.path().join(name));
        let content = b"same bytes";
        let obj = object(
            content,
            vec![
                Placement {
                    mtime: at(1_700_000_000),
                    ..placement(first.clone(), 0o444, false)
                },
                Placement {
                    mtime: at(1_700_000_005),
                    ..placement(second.clone(), 0o644, false)
                },
                placement(plain.clone(), 0o644, false),
            ]
        );
        let mut changes = Journal::default();
        place(dir.path(), content, &obj, &mut changes).expect("placed");
        changes.commit();
        assert_eq!(Some(modified(&first)), at(1_700_000_000));
        assert_eq!(Some(modified(&second)), at(1_700_000_005));
        // Without a recorded time: when the install started.
        assert!(modified(&plain) > modified(&second));
    }

    #[test]
    fn a_failed_install_puts_the_system_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        let replaced = dir.path().join("etc/existing");
        let created = dir.path().join("etc/new");
        fs::create_dir_all(dir.path().join("etc")).expect("mkdir");
        fs::write(&replaced, "old").expect("write");
        {
            let mut changes = Journal::default();
            let obj = object(
                b"new",
                vec![
                    placement(replaced.clone(), 0o644, false),
                    placement(created.clone(), 0o644, false),
                ]
            );
            place(&store, b"new", &obj, &mut changes).expect("placed");
            assert_eq!(fs::read(&replaced).expect("read"), b"new");
            // Dropped without `commit`: the install failed later on.
        }
        assert_eq!(fs::read(&replaced).expect("read"), b"old");
        assert!(fs::symlink_metadata(&created).is_err());
        let left: Vec<_> = fs::read_dir(dir.path().join("etc"))
            .expect("read_dir")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");

        // Once committed, the changes stay and nothing else is left.
        let mut changes = Journal::default();
        let obj =
            object(b"new", vec![placement(replaced.clone(), 0o644, false)]);
        place(&store, b"new", &obj, &mut changes).expect("placed");
        changes.commit();
        drop(changes);
        assert_eq!(fs::read(&replaced).expect("read"), b"new");
        assert_eq!(
            fs::read_dir(dir.path().join("etc"))
                .expect("read_dir")
                .count(),
            1
        );
    }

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
            path: root.join(rel),
            link_target: None,
            digest: None,
            backup: false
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
            !keep_modified_config(&passwd, &digest_of(&incoming), &[])
                .expect("check")
        );

        // Exactly what the package installed last time.
        fs::write(&passwd, "root:x:0:0::/root:/bin/bash\n").expect("write");
        let previous = digest_of(&passwd);
        assert!(
            !keep_modified_config(
                &passwd,
                &digest_of(&incoming),
                std::slice::from_ref(&previous)
            )
            .expect("check")
        );

        // Already the incoming version.
        fs::copy(&incoming, &passwd).expect("copy");
        assert!(
            !keep_modified_config(&passwd, &digest_of(&incoming), &[])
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
                std::slice::from_ref(&previous)
            )
            .expect("check")
        );
        // Not installed by this package, and different.
        assert!(
            keep_modified_config(&passwd, &digest_of(&incoming), &[])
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
            keep_modified_config(&resolv, &digest_of(&incoming), &[])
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
