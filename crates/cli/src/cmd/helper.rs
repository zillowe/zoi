//! Helper commands for the Zoi CLI.
//!
//! These commands are primarily used for internal operations, debugging, or
//! utility tasks like hashing files and validating configuration.

use anyhow::Result;
use clap::{Parser, Subcommand};

/// The root helper command.
#[derive(Parser, Debug)]
pub struct HelperCommand {
    /// The specific helper subcommand to execute.
    #[command(subcommand)]
    pub command: HelperCommands
}

/// Available helper subcommands.
#[derive(Subcommand, Debug)]
pub enum HelperCommands {
    /// Get a hash of a local file or a file from a URL
    GetHash(GetHashCommand),

    /// Validate a Zoi specification file (e.g. repo.yaml, a built-in
    /// `<registry>.yaml`, a `<hook>.hook.yaml`, advisories.json)
    #[command(alias = "val")]
    Validate(ValidateCommand),

    /// Internal: Perform escalated installation of a package node (requires
    /// root)
    #[command(hide = true)]
    ElevateInstallNode(ElevateInstallNodeCommand),

    /// Internal: Perform escalated uninstallation of a package (requires root)
    #[command(hide = true)]
    ElevateUninstall(ElevateUninstallCommand),

    /// Internal: Set up an installed system package's services (requires
    /// root)
    #[command(hide = true)]
    ActivateServices(ActivateServicesCommand)
}

/// Arguments for the escalated service setup command.
#[derive(Parser, Debug)]
pub struct ActivateServicesCommand {
    /// Path to the JSON file containing the serialized `InstallManifest`
    #[arg(long)]
    pub manifest_json: std::path::PathBuf,
    /// A first install: enable `run_at_load` services
    #[arg(long)]
    pub fresh: bool
}

/// Arguments for the escalated install-node command.
#[derive(Parser, Debug)]
pub struct ElevateInstallNodeCommand {
    /// Path to the JSON file containing the serialized `InstallNode`
    #[arg(long)]
    pub node_json: std::path::PathBuf,
    /// Path to the package archive (.zpa)
    #[arg(long)]
    pub archive: std::path::PathBuf,
    /// The install method used (e.g. "source", "pre-compiled")
    #[arg(long)]
    pub install_method: String,
    /// Automatically answer yes to prompts
    #[arg(long)]
    pub yes: bool,
    /// Whether to create shims for binaries
    #[arg(long)]
    pub link_bins: bool
}

/// Arguments for the escalated uninstall command.
#[derive(Parser, Debug)]
pub struct ElevateUninstallCommand {
    /// Path to the JSON file containing the serialized `InstallManifest`
    #[arg(long)]
    pub manifest_json: std::path::PathBuf,
    /// Automatically answer yes to prompts
    #[arg(long)]
    pub yes: bool
}

/// Arguments for the get-hash command.
#[derive(Parser, Debug)]
pub struct GetHashCommand {
    /// The local file path or URL to hash
    #[arg(required = true)]
    pub source: String,

    /// The hash algorithm to use
    #[arg(long, value_enum, default_value = "sha512")]
    pub hash: HashAlgorithm
}

/// Arguments for the validate command.
#[derive(Parser, Debug)]
pub struct ValidateCommand {
    /// The local file path to validate
    #[arg(required = true)]
    pub file: std::path::PathBuf
}

/// Supported hash algorithms for the get-hash command.
#[derive(clap::ValueEnum, Clone, Debug, Copy)]
pub enum HashAlgorithm {
    /// SHA-512 algorithm.
    Sha512,
    /// SHA-256 algorithm.
    Sha256
}

/// Run the helper command.
///
/// # Errors
///
/// Returns an error if any of the subcommands fail.
pub fn run(args: HelperCommand) -> Result<()> {
    match args.command {
        HelperCommands::GetHash(cmd) => {
            let hash_type = match cmd.hash {
                HashAlgorithm::Sha512 => crate::pkg::helper::HashType::Sha512,
                HashAlgorithm::Sha256 => crate::pkg::helper::HashType::Sha256
            };
            let hash = crate::pkg::helper::get_hash(&cmd.source, hash_type)?;
            println!("{hash}");
            Ok(())
        }
        HelperCommands::Validate(cmd) => {
            crate::pkg::helper::validate::run(&cmd.file)
        }
        HelperCommands::ElevateInstallNode(cmd) => {
            crate::pkg::helper::elevate_install_node(&cmd)
        }
        HelperCommands::ElevateUninstall(cmd) => {
            crate::pkg::helper::elevate_uninstall(&cmd)
        }
        HelperCommands::ActivateServices(cmd) => {
            crate::pkg::helper::activate_services(&cmd)
        }
    }
}
