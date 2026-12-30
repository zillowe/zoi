//! Implementation of the `cache` command for managing the local package cache.

use std::fs;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::{cache, transaction};

/// Adds files to the local archive cache.
///
/// # Errors
///
/// Returns an error if the archive cache root cannot be determined or if
/// copying files fails.
///
/// # Panics
///
/// This function does not explicitly panic.
pub fn add(files: &[PathBuf]) -> Result<()> {
    let archive_cache_root = cache::get_archive_cache_root()?;
    fs::create_dir_all(&archive_cache_root)?;

    for file in files {
        if !file.exists() {
            eprintln!(
                "{}: File not found: {}",
                "Error".red().bold(),
                file.display()
            );
            continue;
        }
        if !file.is_file() {
            eprintln!(
                "{}: Not a file: {}",
                "Error".red().bold(),
                file.display()
            );
            continue;
        }

        let filename = file
            .file_name()
            .ok_or_else(|| anyhow!("Invalid filename"))?;
        let dest_path = archive_cache_root.join(filename);

        println!("Adding {} to cache...", filename.to_string_lossy().cyan());
        // Before the archive, so it is never taken for one that was
        // downloaded, which is deleted once it is old.
        fs::write(transaction::old_archives::added_note(&dest_path), "")?;
        fs::copy(file, &dest_path)?;
    }

    Ok(())
}

/// Clears the entire Zoi cache, and the packages kept from `zoi exec` and
/// `zoi shell -p`.
///
/// # Errors
///
/// Returns an error if the cache clearing operation fails, or another Zoi
/// process holds the store lock while kept packages are to be removed.
///
/// # Panics
///
/// This function does not explicitly panic.
pub fn clear(dry_run: bool) -> Result<()> {
    if dry_run {
        println!("{} Cleaning cache (Dry-run)...", "::".bold().yellow());
    } else {
        println!("{} Cleaning cache...", "::".bold().blue());
    }
    super::ephemeral::clear(dry_run)?;
    crate::pkg::cache::clear(dry_run)?;
    if !dry_run {
        println!("{}", "Cache cleaned successfully.".green());
    }
    Ok(())
}

/// The leftover directories in the package stores this user may write to, and
/// the scope of each.
///
/// # Errors
///
/// Returns an error if an interrupted transaction still needs them, or the
/// store cannot be determined.
fn leftovers() -> Result<Vec<(PathBuf, crate::pkg::types::Scope)>> {
    use crate::pkg::types::Scope;
    use crate::pkg::uninstall::leftovers;
    use crate::pkg::{install, utils};

    if !transaction::interrupted()?.is_empty() {
        return Err(anyhow!(
            "A package transaction was interrupted, and undoing it may need \
             what it left in the store. Run `zoi transaction undo` or `zoi \
             transaction commit` first."
        ));
    }
    let mut found = Vec::new();
    for scope in [Scope::User, Scope::System, Scope::Project] {
        if utils::system_scope_needs_escalation(scope)
            || zoi_core::utils::has_no_place(scope)
        {
            continue;
        }
        if install::journal::is_waiting(scope) {
            return Err(anyhow!(
                "An install into the {scope} store is running or was \
                 interrupted, and what it left there is needed to finish or \
                 undo it. The next `zoi install` undoes an interrupted one."
            ));
        }
        found.extend(
            leftovers::find(scope)?.into_iter().map(|dir| (dir, scope))
        );
    }
    Ok(found)
}

/// What [`clear_store`] would remove, as `--dry-run --json` prints it.
///
/// # Errors
///
/// Returns an error if an interrupted transaction still needs it, or the
/// store cannot be determined.
pub fn store_plan() -> Result<serde_json::Value> {
    let mut total = 0;
    let leftovers: Vec<serde_json::Value> = leftovers()?
        .into_iter()
        .map(|(dir, scope)| {
            let bytes = crate::pkg::uninstall::leftovers::size(&dir);
            total += bytes;
            serde_json::json!({
                "path": dir,
                "scope": format!("{scope:?}").to_lowercase(),
                "bytes": bytes
            })
        })
        .collect();
    Ok(serde_json::json!({
        "schema": "zoi.leftovers.v1",
        "leftovers": leftovers,
        "total": total
    }))
}

/// Removes leftover directories from the package store: versions without an
/// install manifest and the staging directories of interrupted installs (see
/// `zoi_uninstall::leftovers`). Installed packages, the versions kept for
/// `zoi rollback` and the cache are not touched.
///
/// The system store is only cleaned by who may write to it.
///
/// # Errors
///
/// Returns an error if an interrupted transaction still needs them, the
/// store cannot be determined, or a directory cannot be removed.
pub fn clear_store(dry_run: bool) -> Result<()> {
    use crate::pkg::uninstall::leftovers;
    use crate::pkg::utils;

    let mut count = 0_usize;
    let mut bytes = 0;
    let mut failed = 0_usize;
    for (dir, _) in leftovers()? {
        let size = leftovers::size(&dir);
        if dry_run {
            println!("Would remove {}", dir.display());
        } else if let Err(e) = leftovers::remove(&dir) {
            eprintln!(
                "{}: Could not remove {}: {e}",
                "Error".red().bold(),
                dir.display()
            );
            failed += 1;
            continue;
        } else {
            println!("Removed {}", dir.display());
        }
        count += 1;
        bytes += size;
    }
    if failed > 0 {
        return Err(anyhow!(
            "{failed} leftover directories could not be removed."
        ));
    }
    if count == 0 {
        println!("{}", "Nothing is left over in the store.".green());
    } else {
        println!(
            "{} {count} leftover directories, {}",
            "::".bold().blue(),
            utils::format_bytes(bytes)
        );
    }
    Ok(())
}

/// Lists files in the local archive cache, then the size of all of Zoi's
/// caches: the archives, and the rest of its cache directory (package
/// definitions, manual pages fetched from a registry, debug info...).
///
/// As root this also lists the system-wide archive cache that
/// `zoi system distro build` and other sysroot installs use.
///
/// # Errors
///
/// Returns an error if the archive cache root cannot be determined or if
/// reading the directory fails.
pub fn list() -> Result<()> {
    let dirs = cache::archive_cache_dirs()?;
    let mut total = 0;
    let mut archive_bytes = 0;
    for (i, dir) in dirs.iter().enumerate() {
        if i > 0 {
            println!();
        }
        let (count, bytes) = list_dir(dir, dirs.len() > 1)?;
        total += count;
        archive_bytes += bytes;
    }
    if dirs.len() > 1 && total > 0 {
        println!(
            "\nTotal: {total} archives, {}",
            crate::pkg::utils::format_bytes(archive_bytes)
        );
    }

    // Everything under the cache root (the user's archive cache is inside
    // it), plus the archive caches that live elsewhere.
    let root = cache::get_cache_root()?;
    let mut all = dir_size(&root);
    for dir in &dirs {
        if !dir.starts_with(&root) {
            all += dir_size(dir);
        }
    }
    let other = all.saturating_sub(archive_bytes);
    println!(
        "\n{} Zoi's caches: {} ({} archives, {} other: package definitions, \
         manual pages, debug info and the like)",
        "::".bold().blue(),
        crate::pkg::utils::format_bytes(all).bold(),
        crate::pkg::utils::format_bytes(archive_bytes),
        crate::pkg::utils::format_bytes(other)
    );
    if let Some(dir) = super::ephemeral::kept_dir() {
        println!(
            "{} Packages kept from `zoi exec` and `zoi shell -p`: {}",
            "::".bold().blue(),
            crate::pkg::utils::format_bytes(dir_size(&dir)).bold()
        );
    }
    Ok(())
}

/// The size of the files under `dir` (0 when it does not exist), without
/// following symbolic links.
fn dir_size(dir: &std::path::Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Lists the archives in one cache directory and returns how many there are
/// and their size.
fn list_dir(dir: &std::path::Path, show_path: bool) -> Result<(usize, u64)> {
    if show_path {
        println!(
            "{} Archives in {}:",
            "::".bold().blue(),
            dir.display().to_string().cyan()
        );
    } else {
        println!("{} Archives in local cache:", "::".bold().blue());
    }
    if !dir.exists() {
        println!("Cache is empty.");
        return Ok((0, 0));
    }

    let mut count = 0;
    let mut bytes = 0;
    let mut entries: Vec<_> =
        fs::read_dir(dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let filename = entry.file_name().to_string_lossy().to_string();
        let size = fs::metadata(&path)?.len();
        bytes += size;
        // Notes about the archive next to it.
        if path.extension().is_some_and(|ext| {
            ["added", "hash", "rebuilt"].iter().any(|own| ext == *own)
        }) {
            continue;
        }
        let is_partial = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("part"));
        let note = if is_partial {
            " (incomplete download)".dimmed().to_string()
        } else {
            String::new()
        };
        println!(
            "  - {:<40} ({}){note}",
            filename.cyan(),
            crate::pkg::utils::format_bytes(size)
        );
        count += 1;
    }

    let size = crate::pkg::utils::format_bytes(bytes);
    if count == 0 {
        println!("No archives found in cache.");
    } else if !show_path {
        println!("\nTotal: {count} archives, {size}");
    } else {
        println!("{count} archives, {size}");
    }
    Ok((count, bytes))
}

/// Adds a new cache mirror URL.
///
/// # Errors
///
/// Returns an error if the mirror cannot be added to the configuration.
///
/// # Panics
///
/// This function does not explicitly panic.
pub fn add_mirror(url: &str) -> Result<()> {
    // Archives are fetched from `<mirror>/<file>`, so a mirror is an HTTP(S)
    // base URL with a host.
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .map(|rest| rest.split('/').next().unwrap_or_default());
    if host.is_none_or(|host| {
        host.is_empty() || host.contains(char::is_whitespace)
    }) {
        return Err(anyhow::anyhow!(
            "'{url}' is not a mirror URL: use an http:// or https:// base \
             URL, such as https://mirror.example.org/zoi"
        ));
    }
    crate::pkg::config::add_cache_mirror(url)?;
    println!("Added cache mirror '{}'.", url.cyan());
    Ok(())
}

/// Removes a cache mirror URL.
///
/// # Errors
///
/// Returns an error if the mirror cannot be removed from the configuration.
///
/// # Panics
///
/// This function does not explicitly panic.
pub fn remove_mirror(url: &str) -> Result<()> {
    crate::pkg::config::remove_cache_mirror(url)?;
    println!("Removed cache mirror '{}'.", url.cyan());
    Ok(())
}

/// Lists all configured cache mirror URLs.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read.
///
/// # Panics
///
/// This function does not explicitly panic.
pub fn list_mirrors() -> Result<()> {
    let config = crate::pkg::config::read_config()?;
    if config.cache_mirrors.is_empty() {
        println!("No cache mirrors configured.");
        return Ok(());
    }

    println!("{} Configured cache mirrors:", "::".bold().blue());
    for mirror in &config.cache_mirrors {
        println!("  - {}", mirror.cyan());
    }
    Ok(())
}
