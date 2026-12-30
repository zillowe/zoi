//! Implementation of the `complete` command for shell autocompletion.
//!
//! The completion scripts (`zoi generate-completions`, `zoi shell`) call
//! `zoi complete <shell> <index> <words...>` for package arguments. `words`
//! is the command line with `zoi` first, and `index` the 1-based position
//! of the word being completed in it.

use anyhow::Result;
use clap_complete::Shell;
use zoi_resolver::local;

use crate::utils;

/// Subcommands whose arguments are packages from the registries.
const REGISTRY_COMMANDS: &[&str] = &[
    "install", "i", "in", "add", "show", "exec", "x", "create", "clone", "use",
    "tree", "man", "shell"
];

/// Subcommands whose arguments are installed packages.
const INSTALLED_COMMANDS: &[&str] = &[
    "uninstall",
    "un",
    "rm",
    "remove",
    "mark",
    "m",
    "update",
    "up",
    "why",
    "files",
    "pin",
    "unpin",
    "protect",
    "unprotect",
    "downgrade",
    "dg",
    "rollback"
];

/// Runs the `complete` command: prints the packages that can complete the
/// word at `index`, each with its description, in `shell`'s format.
///
/// # Errors
///
/// This function is currently infallible but returns `Result` for consistency.
pub fn run(shell: Shell, index: usize, words: &[String]) -> Result<()> {
    if index <= 2 {
        return Ok(());
    }
    let Some(subcmd) = words.get(1) else {
        return Ok(());
    };
    let current = index
        .checked_sub(1)
        .and_then(|i| words.get(i))
        .map_or("", String::as_str);
    // Options are completed by the generated script.
    if current.starts_with('-') {
        return Ok(());
    }

    if matches!(subcmd.as_str(), "service" | "svc") {
        // The word after `service` is one of its subcommands.
        if index > 3 {
            for (value, description) in service_candidates(words, current) {
                println!("{}", format_candidate(shell, &value, &description));
            }
        }
        return Ok(());
    }

    // `name@` continues with the package's release channels and version.
    if REGISTRY_COMMANDS.contains(&subcmd.as_str())
        && let Some((package, typed)) = split_version(current)
    {
        for (version, description) in version_candidates(package) {
            if !version.starts_with(typed) {
                continue;
            }
            // zsh completes the version alone (the script moves `name@`
            // out of the word); the others insert the whole word.
            let value = match shell {
                Shell::Zsh => version,
                _ => format!("{package}@{version}")
            };
            println!("{}", format_candidate(shell, &value, &description));
        }
        return Ok(());
    }

    let candidates = if REGISTRY_COMMANDS.contains(&subcmd.as_str()) {
        utils::get_all_packages_for_completion()
            .into_iter()
            .map(|pkg| (pkg.display, pkg.description))
            .collect()
    } else if INSTALLED_COMMANDS.contains(&subcmd.as_str()) {
        installed_candidates()
    } else {
        Vec::new()
    };

    for (value, description) in filter(candidates, current) {
        // zsh completes a sub-package after the colon on its own (the script
        // moves `name:` out of the word), so it gets the sub-package alone.
        let value = match (shell, current.contains(':')) {
            (Shell::Zsh, true) => value
                .rsplit_once(':')
                .map_or(value.as_str(), |(_, sub)| sub),
            _ => value.as_str()
        };
        println!("{}", format_candidate(shell, value, &description));
    }
    Ok(())
}

/// What can be given to `zoi service`: installed packages with services, and
/// the services there are, the user's own after `--user`.
fn service_candidates(
    words: &[String],
    current: &str
) -> Vec<(String, String)> {
    let user = words.iter().any(|word| word == "--user");
    let Ok(target) = zoi_core::service::Target::detect(user) else {
        return Vec::new();
    };
    let installed = local::get_installed_packages().unwrap_or_default();
    crate::pkg::service::known_names(&installed, &target)
        .into_iter()
        .filter(|name| name.starts_with(current))
        .map(|name| {
            let description =
                installed.iter().find(|pkg| pkg.name == name).map_or_else(
                    || "service".to_string(),
                    |pkg| pkg.description.clone()
                );
            (name, description)
        })
        .collect()
}

/// `(package, typed version)` when `current` is a package followed by `@`
/// and (part of) a version, as in `rust@ni` or `@core/rust@`. The `@` that
/// starts `@repo/name` and the one after `#handle` are not version
/// separators.
#[must_use]
pub fn split_version(current: &str) -> Option<(&str, &str)> {
    let (package, version) = current.rsplit_once('@')?;
    if package.is_empty()
        || (package.starts_with('#') && !package.contains('@'))
    {
        return None;
    }
    Some((package, version))
}

/// The versions `package` (as completed: `name`, `@repo/name` or
/// `#handle@repo/name`, maybe with `:sub`) can be asked for: its release
/// channels, described with the version each stands for, and its current
/// version.
fn version_candidates(package: &str) -> Vec<(String, String)> {
    let base = package.split_once(':').map_or(package, |(base, _)| base);
    let Some(entry) = utils::get_all_packages_for_completion()
        .into_iter()
        .find(|entry| entry.display == base)
    else {
        return Vec::new();
    };
    let Ok(Some(pkg)) = crate::pkg::db::get_indexed_package(
        &entry.handle,
        &entry.repo,
        &entry.name
    ) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, String)> = pkg
        .versions
        .unwrap_or_default()
        .into_iter()
        .map(|(channel, version)| (channel, format!("channel: {version}")))
        .collect();
    candidates.sort();
    if let Some(version) = pkg.version.filter(|v| !v.is_empty())
        && !candidates.iter().any(|(value, _)| *value == version)
    {
        candidates.push((version, "current version".to_string()));
    }
    candidates
}

/// Installed packages: their full source (`@repo/name`,
/// `#handle@repo/name`) and their bare name, which also finds them.
fn installed_candidates() -> Vec<(String, String)> {
    let Ok(installed) = local::get_installed_packages() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pkg in installed {
        let source = local::installed_manifest_source(&pkg);
        let bare = pkg.sub_package.as_ref().map_or_else(
            || pkg.name.clone(),
            |sub| format!("{}:{sub}", pkg.name)
        );
        if seen.insert(bare.clone()) {
            candidates.push((bare, pkg.description.clone()));
        }
        if seen.insert(source.clone()) {
            candidates.push((source, pkg.description.clone()));
        }
    }
    candidates.sort();
    candidates
}

/// The candidates for `current`: full `@repo/name` sources once it starts
/// with `@`, `#handle@...` sources once it starts with `#`, and bare names
/// otherwise; each must start with what was typed. Sub-packages (`name:sub`)
/// only once a colon is typed, so the list shows each package once and
/// `name:` continues with its sub-packages.
#[must_use]
pub fn filter(
    candidates: Vec<(String, String)>,
    current: &str
) -> Vec<(String, String)> {
    let want_subs = current.contains(':');
    candidates
        .into_iter()
        .filter(|(value, _)| {
            let kind_matches = match current.chars().next() {
                Some('@') => value.starts_with('@'),
                Some('#') => value.starts_with('#'),
                _ => !value.starts_with('@') && !value.starts_with('#')
            };
            kind_matches
                && value.contains(':') == want_subs
                && value.starts_with(current)
        })
        .collect()
}

/// One candidate line for `shell`: `value:description` for zsh (with the
/// colons of the value escaped, as `_describe` splits on the first one),
/// `value<TAB>description` for the others, whose scripts lay it out.
#[must_use]
pub fn format_candidate(
    shell: Shell,
    value: &str,
    description: &str
) -> String {
    // A line break in a description would start a new candidate.
    let description = description.replace(['\n', '\r', '\t'], " ");
    match shell {
        Shell::Zsh => format!("{}:{description}", value.replace(':', "\\:")),
        _ => format!("{value}\t{description}")
    }
}
