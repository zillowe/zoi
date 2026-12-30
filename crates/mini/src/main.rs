//! Zoi Mini: A lightweight, zero-sync package manager.

#[macro_use]
extern crate zoi_core;

/// Internal module for resolving package metadata from the Zoidberg registry in
/// mini mode.
mod mini_resolve;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_core::types::Scope;
use zoi_resolver::resolve::parse_source_string;

/// CLI arguments for Zoi Mini.
#[derive(Parser)]
#[command(
    name = "zoi-mini",
    author,
    about = "Minimal Zoi package manager",
    version
)]
struct MiniCli {
    /// The subcommand to run.
    #[command(subcommand)]
    command: MiniCommands,

    /// Automatically answer yes to all prompts.
    #[arg(
        short = 'y',
        long,
        help = "Automatically answer yes to all prompts",
        global = true
    )]
    yes: bool,

    /// Install packages with this known security problem (or `all`).
    #[arg(
        long = "accept-advisory",
        value_name = "ID",
        help = "Install packages with this known security problem (or 'all'), \
                which --yes does not accept",
        global = true
    )]
    accept_advisories: Vec<String>
}

/// Supported subcommands for Zoi Mini.
#[derive(Subcommand)]
enum MiniCommands {
    /// Installs a package from Zoidberg registry
    #[command(alias = "i")]
    Install {
        /// Package identifier (e.g. hello, @zillowe/hello)
        package: String
    },
    /// Updates an existing installed package
    #[command(alias = "up")]
    Update {
        /// Package name to update
        package: String
    },
    /// Uninstalls an installed package
    #[command(alias = "un")]
    Uninstall {
        /// Package name to uninstall
        package: String
    },
    /// Lists all installed packages
    #[command(alias = "ls")]
    List
}

/// Entry point for Zoi Mini, a lightweight, zero-sync package manager.
///
/// Execution Model:
/// Zoi Mini is designed for one-off installations. It sets `ZOI_MINI_MODE=1`,
/// which tells the underlying Zoi engine to:
/// - Bypass Local DB: Instead of querying the `SQLite` cache, it fetches
///   metadata and vulnerabilities directly from the registry over HTTP.
/// - Skip Registry Sync: It does not require a local Git clone of the registry.
fn main() {
    #[cfg(windows)]
    colored::control::set_virtual_terminal(true).ok();

    // Not `args()`: a tool's arguments can be file names that are not UTF-8.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.is_empty() {
        return;
    }
    // It installs from Zoidberg only, whatever directory it runs in.
    zoi_core::project_trust::ignore_projects();
    if let Some(program_name) =
        zoi_cli::cli::shim_name(args.first(), "zoi-mini")
    {
        let shim_args = args.get(1..).unwrap_or(&[]).to_vec();
        if let Err(e) =
            zoi_cli::pkg::shim::run_shim(&program_name, shim_args, None, None)
        {
            eprintln!("{}: {}", "Shim Error".red().bold(), e);
            std::process::exit(1);
        }
        return;
    }

    let cli = MiniCli::parse();
    zoi_core::advisories::set_accepted(&cli.accept_advisories);
    // SAFETY: We are setting this variable at the very start of main, before
    // any background threads are spawned, which is safe on Unix-like
    // systems.
    unsafe { std::env::set_var("ZOI_MINI_MODE", "1") };

    let result = match cli.command {
        MiniCommands::Install { package } => install(&package, cli.yes),
        MiniCommands::Update { package } => update(&package, cli.yes),
        MiniCommands::Uninstall { package } => uninstall(&package, cli.yes),
        MiniCommands::List => list()
    };

    if let Err(e) = result {
        eprintln!("\n{} {}", "Error:".red().bold(), e);
        eprintln!(
            "\n  If the installation failed, it may require the full Zoi \
             suite."
        );
        eprintln!(
            "  To install Zoi, please visit the documentation: {}",
            "https://zillowe.qzz.io/docs/zds/zoi".cyan()
        );
        std::process::exit(1);
    }
}

/// Returns the handle of the set (default) built-in registry, falling back to
/// "zoidberg" if the built-in definitions are invalid.
fn set_registry_handle() -> String {
    zoi_core::builtin::registry::get_set()
        .ok()
        .flatten()
        .map_or_else(|| "zoidberg".to_string(), |r| r.handle)
}

/// The source that installs the package `name` of `repo`: the sub-package
/// `sub` and the version `version`, when the request names them.
fn install_source(
    registry_handle: &str,
    repo: &str,
    name: &str,
    sub: Option<&str>,
    version: Option<&str>
) -> String {
    zoi_cli::pkg::local::package_source_string(
        registry_handle,
        repo,
        name,
        sub,
        version.unwrap_or_default()
    )
    .trim_end_matches('@')
    .to_string()
}

/// Resolves and installs a package from the central registry.
fn install(package_spec: &str, yes: bool) -> Result<()> {
    let registry_handle = set_registry_handle();
    println!(
        "{} Resolving {} from {}...",
        "::".bold().blue(),
        package_spec.cyan(),
        registry_handle.cyan()
    );

    let index = mini_resolve::fetch_registry_index()?;
    let repo_config = mini_resolve::fetch_registry_config()?;

    let request = parse_source_string(package_spec)?;
    let pkg_name = request.name;
    let version = request.version_spec;

    let (repo, pkg_info_opt) = if let Some(explicit_repo) = request.repo {
        let match_in_index = index
            .packages
            .get(&pkg_name)
            .filter(|p| p.repo == explicit_repo);
        (explicit_repo, match_in_index)
    } else {
        let pkg_info = index.packages.get(&pkg_name).ok_or_else(|| {
            anyhow!(
                "Package '{pkg_name}' not found in {registry_handle} registry"
            )
        })?;

        let is_repo_active = repo_config
            .repos
            .iter()
            .any(|r| r.name == pkg_info.repo && r.active);

        if !is_repo_active {
            return Err(anyhow!(
                "Package '{}' is in repository '{}' which is not active by \
                 default. Use explicit naming like '@{}/{}'",
                pkg_name,
                pkg_info.repo,
                pkg_info.repo,
                pkg_name
            ));
        }
        (pkg_info.repo.clone(), Some(pkg_info))
    };

    if let Some(pkg_info) = pkg_info_opt
        && !mini_resolve::check_vulnerabilities(
            &pkg_name,
            pkg_info,
            version.as_deref().unwrap_or(&pkg_info.version)
        )?
    {
        return Ok(());
    }

    let source = install_source(
        &registry_handle,
        &repo,
        &pkg_name,
        request.sub_package.as_deref(),
        version.as_deref()
    );

    let options = zoi_cli::SourceInstallOptions {
        yes,
        scope_override: Some(Scope::User),
        ..Default::default()
    };

    zoi_cli::install_sources(&[source], &options).map(|_| ())
}

/// Updates a previously installed package.
fn update(package_name: &str, yes: bool) -> Result<()> {
    let registry_handle = set_registry_handle();
    println!(
        "{} Checking for updates for {} from {}...",
        "::".bold().blue(),
        package_name.cyan(),
        registry_handle.cyan()
    );

    let index = mini_resolve::fetch_registry_index()?;
    let repo_config = mini_resolve::fetch_registry_config()?;

    let request = parse_source_string(package_name)?;
    if request.version_spec.is_some() {
        return Err(anyhow!(
            "An update installs the newest version: name the package without \
             one."
        ));
    }
    let pkg_name = request.name;
    let sub_package = request.sub_package;

    let (repo, pkg_info_opt) = if let Some(explicit_repo) = request.repo {
        let match_in_index = index
            .packages
            .get(&pkg_name)
            .filter(|p| p.repo == explicit_repo);
        (explicit_repo, match_in_index)
    } else {
        let pkg_info = index.packages.get(&pkg_name).ok_or_else(|| {
            anyhow!(
                "Package '{pkg_name}' not found in {registry_handle} registry"
            )
        })?;

        let is_repo_active = repo_config
            .repos
            .iter()
            .any(|r| r.name == pkg_info.repo && r.active);

        if !is_repo_active {
            return Err(anyhow!(
                "Package '{}' is in repository '{}' which is not active by \
                 default. Use explicit naming like '@{}/{}'",
                pkg_name,
                pkg_info.repo,
                pkg_info.repo,
                pkg_name
            ));
        }
        (pkg_info.repo.clone(), Some(pkg_info))
    };

    if let Some(pkg_info) = pkg_info_opt
        && !mini_resolve::check_vulnerabilities(
            &pkg_name,
            pkg_info,
            &pkg_info.version
        )?
    {
        return Ok(());
    }

    // Before looking: an interrupted update is undone first.
    let _lock = zoi_cli::cmd::transaction::lock_store(false)?;
    let installed = zoi_cli::pkg::local::is_package_installed(
        &pkg_name,
        Some(repo.as_str()),
        sub_package.as_deref(),
        Scope::User
    )?
    .ok_or_else(|| {
        anyhow!(
            "Package '{pkg_name}' is not installed. Install it with 'zoi-mini \
             install {pkg_name}'."
        )
    })?;
    let pkg_info = pkg_info_opt.ok_or_else(|| {
        anyhow!("Package '@{repo}/{pkg_name}' not found in {registry_handle}")
    })?;
    let (available_epoch, available_version) =
        zoi_core::version::split_epoch(&pkg_info.version);
    let installed_full = zoi_core::version::FullVersion::new(
        installed.epoch,
        &installed.version,
        &installed.revision
    );
    let available_full = zoi_core::version::FullVersion::new(
        available_epoch,
        available_version,
        &pkg_info.revision
    );
    let installed_display = zoi_core::version::display_version(
        installed.epoch,
        &installed.version,
        &installed.revision
    );
    let available_display = zoi_core::version::display_version(
        available_epoch,
        available_version,
        &pkg_info.revision
    );
    if !zoi_core::version::is_newer(installed_full, available_full) {
        println!(
            "{} {} is up to date ({}).",
            "::".bold().green(),
            pkg_name.cyan(),
            installed_display
        );
        return Ok(());
    }

    let source = zoi_cli::pkg::local::package_source_string(
        &registry_handle,
        &repo,
        &pkg_name,
        sub_package.as_deref(),
        ""
    );
    let normalized_source = source.trim_end_matches('@');

    println!(
        "{} Updating {} {} -> {}...",
        "::".bold().blue(),
        pkg_name.cyan(),
        installed_display,
        available_display.green()
    );
    // An installed package is skipped by a plain install, so the newer
    // build goes in as a reinstall.
    let options = zoi_cli::SourceInstallOptions {
        yes,
        force: true,
        scope_override: Some(Scope::User),
        ..Default::default()
    };

    let outcome =
        zoi_cli::install_sources(&[normalized_source.to_string()], &options)?;
    if outcome != zoi_cli::cmd::install::Outcome::Installed {
        println!("{} was not updated.", pkg_name.cyan());
        return Ok(());
    }
    println!(
        "{} Updated {} to {}.",
        "::".bold().green(),
        pkg_name.cyan(),
        available_display
    );
    Ok(())
}

/// Uninstalls an installed package.
fn uninstall(package_name: &str, yes: bool) -> Result<()> {
    let _lock = zoi_cli::cmd::transaction::lock_store(false)?;
    let _unattended = zoi_cli::unattended::start();
    let _interrupts = zoi_cli::interrupt::start_change();
    zoi_cli::pkg::uninstall::run(
        package_name,
        Some(Scope::User),
        yes,
        false,
        false
    )
    .map(|_| ())
}

/// Lists all installed packages.
fn list() -> Result<()> {
    let installed = zoi_cli::pkg::local::get_installed_packages()?;
    if installed.is_empty() {
        println!("No packages installed.");
        return Ok(());
    }

    println!("{:<20} {:<15} {:<15}", "Package", "Version", "Repo");
    println!("{}", "-".repeat(50));
    for pkg in installed {
        let name = if let Some(sub) = pkg.sub_package {
            format!("{}:{}", pkg.name, sub)
        } else {
            pkg.name
        };
        println!(
            "{:<20} {:<15} {:<15}",
            name.cyan(),
            pkg.version.yellow(),
            pkg.repo.dimmed()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source installed for the request `spec`.
    fn source_for(spec: &str) -> String {
        let request = parse_source_string(spec).expect("the request parses");
        install_source(
            "zoidberg",
            "core",
            &request.name,
            request.sub_package.as_deref(),
            request.version_spec.as_deref()
        )
    }

    /// Zoi says the same of what `--yes` does not answer.
    #[test]
    fn yes_does_not_accept_security_problems() {
        let help = <MiniCli as clap::CommandFactory>::command()
            .render_long_help()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(help.contains("which --yes does not accept"), "{help}");
    }

    #[test]
    fn the_requested_sub_package_and_version_are_installed() {
        assert_eq!(source_for("hello"), "#zoidberg@core/hello");
        assert_eq!(source_for("hello@1.0"), "#zoidberg@core/hello@1.0");
        assert_eq!(source_for("hello:dev"), "#zoidberg@core/hello:dev");
        assert_eq!(
            source_for("@core/hello:dev@1.0"),
            "#zoidberg@core/hello:dev@1.0"
        );
    }
}
