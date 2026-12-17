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

    /// Validate a Zoi specification file (a .pkg.lua recipe, repo.yaml, a
    /// built-in `<registry>.yaml`, packages.json, advisories.json, a
    /// `.sec.yaml` advisory or a `.hook.yaml` hook)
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
    ActivateServices(ActivateServicesCommand),

    /// Internal: Run the steps after a system-scope transaction (global
    /// hooks, alternatives, kernel pipeline) as root
    #[command(hide = true)]
    PostTransaction(PostTransactionCommand),

    /// Internal: Finish a system-scope upgrade in the store (configuration,
    /// install reasons, old versions, post-upgrade hooks) as root
    #[command(hide = true)]
    FinishUpgrade(InputJsonCommand),

    /// Internal: Run a system package's pre-upgrade hooks as root
    #[command(hide = true)]
    PreUpgradeHooks(InputJsonCommand),

    /// Internal: Run a system package's post-upgrade hooks as root
    #[command(hide = true)]
    PostUpgradeHooks(InputJsonCommand),

    /// Internal: Write the system scope's lockfile (the record of system
    /// packages) as root, for an unprivileged Zoi
    #[command(hide = true)]
    WriteSystemLockfile(InputJsonCommand),

    /// Internal: Snapshot / before a system-scope change, as root
    #[command(hide = true)]
    SnapshotPre(SnapshotPreCommand),

    /// Internal: Record a change's transactions on its snapshot, as root
    #[command(hide = true)]
    SnapshotRecord(SnapshotRecordCommand)
}

/// Arguments for the escalated pre-change snapshot.
#[derive(Parser, Debug)]
pub struct SnapshotPreCommand {
    /// What is about to happen: install, update, uninstall, apply or
    /// rollback
    #[arg(long)]
    pub trigger: String,
    /// The description recorded with the snapshot
    #[arg(long)]
    pub description: String
}

/// Arguments for recording transactions on a snapshot.
#[derive(Parser, Debug)]
pub struct SnapshotRecordCommand {
    /// The snapshot's number
    #[arg(long)]
    pub number: u32,
    /// A transaction made after the snapshot (repeatable)
    #[arg(long = "transaction")]
    pub transactions: Vec<String>
}

/// Arguments for internal helpers that read one JSON input file.
#[derive(Parser, Debug)]
pub struct InputJsonCommand {
    /// Path to the JSON input written by the unprivileged Zoi
    #[arg(long)]
    pub input_json: std::path::PathBuf
}

/// Arguments for the escalated post-transaction command.
#[derive(Parser, Debug)]
pub struct PostTransactionCommand {
    /// Path to the JSON file with the transaction's changed files and
    /// packages and its operation
    #[arg(long)]
    pub input_json: std::path::PathBuf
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
    /// The stored version to activate once the active one is removed
    /// (rollback); without it the package is removed completely
    #[arg(long)]
    pub activate: Option<String>,
    /// Automatically answer yes to prompts
    #[arg(long)]
    pub yes: bool,
    /// Print nothing but warnings and errors
    #[arg(long)]
    pub quiet: bool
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
        HelperCommands::WriteSystemLockfile(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::pkg::recorder::write_system_lockfile(&input)
        }
        HelperCommands::PostTransaction(cmd) => {
            crate::cmd::post_transaction::run_from_helper(&cmd.input_json)
        }
        HelperCommands::FinishUpgrade(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::update::finish_upgrades_in_store(&serde_json::from_str(
                &input
            )?)
        }
        HelperCommands::PreUpgradeHooks(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            let hooks: crate::pkg::types::Hooks = serde_json::from_str(&input)?;
            crate::pkg::hooks::run_hooks(
                &hooks,
                crate::pkg::hooks::HookType::PreUpgrade,
                crate::pkg::types::Scope::System
            )
        }
        HelperCommands::PostUpgradeHooks(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            let hooks: crate::pkg::types::Hooks = serde_json::from_str(&input)?;
            crate::pkg::hooks::run_hooks(
                &hooks,
                crate::pkg::hooks::HookType::PostUpgrade,
                crate::pkg::types::Scope::System
            )
        }
        HelperCommands::SnapshotPre(cmd) => {
            crate::cmd::snapshot::helper_pre(&cmd.trigger, &cmd.description)
        }
        HelperCommands::SnapshotRecord(cmd) => {
            crate::cmd::snapshot::helper_record(cmd.number, &cmd.transactions)
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{HelperCommand, HelperCommands};

    #[test]
    fn the_recorder_names_the_lockfile_helper() {
        let parsed = HelperCommand::try_parse_from([
            "helper",
            zoi_core::recorder::WRITE_SYSTEM_LOCKFILE_HELPER,
            "--input-json",
            "/tmp/lock.json"
        ])
        .expect("the recorder's helper subcommand exists");
        assert!(matches!(
            parsed.command,
            HelperCommands::WriteSystemLockfile(_)
        ));
    }
}
