//! Installation of package archive files.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use clap::Parser;

use crate::cli::SetupScope;

/// Command to install a package from a `.zpa` archive file.
#[derive(Parser, Debug)]
pub struct InstallCommand {
    /// Path to the package archive file (e.g. path/to/name-os-arch.zpa)
    #[arg(required = true)]
    pub package_file: PathBuf,
    /// The sub-packages to install from the archive.
    #[arg(long, short, num_args = 1..)]
    pub sub: Option<Vec<String>>,
    /// The scope to install the package to (user or system-wide)
    #[arg(long, value_enum, default_value_t = SetupScope::User)]
    pub scope: SetupScope,
    /// Automatically answer yes to all prompts
    #[arg(long)]
    pub yes: bool
}

/// The install sources for `file` and the requested sub-packages: the file
/// itself, or `file:sub` for each sub-package.
fn archive_sources(file: &str, subs: Vec<String>) -> Vec<String> {
    if subs.is_empty() {
        return vec![file.to_string()];
    }
    subs.into_iter()
        .map(|sub| format!("{file}:{sub}"))
        .collect()
}

/// Runs the package installation command.
///
/// This installs a package from a local `.zpa` archive into the specified
/// scope, through the same pipeline as `zoi install <file>`: host and scope
/// checks, dependencies, the installed manifest and records, and a
/// transaction, so the package can be listed, updated and uninstalled.
///
/// # Errors
///
/// Returns an error if the package file cannot be read, if dependencies cannot
/// be resolved, or if the installation fails.
pub fn run(args: InstallCommand) -> Result<()> {
    if !args.package_file.is_file() {
        return Err(anyhow!(
            "Package archive not found: {}",
            args.package_file.display()
        ));
    }
    let scope = match args.scope {
        SetupScope::User => crate::cli::InstallScope::User,
        SetupScope::System => crate::cli::InstallScope::System
    };
    let file = args.package_file.to_string_lossy();
    // A bare file name would be read as a package name.
    let file = if args.package_file.components().count() == 1 {
        format!("./{file}")
    } else {
        file.into_owned()
    };
    let sources = archive_sources(&file, args.sub.unwrap_or_default());
    crate::cmd::install::run(
        &sources,
        None,
        false,
        false,
        args.yes,
        Some(scope),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        true,
        None
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::archive_sources;

    #[test]
    fn sources_name_each_requested_sub_package() {
        assert_eq!(archive_sources("./a.zpa", Vec::new()), vec!["./a.zpa"]);
        assert_eq!(
            archive_sources(
                "./a.zpa",
                vec!["cli".to_string(), "doc".to_string()]
            ),
            vec!["./a.zpa:cli", "./a.zpa:doc"]
        );
    }
}
