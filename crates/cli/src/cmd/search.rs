//! Command for searching packages or files in registries.
//!
//! This module provides functionality to search for packages by name,
//! description, or tags, as well as searching for specific files
//! within packages. It supports both a standard table output and
//! an interactive TUI.

use std::io::{self};

use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, ContentArrangement, Table};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color as RatatuiColor, Modifier, Style as RatatuiStyle};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, Wrap
};
use rayon::prelude::*;

use crate::cmd::package_json;
use crate::pkg::types::{Config, Package, PackageType};
use crate::pkg::{config, local};

/// Runs the search command with the provided terms and options.
///
/// # Errors
///
/// Returns an error if:
/// - File search fails.
/// - Configuration reading fails.
/// - Database search fails.
/// - Package resolution fails.
///
/// # Panics
///
/// Panics if the interactive TUI fails to initialize or if layout calculations
/// fail. # Errors
///
/// Returns an error if the search operation fails.
pub fn run(
    search_term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>,
    package_type: Option<&str>,
    tags: Option<Vec<String>>,
    sort_by: &str,
    files: bool,
    refresh: bool,
    interactive: bool,
    show_sub_packages: bool
) -> Result<()> {
    check_sort(sort_by)?;
    if !interactive {
        let mode = if files { "files" } else { "packages" };
        println!(
            "{} Searching for {} matching '{}'...",
            "::".bold().blue(),
            mode.yellow(),
            search_term.cyan().bold()
        );
    }

    if files {
        if interactive {
            return Err(anyhow!(
                "Interactive mode is not supported for file search."
            ));
        }
        return run_file_search(
            search_term,
            registry_filter,
            repo,
            package_type,
            refresh
        );
    }

    let config = config::read_config()?;
    let matches = matching(
        &config,
        search_term,
        registry_filter,
        repo,
        package_type,
        tags,
        sort_by,
        show_sub_packages
    )?;
    if matches.is_empty() {
        if !interactive {
            println!(
                "\n{} No packages found matching your query.",
                "::".bold().yellow()
            );
            hint_without_lists(&config, registry_filter);
        }
        return Ok(());
    }
    let handle_for_version = version_handle(&config, registry_filter);
    if interactive {
        return run_tui(&matches, handle_for_version);
    }

    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Version").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
            Cell::new("License").add_attribute(Attribute::Bold),
            Cell::new("Tags").add_attribute(Attribute::Bold),
            Cell::new("Description").add_attribute(Attribute::Bold),
        ]);

    for pkg in matches {
        let desc = shorten(&pkg.description.replace('\n', " "));

        let version =
            crate::pkg::resolve::get_default_version(&pkg, handle_for_version)
                .unwrap_or_else(|_| "N/A".to_string());

        let version_display = if pkg.revision == "1" {
            version.clone()
        } else {
            format!("{}-{}", version, pkg.revision)
        };

        let repo_display = &pkg.repo;

        let tags_display = if pkg.tags.is_empty() {
            String::new()
        } else {
            let mut tags = pkg.tags.clone();
            tags.sort();
            if tags.len() > 4 {
                let first_four: Vec<_> = tags
                    .iter()
                    .take(4)
                    .map(std::string::String::as_str)
                    .collect();
                format!("{}…", first_four.join(", "))
            } else {
                tags.join(", ")
            }
        };

        table.add_row(vec![
            Cell::new(display_name(&pkg)).fg(comfy_table::Color::Cyan),
            Cell::new(version_display).fg(comfy_table::Color::Yellow),
            Cell::new(repo_display).fg(comfy_table::Color::Green),
            Cell::new(pkg.license),
            Cell::new(tags_display).fg(comfy_table::Color::DarkGrey),
            Cell::new(desc),
        ]);
    }

    println!("{table}");
    Ok(())
}

/// The registry that versions of packages that do not name theirs are looked
/// up in.
fn version_handle<'a>(
    config: &'a Config,
    registry_filter: Option<&'a str>
) -> Option<&'a str> {
    registry_filter.or(config
        .default_registry
        .as_ref()
        .map(|reg| reg.handle.as_str()))
}

/// Refuses a field that results cannot be sorted by.
///
/// # Errors
///
/// Returns an error if `sort_by` is none of [`SORT_FIELDS`].
fn check_sort(sort_by: &str) -> Result<()> {
    if SORT_FIELDS.contains(&sort_by) {
        return Ok(());
    }
    Err(anyhow!(
        "Invalid sort field '{sort_by}'. Use one of: {}.",
        SORT_FIELDS.join(", ")
    ))
}

/// What `zoi search --json` prints for these filters and options (see
/// [`run`]).
///
/// # Errors
///
/// Returns an error if a filter is not valid or the search fails.
pub fn report(
    search_term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>,
    package_type: Option<&str>,
    tags: Option<Vec<String>>,
    sort_by: &str,
    files: bool,
    refresh: bool,
    show_sub_packages: bool
) -> Result<serde_json::Value> {
    check_sort(sort_by)?;
    let config = config::read_config()?;
    let handle = version_handle(&config, registry_filter);
    let shown = |pkg: &Package| {
        let version =
            crate::pkg::resolve::get_default_version(pkg, handle).ok();
        package_json::available(pkg, version.as_deref(), None)
    };
    if files {
        let found = matching_files(
            &config,
            search_term,
            registry_filter,
            repo,
            package_type,
            refresh
        );
        let files: Vec<_> = found
            .results
            .iter()
            .map(|(pkg, path)| {
                serde_json::json!({
                    "path": crate::pkg::db::display_file_path(path),
                    "package": shown(pkg),
                })
            })
            .collect();
        return Ok(serde_json::json!({
            "schema": "zoi.search-files.v1",
            "partial": found.partial,
            "files": files,
        }));
    }
    let matches = matching(
        &config,
        search_term,
        registry_filter,
        repo,
        package_type,
        tags,
        sort_by,
        show_sub_packages
    )?;
    let packages: Vec<_> = matches.iter().map(shown).collect();
    Ok(package_json::document("search", &packages))
}

/// The packages that match `search_term` and the filters, sorted by
/// `sort_by`.
///
/// # Errors
///
/// Returns an error if the packages cannot be read.
fn matching(
    config: &Config,
    search_term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>,
    package_type: Option<&str>,
    tags: Option<Vec<String>>,
    sort_by: &str,
    show_sub_packages: bool
) -> Result<Vec<Package>> {
    let packages = find_packages(config, search_term, registry_filter, repo)?;
    let all_packages = collapse_sub_packages(packages, show_sub_packages);
    let handle_for_version = version_handle(config, registry_filter);
    let search_term_lower = search_term.to_lowercase();

    let type_filter =
        package_type.and_then(|s| match s.to_lowercase().as_str() {
            "package" => Some(PackageType::Package),
            "collection" => Some(PackageType::Collection),
            "app" => Some(PackageType::App),
            "extension" => Some(PackageType::Extension),
            _ => None
        });

    let wanted_tags: Vec<String> = tags
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.to_lowercase())
        .collect();

    let mut matches: Vec<_> = all_packages
        .into_iter()
        .filter(|pkg| {
            if let Some(ptype) = type_filter
                && pkg.package_type != ptype
            {
                return false;
            }
            if let Some(wanted) = repo
                && !repo_matches(&pkg.repo, wanted)
            {
                return false;
            }

            if !wanted_tags.is_empty() {
                if pkg.tags.is_empty() {
                    return false;
                }
                let pkg_tags_lower: Vec<String> =
                    pkg.tags.iter().map(|t| t.to_lowercase()).collect();
                let has_any = wanted_tags
                    .iter()
                    .any(|wanted| pkg_tags_lower.iter().any(|pt| pt == wanted));
                if !has_any {
                    return false;
                }
            }

            let name_match =
                pkg.name.to_lowercase().contains(&search_term_lower);
            let description_match =
                pkg.description.to_lowercase().contains(&search_term_lower);
            let tags_match = if pkg.tags.is_empty() {
                false
            } else {
                pkg.tags
                    .iter()
                    .any(|t| t.to_lowercase().contains(&search_term_lower))
            };
            name_match || description_match || tags_match
        })
        .collect();

    match sort_by {
        "repo" => matches.sort_by(|a, b| a.repo.cmp(&b.repo)),
        "type" => matches.sort_by(|a, b| {
            format!("{:?}", a.package_type)
                .cmp(&format!("{:?}", b.package_type))
        }),
        // Newest first, compared as versions (`1.10` after `1.9`).
        "version" => {
            let version = |pkg: &Package| {
                crate::pkg::resolve::get_default_version(
                    pkg,
                    handle_for_version
                )
                .unwrap_or_default()
            };
            let mut keyed: Vec<(String, Package)> = matches
                .into_iter()
                .map(|pkg| (version(&pkg), pkg))
                .collect();
            keyed.sort_by(|(va, a), (vb, b)| {
                zoi_core::version::vercmp(vb, va)
                    .then_with(|| a.name.cmp(&b.name))
            });
            matches = keyed.into_iter().map(|(_, pkg)| pkg).collect();
        }
        _ => matches.sort_by(|a, b| a.name.cmp(&b.name))
    }
    Ok(matches)
}

/// The packages that may match `term`, for the filters of [`run`]: what the
/// registries' indexes find, or the packages of a registry's recipes.
///
/// Evaluating every recipe is slow, so without `registry_filter` it is only
/// done for the default registry, when its index cannot be read, or when
/// nothing was found and the index does not stand for the registry (see
/// [`crate::pkg::sync::has_complete_index`]).
///
/// # Errors
///
/// Returns an error if recipes are needed and cannot be read, or `repo` is
/// given then and there is no default registry.
pub fn find_packages(
    config: &Config,
    term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>
) -> Result<Vec<Package>> {
    if let Some(handle) = registry_filter {
        return crate::pkg::db::search_packages(handle, term)
            .map(|pkgs| of_registry(pkgs, handle))
            .or_else(|_| packages_of_repos(handle, repo));
    }

    let default_handle =
        config.default_registry.as_ref().map(|r| r.handle.as_str());
    let handles: Vec<&str> = default_handle
        .into_iter()
        .chain(config.added_registries.iter().map(|r| r.handle.as_str()))
        .collect();
    let results: Vec<(&str, Result<Vec<Package>>)> = handles
        .into_par_iter()
        .map(|handle| (handle, crate::pkg::db::search_packages(handle, term)))
        .collect();

    let mut found = Vec::new();
    let mut default_failed = false;
    for (handle, result) in results {
        let is_default = default_handle == Some(handle);
        let Ok(mut pkgs) = result else {
            default_failed |= is_default;
            continue;
        };
        // A bare name resolves only in the default registry's active
        // repositories, so only those are listed unless a repository is
        // asked for.
        if repo.is_none() && is_default {
            pkgs.retain(|pkg| repo_is_active(&pkg.repo, &config.repos));
        }
        found.extend(of_registry(pkgs, handle));
    }

    let answered = !found.is_empty()
        || default_handle.is_some_and(crate::pkg::sync::has_complete_index);
    if answered && !default_failed {
        return Ok(found);
    }
    found.extend(if repo.is_some() {
        let handle = default_handle
            .ok_or_else(|| anyhow!("Default registry not configured."))?;
        if handle.is_empty() {
            return Err(anyhow!(
                "Default registry handle is not set. Please run 'zoi sync'."
            ));
        }
        packages_of_repos(handle, repo)?
    } else {
        local::get_all_available_packages()?
    });
    Ok(found)
}

/// Says so when nothing was found because there are no package lists, neither
/// the user's nor the system's, of the registry `filter` or, without it, of
/// any. Returns whether that is so.
pub(crate) fn hint_without_lists(
    config: &Config,
    filter: Option<&str>
) -> bool {
    let has_lists = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .filter(|registry| filter.is_none_or(|f| registry.handle == f))
        .any(|registry| crate::pkg::db::has_lists(&registry.handle));
    if !has_lists {
        println!(
            "   {} There are no package lists yet. Run 'zoi sync' to fetch \
             them.",
            "Hint:".cyan()
        );
    }
    !has_lists
}

/// `pkgs` as packages of the registry `handle`.
pub(crate) fn of_registry(pkgs: Vec<Package>, handle: &str) -> Vec<Package> {
    pkgs.into_iter()
        .map(|pkg| Package {
            registry_handle: Some(handle.to_string()),
            ..pkg
        })
        .collect()
}

/// The packages of registry `handle`'s recipes, in the repositories `repo`
/// names (all of them without it).
fn packages_of_repos(handle: &str, repo: Option<&str>) -> Result<Vec<Package>> {
    let repos: Vec<String> = config::get_all_repos()?
        .into_iter()
        .map(|name| format!("{handle}/{name}"))
        .filter(|full_name| {
            repo.is_none_or(|wanted| {
                if wanted.contains('/') {
                    full_name == wanted
                } else {
                    full_name.split('/').any(|part| part == wanted)
                }
            })
        })
        .collect();
    local::get_packages_from_repos(&repos)
}

/// A description cut to 60 characters, `...` included, for the table.
fn shorten(description: &str) -> String {
    if description.chars().count() <= 60 {
        return description.to_string();
    }
    let mut short: String = description.chars().take(57).collect();
    short.push_str("...");
    short
}

/// The index holds one row per sub-package of a split package. Without
/// `show_sub_packages` they collapse into one result per package (the row
/// without a sub-package, or else the first); with it every sub-package is
/// its own result, shown as `name:sub` (see [`display_name`]).
pub(crate) fn collapse_sub_packages(
    packages: Vec<Package>,
    show_sub_packages: bool
) -> Vec<Package> {
    let mut seen: std::collections::HashMap<
        (String, String, Option<String>),
        usize
    > = std::collections::HashMap::new();
    let mut out: Vec<Package> = Vec::new();
    for pkg in packages {
        let sub = show_sub_packages.then(|| pkg.sub_package.clone()).flatten();
        let key = (pkg.repo.clone(), pkg.name.clone(), sub);
        if let Some(&index) = seen.get(&key) {
            // Prefer the package's own row over a sub-package's.
            if pkg.sub_package.is_none()
                && let Some(kept) = out.get_mut(index)
            {
                *kept = pkg;
            }
        } else {
            seen.insert(key, out.len());
            out.push(pkg);
        }
    }
    if !show_sub_packages {
        for pkg in &mut out {
            pkg.sub_package = None;
        }
    }
    out
}

/// The fields `zoi search --sort` accepts.
const SORT_FIELDS: [&str; 4] = ["name", "repo", "type", "version"];

/// Whether a package in repository `repo` matches the `--repo` filter
/// `wanted`: the whole repository path (`core/python`) when the filter has
/// a `/`, else any of its parts (`core`, `python`).
fn repo_matches(repo: &str, wanted: &str) -> bool {
    let wanted = wanted.trim_start_matches('@');
    if wanted.contains('/') {
        repo == wanted
    } else {
        repo.split('/').any(|part| part == wanted)
    }
}

/// Whether repository `repo` (possibly nested, `core/python`) is one of the
/// `active` repositories or inside one.
fn repo_is_active(repo: &str, active: &[String]) -> bool {
    active.iter().any(|a| {
        repo == a
            || repo
                .strip_prefix(a.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// A search result's name: `name:sub` for a sub-package.
fn display_name(pkg: &Package) -> String {
    match &pkg.sub_package {
        Some(sub) => format!("{}:{sub}", pkg.name),
        None => pkg.name.clone()
    }
}

/// Searches for files matching the given term: in the file lists the
/// registries' databases have, and only when they match nothing (or with
/// `refresh`) in the full file lists the registries publish.
fn matching_files(
    config: &Config,
    term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>,
    package_type: Option<&str>,
    refresh: bool
) -> crate::pkg::sync::index::FileSearch<(Package, String)> {
    let mut registries = Vec::new();
    if let Some(reg) = registry_filter {
        registries.push(reg.to_string());
    } else {
        if let Some(default) = &config.default_registry {
            registries.push(default.handle.clone());
        }
        for reg in &config.added_registries {
            registries.push(reg.handle.clone());
        }
    }

    let type_filter =
        package_type.and_then(|s| match s.to_lowercase().as_str() {
            "package" => Some(PackageType::Package),
            "collection" => Some(PackageType::Collection),
            "app" => Some(PackageType::App),
            "extension" => Some(PackageType::Extension),
            _ => None
        });
    let wanted = |pkg: &Package| {
        type_filter.is_none_or(|pt| pkg.package_type == pt)
            && repo.is_none_or(|rf| repo_matches(&pkg.repo, rf))
    };

    // Filtered per registry, so matches the filters drop do not count as
    // an answer and the published file lists are still searched.
    crate::pkg::sync::index::search_file_lists(&registries, refresh, |h| {
        let mut res = crate::pkg::db::search_files(h, term).unwrap_or_default();
        res.retain(|(pkg, _)| wanted(pkg));
        res
    })
}

/// Prints the files that match (see [`matching_files`]).
fn run_file_search(
    term: &str,
    registry_filter: Option<&str>,
    repo: Option<&str>,
    package_type: Option<&str>,
    refresh: bool
) -> Result<()> {
    let config = config::read_config()?;
    let found = matching_files(
        &config,
        term,
        registry_filter,
        repo,
        package_type,
        refresh
    );
    let partial = found.partial;
    let results = found.results;

    if results.is_empty() {
        println!("\n{}", "No files found matching your query.".yellow());
        if !hint_without_lists(&config, registry_filter) {
            println!(
                "Hint: Run 'zoi sync' to refresh the registries' file lists."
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
            Cell::new("File Path").add_attribute(Attribute::Bold),
            Cell::new("Repo").add_attribute(Attribute::Bold),
        ]);

    for (pkg, path) in results {
        let repo_display = &pkg.repo;
        table.add_row(vec![
            Cell::new(pkg.name).fg(comfy_table::Color::Cyan),
            Cell::new(crate::pkg::db::display_file_path(&path))
                .fg(comfy_table::Color::Yellow),
            Cell::new(repo_display.clone()).fg(comfy_table::Color::Green),
        ]);
    }

    println!("{table}");
    if partial {
        println!(
            "Hint: Found without the registries' full file lists, which may \
             have more; pass --refresh to search them too."
        );
    }
    Ok(())
}

/// Runs the interactive TUI for package search results.
fn run_tui(
    packages: &[Package],
    handle_for_version: Option<&str>
) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = ListState::default();
    state.select(Some(0));

    let res =
        run_tui_loop(&mut terminal, packages, &mut state, handle_for_version);

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(err) = res {
        eprintln!("{err:?}");
    }

    Ok(())
}

/// Main loop for the search TUI.
fn run_tui_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    packages: &[Package],
    state: &mut ListState,
    handle_for_version: Option<&str>
) -> Result<()> {
    loop {
        terminal.draw(|f| {
            let layout = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(1)])
                .split(f.area());

            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(30),
                    Constraint::Percentage(70)
                ])
                .split(
                    *layout
                        .first()
                        .expect("layout should have at least one chunk")
                );

            let items: Vec<ListItem> = packages
                .iter()
                .map(|p| {
                    ListItem::new(Line::from(vec![Span::styled(
                        display_name(p),
                        RatatuiStyle::default().fg(RatatuiColor::Cyan)
                    )]))
                })
                .collect();

            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title("Packages"))
                .highlight_style(
                    RatatuiStyle::default()
                        .bg(RatatuiColor::DarkGray)
                        .add_modifier(Modifier::BOLD)
                )
                .highlight_symbol(">> ");

            f.render_stateful_widget(
                list,
                *chunks
                    .first()
                    .expect("chunks should have at least one item"),
                state
            );

            if let Some(selected) = state.selected() {
                let pkg = packages
                    .get(selected)
                    .expect("selected index should be within bounds");
                let version = crate::pkg::resolve::get_default_version(
                    pkg,
                    handle_for_version
                )
                .unwrap_or_else(|_| "N/A".to_string());

                let version_display = if pkg.revision == "1" {
                    version
                } else {
                    format!("{}-{}", version, pkg.revision)
                };

                let details = vec![
                    Line::from(vec![
                        Span::styled(
                            "Name: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::styled(
                            display_name(pkg),
                            RatatuiStyle::default().fg(RatatuiColor::Cyan)
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "Version: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::styled(
                            version_display,
                            RatatuiStyle::default().fg(RatatuiColor::Yellow)
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "Repo: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::styled(
                            pkg.repo.clone(),
                            RatatuiStyle::default().fg(RatatuiColor::Green)
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "License: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::raw(pkg.license.clone()),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "Type: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::raw(format!("{:?}", pkg.package_type)),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "Tags: ",
                            RatatuiStyle::default()
                                .add_modifier(Modifier::BOLD)
                        ),
                        Span::raw(pkg.tags.join(", ")),
                    ]),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Description:",
                        RatatuiStyle::default().add_modifier(Modifier::BOLD)
                    )),
                    Line::from(pkg.description.clone()),
                ];

                let details_paragraph = Paragraph::new(details)
                    .block(
                        Block::default().borders(Borders::ALL).title("Details")
                    )
                    .wrap(Wrap { trim: true });

                f.render_widget(
                    details_paragraph,
                    *chunks.get(1).expect("chunks should have a second item")
                );
            }

            let help_text = Line::from(vec![
                Span::styled(
                    " q",
                    RatatuiStyle::default().add_modifier(Modifier::BOLD)
                ),
                Span::raw(": quit | "),
                Span::styled(
                    "j/↓",
                    RatatuiStyle::default().add_modifier(Modifier::BOLD)
                ),
                Span::raw(": down | "),
                Span::styled(
                    "k/↑",
                    RatatuiStyle::default().add_modifier(Modifier::BOLD)
                ),
                Span::raw(": up"),
            ]);
            f.render_widget(
                Paragraph::new(help_text),
                *layout.get(1).expect("layout should have a second chunk")
            );
        })?;

        if event::poll(std::time::Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Down | KeyCode::Char('j') => {
                    let i = match state.selected() {
                        Some(i) => {
                            if i >= packages.len() - 1 {
                                0
                            } else {
                                i + 1
                            }
                        }
                        None => 0
                    };
                    state.select(Some(i));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let i = match state.selected() {
                        Some(i) => {
                            if i == 0 {
                                packages.len() - 1
                            } else {
                                i - 1
                            }
                        }
                        None => 0
                    };
                    state.select(Some(i));
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of `name`, optionally for sub-package `sub`.
    fn row(name: &str, sub: Option<&str>) -> Package {
        Package {
            name: name.to_string(),
            repo: "core".to_string(),
            sub_package: sub.map(ToString::to_string),
            ..Default::default()
        }
    }

    /// A cut that falls inside a multi-byte character is not a panic.
    #[test]
    fn long_descriptions_are_cut_between_characters() {
        let text = format!("{}\u{e9} and more text", "a".repeat(56));
        let short = shorten(&text);
        assert_eq!(short, format!("{}\u{e9}...", "a".repeat(56)));
        assert_eq!(shorten("caf\u{e9}"), "caf\u{e9}");
    }

    #[test]
    fn repo_filters_match_whole_paths_or_parts() {
        assert!(repo_matches("core", "core"));
        assert!(repo_matches("core/python", "python"));
        assert!(repo_matches("core/python", "core/python"));
        assert!(!repo_matches("core", "extra"));
        assert!(!repo_matches("main", "core/main"));
        let active = ["core".to_string(), "main".to_string()];
        assert!(repo_is_active("core/python", &active));
        assert!(repo_is_active("main", &active));
        assert!(!repo_is_active("zillowe", &active));
        assert!(!repo_is_active("corex", &active));
    }

    #[test]
    fn sub_package_rows_collapse_unless_asked_for() {
        let rows = || {
            vec![
                row("systemd", Some("main")),
                row("systemd", None),
                row("systemd", Some("libs")),
                row("zlib", Some("dev")),
            ]
        };
        let names = |pkgs: &[Package]| -> Vec<String> {
            pkgs.iter().map(display_name).collect()
        };
        assert_eq!(
            names(&collapse_sub_packages(rows(), false)),
            ["systemd", "zlib"]
        );
        assert_eq!(
            names(&collapse_sub_packages(rows(), true)),
            ["systemd:main", "systemd", "systemd:libs", "zlib:dev"]
        );
    }
}
