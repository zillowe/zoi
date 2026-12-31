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
    pub command: HelperCommands,
    /// The lock that the Zoi which started this one holds, to work under it
    #[arg(long, global = true, hide = true)]
    pub lock: Option<String>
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

    /// Resolve again what a file saved with `ZOI_SAVE_RESOLUTION` has, and
    /// compare the results
    ReplayResolution(ReplayResolutionCommand),

    /// Internal: Hold the lock of the system's packages for the unprivileged
    /// Zoi that started this, until it closes standard input
    #[command(hide = true)]
    HoldSystemLock,

    /// Internal: Perform escalated installation of a package node (requires
    /// root)
    #[command(hide = true)]
    ElevateInstallNode(ElevateInstallNodeCommand),

    /// Internal: Create the users and groups that packages about to be
    /// installed bring, as root
    #[command(hide = true)]
    CreateAccounts(InputJsonCommand),

    /// Internal: Put back the modes, owners and links of installed files,
    /// as root
    #[command(hide = true)]
    RestoreFiles(InputJsonCommand),

    /// Internal: Perform escalated uninstallation of a package (requires root)
    #[command(hide = true)]
    ElevateUninstall(ElevateUninstallCommand),

    /// Internal: Set up an installed system package's services (requires
    /// root)
    #[command(hide = true)]
    ActivateServices(ActivateServicesCommand),

    /// Internal: Start, stop, enable or disable services as root
    #[command(hide = true)]
    ControlServices(InputJsonCommand),

    /// Internal: Run the steps after a system-scope transaction (global
    /// hooks, alternatives, kernel pipeline) as root
    #[command(hide = true)]
    PostTransaction(PostTransactionCommand),

    /// Internal: Finish a system-scope upgrade in the store (configuration,
    /// install reasons, old versions, post-upgrade hooks) as root
    #[command(hide = true)]
    FinishUpgrade(InputJsonCommand),

    /// Internal: Give the dependents and the install reason of a system
    /// package to the installed ones that replace it, as root
    #[command(hide = true)]
    HandOver(InputJsonCommand),

    /// Internal: Clear away what is left of a system package that was
    /// split, as root
    #[command(hide = true)]
    FinishSplit(InputJsonCommand),

    /// Internal: Run a system package's pre-upgrade hooks as root
    #[command(hide = true)]
    PreUpgradeHooks(InputJsonCommand),

    /// Internal: Run a system package's post-upgrade hooks as root
    #[command(hide = true)]
    PostUpgradeHooks(InputJsonCommand),

    /// Internal: Run the post-upgrade hooks of system packages again that
    /// failed, as root
    #[command(hide = true)]
    FailedHooks(InputJsonCommand),

    /// Internal: Clear away the system builds an undone transaction
    /// replaced, as root
    #[command(hide = true)]
    FinishUndo(InputJsonCommand),

    /// Internal: Put back what interrupted installs of system packages
    /// changed, as root
    #[command(hide = true)]
    RecoverInstalls(InputJsonCommand),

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
    pub transactions: Vec<String>,
    /// They changed what the system starts with
    #[arg(long)]
    pub important: bool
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
    /// Path to the JSON file containing what the package takes the place of
    /// (`zoi_install::service::Before`)
    #[arg(long)]
    pub before_json: Option<std::path::PathBuf>,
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
    pub link_bins: bool,
    /// The caller checked which files are overwritten, for its whole
    /// transaction
    #[arg(long)]
    pub files_checked: bool,
    /// The digest of the archive
    #[arg(long)]
    pub archive_digest: Option<String>,
    /// The fingerprint of a trusted key whose signature on the archive the
    /// caller verified
    #[arg(long = "signer")]
    pub signers: Vec<String>,
    /// The caller shows one line for all packages: print only what is worth
    /// keeping
    #[arg(long)]
    pub condensed: bool,
    /// Print also what hooks say that succeed
    #[arg(long, conflicts_with = "condensed")]
    pub verbose: bool,
    /// Path to the JSON file with the files other packages of the caller's
    /// transaction install, which stay when the old build is removed
    #[arg(long)]
    pub claimed_json: Option<std::path::PathBuf>,
    /// Path to the JSON file containing the `InstallManifest` of the package
    /// in one piece that this sub-package takes the place of, which another
    /// sub-package can have replaced already
    #[arg(long)]
    pub whole_json: Option<std::path::PathBuf>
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
    /// Another package has replaced it and is installed already
    #[arg(long)]
    pub replaced: bool,
    /// Automatically answer yes to prompts
    #[arg(long)]
    pub yes: bool,
    /// Print nothing but warnings and errors
    #[arg(long)]
    pub quiet: bool,
    /// The caller shows one line for all packages: print only what is worth
    /// keeping
    #[arg(long)]
    pub condensed: bool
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

/// Arguments for the replay-resolution command.
#[derive(Parser, Debug)]
pub struct ReplayResolutionCommand {
    /// The saved resolution
    pub file: std::path::PathBuf,
    /// Put the present result into the file if it is another one, for a test
    #[arg(long)]
    pub update: bool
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
    if matches!(
        args.command,
        HelperCommands::GetHash(_)
            | HelperCommands::Validate(_)
            | HelperCommands::ReplayResolution(_)
            | HelperCommands::HoldSystemLock
    ) {
        return run_command(args);
    }
    // Services are not packages: starting one does not wait for an update.
    let lock = (!matches!(args.command, HelperCommands::ControlServices(_)))
        .then(|| zoi_core::lock::join(args.lock.as_deref()))
        .transpose()?;
    // Root's own, which the Zoi that started this one cannot write.
    if lock.is_some() {
        crate::cmd::database::repair_installed();
    }
    // Ctrl+C reaches this process too, sometimes only this one: it finishes
    // its work and tells the Zoi that started it, which undoes the rest.
    let _interrupts = crate::interrupt::start_change();
    let tells = !matches!(
        args.command,
        HelperCommands::WriteSystemLockfile(_)
            | HelperCommands::SnapshotPre(_)
            | HelperCommands::SnapshotRecord(_)
    );
    run_command(args)?;
    if tells && zoi_core::process::stop_requested() {
        // `exit` runs no destructors: what was printed goes out first.
        crate::unattended::release();
        std::process::exit(zoi_core::process::DONE_BUT_STOP);
    }
    Ok(())
}

/// Runs the subcommand.
///
/// # Errors
///
/// Returns an error if it fails.
fn run_command(args: HelperCommand) -> Result<()> {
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
        HelperCommands::ReplayResolution(cmd) => replay_resolution(&cmd),
        HelperCommands::HoldSystemLock => zoi_core::lock::hold_for_caller(),
        HelperCommands::ElevateInstallNode(cmd) => {
            crate::pkg::helper::elevate_install_node(&cmd)
        }
        HelperCommands::CreateAccounts(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            zoi_install::accounts::carry_out(&serde_json::from_str(&input)?)
        }
        HelperCommands::RestoreFiles(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::package::restore::restore_all(&serde_json::from_str::<
                Vec<crate::pkg::types::InstallManifest>
            >(&input)?)
        }
        HelperCommands::ElevateUninstall(cmd) => {
            crate::pkg::helper::elevate_uninstall(&cmd)
        }
        HelperCommands::ActivateServices(cmd) => {
            crate::pkg::helper::activate_services(&cmd)
        }
        HelperCommands::ControlServices(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::service::run_from_helper(&input)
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
            let work: crate::cmd::update::FinishUpgrade =
                serde_json::from_str(&input)?;
            crate::cmd::update::check_system_scope(
                work.upgrades.iter().flat_map(|(old, new)| [old, new])
            )?;
            crate::cmd::update::finish_upgrades_in_store(&work)
        }
        HelperCommands::HandOver(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::update::hand_over_as_root(&serde_json::from_str(
                &input
            )?)
        }
        HelperCommands::FinishSplit(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::update::finish_split_as_root(&serde_json::from_str(
                &input
            )?)
        }
        HelperCommands::FinishUndo(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            let replaced: Vec<crate::pkg::transaction::undo::Replaced> =
                serde_json::from_str(&input)?;
            crate::cmd::update::check_system_scope(
                replaced.iter().flat_map(|(old, restored)| [old, restored])
            )?;
            crate::pkg::transaction::undo::finish(&replaced)
        }
        // There is nothing to read: the store has it.
        HelperCommands::RecoverInstalls(_) => {
            crate::pkg::install::journal::recover(
                crate::pkg::types::Scope::System
            )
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
            let work: crate::cmd::failed_hooks::PostUpgrade =
                serde_json::from_str(&input)?;
            crate::cmd::update::check_system_scope([&work.manifest])?;
            crate::cmd::failed_hooks::run(&work.hooks, &work.manifest)
        }
        HelperCommands::FailedHooks(cmd) => {
            let input = crate::pkg::helper::read_temp_input(&cmd.input_json)?;
            crate::cmd::failed_hooks::run_again_as_root(
                &serde_json::from_str::<Vec<crate::pkg::types::InstallManifest>>(
                    &input
                )?
            )
        }
        HelperCommands::SnapshotPre(cmd) => {
            crate::cmd::snapshot::helper_pre(&cmd.trigger, &cmd.description)
        }
        HelperCommands::SnapshotRecord(cmd) => {
            crate::cmd::snapshot::helper_record(
                cmd.number,
                &cmd.transactions,
                cmd.important
            )
        }
    }
}

/// Makes a saved resolution again and tells whether it comes to the same.
///
/// # Errors
///
/// Returns an error if the file cannot be read, or the result is another one.
fn replay_resolution(args: &ReplayResolutionCommand) -> Result<()> {
    use zoi_install::resolution_case::{self, Outcome};

    let show = |outcome: &Outcome| match outcome {
        Outcome::Resolved { packages, external } => {
            for package in packages.iter().chain(external) {
                println!("  {package}");
            }
        }
        Outcome::Failed(error) => {
            for line in error.lines() {
                println!("  {line}");
            }
        }
    };
    let file = std::path::absolute(&args.file)?;
    let dir = tempfile::tempdir()?;
    let replayed = resolution_case::replay(&file, dir.path())?;
    // Else it cannot be removed everywhere.
    std::env::set_current_dir(std::env::temp_dir())?;
    println!(
        "Saved by Zoi {} on {}. The result now:",
        replayed.zoi, replayed.platform
    );
    show(&replayed.now);
    if replayed.now == replayed.saved {
        println!("It is the same as then.");
        return Ok(());
    }
    println!("The result then:");
    show(&replayed.saved);
    if args.update {
        resolution_case::set_outcome(&file, replayed.now)?;
        println!("The file has the present result now.");
        return Ok(());
    }
    Err(anyhow::anyhow!("The result is another one than then"))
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

    #[test]
    fn the_lock_names_its_helper_and_the_others_join_it() {
        let parsed = HelperCommand::try_parse_from([
            "helper",
            zoi_core::lock::HOLD_HELPER
        ])
        .expect("the lock's helper subcommand exists");
        assert!(matches!(parsed.command, HelperCommands::HoldSystemLock));
        let parsed = HelperCommand::try_parse_from([
            "helper",
            "snapshot-pre",
            "--lock",
            "1-2",
            "--trigger",
            "install",
            "--description",
            "a"
        ])
        .expect("a helper takes the lock's name");
        assert_eq!(parsed.lock.as_deref(), Some("1-2"));
    }

    #[test]
    fn an_undo_names_the_recovery_helper() {
        let parsed = HelperCommand::try_parse_from([
            "helper",
            zoi_transaction::RECOVER_INSTALLS_HELPER,
            "--input-json",
            "/tmp/null.json"
        ])
        .expect("the helper subcommand exists");
        assert!(matches!(parsed.command, HelperCommands::RecoverInstalls(_)));
    }
}
