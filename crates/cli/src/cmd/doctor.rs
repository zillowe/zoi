//! Implementation of the `doctor` command for diagnosing system issues.

use anyhow::Result;
use colored::Colorize;

use crate::pkg;

/// The dependencies recorded as provided by this system (`host_provided` in
/// zoi.lock) that it no longer provides: one entry per dependency, with
/// what is missing, which packages need it and how to get it back.
///
/// # Errors
///
/// Returns an error if the lockfiles cannot be read.
fn host_provided_issues() -> Result<Vec<String>> {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;

    // Each dependency once, with every package that relies on it.
    let mut needed: BTreeMap<String, (pkg::types::Compat, Vec<String>)> =
        BTreeMap::new();
    for detail in pkg::recorder::get_recorded_packages()? {
        let parent = detail.sub_package.as_ref().map_or_else(
            || format!("@{}/{}", detail.repo, detail.name),
            |sub| format!("@{}/{}:{sub}", detail.repo, detail.name)
        );
        for dep in detail.host_provided {
            needed
                .entry(dep.name)
                .or_insert_with(|| (dep.compat, Vec::new()))
                .1
                .push(parent.clone());
        }
    }

    let mut issues = Vec::new();
    for (name, (compat, parents)) in needed {
        let missing = pkg::install::compat::missing(&compat);
        if missing.is_empty() {
            continue;
        }
        let mut issue = format!(
            "  - {} (needed by {})\n      missing: {}",
            name.cyan(),
            parents.join(", "),
            missing.join(", ")
        );
        if let Some(command) = pkg::install::compat::host_hint(&compat) {
            let _ = write!(issue, "\n      install it with: {command}");
        }
        issues.push(issue);
    }
    Ok(issues)
}

/// Runs the `doctor` command to diagnose system issues.
///
/// # Errors
///
/// Returns an error if any system check fails or if pruning ghost dependents
/// fails.
pub fn run() -> Result<()> {
    println!("{} Running Zoi doctor...", "::".bold().blue());
    println!("Checking your system for potential issues...");

    let mut issues_found = 0;

    println!("\n{} Checking for broken symlinks...", "->".bold().cyan());
    match pkg::doctor::check_broken_symlinks() {
        Ok(broken_links) => {
            if broken_links.is_empty() {
                println!("{}", "No broken symlinks found.".green());
            } else {
                issues_found += broken_links.len();
                println!(
                    "{}: Found {} broken symlinks:",
                    "Warning".yellow(),
                    broken_links.len()
                );
                for link in broken_links {
                    println!("  - {}", link.display());
                }
                println!(
                    "\nConsider running 'zoi uninstall <package>' and \
                     reinstalling it for the affected packages."
                );
            }
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check for broken symlinks: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!("\n{} Checking PATH configuration...", "->".bold().cyan());
    match pkg::doctor::check_path_configuration() {
        Ok(Some(warning)) => {
            issues_found += 1;
            println!("{}: {}", "Warning".yellow(), warning);
            println!(
                "Please run 'zoi shell <shell>' to add Zoi's binary directory \
                 to your PATH."
            );
        }
        Ok(None) => {
            println!("{}", "PATH configuration looks good.".green());
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check PATH configuration: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!(
        "\n{} Checking for outdated repositories...",
        "->".bold().cyan()
    );
    match pkg::doctor::check_outdated_repos() {
        Ok(Some(warning)) => {
            issues_found += 1;
            println!("{}: {}", "Warning".yellow(), warning);
            println!(
                "Consider running 'zoi sync' to update your local package \
                 database."
            );
        }
        Ok(None) => {
            println!("{}", "Repositories look up to date.".green());
        }
        Err(e) => {
            eprintln!("{}: Failed to check repositories: {}", "Error".red(), e);
            issues_found += 1;
        }
    }

    println!(
        "\n{} Checking for duplicate package IDs...",
        "->".bold().cyan()
    );
    match pkg::doctor::check_duplicate_packages() {
        Ok(duplicates) => {
            if duplicates.is_empty() {
                println!("{}", "No duplicate package IDs found.".green());
            } else {
                issues_found += duplicates.len();
                println!(
                    "{}: Found {} duplicate package IDs across registries:",
                    "Warning".yellow(),
                    duplicates.len()
                );
                for (pkg_id, registries) in duplicates {
                    println!(
                        "  - {} (found in: {})",
                        pkg_id.cyan(),
                        registries.join(", ")
                    );
                }
                println!(
                    "\nThis may cause ambiguity during installation. Consider \
                     specifying the registry handle (e.g. \
                     #registry@repo/name)."
                );
            }
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check for duplicates: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!("\n{} Checking PGP configurations...", "->".bold().cyan());
    match pkg::doctor::check_pgp_configuration() {
        Ok(missing_keys) => {
            if missing_keys.is_empty() {
                println!("{}", "PGP configuration looks valid.".green());
            } else {
                issues_found += missing_keys.len();
                println!(
                    "{}: The following trusted PGP keys are missing from your \
                     keyring:",
                    "Warning".yellow()
                );
                for key in missing_keys {
                    println!("  - {}", key.red());
                }
                println!(
                    "\nRun 'zoi pgp add --name <name> --url <url>' to add \
                     missing keys."
                );
            }
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check PGP configuration: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!("\n{} Validating zoi.lock integrity...", "->".bold().cyan());
    match pkg::doctor::validate_lockfile_integrity() {
        Ok(missing_packages) => {
            if missing_packages.is_empty() {
                println!("{}", "zoi.lock integrity is good.".green());
            } else {
                issues_found += missing_packages.len();
                println!(
                    "{}: The following packages are recorded but missing from \
                     the store:",
                    "Warning".yellow()
                );
                for pkg in missing_packages {
                    println!("  - {}", pkg.red());
                }
                println!(
                    "\nYour package record file is out of sync with the \
                     actual installation store."
                );
            }
        }
        Err(e) => {
            eprintln!("{}: Failed to validate zoi.lock: {}", "Error".red(), e);
            issues_found += 1;
        }
    }

    println!("\n{} Checking for orphaned packages...", "->".bold().cyan());
    match pkg::doctor::check_orphaned_packages() {
        Ok(orphaned) => {
            if orphaned.is_empty() {
                println!("{}", "No orphaned packages found.".green());
            } else {
                issues_found += orphaned.len();
                println!(
                    "{}: Found {} orphaned packages (unused dependencies):",
                    "Warning".yellow(),
                    orphaned.len()
                );
                for pkg in orphaned {
                    println!("  - {}", pkg.cyan());
                }
                println!(
                    "\nConsider running 'zoi autoremove' to clean up these \
                     packages."
                );
            }
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check for orphaned packages: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!("\n{} Checking for ghost dependents...", "->".bold().cyan());
    match pkg::doctor::check_ghost_dependents() {
        Ok(ghost_links) => {
            if ghost_links.is_empty() {
                println!("{}", "No ghost dependents found.".green());
            } else {
                issues_found += ghost_links.len();
                println!(
                    "{}: Found {} broken dependent links (ghost parents):",
                    "Warning".yellow(),
                    ghost_links.len()
                );
                for (_, parent_id) in &ghost_links {
                    println!("  - parent missing: {}", parent_id.cyan());
                }

                if crate::utils::ask_for_confirmation(
                    "\nDo you want to prune these broken links?",
                    false
                ) {
                    pkg::doctor::prune_ghost_dependents(&ghost_links)?;
                    println!("{}", "Successfully pruned broken links.".green());
                    issues_found -= ghost_links.len();
                } else {
                    println!("Broken links were NOT pruned.");
                }
            }
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check for ghost dependents: {}",
                "Error".red(),
                e
            );
            issues_found += 1;
        }
    }

    println!("\n{} Checking for external tools...", "->".bold().cyan());
    let tool_results = pkg::doctor::check_external_tools();
    if tool_results.essential_missing.is_empty()
        && tool_results.recommended_missing.is_empty()
    {
        println!(
            "{}",
            "All essential and recommended tools are installed.".green()
        );
    } else {
        if !tool_results.essential_missing.is_empty() {
            issues_found += tool_results.essential_missing.len();
            println!("{}: Essential tools are missing:", "Error".red().bold());
            for tool in tool_results.essential_missing {
                println!("  - {}", tool.red());
            }
            println!(
                "Please install these tools as they are required for Zoi to \
                 function correctly."
            );
        }
        if !tool_results.recommended_missing.is_empty() {
            println!(
                "{}: Recommended tools are missing:",
                "Note".yellow().bold()
            );
            for tool in tool_results.recommended_missing {
                println!("  - {}", tool.yellow());
            }
            println!(
                "Zoi will work without these, but some features may be \
                 limited."
            );
        }
    }

    println!("\n{} Checking for registry drift...", "->".bold().cyan());
    match pkg::doctor::check_registry_drift() {
        Ok(drifted) => {
            if drifted.is_empty() {
                println!("{}", "No registry drift detected.".green());
            } else {
                issues_found += drifted.len();
                println!(
                    "{}: Local .pkg.lua files differ from database hash:",
                    "Warning".yellow()
                );
                for d in drifted {
                    println!("  - {d}");
                }
                println!(
                    "This usually means the package registry was synced but \
                     the package wasn't updated."
                );
            }
        }
        Err(e) => {
            eprintln!("{}: Failed to check registry drift: {e}", "Error".red());
            issues_found += 1;
        }
    }

    if !pkg::utils::is_zoios() {
        println!(
            "\n{} Checking dependencies this system provides...",
            "->".bold().cyan()
        );
        match host_provided_issues() {
            Ok(issues) if issues.is_empty() => {
                println!(
                    "{}",
                    "This system still provides every dependency it did at \
                     install time."
                        .green()
                );
            }
            Ok(issues) => {
                issues_found += issues.len();
                println!(
                    "{}: This system no longer provides dependencies that \
                     installed packages rely on:",
                    "Warning".yellow()
                );
                for issue in issues {
                    println!("{issue}");
                }
            }
            Err(e) => {
                eprintln!(
                    "{}: Failed to check host-provided dependencies: {e}",
                    "Error".red()
                );
                issues_found += 1;
            }
        }
    }

    println!(
        "\n{} Checking for lockfile mismatches...",
        "->".bold().cyan()
    );
    match pkg::doctor::check_lockfile_mismatch() {
        Ok(Some(warning)) => {
            issues_found += 1;
            println!("{}: {warning}", "Warning".yellow());
            println!(
                "This lockfile was generated for another system and may lead \
                 to resolution failures."
            );
        }
        Ok(None) => {
            println!("{}", "No lockfile mismatches found.".green());
        }
        Err(e) => {
            eprintln!(
                "{}: Failed to check lockfile mismatch: {e}",
                "Error".red()
            );
            issues_found += 1;
        }
    }

    if issues_found == 0 {
        println!(
            "\n{}",
            "Zoi is looking healthy! No issues found.".green().bold()
        );
    } else {
        println!("\nFound {issues_found} potential issues.");
    }

    Ok(())
}
