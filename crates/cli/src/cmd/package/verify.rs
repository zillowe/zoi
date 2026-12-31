//! Implementation of the `package verify` command.
//!
//! Verifies the integrity of installed packages (rpm -V style, against what
//! was recorded at install time) or of a `.zpa` archive (against its
//! internal pooled manifest).

use std::path::PathBuf;

use anyhow::Result;
use clap::ValueEnum;
use colored::Colorize;
use serde_json::json;

use crate::cmd::repair;
use crate::pkg::install::verify::{self, FileStatus, VerifyStatus};
use crate::pkg::{local, types};

/// What to verify.
#[derive(ValueEnum, Debug, Clone)]
pub enum VerifyTarget {
    /// Verify installed packages.
    Installed,
    /// Verify a `.zpa` archive.
    Archive
}

/// Arguments for the `zoi package verify` command.
#[derive(clap::Parser, Debug)]
pub struct VerifyCommand {
    /// What to verify.
    #[arg(default_value = "installed")]
    pub target: VerifyTarget,

    /// Packages to verify (defaults to every installed package). Only used
    /// with the `installed` target.
    #[arg(value_name = "PACKAGES")]
    pub packages: Vec<String>,

    /// Path to the `.zpa` archive to verify (required with the `archive`
    /// target).
    #[arg(long = "file")]
    pub archive: Option<PathBuf>,

    /// Restrict verification to the given scope (installed target only).
    #[arg(long, value_enum)]
    pub scope: Option<crate::cli::SetupScope>,

    /// Output results as JSON.
    #[arg(long)]
    pub json: bool
}

/// Runs the verify command.
///
/// # Errors
///
/// Returns an error if reading manifests or hashing files fails. Exits with
/// a non-zero status when any verified item reports a problem.
pub fn run(cmd: &VerifyCommand) -> Result<()> {
    match cmd.target {
        VerifyTarget::Archive => run_archive(cmd),
        VerifyTarget::Installed => {
            let (bad, of_system) = check_installed(cmd)?;
            if bad > 0 {
                // On stderr, so JSON output stays whole.
                eprintln!(
                    "{}: {bad} file(s) failed verification. 'zoi package \
                     restore' puts back modes, owners and links; for the \
                     rest, install the package again with 'zoi install \
                     --force'.",
                    "FAILED".red().bold()
                );
                if of_system && let Some(command) = repair::command() {
                    eprintln!(
                        "'{command}' does both for the system's packages, and \
                         checks the boot files too."
                    );
                }
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// Runs archive-level verification against the provided file.
fn run_archive(cmd: &VerifyCommand) -> Result<()> {
    let Some(archive) = cmd.archive.as_ref() else {
        return Err(anyhow::anyhow!(
            "The --file option is required when verifying archives"
        ));
    };

    let report = verify::verify_archive(archive)?;

    if cmd.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{} Verifying archive {}",
            "::".bold().blue(),
            report.archive
        );
        match report.signature.as_str() {
            "valid" => println!(
                "  Embedded signature: {} (key {})",
                "valid".green(),
                report.signer.as_deref().unwrap_or("?")
            ),
            "unchecked" => println!(
                "  Embedded signature: {} (signed by a key that is not in the \
                 keyring; add it with `zoi pgp add` to check it)",
                "unchecked".yellow()
            ),
            "invalid" => {
                println!("  Embedded signature: {}", "INVALID".red().bold());
            }
            _ => println!("  Embedded signature: none")
        }
        println!("  Pooled files checked: {}", report.checked);

        if report.ok {
            println!("{}", "Archive integrity verified.".green());
        } else {
            for issue in &report.issues {
                println!("  {}: {issue}", "PROBLEM".red().bold());
            }
        }
    }

    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

/// The line that names a package above what is said about its files.
pub(super) fn heading(manifest: &types::InstallManifest) -> String {
    let name = match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    };
    let scope = match manifest.scope {
        types::Scope::User => "",
        types::Scope::System => " [system]",
        types::Scope::Project => " [project]"
    };
    format!(
        "{} {} v{}{scope}",
        "::".bold().blue(),
        name.cyan(),
        manifest.version.yellow()
    )
}

/// Prints what is wrong with a file, if anything is.
fn tell(file: &FileStatus) {
    let nothing = matches!(file.status, VerifyStatus::Ok)
        || (file.status == VerifyStatus::Unverified && file.details.is_empty());
    if nothing {
        return;
    }
    let tag = file.status.as_tag();
    let tag = if file.is_damage() {
        tag.red().bold()
    } else {
        tag.yellow()
    };
    let config = if file.config {
        " (configuration file)"
    } else {
        ""
    };
    let mut line =
        format!("  {tag}: {}{config}", file.path.replace("${usrroot}", ""));
    if !file.details.is_empty() {
        line.push_str(": ");
        line.push_str(&file.details.join("; "));
    }
    println!("{line}");
}

/// The installed packages `packages` name, or all without any, of `scope`.
/// Says which of them are not installed.
///
/// # Errors
///
/// Returns an error if the manifests cannot be read.
pub(super) fn installed_packages(
    packages: &[String],
    scope: Option<crate::cli::SetupScope>
) -> Result<Vec<types::InstallManifest>> {
    let all = local::get_installed_packages()?;
    let manifests: Vec<_> = if packages.is_empty() {
        all
    } else {
        let wanted = packages;
        let matches = |p: &String, manifest: &types::InstallManifest| {
            p.eq_ignore_ascii_case(&manifest.name)
                || p.eq_ignore_ascii_case(&manifest.repo)
                || manifest.sub_package.as_deref() == Some(p.as_str())
                || format!("@{}/{}", manifest.repo, manifest.name)
                    .eq_ignore_ascii_case(p)
        };
        for p in wanted {
            if !all.iter().any(|manifest| matches(p, manifest)) {
                eprintln!(
                    "{}: Package not installed: {p}",
                    "Warning".yellow().bold()
                );
            }
        }
        all.into_iter()
            .filter(|manifest| wanted.iter().any(|p| matches(p, manifest)))
            .collect()
    };

    Ok(manifests
        .into_iter()
        .filter(|m| {
            scope.is_none_or(|s| {
                matches!(
                    (s, m.scope),
                    (crate::cli::SetupScope::User, types::Scope::User)
                        | (
                            crate::cli::SetupScope::System,
                            types::Scope::System
                        )
                )
            })
        })
        .collect())
}

/// Runs installed-package verification for matching packages, prints the
/// result and returns the number of files that failed.
///
/// # Errors
///
/// Returns an error if reading manifests or hashing files fails.
pub fn run_installed(cmd: &VerifyCommand) -> Result<usize> {
    check_installed(cmd).map(|(bad, _)| bad)
}

/// Does the work of [`run_installed`]. Also returns whether a file of a
/// package of the system failed.
///
/// # Errors
///
/// Returns an error in the cases named there.
fn check_installed(cmd: &VerifyCommand) -> Result<(usize, bool)> {
    let manifests = installed_packages(&cmd.packages, cmd.scope)?;

    if manifests.is_empty() {
        if !cmd.json {
            println!("No installed packages matched.");
        }
        return Ok((0, false));
    }

    let mut total_bad = 0usize;
    let mut of_system = false;
    let mut json_reports = Vec::new();

    for manifest in &manifests {
        let statuses = verify::verify_installed(manifest)?;
        let bad = statuses.iter().filter(|s| s.is_damage()).count();

        if cmd.json {
            json_reports.push(json!({
                "name": manifest.name,
                "version": manifest.version,
                "sub_package": manifest.sub_package,
                "scope": format!("{:?}", manifest.scope).to_lowercase(),
                "files": statuses,
                "ok": bad == 0
            }));
        } else {
            println!("{}", heading(manifest));

            for status in &statuses {
                tell(status);
            }

            let unverified = statuses
                .iter()
                .filter(|s| s.status == VerifyStatus::Unverified)
                .count();
            if bad > 0 {
                // Told above.
            } else if unverified > 0 {
                println!(
                    "  {} ({unverified} file(s) could not be checked)",
                    "no problems detected".green()
                );
            } else {
                println!("  {}", "all files verified".green());
            }
        }
        total_bad += bad;
        of_system |= bad > 0 && manifest.scope == types::Scope::System;
    }

    if cmd.json {
        println!("{}", serde_json::to_string_pretty(&json_reports)?);
    }

    Ok((total_bad, of_system))
}
