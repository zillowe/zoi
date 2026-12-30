//! Package development and maintenance commands.
//!
//! This module provides tools for package maintainers to build, test, bundle,
//! and validate Zoi packages.

use anyhow::Result;
use clap::{Parser, Subcommand};

/// ABI comparison command module.
pub mod abi_diff;
/// Build command module.
pub mod build;
/// Bundle command module.
pub mod bundle;
/// Delta generation command module.
pub mod delta;
/// Doctor command module.
pub mod doctor;
/// Info command module.
pub mod info;
/// Init-LSP command module.
pub mod init_lsp;
/// Inspect command module.
pub mod inspect;
/// Install command module.
pub mod install;
/// Lint command module.
pub mod lint;
/// Restore command module.
pub mod restore;
/// Test command module.
pub mod test;
/// Verify command module.
pub mod verify;

/// Arguments for the `package` command.
#[derive(Parser, Debug)]
pub struct PackageCommand {
    /// The package sub-command to run.
    #[command(subcommand)]
    command: Commands
}

impl PackageCommand {
    /// Whether the whole command changes the store and runs under its lock.
    /// `build` and `test` take the lock only while they install
    /// dependencies: a long build must not block every installation.
    #[must_use]
    pub fn needs_lock(&self) -> bool {
        matches!(self.command, Commands::Install(_) | Commands::Restore(_))
    }
}

/// Available package sub-commands.
#[derive(Subcommand, Debug)]
enum Commands {
    /// Build a package from a pkg.lua file
    Build(build::BuildCommand),
    /// Bundle a package and its local assets into a .zsa archive
    Bundle(bundle::BundleCommand),
    /// Test a package from a pkg.lua file
    Test(build::BuildCommand),
    /// Install a package from a local archive
    Install(install::InstallCommand),
    /// Generate a delta patch between two package archives
    Delta(delta::DeltaCommand),
    /// Report libraries a new build no longer provides, or that lost
    /// symbol versions, compared with the previous build
    AbiDiff(abi_diff::AbiDiffCommand),
    /// Check built archives for packaging faults (hardening, RPATH,
    /// permissions, licenses, ...)
    Lint(lint::LintCommand),
    /// Verify the integrity of installed packages or an archive
    Verify(verify::VerifyCommand),
    /// Give the files of installed packages their modes, owners,
    /// capabilities and links back
    Restore(restore::RestoreCommand),
    /// Lint and validate a package definition for maintainers
    Doctor(doctor::DoctorCommand),
    /// Initialize LSP support for .pkg.lua files
    InitLsp(init_lsp::InitLspCommand),
    /// Say what a package archive is and who signed it, without installing
    /// anything
    Info(info::InfoCommand),
    /// Inspect a package definition and output metadata
    Inspect(inspect::InspectCommand),
    /// Migrate external manifests into Zoi package definitions
    Migrate(crate::cmd::migrate::MigrateCommand)
}

/// Runs the package command.
///
/// # Errors
///
/// Returns an error if the subcommand execution fails.
pub fn run(args: PackageCommand) -> Result<()> {
    match args.command {
        Commands::Build(cmd) => build::run(cmd),
        Commands::Bundle(cmd) => bundle::run(cmd),
        Commands::Test(cmd) => test::run(&cmd),
        Commands::Install(cmd) => install::run(cmd),
        Commands::Delta(cmd) => delta::run(&cmd),
        Commands::AbiDiff(cmd) => abi_diff::run(&cmd),
        Commands::Lint(cmd) => lint::run(&cmd),
        Commands::Verify(cmd) => verify::run(&cmd),
        Commands::Restore(cmd) => restore::run(&cmd),
        Commands::Doctor(cmd) => doctor::run(&cmd),
        Commands::InitLsp(cmd) => init_lsp::run(&cmd),
        Commands::Info(cmd) => info::run(&cmd),
        Commands::Inspect(cmd) => inspect::run(cmd),
        Commands::Migrate(cmd) => crate::cmd::migrate::run(cmd)
    }
}
