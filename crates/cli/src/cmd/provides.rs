//! Searching for packages that provide a specific file or command.

use anyhow::Result;
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, ContentArrangement, Table};
use rayon::prelude::*;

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
        (String, String, Option<String>, String),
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

/// Searches for packages that provide a specific file or command.
///
/// This queries the configured registries to find which packages contain the
/// given term in their file lists.
///
/// # Errors
///
/// This function will return an error if:
/// - It fails to read the Zoi configuration.
/// - It fails to connect to the package database or execute the query.
/// # Errors
///
/// Returns an error if the provides search fails.
pub fn run(term: &str) -> Result<()> {
    println!(
        "{} Searching for packages providing '{}'...",
        "::".bold().blue(),
        term.cyan().bold()
    );

    let config = config::read_config()?;
    let mut registries = Vec::new();
    if let Some(default) = &config.default_registry {
        registries.push(default.handle.clone());
    }
    for reg in &config.added_registries {
        registries.push(reg.handle.clone());
    }

    let all_results: Vec<(crate::pkg::types::Package, String)> = registries
        .into_par_iter()
        .filter_map(|handle| {
            crate::pkg::sync::index::prepare_file_search(&handle);
            db::find_provides(&handle, term).ok()
        })
        .flatten()
        .collect();
    let all_results = dedup_matches(all_results);

    if all_results.is_empty() {
        println!(
            "\n{} No packages found providing this item.",
            "::".bold().yellow()
        );
        println!(
            "   {} Run 'zoi sync' to refresh the registries' file lists.",
            "Hint:".cyan()
        );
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

    Ok(())
}
