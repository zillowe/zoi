//! Implementation of the `package lint` command.
//!
//! Checks built `.zpa` archives for packaging faults: ELF hardening, build
//! paths in RPATH/RUNPATH, debug information outside `:debug`, permissions,
//! libtool archives, static libraries, licenses and empty sub-packages.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::lint::{
    CHECKS, Finding, Level, lint_archive, lint_recipe_sources
};

/// The exit status when an archive has errors (or warnings, with `--strict`).
const EXIT_FINDINGS: i32 = 1;

/// Arguments for the `zoi package lint` command.
#[derive(clap::Parser, Debug)]
pub struct LintCommand {
    /// Built `.zpa` archives to check
    #[arg(required_unless_present_any = ["list", "recipe"])]
    pub archives: Vec<PathBuf>,

    /// The package's recipe, whose `lint_ignore` waives checks and whose
    /// `sources` are checked too
    #[arg(long)]
    pub recipe: Option<PathBuf>,

    /// Checks to leave out, comma-separated (see --list)
    #[arg(long, value_delimiter = ',')]
    pub ignore: Vec<String>,

    /// Fail on warnings too, not only on errors
    #[arg(long)]
    pub strict: bool,

    /// Print the findings as JSON
    #[arg(long)]
    pub json: bool,

    /// List every check with its level and exit
    #[arg(long)]
    pub list: bool
}

/// Prints every check, its level and what it finds.
fn list_checks() {
    for check in CHECKS {
        let level = match check.level {
            Level::Error => check.level.to_string().red(),
            Level::Warning => check.level.to_string().yellow(),
            Level::Info => check.level.to_string().blue()
        };
        println!("{:<22} {level:<8} {}", check.keyword, check.description);
    }
}

/// The checks to leave out: `--ignore` and the recipe's `lint_ignore`.
fn waived(cmd: &LintCommand) -> Result<HashSet<String>> {
    let mut ignore: HashSet<String> = cmd
        .ignore
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(recipe) = &cmd.recipe {
        let path = recipe
            .to_str()
            .ok_or_else(|| anyhow!("The recipe path is not UTF-8"))?;
        let pkg =
            crate::pkg::lua::parser::parse_lua_package(path, None, None, true)?;
        ignore.extend(pkg.lint_ignore.unwrap_or_default());
    }
    for keyword in &ignore {
        if !CHECKS.iter().any(|check| check.keyword == keyword) {
            eprintln!(
                "{} Unknown check '{keyword}' (see zoi package lint --list)",
                "Warning:".yellow()
            );
        }
    }
    Ok(ignore)
}

/// Prints `findings` of the archive `name` for people.
fn print_findings(name: &str, findings: &[Finding]) {
    if findings.is_empty() {
        println!("{} {name}: no findings", "::".bold().green());
        return;
    }
    println!("{} {name}:", "::".bold().blue());
    for finding in findings {
        let line = finding.to_string();
        let line = match finding.level {
            Level::Error => line.red(),
            Level::Warning => line.yellow(),
            Level::Info => line.normal()
        };
        println!("  {line}");
    }
}

/// Runs the `package lint` command: checks each archive, prints what it
/// found, and exits with status 1 when there are errors (with `--strict`,
/// also warnings).
///
/// # Errors
///
/// Returns an error if an archive or the recipe cannot be read.
pub fn run(cmd: &LintCommand) -> Result<()> {
    if cmd.list {
        list_checks();
        return Ok(());
    }
    let ignore = waived(cmd)?;
    let mut failing = false;
    let mut report = serde_json::Map::new();
    if let Some(recipe) = &cmd.recipe {
        let findings = lint_recipe_sources(recipe, &ignore)?;
        failing |= findings.iter().any(|finding| {
            finding.level == Level::Error
                || (cmd.strict && finding.level == Level::Warning)
        });
        let name = recipe.display().to_string();
        if cmd.json {
            report.insert(name, serde_json::to_value(&findings)?);
        } else {
            print_findings(&name, &findings);
        }
    }
    for archive in &cmd.archives {
        let findings = lint_archive(archive, &ignore)?;
        failing |= findings.iter().any(|finding| {
            finding.level == Level::Error
                || (cmd.strict && finding.level == Level::Warning)
        });
        let name = archive.display().to_string();
        if cmd.json {
            report.insert(name, serde_json::to_value(&findings)?);
        } else {
            print_findings(&name, &findings);
        }
    }
    if cmd.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    if failing {
        std::process::exit(EXIT_FINDINGS);
    }
    Ok(())
}
