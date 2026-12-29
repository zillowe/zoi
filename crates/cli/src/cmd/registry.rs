//! Logic for the `registry` command.
//!
//! This module provides commands for managing Zoi registries, including
//! initialization, metadata generation, and package/advisory management.

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::Colorize;

/// The root registry management command.
#[derive(Parser, Debug)]
pub struct RegistryCommand {
    /// The specific registry subcommand to execute.
    #[command(subcommand)]
    pub command: RegistryCommands
}

/// Available registry subcommands.
#[derive(Subcommand, Debug)]
pub enum RegistryCommands {
    /// Initialize a new Zoi registry
    Init {
        /// Path where the registry should be initialized
        #[arg(default_value = ".")]
        path: std::path::PathBuf
    },
    /// Generate metadata files (packages.json and advisories.json), and
    /// with --index the per-platform index clients sync from
    #[command(alias = "gen-meta")]
    GenerateMetadata {
        /// Also write index/<PLATFORM>.jsonl, the evaluated packages and
        /// their published archives, for this platform (repeatable). Looks
        /// up the .hash, .size, .files and .deps of archives not in the
        /// previous index
        #[arg(long = "index", value_name = "PLATFORM")]
        index: Vec<String>,
        /// Publish the file lists at this URL instead of in the tree:
        /// `{file}` is their file name (`{platform}`, `{digest}` also work).
        /// They are written to --filelists-out, to be uploaded there
        #[arg(long, value_name = "URL", requires = "index")]
        filelists_url: Option<String>,
        /// Where to write file lists published at --filelists-url
        #[arg(long, value_name = "DIR", requires = "filelists_url")]
        filelists_out: Option<std::path::PathBuf>,
        /// Publish the list of the older builds the registry still keeps at
        /// this URL instead of in the tree, like --filelists-url
        #[arg(long, value_name = "URL", requires = "index")]
        versions_url: Option<String>,
        /// Where to write the list published at --versions-url
        #[arg(long, value_name = "DIR", requires = "versions_url")]
        versions_out: Option<std::path::PathBuf>,
        /// Look up the archives of this recipe again, even when the index
        /// has them (after a rebuild; path relative to the registry,
        /// repeatable)
        #[arg(long, value_name = "RECIPE", requires = "index")]
        refresh: Vec<String>,
        /// Look up every archive again
        #[arg(long, requires = "index")]
        refresh_all: bool
    },
    /// Check registry integrity and validate packages
    #[command(aliases = ["lint", "audit"])]
    Check,
    /// Add a new package to the registry
    #[command(alias = "add-pkg")]
    AddPackage {
        /// Name of the package to add
        name: Option<String>,
        /// Repository tier (e.g. community, main)
        #[arg(long, short)]
        repo: Option<String>
    },
    /// Add a new security advisory for a package
    #[command(alias = "sec")]
    AddAdvisory {
        /// Package name to add an advisory for
        package: Option<String>,
        /// Repository tier (e.g. community, main)
        #[arg(long, short)]
        repo: Option<String>
    },
    /// Build a .zrepo snapshot of this registry, plus its zsync control file
    #[command(alias = "snapshot")]
    Zrepo {
        /// Registry directory to snapshot. Defaults to the current directory
        #[arg(default_value = ".")]
        path: std::path::PathBuf,
        /// Where to write the .zrepo. Defaults to <handle>.zrepo
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// Sign the snapshot. Secret key file(s) to sign with, comma-separated
        /// (or env:VAR); encrypted keys are unlocked with
        /// `ZOI_SIGNING_PASSWORD`
        #[arg(long)]
        sign: Option<String>
    }
}

/// Run the registry management command.
///
/// # Errors
///
/// This function returns an error if any of the underlying registry operations
/// (initialization, metadata generation, checking, adding packages/advisories,
/// or building a snapshot and its update patch) fail.
pub fn run(args: RegistryCommand) -> Result<()> {
    let registry_root = std::path::Path::new(".");
    match args.command {
        RegistryCommands::Init { path } => crate::pkg::registry::init(&path),
        RegistryCommands::GenerateMetadata {
            index,
            filelists_url,
            filelists_out,
            versions_url,
            versions_out,
            refresh,
            refresh_all
        } => {
            crate::pkg::registry::generate_metadata(registry_root)?;
            if index.is_empty() {
                return Ok(());
            }
            generate_index(
                registry_root,
                &crate::pkg::sync::index::IndexOptions {
                    platforms: index,
                    filelists_url,
                    filelists_out,
                    versions_url,
                    versions_out,
                    refresh,
                    refresh_all
                }
            )
        }
        RegistryCommands::Check => crate::pkg::registry::check(registry_root),
        RegistryCommands::AddPackage { name, repo } => {
            crate::pkg::registry::add_package(
                registry_root,
                name.as_deref(),
                repo.as_deref()
            )
        }
        RegistryCommands::AddAdvisory { package, repo } => {
            crate::pkg::registry::add_advisory(
                registry_root,
                package.as_deref(),
                repo.as_deref()
            )
        }
        RegistryCommands::Zrepo { path, output, sign } => {
            build_zrepo(&path, output.as_deref(), sign.as_deref())
        }
    }
}

/// Writes the registry's per-platform index and reports what it did.
///
/// # Errors
///
/// Returns an error if the index cannot be written.
fn generate_index(
    registry_root: &std::path::Path,
    opts: &crate::pkg::sync::index::IndexOptions
) -> Result<()> {
    println!("{} Generating the registry index...", "::".bold().blue());
    for report in crate::pkg::sync::index::generate(registry_root, opts)? {
        println!(
            "   {}: {} packages ({} unchanged, {} looked up, {} evaluated on \
             each host)",
            report.platform.cyan(),
            report.packages,
            report.reused,
            report.looked_up,
            report.host_dependent
        );
        if let Some(lists) = &report.filelists {
            println!("   file lists: {}", lists.display());
        }
        if let Some(list) = &report.versions {
            println!(
                "   older versions: {} ({})",
                list.display(),
                report.older_builds
            );
        }
    }
    Ok(())
}

/// Builds a `.zrepo` snapshot of a registry directory.
///
/// # Errors
///
/// Returns an error if the directory is not a registry or the snapshot cannot
/// be written.
fn build_zrepo(
    path: &std::path::Path,
    output: Option<&std::path::Path>,
    sign: Option<&str>
) -> Result<()> {
    let output = match output {
        Some(explicit) => explicit.to_path_buf(),
        None => default_snapshot_output(path)?
    };

    let stats = crate::pkg::sync::zrepo::create_zrepo(path, &output, sign)?;

    println!(
        "{} Created snapshot: {}",
        "::".bold().green(),
        output.display()
    );
    println!("  Files:       {}", stats.file_count);
    println!(
        "  Size:        {} (uncompressed {})",
        zoi_core::utils::format_bytes(stats.compressed_size),
        zoi_core::utils::format_bytes(stats.tar_size)
    );
    println!("  SHA-512:     {}", stats.sha512);
    println!(
        "  Sidecars:    .hash, .size{}",
        if sign.is_some() { ", .sig" } else { "" }
    );
    println!(
        "{} Publish the snapshot and its .zsync control file together at the \
         'url' in the registry's 'zrepo' section, and point 'hash' at the \
         .hash sidecar. Clients use the control file to transfer only the \
         frames that changed.",
        "::".bold().blue()
    );
    Ok(())
}

/// Derives a default snapshot filename from the registry's declared handle.
fn default_snapshot_output(
    path: &std::path::Path
) -> Result<std::path::PathBuf> {
    let config = zoi_core::config::read_repo_config(path)?;
    let handle = match config.handle() {
        "" => "registry",
        handle => handle
    };
    Ok(path.join(format!("{handle}.zrepo")))
}
