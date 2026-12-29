//! Implementation of the `doctor` command for diagnosing system issues.

use std::fmt::Write as _;

use anyhow::Result;
use colored::Colorize;
use serde::Serialize;

use crate::pkg;

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    /// Something does not work.
    Error,
    /// Something may not work, or needs a look.
    Warning,
    /// Good to know: it is not counted as an issue.
    Note
}

/// What does something about a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    /// What it does, the same for every finding it is for.
    pub id: &'static str,
    /// Whether it needs the administrator: `user` or `system`.
    pub scope: &'static str,
    /// What it does, for people.
    pub about: &'static str,
    /// The arguments for `zoi` that do it.
    pub command: &'static [&'static str]
}

/// Something the doctor found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The kind of finding, for programs.
    pub id: &'static str,
    /// How much it matters.
    pub level: Level,
    /// What is wrong, in a sentence.
    pub title: String,
    /// What is known about it, or what a person can do.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// What does something about it, when Zoi can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
    /// Its line in the list below the check's heading, when it has one.
    #[serde(skip)]
    line: Option<String>
}

impl Finding {
    /// A warning.
    fn warning(id: &'static str, title: impl Into<String>) -> Self {
        Self {
            id,
            level: Level::Warning,
            title: title.into(),
            detail: String::new(),
            fix: None,
            line: None
        }
    }

    /// With `detail`.
    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    /// As `line` in a list.
    fn line(mut self, line: impl Into<String>) -> Self {
        self.line = Some(line.into());
        self
    }

    /// With `fix`.
    fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }

    /// With another `level`.
    fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }
}

/// `zoi sync`.
const SYNC: Fix = Fix {
    id: "sync",
    scope: "user",
    about: "Fetch the registries' lists again",
    command: &["sync"]
};

/// `zoi autoremove`.
const AUTOREMOVE: Fix = Fix {
    id: "autoremove",
    scope: "user",
    about: "Remove what nothing needs",
    command: &["autoremove"]
};

/// `zoi doctor --fix ghost-dependents`.
const PRUNE: Fix = Fix {
    id: "ghost-dependents",
    scope: "user",
    about: "Forget the packages that are gone",
    command: &["doctor", "--fix", "ghost-dependents"]
};

/// `zoi system boot regenerate`.
const BOOT: Fix = Fix {
    id: "boot-files",
    scope: "system",
    about: "Write the boot files again",
    command: &["system", "boot", "regenerate"]
};

/// One of the doctor's checks.
struct Check {
    /// What it does, for people.
    doing: &'static str,
    /// Said when it finds nothing.
    good: &'static str,
    /// Said above a list of what it finds.
    heading: &'static str,
    /// Said below.
    advice: &'static str,
    /// Does it.
    run: fn() -> Result<Vec<Finding>>
}

/// The checks every system gets, in order.
const CHECKS: &[Check] = &[
    Check {
        doing: "Checking for broken symlinks",
        good: "No broken symlinks found.",
        heading: "Broken symlinks",
        advice: "Consider running 'zoi uninstall <package>' and reinstalling \
                 it for the affected packages.",
        run: || {
            Ok(pkg::doctor::check_broken_symlinks()?
                .iter()
                .map(|link| {
                    let link = link.display().to_string();
                    Finding::warning(
                        "broken-link",
                        format!("The link {link} leads nowhere.")
                    )
                    .detail("Installing the package it is from again mends it.")
                    .line(link)
                })
                .collect())
        }
    },
    Check {
        doing: "Checking PATH configuration",
        good: "PATH configuration looks good.",
        heading: "",
        advice: "Please run 'zoi shell <shell>' to add Zoi's binary directory \
                 to your PATH.",
        run: || {
            Ok(pkg::doctor::check_path_configuration()?
                .map(|warning| {
                    Finding::warning("path", warning).detail(
                        "'zoi shell <shell>' adds Zoi's binary directory."
                    )
                })
                .into_iter()
                .collect())
        }
    },
    Check {
        doing: "Checking for outdated repositories",
        good: "Repositories look up to date.",
        heading: "",
        advice: "Consider running 'zoi sync' to update your local package \
                 database.",
        run: || {
            Ok(pkg::doctor::check_outdated_repos()?
                .map(|warning| {
                    Finding::warning("outdated-lists", warning).fix(SYNC)
                })
                .into_iter()
                .collect())
        }
    },
    Check {
        doing: "Checking for duplicate package IDs",
        good: "No duplicate package IDs found.",
        heading: "Duplicate package IDs across registries",
        advice: "This may cause ambiguity during installation. Consider \
                 specifying the registry handle (e.g. #registry@repo/name).",
        run: || {
            Ok(pkg::doctor::check_duplicate_packages()?
                .into_iter()
                .map(|(id, registries)| {
                    let registries = registries.join(", ");
                    Finding::warning(
                        "duplicate-package",
                        format!("Several registries have {id}: {registries}.")
                    )
                    .detail("Name the registry when you install it.")
                    .line(format!("{} (found in: {registries})", id.cyan()))
                })
                .collect())
        }
    },
    Check {
        doing: "Checking PGP configurations",
        good: "PGP configuration looks valid.",
        heading: "The following trusted PGP keys are missing from your keyring",
        advice: "Run 'zoi pgp add --name <name> --url <url>' to add missing \
                 keys.",
        run: || {
            Ok(pkg::doctor::check_pgp_configuration()?
                .into_iter()
                .map(|key| {
                    Finding::warning(
                        "missing-key",
                        format!("The trusted PGP key {key} is missing.")
                    )
                    .detail("'zoi pgp add' adds it.")
                    .line(key.red().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Validating zoi.lock integrity",
        good: "zoi.lock integrity is good.",
        heading: "The following packages are recorded but missing from the \
                  store",
        advice: "Your package record file is out of sync with the actual \
                 installation store.",
        run: || {
            Ok(pkg::doctor::validate_lockfile_integrity()?
                .into_iter()
                .map(|package| {
                    Finding::warning(
                        "missing-package",
                        format!(
                            "{package} is recorded as installed, but its \
                             files are gone."
                        )
                    )
                    .detail("Install it again, or uninstall it.")
                    .line(package.red().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for orphaned packages",
        good: "No orphaned packages found.",
        heading: "Orphaned packages (unused dependencies)",
        advice: "Consider running 'zoi autoremove' to clean up these packages.",
        run: || {
            Ok(pkg::doctor::check_orphaned_packages()?
                .into_iter()
                .map(|package| {
                    Finding::warning(
                        "unused-package",
                        format!("Nothing needs {package} any more.")
                    )
                    .fix(AUTOREMOVE)
                    .line(package.cyan().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for ghost dependents",
        good: "No ghost dependents found.",
        heading: "Broken dependent links (ghost-dependents)",
        advice: "Run 'zoi doctor --fix ghost-dependents' to prune them.",
        run: || {
            Ok(pkg::doctor::check_ghost_dependents()?
                .into_iter()
                .map(|(_, parent)| {
                    Finding::warning(
                        "ghost-dependent",
                        format!(
                            "A package is kept for {parent}, which is not \
                             installed."
                        )
                    )
                    .fix(PRUNE)
                    .line(format!("parent missing: {}", parent.cyan()))
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for external tools",
        good: "All essential and recommended tools are installed.",
        heading: "Tools are missing",
        advice: "Zoi needs the essential ones to work; without the others \
                 some features are limited.",
        run: || Ok(missing_tools())
    },
    Check {
        doing: "Checking for registry drift",
        good: "No registry drift detected.",
        heading: "Local .pkg.lua files differ from database hash",
        advice: "This usually means the package registry was synced but the \
                 package wasn't updated.",
        run: || {
            Ok(pkg::doctor::check_registry_drift()?
                .into_iter()
                .map(|drifted| {
                    Finding::warning(
                        "registry-drift",
                        format!(
                            "The recipe of a package is not the one its \
                             registry's list was made from: {drifted}"
                        )
                    )
                    .fix(SYNC)
                    .line(drifted)
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for lockfile mismatches",
        good: "No lockfile mismatches found.",
        heading: "",
        advice: "This lockfile was generated for another system and may lead \
                 to resolution failures.",
        run: || {
            Ok(pkg::doctor::check_lockfile_mismatch()?
                .map(|warning| Finding::warning("lockfile-mismatch", warning))
                .into_iter()
                .collect())
        }
    }
];

/// Whether the packages of the host count, which they do not on `ZoiOS`.
const HOST_PROVIDED: Check = Check {
    doing: "Checking dependencies this system provides",
    good: "This system still provides every dependency it did at install time.",
    heading: "This system no longer provides dependencies that installed \
              packages rely on",
    advice: "",
    run: host_provided_issues
};

/// Whether the boot menu's kernels are there.
const BOOT_MENU: Check = Check {
    doing: "Checking the boot menu",
    good: "Every kernel in the boot menu has its files.",
    heading: "Problems with the boot menu",
    advice: "Run 'sudo zoi system boot regenerate' before you restart.",
    run: || {
        Ok(
            zoi_system::menu_check::check(&zoi_system::kernel::system_root())
                .unwrap_or_default()
                .into_iter()
                .map(|problem| {
                    Finding::warning("boot-menu", problem.text.clone())
                        .detail("Do this before you restart.")
                        .fix(BOOT)
                        .line(problem.text)
                })
                .collect()
        )
    }
};

/// The tools that are not installed.
fn missing_tools() -> Vec<Finding> {
    let tools = pkg::doctor::check_external_tools();
    let essential = tools.essential_missing.into_iter().map(|tool| {
        Finding::warning(
            "missing-tool",
            format!("{tool} is not installed, and Zoi needs it.")
        )
        .level(Level::Error)
        .line(format!("{} (essential)", tool.red()))
    });
    let recommended = tools.recommended_missing.into_iter().map(|tool| {
        Finding::warning(
            "missing-tool",
            format!(
                "{tool} is not installed: some of what Zoi does is limited \
                 without it."
            )
        )
        .level(Level::Note)
        .line(format!("{} (recommended)", tool.yellow()))
    });
    essential.chain(recommended).collect()
}

/// The dependencies recorded as provided by this system (`host_provided` in
/// zoi.lock) that it no longer provides: one entry per dependency, with
/// what is missing, which packages need it and how to get it back.
///
/// # Errors
///
/// Returns an error if the lockfiles cannot be read.
fn host_provided_issues() -> Result<Vec<Finding>> {
    use std::collections::BTreeMap;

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
        let parents = parents.join(", ");
        let missing = missing.join(", ");
        let mut line = format!(
            "{} (needed by {parents})\n      missing: {missing}",
            name.cyan()
        );
        let mut detail = format!("Missing: {missing}.");
        if let Some(command) = pkg::install::compat::host_hint(&compat) {
            let _ = write!(line, "\n      install it with: {command}");
            let _ = write!(detail, " Install it with: {command}");
        }
        issues.push(
            Finding::warning(
                "host-dependency",
                format!(
                    "This system has no {name} any more, which {parents} \
                     needs."
                )
            )
            .detail(detail)
            .line(line)
        );
    }
    Ok(issues)
}

/// The transactions that were interrupted. Those of a Zoi that is running are
/// not.
fn interrupted() -> Result<Vec<Finding>> {
    if zoi_core::lock::is_held() {
        return Ok(Vec::new());
    }
    Ok(pkg::transaction::interrupted()?
        .iter()
        .map(|tx| {
            Finding::warning(
                "interrupted",
                format!(
                    "A change that began at {} did not finish.",
                    tx.start_time
                )
            )
            .detail(format!(
                "Undo it with 'zoi transaction undo {}', or keep what it did \
                 with 'zoi transaction commit {}'.",
                tx.id, tx.id
            ))
        })
        .collect())
}

/// Whether the boot files were not written again after a rollback. zoid holds
/// the lock while it writes them.
fn boot_files_are_old() -> Option<Finding> {
    let old = zoi_core::utils::is_effective_root()
        && !zoi_core::lock::is_held()
        && zoi_system::snapshot::SnapshotManager::detect(
            &zoi_system::snapshot::SystemRunner
        )
        .is_ok_and(|manager| manager.needs_resync());
    old.then(|| {
        Finding::warning(
            "boot-files",
            "The boot files were not written again after a rollback, finished \
             or interrupted, so the boot menu can lack kernels."
        )
        .detail(
            "zoid does that when it starts ('systemctl status zoid' tells why \
             it did not), or run 'sudo zoi system boot regenerate'."
        )
        .fix(BOOT)
    })
}

/// Whether the system runs from a snapshot. What is found then is about the
/// snapshot, and its boot files are not in `/boot`, which is the normal
/// system's.
fn runs_from_a_snapshot() -> Option<Finding> {
    zoi_system::snapshot::running_from().map(|number| {
        Finding::warning(
            "booted-snapshot",
            format!("The system runs from snapshot {number}.")
        )
        .detail(
            "Changes to it are lost at the next start, and the boot files are \
             not looked at. To keep it, run 'sudo zoi system snapshot \
             rollback' and restart. To go back to the normal system, restart."
        )
        .level(Level::Note)
    })
}

/// The checks this system gets, in order.
fn checks() -> Vec<&'static Check> {
    let mut checks: Vec<&'static Check> = CHECKS.iter().collect();
    if !pkg::utils::is_zoios() {
        checks.push(&HOST_PROVIDED);
    }
    let root = zoi_system::kernel::system_root();
    // Only root can read the boot partition.
    if (pkg::utils::is_zoios() || root != std::path::Path::new("/"))
        && zoi_core::utils::is_effective_root()
        && zoi_system::snapshot::running_from().is_none()
        && zoi_system::menu_check::check(&root).is_some()
    {
        checks.push(&BOOT_MENU);
    }
    checks
}

/// The finding for a check that could not be made: what it was `doing`, and
/// why.
fn could_not(doing: &str, error: &anyhow::Error) -> Finding {
    Finding::warning("check-failed", format!("{doing} failed: {error:#}"))
        .level(Level::Error)
}

/// Everything the doctor finds.
#[must_use]
pub fn findings() -> Vec<Finding> {
    let mut found = Vec::from_iter(runs_from_a_snapshot());
    found.extend(interrupted().unwrap_or_else(|e| {
        vec![could_not("Looking for interrupted transactions", &e)]
    }));
    for check in checks() {
        match (check.run)() {
            Ok(more) => found.extend(more),
            Err(e) => found.push(could_not(check.doing, &e))
        }
    }
    found.extend(boot_files_are_old());
    found
}

/// [`findings`] as `zoi doctor --json` prints them.
#[must_use]
pub fn report() -> serde_json::Value {
    serde_json::json!({
        "schema": "zoi.doctor.v1",
        "findings": findings()
    })
}

/// Writes this user's database of installed packages anew, from the package
/// store (`zoi doctor --rebuild-db`).
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or the database
/// cannot be written.
pub fn rebuild_db() -> Result<()> {
    println!(
        "{} Rebuilding the database of installed packages...",
        "::".bold().blue()
    );
    let rebuilt = pkg::uninstall::database::rebuild()?;
    if let Some(path) = rebuilt.damaged {
        println!("The old one was damaged. It is kept as {}.", path.display());
    }
    println!(
        "{}",
        format!("{} installed package(s) recorded.", rebuilt.packages).green()
    );
    Ok(())
}

/// Forgets the packages that others are kept for but that are not installed
/// (`zoi doctor --fix ghost-dependents`).
///
/// # Errors
///
/// Returns an error if they cannot be looked for or forgotten.
pub fn prune_dependents() -> Result<()> {
    let ghosts = pkg::doctor::check_ghost_dependents()?;
    if ghosts.is_empty() {
        println!("{}", "No ghost dependents found.".green());
        return Ok(());
    }
    pkg::doctor::prune_ghost_dependents(&ghosts)?;
    println!(
        "{}",
        format!("Pruned {} broken dependent link(s).", ghosts.len()).green()
    );
    Ok(())
}

/// Runs the `doctor` command to diagnose system issues.
///
/// # Errors
///
/// Returns an error if pruning ghost dependents fails.
pub fn run() -> Result<()> {
    println!("{} Running Zoi doctor...", "::".bold().blue());
    println!("Checking your system for potential issues...");
    if let Some(finding) = runs_from_a_snapshot() {
        println!("\n{}: {} {}", "Note".cyan(), finding.title, finding.detail);
    }

    // One of a Zoi that is running is not interrupted.
    let mut issues = if zoi_core::lock::is_held() {
        0
    } else {
        crate::cmd::transaction::warn_interrupted()
    };
    for check in checks() {
        println!("\n{} {}...", "->".bold().cyan(), check.doing);
        let found = match (check.run)() {
            Ok(found) => found,
            Err(e) => {
                eprintln!("{}: {} failed: {e}", "Error".red(), check.doing);
                issues += 1;
                continue;
            }
        };
        if found.is_empty() {
            println!("{}", check.good.green());
            continue;
        }
        issues += print_found(check, &found);
        if found.iter().any(|finding| finding.fix == Some(PRUNE))
            && crate::utils::ask_for_confirmation(
                "\nDo you want to prune these broken links?",
                false
            )
        {
            prune_dependents()?;
            issues -= found.len();
        }
    }
    if let Some(finding) = boot_files_are_old() {
        issues += 1;
        println!(
            "\n{}: {} {}",
            "Warning".yellow(),
            finding.title,
            finding.detail
        );
    }

    if issues == 0 {
        println!(
            "\n{}",
            "Zoi is looking healthy! No issues found.".green().bold()
        );
    } else {
        println!("\nFound {issues} potential issues.");
    }
    Ok(())
}

/// Prints what `check` found, and returns how many issues that is.
fn print_found(check: &Check, found: &[Finding]) -> usize {
    let label = if found.iter().any(|f| f.level == Level::Error) {
        "Error".red().bold()
    } else if found.iter().all(|f| f.level == Level::Note) {
        "Note".yellow().bold()
    } else {
        "Warning".yellow()
    };
    if !check.heading.is_empty() {
        println!("{label}: {} ({}):", check.heading, found.len());
    }
    for finding in found {
        match &finding.line {
            Some(line) => println!("  - {line}"),
            None => println!("{label}: {}", finding.title)
        }
    }
    if !check.advice.is_empty() {
        println!("\n{}", check.advice);
    }
    found.iter().filter(|f| f.level != Level::Note).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_looks_as_documented() {
        let orphan = Finding::warning("unused-package", "Nothing needs a.")
            .fix(AUTOREMOVE)
            .line("a");
        assert_eq!(
            serde_json::to_value(&orphan).expect("JSON"),
            serde_json::json!({
                "id": "unused-package",
                "level": "warning",
                "title": "Nothing needs a.",
                "fix": {
                    "id": "autoremove",
                    "scope": "user",
                    "about": "Remove what nothing needs",
                    "command": ["autoremove"]
                }
            })
        );
        let note = Finding::warning("missing-tool", "less")
            .level(Level::Note)
            .detail("more");
        assert_eq!(
            serde_json::to_value(&note).expect("JSON"),
            serde_json::json!({
                "id": "missing-tool",
                "level": "note",
                "title": "less",
                "detail": "more"
            })
        );
    }

    #[test]
    fn a_note_is_no_issue() {
        let check = CHECKS.first().expect("a check");
        let note = Finding::warning("a", "b").level(Level::Note);
        let warning = Finding::warning("a", "b").line("b");
        assert_eq!(print_found(check, &[note, warning]), 1);
    }
}
