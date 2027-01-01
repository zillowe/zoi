//! Searching for packages that provide a specific file or command.

use anyhow::{Result, bail};
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, ContentArrangement, Table};

use crate::pkg::{config, db};

/// How well a matched path names what a package provides, for picking one
/// of several spellings of the same file: an absolute path best, then a
/// store path (`${pkgstore}/usr/bin/x`), then a bare command (`bin/x`).
fn path_rank(path: &str) -> u8 {
    if path.starts_with('/') {
        0
    } else if path.starts_with("${") {
        1
    } else {
        2
    }
}

/// One row per package and provided file: a command matches by its `bins`
/// entry (`bin/x`), its recorded file (`${pkgstore}/usr/bin/x`) and that
/// file's installed path (`/usr/bin/x`), which are the same thing.
fn dedup_matches(
    results: Vec<(crate::pkg::types::Package, String)>
) -> Vec<(crate::pkg::types::Package, String)> {
    let mut best: std::collections::BTreeMap<
        (Option<String>, String, String, Option<String>, String),
        (crate::pkg::types::Package, String)
    > = std::collections::BTreeMap::new();
    for (pkg, path) in results {
        let name = path.rsplit('/').next().unwrap_or(&path);
        let is_command = path.starts_with("bin/")
            || path.contains("/bin/")
            || path.contains("/sbin/");
        let file = if is_command {
            format!("command:{name}")
        } else {
            // `${pkgstore}/usr/share/x` and `/usr/share/x` are one file.
            path.split_once('}')
                .map_or(path.as_str(), |(_, rest)| rest)
                .to_string()
        };
        let key = (
            pkg.registry_handle.clone(),
            pkg.name.clone(),
            pkg.repo.clone(),
            pkg.sub_package.clone(),
            file
        );
        let better = best
            .get(&key)
            .is_none_or(|(_, kept)| path_rank(&path) < path_rank(kept));
        if better {
            best.insert(key, (pkg, path));
        }
    }
    best.into_values().collect()
}

/// The packages of the registries in use that have the command or file
/// `term`, each with the path, and whether file lists that were not searched
/// may have more.
///
/// # Errors
///
/// Returns an error if the Zoi configuration cannot be read.
fn search(
    term: &str,
    refresh: bool
) -> Result<(Vec<(crate::pkg::types::Package, String)>, bool)> {
    let config = config::read_config()?;
    let registries: Vec<String> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|registry| registry.handle.clone())
        .collect();
    let found =
        crate::pkg::sync::index::search_file_lists(&registries, refresh, |h| {
            let mut found = db::find_provides(h, term).unwrap_or_default();
            for (package, _) in &mut found {
                package.registry_handle = Some(h.to_string());
            }
            found
        });
    Ok((dedup_matches(found.results), found.partial))
}

/// What [`run`] finds, for a program to read (`zoi.provides.v1`).
///
/// # Errors
///
/// Returns an error if the Zoi configuration cannot be read, or if `term` is
/// a capability, such as `so:libssl.so.3`.
pub fn report(term: &str, refresh: bool) -> Result<serde_json::Value> {
    if zoi_core::autodeps::is_capability(term) {
        bail!("--json finds commands and files only.");
    }
    let (found, partial) = search(term, refresh)?;
    let packages: Vec<_> = found
        .into_iter()
        .map(|(package, path)| {
            let registry = package.registry_handle.unwrap_or_default();
            let sub = package
                .sub_package
                .as_ref()
                .map_or_else(String::new, |sub| format!(":{sub}"));
            serde_json::json!({
                "source": format!(
                    "#{registry}@{}/{}{sub}",
                    package.repo, package.name
                ),
                "name": package.name,
                "sub_package": package.sub_package,
                "repo": package.repo,
                "registry": registry,
                "version": package.version.as_deref().map(|version| {
                    zoi_core::version::display_version(
                        package.epoch,
                        version,
                        &package.revision
                    )
                }),
                "path": path
            })
        })
        .collect();
    Ok(serde_json::json!({
        "schema": "zoi.provides.v1",
        "term": term,
        "packages": packages,
        "partial": partial
    }))
}

/// Searches for packages that provide a specific file or command.
///
/// The registries' databases are searched first (their packages' commands
/// and the file lists they have); the file lists the registries publish
/// are loaded (from Zoi's cache, else fetched) only when that finds
/// nothing, or with `refresh`.
///
/// # Errors
///
/// Returns an error if the Zoi configuration cannot be read.
pub fn run(term: &str, refresh: bool) -> Result<()> {
    if zoi_core::autodeps::is_capability(term) {
        return run_capability(term.trim());
    }
    println!(
        "{} Searching for packages providing '{}'...",
        "::".bold().blue(),
        term.cyan().bold()
    );

    let (all_results, partial) = search(term, refresh)?;

    if all_results.is_empty() {
        println!(
            "\n{} No packages found providing this item.",
            "::".bold().yellow()
        );
        let config = crate::pkg::config::read_config()?;
        if !crate::cmd::search::hint_without_lists(&config, None) {
            println!(
                "   {} Run 'zoi sync' to refresh the registries' file lists.",
                "Hint:".cyan()
            );
        }
        return Ok(());
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Version").add_attribute(Attribute::Bold),
            Cell::new("Matches").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
        ]);

    for (pkg, matched_path) in all_results {
        let repo_display = &pkg.repo;
        let version = pkg.version.as_deref().map_or_else(
            || "N/A".to_string(),
            |v| zoi_core::version::display_version(pkg.epoch, v, &pkg.revision)
        );
        table.add_row(vec![
            Cell::new(pkg.name).fg(comfy_table::Color::Cyan),
            Cell::new(version).fg(comfy_table::Color::Yellow),
            Cell::new(matched_path).fg(comfy_table::Color::Green),
            Cell::new(repo_display.clone()).fg(comfy_table::Color::DarkGrey),
        ]);
    }

    println!("{table}");
    if partial {
        println!(
            "   {} Found without the registries' full file lists, which may \
             have more; pass --refresh to search them too.",
            "Hint:".cyan()
        );
    }

    Ok(())
}

/// The capability `term` names as the registries record it:
/// `so:libc.so.6(GLIBC_2.34)` as written, `pkgconfig:zlib >= 1.2` by its
/// name, with the constraint returned apart.
fn capability_lookup(term: &str) -> (String, Option<(String, String)>) {
    match zoi_core::autodeps::Capability::parse(term) {
        Some(cap) => {
            let key = match &cap.symbol_version {
                Some(version) => format!("{}({version})", cap.key()),
                None => cap.key()
            };
            (key, cap.constraint)
        }
        None => (term.to_string(), None)
    }
}

/// `zoi provides so:libssl.so.3` (or `pkgconfig:zlib`): the packages of
/// the synced registries, and the installed packages, whose builds
/// provide the shared library or pkg-config package.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read.
fn run_capability(term: &str) -> Result<()> {
    println!(
        "{} Searching for packages providing '{}'...",
        "::".bold().blue(),
        term.cyan().bold()
    );
    let (key, constraint) = capability_lookup(term);
    let config = config::read_config()?;
    let handles: Vec<String> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .map(|r| r.handle.clone())
        .filter(|h| !h.is_empty())
        .collect();

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Version").add_attribute(Attribute::Bold),
            Cell::new("Provides").add_attribute(Attribute::Bold),
            Cell::new("Registry").add_attribute(Attribute::Bold),
        ]);
    let mut rows = 0;
    for handle in &handles {
        for row in
            db::find_capability_providers(handle, &key).unwrap_or_default()
        {
            if let Some((op, wanted)) = &constraint
                && !row.capability_version.as_deref().is_some_and(|have| {
                    zoi_core::autodeps::compare_holds(have, op, wanted)
                })
            {
                continue;
            }
            let name = match &row.sub_package {
                Some(sub) => format!("@{}/{}:{sub}", row.repo, row.name),
                None => format!("@{}/{}", row.repo, row.name)
            };
            let provides = match &row.capability_version {
                Some(version) => format!("{key} = {version}"),
                None => key.clone()
            };
            table.add_row(vec![
                Cell::new(name).fg(comfy_table::Color::Cyan),
                Cell::new(row.version.unwrap_or_default())
                    .fg(comfy_table::Color::Yellow),
                Cell::new(provides).fg(comfy_table::Color::Green),
                Cell::new(handle).fg(comfy_table::Color::DarkGrey),
            ]);
            rows += 1;
        }
    }
    for manifest in
        crate::pkg::local::get_installed_packages().unwrap_or_default()
    {
        let provided = manifest
            .detected_deps
            .iter()
            .flat_map(|d| d.provides.iter())
            .chain(manifest.provides.iter().flatten())
            .any(|p| capability_lookup(p).0 == key);
        if !provided {
            continue;
        }
        let name = match &manifest.sub_package {
            Some(sub) => format!("@{}/{}:{sub}", manifest.repo, manifest.name),
            None => format!("@{}/{}", manifest.repo, manifest.name)
        };
        table.add_row(vec![
            Cell::new(name).fg(comfy_table::Color::Cyan),
            Cell::new(manifest.store_version()).fg(comfy_table::Color::Yellow),
            Cell::new(&key).fg(comfy_table::Color::Green),
            Cell::new("installed").fg(comfy_table::Color::DarkGrey),
        ]);
        rows += 1;
    }

    if rows == 0 {
        println!("\n{} No package provides {term}.", "::".bold().yellow());
        println!(
            "   {} Only builds that recorded what they provide are found; run \
             'zoi sync' to refresh the registries.",
            "Hint:".cyan()
        );
        return Ok(());
    }
    println!("{table}");
    Ok(())
}
