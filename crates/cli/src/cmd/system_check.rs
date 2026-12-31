//! Says what a `system.lua` would break before it is applied
//! ([`zoi_system::check`]), and leaves the decision to the user.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
use zoi_core::types::{InstallManifest, Scope};
use zoi_system::check::{Facts, Finding, Severity, check};
use zoi_system::config::SystemConfig;
use zoi_uninstall::plan::{Installed, same_package};

use crate::cmd::system::{
    installed_for, keep_needed, keep_protected, undeclared_system_packages
};

/// What applying `config` to the running system breaks.
pub(crate) fn findings(config: &SystemConfig) -> Vec<Finding> {
    let (installs, removed) = package_changes(config);
    check(
        Path::new("/"),
        config,
        &Facts::of_this_system(installs, removed)
    )
}

/// Whether `config` lists a package that is not installed, and the files, from
/// the root, of the packages that go when it is applied.
fn package_changes(config: &SystemConfig) -> (bool, HashSet<String>) {
    let installed = zoi_resolver::local::get_installed_packages();
    let Ok(installed) = installed else {
        // What is missing may be among those that are not known.
        return (true, HashSet::new());
    };
    let installs = config
        .packages
        .iter()
        .any(|spec| installed_for(spec, &installed, Scope::System).is_none());
    let all = installed.clone();
    let Ok(installed) = Installed::new(installed) else {
        return (installs, HashSet::new());
    };
    let mut going = undeclared_system_packages(config);
    keep_protected(&installed, &mut going);
    keep_needed(&installed, &mut going);
    if crate::cmd::uninstall::args::cleans_requirements() {
        let unneeded = installed.unneeded_without(&going);
        going.extend(unneeded);
    }
    let mut removed: HashSet<String> =
        going.iter().flat_map(files_from_root).collect();
    // A file that a package which stays has as well is kept.
    for file in all
        .iter()
        .filter(|manifest| !going.iter().any(|m| same_package(m, manifest)))
        .flat_map(files_from_root)
    {
        removed.remove(&file);
    }
    (installs, removed)
}

/// The files of `manifest`, from the root without the first slash.
fn files_from_root(manifest: &InstallManifest) -> impl Iterator<Item = String> {
    manifest.installed_files.iter().map(|file| {
        file.strip_prefix("${usrroot}")
            .unwrap_or(file)
            .trim_start_matches('/')
            .to_string()
    })
}

/// Prints `findings`, each with its reason and how to correct it.
pub(crate) fn print(findings: &[Finding]) {
    for finding in findings {
        let kind = match finding.severity {
            Severity::Breaks => "Breaks the system:".red().bold(),
            Severity::Warning => "Warning:".yellow().bold()
        };
        eprintln!("{kind} {}", finding.setting.bold());
        eprintln!("  {}", finding.why);
        eprintln!("  {} {}", "How to correct it:".bold(), finding.fix);
    }
}

/// Checks `config` before it is applied to the running system. When it breaks
/// the system, the user is asked whether to apply it even so, which sets
/// [`SystemConfig::anyway`]; `--yes` is no answer to that. When nobody can be
/// asked, it is refused: `how` is what to run instead.
///
/// # Errors
///
/// Returns an error when it breaks the system and is not to be applied.
pub(crate) fn confirm(config: &mut SystemConfig, how: &str) -> Result<()> {
    // Applying it is refused without root, and the check needs it to read
    // the accounts.
    if !zoi_core::utils::is_effective_root() {
        return Ok(());
    }
    let findings = findings(config);
    let (breaks, warnings): (Vec<_>, Vec<_>) = findings
        .into_iter()
        .partition(|finding| finding.severity == Severity::Breaks);
    print(&warnings);
    if breaks.is_empty() {
        return Ok(());
    }
    if config.anyway {
        print(&breaks);
        eprintln!("Applying it anyway (--anyway).");
        return Ok(());
    }
    if !zoi_core::utils::can_ask() {
        // The error is all that a program which runs Zoi shows.
        return Err(anyhow!("{}", refusal(&breaks, how)));
    }
    print(&breaks);
    if zoi_core::utils::ask_for_confirmation(
        "This configuration would break the system. Apply it anyway?",
        false
    ) {
        config.anyway = true;
        return Ok(());
    }
    Err(anyhow!("Nothing was changed."))
}

/// Why a configuration with the findings `breaks` is not applied, and `how` it
/// is.
fn refusal(breaks: &[Finding], how: &str) -> String {
    let list: Vec<String> = breaks
        .iter()
        .map(|finding| format!("- {}", finding.text()))
        .collect();
    format!(
        "This configuration would break the system, so nothing was \
         changed:\n{}\n{how}",
        list.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_says_everything() {
        let finding = Finding {
            setting: "users".to_string(),
            severity: Severity::Breaks,
            why: "Nobody could log in.".to_string(),
            fix: "Leave a password.".to_string()
        };
        assert_eq!(
            refusal(&[finding], "Run it with --anyway."),
            "This configuration would break the system, so nothing was \
             changed:\n- users: Nobody could log in. Leave a password.\nRun \
             it with --anyway."
        );
    }
}
